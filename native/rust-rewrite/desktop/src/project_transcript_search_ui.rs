//! Explicit search over completed synthetic project messages, not the composer.
use gpui::{
    Context, Div, Entity, EventEmitter, FocusHandle, KeyDownEvent, ScrollHandle, Stateful, Window,
    div, prelude::*, rgb, rgba,
};

use crate::{
    appearance,
    composer::{Composer, SendRequested},
    thread::{Session, TranscriptSearchResults, TranscriptSearchRole},
};

pub(super) struct Dismiss;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct OpenThread {
    pub(super) project_id: String,
    pub(super) thread_id: String,
    pub(super) archived: bool,
    pub(super) command_id: String,
    pub(super) ordinal: u64,
    pub(super) role: TranscriptSearchRole,
    generation: u64,
}

#[derive(Default)]
struct Gate {
    generation: u64,
    open: bool,
    raw: String,
    include_archived: bool,
}

impl Gate {
    fn reset(&mut self, open: bool, raw: String, include_archived: bool) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.open = open;
        self.raw = raw;
        self.include_archived = include_archived;
        self.generation
    }

    fn matches(&self, generation: u64, raw: &str, include_archived: bool) -> bool {
        self.open
            && self.generation == generation
            && self.raw == raw
            && self.include_archived == include_archived
    }
}

enum State {
    Idle,
    Loading,
    Ready(TranscriptSearchResults),
    Failed(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListFocus {
    Query,
    SearchControl,
    Result(usize),
}

fn navigation_target(focus: ListFocus, key: &str, count: usize) -> Option<ListFocus> {
    if count == 0 {
        return None;
    }
    match (focus, key) {
        (ListFocus::Query | ListFocus::SearchControl, "down") => Some(ListFocus::Result(0)),
        (ListFocus::Result(index), _) if index >= count => None,
        (ListFocus::Result(0), "up") => Some(ListFocus::Query),
        (ListFocus::Result(index), "up") => Some(ListFocus::Result(index - 1)),
        (ListFocus::Result(index), "down") => Some(ListFocus::Result((index + 1).min(count - 1))),
        (ListFocus::Result(_), "home") => Some(ListFocus::Result(0)),
        (ListFocus::Result(_), "end") => Some(ListFocus::Result(count - 1)),
        _ => None,
    }
}

fn query_enter_searches(has_current_attempt: bool, exact_current_query: bool) -> bool {
    !has_current_attempt || !exact_current_query
}

fn button_activation(key: &str, modifier_count: u8, held: bool) -> bool {
    !held && modifier_count == 0 && matches!(key, "enter" | "space")
}

pub(super) struct View {
    session: Session,
    input: Entity<Composer>,
    gate: Gate,
    state: State,
    row_focus: Vec<FocusHandle>,
    scroll: ScrollHandle,
    search_focus: FocusHandle,
    archived_focus: FocusHandle,
    back_focus: FocusHandle,
    open_error: Option<&'static str>,
}

impl EventEmitter<Dismiss> for View {}
impl EventEmitter<OpenThread> for View {}

impl View {
    pub(super) fn new(session: Session, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::with_placeholder("Search literal text…", false, cx));
        cx.subscribe(&input, |view: &mut Self, _, _: &SendRequested, cx| {
            view.submit_query(cx)
        })
        .detach();
        cx.observe(&input, |view: &mut Self, field, cx| {
            let field = field.read(cx);
            if view.gate.open && !field.is_composing() && view.gate.raw != field.draft() {
                view.gate
                    .reset(true, field.draft().to_owned(), view.gate.include_archived);
                view.clear_result();
            }
            cx.notify();
        })
        .detach();
        Self {
            session,
            input,
            gate: Gate::default(),
            state: State::Idle,
            row_focus: Vec::new(),
            scroll: ScrollHandle::new(),
            search_focus: cx.focus_handle(),
            archived_focus: cx.focus_handle(),
            back_focus: cx.focus_handle(),
            open_error: None,
        }
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gate.reset(true, String::new(), false);
        self.clear_result();
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        self.input.read(cx).focus(window);
        cx.notify();
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.gate.reset(false, String::new(), false);
        self.clear_result();
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        cx.notify();
    }

    pub(super) fn reject_open(&mut self, cx: &mut Context<Self>) {
        self.open_error = Some(
            "That thread no longer matches the current project catalog. Return to Projects and reload before trying again.",
        );
        cx.notify();
    }

    pub(super) fn is_current_open(&self, request: &OpenThread, cx: &gpui::App) -> bool {
        let input = self.input.read(cx);
        !input.is_composing()
            && self.gate.matches(
                request.generation,
                input.draft(),
                self.gate.include_archived,
            )
            && (!request.archived || self.gate.include_archived)
            && matches!(&self.state, State::Ready(results) if results.hits.iter().any(|hit|
                hit.project_id == request.project_id && hit.thread_id == request.thread_id
                    && hit.archived == request.archived
                    && hit.ordinal == request.ordinal && hit.command_id == request.command_id
                    && hit.role == request.role
            ))
    }

    fn clear_result(&mut self) {
        self.state = State::Idle;
        self.open_error = None;
        self.row_focus.clear();
        // Drop any pending focus-scroll request from the previous generation.
        self.scroll = ScrollHandle::new();
    }

    fn toggle_archived(&mut self, cx: &mut Context<Self>) {
        if !self.gate.open || self.input.read(cx).is_composing() {
            return;
        }
        self.gate.reset(
            true,
            self.input.read(cx).draft().to_owned(),
            !self.gate.include_archived,
        );
        self.clear_result();
        cx.notify();
    }

    fn submit_query(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if !self.gate.open || !input.can_send() {
            return;
        }
        // GPUI dispatches the composer's Submit action before raw
        // KeyDown, and that action cannot distinguish a held Enter. Query
        // submission must never open a hit, even if the first press's
        // asynchronous search settles before a repeat. Open remains on the
        // focused result row's fresh physical activation path.
        if query_enter_searches(
            !matches!(self.state, State::Idle),
            self.gate.raw == input.draft(),
        ) {
            self.search(cx);
        }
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
        let include_archived = self.gate.include_archived;
        let generation = self.gate.reset(true, raw.clone(), include_archived);
        self.clear_result();
        self.state = State::Loading;
        let session = self.session.clone();
        let query = raw.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.search_project_transcript(&query, include_archived) });
        cx.spawn(async move |view, cx| {
            let results = request.await;
            let _ = view.update(cx, |view, cx| {
                if !view.gate.matches(generation, &raw, include_archived) {
                    return;
                }
                if view.input.read(cx).draft() != raw {
                    view.clear_result();
                    cx.notify();
                    return;
                }
                view.state = match results {
                    Ok(results) => {
                        view.row_focus = results.hits.iter().map(|_| cx.focus_handle()).collect();
                        State::Ready(results)
                    }
                    Err(error) => State::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn navigate(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let input = self.input.read(cx);
        let State::Ready(results) = &self.state else {
            return false;
        };
        if !self.gate.open
            || self.gate.raw != input.draft()
            || input.is_composing()
            || event.keystroke.modifiers.number_of_modifiers() != 0
        {
            return false;
        }
        let current = if input.is_focused(window) {
            ListFocus::Query
        } else if self.search_focus.is_focused(window) {
            ListFocus::SearchControl
        } else if let Some(row) = self
            .row_focus
            .iter()
            .position(|focus| focus.is_focused(window))
        {
            ListFocus::Result(row)
        } else {
            return false;
        };
        match navigation_target(current, event.keystroke.key.as_str(), results.hits.len()) {
            Some(ListFocus::Query) => input.focus(window),
            Some(ListFocus::Result(index)) => {
                let Some(focus) = self.row_focus.get(index) else {
                    return false;
                };
                focus.focus(window);
                // Child zero holds both status lines, so even a truncated
                // response has exactly one banner before the first hit.
                self.scroll.scroll_to_item(index + 1);
            }
            Some(ListFocus::SearchControl) | None => return false,
        }
        cx.notify();
        true
    }

    fn open_hit(&mut self, generation: u64, index: usize, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if input.is_composing()
            || !self
                .gate
                .matches(generation, input.draft(), self.gate.include_archived)
        {
            return;
        }
        if let State::Ready(results) = &self.state
            && let Some(hit) = results.hits.get(index)
            && (!hit.archived || self.gate.include_archived)
        {
            cx.emit(OpenThread {
                project_id: hit.project_id.clone(),
                thread_id: hit.thread_id.clone(),
                archived: hit.archived,
                command_id: hit.command_id.clone(),
                ordinal: hit.ordinal,
                role: hit.role,
                generation,
            });
        }
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    focus: &FocusHandle,
    window: &Window,
    cx: &mut Context<View>,
    action: impl Fn(&mut View, &mut Window, &mut Context<View>) + Clone + 'static,
) -> Stateful<Div> {
    let palette = appearance::current(cx);
    let click = action.clone();
    let activation_focus = focus.clone();
    div()
        .id(id)
        .track_focus(focus)
        .tab_stop(true)
        .cursor_pointer()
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
        .text_sm()
        .child(label)
        .on_click(cx.listener(move |view, _, window, cx| {
            if !view.input.read(cx).is_composing() {
                activation_focus.focus(window);
                click(view, window, cx);
            }
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if !view.input.read(cx).is_composing()
                && button_activation(
                    event.keystroke.key.as_str(),
                    event.keystroke.modifiers.number_of_modifiers(),
                    event.is_held,
                )
            {
                action(view, window, cx);
                cx.stop_propagation();
            }
        }))
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let mut list = div()
            .id("project-transcript-search-results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .gap_2();
        let input = self.input.read(cx);
        let current = self.gate.raw == input.draft();
        let error = matches!(self.state, State::Failed(_)) && current;
        match (&self.state, current) {
            (State::Loading, true) => list = list.child("Searching saved messages…"),
            (State::Failed(error), true) => {
                list = list.child(div().text_color(rgb(palette.error)).child(*error));
            }
            (State::Ready(results), true) => {
                let generation = self.gate.generation;
                list = list
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(if results.hits.is_empty() {
                                "No saved messages matched this search.".into()
                            } else {
                                format!("{} saved message matches shown", results.hits.len())
                            })
                            .children(results.truncated.then(|| {
                                div().text_xs().text_color(rgb(palette.muted)).child(
                                    "More matches may exist. Refine the search to narrow the results.",
                                )
                            })),
                    )
                    .children(results.hits.iter().zip(&self.row_focus).enumerate().map(
                        |(index, (hit, focus))| {
                            let role = match hit.role {
                                TranscriptSearchRole::User => "You",
                                TranscriptSearchRole::Assistant => "Assistant",
                            };
                            div()
                                .id(("project-transcript-hit", index))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(if focus.is_focused(window) {
                                    palette.sidebar_active
                                } else {
                                    palette.sidebar
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(hit.thread_title.clone())
                                        .child(button(
                                            "project-transcript-show-message",
                                            "Show message",
                                            focus,
                                            window,
                                            cx,
                                            move |view, _, cx| view.open_hit(generation, index, cx),
                                        )),
                                )
                                .child(div().text_xs().text_color(rgb(palette.muted)).child(
                                    format!(
                                        "{} · {} · Turn {}{}",
                                        hit.project_title,
                                        role,
                                        hit.ordinal,
                                        if hit.archived { " · Archived" } else { "" },
                                    ),
                                ))
                                .child(div().text_sm().child(hit.snippet.clone()))
                        },
                    ));
            }
            _ => list = list.child("Enter at least two characters, then select Search."),
        }
        div()
            .id("project-search-saved-messages")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if view.navigate(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if !event.is_held
                    && !view.input.read(cx).is_composing()
                    && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                {
                    cx.emit(Dismiss);
                    cx.stop_propagation();
                }
            }))
            .child(
                div().flex().flex_wrap().gap_2().items_center()
                    .child(button("project-transcript-back", "Back to projects", &self.back_focus, window, cx, |_, _, cx| cx.emit(Dismiss)))
                    .child("Search saved messages"),
            )
            .child(
                div().flex().flex_wrap().gap_2().items_center()
                    .child(self.input.clone())
                    .child(button(
                        "project-transcript-submit", if error { "Retry search" } else { "Search" },
                        &self.search_focus, window, cx, |view, _, cx| view.search(cx),
                    ))
                    .child(button(
                        "project-transcript-archive-filter",
                        if self.gate.include_archived { "Include archived: on" } else { "Include archived: off" },
                        &self.archived_focus, window, cx, |view, _, cx| view.toggle_archived(cx),
                    )),
            )
            .children(matches!(&self.state, State::Ready(results) if current && !results.hits.is_empty()).then(|| {
                div().text_xs().text_color(rgb(palette.muted)).child(
                    "↓ from the query or Search to browse · Enter to show the focused message",
                )
            }))
            .children(self.open_error.map(|error| div().text_sm().text_color(rgb(palette.error)).child(error)))
            .child(list)
            .child(div().text_xs().text_color(rgb(palette.muted)).child(
                "Completed Preview messages only, not unsent drafts or in-flight text. Older matches may require loading more history.",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_control_enters_only_ready_results_without_stealing_other_keys() {
        let control = ListFocus::SearchControl;
        assert_eq!(navigation_target(control, "down", 0), None);
        assert_eq!(
            navigation_target(control, "down", 24),
            Some(ListFocus::Result(0))
        );
        for key in ["up", "home", "end", "enter", "space", "tab"] {
            assert_eq!(navigation_target(control, key, 24), None);
        }
    }

    #[test]
    fn transcript_search_navigation_preserves_query_editing_and_targets_only_real_rows() {
        use ListFocus::{Query, Result};
        assert_eq!(navigation_target(Query, "down", 0), None);
        for key in ["up", "home", "end", "enter", "left", "right"] {
            assert_eq!(navigation_target(Query, key, 24), None);
        }
        assert_eq!(navigation_target(Query, "down", 24), Some(Result(0)));
        assert_eq!(navigation_target(Result(0), "up", 24), Some(Query));
        assert_eq!(navigation_target(Result(0), "down", 24), Some(Result(1)));
        assert_eq!(navigation_target(Result(23), "down", 24), Some(Result(23)));
        assert_eq!(navigation_target(Result(22), "end", 24), Some(Result(23)));
        assert_eq!(navigation_target(Result(23), "home", 24), Some(Result(0)));
        assert_eq!(navigation_target(Result(24), "up", 24), None);
        assert_eq!(navigation_target(Result(0), "enter", 24), None);
    }

    #[test]
    fn repeat_query_submission_cannot_relaunch_current_search_or_activate_a_result() {
        assert!(query_enter_searches(false, true));
        assert!(query_enter_searches(true, false));
        // The pending request, its result, and a possible error continue
        // sharing the exact attempted query as the user holds Enter.
        assert!(!query_enter_searches(true, true));
        assert_eq!(navigation_target(ListFocus::Query, "enter", 24), None);
        assert_eq!(
            navigation_target(ListFocus::Query, "down", 24),
            Some(ListFocus::Result(0))
        );
    }

    #[test]
    fn focused_result_requires_fresh_physical_activation() {
        assert!(button_activation("enter", 0, false));
        assert!(button_activation("space", 0, false));
        assert!(!button_activation("enter", 0, true));
        assert!(!button_activation("space", 0, true));
        assert!(!button_activation("enter", 1, false));
        assert!(!button_activation("down", 0, false));
    }

    #[test]
    fn transcript_search_query_gate_rejects_old_text_archive_and_previous_visits() {
        let mut gate = Gate::default();
        let first = gate.reset(true, "fixture".into(), false);
        assert!(gate.matches(first, "fixture", false));
        assert!(!gate.matches(first, "fixture ", false));
        assert!(!gate.matches(first, "fixture", true));
        let archived = gate.reset(true, "fixture".into(), true);
        assert!(!gate.matches(first, "fixture", false));
        assert!(gate.matches(archived, "fixture", true));
        gate.reset(false, String::new(), false);
        assert!(!gate.matches(archived, "fixture", true));
        let reopened = gate.reset(true, "fixture".into(), true);
        assert!(!gate.matches(archived, "fixture", true));
        assert!(gate.matches(reopened, "fixture", true));
    }
}
