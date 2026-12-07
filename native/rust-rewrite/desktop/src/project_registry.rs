//! Read-only browser for the native project's bundled ACP catalog.
use std::{collections::BTreeMap, time::Duration};

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, ScrollHandle, Task, Window, div,
    prelude::*, rgb, rgba,
};

use crate::{
    appearance,
    composer::{Composer, SendRequested},
    provider_ui::{RegistryAgent, RegistryResults},
    thread::Session,
};

pub(super) struct Dismiss;
pub(super) struct LocalDraftRequested(u64);

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
const MAX_QUERY_UTF16_UNITS: usize = 120;
const INVALID_QUERY: &str = "Registry search accepts up to 120 characters on one line.";

fn validate_search_input(raw: &str) -> Result<(), &'static str> {
    if raw.encode_utf16().take(MAX_QUERY_UTF16_UNITS + 1).count() > MAX_QUERY_UTF16_UNITS
        || raw.chars().any(char::is_control)
    {
        return Err(INVALID_QUERY);
    }
    Ok(())
}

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

    // Composing text is provisional. Do not submit it or invalidate the
    // committed query until the input commits its edit.
    fn commit_edit(&mut self, raw: &str, composing: bool) -> Option<u64> {
        (self.open && !composing && self.raw != raw).then(|| self.shift(true, raw))
    }

    fn accepts(&self, generation: u64, raw: &str, current: &str) -> bool {
        self.open && self.generation == generation && self.raw == raw && raw == current
    }
}

fn local_draft_requested(
    allowed: bool,
    gate: &RequestGate,
    request: &LocalDraftRequested,
    current: &str,
    composing: bool,
) -> bool {
    allowed && !composing && gate.accepts(request.0, &gate.raw, current)
}

#[derive(Clone, Copy)]
enum Navigate {
    Next,
    Previous,
    First,
    Last,
}

impl Navigate {
    fn from_key(key: &str) -> Option<Self> {
        match key {
            "down" => Some(Self::Next),
            "up" => Some(Self::Previous),
            "home" => Some(Self::First),
            "end" => Some(Self::Last),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowseFocus {
    Query,
    Result(usize),
}

fn navigation_target(focus: BrowseFocus, key: Navigate, len: usize) -> Option<BrowseFocus> {
    if len == 0 {
        return None;
    }
    match (focus, key) {
        (BrowseFocus::Query, Navigate::Next) => Some(BrowseFocus::Result(0)),
        (BrowseFocus::Query, _) => None,
        (BrowseFocus::Result(index), _) if index >= len => None,
        (BrowseFocus::Result(0), Navigate::Previous) => Some(BrowseFocus::Query),
        (BrowseFocus::Result(index), Navigate::Previous) => Some(BrowseFocus::Result(index - 1)),
        (BrowseFocus::Result(index), Navigate::Next) => {
            Some(BrowseFocus::Result((index + 1).min(len - 1)))
        }
        (BrowseFocus::Result(_), Navigate::First) => Some(BrowseFocus::Result(0)),
        (BrowseFocus::Result(_), Navigate::Last) => Some(BrowseFocus::Result(len - 1)),
    }
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Waiting(Vec<RegistryAgent>),
    Loading(Option<Vec<RegistryAgent>>),
    Rows(Vec<RegistryAgent>),
    Disabled(Option<Vec<RegistryAgent>>),
    Error(&'static str, Option<Vec<RegistryAgent>>),
}

impl State {
    fn take_last_success(&mut self) -> Option<Vec<RegistryAgent>> {
        match std::mem::take(self) {
            Self::Idle => None,
            Self::Waiting(rows) | Self::Rows(rows) => Some(rows),
            Self::Loading(rows) | Self::Disabled(rows) | Self::Error(_, rows) => rows,
        }
    }

    fn wait(&mut self) {
        *self = self.take_last_success().map_or(Self::Idle, Self::Waiting);
    }

    fn begin(&mut self) {
        *self = Self::Loading(self.take_last_success());
    }

    fn finish(&mut self, result: Result<RegistryResults, &'static str>) {
        *self = match result {
            Ok(RegistryResults::Available(rows)) => Self::Rows(rows),
            Ok(RegistryResults::Disabled) => Self::Disabled(self.take_last_success()),
            Err(error) => Self::Error(error, self.take_last_success()),
        };
    }

    fn prior_rows(&self) -> Option<&[RegistryAgent]> {
        match self {
            Self::Waiting(rows) | Self::Rows(rows) => Some(rows),
            Self::Loading(rows) | Self::Disabled(rows) | Self::Error(_, rows) => rows.as_deref(),
            Self::Idle => None,
        }
    }

    fn search_label(&self, same_input: bool) -> &'static str {
        if same_input && matches!(self, Self::Error(..)) {
            "Retry search"
        } else {
            "Search"
        }
    }

    fn waiting(&self) -> bool {
        matches!(self, Self::Idle | Self::Waiting(_))
    }

    fn active_rows(
        &self,
        gate: &RequestGate,
        generation: u64,
        current: &str,
        composing: bool,
    ) -> Option<&[RegistryAgent]> {
        match self {
            Self::Rows(rows) if !composing && gate.accepts(generation, &gate.raw, current) => {
                Some(rows)
            }
            _ => None,
        }
    }
}

fn selected_registry_id<'a>(
    rows: Option<&'a [RegistryAgent]>,
    selected: Option<&str>,
    id: &str,
) -> Option<&'a str> {
    if selected != Some(id) {
        return None;
    }
    rows?
        .iter()
        .find(|row| row.id == id)
        .map(|row| row.id.as_str())
}

/// The bundled contract has no website or repository field. Keep the
/// original registry's contextual About information in a local disclosure,
/// without inventing a destination or turning fixture text into a link.
#[derive(Debug, PartialEq, Eq)]
struct AboutAgent<'a> {
    heading: String,
    registry_id: &'a str,
    version: &'a str,
    description: &'a str,
}

impl<'a> AboutAgent<'a> {
    fn bundled(row: &'a RegistryAgent) -> Self {
        Self {
            heading: format!("About {}", row.name),
            registry_id: &row.id,
            version: &row.version,
            description: if row.description.trim().is_empty() {
                "No description is bundled."
            } else {
                &row.description
            },
        }
    }
}

pub(super) struct View {
    session: Session,
    input: Entity<Composer>,
    gate: RequestGate,
    state: State,
    debounce: Option<Task<()>>,
    selected: Option<String>,
    copied: bool,
    copy_focus: FocusHandle,
    row_focus: BTreeMap<String, FocusHandle>,
    results_scroll: ScrollHandle,
    search_focus: FocusHandle,
    local_draft_focus: FocusHandle,
    local_draft_allowed: bool,
    clear_focus: FocusHandle,
    back_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
}

impl EventEmitter<Dismiss> for View {}
impl EventEmitter<LocalDraftRequested> for View {}

impl View {
    pub(super) fn new(session: Session, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| Composer::with_placeholder("Find a bundled ACP agent…", true, cx));
        cx.subscribe(&input, |view: &mut Self, _, _: &SendRequested, cx| {
            view.search(cx)
        })
        .detach();
        cx.observe(&input, |view: &mut Self, field, cx| {
            let input = field.read(cx);
            if let Some(generation) = view.gate.commit_edit(input.draft(), input.is_composing()) {
                let validation = validate_search_input(input.draft());
                view.reset_interactions();
                match validation {
                    Ok(()) => {
                        view.state.wait();
                        view.schedule_search(generation, cx);
                    }
                    Err(error) => {
                        view.debounce = None;
                        view.state.finish(Err(error));
                    }
                }
            } else if view.gate.open
                && !input.is_composing()
                && view.state.waiting()
                && view.debounce.is_none()
            {
                // A timer may have expired during composition; resume only
                // when the input notifies us that composition has ended.
                view.schedule_search(view.gate.generation, cx);
            }
            cx.notify();
        })
        .detach();
        Self {
            session,
            input,
            gate: RequestGate::default(),
            state: State::Idle,
            debounce: None,
            selected: None,
            copied: false,
            copy_focus: cx.focus_handle(),
            row_focus: BTreeMap::new(),
            results_scroll: ScrollHandle::new(),
            search_focus: cx.focus_handle(),
            local_draft_focus: cx.focus_handle(),
            local_draft_allowed: false,
            clear_focus: cx.focus_handle(),
            back_focus: cx.focus_handle(),
            return_focus: None,
        }
    }

    pub(super) fn open(
        &mut self,
        return_focus: FocusHandle,
        local_draft_allowed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.return_focus = Some(return_focus);
        self.local_draft_allowed = local_draft_allowed;
        self.state = State::Idle;
        self.gate.shift(true, "");
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        self.input.read(cx).focus(window);
        self.search(cx);
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.gate.shift(false, "");
        self.return_focus = None;
        self.local_draft_allowed = false;
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        self.debounce = None;
        self.state = State::Idle;
        self.reset_interactions();
        cx.notify();
    }

    pub(super) fn set_local_draft_allowed(&mut self, allowed: bool, cx: &mut Context<Self>) {
        if self.local_draft_allowed != allowed {
            self.local_draft_allowed = allowed;
            cx.notify();
        }
    }

    pub(super) fn accepts_local_draft(
        &self,
        request: &LocalDraftRequested,
        cx: &gpui::App,
    ) -> bool {
        let input = self.input.read(cx);
        local_draft_requested(
            self.local_draft_allowed,
            &self.gate,
            request,
            input.draft(),
            input.is_composing(),
        )
    }

    fn request_local_draft(&self, generation: u64, cx: &mut Context<Self>) {
        let request = LocalDraftRequested(generation);
        if self.accepts_local_draft(&request, cx) {
            cx.emit(request);
        }
    }

    fn reset_interactions(&mut self) {
        self.selected = None;
        self.copied = false;
        self.row_focus.clear();
        self.results_scroll = ScrollHandle::new();
    }

    fn schedule_search(&mut self, generation: u64, cx: &mut Context<Self>) {
        let raw = self.gate.raw.clone();
        let timer = cx.background_executor().timer(SEARCH_DEBOUNCE);
        self.debounce = Some(cx.spawn(async move |view, cx| {
            timer.await;
            let _ = view.update(cx, |view, cx| {
                if view.gate.open && view.gate.generation == generation {
                    view.debounce = None;
                    let input = view.input.read(cx);
                    if view.gate.accepts(generation, &raw, input.draft()) && !input.is_composing() {
                        view.search(cx);
                    }
                }
            });
        }));
    }

    fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gate.open || self.input.read(cx).is_composing() {
            return;
        }
        self.input.update(cx, |input, cx| input.set_draft("", cx));
        self.input.read(cx).focus(window);
        self.search(cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if !self.gate.open || input.is_composing() {
            return;
        }
        if let Err(error) = validate_search_input(input.draft()) {
            self.debounce = None;
            self.gate.shift(true, input.draft());
            self.reset_interactions();
            self.state.finish(Err(error));
            cx.notify();
            return;
        }
        let raw = input.draft().to_owned();
        if matches!(self.state, State::Loading(_)) && self.gate.raw == raw {
            return;
        }
        self.debounce = None;
        let generation = self.gate.shift(true, &raw);
        self.reset_interactions();
        let query = raw.clone();
        self.state.begin();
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
                        view.state.wait();
                        view.reset_interactions();
                        cx.notify();
                    }
                    return;
                }
                view.state.finish(result);
                if let State::Rows(rows) = &view.state {
                    view.row_focus = rows
                        .iter()
                        .map(|row| (row.id.clone(), cx.focus_handle()))
                        .collect();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select(&mut self, generation: u64, id: &str, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        if !self
            .state
            .active_rows(&self.gate, generation, input.draft(), input.is_composing())
            .is_some_and(|rows| rows.iter().any(|row| row.id == id))
        {
            return;
        }
        self.copied = false;
        self.selected = if self.selected.as_deref() == Some(id) {
            None
        } else {
            Some(id.to_owned())
        };
        cx.notify();
    }

    fn copy_selected(&mut self, generation: u64, id: &str, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let rows =
            self.state
                .active_rows(&self.gate, generation, input.draft(), input.is_composing());
        let Some(loaded_id) = selected_registry_id(rows, self.selected.as_deref(), id) else {
            return;
        };
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(loaded_id.to_owned()));
        self.copied = true;
        cx.notify();
    }

    fn navigate(&mut self, key: Navigate, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let input = self.input.read(cx);
        let Some(rows) = self.state.active_rows(
            &self.gate,
            self.gate.generation,
            input.draft(),
            input.is_composing(),
        ) else {
            return false;
        };
        let current = if input.is_focused(window) {
            BrowseFocus::Query
        } else if let Some(index) = rows.iter().position(|row| {
            self.row_focus
                .get(&row.id)
                .is_some_and(|focus| focus.is_focused(window))
        }) {
            BrowseFocus::Result(index)
        } else {
            return false;
        };
        match navigation_target(current, key, rows.len()) {
            Some(BrowseFocus::Query) => input.focus(window),
            Some(BrowseFocus::Result(index)) => {
                let Some(focus) = self.row_focus.get(&rows[index].id) else {
                    return false;
                };
                focus.focus(window);
                // The count banner is the first direct child. Align the row's
                // action near the top even when its expanded details are long.
                self.results_scroll.scroll_to_top_of_item(index + 1);
            }
            None => return false,
        }
        cx.notify();
        true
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
        let input = self.input.read(cx);
        if input.is_focused(window) && !input.draft().is_empty() {
            self.clear_query(window, cx);
        } else if let Some(id) = self.selected.take() {
            self.copied = false;
            if self.copy_focus.is_focused(window)
                && let Some(focus) = self.row_focus.get(&id)
            {
                focus.focus(window);
            }
        } else {
            self.dismiss(window, cx);
        }
        cx.notify();
        true
    }
}

fn details_action_label(name: &str, open: bool) -> String {
    let mut chars = name.trim().chars();
    let mut name: String = chars
        .by_ref()
        .take(40)
        .map(|ch| {
            if ch.is_whitespace() || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect();
    name.truncate(name.trim_end().len());
    if name.is_empty() {
        return if open { "Hide details" } else { "About agent" }.into();
    }
    if chars.next().is_some() {
        name.push('…');
    }
    if open {
        format!("Hide details for {name}")
    } else {
        format!("About {name}")
    }
}

fn button(
    label: impl Into<gpui::SharedString>,
    id: impl Into<gpui::ElementId>,
    focus: &FocusHandle,
    window: &Window,
    cx: &mut Context<View>,
    run: impl Fn(&mut View, &mut Window, &mut Context<View>) + Clone + 'static,
) -> gpui::Stateful<gpui::Div> {
    let label: gpui::SharedString = label.into();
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
            .track_scroll(&self.results_scroll)
            .flex()
            .flex_col()
            .gap_2();
        let input = self.input.read(cx);
        let same_input = self.gate.raw == input.draft();
        let show_clear = !input.draft().is_empty();
        let can_submit = input.is_composing() || validate_search_input(input.draft()).is_ok();
        let interactive = self
            .state
            .active_rows(
                &self.gate,
                self.gate.generation,
                input.draft(),
                input.is_composing(),
            )
            .is_some();
        match (&self.state, interactive) {
            (State::Loading(None), _) => results = results.child("Searching the bundled registry…"),
            (State::Loading(Some(_)) | State::Waiting(_), _) => {
                results = results.child("Refreshing bundled registry results…");
            }
            (State::Disabled(_), _) if same_input => {
                results = results.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child("Bundled catalog unavailable")
                        .child(div().text_xs().text_color(rgb(palette.muted)).child(
                            "This preview does not currently offer bundled registry browsing.",
                        )),
                );
            }
            (State::Error(message, _), _) if same_input => {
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
                            "No bundled agents match this search. Try a broader search.".to_owned()
                        }
                    } else {
                        match rows.len() {
                            1 => "1 bundled result".to_owned(),
                            count => format!("{count} bundled results"),
                        }
                    })
                    .children(rows.iter().filter_map(|row| {
                        let focus = self.row_focus.get(&row.id)?;
                        let id = row.id.clone();
                        let copy_id = id.clone();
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
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .child(row.name.clone())
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(palette.muted))
                                                        .child(format!(
                                                            "{} · {}",
                                                            row.id, row.version
                                                        )),
                                                )
                                                .children(
                                                    (!is_selected && !row.description.is_empty())
                                                        .then(|| {
                                                            div()
                                                                .truncate()
                                                                .text_xs()
                                                                .text_color(rgb(palette.muted))
                                                                .child(row.description.clone())
                                                        }),
                                                ),
                                        )
                                        .child(button(
                                            details_action_label(&row.name, is_selected),
                                            "project-registry-details",
                                            focus,
                                            window,
                                            cx,
                                            move |view, _, cx| view.select(generation, &id, cx),
                                        )),
                                )
                                .children(is_selected.then(|| {
                                    let about = AboutAgent::bundled(row);
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .text_sm()
                                        .child(div().text_color(rgb(palette.muted)).child(about.heading))
                                        .child(about.description.to_owned())
                                        .child(div().text_xs().text_color(rgb(palette.muted)).child(
                                            format!("Registry ID: {}", about.registry_id),
                                        ))
                                        .child(div().text_xs().text_color(rgb(palette.muted)).child(
                                            format!("Bundled version: {}", about.version),
                                        ))
                                        .child(div().text_xs().text_color(rgb(palette.muted)).child(
                                            "Catalog: Bundled metadata. Installation: Not checked.",
                                        ))
                                        .child(div().child(button(
                                            if self.copied { "Copied registry ID" } else { "Copy registry ID" },
                                            "project-registry-copy-id",
                                            &self.copy_focus,
                                            window,
                                            cx,
                                            move |view, _, cx| view.copy_selected(generation, &copy_id, cx),
                                        )))
                                })),
                        )
                    }));
            }
            _ => results = results.child("Type to filter bundled agents, or search now."),
        }
        if !interactive && let Some(prior) = self.state.prior_rows() {
            // No focus handles, listeners, links, or copy/select controls
            // exist on this presentation path.
            results =
                results
                    .child(div().text_xs().text_color(rgb(palette.muted)).child(
                        if prior.is_empty() {
                            "The previous search had no bundled results."
                        } else if matches!(self.state, State::Disabled(_)) {
                            "Showing previous bundled metadata only. Details are unavailable."
                        } else {
                            "Showing previous results. New results are not available yet."
                        },
                    ))
                    .children(prior.iter().map(|row| {
                        div()
                            .flex()
                            .flex_col()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(palette.sidebar))
                            .child(row.name.clone())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(format!("{} · {}", row.id, row.version)),
                            )
                    }));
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
                if event.keystroke.modifiers.number_of_modifiers() != 0 {
                    return;
                }
                if let Some(key) = Navigate::from_key(&event.keystroke.key) {
                    if view.navigate(key, window, cx) {
                        cx.stop_propagation();
                    }
                } else if event.keystroke.key == "escape" {
                    let input = view.input.read(cx);
                    let keep_open =
                        input.is_focused(window) && (event.is_held || input.is_composing());
                    if keep_open || (!event.is_held && view.cancel(window, cx)) {
                        cx.stop_propagation();
                    }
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
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(self.input.clone()))
                    .children(can_submit.then(|| {
                        button(
                            self.state.search_label(same_input),
                            "project-registry-search",
                            &self.search_focus,
                            window,
                            cx,
                            |view, _, cx| view.search(cx),
                        )
                    }))
                    .children(
                        self.accepts_local_draft(&LocalDraftRequested(self.gate.generation), cx)
                            .then(|| {
                                let generation = self.gate.generation;
                                button(
                                    "Local ACP command",
                                    "project-registry-local-draft",
                                    &self.local_draft_focus,
                                    window,
                                    cx,
                                    move |view, _, cx| view.request_local_draft(generation, cx),
                                )
                            }),
                    )
                    .children(show_clear.then(|| {
                        button(
                            "Clear search",
                            "project-registry-clear",
                            &self.clear_focus,
                            window,
                            cx,
                            |view, window, cx| view.clear_query(window, cx),
                        )
                    })),
            )
            .child(results)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AboutAgent, BrowseFocus, Navigate, RegistryAgent, RequestGate, State, navigation_target,
        selected_registry_id,
    };

    #[test]
    fn registry_bounds_committed_input_before_debounce() {
        for raw in [String::new(), "界".repeat(120), "🦀".repeat(60)] {
            assert!(super::validate_search_input(&raw).is_ok());
        }
        for raw in [
            "🦀".repeat(61),
            "x".repeat(120) + " ",
            "first\nsecond".into(),
        ] {
            assert_eq!(
                super::validate_search_input(&raw),
                Err(super::INVALID_QUERY)
            );
        }
    }

    #[test]
    fn details_actions_name_the_agent_within_a_small_display_budget() {
        use super::details_action_label;
        assert_eq!(details_action_label("Café 東京", false), "About Café 東京");
        assert_eq!(
            details_action_label("  A\nB  ", true),
            "Hide details for A B"
        );
        assert_eq!(details_action_label("", false), "About agent");
        assert_eq!(
            details_action_label(&"界".repeat(41), false),
            format!("About {}…", "界".repeat(40))
        );
    }

    #[test]
    fn about_disclosure_labels_bundled_fields_without_rewriting_fixture_text() {
        let mut row = RegistryAgent {
            id: "example-acp.v2".into(),
            name: "Café 東京".into(),
            version: "2.0.0".into(),
            description: "<a>literal</a> https://example.invalid".into(),
        };
        assert_eq!(
            AboutAgent::bundled(&row),
            AboutAgent {
                heading: "About Café 東京".into(),
                registry_id: "example-acp.v2",
                version: "2.0.0",
                description: "<a>literal</a> https://example.invalid",
            }
        );
        row.description = "   ".into();
        assert_eq!(
            AboutAgent::bundled(&row).description,
            "No description is bundled."
        );
    }

    #[test]
    fn project_registry_copy_targets_only_the_open_loaded_record() {
        let row = RegistryAgent {
            id: "example-acp.v2".into(),
            name: "Display Name".into(),
            version: "2.0.0".into(),
            description: String::new(),
        };
        let loaded = [row];
        assert_eq!(
            selected_registry_id(Some(&loaded), Some("example-acp.v2"), "example-acp.v2"),
            Some("example-acp.v2")
        );
        assert_eq!(
            selected_registry_id(Some(&loaded), None, "example-acp.v2"),
            None
        );
        assert_eq!(
            selected_registry_id(Some(&loaded), Some("other"), "example-acp.v2"),
            None
        );
        assert_eq!(
            selected_registry_id(Some(&loaded), Some("stale"), "stale"),
            None
        );
        assert_eq!(
            selected_registry_id(Some(&loaded), Some("example-acp.v2"), "Display Name"),
            None
        );
        assert_eq!(
            selected_registry_id(None, Some("example-acp.v2"), "example-acp.v2"),
            None
        );
    }

    #[test]
    fn registry_refresh_keeps_last_results_inert_until_exact_fresh_response() {
        use super::RegistryResults;

        let agent = |id: &str| RegistryAgent {
            id: id.into(),
            name: id.into(),
            version: "1".into(),
            description: String::new(),
        };
        let mut gate = RequestGate::default();
        let initial = gate.shift(true, "a");
        let mut state = State::default();
        state.begin();
        assert!(matches!(state, State::Loading(None)));
        state.finish(Ok(RegistryResults::Available(vec![agent("first")])));
        assert!(state.active_rows(&gate, initial, "a", false).is_some());
        assert!(state.active_rows(&gate, initial, "a", true).is_none());

        let new = gate.commit_edit("b", false).unwrap();
        state.wait();
        assert_eq!(state.prior_rows().unwrap()[0].id, "first");
        assert!(state.active_rows(&gate, new, "b", false).is_none());
        assert!(!gate.accepts(initial, "a", "b"));
        state.begin();
        assert!(matches!(state, State::Loading(Some(_))));
        assert!(state.active_rows(&gate, new, "b", false).is_none());
        state.finish(Ok(RegistryResults::Disabled));
        assert!(matches!(state, State::Disabled(Some(_))));
        assert_eq!(state.search_label(true), "Search");
        assert_eq!(state.prior_rows().unwrap()[0].id, "first");
        assert!(state.active_rows(&gate, new, "b", false).is_none());

        let retry = gate.shift(true, "b");
        state.begin();
        assert!(!gate.accepts(new, "b", "b"));
        assert_eq!(state.prior_rows().unwrap()[0].id, "first");
        state.finish(Ok(RegistryResults::Available(Vec::new())));
        assert!(
            state
                .active_rows(&gate, retry, "b", false)
                .unwrap()
                .is_empty()
        );
        assert!(state.active_rows(&gate, initial, "b", false).is_none());

        gate.shift(false, "");
        state = State::Idle;
        assert!(state.prior_rows().is_none());
        assert!(state.active_rows(&gate, retry, "b", false).is_none());
        gate.shift(true, "");
        state.begin();
        assert!(matches!(state, State::Loading(None)));
    }

    #[test]
    fn local_draft_fallback_requires_current_visit_and_draft_availability() {
        use super::{LocalDraftRequested, local_draft_requested};

        let mut gate = RequestGate::default();
        let closed = LocalDraftRequested(gate.generation);
        assert!(!local_draft_requested(true, &gate, &closed, "", false));
        let open = LocalDraftRequested(gate.shift(true, ""));
        assert!(!local_draft_requested(false, &gate, &open, "", false));
        assert!(!local_draft_requested(true, &gate, &open, "", true));
        assert!(local_draft_requested(true, &gate, &open, "", false));

        let changed = LocalDraftRequested(gate.shift(true, "unchanged by results"));
        assert!(!local_draft_requested(
            true,
            &gate,
            &open,
            "unchanged by results",
            false
        ));
        assert!(!local_draft_requested(
            true, &gate, &changed, "edited", false
        ));
        let mut state = State::default();
        state.begin();
        assert!(matches!(state, State::Loading(None)));
        // Search loading/error/fresh-empty do not control this route to the
        // already-available local form, and cannot prefill it.
        assert!(local_draft_requested(
            true,
            &gate,
            &changed,
            "unchanged by results",
            false
        ));
        state.finish(Err("offline"));
        assert!(matches!(state, State::Error("offline", None)));
        assert_eq!(state.search_label(true), "Retry search");
        assert_eq!(state.search_label(false), "Search");
        assert!(local_draft_requested(
            true,
            &gate,
            &changed,
            "unchanged by results",
            false
        ));
        state.finish(Ok(super::RegistryResults::Available(Vec::new())));
        assert!(matches!(&state, State::Rows(rows) if rows.is_empty()));
        assert!(local_draft_requested(
            true,
            &gate,
            &changed,
            "unchanged by results",
            false
        ));

        gate.shift(false, "");
        gate.shift(true, "unchanged by results");
        assert!(!local_draft_requested(
            true,
            &gate,
            &changed,
            "unchanged by results",
            false
        ));
    }

    #[test]
    fn project_registry_navigation_uses_display_order_and_does_not_wrap() {
        use BrowseFocus::{Query, Result};
        use Navigate::{First, Last, Next, Previous};

        assert_eq!(navigation_target(Query, Next, 0), None);
        assert_eq!(navigation_target(Query, Next, 3), Some(Result(0)));
        assert_eq!(navigation_target(Query, First, 3), None);
        assert_eq!(navigation_target(Query, Last, 3), None);
        assert_eq!(navigation_target(Query, Previous, 3), None);
        assert_eq!(navigation_target(Result(0), Previous, 3), Some(Query));
        assert_eq!(navigation_target(Result(1), Previous, 3), Some(Result(0)));
        assert_eq!(navigation_target(Result(1), Next, 3), Some(Result(2)));
        assert_eq!(navigation_target(Result(2), Next, 3), Some(Result(2)));
        assert_eq!(navigation_target(Result(2), First, 3), Some(Result(0)));
        assert_eq!(navigation_target(Result(0), Last, 3), Some(Result(2)));
        assert_eq!(navigation_target(Result(3), Last, 3), None);
    }

    #[test]
    fn project_registry_uses_only_committed_edits_and_invalidates_debounced_searches() {
        let mut gate = RequestGate::default();
        assert_eq!(gate.commit_edit("closed", false), None);
        let initial = gate.shift(true, "");
        assert_eq!(gate.commit_edit("暫", true), None);
        assert!(gate.accepts(initial, "", ""));
        let old_edit = gate.commit_edit("検索", false).unwrap();
        assert_eq!(gate.commit_edit("検索", false), None);
        let new_edit = gate.commit_edit("", false).unwrap();
        assert!(!gate.accepts(initial, "", ""));
        assert!(!gate.accepts(old_edit, "検索", "検索"));
        assert!(gate.accepts(new_edit, "", ""));
        gate.shift(false, "");
        assert!(!gate.accepts(new_edit, "", ""));
    }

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
