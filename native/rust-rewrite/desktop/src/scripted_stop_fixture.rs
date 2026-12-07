//! Explicit native two-phase interaction with the private scripted Stop fixture.

use std::{
    cell::Cell,
    io::{self, BufRead, Write},
    process::ExitCode,
    rc::Rc,
};

use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyDownEvent, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use t3_native_protocol::scripted_engine_fixture::{
    SCRIPTED_STOP_FRAME_MAX_BYTES, ScriptedStopAction, ScriptedStopRequest, ScriptedStopResponse,
    ScriptedStopStage,
};

use ScriptedStopAction::{Send, Stop};
use ScriptedStopStage::{Interrupted, Running};

fn exchange(
    mut output: impl Write,
    mut input: impl BufRead,
    action: ScriptedStopAction,
) -> Option<ScriptedStopStage> {
    let mut request = serde_json::to_vec(&ScriptedStopRequest::new(action)).ok()?;
    request.push(b'\n');
    if request.len() > SCRIPTED_STOP_FRAME_MAX_BYTES {
        return None;
    }
    output.write_all(&request).ok()?;
    output.flush().ok()?;
    drop(output);

    // Use the existing buffer through Take so bytes after the first newline
    // remain available to the next exchange, and an unframed input is bounded.
    let mut frame = Vec::with_capacity(SCRIPTED_STOP_FRAME_MAX_BYTES);
    io::Read::take(&mut input, SCRIPTED_STOP_FRAME_MAX_BYTES as u64)
        .read_until(b'\n', &mut frame)
        .ok()?;
    if frame.pop() != Some(b'\n') {
        return None;
    }
    let response: ScriptedStopResponse = serde_json::from_slice(&frame).ok()?;
    response.validate().then_some(response.stage)
}

fn exchange_pipe(action: ScriptedStopAction) -> Option<ScriptedStopStage> {
    exchange(io::stdout().lock(), io::stdin().lock(), action)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    #[default]
    Ready,
    Sending,
    Running,
    Stopping,
    Interrupted,
    Failed,
}

impl Phase {
    fn begin(&mut self, action: ScriptedStopAction) -> bool {
        *self = match (*self, action) {
            (Self::Ready, Send) => Self::Sending,
            (Self::Running, Stop) => Self::Stopping,
            _ => return false,
        };
        true
    }

    fn finish(&mut self, response: Option<ScriptedStopStage>) {
        *self = match (*self, response) {
            (Self::Sending, Some(Running)) => Self::Running,
            (Self::Stopping, Some(Interrupted)) => Self::Interrupted,
            _ => Self::Failed,
        };
    }
}

struct StopFixtureView {
    phase: Phase,
    send_focus: FocusHandle,
    stop_focus: FocusHandle,
}

impl StopFixtureView {
    fn trigger(&mut self, action: ScriptedStopAction, window: &mut Window, cx: &mut Context<Self>) {
        if !self.phase.begin(action) {
            return;
        }
        cx.notify();
        let request = cx
            .background_executor()
            .spawn(async move { exchange_pipe(action) });
        cx.spawn_in(window, async move |view, cx| {
            let response = request.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.phase.finish(response);
                if view.phase == Phase::Running {
                    window.focus(&view.stop_focus);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for StopFixtureView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.phase {
            Phase::Ready | Phase::Running => {
                let (action, status, id, label, focus) = if self.phase == Phase::Ready {
                    (
                        Send,
                        "Ready",
                        "scripted-stop-send",
                        "Send sample",
                        &self.send_focus,
                    )
                } else {
                    (
                        Stop,
                        "Running…",
                        "scripted-stop-stop",
                        "Stop sample",
                        &self.stop_focus,
                    )
                };
                div().flex().flex_col().gap_3().child(status).child(
                    div()
                        .id(id)
                        .track_focus(focus)
                        .px_4()
                        .py_2()
                        .rounded_md()
                        .bg(if focus.is_focused(window) {
                            rgb(0x566fbd)
                        } else {
                            rgb(0x364a87)
                        })
                        .cursor_pointer()
                        .child(label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.trigger(action, window, cx);
                        }))
                        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                            if !event.is_held
                                && event.keystroke.modifiers.number_of_modifiers() == 0
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                            {
                                view.trigger(action, window, cx);
                                cx.stop_propagation();
                            }
                        })),
                )
            }
            Phase::Sending => div().child("Sending sample…"),
            Phase::Stopping => div().child("Stopping…"),
            Phase::Interrupted => div().child("Interrupted"),
            Phase::Failed => div().child("The sample did not return a valid result."),
        };
        div()
            .size_full()
            .bg(rgb(0x17191f))
            .text_color(rgb(0xe9ebf2))
            .flex()
            .flex_col()
            .p_5()
            .gap_4()
            .child(div().text_lg().child("Scripted Rust engine Stop"))
            .child(div().text_sm().child("Fixed sample. No live provider."))
            .child(
                div()
                    .bg(rgb(0x222630))
                    .rounded_md()
                    .p_4()
                    .child("Say hello"),
            )
            .child(body)
    }
}

fn run_headless() -> ExitCode {
    let mut phase = Phase::Ready;
    for (action, expected, evidence) in [
        (
            Send,
            Phase::Running,
            "Native desktop received Running after Send.",
        ),
        (
            Stop,
            Phase::Interrupted,
            "Native desktop received Interrupted after Stop.",
        ),
    ] {
        if !phase.begin(action) {
            return ExitCode::from(2);
        }
        phase.finish(exchange_pipe(action));
        if phase != expected {
            eprintln!("The sample did not return a valid result.");
            return ExitCode::from(2);
        }
        eprintln!("{evidence}");
    }
    ExitCode::SUCCESS
}

pub(crate) fn run(headless: bool) -> ExitCode {
    if headless {
        return run_headless();
    }

    let opened = Rc::new(Cell::new(false));
    let result = opened.clone();
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(540.), px(380.)), cx);
        match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code — Scripted Engine Stop".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let send_focus = cx.focus_handle();
                    window.focus(&send_focus);
                    StopFixtureView {
                        phase: Phase::Ready,
                        send_focus,
                        stop_focus: cx.focus_handle(),
                    }
                })
            },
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
                eprintln!("Could not open the native scripted engine Stop window.");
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

    fn response(stage: ScriptedStopStage) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&ScriptedStopResponse::new(stage)).unwrap();
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn exchange_writes_one_request_and_consumes_one_response_per_phase() {
        let mut input = io::BufReader::new(io::Cursor::new(
            [response(Running), response(Interrupted)].concat(),
        ));
        let mut requests = Vec::new();
        assert_eq!(exchange(&mut requests, &mut input, Send), Some(Running));
        assert_eq!(exchange(&mut requests, &mut input, Stop), Some(Interrupted));
        let actions: Vec<_> = requests
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| {
                assert!(line.ends_with(b"\n"));
                let request: ScriptedStopRequest = serde_json::from_slice(line).unwrap();
                assert!(request.validate());
                request.action
            })
            .collect();
        assert_eq!(actions, [Send, Stop]);
    }

    #[test]
    fn bounds_the_frame_including_newline_and_rejects_unframed_or_invalid_data() {
        let mut frame = response(Running);
        frame.pop();
        assert_eq!(exchange(io::sink(), frame.as_slice(), Send), None);
        frame.resize(SCRIPTED_STOP_FRAME_MAX_BYTES - 1, b' ');
        frame.push(b'\n');
        assert_eq!(exchange(io::sink(), frame.as_slice(), Send), Some(Running));
        frame.insert(0, b' ');
        let mut input = frame.as_slice();
        assert_eq!(exchange(io::sink(), &mut input, Send), None);
        assert_eq!(input, b"\n");
        assert_eq!(
            exchange(
                io::sink(),
                b"{\"format\":\"wrong\",\"stage\":\"running\"}\n".as_slice(),
                Send
            ),
            None
        );
    }

    #[test]
    fn accepts_one_send_then_one_stop_and_requires_the_correct_stages() {
        let mut phase = Phase::Ready;
        assert!(!phase.begin(Stop));
        assert!(phase.begin(Send));
        assert!(!phase.begin(Send));
        assert!(!phase.begin(Stop));
        phase.finish(Some(Running));
        assert!(!phase.begin(Send));
        assert!(phase.begin(Stop));
        assert_eq!(phase, Phase::Stopping);
        assert!(!phase.begin(Stop));
        phase.finish(Some(Interrupted));
        assert_eq!(phase, Phase::Interrupted);
        assert!(!phase.begin(Stop));

        for (pending, wrong) in [
            (Phase::Sending, Some(Interrupted)),
            (Phase::Sending, None),
            (Phase::Stopping, Some(Running)),
            (Phase::Stopping, None),
        ] {
            let mut phase = pending;
            phase.finish(wrong);
            assert_eq!(phase, Phase::Failed);
            assert!(!phase.begin(Send));
            assert!(!phase.begin(Stop));
        }
    }
}
