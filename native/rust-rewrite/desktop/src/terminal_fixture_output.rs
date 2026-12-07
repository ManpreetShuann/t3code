//! Inert, bounded colored output for one bundled transcript. No terminal I/O.
use std::{iter::Peekable, str::Chars, sync::OnceLock};

const SAMPLE: &str = concat!(
    "\x1b[1;32mdemo@t3 ~/preview $ \x1b[0mt3 fixture status\r\n",
    "\x1b[32m●\x1b[0m \x1b[36mRust fixture ready\x1b[0m\r\n",
    "  No process was started.\r\n",
    "\x1b[1;32mdemo@t3 ~/preview $ \x1b[0m",
);
const MAX_INPUT_BYTES: usize = 8 * 1024;
const MAX_LINES: usize = 32;
const MAX_SPANS: usize = 256;
const MAX_CSI_BYTES: usize = 32;

type Source<'a> = Peekable<Chars<'a>>;
pub(crate) type Line = Vec<Span>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Span {
    pub(crate) text: String,
    /// ANSI foreground palette index, normal 0–7 and bright 8–15.
    pub(crate) foreground: Option<u8>,
    pub(crate) bold: bool,
}
#[derive(Clone, Copy, Default)]
struct Style {
    foreground: Option<u8>,
    bold: bool,
}

pub(crate) fn rows() -> &'static [Line] {
    static ROWS: OnceLock<Vec<Line>> = OnceLock::new();
    ROWS.get_or_init(|| parse(SAMPLE).unwrap_or_default())
}

fn parse(input: &str) -> Option<Vec<Line>> {
    if input.len() > MAX_INPUT_BYTES {
        return None;
    }
    let mut source = input.chars().peekable();
    let mut lines = vec![Line::new()];
    let mut style = Style::default();
    let mut spans = 0;
    while let Some(ch) = source.next() {
        match ch {
            '\x1b' => escape(&mut source, &mut style),
            '\u{009b}' => csi(&mut source, &mut style),
            '\u{009d}' => discard_string(&mut source, true),
            '\u{0090}' | '\u{0098}' | '\u{009e}' | '\u{009f}' => discard_string(&mut source, false),
            '\n' => {
                if lines.len() == MAX_LINES {
                    return None;
                }
                lines.push(Line::new());
            }
            ch if ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
                {}
            ch => {
                let line = lines.last_mut()?;
                if let Some(last) = line
                    .last_mut()
                    .filter(|s| s.foreground == style.foreground && s.bold == style.bold)
                {
                    last.text.push(ch);
                } else {
                    if spans == MAX_SPANS {
                        return None;
                    }
                    spans += 1;
                    line.push(Span {
                        text: ch.to_string(),
                        foreground: style.foreground,
                        bold: style.bold,
                    });
                }
            }
        }
    }
    Some(lines)
}

fn escape(source: &mut Source<'_>, style: &mut Style) {
    match source.peek().copied() {
        Some('[') => {
            source.next();
            csi(source, style);
        }
        Some(']') => {
            source.next();
            discard_string(source, true);
        }
        Some('P' | 'X' | '^' | '_') => {
            source.next();
            discard_string(source, false);
        }
        _ => {
            while matches!(source.peek(), Some(' '..='/')) {
                source.next();
            }
            if matches!(source.peek(), Some('0'..='~')) {
                source.next();
            }
        }
    }
}

fn discard_string(source: &mut Source<'_>, osc: bool) {
    while let Some(ch) = source.next() {
        match ch {
            '\u{009c}' => break,
            '\x07' if osc => break,
            '\x1b' if source.peek() == Some(&'\\') => {
                source.next();
                break;
            }
            _ => {}
        }
    }
}

fn csi(source: &mut Source<'_>, style: &mut Style) {
    let mut params = String::new();
    let mut valid = true;
    while let Some(ch) = source.peek().copied() {
        if matches!(ch, '\x1b' | '\u{0080}'..='\u{009f}') {
            return;
        }
        source.next();
        if ('@'..='~').contains(&ch) {
            if ch == 'm' && valid {
                sgr(&params, style);
            }
            return;
        }
        if !(ch.is_ascii_digit() || ch == ';') || params.len() == MAX_CSI_BYTES {
            valid = false;
        } else if valid {
            params.push(ch);
        }
    }
}

fn sgr(params: &str, style: &mut Style) {
    let mut next = *style;
    for param in params.split(';') {
        match param
            .is_empty()
            .then_some(0)
            .or_else(|| param.parse::<u8>().ok())
        {
            Some(0) => next = Style::default(),
            Some(1) => next.bold = true,
            Some(22) => next.bold = false,
            Some(color @ 30..=37) => next.foreground = Some(color - 30),
            Some(39) => next.foreground = None,
            Some(color @ 90..=97) => next.foreground = Some(color - 90 + 8),
            _ => return,
        }
    }
    *style = next;
}

#[cfg(test)]
mod tests {
    use super::*;
    fn text(line: &Line) -> String {
        line.iter().map(|span| span.text.as_str()).collect()
    }

    #[test]
    fn exact_fixed_transcript_is_styled_but_not_run() {
        let result = rows();
        assert_eq!(
            result.iter().map(text).collect::<Vec<_>>(),
            [
                "demo@t3 ~/preview $ t3 fixture status",
                "● Rust fixture ready",
                "  No process was started.",
                "demo@t3 ~/preview $ ",
            ]
        );
        assert_eq!(
            (result[0][0].foreground, result[0][0].bold),
            (Some(2), true)
        );
        assert_eq!(result[0][1].foreground, None);
        assert_eq!(result[1][2].foreground, Some(6));
    }

    #[test]
    fn control_strings_movement_and_unknown_sgr_have_no_effect() {
        let rows = parse(concat!(
            "a\x1b]8;;https://invalid.example\x1b\\link\x1b]8;;\x07",
            "\x1b[2J\x1b[38;2;31;1;0mplain\x1bPsecret\x1b\\",
            "\u{009d}c1-secret\u{009c}\u{202e}\x08!\x1b]unterminated"
        ))
        .unwrap();
        assert_eq!(text(&rows[0]), "alinkplain!");
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].foreground, None);
        let bright = parse("\u{009b}1;94mblue\x1b[22;39mnormal").unwrap();
        assert_eq!(
            (bright[0][0].foreground, bright[0][0].bold),
            (Some(12), true)
        );
        assert_eq!((bright[0][1].foreground, bright[0][1].bold), (None, false));
    }

    #[test]
    fn rejects_over_budget_without_partial_output() {
        assert!(parse(&"x".repeat(MAX_INPUT_BYTES + 1)).is_none());
        assert!(parse(&"\n".repeat(MAX_LINES)).is_none());
        assert!(parse(&"\x1b[31ma\x1b[32mb".repeat(MAX_SPANS)).is_none());
    }
}
