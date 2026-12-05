//! Inert transcript markup for the preview. Pinned ChatMarkdown.tsx delegates
//! fenced code to MarkdownCodeBlock and renders heading/list nodes through the
//! web renderer. This subset has no syntax highlighting, inline Markdown,
//! embeds, or link activation, and it never interprets raw HTML.

use gpui::{AnyElement, div, prelude::*, px, rgb, rgba};

use crate::appearance::DARK;

const MAX_MARKUP_BYTES: usize = 64 * 1024;
const MAX_MARKUP_LINES: usize = 256;

#[derive(Debug, PartialEq, Eq)]
enum Block<'a> {
    Text(&'a str),
    Blank,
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

/// Display a bounded subset of assistant transcript markup without side effects.
pub(crate) fn render(input: &str) -> AnyElement {
    div()
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_col()
        .children(parse(input).into_iter().map(|block| {
            match block {
                Block::Text(text) => div().child(text.to_owned()).into_any_element(),
                Block::Blank => div().h(px(6.)).into_any_element(),
                Block::Heading { level, text } => div()
                    .text_size(px(match level {
                        1 => 22.,
                        2 => 19.,
                        _ => 16.,
                    }))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .mt_2()
                    .child(text.to_owned())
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
                    .child(div().min_w_0().child(text.to_owned()))
                    .into_any_element(),
                Block::Code { language, lines } => div()
                    .min_w_0()
                    .max_w_full()
                    .my_2()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(DARK.border_rgba))
                    .bg(rgb(DARK.composer_surface))
                    .text_sm()
                    .children(language.map(|label| {
                        div()
                            .text_xs()
                            .mb_2()
                            .text_color(rgb(DARK.muted))
                            .child(label.to_owned())
                    }))
                    .child(div().font_family("monospace").child(if lines.is_empty() {
                        " ".to_owned()
                    } else {
                        lines.join("\n")
                    }))
                    .into_any_element(),
            }
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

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
