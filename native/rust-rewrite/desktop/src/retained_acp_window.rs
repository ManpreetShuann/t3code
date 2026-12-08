//! Dedicated read-only GPUI window for a privately retained ACP transcript.
//! Find keeps only a local query; there is no project shell, workspace or provider.

use gpui::{
    App, Application, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, ScrollHandle,
    Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};

use crate::{
    appearance::{self, Appearance, Palette},
    composer::Composer,
    retained_acp_client::{self, RetainedHandoff, RetainedTranscript},
    retained_preview_viewer::PreviewRecord,
    thread_find,
};

enum State {
    Loading,
    Saved(Box<RetainedTranscript>),
    SavedPreview(Box<PreviewRecord>),
    Unavailable,
}

struct SavedMessage<'a> {
    id: &'static str,
    label: &'static str,
    text: &'a str,
    user: bool,
}

impl<'a> SavedMessage<'a> {
    fn user(id: &'static str, label: &'static str, text: &'a str) -> Self {
        Self {
            id,
            label,
            text,
            user: true,
        }
    }

    fn assistant(id: &'static str, label: &'static str, text: &'a str) -> Self {
        Self {
            id,
            label,
            text,
            user: false,
        }
    }
}

type SavedMessages<'a> = [Option<SavedMessage<'a>>; 4];

fn preview_messages(preview: &PreviewRecord) -> SavedMessages<'_> {
    match preview {
        PreviewRecord::V1(transcript) => [
            Some(SavedMessage::user("prompt", "You", transcript.prompt())),
            Some(SavedMessage::assistant(
                "reply",
                "Assistant",
                transcript.reply(),
            )),
            None,
            None,
        ],
        PreviewRecord::V2(transcript) => {
            let [first, second] = transcript.turns();
            [
                Some(SavedMessage::user(
                    "prompt-1",
                    "You · Turn 1",
                    first.prompt(),
                )),
                Some(SavedMessage::assistant(
                    "reply-1",
                    "Assistant · Turn 1",
                    first.reply(),
                )),
                Some(SavedMessage::user(
                    "prompt-2",
                    "You · Turn 2",
                    second.prompt(),
                )),
                Some(SavedMessage::assistant(
                    "reply-2",
                    "Assistant · Turn 2",
                    second.reply(),
                )),
            ]
        }
    }
}

struct RetainedView {
    state: State,
    scroll: ScrollHandle,
    find_input: Entity<Composer>,
    find: thread_find::State,
    find_open: bool,
    focus: FocusHandle,
    find_button_focus: FocusHandle,
}

impl RetainedView {
    fn new(state: State, cx: &mut Context<Self>) -> Self {
        let find_input =
            cx.new(|cx| Composer::with_placeholder("Find in saved messages…", true, cx));
        cx.observe(&find_input, |view: &mut Self, input, cx| {
            let input = input.read(cx);
            if view.find_open && !input.is_composing() {
                let query = input.draft();
                if let Some(messages) = Self::messages(&view.state) {
                    // Borrow the message fields without allocating or including
                    // titles, IDs, paths or metadata in the search.
                    if view.find.refresh(
                        query,
                        messages.into_iter().flatten().map(|row| (row.id, row.text)),
                    ) {
                        view.scroll_to_hit();
                    }
                    cx.notify();
                }
            }
        })
        .detach();
        Self {
            state,
            scroll: ScrollHandle::new(),
            find_input,
            find: thread_find::State::default(),
            find_open: false,
            focus: cx.focus_handle(),
            find_button_focus: cx.focus_handle(),
        }
    }

    fn messages(state: &State) -> Option<SavedMessages<'_>> {
        match state {
            State::Saved(transcript) => {
                let [prompt, reply] = &transcript.turns;
                Some([
                    Some(SavedMessage::user("prompt", "You", &prompt.text)),
                    Some(SavedMessage::assistant("reply", "Assistant", &reply.text)),
                    None,
                    None,
                ])
            }
            State::SavedPreview(preview) => Some(preview_messages(preview)),
            _ => None,
        }
    }

    fn scroll_to_hit(&self) {
        if let Some(hit) = self.find.current() {
            // The first direct child of the scroll view contains metadata.
            self.scroll.scroll_to_item(hit.row_index + 1);
        }
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if Self::messages(&self.state).is_none() {
            return;
        }
        self.find_open = true;
        self.find_input
            .update(cx, |input, cx| input.select_for_find(cx));
        self.find_input.read(cx).focus(window);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.find = thread_find::State::default();
        self.find_input
            .update(cx, |input, cx| input.set_draft("", cx));
        self.focus.focus(window);
        cx.notify();
    }

    fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_open {
            self.close_find(window, cx);
        } else {
            self.open_find(window, cx);
        }
    }

    fn step_find(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.find.step(backwards) {
            self.scroll_to_hit();
            cx.notify();
        }
    }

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
        Self::new(State::Loading, cx)
    }
}

fn saved_row(
    label: &'static str,
    text: &str,
    surface: u32,
    palette: Palette,
    matches: Vec<thread_find::SourceMatch>,
) -> Div {
    let styled =
        gpui::StyledText::new(text.to_owned()).with_highlights(matches.into_iter().map(|hit| {
            (
                hit.range,
                gpui::HighlightStyle {
                    color: hit.active.then(|| rgb(palette.action_foreground).into()),
                    background_color: Some(if hit.active {
                        rgb(palette.action).into()
                    } else {
                        rgba(palette.selection_rgba).into()
                    }),
                    ..Default::default()
                },
            )
        }));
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
        // or commands. Validated records supply the literal row order.
        .child(div().text_sm().whitespace_normal().child(styled))
}

impl Render for RetainedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                        self.find.source_matches("prompt", &prompt.text),
                    ))
                    .child(saved_row(
                        "Assistant",
                        &reply.text,
                        palette.composer_surface,
                        palette,
                        self.find.source_matches("reply", &reply.text),
                    ))
            }
            State::SavedPreview(transcript) => {
                let mut header = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child(transcript.title().to_owned()));
                let times = match transcript.as_ref() {
                    PreviewRecord::V1(record) => {
                        [Some(format!("Completed · {}", record.completed_at())), None]
                    }
                    PreviewRecord::V2(record) => record
                        .turns()
                        .each_ref()
                        .map(|turn| Some(turn.completed_at().to_owned())),
                };
                for (index, timestamp) in times.into_iter().flatten().enumerate() {
                    let label = if matches!(transcript.as_ref(), PreviewRecord::V2(_)) {
                        format!("Turn {} completed · {timestamp}", index + 1)
                    } else {
                        timestamp
                    };
                    header =
                        header.child(div().text_xs().text_color(rgb(palette.muted)).child(label));
                }
                div().flex().flex_col().gap_3().child(header).children(
                    preview_messages(transcript)
                        .into_iter()
                        .flatten()
                        .map(|row| {
                            saved_row(
                                row.label,
                                row.text,
                                if row.user {
                                    palette.user_message
                                } else {
                                    palette.composer_surface
                                },
                                palette,
                                self.find.source_matches(row.id, row.text),
                            )
                        }),
                )
            }
        };
        let heading = if matches!(&self.state, State::SavedPreview(_)) {
            "Saved synthetic preview"
        } else {
            "Saved ACP transcript"
        };
        let ready = Self::messages(&self.state).is_some();
        let find_button = ready.then(|| {
            div()
                .id("retained-find-trigger")
                .track_focus(&self.find_button_focus)
                .tab_stop(true)
                .border_1()
                .border_color(if self.find_button_focus.is_focused(window) {
                    rgb(palette.action)
                } else {
                    rgba(0)
                })
                .text_xs()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(rgb(palette.sidebar_active))
                .cursor_pointer()
                .child(if self.find_open { "Close Find" } else { "Find" })
                .on_click(cx.listener(|view, _, window, cx| view.toggle_find(window, cx)))
                .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if !event.is_held
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        view.toggle_find(window, cx);
                        cx.stop_propagation();
                    }
                }))
        });
        let find_bar = self.find_open.then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(self.find_input.clone()))
                .child(div().text_xs().child(self.find.label()))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Enter / Shift+Enter · Esc"),
                )
        });
        div()
            .id("retained-window")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let input = view.find_input.read(cx);
                if input.is_composing() {
                    return;
                }
                let modifiers = event.keystroke.modifiers;
                let count = modifiers.number_of_modifiers();
                let key = event.keystroke.key.as_str();
                if key == "f"
                    && count == 1
                    && modifiers.secondary()
                    && !event.is_held
                    && Self::messages(&view.state).is_some()
                {
                    view.open_find(window, cx);
                } else if view.find_open && key == "escape" && count == 0 && !event.is_held {
                    view.close_find(window, cx);
                } else if view.find_open
                    && input.is_focused(window)
                    && key == "enter"
                    && (count == 0 || count == 1 && modifiers.shift)
                    && !event.is_held
                {
                    view.step_find(modifiers.shift, cx);
                } else {
                    return;
                }
                cx.stop_propagation();
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_lg().child(heading))
                    .children(find_button),
            )
            .children(find_bar)
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Read-only"),
            )
            .child(
                body.id("retained-acp-transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll),
            )
    }
}

pub(crate) fn run(handoff: RetainedHandoff) {
    run_window("T3 Code — Saved ACP Transcript", |cx| {
        RetainedView::open(handoff, cx)
    });
}

pub(crate) fn run_saved_preview(transcript: PreviewRecord) {
    run_window("T3 Code — Saved synthetic preview", |cx| {
        RetainedView::new(State::SavedPreview(Box::new(transcript)), cx)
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
                let view = cx.new(create);
                view.read(cx).focus.focus(window);
                view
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

#[cfg(test)]
mod tests {
    use super::*;
    use t3_native_protocol::{
        RetainedPreviewTranscript, RetainedPreviewTranscriptV2, RetainedPreviewTurn,
    };

    #[test]
    fn retained_find_uses_only_literal_saved_bodies_in_display_order() {
        let saved = State::SavedPreview(Box::new(PreviewRecord::V1(
            RetainedPreviewTranscript::new(
                "Private header".into(),
                "Café".into(),
                "Literal <TAG> and CAFÉ".into(),
                "2026-12-08T04:00:00.000Z".into(),
            )
            .unwrap(),
        )));
        let [Some(prompt), Some(reply), None, None] = RetainedView::messages(&saved).unwrap()
        else {
            panic!("expected one saved turn");
        };
        let mut find = thread_find::State::default();
        let rows = [(prompt.id, prompt.text), (reply.id, reply.text)];
        assert_eq!([prompt.id, reply.id], ["prompt", "reply"]);
        find.refresh("header", rows);
        assert_eq!(find.label(), "0/0");
        assert!(find.refresh("CAFÉ", rows));
        assert_eq!(find.current().unwrap().row_index, 0);
        assert!(find.step(false));
        assert_eq!(find.current().unwrap().row_index, 1);
        assert_eq!(find.label(), "2/2");
        assert_eq!(find.source_matches(reply.id, reply.text).len(), 1);
        assert!(RetainedView::messages(&State::Loading).is_none());
    }

    #[test]
    fn retained_two_turn_rows_have_unique_search_ids_and_literal_display_order() {
        let time = "2026-12-08T04:00:00.000Z";
        let record = PreviewRecord::V2(
            RetainedPreviewTranscriptV2::new(
                "Not searched".into(),
                [
                    RetainedPreviewTurn::new(
                        "<TAG> first".into(),
                        "**TAG one**".into(),
                        time.into(),
                    )
                    .unwrap(),
                    RetainedPreviewTurn::new(
                        "<TAG> second".into(),
                        "**TAG two**".into(),
                        time.into(),
                    )
                    .unwrap(),
                ],
            )
            .unwrap(),
        );
        let rows: Vec<_> = preview_messages(&record)
            .into_iter()
            .flatten()
            .map(|row| (row.id, row.label, row.text))
            .collect();
        assert_eq!(
            rows,
            [
                ("prompt-1", "You · Turn 1", "<TAG> first"),
                ("reply-1", "Assistant · Turn 1", "**TAG one**"),
                ("prompt-2", "You · Turn 2", "<TAG> second"),
                ("reply-2", "Assistant · Turn 2", "**TAG two**"),
            ]
        );
        let mut find = thread_find::State::default();
        find.refresh("turn", rows.iter().map(|&(id, _, text)| (id, text)));
        assert_eq!(find.label(), "0/0");
        assert!(find.refresh("TAG", rows.iter().map(|&(id, _, text)| (id, text))));
        for (index, (id, _, text)) in rows.into_iter().enumerate() {
            assert_eq!(find.current().unwrap().row_index, index);
            assert!(find.source_matches(id, text)[0].active);
            assert!(find.step(false));
        }
        assert_eq!(find.label(), "1/4");
    }
}
