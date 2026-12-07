//! Dedicated GPUI view for the opt-in synthetic thread search fixture.
//! No native project, provider, settings or workspace state is accepted here.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gpui::{
    App, Application, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, ScrollHandle,
    Stateful, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};

use crate::{
    appearance::{self, Appearance, Palette},
    composer::{self, Composer, SendRequested},
    search_fixture_diagnostic::{SearchEvent, SearchExit, SearchFixtureClient, checked_query},
    search_stream_view_state::SearchState,
};

struct SeededRow {
    id: &'static str,
    label: &'static str,
    text: &'static str,
}

const ROWS: [SeededRow; 2] = [
    SeededRow {
        id: "02cbf2ae-e85f-4bef-9490-6ce04ebd0008",
        label: "Seeded message 1",
        text: "find résumé then release notes online.\n\nleft paragraph\n\nright paragraph\n\nleft break\nright break",
    },
    SeededRow {
        id: "f3a5ed18-6c93-4d5d-b4c8-d191808eef24",
        label: "Seeded message 2",
        text: "résumé and RÉSUMÉ",
    },
];

struct FixtureSearchView {
    client: Arc<SearchFixtureClient>,
    state: SearchState,
    input: Entity<Composer>,
    find_focus: FocusHandle,
    previous_focus: FocusHandle,
    next_focus: FocusHandle,
    transcript_scroll: ScrollHandle,
    submitted_query: Option<String>,
    active_cancel: Option<Arc<AtomicBool>>,
}

impl FixtureSearchView {
    fn edits(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if !input.is_composing()
            && self
                .submitted_query
                .as_deref()
                .is_some_and(|query| query != input.draft())
        {
            self.invalidate_result();
        }
        cx.notify();
    }

    fn invalidate_result(&mut self) {
        self.state.cancel();
        self.submitted_query = None;
        if let Some(cancel) = &self.active_cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if self.active_cancel.is_some()
            || !input.can_send()
            || checked_query(input.draft()).is_err()
        {
            return;
        }
        let query = input.draft().to_owned();
        let (_, Some(generation)) = self.state.begin(&query) else {
            cx.notify();
            return;
        };
        self.submitted_query = Some(query.clone());
        input.focus(window);
        let cancel = Arc::new(AtomicBool::new(false));
        self.active_cancel = Some(cancel.clone());
        let client = self.client.clone();
        // At most provisional, final and Exit; never let a GUI pause block
        // the socket's worker or extend its fixed deadline.
        let (send, events) = async_channel::bounded(3);
        let task = cx.background_executor().spawn(async move {
            client.search(&query, &cancel, |event| {
                if send.try_send(event).is_err() {
                    cancel.store(true, Ordering::Release);
                }
            })
        });
        cx.spawn(async move |view, cx| {
            while let Ok(event) = events.recv().await {
                let valid = view.update(cx, |view, cx| {
                    match event {
                        SearchEvent::Provisional(snapshot) | SearchEvent::Final(snapshot) => {
                            view.state.receive(generation, snapshot);
                            view.reveal_current();
                        }
                        // The worker return confirms that Exit and clean close
                        // were validated; do not commit from a callback alone.
                        SearchEvent::Exit(_) => {}
                    }
                    cx.notify();
                });
                if valid.is_err() {
                    return;
                }
            }
            let settled = matches!(task.await, Ok(SearchExit::Completed));
            let _ = view.update(cx, |view, cx| {
                view.active_cancel = None;
                view.state.complete(generation, settled);
                view.reveal_current();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reveal_current(&self) {
        if let Some(index) = self
            .state
            .current()
            .and_then(|hit| ROWS.iter().position(|row| row.id == hit.entry_id))
        {
            self.transcript_scroll.scroll_to_item(index);
        }
    }

    fn step(&mut self, backwards: bool, cx: &mut Context<Self>) -> bool {
        if self.input.read(cx).is_composing() || !self.state.step(backwards) {
            return false;
        }
        self.reveal_current();
        cx.notify();
        true
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitted_query.as_deref() == Some(self.input.read(cx).draft())
            && self.state.can_step()
        {
            self.step(false, cx);
        } else {
            self.start(window, cx);
        }
    }
}

impl Drop for FixtureSearchView {
    fn drop(&mut self) {
        if let Some(cancel) = &self.active_cancel {
            cancel.store(true, Ordering::Release);
        }
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    palette: Palette,
    window: &Window,
    cx: &mut Context<FixtureSearchView>,
    activate: impl Fn(&mut FixtureSearchView, &mut Window, &mut Context<FixtureSearchView>) + 'static,
) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .rounded_md()
        .px_2()
        .py_1()
        .text_sm()
        .bg(rgb(palette.composer_surface))
        .text_color(rgb(if enabled {
            palette.foreground
        } else {
            palette.muted
        }))
        .border_1()
        .border_color(if enabled && focus.is_focused(window) {
            rgb(palette.action)
        } else {
            rgba(palette.border_rgba)
        })
        .child(label);
    if enabled {
        let activate = std::rc::Rc::new(activate);
        let click = activate.clone();
        let focus_on_click = focus.clone();
        button = button
            .track_focus(focus)
            .tab_stop(true)
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                focus_on_click.focus(window);
                click(view, window, cx);
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    activate(view, window, cx);
                    cx.stop_propagation();
                }
            }));
    }
    button
}

impl Render for FixtureSearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let input = self.input.read(cx);
        let pending = self.active_cancel.is_some();
        let can_find = !pending && input.can_send() && checked_query(input.draft()).is_ok();
        let can_step = self.state.can_step() && !input.is_composing();
        let label = self.state.label();
        let status = if label.is_empty() {
            if pending {
                "Ending the previous search…".to_owned()
            } else if !input.draft().trim().is_empty() && checked_query(input.draft()).is_err() {
                "Use a short, plain-text query on one line.".to_owned()
            } else {
                "Try résumé or release notes.".to_owned()
            }
        } else {
            label
        };
        let active = self.state.current();
        let rows = ROWS.iter().enumerate().map(|(index, row)| {
            let hit = active.filter(|hit| hit.entry_id == row.id);
            div()
                .id(("search-fixture-row", index))
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(rgb(palette.user_message))
                .border_1()
                .border_color(if hit.is_some() {
                    rgb(palette.action)
                } else {
                    rgba(palette.border_rgba)
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(row.label)
                        .children(hit.map(|hit| {
                            div()
                                .text_color(rgb(palette.info))
                                .child(format!("Match {} in this message", hit.occurrence + 1))
                        })),
                )
                .child(div().text_sm().child(row.text))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let input = view.input.read(cx);
                if event.is_held || input.is_composing() {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let modifiers = event.keystroke.modifiers;
                if modifiers.secondary() && modifiers.number_of_modifiers() == 1 && key == "f" {
                    view.input.update(cx, |input, cx| input.select_for_find(cx));
                    view.input.read(cx).focus(window);
                    cx.stop_propagation();
                } else if modifiers.shift
                    && modifiers.number_of_modifiers() == 1
                    && key == "enter"
                    && input.is_focused(window)
                    && view.step(true, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .child(div().text_lg().child("Find in Thread"))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Synthetic search rehearsal. Only the two seeded messages below are searchable; no projects or providers are connected."),
            )
            .child(self.input.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("search-fixture-find", "Find", can_find, &self.find_focus, palette, window, cx, |view, window, cx| view.start(window, cx)))
                    .child(button("search-fixture-previous", "Previous", can_step, &self.previous_focus, palette, window, cx, |view, _, cx| { view.step(true, cx); }))
                    .child(button("search-fixture-next", "Next", can_step, &self.next_focus, palette, window, cx, |view, _, cx| { view.step(false, cx); })),
            )
            .child(div().text_sm().text_color(rgb(palette.info)).child(status))
            .child(
                div()
                    .id("search-fixture-seeded-transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.transcript_scroll)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(rows),
            )
    }
}

pub(crate) fn run(client: SearchFixtureClient, appearance: Appearance) {
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, appearance);
        composer::bind(cx);
        let bounds = Bounds::centered(None, size(px(660.), px(500.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code — Synthetic Find".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(|cx| {
                    let input = cx.new(|cx| {
                        Composer::with_placeholder("Find in seeded messages…", false, cx)
                    });
                    cx.subscribe_in(
                        &input,
                        window,
                        |view: &mut FixtureSearchView, _, _: &SendRequested, window, cx| {
                            view.submit(window, cx);
                        },
                    )
                    .detach();
                    cx.observe(&input, |view: &mut FixtureSearchView, _, cx| view.edits(cx))
                        .detach();
                    input.read(cx).focus(window);
                    FixtureSearchView {
                        client: Arc::new(client),
                        state: SearchState::default(),
                        input,
                        find_focus: cx.focus_handle(),
                        previous_focus: cx.focus_handle(),
                        next_focus: cx.focus_handle(),
                        transcript_scroll: ScrollHandle::new(),
                        submitted_query: None,
                        active_cancel: None,
                    }
                })
            },
        );
        match opened {
            Ok(_) => cx.activate(true),
            Err(_) => {
                eprintln!("Could not open the native synthetic Find window.");
                std::process::exit(1);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_displays_only_distinct_fixed_fixture_rows_without_link_targets() {
        assert_eq!(ROWS.len(), 2);
        assert_ne!(ROWS[0].id, ROWS[1].id);
        assert!(ROWS[0].text.contains("release notes"));
        assert!(ROWS.iter().all(|row| !row.text.contains("https:")));
        assert!(
            !ROWS
                .iter()
                .any(|row| row.text.contains("outside the fixture grant"))
        );
    }
}
