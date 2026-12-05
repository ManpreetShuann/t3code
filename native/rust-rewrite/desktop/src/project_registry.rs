//! Read-only browser for the native project's bundled ACP catalog.
use std::collections::BTreeMap;

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, Window, div, prelude::*, rgb, rgba,
};

use crate::{
    appearance,
    composer::{Composer, SendRequested},
    provider_ui::{RegistryAgent, RegistryResults},
    thread::Session,
};

pub(super) struct Dismiss;

#[derive(Default)]
struct RequestGate {
    generation: u64,
    open: bool,
    raw: String,
}

impl RequestGate {
    fn shift(&mut self, open: bool, raw: &str) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.open = open;
        self.raw = raw.to_owned();
        self.generation
    }

    fn accepts(&self, generation: u64, raw: &str, current: &str) -> bool {
        self.open && self.generation == generation && self.raw == raw && raw == current
    }
}

enum State {
    Idle,
    Loading,
    Rows(Vec<RegistryAgent>),
    Error(&'static str),
}

pub(super) struct View {
    session: Session,
    input: Entity<Composer>,
    gate: RequestGate,
    state: State,
    selected: Option<String>,
    row_focus: BTreeMap<String, FocusHandle>,
    search_focus: FocusHandle,
    back_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
}

impl EventEmitter<Dismiss> for View {}

impl View {
    pub(super) fn new(session: Session, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::with_placeholder("Find a bundled ACP agent…", true, cx));
        cx.subscribe(&input, |view: &mut Self, _, _: &SendRequested, cx| {
            view.search(cx)
        })
        .detach();
        cx.observe(&input, |view: &mut Self, field, cx| {
            if view.gate.open && !field.read(cx).is_composing() {
                let current = field.read(cx).draft();
                if current != view.gate.raw {
                    view.gate.shift(true, current);
                    view.reset();
                }
            }
            cx.notify();
        })
        .detach();
        Self {
            session,
            input,
            gate: RequestGate::default(),
            state: State::Idle,
            selected: None,
            row_focus: BTreeMap::new(),
            search_focus: cx.focus_handle(),
            back_focus: cx.focus_handle(),
            return_focus: None,
        }
    }

    pub(super) fn open(
        &mut self,
        return_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.return_focus = Some(return_focus);
        self.gate.shift(true, "");
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        self.input.read(cx).focus(window);
        self.search(cx);
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.gate.shift(false, "");
        self.return_focus = None;
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        self.reset();
        cx.notify();
    }

    fn reset(&mut self) {
        self.state = State::Idle;
        self.selected = None;
        self.row_focus.clear();
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if !self.gate.open || input.is_composing() {
            return;
        }
        let raw = input.draft().to_owned();
        if matches!(self.state, State::Loading) && self.gate.raw == raw {
            return;
        }
        let generation = self.gate.shift(true, &raw);
        self.reset();
        let query = raw.clone();
        self.state = State::Loading;
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.project_registry_search(&query) });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                let input = view.input.read(cx);
                if !view.gate.accepts(generation, &raw, input.draft()) {
                    if view.gate.open && view.gate.generation == generation {
                        view.reset();
                        cx.notify();
                    }
                    return;
                }
                view.state = match result {
                    Ok(RegistryResults::Available(rows)) => {
                        view.row_focus = rows
                            .iter()
                            .map(|row| (row.id.clone(), cx.focus_handle()))
                            .collect();
                        State::Rows(rows)
                    }
                    Ok(RegistryResults::Disabled) => {
                        State::Error("The bundled registry is unavailable in this preview.")
                    }
                    Err(error) => State::Error(error),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select(&mut self, generation: u64, id: &str, cx: &mut Context<Self>) {
        if self.input.read(cx).is_composing()
            || !self
                .gate
                .accepts(generation, &self.gate.raw, self.input.read(cx).draft())
            || !matches!(&self.state, State::Rows(rows) if rows.iter().any(|row| row.id == id))
        {
            return;
        }
        self.selected = Some(id.to_owned());
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.return_focus.take() {
            previous.focus(window);
        }
        cx.emit(Dismiss);
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.input.read(cx).is_composing() {
            return false;
        }
        if self.selected.take().is_none() {
            self.dismiss(window, cx);
        }
        cx.notify();
        true
    }
}

fn button(
    label: &'static str,
    id: impl Into<gpui::ElementId>,
    focus: &FocusHandle,
    window: &Window,
    cx: &mut Context<View>,
    run: impl Fn(&mut View, &mut Window, &mut Context<View>) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let palette = appearance::current(cx);
    let click = run.clone();
    let click_focus = focus.clone();
    div()
        .id(id)
        .track_focus(focus)
        .tab_stop(true)
        .cursor_pointer()
        .text_sm()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(if focus.is_focused(window) {
            rgb(palette.action)
        } else {
            rgba(0)
        })
        .bg(rgb(palette.composer_surface))
        .child(label)
        .on_click(cx.listener(move |view, _, window, cx| {
            if !view.input.read(cx).is_composing() {
                click_focus.focus(window);
                click(view, window, cx);
            }
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if !event.is_held
                && !view.input.read(cx).is_composing()
                && event.keystroke.modifiers.number_of_modifiers() == 0
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                run(view, window, cx);
                cx.stop_propagation();
            }
        }))
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let mut results = div()
            .id("project-registry-results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();
        let same_input = self.gate.raw == self.input.read(cx).draft();
        match (&self.state, same_input) {
            (State::Loading, true) => results = results.child("Searching the bundled registry…"),
            (State::Error(message), true) => {
                results = results.child(div().text_color(rgb(palette.error)).child(*message));
            }
            (State::Rows(rows), true) => {
                let generation = self.gate.generation;
                let selected = self.selected.as_deref();
                results = results
                    .child(if rows.is_empty() {
                        if self.gate.raw.trim().is_empty() {
                            "No bundled agents are available.".to_owned()
                        } else {
                            "No bundled agents match this search.".to_owned()
                        }
                    } else {
                        format!("{} bundled results", rows.len())
                    })
                    .children(rows.iter().filter_map(|row| {
                        let focus = self.row_focus.get(&row.id)?;
                        let id = row.id.clone();
                        let is_selected = selected == Some(row.id.as_str());
                        Some(
                            div()
                                .id(gpui::SharedString::from(row.id.clone()))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(palette.sidebar))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div().flex().flex_col().child(row.name.clone()).child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(palette.muted))
                                                    .child(format!("{} · {}", row.id, row.version)),
                                            ),
                                        )
                                        .child(button(
                                            "Details",
                                            "project-registry-details",
                                            focus,
                                            window,
                                            cx,
                                            move |view, _, cx| view.select(generation, &id, cx),
                                        )),
                                )
                                .children(is_selected.then(|| {
                                    div().text_sm().child(if row.description.is_empty() {
                                        "No description is bundled.".into()
                                    } else {
                                        row.description.clone()
                                    })
                                })),
                        )
                    }));
            }
            _ => results = results.child("Enter a search, or leave it empty to browse."),
        }
        div()
            .id("project-bundled-acp-registry")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held
                    && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && view.cancel(window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(button(
                        "Back to provider drafts",
                        "project-registry-back",
                        &self.back_focus,
                        window,
                        cx,
                        |view, window, cx| view.dismiss(window, cx),
                    ))
                    .child("Browse ACP Registry"),
            )
            .child(div().text_sm().text_color(rgb(palette.muted)).child(
                "Bundled catalog only. No live lookup, installation, login, or provider launch.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(self.input.clone())
                    .child(button(
                        if matches!(&self.state, State::Error(_)) && same_input {
                            "Retry search"
                        } else {
                            "Search"
                        },
                        "project-registry-search",
                        &self.search_focus,
                        window,
                        cx,
                        |view, _, cx| view.search(cx),
                    )),
            )
            .child(results)
    }
}

#[cfg(test)]
mod tests {
    use super::RequestGate;

    #[test]
    fn project_registry_gate_rejects_changed_input_and_previous_visit() {
        let mut gate = RequestGate::default();
        let first = gate.shift(true, "one");
        assert!(gate.accepts(first, "one", "one"));
        assert!(!gate.accepts(first, "one", "one "));
        gate.shift(true, "two");
        let latest = gate.shift(true, "one");
        assert!(!gate.accepts(first, "one", "one"));
        assert!(gate.accepts(latest, "one", "one"));
        gate.shift(false, "");
        assert!(!gate.accepts(latest, "one", "one"));
    }
}
