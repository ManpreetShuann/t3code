//! Private read-only native sidebar backed by one exact event-shell project.
//! This window mounts no composer, mutation, workspace or provider controls.

use gpui::{
    App, Application, Bounds, Context, Div, FocusHandle, KeyDownEvent, ScrollHandle, SharedString,
    Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};

use crate::{
    appearance::{self, Appearance, Palette},
    thread::{EventShellSnapshot, Session},
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct Row {
    id: String,
    title: String,
    source: String,
    interaction: String,
}

#[derive(Debug, Eq, PartialEq)]
struct Snapshot {
    sequence: u64,
    project: String,
    title: String,
    rows: Vec<Row>,
}

impl From<EventShellSnapshot> for Snapshot {
    fn from(value: EventShellSnapshot) -> Self {
        Self {
            sequence: value.sequence,
            project: value.project.id,
            title: value.project.title,
            rows: value
                .threads
                .into_iter()
                .map(|thread| Row {
                    id: thread.id,
                    title: thread.title,
                    source: thread.creation_source,
                    interaction: thread.interaction_mode,
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Status {
    #[default]
    Loading,
    Ready,
    Unavailable,
    Stale,
}

#[derive(Default)]
struct Sidebar {
    verified: Option<Snapshot>,
    selected: Option<String>,
    status: Status,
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
        if !self
            .selected
            .as_ref()
            .is_some_and(|selected| next.rows.iter().any(|row| &row.id == selected))
        {
            self.selected = next.rows.first().map(|row| row.id.clone());
        }
        self.verified = Some(next);
        self.status = Status::Ready;
        true
    }

    fn rows(&self) -> &[Row] {
        self.verified
            .as_ref()
            .map_or(&[], |snapshot| snapshot.rows.as_slice())
    }

    fn selected_index(&self) -> Option<usize> {
        self.rows()
            .iter()
            .position(|row| Some(&row.id) == self.selected.as_ref())
    }

    fn selected(&self) -> Option<&Row> {
        self.selected_index()
            .and_then(|index| self.rows().get(index))
    }

    fn select(&mut self, id: &str) -> Option<usize> {
        let index = self.rows().iter().position(|row| row.id == id)?;
        self.selected = Some(id.to_owned());
        Some(index)
    }

    fn move_selection(&mut self, down: bool) -> Option<usize> {
        let last = self.rows().len().checked_sub(1)?;
        let next = self.selected_index().map_or(0, |index| {
            if down {
                index.saturating_add(1).min(last)
            } else {
                index.saturating_sub(1)
            }
        });
        self.selected = Some(self.rows()[next].id.clone());
        Some(next)
    }
}

struct EventShellView {
    session: Session,
    expected_project: String,
    state: Sidebar,
    focus: FocusHandle,
    scroll: ScrollHandle,
    refreshing: bool,
}

impl EventShellView {
    fn open(
        session: Session,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        let mut view = Self {
            session,
            expected_project: project,
            state: Sidebar::default(),
            focus,
            scroll: ScrollHandle::new(),
            refreshing: false,
        };
        view.refresh(cx);
        view
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let session = self.session.clone();
        let project = self.expected_project.clone();
        let task = cx.background_executor().spawn(async move {
            // Only the verified data model crosses the background/UI boundary;
            // never forward an error, cookie, provider ID or workspace path.
            session
                .event_shell_snapshot(&project)
                .ok()
                .map(Snapshot::from)
        });
        cx.spawn(async move |view, cx| {
            let next = task.await;
            let _ = view.update(cx, |view, cx| {
                view.refreshing = false;
                if let Some(next) = next {
                    if view.state.replace(&view.expected_project, next)
                        && let Some(index) = view.state.selected_index()
                    {
                        view.scroll.scroll_to_item(index);
                    }
                } else {
                    view.state.status = Status::Unavailable;
                }
                cx.notify();
            });
        })
        .detach();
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
            (false, Some(snapshot), Status::Ready) => (
                format!("Read-only · Snapshot {}", snapshot.sequence),
                palette.muted,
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
        let rows = self.state.rows();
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
            .child(
                div()
                    .id("event-shell-thread-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows.iter().map(|row| {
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
                                    cx.notify();
                                }
                            }))
                    }))
                    .children((rows.is_empty() && self.state.verified.is_some()).then(|| {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.sidebar_muted))
                            .child("No threads yet.")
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
        let source = match row.source.as_str() {
            "web" => "Web",
            "mobile" => "Mobile",
            _ => "Unavailable",
        };
        let mode = match row.interaction.as_str() {
            "default" => "Default",
            "plan" => "Plan",
            _ => "Unavailable",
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
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.number_of_modifiers() != 0 {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "up" | "down" => {
                        if let Some(index) =
                            view.state.move_selection(event.keystroke.key == "down")
                        {
                            view.scroll.scroll_to_item(index);
                            cx.notify();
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

pub(crate) fn run(session: Session, project: String) {
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, Appearance::System);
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
                .map(|id| Row {
                    id: (*id).into(),
                    title: "Same thread title".into(),
                    source: "web".into(),
                    interaction: "default".into(),
                })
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
