//! One attached terminal: the `terminal.attach` stream folded into a screen,
//! the requests that talk back, and how a screen row becomes coloured text.
//!
//! The palettes and fallbacks are `ThreadTerminalDrawer.tsx`'s
//! `TERMINAL_PALETTES` and `terminalThemeFromApp`.

use serde_json::{Value, json};

use super::vt::{Cell, Color, Pen, Screen, extended_color};

pub(crate) const DEFAULT_COLS: usize = 80;
pub(crate) const DEFAULT_ROWS: usize = 24;
pub(crate) const FONT_SIZE: f32 = 12.;
pub(crate) const DEFAULT_TERMINAL_ID: &str = "term-1";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Status {
    Connecting,
    Running,
    Exited(Option<i64>),
    Closed,
    Failed(String),
}

pub(crate) struct Session {
    pub(crate) screen: Screen,
    pub(crate) status: Status,
    pub(crate) label: String,
    pub(crate) subprocess: bool,
    pub(crate) bracketed_paste: bool,
}

fn number(value: &Value, key: &str) -> Option<usize> {
    value.get(key).and_then(Value::as_u64).map(|n| n as usize)
}

impl Session {
    pub(crate) fn new(cols: usize, rows: usize) -> Self {
        Self {
            screen: Screen::new(cols, rows),
            status: Status::Connecting,
            label: String::new(),
            subprocess: false,
            bracketed_paste: false,
        }
    }

    fn replay(&mut self, snapshot: &Value) {
        if let (Some(cols), Some(rows)) = (number(snapshot, "cols"), number(snapshot, "rows")) {
            self.screen.resize(cols, rows);
        }
        if snapshot.get("incremental").and_then(Value::as_bool) != Some(true) {
            self.screen.clear();
        }
        if let Some(history) = snapshot.get("history").and_then(Value::as_str) {
            self.screen.feed(history);
        }
        if let Some(label) = snapshot.get("label").and_then(Value::as_str) {
            self.label = label.to_owned();
        }
        self.status = match snapshot.get("status").and_then(Value::as_str) {
            Some("exited") => Status::Exited(snapshot.get("exitCode").and_then(Value::as_i64)),
            Some("error") => Status::Failed(
                snapshot
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("The terminal failed to start.")
                    .to_owned(),
            ),
            _ => Status::Running,
        };
    }

    /// Fold one `TerminalAttachStreamEvent`. True when something visible changed.
    pub(crate) fn apply(&mut self, event: &Value) -> bool {
        match event.get("type").and_then(Value::as_str) {
            Some("snapshot" | "restarted" | "started") => {
                let Some(snapshot) = event.get("snapshot") else { return false };
                if event.get("type").and_then(Value::as_str) == Some("restarted") {
                    self.screen.clear();
                }
                self.replay(snapshot);
            }
            Some("output") => {
                let Some(data) = event.get("data").and_then(Value::as_str) else { return false };
                self.screen.feed(data);
                if self.status == Status::Connecting {
                    self.status = Status::Running;
                }
            }
            Some("cleared") => self.screen.clear(),
            Some("exited") => self.status = Status::Exited(event.get("exitCode").and_then(Value::as_i64)),
            Some("closed") => self.status = Status::Closed,
            Some("error") => {
                self.status = Status::Failed(event.get("message").and_then(Value::as_str).unwrap_or("The terminal failed.").to_owned());
            }
            Some("activity") => {
                self.subprocess = event.get("hasRunningSubprocess").and_then(Value::as_bool).unwrap_or(false);
                if let Some(label) = event.get("label").and_then(Value::as_str) {
                    self.label = label.to_owned();
                }
                return false;
            }
            _ => return false,
        }
        self.bracketed_paste = self.screen.bracketed_paste();
        true
    }
}

pub(crate) fn attach_payload(thread_id: &str, terminal_id: &str, cwd: &str, cols: usize, rows: usize) -> Value {
    json!({"threadId": thread_id, "terminalId": terminal_id, "cwd": cwd, "cols": cols, "rows": rows})
}

pub(crate) fn write_payload(thread_id: &str, terminal_id: &str, data: &str) -> Value {
    json!({"threadId": thread_id, "terminalId": terminal_id, "data": data})
}

pub(crate) fn resize_payload(thread_id: &str, terminal_id: &str, cols: usize, rows: usize) -> Value {
    json!({"threadId": thread_id, "terminalId": terminal_id, "cols": cols.clamp(1, 1000), "rows": rows.clamp(1, 500)})
}

pub(crate) fn close_payload(thread_id: &str, terminal_id: &str) -> Value {
    json!({"threadId": thread_id, "terminalId": terminal_id})
}

/// Writes longer than the contract allows split in pieces that never cut a code point.
pub(crate) fn write_chunks(data: &str) -> Vec<&str> {
    const MAX_UNITS: usize = 65_536;
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut units = 0;
    for (at, ch) in data.char_indices() {
        let width = ch.len_utf16();
        if units + width > MAX_UNITS {
            chunks.push(&data[start..at]);
            start = at;
            units = 0;
        }
        units += width;
    }
    if start < data.len() {
        chunks.push(&data[start..]);
    }
    chunks
}

const LIGHT: [u32; 16] = [
    0x000000, 0xcd3131, 0x107c10, 0x949800, 0x0451a5, 0xbc05bc, 0x0598bc, 0x555555, 0x666666, 0xcd3131, 0x14ce14,
    0xb5ba00, 0x0451a5, 0xbc05bc, 0x0598bc, 0xa5a5a5,
];
const DARK: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666, 0xf14c4c, 0x23d18b,
    0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xe5e5e5,
];

fn opaque(rgb: u32) -> u32 {
    (rgb << 8) | 0xff
}

fn color_of(color: Color, dark: bool) -> Option<u32> {
    match color {
        Color::Default => None,
        Color::Indexed(index) if index < 16 => Some(opaque(if dark { DARK } else { LIGHT }[index as usize])),
        Color::Indexed(index) => {
            let (r, g, b) = extended_color(index);
            Some(opaque(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)))
        }
        Color::Rgb(r, g, b) => Some(opaque(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))),
    }
}

/// The cursor colour `terminalThemeFromApp` falls back to.
pub(crate) fn cursor_color(dark: bool) -> u32 {
    if dark { 0xb4cbffff } else { 0x26384eff }
}

pub(crate) fn selection_color(dark: bool) -> u32 {
    if dark { 0xb4cbff40 } else { 0x253f6333 }
}

/// A run of cells that paint alike.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Segment {
    pub(crate) text: String,
    pub(crate) fg: u32,
    pub(crate) bg: Option<u32>,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) strike: bool,
}

fn paint(pen: &Pen, foreground: u32, background: u32, dark: bool) -> (u32, Option<u32>) {
    let mut fg = color_of(pen.fg, dark).unwrap_or(foreground);
    let mut bg = color_of(pen.bg, dark);
    if pen.inverse {
        let shown_bg = bg.unwrap_or(background);
        bg = Some(fg);
        fg = shown_bg;
    }
    if pen.dim {
        fg = (fg & 0xffff_ff00) | ((fg & 0xff) * 6 / 10);
    }
    (fg, bg)
}

/// A row as painted segments. The cursor cell, when given, is drawn inverted in the cursor colour.
pub(crate) fn segments(row: &[Cell], cursor: Option<usize>, foreground: u32, background: u32, dark: bool) -> Vec<Segment> {
    segments_with(row, cursor, None, foreground, background, dark)
}

/// `segments` with the cells `selected.0..selected.1` painted in the selection colour.
pub(crate) fn segments_with(row: &[Cell], cursor: Option<usize>, selected: Option<(usize, usize)>, foreground: u32, background: u32, dark: bool) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let last = row.iter().rposition(|cell| cell.ch != ' ' || cell.pen.bg != Color::Default || cell.pen.inverse).map_or(0, |at| at + 1);
    let end = last.max(cursor.map_or(0, |at| at + 1)).max(selected.map_or(0, |(_, end)| end)).min(row.len());
    for (index, cell) in row[..end].iter().enumerate() {
        let (mut fg, mut bg) = paint(&cell.pen, foreground, background, dark);
        if selected.is_some_and(|(start, end)| (start..end).contains(&index)) {
            bg = Some(selection_color(dark));
        }
        if cursor == Some(index) {
            bg = Some(cursor_color(dark));
            fg = background;
        }
        let next = Segment {
            text: cell.ch.to_string(),
            fg,
            bg,
            bold: cell.pen.bold,
            italic: cell.pen.italic,
            underline: cell.pen.underline,
            strike: cell.pen.strike,
        };
        match out.last_mut() {
            Some(previous)
                if (previous.fg, previous.bg, previous.bold, previous.italic, previous.underline, previous.strike)
                    == (next.fg, next.bg, next.bold, next.italic, next.underline, next.strike) =>
            {
                previous.text.push(cell.ch);
            }
            _ => out.push(next),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(events: &[Value]) -> Session {
        let mut session = Session::new(10, 3);
        for event in events {
            session.apply(event);
        }
        session
    }

    #[test]
    fn selected_cells_take_the_selection_colour_even_past_the_text() {
        let session = session(&[json!({"type": "output", "data": "ab"})]);
        let row = session.screen.row_at(0).unwrap();
        let plain = segments_with(row, None, None, 0xffffffff, 0x000000ff, true);
        assert_eq!(plain.len(), 1);
        let picked = segments_with(row, None, Some((1, 4)), 0xffffffff, 0x000000ff, true);
        assert_eq!(picked.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["a", "b  "]);
        assert_eq!(picked[1].bg, Some(selection_color(true)));
    }

    #[test]
    fn a_snapshot_replays_history_and_output_extends_it() {
        let session = session(&[
            json!({"type": "snapshot", "snapshot": {"status": "running", "history": "hello\r\n", "label": "zsh", "cols": 12, "rows": 4}}),
            json!({"type": "output", "data": "wor", "sequence": 3}),
            json!({"type": "output", "data": "ld"}),
        ]);
        assert_eq!(session.screen.size(), (12, 4));
        assert_eq!(session.screen.text(), "hello\nworld\n\n");
        assert_eq!((session.status.clone(), session.label.as_str()), (Status::Running, "zsh"));
    }

    #[test]
    fn a_full_snapshot_replaces_the_screen_and_an_incremental_one_appends() {
        let mut session = session(&[json!({"type": "snapshot", "snapshot": {"status": "running", "history": "old"}})]);
        session.apply(&json!({"type": "snapshot", "snapshot": {"status": "running", "history": "new"}}));
        assert_eq!(session.screen.text().lines().next(), Some("new"));
        session.apply(&json!({"type": "snapshot", "snapshot": {"status": "running", "incremental": true, "history": "er"}}));
        assert_eq!(session.screen.text().lines().next(), Some("newer"));
    }

    #[test]
    fn lifecycle_events_set_the_status() {
        let mut session = session(&[json!({"type": "snapshot", "snapshot": {"status": "running", "history": ""}})]);
        session.apply(&json!({"type": "exited", "exitCode": 2, "exitSignal": null}));
        assert_eq!(session.status, Status::Exited(Some(2)));
        session.apply(&json!({"type": "error", "message": "boom"}));
        assert_eq!(session.status, Status::Failed("boom".into()));
        session.apply(&json!({"type": "closed"}));
        assert_eq!(session.status, Status::Closed);
        let failed = self::session(&[json!({"type": "snapshot", "snapshot": {"status": "error", "history": "", "error": "no shell"}})]);
        assert_eq!(failed.status, Status::Failed("no shell".into()));
        let ended = self::session(&[json!({"type": "snapshot", "snapshot": {"status": "exited", "exitCode": 0, "history": ""}})]);
        assert_eq!(ended.status, Status::Exited(Some(0)));
    }

    #[test]
    fn clear_and_restart_empty_the_screen_and_activity_tracks_the_foreground_job() {
        let mut session = session(&[json!({"type": "snapshot", "snapshot": {"status": "running", "history": "text"}})]);
        session.apply(&json!({"type": "cleared"}));
        assert_eq!(session.screen.text().trim(), "");
        session.apply(&json!({"type": "output", "data": "x"}));
        assert!(session.apply(&json!({"type": "restarted", "snapshot": {"status": "running", "history": "fresh"}})));
        assert_eq!(session.screen.text().lines().next(), Some("fresh"));
        assert!(!session.apply(&json!({"type": "activity", "hasRunningSubprocess": true, "label": "node"})));
        assert!(session.subprocess);
        assert_eq!(session.label, "node");
        assert!(!session.apply(&json!({"type": "something-new"})));
    }

    #[test]
    fn bracketed_paste_follows_the_program() {
        let mut session = session(&[json!({"type": "output", "data": "\u{1b}[?2004h"})]);
        assert!(session.bracketed_paste);
        session.apply(&json!({"type": "output", "data": "\u{1b}[?2004l"}));
        assert!(!session.bracketed_paste);
    }

    #[test]
    fn requests_name_the_session() {
        assert_eq!(attach_payload("t", "term-1", "/w", 80, 24), json!({"threadId": "t", "terminalId": "term-1", "cwd": "/w", "cols": 80, "rows": 24}));
        assert_eq!(write_payload("t", "term-1", "ls\r")["data"], "ls\r");
        assert_eq!(resize_payload("t", "term-1", 0, 900)["cols"], 1);
        assert_eq!(resize_payload("t", "term-1", 0, 900)["rows"], 500);
        assert_eq!(close_payload("t", "term-1"), json!({"threadId": "t", "terminalId": "term-1"}));
    }

    #[test]
    fn long_writes_split_without_cutting_a_character() {
        let data = "a".repeat(65_536 + 5);
        let chunks = write_chunks(&data);
        assert_eq!(chunks.iter().map(|c| c.len()).collect::<Vec<_>>(), [65_536, 5]);
        let emoji = format!("{}{}", "a".repeat(65_535), "\u{1f600}");
        let chunks = write_chunks(&emoji);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1], "\u{1f600}");
        assert!(write_chunks("").is_empty());
    }

    #[test]
    fn the_palettes_are_the_originals() {
        assert_eq!(color_of(Color::Indexed(1), true), Some(0xcd3131ff));
        assert_eq!(color_of(Color::Indexed(2), true), Some(0x0dbc79ff));
        assert_eq!(color_of(Color::Indexed(2), false), Some(0x107c10ff));
        assert_eq!(color_of(Color::Indexed(15), true), Some(0xe5e5e5ff));
        assert_eq!(color_of(Color::Indexed(196), true), Some(0xff0000ff));
        assert_eq!(color_of(Color::Rgb(1, 2, 3), false), Some(0x010203ff));
        assert_eq!(color_of(Color::Default, true), None);
        assert_eq!(cursor_color(true), 0xb4cbffff);
        assert_eq!(cursor_color(false), 0x26384eff);
    }

    #[test]
    fn rows_merge_equal_cells_and_draw_the_cursor_inverted() {
        let mut screen = Screen::new(10, 1);
        screen.feed("ab\x1b[31mcd\x1b[0m e");
        let segments = segments(&screen.grid()[0], Some(1), 0xffffffff, 0x000000ff, true);
        let text: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, ["a", "b", "cd", " e"]);
        assert_eq!((segments[1].bg, segments[1].fg), (Some(0xb4cbffff), 0x000000ff));
        assert_eq!(segments[2].fg, 0xcd3131ff);
        assert_eq!(segments[0].fg, 0xffffffff);
    }

    #[test]
    fn inverse_swaps_and_dim_fades_and_blank_tails_are_dropped() {
        let mut screen = Screen::new(6, 1);
        screen.feed("\x1b[7ma\x1b[0m\x1b[2mb\x1b[0m   ");
        let segments = segments(&screen.grid()[0], None, 0xffffffff, 0x101010ff, true);
        assert_eq!(segments[0].text, "a");
        assert_eq!((segments[0].fg, segments[0].bg), (0x101010ff, Some(0xffffffff)));
        assert_eq!(segments[1].fg & 0xff, 0xff * 6 / 10);
        assert_eq!(segments.iter().map(|s| s.text.len()).sum::<usize>(), 2);
    }
}
