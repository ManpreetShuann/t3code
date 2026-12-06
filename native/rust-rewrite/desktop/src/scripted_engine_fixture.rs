//! Read-only native view of the canned scripted engine report from stdin.

use std::{
    cell::Cell,
    io::{self, Read},
    process::ExitCode,
    rc::Rc,
};

use gpui::{
    App, Application, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px,
    rgb, size,
};
use t3_native_protocol::scripted_engine_fixture::{
    SCRIPTED_ENGINE_REPORT_MAX_BYTES, ScriptedEngineReport,
};

fn read_report(input: impl Read) -> Option<ScriptedEngineReport> {
    // Read at most one sentinel byte beyond the limit to distinguish a
    // complete report from an oversized input whose prefix parses.
    let mut bytes = Vec::with_capacity(SCRIPTED_ENGINE_REPORT_MAX_BYTES + 1);
    input
        .take((SCRIPTED_ENGINE_REPORT_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > SCRIPTED_ENGINE_REPORT_MAX_BYTES {
        return None;
    }
    let report: ScriptedEngineReport = serde_json::from_slice(&bytes).ok()?;
    report.validate().then_some(report)
}

struct EngineFixtureView(ScriptedEngineReport);

impl Render for EngineFixtureView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x17191f))
            .text_color(rgb(0xe9ebf2))
            .flex()
            .flex_col()
            .p_5()
            .gap_4()
            .child(div().text_lg().child("Scripted Rust engine"))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0xb9becb))
                    .child("Read-only generated demo. No live provider."),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .bg(rgb(0x222630))
                    .rounded_md()
                    .p_4()
                    .child(div().text_sm().child("Assistant reply after SQLite reopen"))
                    .child(self.0.reply.clone()),
            )
            .child(div().text_sm().child(format!(
                "{} committed events replayed",
                self.0.replayed_events
            )))
            .child(div().text_sm().child("Stop persisted after SQLite reopen"))
    }
}

pub(crate) fn run(headless: bool) -> ExitCode {
    let Some(report) = read_report(io::stdin().lock()) else {
        eprintln!("Invalid scripted engine report.");
        return ExitCode::from(2);
    };

    if headless {
        println!(
            "Native desktop received {} replayed events.",
            report.replayed_events
        );
        println!("Generated reply: {}", report.reply);
        println!("Scripted Stop persisted after SQLite reopen.");
        return ExitCode::SUCCESS;
    }

    let opened = Rc::new(Cell::new(false));
    let result = opened.clone();
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(540.), px(380.)), cx);
        match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code — Scripted Engine".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| cx.new(|_| EngineFixtureView(report)),
        ) {
            Ok(_) => {
                result.set(true);
                cx.on_window_closed(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
                cx.activate(true);
            }
            Err(_) => {
                eprintln!("Could not open the native scripted engine window.");
                cx.quit();
            }
        }
    });
    if opened.get() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{"format":"t3-scripted-engine-v1","replayedEvents":13,"reply":"Hello, fixture.","stopPersisted":true}"#;

    #[test]
    fn reads_report_at_limit_but_refuses_a_valid_prefix_in_oversized_input() {
        let mut bytes = REPORT.as_bytes().to_vec();
        bytes.resize(SCRIPTED_ENGINE_REPORT_MAX_BYTES, b' ');
        assert!(read_report(bytes.as_slice()).is_some());

        bytes.extend_from_slice(b"           ");
        let mut input = io::Cursor::new(bytes);
        assert!(read_report(&mut input).is_none());
        assert_eq!(
            input.position(),
            (SCRIPTED_ENGINE_REPORT_MAX_BYTES + 1) as u64
        );
    }

    #[test]
    fn refuses_trailing_junk_or_invalid_fixture_data() {
        assert!(read_report(format!("{REPORT}junk").as_bytes()).is_none());
        assert!(read_report(REPORT.replace(":true", ":false").as_bytes()).is_none());
        assert!(read_report(b"".as_slice()).is_none());
    }
}
