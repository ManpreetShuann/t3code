//! Dedicated read-only GPUI window for a privately retained ACP transcript.
//! No project shell, workspace, network mutation, provider, or editor is mounted.

use gpui::{
    App, Application, Bounds, Context, Div, ScrollHandle, Window, WindowBounds, WindowOptions, div,
    prelude::*, px, rgb, rgba, size,
};

use t3_native_protocol::RetainedPreviewTranscript;

use crate::{
    appearance::{self, Appearance, Palette},
    retained_acp_client::{self, RetainedHandoff, RetainedTranscript},
};

enum State {
    Loading,
    Saved(Box<RetainedTranscript>),
    SavedPreview(Box<RetainedPreviewTranscript>),
    Unavailable,
}

struct RetainedView {
    state: State,
    scroll: ScrollHandle,
}

impl RetainedView {
    fn open(handoff: RetainedHandoff, cx: &mut Context<Self>) -> Self {
        let result = cx
            .background_executor()
            .spawn(async move { retained_acp_client::load(&handoff) });
        cx.spawn(async move |view, cx| {
            let loaded = result.await;
            let _ = view.update(cx, |view, cx| {
                view.state = match loaded {
                    Ok(transcript) => State::Saved(Box::new(transcript)),
                    // The UI never displays errors that could expose a
                    // credential, address, internal ID, path or partial row.
                    Err(_) => State::Unavailable,
                };
                cx.notify();
            });
        })
        .detach();
        Self {
            state: State::Loading,
            scroll: ScrollHandle::new(),
        }
    }
}

fn saved_row(label: &'static str, text: &str, surface: u32, palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .flex_shrink_0()
        .gap_2()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(rgba(palette.border_rgba))
        .bg(rgb(surface))
        .child(div().text_sm().text_color(rgb(palette.muted)).child(label))
        // Render literal saved text, never interpreting it as links, markup
        // or commands. The exact authority and two-row order come from load.
        .child(div().text_sm().whitespace_normal().child(text.to_owned()))
}

impl Render for RetainedView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let body = match &self.state {
            State::Loading => div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Loading saved transcript…"),
            State::Unavailable => div()
                .text_sm()
                .text_color(rgb(palette.error))
                .child("The saved transcript is unavailable."),
            State::Saved(transcript) => {
                let [prompt, reply] = &transcript.turns;
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("Saved snapshot · {}", transcript.snapshot_sequence)),
                    )
                    .child(saved_row(
                        "You",
                        &prompt.text,
                        palette.user_message,
                        palette,
                    ))
                    .child(saved_row(
                        "Assistant",
                        &reply.text,
                        palette.composer_surface,
                        palette,
                    ))
            }
            State::SavedPreview(transcript) => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(div().text_sm().child(transcript.title().to_owned()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(format!("Completed · {}", transcript.completed_at())),
                )
                .child(saved_row(
                    "You",
                    transcript.prompt(),
                    palette.user_message,
                    palette,
                ))
                .child(saved_row(
                    "Assistant",
                    transcript.reply(),
                    palette.composer_surface,
                    palette,
                )),
        };
        let heading = if matches!(&self.state, State::SavedPreview(_)) {
            "Saved synthetic preview"
        } else {
            "Saved ACP transcript"
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .child(div().text_lg().child(heading))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Read-only"),
            )
            .child(
                div()
                    .id("retained-acp-transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body),
            )
    }
}

pub(crate) fn run(handoff: RetainedHandoff) {
    run_window("T3 Code — Saved ACP Transcript", |cx| {
        RetainedView::open(handoff, cx)
    });
}

pub(crate) fn run_saved_preview(transcript: RetainedPreviewTranscript) {
    run_window("T3 Code — Saved synthetic preview", |_| RetainedView {
        state: State::SavedPreview(Box::new(transcript)),
        scroll: ScrollHandle::new(),
    });
}

fn run_window(
    title: &'static str,
    create: impl FnOnce(&mut Context<RetainedView>) -> RetainedView + 'static,
) {
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, Appearance::System);
        let bounds = Bounds::centered(None, size(px(740.), px(560.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(create)
            },
        );
        if opened.is_ok() {
            cx.activate(true);
        } else {
            eprintln!("Could not open the read-only transcript window.");
            std::process::exit(1);
        }
    });
}
