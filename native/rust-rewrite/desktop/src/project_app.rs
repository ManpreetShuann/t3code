//! Native workspace-free catalog of app-owned project and thread metadata.
use std::{collections::BTreeMap, rc::Rc};

use gpui::{
    App, Application, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, SharedString,
    Stateful, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};
use uuid::Uuid;

use crate::{
    appearance::{self, Appearance, Palette},
    composer::{self, Composer, SendRequested},
    project_data::{self, Command, Snapshot},
    thread::Session,
};

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
enum Selection {
    Project(String),
    Thread(String),
}

enum EditKind {
    CreateProject,
    CreateThread(String),
    Rename(Selection),
}

impl EditKind {
    fn label(&self) -> &'static str {
        match self {
            Self::CreateProject => "New project",
            Self::CreateThread(_) => "New thread",
            Self::Rename(Selection::Project(_)) => "Rename project",
            Self::Rename(Selection::Thread(_)) => "Rename thread",
        }
    }

    fn command(&self, title: String) -> (Command, Selection) {
        self.command_with_ids(title, new_id(), new_id)
    }

    fn command_with_ids(
        &self,
        title: String,
        command_id: String,
        new_record_id: impl FnOnce() -> String,
    ) -> (Command, Selection) {
        match self {
            Self::CreateProject => {
                let project_id = new_record_id();
                let selection = Selection::Project(project_id.clone());
                (
                    Command::ProjectCreate {
                        project_id,
                        command_id,
                        title,
                    },
                    selection,
                )
            }
            Self::CreateThread(project_id) => {
                let thread_id = new_record_id();
                let selection = Selection::Thread(thread_id.clone());
                (
                    Command::ThreadCreate {
                        project_id: project_id.clone(),
                        thread_id,
                        command_id,
                        title,
                    },
                    selection,
                )
            }
            Self::Rename(selection) => {
                let command = match selection {
                    Selection::Project(project_id) => Command::ProjectUpdate {
                        project_id: project_id.clone(),
                        command_id,
                        title,
                    },
                    Selection::Thread(thread_id) => Command::ThreadUpdate {
                        thread_id: thread_id.clone(),
                        command_id,
                        title,
                    },
                };
                (command, selection.clone())
            }
        }
    }
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

struct Edit {
    kind: EditKind,
}

struct ProjectView {
    session: Session,
    snapshot: Option<Snapshot>,
    min_sequence: u64,
    selection: Option<Selection>,
    row_focus: BTreeMap<Selection, FocusHandle>,
    edit: Option<Edit>,
    // Retain the exact command and candidate ID after an unconfirmed request.
    pending: Option<(Command, Selection)>,
    input: Entity<Composer>,
    busy: bool,
    stale: bool,
    error: Option<&'static str>,
    reload_focus: FocusHandle,
    new_project_focus: FocusHandle,
    new_thread_focus: FocusHandle,
    rename_focus: FocusHandle,
    archive_focus: FocusHandle,
    save_focus: FocusHandle,
    cancel_focus: FocusHandle,
    appearance_focus: [FocusHandle; 3],
}

impl ProjectView {
    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if snapshot.sequence < self.min_sequence {
            return Err("The catalog response was older than the last confirmed change.");
        }
        self.min_sequence = snapshot.sequence;
        let ids = snapshot
            .projects
            .iter()
            .map(|project| Selection::Project(project.id.clone()))
            .chain(
                snapshot
                    .threads
                    .iter()
                    .map(|thread| Selection::Thread(thread.id.clone())),
            )
            .collect::<Vec<_>>();
        let mut old_focus = std::mem::take(&mut self.row_focus);
        self.row_focus = ids
            .into_iter()
            .map(|id| {
                let focus = old_focus.remove(&id).unwrap_or_else(|| cx.focus_handle());
                (id, focus)
            })
            .collect();
        if self
            .selection
            .as_ref()
            .is_some_and(|item| !self.row_focus.contains_key(item))
        {
            self.selection = None;
        }
        self.snapshot = Some(snapshot);
        self.stale = false;
        Ok(())
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.edit.is_some() || self.pending.is_some() {
            return;
        }
        self.busy = true;
        self.error = None;
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.project_snapshot() });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                view.error = result
                    .and_then(|snapshot| view.apply_snapshot(snapshot, cx))
                    .err();
                if view.error.is_some() {
                    view.stale = true;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn can_edit(&self) -> bool {
        self.snapshot.is_some()
            && self.session.can_edit_projects()
            && !self.busy
            && !self.stale
            && self.edit.is_none()
            && self.pending.is_none()
    }

    fn selected_title(&self) -> Option<&str> {
        let snapshot = self.snapshot.as_ref()?;
        match self.selection.as_ref()? {
            Selection::Project(id) => snapshot
                .projects
                .iter()
                .find(|item| item.id == *id)
                .map(|item| item.title.as_str()),
            Selection::Thread(id) => snapshot
                .threads
                .iter()
                .find(|item| item.id == *id)
                .map(|item| item.title.as_str()),
        }
    }

    fn selected_project(&self) -> Option<&str> {
        let snapshot = self.snapshot.as_ref()?;
        match self.selection.as_ref()? {
            Selection::Project(id) => Some(id),
            Selection::Thread(id) => snapshot
                .threads
                .iter()
                .find(|item| item.id == *id)
                .map(|item| item.project_id.as_str()),
        }
    }

    fn edit(&mut self, kind: EditKind, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let title = if matches!(kind, EditKind::Rename(_)) {
            self.selected_title().unwrap_or("").to_owned()
        } else {
            String::new()
        };
        self.error = None;
        self.edit = Some(Edit { kind });
        self.input.update(cx, |input, cx| {
            input.set_pending(false, false, cx);
            input.set_draft(&title, cx);
            input.select_for_find(cx);
        });
        self.input.read(cx).focus(window);
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.edit.is_none()
            || self.pending.is_some()
            || self.input.read(cx).is_composing()
        {
            return;
        }
        self.edit = None;
        self.error = None;
        self.input
            .update(cx, |input, cx| input.set_pending(false, true, cx));
        self.new_project_focus.focus(window);
        cx.notify();
    }

    fn discard_and_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.pending.is_none() {
            return;
        }
        // This only reloads the catalog. It neither retries nor rolls back
        // a potentially committed command.
        self.pending = None;
        self.edit = None;
        self.stale = true;
        self.input
            .update(cx, |input, cx| input.set_pending(false, true, cx));
        self.reload_focus.focus(window);
        self.reload(cx);
    }

    fn selected_thread(&self) -> Option<&project_data::Thread> {
        let Selection::Thread(id) = self.selection.as_ref()? else {
            return None;
        };
        self.snapshot
            .as_ref()?
            .threads
            .iter()
            .find(|item| item.id == *id)
    }

    fn toggle_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let Some(thread) = self.selected_thread() else {
            return;
        };
        self.pending = Some(archive_attempt(thread, new_id()));
        self.dispatch_pending(window, cx);
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.pending.is_some() || !self.session.can_edit_projects() {
            return;
        }
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let input = self.input.read(cx);
        if !input.can_send() {
            return;
        }
        let title = match project_data::validate_title(input.draft()) {
            Ok(title) => title.to_owned(),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        self.pending = Some(edit.kind.command(title));
        self.dispatch_pending(window, cx);
    }

    fn dispatch_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.session.can_edit_projects() {
            return;
        }
        let Some((command, selection)) = self.pending.clone() else {
            return;
        };
        let session = self.session.clone();
        self.busy = true;
        self.error = None;
        self.input
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        self.reload_focus.focus(window);
        let request = cx.background_executor().spawn(async move {
            let receipt = session.project_dispatch(&command)?;
            Ok::<_, &'static str>((receipt, session.project_snapshot()))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = request.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.busy = false;
                match result {
                    Err(error) => {
                        view.error = Some(error);
                        view.save_focus.focus(window);
                    }
                    Ok((receipt, snapshot)) => {
                        view.min_sequence = view.min_sequence.max(receipt.sequence);
                        view.pending = None;
                        view.edit = None;
                        view.selection = Some(selection);
                        view.input
                            .update(cx, |input, cx| input.set_pending(false, true, cx));
                        view.error = snapshot
                            .and_then(|snapshot| view.apply_snapshot(snapshot, cx))
                            .err();
                        if view.error.is_some() {
                            view.stale = true;
                        }
                        view.selection
                            .as_ref()
                            .and_then(|item| view.row_focus.get(item))
                            .unwrap_or(&view.reload_focus)
                            .focus(window);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if !self.busy
            && self.edit.is_none()
            && self.pending.is_none()
            && self.row_focus.contains_key(&selection)
        {
            self.selection = Some(selection);
            cx.notify();
        }
    }

    fn row(
        &self,
        selection: Selection,
        title: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = appearance::current(cx);
        let is_thread = matches!(selection, Selection::Thread(_));
        let (kind, id) = match &selection {
            Selection::Project(id) => ("project", id),
            Selection::Thread(id) => ("thread", id),
        };
        let focus = self
            .row_focus
            .get(&selection)
            .expect("snapshot rows have focus handles");
        let active = self.selection.as_ref() == Some(&selection);
        control(
            palette,
            SharedString::from(format!("native-catalog-{kind}-{id}")),
            title.to_owned().into(),
            focus,
            window,
            cx,
            move |view, _, cx| view.select(selection.clone(), cx),
        )
        .pl(px(if is_thread { 20. } else { 8. }))
        .w_full()
        .min_w_0()
        .truncate()
        .bg(rgb(if active {
            palette.sidebar_active
        } else {
            palette.sidebar
        }))
    }

    fn list(&self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let palette = appearance::current(cx);
        let mut rows = Vec::with_capacity(snapshot.projects.len() + snapshot.threads.len());
        for project in &snapshot.projects {
            rows.push(
                self.row(
                    Selection::Project(project.id.clone()),
                    &project.title,
                    window,
                    cx,
                )
                .into_any_element(),
            );
            let threads = snapshot
                .threads
                .iter()
                .filter(|thread| thread.project_id == project.id);
            let mut archived = Vec::new();
            for thread in threads {
                if thread.archived_sequence.is_some() {
                    archived.push(thread);
                } else {
                    rows.push(
                        self.row(
                            Selection::Thread(thread.id.clone()),
                            &thread.title,
                            window,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
            }
            if !archived.is_empty() {
                archived.sort_by_key(|thread| std::cmp::Reverse(thread.archived_sequence));
                rows.push(
                    div()
                        .pl(px(20.))
                        .pt_1()
                        .text_xs()
                        .text_color(rgb(palette.sidebar_muted))
                        .child("Archived threads")
                        .into_any_element(),
                );
                for thread in archived {
                    rows.push(
                        self.row(
                            Selection::Thread(thread.id.clone()),
                            &thread.title,
                            window,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
            }
        }
        rows
    }
}

fn archive_attempt(thread: &project_data::Thread, command_id: String) -> (Command, Selection) {
    let thread_id = thread.id.clone();
    if thread.archived_sequence.is_some() {
        let selection = Selection::Thread(thread_id.clone());
        (
            Command::ThreadUnarchive {
                command_id,
                thread_id,
            },
            selection,
        )
    } else {
        (
            Command::ThreadArchive {
                command_id,
                thread_id,
            },
            Selection::Project(thread.project_id.clone()),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn control(
    palette: Palette,
    id: impl Into<gpui::ElementId>,
    label: SharedString,
    focus: &FocusHandle,
    window: &Window,
    cx: &mut Context<ProjectView>,
    action: impl Fn(&mut ProjectView, &mut Window, &mut Context<ProjectView>) + 'static,
) -> Stateful<Div> {
    let action = Rc::new(action);
    let click_action = action.clone();
    let click_focus = focus.clone();
    div()
        .id(id)
        .track_focus(focus)
        .tab_stop(true)
        .border_1()
        .border_color(if focus.is_focused(window) {
            rgb(palette.action)
        } else {
            rgba(0)
        })
        .rounded_md()
        .bg(rgb(palette.composer_surface))
        .px_2()
        .py_1()
        .text_sm()
        .cursor_pointer()
        .child(label)
        .on_click(cx.listener(move |view, _, window, cx| {
            click_focus.focus(window);
            click_action(view, window, cx);
        }))
        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            if !event.is_held
                && event.keystroke.modifiers.number_of_modifiers() == 0
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                action(view, window, cx);
                cx.stop_propagation();
            }
        }))
}

impl Render for ProjectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let can_edit = self.can_edit();
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgba(palette.border_rgba))
            .child("Projects")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(appearance::selector(cx, window, &self.appearance_focus))
                    .children(
                        (!self.busy && self.edit.is_none() && self.pending.is_none()).then(|| {
                            control(
                                palette,
                                "native-catalog-reload",
                                "Reload".into(),
                                &self.reload_focus,
                                window,
                                cx,
                                |view, _, cx| view.reload(cx),
                            )
                        }),
                    ),
            );
        let sidebar = div()
            .w(px(
                (f32::from(window.viewport_size().width) * 0.34).clamp(120., 280.)
            ))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(palette.sidebar))
            .text_color(rgb(palette.sidebar_foreground))
            .border_r_1()
            .border_color(rgba(palette.border_rgba))
            .child(div().p_2().text_sm().child("Projects and threads"))
            .children(can_edit.then(|| {
                div().px_2().pb_2().child(control(
                    palette,
                    "native-catalog-new-project",
                    "New project".into(),
                    &self.new_project_focus,
                    window,
                    cx,
                    |view, window, cx| view.edit(EditKind::CreateProject, window, cx),
                ))
            }))
            .child(
                div()
                    .id("native-catalog-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .children(self.list(window, cx)),
            );
        let selected_title = self.selected_title().map(str::to_owned);
        let is_thread = matches!(self.selection, Some(Selection::Thread(_)));
        let can_create_thread = can_edit && self.selected_project().is_some();
        let can_rename = can_edit && selected_title.is_some();
        let archive_label = self.selected_thread().map(|thread| {
            if thread.archived_sequence.is_some() {
                "Restore thread"
            } else {
                "Archive thread"
            }
        });
        let details = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .id("native-catalog-detail")
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().text_color(rgb(palette.muted))
                .child("Native metadata preview. No messages, workspace access, or providers."))
            .children(self.error.map(|error| {
                div().text_sm().text_color(rgb(palette.error)).child(error)
            }))
            .children((self.busy && self.pending.is_none()).then(|| div().child("Loading catalog…")))
            .children(self.stale.then(|| div().child("Reload the catalog before making more changes.")))
            .children(self.edit.as_ref().map(|edit| {
                div().flex().flex_col().gap_2()
                    .child(edit.kind.label())
                    .child("Title")
                    .child(self.input.clone())
                    .children(self.pending.is_none().then(|| div().flex().flex_wrap().gap_2()
                        .child(control(
                            palette, "native-catalog-save", "Save".into(),
                            &self.save_focus, window, cx, |view, window, cx| view.save(window, cx),
                        ))
                        .child(control(
                            palette, "native-catalog-cancel", "Cancel".into(), &self.cancel_focus, window, cx,
                            |view, window, cx| view.cancel_edit(window, cx),
                        ))))
            }))
            .children((self.pending.is_some() && self.busy).then(|| div().child("Saving…")))
            .children((self.pending.is_some() && !self.busy).then(|| {
                div().flex().flex_col().gap_2()
                    .child(div().text_sm().text_color(rgb(palette.muted))
                        .child("Retry sends the same request. Reload only checks the saved catalog and closes this editor."))
                    .child(div().flex().flex_wrap().gap_2()
                        .child(control(
                            palette, "native-catalog-retry", "Retry".into(), &self.save_focus,
                            window, cx, |view, window, cx| view.dispatch_pending(window, cx),
                        ))
                        .child(control(
                            palette, "native-catalog-discard-reload", "Reload without retrying".into(),
                            &self.cancel_focus, window, cx, |view, window, cx| view.discard_and_reload(window, cx),
                        )))
            }))
            .children((self.edit.is_none() && self.pending.is_none() && !self.busy && self.snapshot.is_some()).then(|| {
                div().flex().flex_col().gap_3()
                    .child(div().text_lg().child(selected_title.unwrap_or_else(|| {
                        if self.selection.is_none()
                            && self.snapshot.as_ref().is_some_and(|snapshot| snapshot.projects.is_empty())
                        {
                            "No projects yet".into()
                        } else {
                            "Select a project or thread".into()
                        }
                    })))
                    .children(is_thread.then(|| div().child("This thread has metadata only; chat is not connected.")))
                    .children((archive_label == Some("Restore thread")).then(|| div().text_sm().child("Archived thread")))
                    .child(div().flex().flex_wrap().gap_2()
                        .children(can_create_thread.then(|| control(
                            palette, "native-catalog-new-thread", "New thread".into(),
                            &self.new_thread_focus, window, cx,
                            |view, window, cx| {
                                if let Some(project) = view.selected_project().map(str::to_owned) {
                                    view.edit(EditKind::CreateThread(project), window, cx);
                                }
                            },
                        )))
                        .children(can_rename.then(|| control(
                            palette, "native-catalog-rename", if is_thread { "Rename thread".into() } else { "Rename project".into() },
                            &self.rename_focus, window, cx,
                            |view, window, cx| {
                                if let Some(item) = view.selection.clone() {
                                    view.edit(EditKind::Rename(item), window, cx);
                                }
                            },
                        )))
                        .children(archive_label.filter(|_| can_edit).map(|label| control(
                            palette, "native-catalog-archive", label.into(), &self.archive_focus,
                            window, cx, |view, window, cx| view.toggle_archive(window, cx),
                        ))))
            }));
        div()
            .id("native-project-catalog")
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(sidebar)
                    .child(details),
            )
    }
}

pub fn run(session: Session, appearance: Appearance) {
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, appearance);
        composer::bind(cx);
        let bounds = Bounds::centered(None, size(px(870.), px(600.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(|cx| {
                    let input =
                        cx.new(|cx| Composer::with_placeholder("Enter a title…", false, cx));
                    cx.subscribe_in(
                        &input,
                        window,
                        |view: &mut ProjectView, _, _: &SendRequested, window, cx| {
                            view.save(window, cx);
                        },
                    )
                    .detach();
                    let mut view = ProjectView {
                        session,
                        input,
                        snapshot: None,
                        min_sequence: 0,
                        selection: None,
                        row_focus: BTreeMap::new(),
                        edit: None,
                        pending: None,
                        busy: false,
                        stale: false,
                        error: None,
                        reload_focus: cx.focus_handle(),
                        new_project_focus: cx.focus_handle(),
                        new_thread_focus: cx.focus_handle(),
                        rename_focus: cx.focus_handle(),
                        archive_focus: cx.focus_handle(),
                        save_focus: cx.focus_handle(),
                        cancel_focus: cx.focus_handle(),
                        appearance_focus: std::array::from_fn(|_| cx.focus_handle()),
                    };
                    view.reload(cx);
                    view
                })
            },
        );
        match opened {
            Ok(_) => cx.activate(true),
            Err(_) => {
                eprintln!("Could not open the native projects window.");
                std::process::exit(1);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_selects_parent_and_restore_selects_the_same_thread() {
        let mut thread = project_data::Thread {
            id: "thread".into(),
            project_id: "project".into(),
            title: "Unchanged".into(),
            archived_sequence: None,
        };
        let (command, selection) = archive_attempt(&thread, "archive".into());
        assert_eq!(
            command,
            Command::ThreadArchive {
                command_id: "archive".into(),
                thread_id: "thread".into(),
            }
        );
        assert!(matches!(selection, Selection::Project(id) if id == "project"));
        thread.archived_sequence = Some(3);
        let (command, selection) = archive_attempt(&thread, "restore".into());
        assert_eq!(
            command,
            Command::ThreadUnarchive {
                command_id: "restore".into(),
                thread_id: "thread".into(),
            }
        );
        assert!(matches!(selection, Selection::Thread(id) if id == "thread"));
        assert_eq!(thread.title, "Unchanged");
    }

    #[test]
    fn typed_catalog_commands_bind_the_parent_or_exact_selection() {
        let (thread, selection) = EditKind::CreateThread("parent".into()).command_with_ids(
            "Thread".into(),
            "command".into(),
            || "record".into(),
        );
        assert!(matches!(selection, Selection::Thread(id) if id == "record"));
        assert_eq!(
            thread,
            Command::ThreadCreate {
                title: "Thread".into(),
                command_id: "command".into(),
                project_id: "parent".into(),
                thread_id: "record".into(),
            }
        );

        let (rename, selection) = EditKind::Rename(Selection::Project("parent".into()))
            .command_with_ids("Renamed".into(), "next".into(), || {
                panic!("rename must keep the ID")
            });
        assert!(matches!(selection, Selection::Project(id) if id == "parent"));
        assert_eq!(
            rename,
            Command::ProjectUpdate {
                title: "Renamed".into(),
                command_id: "next".into(),
                project_id: "parent".into(),
            }
        );
    }
}
