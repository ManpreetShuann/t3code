//! Private read-only native sidebar backed by one exact event-shell project.
//! This window mounts no composer, mutation, workspace or provider controls.

use gpui::{
    App, Application, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, ScrollHandle,
    SharedString, Task, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};

use crate::{
    appearance::{self, Appearance, Palette},
    composer::{self, Composer},
    thread::{EventShellSnapshot, EventShellThread, EventShellUpdate, EventShellViewerSession},
};

#[derive(Debug, Eq, PartialEq)]
struct Snapshot {
    sequence: u64,
    project: String,
    title: String,
    rows: Vec<EventShellThread>,
}

impl From<EventShellSnapshot> for Snapshot {
    fn from(value: EventShellSnapshot) -> Self {
        Self {
            sequence: value.sequence,
            project: value.project.id,
            title: value.project.title,
            rows: value.threads,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Status {
    #[default]
    Loading,
    Ready,
    Connecting,
    Live,
    Disconnected,
    Unavailable,
    Stale,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OpenKey {
    generation: u64,
    selected: EventShellThread,
}

#[derive(Debug, Default, Eq, PartialEq)]
enum Detail {
    #[default]
    NotOpened,
    Loading(OpenKey),
    Empty,
    Unavailable,
}

#[derive(Default)]
struct Sidebar {
    verified: Option<Snapshot>,
    selected: Option<String>,
    query: String,
    status: Status,
    detail: Detail,
    open_generation: u64,
}

impl Sidebar {
    fn replace(&mut self, expected: &str, next: Snapshot) -> bool {
        let matches = next.project == expected
            && self.verified.as_ref().is_none_or(|old| {
                next.sequence > old.sequence || (next.sequence == old.sequence && &next == old)
            });
        if !matches {
            self.status = Status::Stale;
            return false;
        }
        let old_selected = self.selected().cloned();
        self.verified = Some(next);
        self.reconcile_selection();
        if self.selected() != old_selected.as_ref() {
            self.detail = Detail::NotOpened;
        }
        self.status = Status::Ready;
        true
    }

    fn rows(&self) -> &[EventShellThread] {
        self.verified
            .as_ref()
            .map_or(&[], |snapshot| snapshot.rows.as_slice())
    }

    fn visible_rows(&self) -> impl Iterator<Item = &EventShellThread> {
        self.rows()
            .iter()
            .filter(|row| self.query.is_empty() || row.title.to_lowercase().contains(&self.query))
    }

    fn reconcile_selection(&mut self) {
        if self.selected().is_none() {
            let fallback = self.visible_rows().next().map(|row| row.id.clone());
            self.selected = fallback;
        }
    }

    fn set_filter(&mut self, raw: &str) -> bool {
        let query = raw.trim().to_lowercase();
        if query == self.query {
            return false;
        }
        let old_selected = self.selected().cloned();
        self.query = query;
        self.reconcile_selection();
        if self.selected() != old_selected.as_ref() {
            self.detail = Detail::NotOpened;
        }
        true
    }

    fn selected_index(&self) -> Option<usize> {
        self.visible_rows()
            .position(|row| Some(&row.id) == self.selected.as_ref())
    }

    fn selected(&self) -> Option<&EventShellThread> {
        self.visible_rows()
            .find(|row| Some(&row.id) == self.selected.as_ref())
    }

    fn select(&mut self, id: &str) -> Option<usize> {
        let index = self.visible_rows().position(|row| row.id == id)?;
        if self.selected.as_deref() != Some(id) {
            self.selected = Some(id.to_owned());
            self.detail = Detail::NotOpened;
        }
        Some(index)
    }

    fn begin_open(&mut self) -> Option<OpenKey> {
        let selected = self.selected()?.clone();
        let Some(generation) = self.open_generation.checked_add(1) else {
            self.detail = Detail::Unavailable;
            return None;
        };
        self.open_generation = generation;
        let key = OpenKey {
            generation,
            selected,
        };
        self.detail = Detail::Loading(key.clone());
        Some(key)
    }

    fn finish_open(&mut self, key: &OpenKey, verified_empty: Option<EventShellThread>) -> bool {
        if !matches!(&self.detail, Detail::Loading(current) if current == key)
            || self.selected() != Some(&key.selected)
        {
            return false;
        }
        self.detail = if verified_empty.as_ref() == Some(&key.selected) {
            Detail::Empty
        } else {
            Detail::Unavailable
        };
        true
    }

    fn move_selection(&mut self, down: bool) -> Option<usize> {
        let last = self.visible_rows().count().checked_sub(1)?;
        let next = self.selected_index().map_or(0, |index| {
            if down {
                index.saturating_add(1).min(last)
            } else {
                index.saturating_sub(1)
            }
        });
        let id = self.visible_rows().nth(next)?.id.clone();
        self.select(&id)
    }

    fn move_selection_to_edge(&mut self, last: bool) -> Option<usize> {
        let id = if last {
            self.visible_rows().last()
        } else {
            self.visible_rows().next()
        }?
        .id
        .clone();
        self.select(&id)
    }
}

struct EventShellView {
    session: EventShellViewerSession,
    expected_project: String,
    state: Sidebar,
    filter: Entity<Composer>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    refreshing: bool,
    visit: u64,
    live_task: Option<Task<()>>,
    open_task: Option<Task<()>>,
}

impl EventShellView {
    fn open(
        session: EventShellViewerSession,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let filter = cx.new(|cx| Composer::with_placeholder("Filter threads…", true, cx));
        cx.observe(&filter, |view: &mut Self, field, cx| {
            let field = field.read(cx);
            if !field.is_composing() && view.state.set_filter(field.draft()) {
                view.cancel_unselected_open();
                view.scroll
                    .scroll_to_item(view.state.selected_index().unwrap_or(0));
                cx.notify();
            }
        })
        .detach();
        let mut view = Self {
            session,
            expected_project: project,
            state: Sidebar::default(),
            filter,
            focus,
            scroll: ScrollHandle::new(),
            refreshing: false,
            visit: 0,
            live_task: None,
            open_task: None,
        };
        view.refresh(cx);
        view
    }

    fn cancel_unselected_open(&mut self) {
        if self.state.detail == Detail::NotOpened {
            self.open_task.take();
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(key) = self.state.begin_open() else {
            if self.state.selected().is_some() {
                self.open_task.take();
                cx.notify();
            }
            return false;
        };
        // This unary operation has its own cancellable task and transport.
        // Dropping it does not touch the sibling sidebar subscription.
        self.open_task.take();
        let row = key.selected.clone();
        let project = self.expected_project.clone();
        let session = self.session.clone();
        let task = cx.background_executor().spawn(async move {
            session
                .event_shell_thread_projection(&project, &row)
                .ok()
                .map(|projection| projection.thread)
        });
        self.open_task = Some(cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.state.finish_open(&key, result) {
                    cx.notify();
                }
            });
        }));
        cx.notify();
        true
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.live_task.take();
        self.visit = self.visit.wrapping_add(1);
        let visit = self.visit;
        self.refreshing = true;
        let session = self.session.clone();
        let project = self.expected_project.clone();
        let task = cx.background_executor().spawn(async move {
            // Only the verified data model crosses the background/UI boundary;
            // never forward an error, cookie, provider ID or workspace path.
            let snapshot = session.event_shell_snapshot(&project).ok()?;
            let watch = session.watch_event_shell(&project, snapshot.clone()).ok();
            Some((Snapshot::from(snapshot), watch))
        });
        self.live_task = Some(cx.spawn(async move |view, cx| {
            let (next, watch) = match task.await {
                Some((snapshot, watch)) => (Some(snapshot), watch),
                None => (None, None),
            };
            let accepted = view.update(cx, |view, cx| {
                if view.visit != visit {
                    return false;
                }
                view.refreshing = false;
                let accepted = if let Some(next) = next {
                    if view.state.replace(&view.expected_project, next) {
                        view.cancel_unselected_open();
                        if let Some(index) = view.state.selected_index() {
                            view.scroll.scroll_to_item(index);
                        }
                        view.state.status = if watch.is_some() {
                            Status::Connecting
                        } else {
                            Status::Disconnected
                        };
                        watch.is_some()
                    } else {
                        false
                    }
                } else {
                    view.state.status = Status::Unavailable;
                    false
                };
                cx.notify();
                accepted
            });
            let Some(watch) = watch.filter(|_| matches!(accepted, Ok(true))) else {
                return;
            };
            loop {
                let update = watch.next().await;
                let keep = view.update(cx, |view, cx| {
                    if view.visit != visit {
                        return false;
                    }
                    let keep = match update {
                        EventShellUpdate::Synchronized(snapshot)
                        | EventShellUpdate::Changed(snapshot) => {
                            let valid = view
                                .state
                                .replace(&view.expected_project, Snapshot::from(snapshot));
                            if valid {
                                view.cancel_unselected_open();
                                view.state.status = Status::Live;
                                if let Some(index) = view.state.selected_index() {
                                    view.scroll.scroll_to_item(index);
                                }
                            }
                            valid
                        }
                        EventShellUpdate::Disconnected => {
                            view.state.status = Status::Disconnected;
                            false
                        }
                    };
                    cx.notify();
                    keep
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn status(&self, palette: Palette) -> Div {
        let (label, color) = match (
            self.refreshing,
            self.state.verified.as_ref(),
            self.state.status,
        ) {
            (true, Some(_), _) => ("Refreshing verified threads…".to_owned(), palette.muted),
            (true, None, _) | (false, _, Status::Loading) => {
                ("Loading threads…".to_owned(), palette.muted)
            }
            (false, Some(_), Status::Ready) => ("Read-only snapshot".to_owned(), palette.muted),
            (false, Some(_), Status::Connecting) => {
                ("Connecting to live updates…".to_owned(), palette.muted)
            }
            (false, Some(_), Status::Live) => ("Read-only · Live".to_owned(), palette.muted),
            (false, Some(_), Status::Disconnected) => (
                "Live updates disconnected. Refresh to reconnect.".to_owned(),
                palette.warning,
            ),
            (false, Some(_), Status::Stale) => (
                "Refresh could not be verified. Showing the last verified threads.".to_owned(),
                palette.warning,
            ),
            (false, Some(_), _) => (
                "Refresh unavailable. Showing the last verified threads.".to_owned(),
                palette.warning,
            ),
            (false, None, _) => (
                "The project shell is unavailable.".to_owned(),
                palette.error,
            ),
        };
        div().text_sm().text_color(rgb(color)).child(label)
    }

    fn thread_list(&self, palette: Palette, cx: &mut Context<Self>) -> Div {
        let has_visible = self.state.visible_rows().next().is_some();
        let title = self
            .state
            .verified
            .as_ref()
            .map_or("Threads", |snapshot| snapshot.title.as_str());
        div()
            .flex()
            .flex_col()
            .w(px(266.))
            .flex_shrink_0()
            .min_h_0()
            .gap_3()
            .p_4()
            .border_r_1()
            .border_color(rgba(palette.border_rgba))
            .bg(rgb(palette.sidebar))
            .text_color(rgb(palette.sidebar_foreground))
            .child(div().min_w_0().truncate().text_sm().child(title.to_owned()))
            .child(div().flex().flex_shrink_0().child(self.filter.clone()))
            .child(
                div()
                    .id("event-shell-thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(self.state.visible_rows().map(|row| {
                        let id = row.id.clone();
                        let is_selected = self.state.selected.as_ref() == Some(&id);
                        div()
                            .id(SharedString::from(format!("event-shell-thread-{id}")))
                            .w_full()
                            .min_h(px(32.))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(if is_selected {
                                palette.sidebar_active
                            } else {
                                palette.sidebar
                            }))
                            .cursor_pointer()
                            .text_sm()
                            .child(row.title.clone())
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.focus.focus(window);
                                if view.state.select(&id).is_some() {
                                    view.open_selected(cx);
                                }
                            }))
                    }))
                    .children((!has_visible && self.state.verified.is_some()).then(|| {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.sidebar_muted))
                            .child(
                                if self.state.query.is_empty() || self.state.rows().is_empty() {
                                    "No threads yet."
                                } else {
                                    "No matching threads."
                                },
                            )
                    })),
            )
    }

    fn details(&self, palette: Palette) -> Div {
        let panel = div().flex_1().min_w_0().flex().flex_col().gap_3().p_5();
        let Some(row) = self.state.selected() else {
            return panel.text_sm().text_color(rgb(palette.muted)).child(
                if self.state.status == Status::Ready {
                    "No thread selected."
                } else {
                    "Thread details"
                },
            );
        };
        let source = match row.creation_source.as_str() {
            "web" => "Web",
            "mobile" => "Mobile",
            _ => "Unavailable",
        };
        let mode = match row.interaction_mode.as_str() {
            "default" => "Default",
            "plan" => "Plan",
            _ => "Unavailable",
        };
        let (detail, detail_color) = match &self.state.detail {
            Detail::NotOpened => ("Press Enter or click the thread to open it.", palette.muted),
            Detail::Loading(_) => ("Opening thread…", palette.muted),
            Detail::Empty => ("No messages yet", palette.muted),
            Detail::Unavailable => ("Thread unavailable. Press Enter to retry.", palette.error),
        };
        panel
            .child(div().text_lg().child(row.title.clone()))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child(format!("Created from {source}")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child(format!("Interaction mode: {mode}")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Read-only thread details"),
            )
            .child(div().text_sm().text_color(rgb(detail_color)).child(detail))
    }
}

impl Render for EventShellView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let list = self.thread_list(palette, cx);
        let details = self.details(palette);
        div()
            .id("event-shell-window")
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let input = view.filter.read(cx);
                if input.is_composing() {
                    return;
                }
                let key = event.keystroke.key.as_str();
                let modifiers = event.keystroke.modifiers;
                if !event.is_held
                    && modifiers.secondary()
                    && modifiers.number_of_modifiers() == 1
                    && key == "f"
                {
                    view.filter
                        .update(cx, |input, cx| input.select_for_find(cx));
                    view.filter.read(cx).focus(window);
                    cx.stop_propagation();
                    return;
                }
                if !input.is_focused(window) || modifiers.number_of_modifiers() != 0 {
                    return;
                }
                match key {
                    "up" | "down" => {
                        if let Some(index) = view.state.move_selection(key == "down") {
                            view.cancel_unselected_open();
                            view.scroll.scroll_to_item(index);
                            cx.notify();
                        }
                    }
                    "enter" if !event.is_held => {
                        if view.open_selected(cx) {
                            view.focus.focus(window);
                        }
                    }
                    "escape" if !event.is_held => {
                        if input.draft().is_empty() {
                            view.focus.focus(window);
                        } else {
                            view.filter.update(cx, |input, cx| input.set_draft("", cx));
                        }
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if view.filter.read(cx).is_focused(window)
                    || event.keystroke.modifiers.number_of_modifiers() != 0
                {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "up" | "down" => {
                        if let Some(index) =
                            view.state.move_selection(event.keystroke.key == "down")
                        {
                            view.cancel_unselected_open();
                            view.scroll.scroll_to_item(index);
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }
                    // Keep Home and End as caret controls while editing the filter.
                    "home" | "end" if view.focus.is_focused(window) => {
                        if let Some(index) = view
                            .state
                            .move_selection_to_edge(event.keystroke.key == "end")
                        {
                            view.cancel_unselected_open();
                            view.scroll.scroll_to_item(index);
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }
                    "enter" if !event.is_held => {
                        if view.open_selected(cx) {
                            cx.stop_propagation();
                        }
                    }
                    "r" if !event.is_held => {
                        view.refresh(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_4()
                    .border_b_1()
                    .border_color(rgba(palette.border_rgba))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_lg().child("Project threads"))
                            .child(self.status(palette)),
                    )
                    .child(
                        div()
                            .id("event-shell-refresh")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(palette.composer_surface))
                            .text_sm()
                            .when(!self.refreshing, |button| button.cursor_pointer())
                            .text_color(rgb(if self.refreshing {
                                palette.muted
                            } else {
                                palette.foreground
                            }))
                            .child(if self.refreshing {
                                "Refreshing…"
                            } else {
                                "Refresh"
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.focus.focus(window);
                                view.refresh(cx);
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().flex().child(list).child(details))
    }
}

pub(crate) fn run(session: EventShellViewerSession, project: String) {
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, Appearance::System);
        composer::bind(cx);
        let bounds = Bounds::centered(None, size(px(850.), px(570.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code | Read-only Threads".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(|cx| EventShellView::open(session, project, window, cx))
            },
        );
        if opened.is_ok() {
            cx.activate(true);
        } else {
            eprintln!("Could not open the read-only threads window.");
            std::process::exit(1);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(sequence: u64, project: &str, ids: &[&str]) -> Snapshot {
        Snapshot {
            sequence,
            project: project.into(),
            title: "Generated project".into(),
            rows: ids
                .iter()
                .map(|id| EventShellThread::fixture(id, "Same thread title"))
                .collect(),
        }
    }

    #[test]
    fn duplicate_titles_select_by_id_and_preserve_selection_on_verified_refresh() {
        let mut sidebar = Sidebar::default();
        assert!(sidebar.replace("project", snapshot(1, "project", &["a", "b", "c"])));
        assert_eq!(sidebar.selected().map(|row| row.id.as_str()), Some("a"));
        assert_eq!(sidebar.move_selection(false), Some(0));
        assert_eq!(sidebar.move_selection(true), Some(1));
        assert_eq!(sidebar.selected().map(|row| row.id.as_str()), Some("b"));
        assert_eq!(sidebar.select("Same thread title"), None);
        assert_eq!(sidebar.select("c"), Some(2));
        assert_eq!(sidebar.move_selection(true), Some(2));
        assert!(sidebar.replace("project", snapshot(2, "project", &["c", "b", "a"])));
        assert_eq!(sidebar.selected_index(), Some(0));
        assert_eq!(sidebar.selected().map(|row| row.id.as_str()), Some("c"));
        assert!(sidebar.replace("project", snapshot(3, "project", &[])));
        assert!(sidebar.selected().is_none());
        assert_eq!(sidebar.move_selection(true), None);
    }

    #[test]
    fn filter_navigates_only_verified_matching_ids_and_cancels_hidden_open() {
        let mut sidebar = Sidebar::default();
        let mut first = snapshot(1, "project", &["a", "b", "c"]);
        first.rows[0].title = "Server migration".into();
        first.rows[1].title = "Native Composer".into();
        first.rows[2].title = "Native sidebar".into();
        assert!(sidebar.replace("project", first));
        let old = sidebar.begin_open().unwrap();

        assert!(sidebar.set_filter("  NATIVE "));
        assert_eq!(sidebar.selected().unwrap().id, "b");
        assert_eq!(sidebar.selected_index(), Some(0));
        assert_eq!(sidebar.detail, Detail::NotOpened);
        assert!(!sidebar.finish_open(&old, Some(old.selected.clone())));
        assert_eq!(sidebar.select("a"), None);
        assert_eq!(sidebar.move_selection(true), Some(1));
        assert_eq!(sidebar.selected().unwrap().id, "c");

        let mut next = snapshot(2, "project", &["d", "c"]);
        next.rows[0].title = "Native Files".into();
        next.rows[1].title = "Native sidebar".into();
        assert!(sidebar.replace("project", next));
        assert_eq!(sidebar.selected().unwrap().id, "c");
        assert_eq!(sidebar.move_selection(false), Some(0));
        assert_eq!(sidebar.selected().unwrap().id, "d");
        assert!(!sidebar.set_filter("native"));

        assert!(sidebar.set_filter("unavailable"));
        assert!(sidebar.selected().is_none());
        assert!(sidebar.begin_open().is_none());
        assert!(sidebar.set_filter(""));
        assert_eq!(sidebar.visible_rows().count(), 2);
        assert_eq!(sidebar.selected().unwrap().id, "d");
    }

    #[test]
    fn edge_navigation_only_selects_visible_rows_without_opening() {
        let mut sidebar = Sidebar::default();
        assert_eq!(sidebar.move_selection_to_edge(false), None);
        assert_eq!(sidebar.move_selection_to_edge(true), None);

        let mut first = snapshot(1, "project", &["a", "b", "c", "d", "e"]);
        first.rows[1].title = "Native Composer".into();
        first.rows[3].title = "Native Sidebar".into();
        assert!(sidebar.replace("project", first));

        assert_eq!(sidebar.move_selection_to_edge(true), Some(4));
        assert_eq!(sidebar.selected().unwrap().id, "e");
        assert_eq!(sidebar.move_selection_to_edge(false), Some(0));
        assert_eq!(sidebar.selected().unwrap().id, "a");
        assert!(sidebar.set_filter("native"));
        let stale = sidebar.begin_open().unwrap();
        assert_eq!(sidebar.move_selection_to_edge(false), Some(0));
        assert_eq!(sidebar.detail, Detail::Loading(stale.clone()));
        assert_eq!(sidebar.move_selection_to_edge(true), Some(1));
        assert_eq!(sidebar.selected().unwrap().id, "d");
        assert_eq!(sidebar.detail, Detail::NotOpened);
        assert!(!sidebar.finish_open(&stale, Some(stale.selected.clone())));
        assert_eq!(sidebar.move_selection_to_edge(false), Some(0));
        assert_eq!(sidebar.selected().unwrap().id, "b");
        assert_eq!(sidebar.detail, Detail::NotOpened);

        assert!(sidebar.set_filter("no match"));
        assert_eq!(sidebar.move_selection_to_edge(false), None);
        assert_eq!(sidebar.move_selection_to_edge(true), None);
        assert!(sidebar.selected().is_none());
    }

    #[test]
    fn selection_never_opens_and_old_a_to_b_to_a_completions_do_not_apply() {
        let mut sidebar = Sidebar::default();
        assert!(sidebar.begin_open().is_none());
        assert!(sidebar.replace("project", snapshot(1, "project", &["a", "b"])));
        assert_eq!(sidebar.detail, Detail::NotOpened);
        let old_a = sidebar.begin_open().unwrap();
        assert_eq!(sidebar.move_selection(true), Some(1));
        assert_eq!(sidebar.detail, Detail::NotOpened);
        let b = sidebar.begin_open().unwrap();
        assert_eq!(sidebar.move_selection(false), Some(0));
        assert_eq!(sidebar.detail, Detail::NotOpened);
        let current_a = sidebar.begin_open().unwrap();

        assert!(!sidebar.finish_open(&old_a, Some(old_a.selected.clone())));
        assert!(!sidebar.finish_open(&b, Some(b.selected.clone())));
        assert_eq!(sidebar.detail, Detail::Loading(current_a.clone()));
        assert!(sidebar.finish_open(&current_a, Some(current_a.selected.clone())));
        assert_eq!(sidebar.detail, Detail::Empty);
        assert!(!sidebar.finish_open(&current_a, None));
    }

    #[test]
    fn only_exact_verified_empty_result_renders_empty_and_live_addition_keeps_it() {
        let mut sidebar = Sidebar::default();
        assert!(sidebar.replace("project", snapshot(1, "project", &["a"])));
        let unavailable = sidebar.begin_open().unwrap();
        assert!(sidebar.finish_open(&unavailable, None));
        assert_eq!(sidebar.detail, Detail::Unavailable);
        let crossed = sidebar.begin_open().unwrap();
        assert!(sidebar.finish_open(
            &crossed,
            Some(EventShellThread::fixture("a", "Conflicting title"))
        ));
        assert_eq!(sidebar.detail, Detail::Unavailable);

        let valid = sidebar.begin_open().unwrap();
        assert!(sidebar.replace("project", snapshot(3, "project", &["b", "a"])));
        assert_eq!(sidebar.detail, Detail::Loading(valid.clone()));
        assert!(sidebar.finish_open(&valid, Some(valid.selected.clone())));
        assert_eq!(sidebar.detail, Detail::Empty);
        assert!(sidebar.replace("project", snapshot(4, "project", &["b"])));
        assert_eq!(sidebar.detail, Detail::NotOpened);
        assert_eq!(sidebar.selected.as_deref(), Some("b"));
    }

    #[test]
    fn never_replaces_verified_rows_with_old_or_conflicting_snapshot() {
        let mut sidebar = Sidebar::default();
        assert!(sidebar.replace("project", snapshot(4, "project", &["a", "b"])));
        assert!(sidebar.replace("project", snapshot(4, "project", &["a", "b"])));
        assert_eq!(sidebar.select("b"), Some(1));
        for invalid in [
            snapshot(3, "project", &["a", "b"]),
            snapshot(4, "project", &["b", "a"]),
            snapshot(5, "different-project", &["a", "b"]),
        ] {
            assert!(!sidebar.replace("project", invalid));
            assert_eq!(sidebar.status, Status::Stale);
            assert_eq!(sidebar.verified.as_ref().unwrap().sequence, 4);
            assert_eq!(sidebar.selected().map(|row| row.id.as_str()), Some("b"));
        }
        let mut altered = snapshot(4, "project", &["a", "b"]);
        altered.rows[1].title = "Unverified edit".into();
        assert!(!sidebar.replace("project", altered));
        assert_eq!(sidebar.selected().unwrap().title, "Same thread title");
    }
}
