//! Native UI for inert, persisted project ACP draft metadata only.
use std::{collections::BTreeMap, rc::Rc};

use gpui::{
    App, Context, Div, Entity, EventEmitter, FocusHandle, KeyDownEvent, Stateful, Window, div,
    prelude::*, rgb, rgba,
};
use serde_json::Value;

use crate::{
    acp_draft::{Draft, MAX_ARGUMENTS},
    appearance::{self, Palette},
    composer::Composer,
    thread::{SavedAcpDraft, Session, trim_acp_display_name},
};

#[path = "project_registry.rs"]
mod registry;

pub(super) struct Dismiss;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    id: String,
    revision: String,
}

impl Target {
    fn of(row: &SavedAcpDraft) -> Self {
        Self {
            id: row.instance_id.clone(),
            revision: row.revision.clone(),
        }
    }

    fn still_exists(&self, rows: &[SavedAcpDraft]) -> bool {
        rows.iter()
            .any(|row| row.is_disabled() && Self::of(row) == *self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Create,
    Rename(Target),
    Remove(Target),
}

enum Write {
    Create(Value),
    Rename(Target, Option<String>),
    Remove(Target),
}

pub(super) struct View {
    session: Session,
    registry: Entity<registry::View>,
    registry_open: bool,
    registry_focus: FocusHandle,
    rows: Option<Vec<SavedAcpDraft>>,
    row_focus: BTreeMap<String, [FocusHandle; 2]>,
    label: Entity<Composer>,
    identity: Entity<Composer>,
    command: Entity<Composer>,
    color: Entity<Composer>,
    args: Vec<Entity<Composer>>,
    edit: Option<Edit>,
    error: Option<&'static str>,
    notice: Option<&'static str>,
    open: bool,
    reading: bool,
    writing: bool,
    generation: u64,
    back_focus: FocusHandle,
    reload_focus: FocusHandle,
    start_focus: FocusHandle,
    save_focus: FocusHandle,
    cancel_focus: FocusHandle,
    add_argument_focus: FocusHandle,
    remove_argument_focus: FocusHandle,
}

impl EventEmitter<Dismiss> for View {}

impl View {
    pub(super) fn new(session: Session, cx: &mut Context<Self>) -> Self {
        let registry = cx.new(|cx| registry::View::new(session.clone(), cx));
        cx.subscribe(
            &registry,
            |view: &mut Self, _, _: &registry::Dismiss, cx| view.close_registry(cx),
        )
        .detach();
        Self {
            session,
            registry,
            registry_open: false,
            registry_focus: cx.focus_handle(),

            rows: None,
            row_focus: BTreeMap::new(),
            label: cx.new(|cx| Composer::with_placeholder("Optional name", true, cx)),
            identity: cx.new(|cx| Composer::with_placeholder("Instance ID", false, cx)),
            command: cx.new(|cx| Composer::with_placeholder("Executable name or path", false, cx)),
            color: cx.new(|cx| Composer::with_placeholder("#2563eb", true, cx)),
            args: Vec::new(),
            edit: None,
            error: None,
            notice: None,
            open: false,
            reading: false,
            writing: false,
            generation: 0,
            back_focus: cx.focus_handle(),
            reload_focus: cx.focus_handle(),
            start_focus: cx.focus_handle(),
            save_focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            add_argument_focus: cx.focus_handle(),
            remove_argument_focus: cx.focus_handle(),
        }
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            return;
        }
        self.open = true;
        self.back_focus.focus(window);
        self.reload(cx);
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.close_registry(cx);
        self.generation = self.generation.wrapping_add(1);
        self.open = false;
        self.reading = false;
        self.rows = None;
        self.row_focus.clear();
        self.error = None;
        self.notice = None;
        self.clear_edit(cx);
        cx.notify();
    }

    fn open_registry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open
            || self.registry_open
            || self.writing
            || self.edit.is_some()
            || self.is_composing(cx)
        {
            return;
        }
        self.registry_open = true;
        let return_focus = self.registry_focus.clone();
        self.registry
            .update(cx, |registry, cx| registry.open(return_focus, window, cx));
        cx.notify();
    }

    fn close_registry(&mut self, cx: &mut Context<Self>) {
        if !self.registry_open {
            return;
        }
        self.registry_open = false;
        self.registry.update(cx, |registry, cx| registry.close(cx));
        cx.notify();
    }

    fn clear_edit(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        for field in [&self.label, &self.identity, &self.command, &self.color] {
            field.update(cx, |input, cx| input.set_draft("", cx));
        }
        self.args.clear();
    }

    fn is_composing(&self, cx: &App) -> bool {
        [&self.label, &self.identity, &self.command, &self.color]
            .into_iter()
            .chain(self.args.iter())
            .any(|field| field.read(cx).is_composing())
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if self.writing || self.is_composing(cx) {
            return false;
        }
        cx.emit(Dismiss);
        true
    }

    fn install(
        &mut self,
        result: Result<Vec<SavedAcpDraft>, &'static str>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(rows) => {
                let mut previous = std::mem::take(&mut self.row_focus);
                self.row_focus = rows
                    .iter()
                    .map(|row| {
                        let id = row.instance_id.clone();
                        let focus = previous
                            .remove(&id)
                            .unwrap_or_else(|| std::array::from_fn(|_| cx.focus_handle()));
                        (id, focus)
                    })
                    .collect();
                self.rows = Some(rows);
            }
            Err(error) => {
                self.rows = None;
                self.row_focus.clear();
                if self.error.is_none() {
                    self.error = Some(error);
                } else {
                    self.notice =
                        Some("Could not reload the saved list. Use Reload before making changes.");
                }
            }
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.open || self.registry_open || self.reading || self.writing || self.edit.is_some() {
            return;
        }
        self.reading = true;
        self.error = None;
        self.notice = None;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.project_drafts() });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.open && view.generation == generation {
                    view.reading = false;
                    view.install(result, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn begin(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open || self.registry_open || self.reading || self.writing || self.edit.is_some() {
            return;
        }
        let Some(rows) = &self.rows else { return };
        match &edit {
            Edit::Create => {
                let id = Draft::local_default_id(rows.iter().map(|row| row.instance_id.clone()));
                self.identity
                    .update(cx, |field, cx| field.set_draft(&id, cx));
                self.command.read(cx).focus(window);
            }
            Edit::Rename(target) if target.still_exists(rows) => {
                let name = rows
                    .iter()
                    .find(|row| row.instance_id == target.id)
                    .and_then(|row| row.display_name.as_deref())
                    .unwrap_or_default();
                self.label.update(cx, |field, cx| field.set_draft(name, cx));
                self.label.read(cx).focus(window);
            }
            Edit::Remove(target) if target.still_exists(rows) => self.cancel_focus.focus(window),
            _ => return,
        }
        self.generation = self.generation.wrapping_add(1);
        self.edit = Some(edit);
        self.error = None;
        self.notice = None;
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.edit.is_none() || self.writing || self.is_composing(cx) {
            return false;
        }
        self.clear_edit(cx);
        self.error = None;
        self.back_focus.focus(window);
        cx.notify();
        true
    }

    fn add_argument(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit != Some(Edit::Create)
            || self.args.len() >= MAX_ARGUMENTS
            || self.is_composing(cx)
        {
            return;
        }
        let field =
            cx.new(|cx| Composer::with_placeholder("Literal argument, may be empty", true, cx));
        field.read(cx).focus(window);
        self.args.push(field);
        cx.notify();
    }

    fn remove_argument(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit != Some(Edit::Create) || self.is_composing(cx) {
            return;
        }
        if self.args.pop().is_some() {
            self.add_argument_focus.focus(window);
            cx.notify();
        }
    }

    fn write_payload(&self, cx: &App) -> Result<Write, &'static str> {
        let Some(rows) = &self.rows else {
            return Err("Reload the saved drafts first.");
        };
        match &self.edit {
            Some(Edit::Create) => {
                let mut draft = Draft::from_local();
                if !draft.review(
                    self.label.read(cx).draft(),
                    self.identity.read(cx).draft(),
                    rows.iter().map(|row| row.instance_id.as_str()),
                    self.color.read(cx).draft(),
                    Some((
                        self.command.read(cx).draft(),
                        self.args
                            .iter()
                            .map(|field| field.read(cx).draft())
                            .collect(),
                    )),
                ) {
                    return Err(draft
                        .error
                        .unwrap_or("Enter valid disabled ACP draft settings."));
                }
                Ok(Write::Create(draft.save_payload()?))
            }
            Some(Edit::Rename(target)) if target.still_exists(rows) => {
                let name = trim_acp_display_name(self.label.read(cx).draft());
                if name.len() > 256 || name.chars().any(char::is_control) {
                    return Err("Use at most 256 bytes of plain text for the display name.");
                }
                Ok(Write::Rename(
                    target.clone(),
                    (!name.is_empty()).then(|| name.to_owned()),
                ))
            }
            Some(Edit::Remove(target)) if target.still_exists(rows) => {
                Ok(Write::Remove(target.clone()))
            }
            _ => Err("This draft changed. Reload the saved list before continuing."),
        }
    }

    fn save(
        &mut self,
        generation: u64,
        expected: &Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.generation != generation
            || !self.open
            || self.registry_open
            || self.reading
            || self.writing
            || self.is_composing(cx)
            || self.edit.as_ref() != Some(expected)
        {
            return;
        }
        let write = match self.write_payload(cx) {
            Ok(write) => write,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        self.writing = true;
        self.error = None;
        self.notice = None;
        self.clear_edit(cx);
        self.back_focus.focus(window);
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let session = self.session.clone();
        let request = cx.background_executor().spawn(async move {
            let outcome = match write {
                Write::Create(value) => session.project_draft_create(value).map(|_| ()),
                Write::Rename(target, name) => {
                    session.project_draft_rename(&target.id, &target.revision, name.as_deref())
                }
                Write::Remove(target) => session.project_draft_remove(&target.id, &target.revision),
            };
            // Never retry a write automatically. A conflict or lost response is
            // always followed by a fresh scoped read before editing is enabled.
            (outcome, session.project_drafts())
        });
        cx.spawn(async move |view, cx| {
            let (outcome, list) = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.open && view.generation == generation {
                    view.writing = false;
                    match outcome {
                        Ok(()) => view.notice = Some("Saved disabled ACP draft changes."),
                        Err(error) => view.error = Some(error),
                    }
                    view.install(list, cx);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn render_editor(&self, edit: &Edit, window: &Window, cx: &mut Context<Self>) -> Div {
        let palette = appearance::current(cx);
        let mut form = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(rgb(palette.sidebar));
        let action = match edit {
            Edit::Create => {
                form = form
                    .child("New disabled local ACP draft")
                    .child(field("draft-executable-field", "Executable", &self.command))
                    .child(field("draft-identity-field", "Instance ID", &self.identity))
                    .child(field(
                        "draft-name-field",
                        "Display name (optional)",
                        &self.label,
                    ))
                    .child(field(
                        "draft-color-field",
                        "Accent color (optional)",
                        &self.color,
                    ))
                    .children(self.args.iter().enumerate().map(|(index, argument)| {
                        field(
                            ("project-draft-argument", index),
                            format!("Argument {}", index + 1),
                            argument,
                        )
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children((self.args.len() < MAX_ARGUMENTS).then(|| {
                                control(
                                    palette,
                                    "project-draft-argument-add",
                                    "Add argument",
                                    &self.add_argument_focus,
                                    window,
                                    cx,
                                    |view, window, cx| view.add_argument(window, cx),
                                )
                            }))
                            .children((!self.args.is_empty()).then(|| {
                                control(
                                    palette,
                                    "project-draft-argument-remove",
                                    "Remove last argument",
                                    &self.remove_argument_focus,
                                    window,
                                    cx,
                                    |view, window, cx| view.remove_argument(window, cx),
                                )
                            })),
                    )
                    .child(div().text_xs().child(
                        "Arguments are saved separately in order. No shell parsing or execution.",
                    ));
                "Save disabled draft"
            }
            Edit::Rename(target) => {
                form = form
                    .child(format!("Rename draft {}", target.id))
                    .child(field(
                        "draft-rename-field",
                        "Display name (blank clears it)",
                        &self.label,
                    ));
                "Save name"
            }
            Edit::Remove(target) => {
                form = form.child(format!("Remove disabled draft {}?", target.id));
                "Remove draft"
            }
        };
        let expected = edit.clone();
        let generation = self.generation;
        form.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(control(
                    palette,
                    "project-draft-commit",
                    action,
                    &self.save_focus,
                    window,
                    cx,
                    move |view, window, cx| view.save(generation, &expected, window, cx),
                ))
                .child(control(
                    palette,
                    "project-draft-cancel",
                    "Cancel",
                    &self.cancel_focus,
                    window,
                    cx,
                    |view, window, cx| {
                        view.cancel(window, cx);
                    },
                )),
        )
    }
}

fn field(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    value: &Entity<Composer>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().child(label.into()))
        .child(value.clone())
}

fn control(
    palette: Palette,
    id: &'static str,
    label: &'static str,
    focus: &FocusHandle,
    window: &Window,
    cx: &mut Context<View>,
    action: impl Fn(&mut View, &mut Window, &mut Context<View>) + 'static,
) -> Stateful<Div> {
    let action = Rc::new(action);
    let click = action.clone();
    let focus_click = focus.clone();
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
        .text_sm()
        .cursor_pointer()
        .px_2()
        .py_1()
        .child(label)
        .on_click(cx.listener(move |view, _, window, cx| {
            // Keep the text input focused during IME composition.
            if !view.is_composing(cx) {
                focus_click.focus(window);
                click(view, window, cx);
            }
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

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.registry_open {
            return self.registry.clone().into_any_element();
        }
        let palette = appearance::current(cx);
        let controls_enabled = !self.reading && !self.writing && self.edit.is_none();
        let rows = self
            .rows
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|row| {
                let target = Target::of(row);
                let rename = target.clone();
                let [rename_focus, remove_focus] = &self.row_focus[&row.instance_id];
                div()
                    .id(gpui::SharedString::from(row.instance_id.clone()))
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .p_2()
                    .rounded_md()
                    .bg(rgb(palette.sidebar))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                row.display_name
                                    .as_deref()
                                    .unwrap_or(&row.instance_id)
                                    .to_owned(),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(format!("{} · Local ACP · Disabled", row.instance_id)),
                            ),
                    )
                    .children(controls_enabled.then(|| {
                        div()
                            .flex()
                            .gap_2()
                            .child(control(
                                palette,
                                "project-draft-rename",
                                "Rename",
                                rename_focus,
                                window,
                                cx,
                                move |view, window, cx| {
                                    view.begin(Edit::Rename(rename.clone()), window, cx)
                                },
                            ))
                            .child(control(
                                palette,
                                "project-draft-remove",
                                "Remove",
                                remove_focus,
                                window,
                                cx,
                                move |view, window, cx| {
                                    view.begin(Edit::Remove(target.clone()), window, cx)
                                },
                            ))
                    }))
            })
            .collect::<Vec<_>>();
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(control(
                palette,
                "project-draft-back",
                "Back to projects",
                &self.back_focus,
                window,
                cx,
                |view, _, cx| {
                    view.dismiss(cx);
                },
            ))
            .child("ACP provider drafts")
            .children((self.edit.is_none() && !self.writing).then(|| {
                control(
                    palette,
                    "project-draft-browse-registry",
                    "Browse ACP Registry",
                    &self.registry_focus,
                    window,
                    cx,
                    |view, window, cx| view.open_registry(window, cx),
                )
            }))
            .children(controls_enabled.then(|| {
                control(
                    palette,
                    "project-draft-reload",
                    "Reload",
                    &self.reload_focus,
                    window,
                    cx,
                    |view, _, cx| view.reload(cx),
                )
            }));
        div()
            .id("project-disabled-acp-drafts")
            .size_full().min_h_0().flex().flex_col().p_3().gap_2()
            .bg(rgb(palette.canvas)).text_color(rgb(palette.foreground))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && (view.cancel(window, cx) || view.dismiss(cx))
                {
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .child(div().text_sm().text_color(rgb(palette.muted)).child(
                "These drafts stay disabled. Nothing is installed, started, or signed in. Do not enter credentials.",
            ))
            .children(self.error.map(|error| div().text_sm().text_color(rgb(palette.error)).child(error)))
            .children(self.notice.map(|notice| div().text_sm().child(notice)))
            .children(self.reading.then(|| div().child("Loading disabled drafts…")))
            .children(self.writing.then(|| div().child("Saving and refreshing the list…")))
            .child(
                div().id("project-provider-form-and-list").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap_2()
                    .children(self.edit.as_ref().map(|edit| self.render_editor(edit, window, cx)))
                    .children((controls_enabled && self.rows.is_some()).then(|| control(
                        palette, "project-draft-add", "New local ACP draft", &self.start_focus, window, cx,
                        |view, window, cx| view.begin(Edit::Create, window, cx),
                    )))
                    .children((self.rows.as_ref().is_some_and(Vec::is_empty) && self.edit.is_none()).then(|| div().child("No saved drafts.")))
                    .children(rows),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn draft(id: &str, revision: &str, enabled: bool) -> SavedAcpDraft {
        serde_json::from_value(json!({
            "instanceId":id, "displayName":"Fixture", "source":"local",
            "revision":revision, "enabled":enabled,
        }))
        .unwrap()
    }

    #[test]
    fn project_provider_target_requires_exact_current_disabled_revision() {
        let target = Target::of(&draft("fixture", "old", false));
        assert!(target.still_exists(&[draft("fixture", "old", false)]));
        assert!(!target.still_exists(&[draft("fixture", "new", false)]));
        assert!(!target.still_exists(&[draft("different", "old", false)]));
        assert!(!target.still_exists(&[draft("fixture", "old", true)]));
        assert!(!target.still_exists(&[]));
    }
}
