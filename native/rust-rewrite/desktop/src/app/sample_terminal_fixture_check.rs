//! Headless acceptance for the native read-only Terminal sample.
//! Uses the dock's exact bundled typed rows without a terminal, files, or processes.

use crate::terminal_fixture_output::{self, Line};

type InputSpan<'a> = (&'a str, Option<u8>, bool);
type Check<T> = Result<T, &'static str>;

fn same_rows(lines: &[Line], expected: &[&[InputSpan<'_>]]) -> bool {
    lines.len() == expected.len()
        && lines.iter().zip(expected).all(|(line, expected)| {
            line.len() == expected.len()
                && line.iter().zip(*expected).all(|(span, expected)| {
                    !span.text.is_empty()
                        && span.text.chars().all(|character| !character.is_control())
                        && (span.text.as_str(), span.foreground, span.bold) == *expected
                })
        })
}

pub(crate) fn check() -> Check<()> {
    const EXPECTED: &[&[InputSpan<'_>]] = &[
        &[
            ("demo@t3 ~/preview $ ", Some(2), true),
            ("t3 fixture status", None, false),
        ],
        &[
            ("●", Some(2), false),
            (" ", None, false),
            ("Rust fixture ready", Some(6), false),
        ],
        &[("  No process was started.", None, false)],
        &[("demo@t3 ~/preview $ ", Some(2), true)],
    ];
    if !same_rows(terminal_fixture_output::rows(), EXPECTED) {
        return Err("The terminal fixture did not preserve its expected text, style, and bounds.");
    }
    // Re-open the same bundled output source as the dock does. There is no
    // execution, accumulation, or live terminal state for this immutable replay.
    if !same_rows(terminal_fixture_output::rows(), EXPECTED) {
        return Err("Reopening the sample changed the terminal fixture's typed output.");
    }
    Ok(())
}
