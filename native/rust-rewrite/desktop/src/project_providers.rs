//! Native UI for inert, persisted project ACP draft metadata only.
use std::{collections::BTreeMap, rc::Rc};

use gpui::{
    App, Context, Div, Entity, EntityId, EventEmitter, FocusHandle, KeyDownEvent, Stateful, Window,
    div, prelude::*, rgb, rgba,
};
use serde_json::Value;

use crate::{
    acp_draft::{Draft, LocalCommand, MAX_ARGUMENTS, validate_command},
    appearance::{self, Palette},
    composer::Composer,
    thread::{
        AcpDraftSource, ProjectDraftAvailability, SavedAcpDraft, Session, trim_acp_display_name,
    },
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

    fn metadata<'a>(&self, rows: &'a [SavedAcpDraft]) -> Option<&'a SavedAcpDraft> {
        rows.iter().find(|row| {
            row.is_disabled()
                && row.source == AcpDraftSource::Local
                && row.instance_id == self.id
                && row.revision == self.revision
        })
    }

    fn still_exists(&self, rows: &[SavedAcpDraft]) -> bool {
        self.metadata(rows).is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailAvailability {
    Loading,
    Disabled,
    Missing,
    Stale,
    Failed,
}

struct DraftDetails {
    target: Target,
    generation: u64,
    availability: DetailAvailability,
}

impl DraftDetails {
    fn new(target: Target, generation: u64) -> Self {
        Self {
            target,
            generation,
            availability: DetailAvailability::Loading,
        }
    }

    fn resolve(
        &mut self,
        target: &Target,
        generation: u64,
        result: Result<ProjectDraftAvailability, &'static str>,
    ) -> bool {
        if self.target != *target
            || self.generation != generation
            || self.availability != DetailAvailability::Loading
        {
            return false;
        }
        self.availability = match result {
            Ok(ProjectDraftAvailability::Disabled) => DetailAvailability::Disabled,
            Ok(ProjectDraftAvailability::Missing) => DetailAvailability::Missing,
            Ok(ProjectDraftAvailability::Stale) => DetailAvailability::Stale,
            Err(_) => DetailAvailability::Failed,
        };
        true
    }

    fn status(&self) -> (&'static str, bool) {
        match self.availability {
            DetailAvailability::Loading => ("Checking this saved draft…", false),
            DetailAvailability::Disabled => {
                ("State: Disabled draft. It cannot be launched.", false)
            }
            DetailAvailability::Missing => {
                ("This draft is no longer saved. Reload the list.", true)
            }
            DetailAvailability::Stale => (
                "This draft changed. Reload the list to see the current revision.",
                true,
            ),
            DetailAvailability::Failed => (
                "Could not check this draft. Reopen Details to try again.",
                true,
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Create,
    ReviewCreate(Rc<Value>),
    Replace(Target),
    ReviewReplace(Target, Rc<LocalCommand>),
    Rename(Target),
    Remove(Target),
}

impl Edit {
    fn edits_command(&self) -> bool {
        matches!(self, Self::Create | Self::Replace(_))
    }

    fn review_back(&self) -> Option<Self> {
        match self {
            Self::ReviewCreate(_) => Some(Self::Create),
            Self::ReviewReplace(target, _) => Some(Self::Replace(target.clone())),
            _ => None,
        }
    }
}

enum Write {
    Create(Value),
    Replace(Target, String, Vec<String>),
    Rename(Target, Option<String>),
    Remove(Target),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreateField {
    Executable,
    InstanceId,
}

// Route the shared draft validator's messages without reimplementing its
// syntax, length, or duplicate rules. Unmapped failures remain visible.
fn create_error_field(error: &str) -> Option<CreateField> {
    match error {
        "Executable is required." | "Executable must be one line and at most 512 bytes." => {
            Some(CreateField::Executable)
        }
        "Instance ID is required."
        | "Instance ID must be 64 characters or fewer."
        | "Instance ID must start with a letter and use only letters, digits, '-', or '_'."
        | "That instance ID already exists." => Some(CreateField::InstanceId),
        _ => None,
    }
}

struct Argument {
    field: Entity<Composer>,
    remove_focus: FocusHandle,
    up_focus: FocusHandle,
    down_focus: FocusHandle,
}

#[derive(Clone, Copy)]
enum ArgumentDirection {
    Up,
    Down,
}

impl ArgumentDirection {
    fn neighbor(self, index: usize, len: usize) -> Option<usize> {
        match self {
            Self::Up => index.checked_sub(1).filter(|previous| *previous < len),
            Self::Down => index.checked_add(1).filter(|next| *next < len),
        }
    }
}

// Swap field entities, not their text. Placeholders, selection and literal
// spelling stay attached to each row; a stale action cannot move a neighbor.
fn move_argument_row<T>(
    rows: &mut [T],
    matches: impl FnMut(&T) -> bool,
    direction: ArgumentDirection,
) -> Option<usize> {
    let index = rows.iter().position(matches)?;
    let next = direction.neighbor(index, rows.len())?;
    rows.swap(index, next);
    Some(next)
}

// Return the adjacent row to focus, preferring the next row. Match the
// field identity rather than a rendered position: stale actions are no-ops.
fn remove_argument_row<T>(
    rows: &mut Vec<T>,
    matches: impl FnMut(&T) -> bool,
) -> Option<Option<usize>> {
    let index = rows.iter().position(matches)?;
    rows.remove(index);
    Some((!rows.is_empty()).then(|| index.min(rows.len() - 1)))
}

pub(super) struct View {
    session: Session,
    registry: Entity<registry::View>,
    registry_open: bool,
    registry_focus: FocusHandle,
    rows: Option<Vec<SavedAcpDraft>>,
    row_focus: BTreeMap<String, [FocusHandle; 4]>,
    details: Option<DraftDetails>,
    label: Entity<Composer>,
    identity: Entity<Composer>,
    command: Entity<Composer>,
    color: Entity<Composer>,
    args: Vec<Argument>,
    edit: Option<Edit>,
    create_attempted: bool,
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
    edit_review_focus: FocusHandle,
    add_argument_focus: FocusHandle,
}

impl EventEmitter<Dismiss> for View {}

impl View {
    pub(super) fn new(session: Session, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let registry = cx.new(|cx| registry::View::new(session.clone(), cx));
        cx.subscribe(
            &registry,
            |view: &mut Self, _, _: &registry::Dismiss, cx| view.close_registry(cx),
        )
        .detach();
        cx.subscribe_in(
            &registry,
            window,
            |view: &mut Self, registry, request: &registry::LocalDraftRequested, window, cx| {
                if view.registry_open
                    && view.can_begin_local_draft()
                    && registry.read(cx).accepts_local_draft(request, cx)
                {
                    view.close_registry(cx);
                    view.clear_edit(cx);
                    view.begin(Edit::Create, window, cx);
                }
            },
        )
        .detach();
        let label = cx.new(|cx| Composer::with_placeholder("Optional name", true, cx));
        let identity = cx.new(|cx| Composer::with_placeholder("Instance ID", false, cx));
        let command = cx.new(|cx| Composer::with_placeholder("Executable name or path", false, cx));
        let color = cx.new(|cx| Composer::with_placeholder("#2563eb", true, cx));
        for field in [&label, &identity, &command, &color] {
            observe_create_field(field, cx);
        }
        Self {
            session,
            registry,
            registry_open: false,
            registry_focus: cx.focus_handle(),

            rows: None,
            row_focus: BTreeMap::new(),
            details: None,
            label,
            identity,
            command,
            color,
            args: Vec::new(),
            edit: None,
            create_attempted: false,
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
            edit_review_focus: cx.focus_handle(),
            add_argument_focus: cx.focus_handle(),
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
        self.details = None;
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
        self.details = None;
        self.registry_open = true;
        let return_focus = self.registry_focus.clone();
        let allowed = self.can_begin_local_draft();
        self.registry.update(cx, |registry, cx| {
            registry.open(return_focus, allowed, window, cx);
        });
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

    fn can_begin_local_draft(&self) -> bool {
        self.open && !self.reading && !self.writing && self.edit.is_none() && self.rows.is_some()
    }

    fn clear_edit(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        self.create_attempted = false;
        for field in [&self.label, &self.identity, &self.command, &self.color] {
            field.update(cx, |input, cx| input.set_draft("", cx));
        }
        self.args.clear();
    }

    fn is_composing(&self, cx: &App) -> bool {
        [&self.label, &self.identity, &self.command, &self.color]
            .into_iter()
            .chain(self.args.iter().map(|arg| &arg.field))
            .any(|field| field.read(cx).is_composing())
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if self.writing || self.is_composing(cx) {
            return false;
        }
        cx.emit(Dismiss);
        true
    }

    fn toggle_details(&mut self, target: Target, cx: &mut Context<Self>) {
        if !self.open
            || self.registry_open
            || !self.can_begin_local_draft()
            || !self
                .rows
                .as_deref()
                .is_some_and(|rows| target.still_exists(rows))
        {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        if self
            .details
            .as_ref()
            .is_some_and(|details| details.target == target)
        {
            self.details = None;
            cx.notify();
            return;
        }

        let generation = self.generation;
        self.details = Some(DraftDetails::new(target.clone(), generation));
        let session = self.session.clone();
        let requested = target.clone();
        let request = cx.background_executor().spawn(async move {
            session.project_draft_availability(&requested.id, &requested.revision)
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.open
                    && view.generation == generation
                    && view
                        .rows
                        .as_deref()
                        .is_some_and(|rows| target.still_exists(rows))
                    && let Some(details) = &mut view.details
                    && details.resolve(&target, generation, result)
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn dismiss_details(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_begin_local_draft() {
            return false;
        }
        let Some(details) = self.details.take() else {
            return false;
        };
        self.generation = self.generation.wrapping_add(1);
        if let Some([focus, ..]) = self.row_focus.get(&details.target.id) {
            focus.focus(window);
        }
        cx.notify();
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
                if self
                    .details
                    .as_ref()
                    .is_some_and(|details| !details.target.still_exists(&rows))
                {
                    self.details = None;
                }
                self.rows = Some(rows);
            }
            Err(error) => {
                self.rows = None;
                self.row_focus.clear();
                self.details = None;
                if self.error.is_none() {
                    self.error = Some(error);
                } else {
                    self.notice =
                        Some("Could not reload the saved list. Use Reload before making changes.");
                }
            }
        }
        if self.registry_open {
            let allowed = self.can_begin_local_draft();
            self.registry.update(cx, |registry, cx| {
                registry.set_local_draft_allowed(allowed, cx);
            });
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if !self.open || self.registry_open || self.reading || self.writing || self.edit.is_some() {
            return;
        }
        self.reading = true;
        self.details = None;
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
            Edit::Replace(target) if target.still_exists(rows) => {
                self.command.update(cx, |input, cx| input.set_draft("", cx));
                self.args.clear();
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
        self.details = None;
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
        if !self.edit.as_ref().is_some_and(Edit::edits_command)
            || self.args.len() >= MAX_ARGUMENTS
            || self.is_composing(cx)
        {
            return;
        }
        let field =
            cx.new(|cx| Composer::with_placeholder("Literal argument, may be empty", true, cx));
        observe_create_field(&field, cx);
        field.read(cx).focus(window);
        self.args.push(Argument {
            field,
            remove_focus: cx.focus_handle(),
            up_focus: cx.focus_handle(),
            down_focus: cx.focus_handle(),
        });
        cx.notify();
    }

    fn remove_argument(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.edit.as_ref().is_some_and(Edit::edits_command) || self.is_composing(cx) {
            return;
        }
        if let Some(next) =
            remove_argument_row(&mut self.args, |argument| argument.field.entity_id() == id)
        {
            match next {
                Some(index) => self.args[index].field.read(cx).focus(window),
                None => self.add_argument_focus.focus(window),
            }
            cx.notify();
        }
    }

    fn move_argument(
        &mut self,
        id: EntityId,
        direction: ArgumentDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open
            || !self.edit.as_ref().is_some_and(Edit::edits_command)
            || self.writing
            || self.is_composing(cx)
        {
            return;
        }
        let Some(next) = move_argument_row(
            &mut self.args,
            |argument| argument.field.entity_id() == id,
            direction,
        ) else {
            return;
        };
        let argument = &self.args[next];
        if direction.neighbor(next, self.args.len()).is_some() {
            let focus = match direction {
                ArgumentDirection::Up => &argument.up_focus,
                ArgumentDirection::Down => &argument.down_focus,
            };
            focus.focus(window);
        } else {
            // The action no longer renders at the edge. Return focus to the
            // moved field rather than leave focus on a disappearing control.
            argument.field.read(cx).focus(window);
        }
        cx.notify();
    }

    fn create_payload(&self, cx: &App) -> Result<Value, &'static str> {
        let rows = self.rows.as_ref().ok_or("Reload the saved drafts first.")?;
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
                    .map(|argument| argument.field.read(cx).draft())
                    .collect(),
            )),
        ) {
            return Err(draft
                .error
                .unwrap_or("Enter valid disabled ACP draft settings."));
        }
        draft.save_payload()
    }

    fn replacement_command(&self, target: &Target, cx: &App) -> Result<LocalCommand, &'static str> {
        let command = validate_command(
            trim_acp_display_name(self.command.read(cx).draft()),
            self.args
                .iter()
                .map(|argument| argument.field.read(cx).draft())
                .collect(),
        )?;
        Session::validate_project_draft_replacement(
            &target.id,
            &target.revision,
            &command.executable,
            &command.arguments,
        )?;
        Ok(command)
    }

    fn edit_review(
        &mut self,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if generation != self.generation || self.writing || self.is_composing(cx) {
            return false;
        }
        let Some(edit) = self.edit.as_ref().and_then(Edit::review_back) else {
            return false;
        };
        self.generation = self.generation.wrapping_add(1);
        self.edit = Some(edit);
        self.create_attempted = false;
        self.error = None;
        self.command.read(cx).focus(window);
        cx.notify();
        true
    }

    fn write_payload(&self, cx: &App) -> Result<Write, &'static str> {
        let Some(rows) = &self.rows else {
            return Err("Reload the saved drafts first.");
        };
        match &self.edit {
            // The review and the write share the exact validated payload; the
            // hidden editor cannot silently change the command being saved.
            Some(Edit::ReviewCreate(payload)) => Ok(Write::Create(payload.as_ref().clone())),
            Some(Edit::ReviewReplace(target, command)) if target.still_exists(rows) => {
                Ok(Write::Replace(
                    target.clone(),
                    command.executable.clone(),
                    command.arguments.clone(),
                ))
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
        if expected.edits_command() {
            let review = match expected {
                Edit::Create => self
                    .create_payload(cx)
                    .map(|value| Edit::ReviewCreate(Rc::new(value))),
                Edit::Replace(target) => {
                    if !self
                        .rows
                        .as_ref()
                        .is_some_and(|rows| target.still_exists(rows))
                    {
                        self.error =
                            Some("This draft changed. Reload the saved list before continuing.");
                        cx.notify();
                        return;
                    }
                    self.replacement_command(target, cx)
                        .map(|command| Edit::ReviewReplace(target.clone(), Rc::new(command)))
                }
                _ => unreachable!(),
            };
            match review {
                Ok(review) => {
                    self.edit = Some(review);
                    self.generation = self.generation.wrapping_add(1);
                    self.error = None;
                    // An extra Enter does not immediately save a reviewed command.
                    self.edit_review_focus.focus(window);
                }
                Err(error) => {
                    self.create_attempted = true;
                    match create_error_field(error) {
                        Some(CreateField::Executable) => self.command.read(cx).focus(window),
                        Some(CreateField::InstanceId) => self.identity.read(cx).focus(window),
                        None => {}
                    }
                }
            }
            cx.notify();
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
                Write::Replace(target, executable, arguments) => session
                    .project_acp_draft_replace_command(
                        &target.id,
                        &target.revision,
                        &executable,
                        &arguments,
                    ),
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
            Edit::Create | Edit::Replace(_) => {
                let create = *edit == Edit::Create;
                let error = (self.create_attempted && !self.is_composing(cx))
                    .then(|| match edit {
                        Edit::Replace(target) => self.replacement_command(target, cx).err(),
                        _ => self.create_payload(cx).err(),
                    })
                    .flatten();
                let inline_error = |target| {
                    error
                        .filter(|error| create_error_field(error) == Some(target))
                        .map(|error| field_error(error, palette))
                };
                form = form
                    .child(if let Edit::Replace(target) = edit {
                        format!("Replace command for {}", target.id)
                    } else {
                        "New disabled local ACP draft".to_owned()
                    })
                    .children((!create).then(|| div().text_xs().child(
                        "The saved executable and arguments are not shown. Enter a complete replacement. This draft stays disabled.",
                    )))
                    .child(
                        field(
                            "draft-executable-field",
                            "Executable (required)",
                            &self.command,
                        )
                        .children(inline_error(CreateField::Executable)),
                    )
                    .children(create.then(|| {
                        field(
                            "draft-identity-field",
                            "Instance ID (required)",
                            &self.identity,
                        )
                        .children(inline_error(CreateField::InstanceId))
                    }))
                    .children(
                        error
                            .filter(|error| create_error_field(error).is_none())
                            .map(|error| field_error(error, palette)),
                    )
                    .children(create.then(|| field(
                        "draft-name-field",
                        "Display name (optional)",
                        &self.label,
                    )))
                    .children(create.then(|| field(
                        "draft-color-field",
                        "Accent color (optional)",
                        &self.color,
                    )))
                    .children(self.args.iter().enumerate().map(|(index, argument)| {
                        let id = argument.field.entity_id();
                        div()
                            .id(("project-draft-argument-row", id))
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap_1()
                            .child(
                                field(
                                    "project-draft-argument",
                                    format!("Argument {}", index + 1),
                                    &argument.field,
                                )
                                .flex_1()
                                .min_w_0(),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .children((index > 0).then(|| {
                                        control(
                                            palette,
                                            "project-draft-argument-up",
                                            format!("Move argument {} up", index + 1),
                                            &argument.up_focus,
                                            window,
                                            cx,
                                            move |view, window, cx| {
                                                view.move_argument(
                                                    id,
                                                    ArgumentDirection::Up,
                                                    window,
                                                    cx,
                                                )
                                            },
                                        )
                                    }))
                                    .children((index + 1 < self.args.len()).then(|| {
                                        control(
                                            palette,
                                            "project-draft-argument-down",
                                            format!("Move argument {} down", index + 1),
                                            &argument.down_focus,
                                            window,
                                            cx,
                                            move |view, window, cx| {
                                                view.move_argument(
                                                    id,
                                                    ArgumentDirection::Down,
                                                    window,
                                                    cx,
                                                )
                                            },
                                        )
                                    }))
                                    .child(control(
                                        palette,
                                        "project-draft-argument-remove",
                                        format!("Remove argument {}", index + 1),
                                        &argument.remove_focus,
                                        window,
                                        cx,
                                        move |view, window, cx| {
                                            view.remove_argument(id, window, cx)
                                        },
                                    )),
                            )
                    }))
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
                    .child(div().text_xs().child(
                        "Arguments are saved separately in order. No shell parsing or execution.",
                    ));
                if create {
                    "Review draft"
                } else {
                    "Review replacement"
                }
            }
            Edit::ReviewReplace(target, command) => {
                form = form
                    .child(format!("Review replacement for {}", target.id))
                    .child(div().text_xs().child(
                        "Saving replaces only the executable and arguments. It does not launch a provider.",
                    ))
                    .children(command_review_rows(command).into_iter().map(|(name, value)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(palette.muted)).child(name))
                            .child(div().text_sm().child(value))
                    }));
                "Replace saved command"
            }
            Edit::ReviewCreate(payload) => {
                form = form
                    .child("Review disabled local ACP draft")
                    .child(div().text_xs().child(
                        "Check each argument below. Saving stores configuration only; it will not run this command.",
                    ))
                    .children(review_rows(payload).into_iter().map(|(name, value)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(palette.muted)).child(name))
                            .child(div().text_sm().child(value))
                    }));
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
                .children(edit.review_back().is_some().then(|| {
                    control(
                        palette,
                        "project-draft-edit-review",
                        "Back to edit",
                        &self.edit_review_focus,
                        window,
                        cx,
                        move |view, window, cx| {
                            view.edit_review(generation, window, cx);
                        },
                    )
                }))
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

// Make empty arguments and surrounding spaces visible without assembling
// a shell command. Every row renders the JSON string from the saved payload.
fn review_rows(payload: &Value) -> Vec<(String, String)> {
    let selection = &payload["selection"];
    let label = payload["label"].as_str().unwrap_or_default();
    let mut rows = vec![
        (
            "Instance ID".into(),
            payload["instanceIdOverride"]
                .as_str()
                .unwrap_or_default()
                .into(),
        ),
        (
            "Display name".into(),
            if label.is_empty() {
                "(default)".into()
            } else {
                label.into()
            },
        ),
        (
            "Accent color".into(),
            payload["accentColor"]
                .as_str()
                .unwrap_or("(default)")
                .into(),
        ),
        ("Executable".into(), selection["commandPath"].to_string()),
    ];
    let arguments = selection["commandArgs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if arguments.is_empty() {
        rows.push(("Arguments".into(), "None".into()));
    } else {
        rows.extend(
            arguments
                .iter()
                .enumerate()
                .map(|(index, value)| (format!("Argument {}", index + 1), value.to_string())),
        );
    }
    rows
}

fn command_review_rows(command: &LocalCommand) -> Vec<(String, String)> {
    let mut rows = vec![(
        "Executable".into(),
        serde_json::json!(command.executable).to_string(),
    )];
    if command.arguments.is_empty() {
        rows.push(("Arguments".into(), "None".into()));
    } else {
        rows.extend(command.arguments.iter().enumerate().map(|(index, arg)| {
            (
                format!("Argument {}", index + 1),
                serde_json::json!(arg).to_string(),
            )
        }));
    }
    rows
}

fn observe_create_field(field: &Entity<Composer>, cx: &mut Context<View>) {
    cx.observe(field, |view, _, cx| {
        if view.create_attempted && view.edit.as_ref().is_some_and(Edit::edits_command) {
            cx.notify();
        }
    })
    .detach();
}

fn field_error(error: &'static str, palette: Palette) -> Div {
    div().text_xs().text_color(rgb(palette.error)).child(error)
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
    label: impl Into<gpui::SharedString>,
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
        .child(label.into())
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
                let replace = target.clone();
                let details_target = target.clone();
                let details = self.details.as_ref().filter(|details| {
                    controls_enabled
                        && details.target == target
                        && row.is_disabled()
                        && row.source == AcpDraftSource::Local
                });
                let details_open = details.is_some();
                let [details_focus, rename_focus, replace_focus, remove_focus] =
                    &self.row_focus[&row.instance_id];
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
                            .flex_wrap()
                            .gap_2()
                            .child(control(
                                palette,
                                "project-draft-details",
                                if details_open {
                                    "Hide details"
                                } else {
                                    "Details"
                                },
                                details_focus,
                                window,
                                cx,
                                move |view, _, cx| view.toggle_details(details_target.clone(), cx),
                            ))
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
                                "project-draft-replace",
                                "Replace command",
                                replace_focus,
                                window,
                                cx,
                                move |view, window, cx| {
                                    view.begin(Edit::Replace(replace.clone()), window, cx)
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
                    .children(details.map(|details| {
                        let (status, is_error) = details.status();
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_2()
                            .rounded_md()
                            .bg(rgb(palette.canvas))
                            .child(div().text_sm().child("Saved local ACP settings"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(if is_error {
                                        palette.error
                                    } else {
                                        palette.foreground
                                    }))
                                    .child(status),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .child("Installation and sign-in: Not checked"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .child("Chat: This draft cannot be selected for a run"),
                            )
                            .child(div().text_xs().text_color(rgb(palette.muted)).child(
                                "The saved executable and arguments aren’t shown or run here.",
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
                    && (view.edit_review(view.generation, window, cx)
                        || view.cancel(window, cx)
                        || view.dismiss_details(window, cx)
                        || view.dismiss(cx))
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
                    .children(self.can_begin_local_draft().then(|| control(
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
    fn details_require_the_exact_disabled_local_revision() {
        let old = draft("existing", "old", false);
        let target = Target::of(&old);
        let newer = draft("existing", "new", false);
        assert_eq!(target.metadata(&[old.clone()]), Some(&old));
        assert_eq!(target.metadata(&[newer]), None);
        assert_eq!(target.metadata(&[draft("existing", "old", true)]), None);
        let mut registry = old;
        registry.source = AcpDraftSource::Registry;
        assert_eq!(target.metadata(&[registry]), None);
        assert_eq!(target.metadata(&[]), None);
    }

    #[test]
    fn detail_status_refuses_sibling_revision_old_generation_and_duplicate() {
        let selected = Target::of(&draft("selected", "revision-one", false));
        let sibling = Target::of(&draft("sibling", "revision-one", false));
        let replace = Target::of(&draft("selected", "revision-two", false));
        let mut details = DraftDetails::new(selected.clone(), 14);
        assert!(!details.resolve(&sibling, 14, Ok(ProjectDraftAvailability::Disabled)));
        assert!(!details.resolve(&replace, 14, Ok(ProjectDraftAvailability::Disabled)));
        assert!(!details.resolve(&selected, 13, Ok(ProjectDraftAvailability::Disabled)));
        assert_eq!(details.availability, DetailAvailability::Loading);
        assert!(details.resolve(&selected, 14, Ok(ProjectDraftAvailability::Stale)));
        assert!(!details.resolve(&selected, 14, Ok(ProjectDraftAvailability::Disabled)));
        assert_eq!(details.availability, DetailAvailability::Stale);
        assert!(details.status().0.contains("Reload"));
        assert_eq!(details.target, selected);
    }

    #[test]
    fn detail_status_never_claims_launch_readiness() {
        let exact = Target::of(&draft("exact", "current", false));
        for (result, status, shows_warning) in [
            (
                Ok(ProjectDraftAvailability::Disabled),
                DetailAvailability::Disabled,
                false,
            ),
            (
                Ok(ProjectDraftAvailability::Missing),
                DetailAvailability::Missing,
                true,
            ),
            (
                Ok(ProjectDraftAvailability::Stale),
                DetailAvailability::Stale,
                true,
            ),
            (
                Err("Unexpected backend detail"),
                DetailAvailability::Failed,
                true,
            ),
        ] {
            let mut details = DraftDetails::new(exact.clone(), 1);
            assert!(details.resolve(&exact, 1, result));
            assert_eq!(details.availability, status);
            let (label, actual_warning) = details.status();
            assert_eq!(actual_warning, shows_warning);
            assert!(!label.contains("Ready"));
            assert!(!label.contains("Unexpected backend detail"));
        }
    }

    #[test]
    fn project_provider_replacement_reviews_exact_literals_and_retains_target_on_back() {
        let target = Target {
            id: "existing".into(),
            revision: "fixed revision".into(),
        };
        let command = LocalCommand {
            executable: "/not run/./agent".into(),
            arguments: vec!["".into(), "  keep spaces  ".into(), "$literal".into()],
        };
        assert_eq!(
            command_review_rows(&command),
            [
                ("Executable".into(), r#""/not run/./agent""#.into()),
                ("Argument 1".into(), r#""""#.into()),
                ("Argument 2".into(), r#""  keep spaces  ""#.into()),
                ("Argument 3".into(), r#""$literal""#.into()),
            ]
        );
        let review = Edit::ReviewReplace(target.clone(), Rc::new(command));
        assert!(!review.edits_command());
        assert_eq!(review.review_back(), Some(Edit::Replace(target)));
    }

    #[test]
    fn project_provider_review_shows_the_exact_executable_and_each_literal_argument() {
        let payload = json!({
            "selection": {
                "source": "local",
                "commandPath": "path with spaces",
                "commandArgs": ["", "  quoted \"literal\"  ", "--option", "✓"],
            },
            "instanceIdOverride": "fixture",
            "label": "",
        });
        let values = review_rows(&payload);
        let displayed = |key: &str| {
            values
                .iter()
                .find(|(name, _)| name == key)
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(displayed("Instance ID"), "fixture");
        assert_eq!(displayed("Display name"), "(default)");
        assert_eq!(displayed("Accent color"), "(default)");
        assert_eq!(
            serde_json::from_str::<Value>(&displayed("Executable")).unwrap(),
            payload["selection"]["commandPath"]
        );
        for (index, arg) in payload["selection"]["commandArgs"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            assert_eq!(
                serde_json::from_str::<Value>(&displayed(&format!("Argument {}", index + 1)))
                    .unwrap(),
                *arg
            );
        }
        let mut no_args = payload;
        no_args["accentColor"] = json!("#AaBbCc");
        no_args["selection"]["commandArgs"] = json!([]);
        let rows = review_rows(&no_args);
        assert_eq!(rows[2], ("Accent color".into(), "#AaBbCc".into()));
        assert_eq!(rows.last().unwrap(), &("Arguments".into(), "None".into()));
    }

    #[test]
    fn project_provider_create_error_focus_matches_shared_validator() {
        let check = |id: &str, command: &str, args: Vec<&str>| {
            let mut draft = Draft::from_local();
            if draft.review("", id, ["taken"].into_iter(), "", Some((command, args))) {
                return None;
            }
            Some(create_error_field(draft.error.unwrap()))
        };
        for invalid_id in ["", "bad id", "taken", &"a".repeat(65)] {
            assert_eq!(
                check(invalid_id, "local-agent", vec![]),
                Some(Some(CreateField::InstanceId))
            );
        }
        for invalid_command in ["   ", &"a".repeat(513)] {
            assert_eq!(
                check("custom", invalid_command, vec![]),
                Some(Some(CreateField::Executable))
            );
        }
        assert_eq!(check("custom", "local-agent", vec!["bad\narg"]), Some(None));
        assert_eq!(check("custom", "local-agent", vec!["", "--literal"]), None);
    }

    #[test]
    fn project_provider_argument_removal_preserves_order_and_focus() {
        let mut arguments = vec![(1, "--profile"), (2, "unused"), (3, ""), (4, "✓")];
        assert_eq!(
            remove_argument_row(&mut arguments, |row| row.0 == 2),
            Some(Some(1))
        );
        assert_eq!(arguments, [(1, "--profile"), (3, ""), (4, "✓")]);
        // A stale handler for the removed field cannot remove its replacement.
        assert_eq!(remove_argument_row(&mut arguments, |row| row.0 == 2), None);
        assert_eq!(
            remove_argument_row(&mut arguments, |row| row.0 == 4),
            Some(Some(1))
        );
        assert_eq!(
            remove_argument_row(&mut arguments, |row| row.0 == 1),
            Some(Some(0))
        );
        assert_eq!(arguments, [(3, "")]);
        assert_eq!(
            remove_argument_row(&mut arguments, |row| row.0 == 3),
            Some(None)
        );
    }

    #[test]
    fn project_provider_moves_literal_arguments_by_identity_until_either_edge() {
        use ArgumentDirection::{Down, Up};
        let mut rows = [
            (1, "--flag"),
            (2, "café with space"),
            (3, ""),
            (4, "--flag"),
        ];
        assert_eq!(move_argument_row(&mut rows, |row| row.0 == 3, Up), Some(1));
        assert_eq!(move_argument_row(&mut rows, |row| row.0 == 3, Up), Some(0));
        assert_eq!(move_argument_row(&mut rows, |row| row.0 == 3, Up), None);
        assert_eq!(
            rows,
            [
                (3, ""),
                (1, "--flag"),
                (2, "café with space"),
                (4, "--flag")
            ]
        );
        assert_eq!(
            move_argument_row(&mut rows, |row| row.0 == 1, Down),
            Some(2)
        );
        assert_eq!(
            move_argument_row(&mut rows, |row| row.0 == 1, Down),
            Some(3)
        );
        assert_eq!(move_argument_row(&mut rows, |row| row.0 == 1, Down), None);
        assert_eq!(move_argument_row(&mut rows, |row| row.0 == 9, Up), None);
        assert_eq!(
            rows,
            [
                (3, ""),
                (2, "café with space"),
                (4, "--flag"),
                (1, "--flag")
            ]
        );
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
