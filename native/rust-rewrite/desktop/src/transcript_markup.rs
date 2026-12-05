//! Inert transcript markup for the preview. Pinned ChatMarkdown.tsx delegates
//! fenced code to MarkdownCodeBlock and renders heading/list nodes through the
//! web renderer. This subset formats bounded blocks and simple inline spans.
//! It has no syntax highlighting, embeds, or link activation, and it never
//! interprets raw HTML.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, App, FontStyle, FontWeight, IntoElement, StyledText, Window, div, prelude::*, px,
    rgb, rgba,
};

use crate::appearance::DARK;

const MAX_MARKUP_BYTES: usize = 64 * 1024;
const MAX_MARKUP_LINES: usize = 256;
const MAX_INLINE_BYTES: usize = 4096;
const MAX_INLINE_DELIMITERS: usize = 128;

#[derive(Debug, PartialEq, Eq)]
enum Block<'a> {
    Text(&'a str),
    Blank,
    Quote(&'a str),
    Heading {
        level: usize,
        text: &'a str,
    },
    ListItem {
        marker: &'a str,
        text: &'a str,
    },
    Code {
        language: Option<&'a str>,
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

fn block_line(line: &str) -> Block<'_> {
    let Some((rest, _)) = left_indented(line) else {
        return Block::Text(line);
    };
    if rest.trim().is_empty() {
        return Block::Blank;
    }
    if let Some(quote) = rest.strip_prefix('>')
        && !quote.starts_with('>')
    {
        return Block::Quote(quote.strip_prefix(' ').unwrap_or(quote));
    }
    let heading = marker_run(rest, b'#');
    if (1..=6).contains(&heading)
        && let Some(text) = rest[heading..].strip_prefix([' ', '\t'])
        && !text.trim().is_empty()
    {
        return Block::Heading {
            level: heading,
            text: text.trim(),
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
        return Block::ListItem {
            marker: &rest[..marker_len],
            text: text.trim_start(),
        };
    }
    Block::Text(line)
}

fn parse(input: &str) -> Vec<Block<'_>> {
    if input.len() > MAX_MARKUP_BYTES
        || input.lines().take(MAX_MARKUP_LINES + 1).count() > MAX_MARKUP_LINES
    {
        return vec![Block::Text(input)];
    }

    let mut blocks = Vec::new();
    let mut lines = input.lines();
    while let Some(line) = lines.next() {
        let Some((indent, marker, count, info)) = fence(line) else {
            blocks.push(block_line(line));
            continue;
        };
        let language = info.split_whitespace().next().filter(|label| {
            label.len() <= 24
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

fn inline(text: &str) -> Vec<Span<'_>> {
    // Preserve raw HTML and link/image expressions literally, including
    // punctuation inside them. No URL parser or navigation is involved.
    if text.len() > MAX_INLINE_BYTES || text.contains(['\n', '<', '[']) || text.contains("://") {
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
        if !matches!(byte, b'`' | b'*' | b'_') {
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
struct InlineLine(String);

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
                        run.background_color = Some(rgb(DARK.composer_surface).into());
                    }
                    InlineStyle::Strong => run.font.weight = FontWeight::BOLD,
                    InlineStyle::Emphasis => run.font.style = FontStyle::Italic,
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

fn code_block(language: Option<&str>, lines: &[&str]) -> AnyElement {
    let payload = code_payload(lines);
    let label = language.unwrap_or("Code");
    let pressed = Rc::new(Cell::new(false));
    let copy = (!payload.is_empty()).then(|| {
        let click_payload = payload.clone();
        let pointer = pressed.clone();
        let down = pressed.clone();
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .text_xs()
            .text_color(rgb(DARK.foreground))
            .cursor_pointer()
            .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                down.set(true);
                cx.stop_propagation();
            })
            .on_mouse_up_out(gpui::MouseButton::Left, move |_, _, _| pressed.set(false))
            .on_mouse_up(gpui::MouseButton::Left, move |_, _, cx| {
                if pointer.replace(false) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(click_payload.clone()));
                    cx.stop_propagation();
                }
            })
            .child("Copy code")
    });

    div()
        .min_w_0()
        .max_w_full()
        .my_2()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(rgba(DARK.border_rgba))
        .bg(rgb(DARK.composer_surface))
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
                        .text_xs()
                        .text_color(rgb(DARK.muted))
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

/// Display a bounded subset of assistant transcript markup without side effects.
pub(crate) fn render(input: &str) -> AnyElement {
    div()
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_col()
        .children(parse(input).into_iter().map(|block| {
            match block {
                Block::Text(text) => div().child(InlineLine(text.to_owned())).into_any_element(),
                Block::Quote(text) => div()
                    .my_1()
                    .pl_3()
                    .border_l_2()
                    .border_color(rgba(DARK.border_rgba))
                    .text_color(rgb(DARK.muted))
                    .child(InlineLine(text.to_owned()))
                    .into_any_element(),
                Block::Blank => div().h(px(6.)).into_any_element(),
                Block::Heading { level, text } => div()
                    .text_size(px(match level {
                        1 => 22.,
                        2 => 19.,
                        _ => 16.,
                    }))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .mt_2()
                    .child(InlineLine(text.to_owned()))
                    .into_any_element(),
                Block::ListItem { marker, text } => div()
                    .flex()
                    .gap_2()
                    .pl_3()
                    .child(div().flex_none().child(if marker.len() == 1 {
                        "•".into()
                    } else {
                        marker.to_owned()
                    }))
                    .child(div().min_w_0().child(InlineLine(text.to_owned())))
                    .into_any_element(),
                Block::Code { language, lines } => code_block(language, &lines),
            }
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formatted(text: &str) -> Vec<(&str, InlineStyle)> {
        inline(text)
            .into_iter()
            .map(|span| (span.text, span.style))
            .collect()
    }

    #[test]
    fn copied_payload_keeps_tabs_blanks_and_literal_code_only() {
        let blocks =
            parse("  ```rust label\r\n  \tprintln!(\"例\");  \r\n  // **literal**\r\n\r\n  ```");
        let [Block::Code { language, lines }] = blocks.as_slice() else {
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
    fn recognizes_quote_but_does_not_parse_quotes_inside_fences() {
        assert_eq!(
            parse("> **quoted**\n```\n> code\n```"),
            [
                Block::Quote("**quoted**"),
                Block::Code {
                    language: None,
                    lines: vec!["> code"]
                }
            ],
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
                lines: vec!["![x](https://example.invalid)"]
            }]
        );
        assert_eq!(parse("```foo`"), vec![Block::Text("```foo`")]);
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
