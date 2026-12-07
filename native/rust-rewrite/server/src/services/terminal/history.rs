//! Terminal scrollback: the original's bounded history, its control-sequence
//! parser state, and the sanitizer that keeps query traffic out of replays.
//!
//! The original works on UTF-16 code units; this port works on `char`s, so a
//! surrogate can never be split and the parser state never carries one.

use std::collections::VecDeque;

pub const DEFAULT_HISTORY_LINE_LIMIT: usize = 5_000;
pub const DEFAULT_HISTORY_BYTE_LIMIT: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_TERMINAL_BUFFER_BYTES: usize = 512 * 1024;
const MAX_HISTORY_CHUNK_LENGTH: usize = 16 * 1024;

pub const GROUND: u8 = 0;
const ESCAPE: u8 = 1;
const ESCAPE_INTERMEDIATE: u8 = 2;
const CSI: u8 = 3;
const DCS: u8 = 4;
const SOS_PM_APC: u8 = 5;
const OSC: u8 = 6;

const ESC: char = '\u{1b}';
const MAX_HELD_SEQUENCE_LENGTH: usize = DEFAULT_MAX_TERMINAL_BUFFER_BYTES;
const MAX_HELD_ESCAPE_LENGTH: usize = 5;
const OVERSIZED_SEQUENCE: char = '\u{18}';
const STRING_TERMINATOR: &str = "\u{1b}\\";
const MAX_SNAPSHOT_SEQUENCE_LENGTH: usize = 4_096;
const INHERITED_INPUT_RESET: &str = concat!(
    "\u{1b}[?1049h\u{1b}[<100u\u{1b}[=0;1u\u{1b}[?1049l",
    "\u{1b}[?1;9;66;67;1000;1002;1003;1004;1005;1006;1015;2004l",
    "\u{1b}[?25;1035;1036h\u{1b}[<100u\u{1b}[=0;1u\u{1b}[>4m",
);

/// UTF-8 continuation bytes of `ch`, which a parser outside ground reads one at a time.
fn continuation_bytes(ch: char) -> impl Iterator<Item = u8> {
    let code = ch as u32;
    let top = if code > 0xffff {
        12
    } else if code > 0x7ff {
        6
    } else {
        0
    };
    (0..=top / 6)
        .rev()
        .map(move |step| (0x80 | ((code >> (step * 6)) & 0x3f)) as u8)
}

fn next_state(state: u8, ch: char, on_c1_ground: &mut dyn FnMut(u8, usize)) -> u8 {
    let unit = ch as u32;
    if unit == 0x1b {
        return ESCAPE;
    }
    if state == GROUND || unit == 0x18 || unit == 0x1a {
        return GROUND;
    }
    let mut mode = state;
    if unit < 0x80 {
        return match mode {
            ESCAPE if unit < 0x20 || unit == 0x7f => mode,
            ESCAPE if unit < 0x30 => ESCAPE_INTERMEDIATE,
            ESCAPE if unit == 0x5b => CSI,
            ESCAPE if unit == 0x5d => OSC,
            ESCAPE if unit == 0x50 => DCS,
            ESCAPE if matches!(unit, 0x58 | 0x5e | 0x5f) => SOS_PM_APC,
            ESCAPE => GROUND,
            ESCAPE_INTERMEDIATE if unit >= 0x30 && unit != 0x7f => GROUND,
            CSI if unit >= 0x40 && unit != 0x7f => GROUND,
            OSC if unit == 0x07 => GROUND,
            _ => mode,
        };
    }
    if mode == OSC {
        return mode;
    }
    let bytes: Vec<u8> = continuation_bytes(ch).collect();
    for (at, byte) in bytes.iter().copied().enumerate() {
        if byte >= 0xa0 {
            continue;
        }
        match byte {
            0x9d => return OSC,
            0x90 => mode = DCS,
            0x9b => mode = CSI,
            0x98 | 0x9e | 0x9f => mode = SOS_PM_APC,
            _ => {
                on_c1_ground(byte, bytes.len() - 1 - at);
                return GROUND;
            }
        }
    }
    mode
}

/// The parser state after `text`, for a terminal that entered it in `state`.
pub fn state_after(mut state: u8, text: &str) -> u8 {
    let mut rest = text;
    if let Some(escape) = text.rfind(ESC) {
        state = ESCAPE;
        rest = &text[escape + 1..];
    }
    for ch in rest.chars() {
        if state == GROUND {
            break;
        }
        state = next_state(state, ch, &mut |_, _| {});
    }
    state
}

/// Byte index in `text` where a terminal that entered it in `state` is back in ground.
pub fn sequence_end(mut state: u8, text: &str) -> usize {
    for (index, ch) in text.char_indices() {
        if state == GROUND {
            return index;
        }
        state = next_state(state, ch, &mut |_, _| {});
    }
    text.len()
}

struct Continuation {
    end: usize,
    control: String,
    replacements: usize,
}

fn scan_snapshot_continuation(mut state: u8, data: &str) -> Continuation {
    let mut control = String::new();
    let mut replacements = 0;
    let mut executed = String::new();
    let mut end = 0;
    for (index, ch) in data.char_indices() {
        if state == GROUND {
            break;
        }
        if state & 7 == CSI && (ch as u32) < 0x10 {
            executed.push(ch);
        }
        state = next_state(state, ch, &mut |byte, remaining| {
            if matches!(byte, 0x84 | 0x85 | 0x88 | 0x8d) {
                control = format!("{ESC}{}", char::from(byte - 0x40));
            }
            replacements = remaining;
        });
        end = index + ch.len_utf8();
    }
    Continuation {
        end,
        control: executed + &control,
        replacements,
    }
}

fn char_boundary_at_or_after(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// The final `max_bytes` of UTF-8 a client retains, outside any sequence the cut went through.
pub fn retained_history(history: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }
    if history.len() <= max_bytes {
        return history.to_owned();
    }
    let start = char_boundary_at_or_after(history, history.len() - max_bytes);
    let retained = &history[start..];
    let state = state_after(GROUND, &history[..start]);
    let scan = scan_snapshot_continuation(state, retained);
    let tail = &retained[scan.end..];
    if scan.replacements == 0 {
        return scan.control + tail;
    }
    let available = max_bytes.saturating_sub(tail.len() + scan.control.len());
    let replacements = "\u{fffd}".repeat(scan.replacements.min(available / 3));
    scan.control + &replacements + tail
}

/// Keeps a whole unfinished trailing sequence when it fits, else reports its parser state.
pub fn retain_snapshot_history(history: &str, max_bytes: usize) -> (String, Option<u8>) {
    let retained = retained_history(history, max_bytes);
    let Some(start) = history.rfind(ESC) else {
        return (retained, None);
    };
    if retained.contains(ESC) {
        return (retained, None);
    }
    let state = state_after(GROUND, &history[start..]);
    if state == GROUND {
        return (retained, None);
    }
    let pending = &history[start..];
    if pending.len() > max_bytes {
        return (retained, Some(state));
    }
    (
        retained_history(&history[..start], max_bytes - pending.len()) + pending,
        None,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistCursor {
    generation: u64,
    offset: u64,
    file_bytes: u64,
}

pub struct PersistUpdate {
    pub data: String,
    pub append: bool,
    pub cursor: PersistCursor,
}

struct Chunk {
    data: String,
    line_breaks: usize,
}

/// The original `BoundedTerminalHistory`: whole lines and bytes bounded, never
/// starting inside a control sequence.
pub struct BoundedHistory {
    max_lines: usize,
    max_bytes: usize,
    chunks: VecDeque<Chunk>,
    byte_length: usize,
    line_breaks: usize,
    last_char: Option<char>,
    sequence_state: u8,
    generation: u64,
    appended: u64,
}

fn count_line_breaks(text: &str) -> usize {
    text.bytes().filter(|byte| *byte == b'\n').count()
}

impl BoundedHistory {
    pub fn new(max_lines: usize, initial: &str, max_bytes: usize) -> Self {
        let mut history = Self {
            max_lines,
            max_bytes,
            chunks: VecDeque::new(),
            byte_length: 0,
            line_breaks: 0,
            last_char: None,
            sequence_state: GROUND,
            generation: 0,
            appended: 0,
        };
        history.append(initial);
        history
    }

    pub fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.appended += text.len() as u64;
        if self.max_bytes == 0 || self.max_lines == 0 {
            self.clear();
            if self.max_bytes > 0 && text.ends_with('\n') {
                self.append_chunk("\n");
            }
            return;
        }
        let mut offset = 0;
        while offset < text.len() {
            let mut end = (offset + MAX_HISTORY_CHUNK_LENGTH).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.append_chunk(&text[offset..end]);
            self.trim();
            offset = end;
        }
    }

    fn append_chunk(&mut self, data: &str) {
        let line_breaks = count_line_breaks(data);
        match self.chunks.back_mut() {
            Some(previous) if previous.data.len() + data.len() <= MAX_HISTORY_CHUNK_LENGTH => {
                previous.data.push_str(data);
                previous.line_breaks += line_breaks;
            }
            _ => self.chunks.push_back(Chunk {
                data: data.to_owned(),
                line_breaks,
            }),
        }
        self.byte_length += data.len();
        self.line_breaks += line_breaks;
        self.last_char = data.chars().next_back();
    }

    fn discard_chunk(&mut self) {
        if let Some(first) = self.chunks.pop_front() {
            self.sequence_state = state_after(self.sequence_state, &first.data);
            self.byte_length -= first.data.len();
            self.line_breaks -= first.line_breaks;
        }
    }

    fn trim_chunk(&mut self, offset: usize) {
        let Some(first) = self.chunks.front_mut() else {
            return;
        };
        if offset >= first.data.len() {
            self.discard_chunk();
            return;
        }
        let dropped: String = first.data.drain(..offset).collect();
        let line_breaks = count_line_breaks(&dropped);
        first.line_breaks -= line_breaks;
        self.sequence_state = state_after(self.sequence_state, &dropped);
        self.byte_length -= dropped.len();
        self.line_breaks -= line_breaks;
    }

    fn trim(&mut self) {
        let trailing_newline = self.last_char == Some('\n');
        let lines = self.line_breaks + usize::from(!trailing_newline);
        let mut lines_to_drop = lines.saturating_sub(self.max_lines);
        while lines_to_drop > 0 {
            let Some(first) = self.chunks.front() else {
                break;
            };
            if first.line_breaks < lines_to_drop {
                lines_to_drop -= first.line_breaks;
                self.discard_chunk();
                continue;
            }
            let offset = first
                .data
                .match_indices('\n')
                .nth(lines_to_drop - 1)
                .map_or(first.data.len(), |(index, _)| index + 1);
            self.trim_chunk(offset);
            lines_to_drop = 0;
        }
        while self.byte_length > self.max_bytes {
            let Some(first) = self.chunks.front() else {
                break;
            };
            let bytes_to_drop = self.byte_length - self.max_bytes;
            if first.data.len() <= bytes_to_drop {
                self.discard_chunk();
                continue;
            }
            let offset = char_boundary_at_or_after(&first.data, bytes_to_drop);
            self.trim_chunk(offset);
        }
        // A cut inside a control sequence would replay the rest of it as text.
        while self.sequence_state != GROUND {
            let Some(first) = self.chunks.front() else {
                break;
            };
            let end = sequence_end(self.sequence_state, &first.data);
            self.trim_chunk(end);
        }
        if self.chunks.is_empty() {
            self.last_char = None;
        }
    }

    pub fn clear(&mut self) {
        self.generation += 1;
        self.appended = 0;
        self.chunks.clear();
        self.byte_length = 0;
        self.line_breaks = 0;
        self.last_char = None;
        self.sequence_state = GROUND;
    }

    pub fn value(&self) -> String {
        let mut value = String::with_capacity(self.byte_length);
        for chunk in &self.chunks {
            value.push_str(&chunk.data);
        }
        value
    }

    /// Appends what is new since `previous` while the file stays under twice the limit.
    pub fn persistence_update(&self, previous: Option<PersistCursor>) -> PersistUpdate {
        let offset = self.appended;
        let tail = previous
            .filter(|cursor| cursor.generation == self.generation)
            .and_then(|cursor| self.tail(offset.checked_sub(cursor.offset)?));
        let append = match (&tail, previous) {
            (Some(data), Some(cursor)) => {
                cursor.file_bytes + data.len() as u64 <= self.max_bytes as u64 * 2
            }
            _ => false,
        };
        let data = match tail {
            Some(data) if append => data,
            _ => self.value(),
        };
        let base = if append {
            previous.map_or(0, |cursor| cursor.file_bytes)
        } else {
            0
        };
        PersistUpdate {
            cursor: PersistCursor {
                generation: self.generation,
                offset,
                file_bytes: base + data.len() as u64,
            },
            data,
            append,
        }
    }

    fn tail(&self, bytes: u64) -> Option<String> {
        let mut remaining = usize::try_from(bytes).ok()?;
        let mut parts = Vec::new();
        for chunk in self.chunks.iter().rev() {
            if remaining == 0 {
                break;
            }
            let start = chunk.data.len().saturating_sub(remaining);
            parts.push(chunk.data.get(start..)?);
            remaining -= chunk.data.len() - start;
        }
        (remaining == 0).then(|| parts.into_iter().rev().collect())
    }
}

/// Bounds an inherited history and appends the resets a cold replay needs.
pub fn neutralize_inherited_history(history: &str, max_lines: usize, max_bytes: usize) -> String {
    let reset_bytes = if history.contains(ESC) {
        INHERITED_INPUT_RESET.len() + "\u{1b}7\u{1b}[?1049l".len()
    } else {
        0
    };
    let lines = if reset_bytes > 0 && history.ends_with('\n') {
        max_lines.saturating_sub(1)
    } else {
        max_lines
    };
    let history =
        BoundedHistory::new(lines, history, max_bytes.saturating_sub(reset_bytes)).value();
    if !history.contains(ESC) {
        return history;
    }
    let mut alternate_screen: Option<u32> = None;
    let bytes = history.as_bytes();
    for (escape, _) in history.match_indices(ESC) {
        let rest = &bytes[escape + 1..];
        if rest.first() == Some(&b'c') {
            alternate_screen = None;
            continue;
        }
        let Some(parameters) = rest.strip_prefix(b"[?") else {
            continue;
        };
        let length = parameters
            .iter()
            .take_while(|byte| byte.is_ascii_digit() || **byte == b';')
            .count();
        let enable = match parameters.get(length) {
            Some(b'h') if length > 0 => true,
            Some(b'l') if length > 0 => false,
            _ => continue,
        };
        for parameter in parameters[..length].split(|byte| *byte == b';') {
            let mode = std::str::from_utf8(parameter)
                .ok()
                .and_then(|value| {
                    if value.is_empty() {
                        Some(0)
                    } else {
                        value.parse().ok()
                    }
                })
                .unwrap_or(u32::MAX);
            if matches!(mode, 47 | 1047 | 1049) {
                alternate_screen = if enable {
                    alternate_screen.or(Some(mode))
                } else {
                    None
                };
            }
        }
    }
    let leave = alternate_screen.map_or_else(String::new, |mode| format!("{ESC}7{ESC}[?{mode}l"));
    history + &leave + INHERITED_INPUT_RESET
}

fn is_csi_final(ch: char) -> bool {
    ('\u{40}'..='\u{7e}').contains(&ch)
}

fn is_cancel(ch: char) -> bool {
    ch == '\u{18}' || ch == '\u{1a}'
}

fn all_in(text: &str, allowed: &str) -> bool {
    text.chars()
        .all(|ch| ch.is_ascii_digit() || allowed.contains(ch))
}

fn should_strip_csi(body: &str, final_byte: char) -> bool {
    match final_byte {
        'n' => true,
        'R' => all_in(body, ";?"),
        'c' => all_in(body, ">=;?"),
        // DECRQM/DECRPM queries; `$` guards preserve setters.
        'p' | 'y' => body
            .strip_suffix('$')
            .is_some_and(|rest| all_in(rest, ";?")),
        'q' => body.strip_prefix('>').is_some_and(|rest| all_in(rest, ";")),
        'u' => body.starts_with('?'),
        _ => false,
    }
}

fn should_strip_dcs(content: &str) -> bool {
    let rest = content
        .strip_prefix(['0', '1'])
        .unwrap_or(content)
        .as_bytes();
    matches!(rest, [b'$' | b'+', b'q' | b'r', ..])
}

fn is_hex_triplet(value: &str, exact_four: bool) -> bool {
    let parts: Vec<&str> = value.split('/').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            let length_ok = if exact_four {
                part.len() == 4
            } else {
                (1..=4).contains(&part.len())
            };
            length_ok && part.chars().all(|ch| ch.is_ascii_hexdigit())
        })
}

fn is_lone_short_rgb_setter(content: &str) -> bool {
    let Some((number, rest)) = content.split_once(';') else {
        return false;
    };
    let Some(color) = rest
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("rgb:"))
        .map(|_| &rest[4..])
    else {
        return false;
    };
    !number.is_empty()
        && number.chars().all(|ch| ch.is_ascii_digit())
        && is_hex_triplet(color, false)
        && !is_hex_triplet(color, true)
}

fn should_strip_osc(content: &str) -> bool {
    let query = ["10;", "11;", "12;"].iter().any(|code| {
        content
            .strip_prefix(code)
            .is_some_and(|rest| rest.starts_with('?') || rest.starts_with("rgb:"))
    });
    query && !is_lone_short_rgb_setter(content)
}

fn is_osc_palette_query(content: &str) -> bool {
    let leading = content.trim_start_matches(|ch: char| (ch as u32) < 0x20);
    if !leading.starts_with('4') || !content.contains('?') {
        return false;
    }
    let cleaned: String = content.chars().filter(|ch| (*ch as u32) >= 0x20).collect();
    let fields: Vec<&str> = cleaned
        .split(';')
        .filter(|field| !field.is_empty())
        .collect();
    let Some((code, pairs)) = fields.split_first() else {
        return false;
    };
    *code == "4"
        && pairs.len() > 1
        && pairs
            .iter()
            .enumerate()
            .all(|(at, field)| at % 2 == 0 || *field == "?")
}

fn strip_string_terminator(value: &str) -> &str {
    if let Some(stripped) = value.strip_suffix(STRING_TERMINATOR) {
        return stripped;
    }
    value.strip_suffix(['\u{7}', '\u{9c}']).unwrap_or(value)
}

struct C1Effect {
    next: String,
    query: bool,
    safe: String,
}

fn c1_effect(ch: char) -> Option<C1Effect> {
    let mut next: Option<String> = None;
    let mut query = false;
    let mut safe = String::new();
    for byte in continuation_bytes(ch) {
        match &mut next {
            Some(next) if next.is_empty() => safe.push('\u{fffd}'),
            Some(next) if next.starts_with("\u{1b}]") => next.push('\u{fffd}'),
            _ => match byte {
                0x9b => next = Some("\u{1b}[".into()),
                0x9d => next = Some("\u{1b}]".into()),
                0x90 => next = Some("\u{1b}P".into()),
                0x98 | 0x9e | 0x9f => next = Some("\u{1b}_".into()),
                0x80..=0x9f => {
                    next = Some(String::new());
                    query = byte == 0x9a;
                    safe = if query || byte == 0x9c {
                        String::new()
                    } else {
                        format!("{ESC}{}", char::from(byte - 0x40))
                    };
                }
                _ => {}
            },
        }
    }
    next.map(|next| C1Effect { next, query, safe })
}

fn char_at(text: &str, index: usize) -> Option<char> {
    text.get(index..)?.chars().next()
}

struct StringEnd {
    end: usize,
    c1: Option<(C1Effect, usize)>,
}

fn find_string_end(input: &str, start: usize, is_osc: bool) -> Option<StringEnd> {
    let mut index = start;
    while let Some(ch) = char_at(input, index) {
        if (is_osc && ch == '\u{7}') || is_cancel(ch) {
            return Some(StringEnd {
                end: index + 1,
                c1: None,
            });
        }
        if ch == ESC {
            let next = input.as_bytes().get(index + 1)?;
            let end = if *next == b'\\' { index + 2 } else { index };
            return Some(StringEnd { end, c1: None });
        }
        let end = index + ch.len_utf8();
        if (ch as u32) >= 0x80
            && !is_osc
            && let Some(effect) = c1_effect(ch)
        {
            return Some(StringEnd {
                end,
                c1: Some((effect, index)),
            });
        }
        index = end;
    }
    None
}

fn find_escape_sequence_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut cursor = start;
    while cursor < bytes.len() && (0x20..=0x2f).contains(&bytes[cursor]) {
        cursor += 1;
    }
    let byte = *bytes.get(cursor)?;
    if byte == 0x1b {
        return Some(cursor);
    }
    if (0x30..=0x7e).contains(&byte) {
        return Some(cursor + 1);
    }
    Some(start + char_at(input, start).map_or(1, char::len_utf8))
}

fn keep_chars(text: &str, keep: impl Fn(u32) -> bool) -> String {
    text.chars().filter(|ch| keep(*ch as u32)).collect()
}

/// History leaves out the sequence the terminal is still inside; a snapshot replays it.
pub fn unfinished_sequence_replay(held: &str) -> String {
    if let Some(rest) = held.strip_prefix(OVERSIZED_SEQUENCE) {
        return rest.to_owned();
    }
    if held.chars().count() <= MAX_SNAPSHOT_SEQUENCE_LENGTH {
        return held.to_owned();
    }
    let introducer = held.get(..2).unwrap_or(held);
    let tail = if held.ends_with(ESC) { "\u{1b}" } else { "" };
    if introducer == "\u{1b}[" {
        let raw = keep_chars(&held[2..held.len() - tail.len()], |code| {
            (0x01..=0x0f).contains(&code) || (0x20..=0x3f).contains(&code)
        });
        let mut body = String::with_capacity(raw.len());
        for ch in raw.chars() {
            if !(ch == '\r' && body.ends_with('\r')) {
                body.push(ch);
            }
        }
        let budget = MAX_SNAPSHOT_SEQUENCE_LENGTH - introducer.len() - tail.len();
        if body.len() <= budget {
            return format!("{introducer}{body}{tail}");
        }
        let parameters = keep_chars(&body, |code| (0x20..=0x3f).contains(&code));
        let replay_parameters = if parameters.len() <= budget {
            parameters
        } else {
            String::new()
        };
        let controls = keep_chars(&body, |code| (0x01..=0x0f).contains(&code));
        let skip = controls
            .len()
            .saturating_sub(budget - replay_parameters.len());
        return format!("{introducer}{replay_parameters}{}{tail}", &controls[skip..]);
    }
    format!("{introducer}{tail}")
}

/// Splits PTY output into history text and the unfinished sequence still held.
pub fn sanitize_chunk(pending: &str, data: &str) -> (String, String) {
    if pending.is_empty() && !data.contains(ESC) {
        return (data.to_owned(), String::new());
    }
    let resumes_oversized = pending.starts_with(OVERSIZED_SEQUENCE);
    let held = if resumes_oversized {
        &pending[1..]
    } else {
        pending
    };
    let input = format!("{held}{data}");
    // Only the held text's final character can begin an end split across chunks.
    let pending_scan_start = held
        .char_indices()
        .next_back()
        .map_or(0, |(index, _)| index);
    let mut visible = String::new();
    let mut index = 0;
    let mut c1_introducer = String::new();

    while index < input.len() {
        let ch = char_at(&input, index).unwrap_or('\0');
        if c1_introducer.is_empty() && ch != ESC {
            let next = input[index + ch.len_utf8()..]
                .find(ESC)
                .map_or(input.len(), |at| at + index + ch.len_utf8());
            visible.push_str(&input[index..next]);
            index = next;
            continue;
        }
        let prefix = std::mem::take(&mut c1_introducer);
        let oversized = resumes_oversized && index == 0;
        let content_start = if prefix.is_empty() { index + 2 } else { index };
        let next_byte = if prefix.is_empty() {
            input.as_bytes().get(index + 1).copied()
        } else {
            prefix.as_bytes().get(1).copied()
        };
        let Some(next_byte) = next_byte else {
            return (visible, input[index..].to_owned());
        };

        if next_byte == b'[' {
            let mut cursor = if index == 0 {
                content_start.max(pending_scan_start)
            } else {
                content_start
            };
            let executed =
                |cursor: usize| keep_chars(&input[content_start..cursor], |code| code < 0x10);
            let mut finished = false;
            while let Some(current) = char_at(&input, cursor) {
                let cancelled = is_cancel(current);
                if cancelled || is_csi_final(current) {
                    let body = keep_chars(&input[content_start..cursor], |code| {
                        (0x20..=0x7e).contains(&code)
                    });
                    if !oversized && (cancelled || !should_strip_csi(&body, current)) {
                        visible.push_str(&prefix);
                        visible.push_str(&input[index..=cursor]);
                    } else {
                        visible.push_str(&executed(cursor));
                    }
                    index = cursor + 1;
                    finished = true;
                    break;
                }
                let end = cursor + current.len_utf8();
                if (current as u32) >= 0x80 {
                    if let Some(c1) = c1_effect(current) {
                        if !oversized && c1.next.is_empty() && !c1.query {
                            visible.push_str(&prefix);
                            visible.push_str(&input[index..end]);
                        } else {
                            visible.push_str(&executed(cursor));
                            visible.push_str(&c1.safe);
                        }
                        c1_introducer = c1.next;
                        index = end;
                        finished = true;
                        break;
                    }
                    cursor = end;
                    continue;
                }
                if current == ESC {
                    visible.push_str(&executed(cursor));
                    index = cursor;
                    finished = true;
                    break;
                }
                cursor = end;
            }
            if !finished {
                let unfinished = format!("{prefix}{}", &input[index..]);
                if oversized || unfinished.len() > MAX_HELD_SEQUENCE_LENGTH {
                    if !oversized {
                        visible.push_str(STRING_TERMINATOR);
                    }
                    visible.push_str(&executed(input.len()));
                    return (visible, format!("{OVERSIZED_SEQUENCE}\u{1b}["));
                }
                return (visible, unfinished);
            }
            continue;
        }

        if matches!(next_byte, b']' | b'P' | b'^' | b'_') {
            let is_osc = next_byte == b']';
            let Some(StringEnd { end, c1 }) =
                find_string_end(&input, content_start.max(pending_scan_start), is_osc)
            else {
                let unfinished = format!("{prefix}{}", &input[index..]);
                if oversized || unfinished.len() > MAX_HELD_SEQUENCE_LENGTH {
                    if !oversized {
                        visible.push_str(STRING_TERMINATOR);
                    }
                    let end_start = if unfinished.ends_with(ESC) {
                        "\u{1b}"
                    } else {
                        ""
                    };
                    return (
                        visible,
                        format!("{OVERSIZED_SEQUENCE}{}{end_start}", &unfinished[..2]),
                    );
                }
                return (visible, unfinished);
            };
            let content_end = c1.as_ref().map_or(end, |(_, at)| *at);
            let raw_content = format!(
                "{}{}",
                prefix.get(2..).unwrap_or(""),
                input.get(content_start..content_end).unwrap_or("")
            );
            let content = strip_string_terminator(&raw_content);
            let whole = &input[index..end];
            if !oversized
                && is_osc
                && is_osc_palette_query(content)
                && (whole.ends_with(['\u{7}', '\u{18}', '\u{1a}'])
                    || whole.ends_with(STRING_TERMINATOR))
            {
                visible.push_str(STRING_TERMINATOR);
                index = end;
                continue;
            }
            let strip = oversized
                || (is_osc && should_strip_osc(content))
                || (next_byte == b'P' && should_strip_dcs(content));
            match c1 {
                Some((effect, at)) if strip || !effect.next.is_empty() || effect.query => {
                    if !strip {
                        visible.push_str(&prefix);
                        visible.push_str(&input[index..at]);
                        visible.push('\u{9c}');
                    }
                    visible.push_str(&effect.safe);
                    c1_introducer = effect.next;
                }
                _ if !strip => {
                    visible.push_str(&prefix);
                    visible.push_str(whole);
                }
                _ => {}
            }
            index = end;
            continue;
        }

        let Some(end) = find_escape_sequence_end(&input, index + 1) else {
            let held: String = input[index..]
                .chars()
                .take(MAX_HELD_ESCAPE_LENGTH)
                .collect();
            return (visible, held);
        };
        // ESC Z (DECID) is the legacy primary device attributes query.
        if next_byte != b'Z' {
            visible.push_str(&input[index..end]);
        }
        index = end;
    }
    (visible, c1_introducer)
}

/// The snapshot's replayable history and, when a client can skip it, the omitted sequence's state.
pub fn snapshot_history(history: &str, held: &str, supports_state: bool) -> (String, Option<u8>) {
    let oversized = held.starts_with(OVERSIZED_SEQUENCE);
    if !supports_state
        || (!oversized
            && (held.chars().count() <= MAX_SNAPSHOT_SEQUENCE_LENGTH
                || held.starts_with("\u{1b}[")))
    {
        return (
            format!("{history}{}", unfinished_sequence_replay(held)),
            None,
        );
    }
    let state = state_after(GROUND, if oversized { &held[1..] } else { held });
    let closed = if state_after(GROUND, history) == GROUND {
        history.to_owned()
    } else {
        format!("{history}{STRING_TERMINATOR}")
    };
    (closed, (state != GROUND).then_some(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_the_last_lines() {
        let mut history = BoundedHistory::new(2, "", DEFAULT_HISTORY_BYTE_LIMIT);
        history.append("one\ntwo\nthree\n");
        assert_eq!(history.value(), "two\nthree\n");
        history.append("four");
        assert_eq!(history.value(), "three\nfour");
    }

    #[test]
    fn history_byte_cut_skips_a_split_sequence() {
        let mut history = BoundedHistory::new(100, "", 8);
        history.append("ab\u{1b}[31mxyz");
        assert_eq!(history.value(), "\u{1b}[31mxyz");
        let mut history = BoundedHistory::new(100, "", 7);
        history.append("ab\u{1b}[31mxyz");
        // Dropping "ab\x1b" would leave "[31m" to print as text, so the cut moves past it.
        assert_eq!(history.value(), "xyz");
    }

    #[test]
    fn bounded_persistence_never_replays_an_evicted_control_tail_or_partial_scalar() {
        // The pinned manager's history retains a parser state across physical
        // chunks, aligns byte cuts to scalar boundaries, and rewrites when a
        // reader cursor can no longer be satisfied by the retained suffix.
        const MAX_BYTES: usize = 6;
        let mut history = BoundedHistory::new(3, "old\n", MAX_BYTES);
        let original = history.persistence_update(None);
        assert_eq!(original.data, "old\n");

        // Start an OSC and force its introducer and its remaining bytes out of
        // several chunks. Position a four-byte scalar across the nominal
        // internal chunk boundary; the separately appended terminator arrives
        // only after every byte of this first append has been dropped.
        let osc = format!(
            "\u{1b}]0;{}🦀{}",
            "x".repeat(MAX_HISTORY_CHUNK_LENGTH - 5),
            "y".repeat(MAX_HISTORY_CHUNK_LENGTH + 1),
        );
        history.append(&osc);
        assert_eq!(history.value(), "");
        assert_eq!(history.sequence_state, OSC);
        let dropped = history.persistence_update(Some(original.cursor));
        assert!(!dropped.append);
        assert_eq!(dropped.data, "");

        // The nominal last six bytes begin inside 🦀. Replay must discard
        // that entire scalar without admitting the OSC tail or a replacement.
        history.append("hidden\u{7}A🦀é\n");
        assert_eq!(history.sequence_state, GROUND);
        assert_eq!(history.value(), "é\n");
        let compacted = history.persistence_update(Some(dropped.cursor));
        assert!(!compacted.append);
        assert_eq!(compacted.data, "é\n");
        assert_eq!(
            BoundedHistory::new(3, &compacted.data, MAX_BYTES).value(),
            history.value()
        );

        history.append("界");
        let delta = history.persistence_update(Some(compacted.cursor));
        assert!(delta.append);
        assert_eq!(delta.data, "界");
        assert_eq!(history.value(), "é\n界");
        assert_eq!(delta.cursor.file_bytes, MAX_BYTES as u64);
    }

    #[test]
    fn sanitizer_strips_queries_and_holds_unfinished_sequences() {
        let (visible, pending) =
            sanitize_chunk("", "a\u{1b}[6nb\u{1b}[31mc\u{1b}]11;?\u{7}d\u{1b}[3");
        assert_eq!(visible, "ab\u{1b}[31mcd");
        assert_eq!(pending, "\u{1b}[3");
        let (visible, pending) = sanitize_chunk(&pending, "2me");
        assert_eq!(visible, "\u{1b}[32me");
        assert_eq!(pending, "");
    }

    #[test]
    fn retained_history_cuts_outside_sequences() {
        assert_eq!(retained_history("abc\u{1b}[31mdef", 6), "def");
        assert_eq!(retained_history("éé", 3), "é");
        assert_eq!(retained_history("abc", 0), "");
    }

    #[test]
    fn retain_snapshot_keeps_a_pending_sequence_or_reports_state() {
        let history = format!("{}\u{1b}]0;title", "x".repeat(20));
        let (kept, state) = retain_snapshot_history(&history, 12);
        assert_eq!((kept.as_str(), state), ("xxx\u{1b}]0;title", None));
        let (kept, state) = retain_snapshot_history(&history, 4);
        assert_eq!((kept.as_str(), state), ("", Some(OSC)));
    }

    #[test]
    fn persistence_appends_until_the_file_doubles() {
        let mut history = BoundedHistory::new(100, "ab", 4);
        let first = history.persistence_update(None);
        assert!(!first.append);
        assert_eq!(first.data, "ab");
        history.append("cd");
        let second = history.persistence_update(Some(first.cursor));
        assert!(second.append);
        assert_eq!(second.data, "cd");
        let mut cursor = second.cursor;
        for (output, append, data) in [
            ("ef", true, "ef"),
            ("gh", true, "gh"),
            // The file would pass twice the limit, so it is rewritten.
            ("i", false, "fghi"),
            // More output than the retained window also replaces the file.
            ("jklmno", false, "lmno"),
        ] {
            history.append(output);
            let update = history.persistence_update(Some(cursor));
            assert_eq!(
                (update.append, update.data.as_str()),
                (append, data),
                "{output}"
            );
            cursor = update.cursor;
        }
    }

    #[test]
    fn persisted_history_restores_across_compactions() {
        // Ported from the original "restores bounded history across append compaction" test.
        let max_bytes = 64;
        let mut history = BoundedHistory::new(3, "", max_bytes);
        let mut cursor = None;
        let mut persisted = String::new();
        let mut compactions = 0;
        let mut flush = |history: &BoundedHistory| {
            let update = history.persistence_update(cursor);
            if update.append {
                persisted.push_str(&update.data);
            } else {
                compactions += 1;
                persisted = update.data;
            }
            cursor = Some(update.cursor);
            assert!(persisted.len() <= max_bytes * 2);
            assert_eq!(
                BoundedHistory::new(3, &persisted, max_bytes).value(),
                history.value()
            );
            persisted.clone()
        };
        for index in 0..100 {
            history.append(&format!("line {index} \u{540d}\n"));
            flush(&history);
        }
        history.clear();
        assert_eq!(flush(&history), "");
        history.append(&"z".repeat(max_bytes * 3));
        assert_eq!(flush(&history), "z".repeat(max_bytes));
        assert!((2..50).contains(&compactions), "{compactions} compactions");
    }

    #[test]
    fn inherited_history_leaves_the_alternate_screen() {
        let neutralized = neutralize_inherited_history("\u{1b}[?1049hvim", 100, 4096);
        assert!(neutralized.starts_with("\u{1b}[?1049hvim\u{1b}7\u{1b}[?1049l"));
        assert!(neutralized.ends_with(INHERITED_INPUT_RESET));
        assert_eq!(
            neutralize_inherited_history("plain\n", 100, 4096),
            "plain\n"
        );
    }
}
