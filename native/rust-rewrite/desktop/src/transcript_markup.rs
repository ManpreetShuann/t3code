//! Inert transcript markup for the preview. Pinned ChatMarkdown.tsx delegates
//! fenced code to MarkdownCodeBlock and renders heading/list/table nodes through the
//! web renderer. This subset formats bounded blocks and simple inline spans.
//! It has no syntax highlighting, embeds, or link activation, and it never
//! interprets raw HTML.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, FontStyle, FontWeight, IntoElement, StyledText, Window, div, prelude::*, px,
    rems, rgb, rgba,
};

use crate::appearance::Palette;

const MAX_MARKUP_BYTES: usize = 64 * 1024;
const MAX_MARKUP_LINES: usize = 256;
const MAX_INLINE_BYTES: usize = 4096;
const MAX_INLINE_DELIMITERS: usize = 128;
const MAX_INLINE_LINK_LABELS: usize = 16;
const MAX_TABLE_COLUMNS: usize = 12;
const MAX_FENCE_META_BYTES: usize = 512;
const MAX_FENCE_TITLE_BYTES: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alignment {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuoteAlert {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl QuoteAlert {
    // Match the pinned remarkGithubAlerts marker on its own first line.
    // A label is presentation only, not a trusted system or provider alert.
    fn parse(marker: &str) -> Option<Self> {
        let kind = marker.strip_prefix("[!")?.strip_suffix(']')?;
        [
            ("NOTE", Self::Note),
            ("TIP", Self::Tip),
            ("IMPORTANT", Self::Important),
            ("WARNING", Self::Warning),
            ("CAUTION", Self::Caution),
        ]
        .into_iter()
        .find_map(|(name, alert)| kind.eq_ignore_ascii_case(name).then_some(alert))
    }

    fn presentation(self, palette: Palette) -> (&'static str, u32) {
        match self {
            Self::Note => ("Note", palette.info),
            Self::Tip => ("Tip", palette.positive),
            Self::Important => ("Important", palette.action),
            Self::Warning => ("Warning", palette.warning),
            Self::Caution => ("Caution", palette.error),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Block<'a> {
    Text(&'a str),
    Blank,
    Divider,
    Quote {
        alert: Option<QuoteAlert>,
        lines: Vec<&'a str>,
    },
    Heading {
        level: usize,
        text: &'a str,
    },
    ListItem {
        marker: &'a str,
        text: &'a str,
    },
    TaskItem {
        marker: &'a str,
        checked: bool,
        text: &'a str,
    },
    Table {
        header: Vec<&'a str>,
        alignments: Vec<Alignment>,
        rows: Vec<Vec<&'a str>>,
    },
    Code {
        language: Option<&'a str>,
        title: Option<&'a str>,
        lines: Vec<&'a str>,
    },
}

fn left_indented(line: &str) -> Option<(&str, usize)> {
    let rest = line.trim_start_matches(' ');
    let indent = line.len() - rest.len();
    (indent <= 3).then_some((rest, indent))
}

fn marker_run(line: &str, marker: u8) -> usize {
    line.bytes().take_while(|byte| *byte == marker).count()
}

fn fence(line: &str) -> Option<(usize, u8, usize, &str)> {
    let (rest, indent) = left_indented(line)?;
    let marker = *rest.as_bytes().first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let count = marker_run(rest, marker);
    let info = rest[count..].trim();
    (count >= 3 && !(marker == b'`' && info.contains('`'))).then_some((indent, marker, count, info))
}

fn closes_fence(line: &str, marker: u8, count: usize) -> bool {
    left_indented(line).is_some_and(|(rest, _)| {
        let end = marker_run(rest, marker);
        end >= count && rest[end..].trim().is_empty()
    })
}

// Matches the original header's title/file/filename and bare filename
// forms for bounded, display-safe metadata. A title remains inert text;
// it is never resolved as a path or added to the clipboard payload.
fn fence_title(meta: &str) -> Option<&str> {
    if meta.len() > MAX_FENCE_META_BYTES {
        return None;
    }
    let safe = |title: &str| {
        !title.trim().is_empty()
            && title.len() <= MAX_FENCE_TITLE_BYTES
            && !title.chars().any(|ch| {
                ch.is_control()
                    || matches!(
                        ch,
                        '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                            | '\u{2060}'..='\u{206f}' | '\u{feff}'
                    )
            })
    };
    for (index, ch) in meta.char_indices() {
        if ch.is_whitespace()
            || meta[..index]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace())
        {
            continue;
        }
        let Some((key, rest)) = meta[index..].split_once('=') else {
            continue;
        };
        if !["title", "file", "filename"]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let first = rest.chars().next()?;
        let title = if matches!(first, '"' | '\'') {
            let (quoted, _) = rest[1..].split_once(first)?;
            quoted
        } else {
            rest.split_whitespace()
                .next()
                .filter(|_| !first.is_whitespace())?
        };
        return safe(title).then_some(title);
    }
    meta.split_whitespace().find(|candidate| {
        safe(candidate)
            && candidate.rsplit_once('.').is_some_and(|(stem, extension)| {
                stem.as_bytes()
                    .first()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || b"_@".contains(c))
                    && stem
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_@./-".contains(&c))
                    && !extension.is_empty()
                    && extension.bytes().all(|c| c.is_ascii_alphanumeric())
            })
    })
}

/// CommonMark thematic breaks use three or more matching marks with
/// optional ASCII spaces or tabs; shorter or mixed runs remain prose.
fn thematic_break(rest: &str) -> bool {
    let mut marks = rest.bytes().filter(|byte| !matches!(byte, b' ' | b'\t'));
    let Some(marker @ (b'-' | b'*' | b'_')) = marks.next() else {
        return false;
    };
    if marks.next() != Some(marker) || marks.next() != Some(marker) {
        return false;
    }
    marks.all(|other| other == marker)
}

fn setext_level(line: &str) -> Option<usize> {
    let (rest, _) = left_indented(line)?;
    let underline = rest.trim_end_matches([' ', '\t']);
    let first = *underline.as_bytes().first()?;
    if !underline.bytes().all(|byte| byte == first) {
        return None;
    }
    match first {
        b'=' => Some(1),
        b'-' => Some(2),
        _ => None,
    }
}

/// CommonMark trims a trailing hash run only when whitespace separates it
/// from the heading label. Glued, escaped or followed hashes remain text.
fn atx_label(text: &str) -> &str {
    let text = text.trim_end_matches([' ', '\t']);
    let before_hashes = text.trim_end_matches('#');
    if before_hashes.len() < text.len() && before_hashes.ends_with([' ', '\t']) {
        before_hashes.trim_matches([' ', '\t'])
    } else {
        text.trim_start_matches([' ', '\t'])
    }
}

fn block_line(line: &str) -> Block<'_> {
    let Some((rest, _)) = left_indented(line) else {
        return Block::Text(line);
    };
    if rest.trim().is_empty() {
        return Block::Blank;
    }
    if !rest.starts_with('\t') && thematic_break(rest) {
        return Block::Divider;
    }
    let heading = marker_run(rest, b'#');
    if (1..=6).contains(&heading)
        && let Some(text) = rest[heading..].strip_prefix([' ', '\t'])
        && !text.trim().is_empty()
    {
        return Block::Heading {
            level: heading,
            text: atx_label(&rest[heading..]),
        };
    }
    let digits = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    let marker_len = match rest.as_bytes().first() {
        Some(b'-' | b'*' | b'+') => 1,
        _ if (1..=9).contains(&digits)
            && matches!(rest.as_bytes().get(digits), Some(b'.' | b')')) =>
        {
            digits + 1
        }
        _ => 0,
    };
    if marker_len != 0
        && let Some(text) = rest[marker_len..].strip_prefix([' ', '\t'])
        && !text.trim().is_empty()
    {
        let marker = &rest[..marker_len];
        let text = text.trim_start_matches([' ', '\t']);
        if let Some((checked, label)) = task_marker(text) {
            return Block::TaskItem {
                marker,
                checked,
                text: label,
            };
        }
        return Block::ListItem {
            marker,
            text: text.trim_start(),
        };
    }
    Block::Text(line)
}

/// One explicitly marked quote row. Nested quote markers and unmarked
/// continuation lines are unsupported and stay as separate literal text.
fn quote_remainder(line: &str) -> Option<&str> {
    let (rest, _) = left_indented(line)?;
    rest.strip_prefix('>')
}

fn quote_line(line: &str) -> Option<&str> {
    let rest = quote_remainder(line)?;
    let text = rest.strip_prefix([' ', '\t']).unwrap_or(rest);
    (!text.trim_start_matches([' ', '\t']).starts_with('>')).then_some(text)
}

/// Only leading GFM task markers in supported list items; never an action.
fn task_marker(text: &str) -> Option<(bool, &str)> {
    let (checked, rest) = match text.as_bytes() {
        [b'[', b'x' | b'X', b']', ..] => (true, &text[3..]),
        [b'[', b' ' | b'\t', b']', ..] => (false, &text[3..]),
        _ => return None,
    };
    // An unfinished marker or a marker glued to the label is not a checkbox.
    let label = rest
        .strip_prefix([' ', '\t'])?
        .trim_start_matches([' ', '\t']);
    (!label.trim().is_empty()).then_some((checked, label))
}

/// Recognize pipe rows with at most three spaces of indentation. Escaped
/// pipes are not column separators. A prose line without pipes ends a table
/// in this subset rather than being silently absorbed as a single cell.
fn table_cells(line: &str) -> Option<Vec<&str>> {
    let (rest, _) = left_indented(line)?;
    let line = rest.trim_end();
    let mut offsets = line
        .bytes()
        .enumerate()
        .filter_map(|(i, ch)| (ch == b'|' && !escaped(line, i)).then_some(i))
        .peekable();
    offsets.peek()?;
    let mut cells = Vec::new();
    let mut start = 0;
    for pipe in offsets {
        if pipe != 0 {
            cells.push(line[start..pipe].trim());
            if cells.len() > MAX_TABLE_COLUMNS {
                return None;
            }
        }
        start = pipe + 1;
    }
    if start < line.len() {
        cells.push(line[start..].trim());
    }
    (!cells.is_empty() && cells.len() <= MAX_TABLE_COLUMNS).then_some(cells)
}

fn table_alignment(cell: &str) -> Option<Alignment> {
    let left = cell.starts_with(':');
    let right = cell.ends_with(':');
    let dashes = cell.strip_prefix(':').unwrap_or(cell);
    let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
    if dashes.is_empty() || !dashes.bytes().all(|byte| byte == b'-') {
        return None;
    }
    Some(match (left, right) {
        (true, true) => Alignment::Center,
        (false, true) => Alignment::Right,
        _ => Alignment::Left,
    })
}

fn parse(input: &str) -> Vec<Block<'_>> {
    if input.len() > MAX_MARKUP_BYTES
        || input.lines().take(MAX_MARKUP_LINES + 1).count() > MAX_MARKUP_LINES
    {
        return vec![Block::Text(input)];
    }

    let mut blocks = Vec::new();
    let mut lines = input.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((indent, marker, count, info)) = fence(line) else {
            if let Some(first) = quote_line(line) {
                let alert = QuoteAlert::parse(first);
                let mut quoted = Vec::new();
                if alert.is_none() {
                    quoted.push(first);
                }
                while let Some(text) = lines.peek().and_then(|line| quote_line(line)) {
                    quoted.push(text);
                    lines.next();
                }
                blocks.push(Block::Quote {
                    alert,
                    lines: quoted,
                });
                continue;
            }
            if quote_remainder(line).is_some() {
                blocks.push(Block::Text(line));
                continue;
            }
            let block = block_line(line);
            if matches!(block, Block::Text(_))
                && let Some((label, _)) = left_indented(line)
                && !label.starts_with('\t')
                && let Some(level) = lines.peek().and_then(|line| setext_level(line))
                && setext_level(line).is_none()
            {
                let underline = lines.next().expect("peeked underline");
                if matches!(blocks.last(), Some(Block::Text(_))) {
                    // Multi-line Setext paragraphs are not coalesced here.
                    // Keep the source instead of mislabeling its last line.
                    blocks.extend([block, Block::Text(underline)]);
                } else {
                    blocks.push(Block::Heading {
                        level,
                        text: label.trim(),
                    });
                }
            } else if matches!(block, Block::Text(_))
                && let Some(header) = table_cells(line)
                && let Some(delimiter) = lines.peek().and_then(|line| table_cells(line))
                && header.len() == delimiter.len()
                && let Some(alignments) = delimiter
                    .into_iter()
                    .map(table_alignment)
                    .collect::<Option<Vec<_>>>()
            {
                lines.next();
                let mut rows = Vec::new();
                while let Some(line) = lines.peek() {
                    if fence(line).is_some()
                        || quote_remainder(line).is_some()
                        || !matches!(block_line(line), Block::Text(_))
                    {
                        break;
                    }
                    let Some(mut row) = table_cells(line) else {
                        break;
                    };
                    row.resize(header.len(), "");
                    rows.push(row);
                    lines.next();
                }
                blocks.push(Block::Table {
                    header,
                    alignments,
                    rows,
                });
            } else {
                blocks.push(block);
            }
            continue;
        };
        let (label, meta) = info
            .split_once(char::is_whitespace)
            .map_or((info, ""), |(label, meta)| (label, meta.trim_start()));
        let language = Some(label).filter(|label| {
            !label.is_empty()
                && label.len() <= 24
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_+-#.".contains(&byte))
        });
        let mut code = Vec::new();
        for line in lines.by_ref() {
            if closes_fence(line, marker, count) {
                break;
            }
            // Remove at most the opener indentation, keeping literal code padding.
            let spaces = line
                .bytes()
                .take(indent)
                .take_while(|byte| *byte == b' ')
                .count();
            code.push(&line[spaces..]);
        }
        blocks.push(Block::Code {
            language,
            title: fence_title(meta),
            lines: code,
        });
    }
    blocks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineStyle {
    Plain,
    Code,
    Strong,
    Emphasis,
    Strike,
}

#[derive(Debug, PartialEq, Eq)]
struct Span<'a> {
    text: &'a str,
    style: InlineStyle,
}

fn literal_inline(text: &str) -> Vec<Span<'_>> {
    vec![Span {
        text,
        style: InlineStyle::Plain,
    }]
}

fn escaped(text: &str, offset: usize) -> bool {
    text.as_bytes()[..offset]
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        != 0
}

fn closing_delimiter(
    text: &str,
    from: usize,
    byte: u8,
    count: usize,
    style: InlineStyle,
) -> Option<usize> {
    let mut position = from;
    while let Some(next) = text.as_bytes()[position..]
        .iter()
        .position(|value| *value == byte)
    {
        let start = position + next;
        let run = marker_run(&text[start..], byte);
        position = start + run;
        if run != count || start == from {
            continue;
        }
        if style == InlineStyle::Code {
            // Backslashes inside code spans are literal.
            return Some(start);
        }
        let before = text[..start].chars().next_back()?;
        let after = text[position..].chars().next();
        if !escaped(text, start)
            && !before.is_whitespace()
            && !(byte == b'_' && after.is_some_and(char::is_alphanumeric))
        {
            return Some(start);
        }
    }
    None
}

/// Render a simple inline external-link label as normal text. Drop the
/// destination entirely; it never reaches a widget, click handler or URL parser.
/// Images, local file links, thread links, references, escaped/nested syntax and
/// partially streamed expressions remain literal.
fn inline_link_labels(text: &str) -> Option<Vec<Span<'_>>> {
    if text.contains(['\\', '`']) {
        return None;
    }
    let mut remaining = text;
    let mut spans = Vec::new();
    let mut count = 0;
    while let Some(open) = remaining.find('[') {
        let before = &remaining[..open];
        if before.ends_with('!') || before.contains(']') || count == MAX_INLINE_LINK_LABELS {
            return None;
        }
        let (label, rest) = remaining[open + 1..].split_once("](")?;
        if label.trim().is_empty()
            || label.contains(['[', ']', '*', '_', '~'])
            || label.chars().any(char::is_control)
        {
            return None;
        }
        let (destination, rest) = rest.split_once(')')?;
        let target = destination
            .strip_prefix("https://")
            .or_else(|| destination.strip_prefix("http://"))?;
        if !target
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            || !target.bytes().all(|byte| {
                byte.is_ascii_graphic()
                    && !matches!(byte, b'(' | b'[' | b']' | b'"' | b'\'' | b'@' | b'>')
            })
        {
            return None;
        }
        if !before.is_empty() {
            spans.push(Span {
                text: before,
                style: InlineStyle::Plain,
            });
        }
        spans.push(Span {
            text: label,
            style: InlineStyle::Plain,
        });
        remaining = rest;
        count += 1;
    }
    if remaining.contains(']') {
        return None;
    }
    if !remaining.is_empty() {
        spans.push(Span {
            text: remaining,
            style: InlineStyle::Plain,
        });
    }
    Some(spans)
}

fn inline(text: &str) -> Vec<Span<'_>> {
    if text.len() > MAX_INLINE_BYTES || text.contains(['\n', '<']) {
        return literal_inline(text);
    }
    if text.contains('[') {
        return inline_link_labels(text).unwrap_or_else(|| literal_inline(text));
    }
    if text.contains("://") {
        return literal_inline(text);
    }
    let mut spans = Vec::new();
    let mut start = 0;
    let mut cursor = 0;
    let mut attempts = 0;
    let bytes = text.as_bytes();
    while cursor < bytes.len() {
        let byte = bytes[cursor];
        if byte == b'\\' && bytes.get(cursor + 1).is_some_and(u8::is_ascii_punctuation) {
            if start < cursor {
                spans.push(Span {
                    text: &text[start..cursor],
                    style: InlineStyle::Plain,
                });
            }
            // Keep the escaped punctuation in the next plain segment.
            start = cursor + 1;
            cursor += 2;
            continue;
        }
        if !matches!(byte, b'`' | b'*' | b'_' | b'~') {
            cursor += 1;
            continue;
        }
        attempts += 1;
        if attempts > MAX_INLINE_DELIMITERS {
            return literal_inline(text);
        }
        let opener = cursor;
        let count = marker_run(&text[opener..], byte);
        cursor += count;
        let style = match (byte, count) {
            (b'`', 1..=8) => InlineStyle::Code,
            (b'*' | b'_', 2) => InlineStyle::Strong,
            (b'*' | b'_', 1) => InlineStyle::Emphasis,
            // The pinned assistant parser sets singleTilde, unlike user messages.
            (b'~', 1..=2) => InlineStyle::Strike,
            _ => continue,
        };
        if style != InlineStyle::Code
            && (text[cursor..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
                || byte == b'_'
                    && text[..opener]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric))
        {
            continue;
        }
        let Some(close) = closing_delimiter(text, cursor, byte, count, style) else {
            continue;
        };
        if start < opener {
            spans.push(Span {
                text: &text[start..opener],
                style: InlineStyle::Plain,
            });
        }
        spans.push(Span {
            text: &text[cursor..close],
            style,
        });
        cursor = close + count;
        start = cursor;
    }
    if start < text.len() || spans.is_empty() {
        spans.push(Span {
            text: &text[start..],
            style: InlineStyle::Plain,
        });
    }
    spans
}

#[derive(IntoElement)]
struct InlineLine(String, u32);

impl RenderOnce for InlineLine {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let spans = inline(&self.0);
        let default = window.text_style();
        let mut text = String::with_capacity(self.0.len());
        let runs = spans
            .into_iter()
            .filter(|span| !span.text.is_empty())
            .map(|span| {
                text.push_str(span.text);
                let mut run = default.to_run(span.text.len());
                match span.style {
                    InlineStyle::Plain => {}
                    InlineStyle::Code => {
                        run.font.family = "monospace".into();
                        run.background_color = Some(rgb(self.1).into());
                    }
                    InlineStyle::Strong => run.font.weight = FontWeight::BOLD,
                    InlineStyle::Emphasis => run.font.style = FontStyle::Italic,
                    InlineStyle::Strike => {
                        run.strikethrough = Some(gpui::StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        });
                    }
                }
                run
            })
            .collect();
        StyledText::new(text).with_runs(runs)
    }
}

fn code_payload(lines: &[&str]) -> String {
    // The reference copies rendered code minus one terminal newline, not the
    // fence/label. Joining already normalized parser rows has that behavior,
    // keeping an explicit blank final row and every interior space/tab.
    lines.join("\n")
}

/// Build an explicit pointer action. A rendered row does not write to the
/// clipboard, and a press/release across different controls must not copy.
fn clipboard_button(payload: String, label: &'static str, palette: Palette) -> impl IntoElement {
    let pressed = Rc::new(Cell::new(false));
    let down = pressed.clone();
    let pointer = pressed.clone();
    div()
        .px_2()
        .py_1()
        .rounded_sm()
        .text_xs()
        .text_color(rgb(palette.foreground))
        .cursor_pointer()
        .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
            down.set(true);
            cx.stop_propagation();
        })
        .on_mouse_up_out(gpui::MouseButton::Left, move |_, _, _| pressed.set(false))
        .on_mouse_up(gpui::MouseButton::Left, move |_, _, cx| {
            if pointer.replace(false) {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(payload.clone()));
                cx.stop_propagation();
            }
        })
        .child(label)
}

fn code_block(
    language: Option<&str>,
    title: Option<&str>,
    lines: &[&str],
    palette: Palette,
) -> AnyElement {
    let payload = code_payload(lines);
    let label = title.or(language).unwrap_or("Code");
    let copy =
        (!payload.is_empty()).then(|| clipboard_button(payload.clone(), "Copy code", palette));

    div()
        .min_w_0()
        .max_w_full()
        .my_2()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(rgba(palette.border_rgba))
        .bg(rgb(palette.composer_surface))
        .text_sm()
        .child(
            div()
                .mb_2()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .truncate()
                        .text_color(rgb(palette.muted))
                        .child(label.to_owned()),
                )
                .children(copy),
        )
        .child(div().font_family("monospace").child(if payload.is_empty() {
            " ".to_owned()
        } else {
            payload
        }))
        .into_any_element()
}

fn table_row(
    cells: &[&str],
    alignments: &[Alignment],
    header: bool,
    palette: Palette,
) -> impl IntoElement {
    div()
        .flex()
        .w_full()
        .border_b_1()
        .border_color(rgba(palette.border_rgba))
        .when(header, |row| {
            row.bg(rgb(palette.composer_surface))
                .font_weight(FontWeight::SEMIBOLD)
        })
        .children(
            cells
                .iter()
                .zip(alignments)
                .enumerate()
                .map(|(index, (cell, alignment))| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .px_2()
                        .py_1()
                        .when(index > 0, |cell| {
                            cell.border_l_1().border_color(rgba(palette.border_rgba))
                        })
                        .when(*alignment == Alignment::Center, |cell| cell.text_center())
                        .when(*alignment == Alignment::Right, |cell| cell.text_right())
                        .child(InlineLine((*cell).to_owned(), palette.composer_surface))
                }),
        )
}

/// Export the already-rendered table shape as bounded plain-text Markdown.
fn table_payload(header: &[&str], alignments: &[Alignment], rows: &[Vec<&str>]) -> Option<String> {
    let width = header.len();
    if !(1..=MAX_TABLE_COLUMNS).contains(&width)
        || alignments.len() != width
        || rows.len() > MAX_MARKUP_LINES.saturating_sub(2)
    {
        return None;
    }
    let delimiter = alignments.iter().map(|alignment| match alignment {
        Alignment::Left => "---",
        Alignment::Center => ":---:",
        Alignment::Right => "---:",
    });
    let mut payload = String::new();
    append_table_line(&mut payload, header)?;
    append_table_line(&mut payload, &delimiter.collect::<Vec<_>>())?;
    for row in rows {
        if row.len() != width {
            return None;
        }
        append_table_line(&mut payload, row)?;
    }
    Some(payload)
}

fn append_table_line(payload: &mut String, cells: &[&str]) -> Option<()> {
    if !payload.is_empty() {
        payload.push('\n');
    }
    payload.push('|');
    for cell in cells {
        if cell.len() > MAX_MARKUP_BYTES
            || cell.contains(['\n', '\r', '\0'])
            || cell
                .bytes()
                .enumerate()
                .any(|(i, byte)| byte == b'|' && !escaped(cell, i))
        {
            return None;
        }
        payload.push(' ');
        if cell.contains('<') {
            // The native renderer displays a raw tag as text. Keep it inert
            // when pasted into a Markdown renderer that accepts raw HTML.
            for ch in cell.chars() {
                match ch {
                    '&' => payload.push_str("&amp;"),
                    '<' => payload.push_str("&lt;"),
                    '>' => payload.push_str("&gt;"),
                    _ => payload.push(ch),
                }
                if payload.len() > MAX_MARKUP_BYTES {
                    return None;
                }
            }
        } else {
            payload.push_str(cell);
        }
        payload.push_str(" |");
        if payload.len() > MAX_MARKUP_BYTES {
            return None;
        }
    }
    Some(())
}

/// Keep the reference's “Copy table” action name explicit in the native
/// control: there is no separate format menu for the single supported format.
fn table_copy_action(
    header: &[&str],
    alignments: &[Alignment],
    rows: &[Vec<&str>],
) -> Option<(&'static str, String)> {
    table_payload(header, alignments, rows).map(|payload| ("Copy table as Markdown", payload))
}

fn table(
    header: &[&str],
    alignments: &[Alignment],
    rows: &[Vec<&str>],
    palette: Palette,
) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .my_2()
        .rounded_md()
        .overflow_hidden()
        .border_1()
        .border_color(rgba(palette.border_rgba))
        .text_sm()
        .child(table_row(header, alignments, true, palette))
        .children(
            rows.iter()
                .map(|row| table_row(row, alignments, false, palette)),
        )
        // Like the reference, put the table-only action after its contents.
        .children(
            table_copy_action(header, alignments, rows).map(|(label, payload)| {
                div()
                    .flex()
                    .justify_end()
                    .px_2()
                    .py_1()
                    .child(clipboard_button(payload, label, palette))
            }),
        )
        .into_any_element()
}

fn ordered_marker<'a>(block: &Block<'a>) -> Option<&'a str> {
    let (Block::ListItem { marker, .. } | Block::TaskItem { marker, .. }) = block else {
        return None;
    };
    (marker.len() > 1 && matches!(marker.as_bytes().last(), Some(b'.' | b')'))).then_some(*marker)
}

/// Match the ordered-list gutter in pinned ChatMarkdown for the flat list
/// subset supported here. Explicitly written marker numbers stay unchanged.
fn ordered_list_gutters(blocks: &[Block<'_>]) -> Vec<usize> {
    let mut gutters = vec![0; blocks.len()];
    let mut start = 0;
    while start < blocks.len() {
        let Some(first) = ordered_marker(&blocks[start]) else {
            start += 1;
            continue;
        };
        let mut end = start;
        let mut width = 0;
        while let Some(marker) = blocks
            .get(end)
            .and_then(ordered_marker)
            .filter(|marker| marker.as_bytes().last() == first.as_bytes().last())
        {
            width = width.max(marker.len());
            end += 1;
        }
        gutters[start..end].fill(width);
        start = end;
    }
    gutters
}

fn ordered_list_marker(marker: &str, gutter: usize) -> impl IntoElement {
    div()
        .flex_none()
        .font_family("monospace")
        .w(rems(0.7 * gutter as f32))
        .text_right()
        .child(marker.to_owned())
}

/// Display a bounded subset of assistant transcript markup, with explicit copy actions.
pub(crate) fn render(input: &str, palette: Palette) -> AnyElement {
    let blocks = parse(input);
    let gutters = ordered_list_gutters(&blocks);
    div()
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_col()
        .children(blocks.into_iter().zip(gutters).map(|(block, gutter)| {
            match block {
                Block::Text(text) => div()
                    .child(InlineLine(text.to_owned(), palette.composer_surface))
                    .into_any_element(),
                Block::Quote { alert, lines } => {
                    let heading = alert.map(|alert| alert.presentation(palette));
                    div()
                        .my_1()
                        .pl_3()
                        .border_l_2()
                        .border_color(heading.map_or_else(
                            || rgba(palette.border_rgba),
                            |(_, color)| rgba((color << 8) | 0xff),
                        ))
                        .text_color(rgb(if alert.is_some() {
                            palette.foreground
                        } else {
                            palette.muted
                        }))
                        .when_some(heading, |quote, (label, color)| {
                            quote.child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(color))
                                    .child(label),
                            )
                        })
                        .children(lines.into_iter().map(|text| {
                            if text.trim().is_empty() {
                                div().h(px(6.)).into_any_element()
                            } else {
                                div()
                                    .child(InlineLine(text.to_owned(), palette.composer_surface))
                                    .into_any_element()
                            }
                        }))
                        .into_any_element()
                }
                Block::Blank => div().h(px(6.)).into_any_element(),
                Block::Divider => div()
                    .w_full()
                    .my_2()
                    .border_b_1()
                    .border_color(rgb(palette.muted))
                    .into_any_element(),
                Block::Heading { level, text } => div()
                    .text_size(px(match level {
                        1 => 22.,
                        2 => 19.,
                        _ => 16.,
                    }))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .mt_2()
                    .child(InlineLine(text.to_owned(), palette.composer_surface))
                    .into_any_element(),
                Block::ListItem { marker, text } => div()
                    .flex()
                    .gap_2()
                    .pl_3()
                    .when(gutter == 0, |item| item.child(div().flex_none().child("•")))
                    .when(gutter > 0, |item| {
                        item.child(ordered_list_marker(marker, gutter))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .child(InlineLine(text.to_owned(), palette.composer_surface)),
                    )
                    .into_any_element(),
                Block::TaskItem {
                    marker,
                    checked,
                    text,
                } => div()
                    .flex()
                    .gap_2()
                    .pl_3()
                    .when(gutter > 0, |item| {
                        item.child(ordered_list_marker(marker, gutter))
                    })
                    .child(div().flex_none().child(if checked { "☑" } else { "☐" }))
                    .child(
                        div()
                            .min_w_0()
                            .child(InlineLine(text.to_owned(), palette.composer_surface)),
                    )
                    .into_any_element(),
                Block::Table {
                    header,
                    alignments,
                    rows,
                } => table(&header, &alignments, &rows, palette),
                Block::Code {
                    language,
                    title,
                    lines,
                } => code_block(language, title, &lines, palette),
            }
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_list_gutter_spans_mixed_plain_and_task_rows_without_renumbering() {
        let blocks = parse("8. setup\n10. [x] ready\n125. finish\n2) separate\n- bullet\n7. again");
        assert_eq!(ordered_list_gutters(&blocks), [4, 4, 4, 2, 0, 2]);
        assert!(matches!(blocks[0], Block::ListItem { marker: "8.", .. }));
        assert!(matches!(
            blocks[1],
            Block::TaskItem {
                marker: "10.",
                checked: true,
                ..
            }
        ));
        assert!(matches!(blocks[2], Block::ListItem { marker: "125.", .. }));
    }

    #[test]
    fn ordered_list_gutter_does_not_cross_other_blocks_or_reinterpret_code() {
        let blocks = parse("8. first\n\n93. second\n\n```\n987654321. literal\n```\n5. last");
        assert_eq!(ordered_list_gutters(&blocks), [2, 0, 3, 0, 0, 2]);
        assert!(
            matches!(&blocks[4], Block::Code { lines, .. } if lines == &["987654321. literal"])
        );
        assert!(ordered_list_gutters(&[]).is_empty());
    }

    fn formatted(text: &str) -> Vec<(&str, InlineStyle)> {
        inline(text)
            .into_iter()
            .map(|span| (span.text, span.style))
            .collect()
    }

    #[test]
    fn thematic_breaks_accept_only_matching_marks_outside_fences() {
        assert_eq!(
            parse("  ---\n * * *\t\n\t___\n _ _ _\n- * -\n\n```diff\n---\n+++\n```"),
            [
                Block::Divider,
                Block::Divider,
                Block::Text("\t___"),
                Block::Divider,
                Block::ListItem {
                    marker: "-",
                    text: "* -"
                },
                Block::Blank,
                Block::Code {
                    language: Some("diff"),
                    title: None,
                    lines: vec!["---", "+++"]
                }
            ],
        );
        assert_eq!(parse("--\n..."), [Block::Text("--"), Block::Text("...")]);
    }

    #[test]
    fn setext_headings_precede_dividers_without_absorbing_partial_prose() {
        assert_eq!(
            parse("Title\n===\n\nHeading **two**\n---\n\n---\n3.14 partial"),
            [
                Block::Heading {
                    level: 1,
                    text: "Title"
                },
                Block::Blank,
                Block::Heading {
                    level: 2,
                    text: "Heading **two**"
                },
                Block::Blank,
                Block::Divider,
                Block::Text("3.14 partial"),
            ],
        );
        assert_eq!(
            parse("multi-line\nheading\n---"),
            [
                Block::Text("multi-line"),
                Block::Text("heading"),
                Block::Text("---")
            ],
        );
        assert_eq!(
            parse("Not yet a heading"),
            [Block::Text("Not yet a heading")]
        );
    }

    #[test]
    fn atx_headings_strip_only_whitespace_separated_closing_hashes() {
        let cases = [
            ("## Résumé ###", 2, "Résumé"),
            (
                "   ### Heading whose label ends in # ###  ",
                3,
                "Heading whose label ends in #",
            ),
            ("## C#", 2, "C#"),
            ("## ###", 2, ""),
            ("## title \t##\t", 2, "title"),
            (r"## title \##", 2, r"title \##"),
            ("## title ## suffix", 2, "title ## suffix"),
        ];
        for (source, level, text) in cases {
            assert_eq!(parse(source), [Block::Heading { level, text }]);
        }
        assert_eq!(parse("##glued ###"), [Block::Text("##glued ###")]);
        assert_eq!(
            parse("```\n## literal ###\n```"),
            [Block::Code {
                language: None,
                title: None,
                lines: vec!["## literal ###"],
            }]
        );
    }

    #[test]
    fn task_markers_support_checked_and_unchecked_list_items_only() {
        assert_eq!(
            parse("- [ ] next\n+ [X] 已完成\n2) [x] done\nplain [x] text"),
            vec![
                Block::TaskItem {
                    marker: "-",
                    checked: false,
                    text: "next"
                },
                Block::TaskItem {
                    marker: "+",
                    checked: true,
                    text: "已完成"
                },
                Block::TaskItem {
                    marker: "2)",
                    checked: true,
                    text: "done"
                },
                Block::Text("plain [x] text"),
            ],
        );
        for text in ["[", "[x", "[x]", "[x]glued", "[q] unknown", r"\[x] escaped"] {
            let source = format!("- {text}");
            assert_eq!(parse(&source), vec![Block::ListItem { marker: "-", text }]);
        }
        assert_eq!(
            parse("```md\n- [x] literal\n```"),
            vec![Block::Code {
                language: Some("md"),
                title: None,
                lines: vec!["- [x] literal"]
            }],
        );
    }

    #[test]
    fn assistant_strike_formats_bounded_closed_spans_only() {
        assert_eq!(
            formatted("~~撤销~~ then ~done~ and `~~literal~~`"),
            [
                ("撤销", InlineStyle::Strike),
                (" then ", InlineStyle::Plain),
                ("done", InlineStyle::Strike),
                (" and ", InlineStyle::Plain),
                ("~~literal~~", InlineStyle::Code),
            ],
        );
        for text in [
            "~~unfinished",
            "~~mismatch~",
            "~~~too many~~~",
            "~ spaced ~",
            "~~edge ~~",
        ] {
            assert_eq!(formatted(text), [(text, InlineStyle::Plain)]);
        }
        assert_eq!(
            formatted(r"\~escaped\~")
                .iter()
                .map(|(text, _)| *text)
                .collect::<String>(),
            "~escaped~",
        );
        assert_eq!(
            formatted("[~~literal~~](https://example.invalid)"),
            [("[~~literal~~](https://example.invalid)", InlineStyle::Plain)],
        );
    }

    #[test]
    fn fenced_title_is_bounded_inert_and_never_copied_with_code() {
        assert_eq!(
            fence_title(r#"file="更新案 src/main.rs" bare.txt"#),
            Some("更新案 src/main.rs")
        );
        assert_eq!(
            fence_title("  some OTHER filename='src/script.sh'"),
            Some("src/script.sh")
        );
        assert_eq!(
            fence_title("{1,2} @scope/worker.ts"),
            Some("@scope/worker.ts")
        );
        assert_eq!(fence_title("miss-TITLE=no Path with spaces"), None);
        assert_eq!(fence_title("title= x"), None);
        assert_eq!(fence_title(r#"title="unterminated"#), None);
        assert_eq!(fence_title("title=forged\u{202e}txt"), None);
        assert_eq!(
            fence_title(&format!("title={}", "a".repeat(MAX_FENCE_TITLE_BYTES + 1))),
            None
        );
        assert_eq!(
            fence_title(&format!("{} main.rs", "a".repeat(MAX_FENCE_META_BYTES))),
            None
        );

        let fenced = parse("~~~sh title='deploy.sh'\n  echo literal\n~~~");
        let [
            Block::Code {
                language,
                title,
                lines,
            },
        ] = fenced.as_slice()
        else {
            panic!("expected a fenced code block");
        };
        assert_eq!(*language, Some("sh"));
        assert_eq!(*title, Some("deploy.sh"));
        assert_eq!(code_payload(lines), "  echo literal");
    }

    #[test]
    fn copied_payload_keeps_tabs_blanks_and_literal_code_only() {
        let blocks =
            parse("  ```rust label\r\n  \tprintln!(\"例\");  \r\n  // **literal**\r\n\r\n  ```");
        let [
            Block::Code {
                language, lines, ..
            },
        ] = blocks.as_slice()
        else {
            panic!("expected a fenced code block");
        };
        assert_eq!(*language, Some("rust"));
        assert_eq!(
            code_payload(lines),
            "\tprintln!(\"例\");  \n// **literal**\n"
        );
        assert_eq!(code_payload(&[]), "");
    }

    #[test]
    fn inline_styles_preserve_utf8_and_literal_code() {
        assert_eq!(
            formatted(r"é **bold** _例_ ``a`b`` `**literal**\`"),
            [
                ("é ", InlineStyle::Plain),
                ("bold", InlineStyle::Strong),
                (" ", InlineStyle::Plain),
                ("例", InlineStyle::Emphasis),
                (" ", InlineStyle::Plain),
                ("a`b", InlineStyle::Code),
                (" ", InlineStyle::Plain),
                ("**literal**\\", InlineStyle::Code),
            ],
        );
    }

    #[test]
    fn escaped_and_unclosed_delimiters_remain_text() {
        let text = r"escaped \*bravo\* with snake_case and `unclosed";
        let spans = inline(text);
        assert!(spans.iter().all(|span| span.style == InlineStyle::Plain));
        assert_eq!(
            spans.iter().map(|span| span.text).collect::<String>(),
            "escaped *bravo* with snake_case and `unclosed",
        );
        assert_eq!(
            formatted("no **closer"),
            [("no **closer", InlineStyle::Plain)]
        );
        assert_eq!(
            formatted("*no closer"),
            [("*no closer", InlineStyle::Plain)]
        );
    }

    #[test]
    fn literal_external_syntax_and_inline_budget() {
        for text in [
            "**decor** [*link*](https://example.invalid)",
            "<div>**data**</div>",
            "https://example.invalid/aa_bb_cc",
        ] {
            assert_eq!(inline(text), literal_inline(text));
        }
        let many = "* ".repeat(MAX_INLINE_DELIMITERS + 1);
        assert_eq!(inline(&many), literal_inline(&many));
    }

    #[test]
    fn simple_external_links_emit_only_inert_unicode_labels() {
        assert_eq!(
            formatted(
                "Read [設計資料](https://example.invalid/guide#intro) or [notes](http://example.invalid/?v=2)."
            ),
            [
                ("Read ", InlineStyle::Plain),
                ("設計資料", InlineStyle::Plain),
                (" or ", InlineStyle::Plain),
                ("notes", InlineStyle::Plain),
                (".", InlineStyle::Plain),
            ],
        );
    }

    #[test]
    fn unsupported_links_and_ambiguous_lines_stay_literal() {
        for text in [
            "![image](https://example.invalid/image.png)",
            "[repo](src/main.rs)",
            "[thread](t3://thread/123)",
            "[target](javascript:alert(1))",
            "[target](//example.invalid)",
            "[target](https:///broken)",
            "[target](https://x.invalid/hello(world))",
            "[target](https://x.invalid \"title\")",
            "[target](https://x.invalid/path",
            "[target](https://x.invalid)]",
            "[[nested]](https://x.invalid)",
            "`[code](https://example.invalid)`",
            r"\[escape](https://example.invalid)",
            "[target][ref]",
            "[valid](https://example.invalid) [unfinished",
        ] {
            assert_eq!(inline(text), literal_inline(text), "{text}");
        }
        let excessive = "[x](https://example.invalid) ".repeat(MAX_INLINE_LINK_LABELS + 1);
        assert_eq!(inline(&excessive), literal_inline(&excessive));
    }

    #[test]
    fn recognizes_quote_but_does_not_parse_quotes_inside_fences() {
        assert_eq!(
            parse("> **quoted**\n```\n> code\n```"),
            [
                Block::Quote {
                    alert: None,
                    lines: vec!["**quoted**"]
                },
                Block::Code {
                    language: None,
                    title: None,
                    lines: vec!["> code"]
                }
            ],
        );
    }

    #[test]
    fn groups_explicit_quote_rows_without_consuming_the_next_block() {
        assert_eq!(
            parse("> first\n  > second\n>\n> fourth\n# Outside\n\n> independently"),
            [
                Block::Quote {
                    alert: None,
                    lines: vec!["first", "second", "", "fourth"],
                },
                Block::Heading {
                    level: 1,
                    text: "Outside",
                },
                Block::Blank,
                Block::Quote {
                    alert: None,
                    lines: vec!["independently"],
                },
            ]
        );
        assert_eq!(
            parse("a | b\n- | -\n> x | y"),
            [
                Block::Table {
                    header: vec!["a", "b"],
                    alignments: vec![Alignment::Left, Alignment::Left],
                    rows: vec![],
                },
                Block::Quote {
                    alert: None,
                    lines: vec!["x | y"],
                },
            ]
        );
    }

    #[test]
    fn standalone_alert_markers_are_case_insensitive_and_keep_the_body_inert() {
        for (kind, alert) in [
            ("note", QuoteAlert::Note),
            ("TiP", QuoteAlert::Tip),
            ("IMPORTANT", QuoteAlert::Important),
            ("WARNING", QuoteAlert::Warning),
            ("CAUTION", QuoteAlert::Caution),
        ] {
            let source = format!("> [!{kind}]\r\n> **Body**\r\n> <script>literal</script>");
            assert_eq!(
                parse(&source),
                [Block::Quote {
                    alert: Some(alert),
                    lines: vec!["**Body**", "<script>literal</script>"],
                }]
            );
            // The rendered title/normalization do not change the exact message copy.
            assert_eq!(
                crate::transcript_actions::CopyFeedback::payload(&source),
                Some(source.as_str())
            );
        }
        for text in [
            "[!UNSUPPORTED]",
            "[!NOTE] suffix",
            "[!NOTE][label]",
            "[!NOTE] ",
            "prefix [!NOTE]",
        ] {
            assert_eq!(
                parse(&format!("> {text}")),
                [Block::Quote {
                    alert: None,
                    lines: vec![text],
                }]
            );
        }
        assert_eq!(
            parse("> first\n> [!NOTE]\n> > [!NOTE]\n[!NOTE]"),
            [
                Block::Quote {
                    alert: None,
                    lines: vec!["first", "[!NOTE]"],
                },
                Block::Text("> > [!NOTE]"),
                Block::Text("[!NOTE]"),
            ]
        );
    }

    #[test]
    fn recognizes_heading_and_list_without_parsing_inline_syntax() {
        assert_eq!(
            parse(
                "# A heading\n\n- x\n24) y\n[DOC](https://example.invalid)\n<img src='https://example.invalid'>"
            ),
            vec![
                Block::Heading {
                    level: 1,
                    text: "A heading"
                },
                Block::Blank,
                Block::ListItem {
                    marker: "-",
                    text: "x"
                },
                Block::ListItem {
                    marker: "24)",
                    text: "y"
                },
                Block::Text("[DOC](https://example.invalid)"),
                Block::Text("<img src='https://example.invalid'>"),
            ]
        );
    }

    #[test]
    fn code_keeps_content_indentation_and_only_closes_matching_fence() {
        assert_eq!(
            parse("  ````rust ignore\r\n    # not a heading\r\n  ```\r\n  ~~~~~\r\n  `````\r\n- x"),
            vec![
                Block::Code {
                    language: Some("rust"),
                    title: None,
                    lines: vec!["  # not a heading", "```", "~~~~~"]
                },
                Block::ListItem {
                    marker: "-",
                    text: "x"
                },
            ]
        );
    }

    #[test]
    fn streaming_unclosed_fence_and_unknown_language_are_inert() {
        assert_eq!(
            parse("~~~https://example.invalid\n![x](https://example.invalid)\n"),
            vec![Block::Code {
                language: None,
                title: None,
                lines: vec!["![x](https://example.invalid)"]
            }]
        );
        assert_eq!(parse("```foo`"), vec![Block::Text("```foo`")]);
    }

    #[test]
    fn pipe_table_aligns_and_normalizes_rows_with_inert_markup() {
        assert_eq!(
            parse(concat!(
                "  | Name | **Middle** | End |\n",
                "  | :--- | :---: | ---: |\n",
                "| é \\| x | <b>literal</b> |\n",
                "1 | 2 | 3 | ignored\n",
                "markdown [link](https://example.invalid)\n",
            )),
            vec![
                Block::Table {
                    header: vec!["Name", "**Middle**", "End"],
                    alignments: vec![Alignment::Left, Alignment::Center, Alignment::Right],
                    rows: vec![vec![r"é \| x", "<b>literal</b>", ""], vec!["1", "2", "3"]],
                },
                Block::Text("markdown [link](https://example.invalid)"),
            ],
        );
    }

    #[test]
    fn table_copy_action_names_its_scope_and_only_exists_for_exportable_tables() {
        let (label, payload) =
            table_copy_action(&["Column"], &[Alignment::Left], &[vec!["cell"]]).unwrap();
        assert_eq!(label, "Copy table as Markdown");
        assert_eq!(payload, "| Column |\n| --- |\n| cell |");
        assert!(table_copy_action(&["<i>literal</i>"], &[], &[]).is_none());
        assert!(table_copy_action(&["unescaped|separator"], &[Alignment::Left], &[]).is_none());
    }

    #[test]
    fn table_copy_is_exact_scoped_markdown_for_the_rendered_shape() {
        let source = concat!(
            "Before\n",
            "| Name | **Middle** | End |\n",
            "| --- | :---: | ---: |\n",
            "| é \\| 東 | `👩‍💻` |\n",
            "1 | 2 | 3 | ignored\n",
            "After\n",
        );
        let parsed = parse(source);
        let [
            Block::Text("Before"),
            table @ Block::Table {
                header,
                alignments,
                rows,
            },
            Block::Text("After"),
        ] = parsed.as_slice()
        else {
            panic!("Expected surrounding prose and one table: {parsed:?}");
        };
        let payload = table_payload(header, alignments, rows).unwrap();
        assert_eq!(
            payload,
            concat!(
                "| Name | **Middle** | End |\n",
                "| --- | :---: | ---: |\n",
                "| é \\| 東 | `👩‍💻` |  |\n",
                "| 1 | 2 | 3 |",
            )
        );
        assert_eq!(parse(&payload).as_slice(), std::slice::from_ref(table));
    }

    #[test]
    fn table_copy_keeps_html_literal_and_rejects_invalid_export_shapes() {
        assert_eq!(
            table_payload(&["<b>é & 東</b>"], &[Alignment::Left], &[]).as_deref(),
            Some("| &lt;b&gt;é &amp; 東&lt;/b&gt; |\n| --- |"),
        );
        assert_eq!(table_payload(&["a|b"], &[Alignment::Left], &[]), None);
        assert_eq!(table_payload(&["a\nb"], &[Alignment::Left], &[]), None);
        assert_eq!(table_payload(&["a\0b"], &[Alignment::Left], &[]), None);
        assert_eq!(table_payload(&["a"], &[], &[]), None);
        assert_eq!(table_payload(&["a"], &[Alignment::Left], &[vec![]]), None);
        let too_long = "字".repeat(MAX_MARKUP_BYTES / 3);
        assert_eq!(table_payload(&[&too_long], &[Alignment::Left], &[]), None);
        let too_tall = vec![vec![""]; MAX_MARKUP_LINES - 1];
        assert_eq!(table_payload(&["a"], &[Alignment::Left], &too_tall), None);
    }

    #[test]
    fn malformed_unfinished_and_large_tables_stay_literal() {
        for (header, delimiter) in [
            ("a | b", "--- | x"),
            ("a | b", "| --- |"),
            ("a | b", ":--- | :::"),
        ] {
            assert_eq!(
                parse(&format!("{header}\n{delimiter}")),
                vec![Block::Text(header), Block::Text(delimiter)]
            );
        }
        let wide = "| cell ".repeat(MAX_TABLE_COLUMNS + 1);
        assert!(table_cells(&wide).is_none());
        assert_eq!(parse("a | b"), vec![Block::Text("a | b")]);
        assert_eq!(
            parse("a | b\n- | -\n~~~txt\n1 | 2\n~~~"),
            vec![
                Block::Table {
                    header: vec!["a", "b"],
                    alignments: vec![Alignment::Left, Alignment::Left],
                    rows: vec![],
                },
                Block::Code {
                    language: Some("txt"),
                    title: None,
                    lines: vec!["1 | 2"]
                },
            ],
        );
    }

    #[test]
    fn non_markup_and_bounded_fallback_preserve_literal_text() {
        assert_eq!(
            parse("C# text\n7.9 release\n    ```\n#no-space"),
            vec![
                Block::Text("C# text"),
                Block::Text("7.9 release"),
                Block::Text("    ```"),
                Block::Text("#no-space"),
            ]
        );
        let over_limit = "# still text\n".repeat(MAX_MARKUP_LINES + 1);
        assert_eq!(parse(&over_limit), vec![Block::Text(&over_limit)]);
    }
}
