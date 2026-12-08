//! Native workspace-free catalog of app-owned project and thread metadata.
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    App, Application, Bounds, Context, Div, Entity, FocusHandle, KeyDownEvent, ScrollHandle,
    SharedString, Stateful, Task, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    rgba, size,
};
use uuid::Uuid;

use crate::{
    appearance::{self, Appearance, Palette},
    composer::{self, Composer, HistoryRequested, SendRequested, SendShortcut},
    project_chat_data::{
        self, ChatPage, ChatRequest, ChatTurn, PermissionDecision, PermissionPrompt,
        ProjectAcpMode, ProjectAcpModel, ProjectAcpProfile, RunPhase, RunSnapshot,
    },
    project_data::{self, Command, Snapshot},
    project_picker::{self, Mode as PickerMode, Presentation, ResultRow, Target},
    thread::{
        ComposerPreferences, LocalWorkspace, Session, TranscriptSearchRole,
        project_pin_data::{ProjectPinCommand, ProjectPinSnapshot},
    },
    thread_find,
    transcript_actions::CopyFeedback,
};

#[path = "project_bound_composer.rs"]
mod project_bound_composer;
use crate::bound_acp_project_attempt::BoundAttemptPhase;
pub(crate) use project_bound_composer::BoundComposerHandoff;
use project_bound_composer::BoundOp;

#[path = "project_catalog_groups.rs"]
mod project_catalog_groups;
#[path = "project_jump_hints.rs"]
mod project_jump_hints;

#[path = "project_sidebar_scope.rs"]
mod project_sidebar_scope;
use project_sidebar_scope::ProjectScope;

#[path = "project_thread_pins_ui.rs"]
mod project_thread_pins_ui;
#[path = "sidebar_width_pref.rs"]
mod sidebar_width_pref;

fn picker_highlight(title: String, query: &str, color: u32) -> gpui::StyledText {
    let matches = project_catalog_groups::match_ranges(&title, query);
    let text = gpui::StyledText::new(title);
    if matches.is_empty() {
        text
    } else {
        text.with_highlights(matches.into_iter().map(|range| {
            (
                range,
                gpui::HighlightStyle {
                    color: Some(rgb(color).into()),
                    font_weight: Some(gpui::FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )
        }))
    }
}

fn find_message(source: &str, matches: Vec<thread_find::SourceMatch>, palette: Palette) -> Div {
    if matches.is_empty() {
        return div().child(source.to_owned());
    }
    div().child(
        gpui::StyledText::new(source.to_owned()).with_highlights(matches.into_iter().map(
            |found| {
                (
                    found.range,
                    gpui::HighlightStyle {
                        color: Some(
                            rgb(if found.active {
                                palette.action_foreground
                            } else {
                                palette.foreground
                            })
                            .into(),
                        ),
                        background_color: Some(if found.active {
                            rgb(palette.action).into()
                        } else {
                            rgba(palette.selection_rgba).into()
                        }),
                        ..Default::default()
                    },
                )
            },
        )),
    )
}

#[path = "project_draft_ui.rs"]
mod project_draft_ui;
#[path = "project_files.rs"]
mod project_files;
#[path = "project_git_view.rs"]
mod project_git_view;
#[path = "project_navigation_history.rs"]
mod project_navigation_history;
use project_navigation_history::{Direction as HistoryDirection, Entry as HistoryEntry, History};
#[path = "project_plan_ui.rs"]
mod project_plan_ui;
#[path = "project_providers.rs"]
mod project_providers;
#[path = "project_reuse_prompt.rs"]
mod project_reuse_prompt;
#[path = "project_transcript_search_ui.rs"]
mod project_transcript_search_ui;

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
enum Selection {
    Project(String),
    Thread(String),
}

fn history_entry(snapshot: &Snapshot, selection: &Selection) -> Option<HistoryEntry> {
    match selection {
        Selection::Project(id) => snapshot
            .projects
            .iter()
            .any(|project| &project.id == id)
            .then(|| HistoryEntry::Project(id.clone())),
        Selection::Thread(id) => {
            let thread = snapshot.threads.iter().find(|thread| &thread.id == id)?;
            Some(HistoryEntry::Thread {
                project: thread.project_id.clone(),
                id: id.clone(),
            })
        }
    }
}

fn history_selection(snapshot: &Snapshot, entry: &HistoryEntry) -> Option<Selection> {
    match entry {
        HistoryEntry::Project(id) => snapshot
            .projects
            .iter()
            .any(|project| &project.id == id)
            .then(|| Selection::Project(id.clone())),
        HistoryEntry::Thread { project, id } => snapshot
            .threads
            .iter()
            .any(|thread| &thread.id == id && &thread.project_id == project)
            .then(|| Selection::Thread(id.clone())),
    }
}

/// Exercise the same identity mapping and history cursor used by the native
/// sidebar, without opening a GPUI window or constructing a chat session.
pub(crate) fn check_persisted_navigation(
    snapshot: &Snapshot,
    project: &str,
    first: &str,
    second: &str,
    foreign: &str,
) -> Result<(), &'static str> {
    const ERROR: &str = "The ordinary native catalog could not navigate the reopened threads.";
    let target = |id: &str| HistoryEntry::Thread {
        project: project.into(),
        id: id.into(),
    };
    let mut history = History::default();
    let mut selection = Selection::Project(project.into());
    if history_entry(snapshot, &selection) != Some(HistoryEntry::Project(project.into())) {
        return Err(ERROR);
    }
    for id in [first, second, first] {
        let entry = target(id);
        let next = history_selection(snapshot, &entry).ok_or(ERROR)?;
        if history_entry(snapshot, &next).as_ref() != Some(&entry) {
            return Err(ERROR);
        }
        history.visit(history_entry(snapshot, &selection), entry);
        selection = next;
    }
    if history_selection(snapshot, &target(foreign)).is_some()
        || history_entry(snapshot, &selection).as_ref() != Some(&target(first))
    {
        return Err(ERROR);
    }
    for (direction, id) in [
        (HistoryDirection::Back, second),
        (HistoryDirection::Forward, first),
    ] {
        let (position, entry) = history
            .target(direction, |entry| {
                history_selection(snapshot, entry).is_some_and(|next| next != selection)
            })
            .ok_or(ERROR)?;
        if *entry != target(id) {
            return Err(ERROR);
        }
        let entry = entry.clone();
        selection = history_selection(snapshot, &entry).ok_or(ERROR)?;
        history.confirm(position, &entry);
    }
    if history_entry(snapshot, &selection) != Some(target(first)) {
        return Err(ERROR);
    }
    Ok(())
}

fn thread_menu_key(key: &str, shift: bool, modifiers: u8, held: bool) -> bool {
    !held
        && ((key == "f10" && shift && modifiers == 1)
            || (matches!(key, "menu" | "contextmenu") && modifiers == 0))
}

fn thread_menu_clipboard_id<'a>(snapshot: &'a Snapshot, target: &HistoryEntry) -> Option<&'a str> {
    let HistoryEntry::Thread { id, .. } = target else {
        return None;
    };
    history_selection(snapshot, target)?;
    snapshot.clipboard_thread_id(id)
}

fn selected_thread_clipboard_id<'a>(
    snapshot: &'a Snapshot,
    selection: &Selection,
) -> Option<&'a str> {
    let Selection::Thread(id) = selection else {
        return None;
    };
    snapshot.clipboard_thread_id(id)
}

enum EditKind {
    CreateProject,
    CreateThread(String),
    Rename(Selection),
}

fn picker_thread_edit(snapshot: &Snapshot, target: &Target) -> Option<EditKind> {
    let Target::Project(project) = target else {
        return None;
    };
    snapshot
        .projects
        .iter()
        .any(|row| &row.id == project)
        .then(|| EditKind::CreateThread(project.clone()))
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

const MAX_SHOWN_TURNS: usize = 128;
const RUN_POLL_INTERVAL: Duration = Duration::from_millis(160);
const RUN_POLL_LIMIT: Duration = Duration::from_secs(8);
const PERMISSION_RUN_POLL_LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Eq, PartialEq)]
struct RunKey {
    thread_id: String,
    command_id: String,
    epoch: u64,
    attempt: u64,
}

impl RunKey {
    fn for_chat(chat: &ProjectChat, attempt: u64) -> Option<Self> {
        Some(Self {
            thread_id: chat.thread_id.clone()?,
            command_id: chat.pending.as_ref()?.command_id.clone(),
            epoch: chat.epoch,
            attempt,
        })
    }

    fn matches(&self, chat: &ProjectChat) -> bool {
        self.epoch == chat.epoch
            && self.attempt == chat.run_attempt
            && chat.thread_id.as_deref() == Some(self.thread_id.as_str())
            && chat
                .pending
                .as_ref()
                .is_some_and(|pending| pending.command_id == self.command_id)
    }

    fn status_check(chat: &ProjectChat) -> Option<Self> {
        if !chat.initialized || chat.loading || chat.writing || chat.stop_pending {
            return None;
        }
        Self::for_chat(chat, chat.run_attempt)
    }
}

fn phase_rank(phase: RunPhase) -> u8 {
    match phase {
        RunPhase::Running => 0,
        RunPhase::Stopping => 1,
        RunPhase::Committing => 2,
        RunPhase::Completed | RunPhase::Stopped | RunPhase::Failed => 3,
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AcpChoice {
    profile: ProjectAcpProfile,
    model: ProjectAcpModel,
    mode: ProjectAcpMode,
}

impl AcpChoice {
    fn request(self, command_id: String, text: String) -> ChatRequest {
        ChatRequest {
            command_id,
            text,
            profile: self.profile,
            model: self.model,
            mode: self.mode,
        }
    }

    fn allows_permission_demo(self) -> bool {
        self.profile == ProjectAcpProfile::CurrentNew && self.mode == ProjectAcpMode::Selected
    }

    fn label(self) -> String {
        let mut label = format!(
            "{} · {}",
            profile_label(self.profile),
            model_label(self.model)
        );
        if self.mode == ProjectAcpMode::Standard {
            label.push_str(" · Standard mode");
        }
        label
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ChoiceRead {
    #[default]
    Idle,
    Loading(u64),
    Ready,
    Failed(&'static str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ChoiceWrite {
    generation: u64,
    choice: AcpChoice,
}

#[derive(Default)]
struct ChoicePersistence {
    generation: u64,
    read: ChoiceRead,
    active: Option<ChoiceWrite>,
    queued: Option<AcpChoice>,
    error: Option<&'static str>,
}

impl ChoicePersistence {
    fn advance(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn begin_read(&mut self) -> Option<u64> {
        if !matches!(self.read, ChoiceRead::Idle | ChoiceRead::Failed(_)) {
            return None;
        }
        let generation = self.advance();
        self.read = ChoiceRead::Loading(generation);
        Some(generation)
    }

    fn finish_read(
        &mut self,
        generation: u64,
        reply: Result<AcpChoice, &'static str>,
    ) -> Option<AcpChoice> {
        if self.read != ChoiceRead::Loading(generation) || self.generation != generation {
            return None;
        }
        self.read = match reply {
            Ok(_) => ChoiceRead::Ready,
            Err(error) => ChoiceRead::Failed(error),
        };
        reply.ok()
    }

    fn invalidate(&mut self) {
        self.advance();
        self.read = ChoiceRead::Idle;
        self.active = None;
        self.queued = None;
        self.error = None;
    }

    fn begin_write(&mut self, choice: AcpChoice) -> Option<ChoiceWrite> {
        if self.read != ChoiceRead::Ready {
            return None;
        }
        self.error = None;
        if let Some(active) = self.active {
            self.queued = (active.choice != choice).then_some(choice);
            return None;
        }
        let key = ChoiceWrite {
            generation: self.advance(),
            choice,
        };
        self.active = Some(key);
        Some(key)
    }

    fn finish_write(
        &mut self,
        key: ChoiceWrite,
        result: Result<(), &'static str>,
    ) -> Option<ChoiceWrite> {
        if self.active != Some(key) {
            return None;
        }
        self.active = None;
        if let Some(next) = self.queued.take() {
            self.begin_write(next)
        } else {
            self.error = result.err();
            None
        }
    }
}

#[derive(Clone)]
struct ChoiceThread {
    id: String,
    epoch: u64,
}

fn profile_focus_index(profile: ProjectAcpProfile) -> usize {
    match profile {
        ProjectAcpProfile::CurrentNew => 0,
        ProjectAcpProfile::LegacyLoad => 1,
        ProjectAcpProfile::CurrentResume => 2,
    }
}

fn profile_label(profile: ProjectAcpProfile) -> &'static str {
    match profile {
        ProjectAcpProfile::CurrentNew => "Current New",
        ProjectAcpProfile::LegacyLoad => "Legacy Load",
        ProjectAcpProfile::CurrentResume => "Current Resume",
    }
}

fn model_label(model: ProjectAcpModel) -> &'static str {
    match model {
        ProjectAcpModel::Alternate => "Alternate",
        ProjectAcpModel::Baseline => "Baseline",
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum MessageRole {
    User,
    Assistant,
}

impl MessageRole {
    fn key(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    fn copy_label(self) -> &'static str {
        match self {
            Self::User => "Copy message",
            Self::Assistant => "Copy reply",
        }
    }

    fn body(self, turn: &ChatTurn) -> &str {
        match self {
            Self::User => &turn.text,
            Self::Assistant => &turn.reply,
        }
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct MessageKey {
    ordinal: u64,
    command_id: String,
    role: MessageRole,
}

impl MessageKey {
    fn new(turn: &ChatTurn, role: MessageRole) -> Self {
        Self {
            ordinal: turn.ordinal,
            command_id: turn.command_id.clone(),
            role,
        }
    }

    fn feedback_id(&self, thread_id: &str) -> String {
        format!(
            "project-copy:{thread_id}:{}:{}:{}",
            self.ordinal,
            self.command_id,
            self.role.key()
        )
    }

    fn row_index(&self, turns: &[ChatTurn]) -> Option<usize> {
        turns
            .iter()
            .position(|turn| turn.ordinal == self.ordinal && turn.command_id == self.command_id)
            .map(|index| index * 2 + usize::from(self.role == MessageRole::Assistant))
    }

    fn copy_source<'a>(&self, turns: &'a [ChatTurn]) -> Option<&'a str> {
        turns
            .iter()
            .find(|turn| turn.ordinal == self.ordinal && turn.command_id == self.command_id)
            .and_then(|turn| CopyFeedback::payload(self.role.body(turn)))
    }
}

fn loaded_find_rows<'a>(thread_id: &str, turns: &'a [ChatTurn]) -> Vec<(String, &'a str)> {
    turns
        .iter()
        .flat_map(|turn| {
            [MessageRole::User, MessageRole::Assistant].map(|role| {
                (
                    MessageKey::new(turn, role).feedback_id(thread_id),
                    role.body(turn),
                )
            })
        })
        .collect()
}

#[derive(Default)]
struct ProjectFind {
    open: bool,
    matcher: thread_find::State,
    return_focus: Option<FocusHandle>,
}

fn project_go_to_file_chord(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.key == "p"
        && event.keystroke.modifiers.secondary()
        && event.keystroke.modifiers.number_of_modifiers() == 1
}

fn project_find_chord(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.key == "f"
        && event.keystroke.modifiers.secondary()
        && event.keystroke.modifiers.number_of_modifiers() == 1
}

/// A fixture run may show a single challenge. Treat a submitted decision as
/// consumed even if its HTTP response was lost; a stale poll cannot re-arm it.
#[derive(Default)]
struct PendingPermission {
    observed: Option<String>,
    active: Option<String>,
    closed: bool,
}

impl PendingPermission {
    fn observe(&mut self, prompt: Option<&PermissionPrompt>) {
        if self.closed {
            return;
        }
        match prompt {
            Some(prompt)
                if self
                    .observed
                    .as_ref()
                    .is_none_or(|prior| prior == &prompt.challenge) =>
            {
                self.observed = Some(prompt.challenge.clone());
                self.active = Some(prompt.challenge.clone());
            }
            Some(_) => self.close(),
            None if self.observed.is_some() => self.close(),
            None => {}
        }
    }

    fn consume(&mut self, challenge: &str) -> bool {
        if self.active.as_deref() != Some(challenge) || self.closed {
            return false;
        }
        self.close();
        true
    }

    fn close(&mut self) {
        self.active = None;
        self.closed = true;
    }
}

struct SavedMessageTarget {
    project_id: String,
    thread_id: String,
    archived: bool,
    epoch: u64,
    message: MessageKey,
    shown: bool,
}

impl SavedMessageTarget {
    fn matches_visit(&self, epoch: u64, thread: Option<&project_data::Thread>) -> bool {
        self.epoch == epoch
            && thread.is_some_and(|thread| {
                thread.id == self.thread_id
                    && thread.project_id == self.project_id
                    && thread.archived_sequence.is_some() == self.archived
            })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PreviewKind {
    #[default]
    Standard,
    Permission,
    Plan,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlanObservation {
    Ignore,
    Observe,
    Retire,
}

#[derive(Default)]
struct ProjectChat {
    thread_id: Option<String>,
    choice: AcpChoice,
    preference: ChoicePersistence,
    options_open: bool,
    saved_draft: project_draft_ui::State,
    prompt_history: project_reuse_prompt::PromptHistory,
    epoch: u64,
    turns: Vec<ChatTurn>,
    before: Option<u64>,
    saved_message_target: Option<SavedMessageTarget>,
    initialized: bool,
    loading: bool,
    writing: bool,
    pending: Option<ChatRequest>,
    preview_kind: PreviewKind,
    permission: PendingPermission,
    plan: project_plan_ui::State,
    run_attempt: u64,
    phase: Option<RunPhase>,
    provider_acknowledged: bool,
    partial: String,
    stop_pending: bool,
    run_notice: Option<&'static str>,
    history_error: Option<&'static str>,
    send_error: Option<&'static str>,
}

impl ProjectChat {
    fn complete_saved_turns(&self) -> Option<&[ChatTurn]> {
        (self.initialized
            && !self.loading
            && !self.writing
            && !self.stop_pending
            && self.pending.is_none()
            && self.history_error.is_none()
            && self.before.is_none()
            && !matches!(
                self.phase,
                Some(RunPhase::Running | RunPhase::Stopping | RunPhase::Committing)
            )
            && !self.turns.is_empty()
            && self.turns.len() <= MAX_SHOWN_TURNS
            && self
                .turns
                .iter()
                .enumerate()
                .all(|(index, turn)| turn.ordinal == (index + 1) as u64))
        .then_some(self.turns.as_slice())
    }

    fn suppress_running_snapshot(&self, observed: RunPhase) -> bool {
        observed == RunPhase::Running
            && (self.stop_pending || self.phase.is_some_and(|phase| phase != RunPhase::Running))
    }

    fn plan_observation(&self, observed: RunPhase) -> PlanObservation {
        if self.suppress_running_snapshot(observed) {
            PlanObservation::Ignore
        } else if self.preview_kind == PreviewKind::Plan
            && self.writing
            && observed == RunPhase::Running
        {
            PlanObservation::Observe
        } else {
            PlanObservation::Retire
        }
    }

    fn visible_partial(&self) -> Option<&str> {
        (self.writing
            && self.pending.is_some()
            && !self.stop_pending
            && matches!(self.phase, Some(RunPhase::Running | RunPhase::Committing))
            && !self.partial.is_empty())
        .then_some(self.partial.as_str())
    }

    fn visible_provider_acknowledgement(&self) -> bool {
        self.writing
            && self.pending.is_some()
            && !self.stop_pending
            && self.phase == Some(RunPhase::Running)
            && self.provider_acknowledged
    }

    fn observe_provisional_snapshot(
        &mut self,
        phase: RunPhase,
        text: &str,
        provider_acknowledged: bool,
    ) {
        if self.suppress_running_snapshot(phase)
            || self
                .phase
                .is_some_and(|prior| phase_rank(phase) < phase_rank(prior))
        {
            return;
        }
        self.phase = Some(phase);
        self.provider_acknowledged = phase == RunPhase::Running && provider_acknowledged;
        if phase == RunPhase::Stopping {
            self.partial.clear();
        } else if !self.stop_pending
            && text.len() > self.partial.len()
            && text.starts_with(&self.partial)
        {
            self.partial.clear();
            self.partial.push_str(text);
        }
    }

    fn finish_failed_stop(&mut self, error: &'static str) -> bool {
        if !self.writing || !self.stop_pending || self.phase != Some(RunPhase::Running) {
            return false;
        }
        self.stop_pending = false;
        self.send_error = Some(error);
        true
    }

    /// Apply the result of a fresh, read-only history check. The optional
    /// result says whether the editor should clear the exact submitted text.
    fn reconcile_saved_reply(
        &mut self,
        request: &ChatRequest,
        confirmed: bool,
        composer: &str,
    ) -> Option<bool> {
        if self.writing || self.pending.as_ref() != Some(request) {
            return None;
        }
        if !confirmed {
            self.run_notice = Some("No matching reply in recent history. Nothing was resent.");
            return None;
        }
        self.pending = None;
        self.plan.close();
        self.permission.close();
        self.send_error = None;
        self.phase = Some(RunPhase::Completed);
        self.provider_acknowledged = false;
        self.partial.clear();
        self.stop_pending = false;
        self.run_notice = Some("Found the saved reply. Nothing was resent.");
        Some(composer == request.text)
    }

    fn install_page(
        &mut self,
        page: ChatPage,
        requested_before: Option<u64>,
    ) -> Result<(), &'static str> {
        if let Some(cursor) = requested_before {
            if self.before != Some(cursor) {
                return Err(
                    "The older history request no longer matches the displayed transcript.",
                );
            }
            page.check_prepend(cursor, &self.turns)?;
            self.turns.splice(..0, page.turns);
        } else if let Some(prefix) = retained_history_prefix(&self.turns, &page.turns) {
            self.turns.truncate(prefix);
            self.turns.extend(page.turns);
            self.initialized = true;
            // The retained prefix keeps the cursor the server issued for it.
            return Ok(());
        } else {
            self.turns = page.turns;
        }
        self.before = page.before;
        self.initialized = true;
        Ok(())
    }
}

// Export only committed user/assistant text, not connection IDs, drafts, live
// provider output, permissions, or the metadata of a different thread.
fn saved_conversation_text(title: &str, turns: &[ChatTurn]) -> String {
    let mut text = String::from(title);
    for turn in turns {
        text.push_str("\n\nUser:\n");
        text.push_str(&turn.text);
        text.push_str("\n\nAssistant:\n");
        text.push_str(&turn.reply);
    }
    text
}

/// Keep loaded older messages when a fresh latest page confirms the exact
/// overlapping transcript. A gap or changed reply replaces from the server
/// instead of joining across unrelated snapshots.
fn retained_history_prefix(loaded: &[ChatTurn], latest: &[ChatTurn]) -> Option<usize> {
    let first = latest.first()?.ordinal;
    let split = loaded
        .binary_search_by_key(&first, |turn| turn.ordinal)
        .ok()?;
    let overlap = &loaded[split..];
    if split == 0
        || latest.get(..overlap.len())? != overlap
        || split.checked_add(latest.len())? > MAX_SHOWN_TURNS
    {
        return None;
    }
    let new_ids: BTreeSet<&str> = latest.iter().map(|turn| turn.command_id.as_str()).collect();
    loaded[..split]
        .iter()
        .all(|turn| !new_ids.contains(turn.command_id.as_str()))
        .then_some(split)
}

#[derive(Default)]
struct CatalogPicker {
    open: bool,
    mode: PickerMode,
    include_archived: bool,
    explicit_target: Option<Target>,
    last_query: String,
    presented: Option<Rc<Presentation>>,
    return_focus: Option<FocusHandle>,
    scroll: ScrollHandle,
}

fn picker_step(position: usize, count: usize, up: bool) -> usize {
    if count == 0 {
        0
    } else {
        let current = position.min(count - 1);
        if up {
            (current + count - 1) % count
        } else {
            (current + 1) % count
        }
    }
}

fn picker_chord(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.key == "k"
        && event.keystroke.modifiers.secondary()
        && event.keystroke.modifiers.number_of_modifiers() == 1
}

fn picker_find_chord(event: &KeyDownEvent, composing: bool, find_available: bool) -> bool {
    !composing && find_available && project_find_chord(event)
}

#[derive(Default)]
struct SidebarRoute {
    picker: bool,
    files: bool,
    find: bool,
    composing: bool,
}

impl SidebarRoute {
    fn allowed(&self) -> bool {
        !(self.picker || self.files || self.find || self.composing)
    }
}

fn exact_project_pins(catalog: &Snapshot, pins: &ProjectPinSnapshot) -> bool {
    pins.sequence == catalog.sequence
        && pins.pins.iter().all(|pin| {
            catalog
                .projects
                .iter()
                .any(|project| project.id == pin.project_id)
        })
}

enum CatalogRow<'a> {
    Project(&'a project_data::Project),
    Heading(&'static str),
    ProjectPreview(&'a str, usize, bool),
    /// The boolean marks a dormant pin shown in the archived section.
    Thread(&'a project_data::Thread, bool),
}

// Same initial active-thread count as FOLDER_PREVIEW_COUNT in the original sidebar.
const CATALOG_PROJECT_PREVIEW: usize = 6;

fn filter_scope_headers(rows: &mut Vec<CatalogRow<'_>>, scope: &ProjectScope) {
    // Nonmatching groups have already omitted their children. The builder
    // always emits project headers, even for collapsed groups.
    rows.retain(|row| match row {
        CatalogRow::Project(project) => scope.contains(&project.id),
        _ => true,
    });
}

fn catalog_rows<'a>(
    snapshot: &'a Snapshot,
    expanded: impl Fn(&str) -> bool,
    project_pin_rank: impl Fn(&str) -> Option<usize>,
    pinned_groups: impl Fn(&str) -> project_thread_pins_ui::PinnedGroups<'a>,
    preview: impl Fn(&str) -> Option<bool>,
    selected_thread: Option<&str>,
) -> Vec<CatalogRow<'a>> {
    let mut rows = Vec::with_capacity(snapshot.projects.len() + snapshot.threads.len());
    let mut projects = snapshot.projects.iter().collect::<Vec<_>>();
    projects.sort_by_key(|project| project_pin_rank(&project.id).unwrap_or(usize::MAX));
    for project in projects {
        rows.push(CatalogRow::Project(project));
        if !expanded(&project.id) {
            continue;
        }
        let pinned = pinned_groups(&project.id);
        if !pinned.active.is_empty() {
            rows.push(CatalogRow::Heading("Pinned threads"));
            rows.extend(
                pinned
                    .active
                    .iter()
                    .map(|thread| CatalogRow::Thread(thread, false)),
            );
        }
        let mut archived = Vec::new();
        let show_all = preview(&project.id);
        let mut regular_count = 0;
        let mut hidden_count = 0;
        for thread in snapshot
            .threads
            .iter()
            .filter(|thread| thread.project_id == project.id)
        {
            if thread.archived_sequence.is_some() {
                archived.push(thread);
            } else if !pinned.active.iter().any(|item| item.id == thread.id) {
                let beyond_preview = regular_count >= CATALOG_PROJECT_PREVIEW
                    && selected_thread != Some(thread.id.as_str());
                if beyond_preview {
                    hidden_count += 1;
                }
                if show_all != Some(false) || !beyond_preview {
                    rows.push(CatalogRow::Thread(thread, false));
                }
                regular_count += 1;
            }
        }
        if let Some(show_all) = show_all
            && hidden_count > 0
        {
            rows.push(CatalogRow::ProjectPreview(
                &project.id,
                hidden_count,
                show_all,
            ));
        }
        if !archived.is_empty() {
            archived.sort_by_key(|thread| std::cmp::Reverse(thread.archived_sequence));
            rows.push(CatalogRow::Heading("Archived threads"));
            rows.extend(archived.into_iter().map(|thread| {
                let dormant_pin = pinned.archived.iter().any(|item| item.id == thread.id);
                CatalogRow::Thread(thread, dormant_pin)
            }));
        }
    }
    rows
}

fn catalog_thread_reveal_index(
    rows: &[CatalogRow<'_>],
    project: &str,
    thread: &str,
) -> Option<usize> {
    rows.iter().position(|row| {
        matches!(row, CatalogRow::Thread(item, _) if item.project_id == project && item.id == thread)
    })
}

fn active_catalog_threads<'a, 'rows>(
    rows: &'rows [CatalogRow<'a>],
) -> impl DoubleEndedIterator<Item = (usize, &'a project_data::Thread)> + 'rows {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| match row {
            CatalogRow::Thread(thread, _) if thread.archived_sequence.is_none() => {
                Some((index, *thread))
            }
            _ => None,
        })
}

fn numbered_catalog_threads(rows: &[CatalogRow<'_>]) -> BTreeMap<String, usize> {
    active_catalog_threads(rows)
        .take(9)
        .enumerate()
        .map(|(offset, (_, row))| (row.id.clone(), offset + 1))
        .collect()
}

fn adjacent_catalog_thread<'a>(
    rows: &[CatalogRow<'a>],
    current: Option<&str>,
    previous: bool,
) -> Option<(usize, &'a project_data::Thread)> {
    let mut ordered = active_catalog_threads(rows);
    if previous {
        if let Some(key) = current {
            ordered.rfind(|(_, thread)| thread.id == key)?;
        }
        ordered.next_back()
    } else {
        if let Some(key) = current {
            ordered.find(|(_, thread)| thread.id == key)?;
        }
        ordered.next()
    }
}

fn thread_step_chord(event: &KeyDownEvent) -> Option<bool> {
    let modifiers = &event.keystroke.modifiers;
    if event.is_held
        || !modifiers.secondary()
        || !modifiers.shift
        || modifiers.number_of_modifiers() != 2
    {
        return None;
    }
    match event.keystroke.key.as_str() {
        "[" | "{" => Some(true),
        "]" | "}" => Some(false),
        _ => None,
    }
}

fn thread_jump_chord(event: &KeyDownEvent) -> Option<usize> {
    let modifiers = &event.keystroke.modifiers;
    if event.is_held || !modifiers.secondary() || modifiers.number_of_modifiers() != 1 {
        return None;
    }
    match event.keystroke.key.as_bytes() {
        [key @ b'1'..=b'9'] => Some(usize::from(*key - b'1')),
        _ => None,
    }
}

fn project_sidebar_chord(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.key == "b"
        && event.keystroke.modifiers.secondary()
        && event.keystroke.modifiers.number_of_modifiers() == 1
}

#[derive(Debug, PartialEq, Eq)]
enum SidebarFocusTransition {
    Keep,
    ToToggle,
    ToSelection,
}

fn sidebar_focus_transition(
    was_visible: bool,
    sidebar_focused: bool,
    toggle_focused: bool,
) -> SidebarFocusTransition {
    match (was_visible, sidebar_focused, toggle_focused) {
        (true, true, _) => SidebarFocusTransition::ToToggle,
        (false, _, true) => SidebarFocusTransition::ToSelection,
        _ => SidebarFocusTransition::Keep,
    }
}

/// At most one write is in flight. While it runs, only the newest explicit
/// chooser selection is relevant; palette or OS-theme changes never enter here.
#[derive(Default)]
struct AppearanceSave {
    active: Option<Appearance>,
    queued: Option<Appearance>,
    failed: Option<Appearance>,
}

impl AppearanceSave {
    fn choose(&mut self, choice: Appearance) -> Option<Appearance> {
        self.failed = None;
        if let Some(active) = self.active {
            self.queued = (active != choice).then_some(choice);
            None
        } else {
            self.active = Some(choice);
            Some(choice)
        }
    }

    fn done(&mut self, choice: Appearance, saved: bool) -> Option<Appearance> {
        if self.active != Some(choice) {
            return None;
        }
        self.active = self.queued.take();
        self.failed = if self.active.is_none() && !saved {
            Some(choice)
        } else {
            None
        };
        self.active
    }
}

struct ProjectView {
    bound_handoff: Option<BoundComposerHandoff>,
    session: Session,
    approved_files: Option<Entity<project_files::View>>,
    approved_files_project: Option<String>,
    files_open: bool,
    files_focus: FocusHandle,
    providers: Option<Entity<project_providers::View>>,
    providers_open: bool,
    providers_focus: FocusHandle,
    transcript_search: Option<Entity<project_transcript_search_ui::View>>,
    transcript_search_open: bool,
    transcript_search_focus: FocusHandle,
    copied_workspace: Option<Entity<crate::copied_project_workspace::CopiedWorkspace>>,
    copied_workspace_open: bool,
    copied_workspace_open_focus: FocusHandle,
    copied_workspace_close_focus: FocusHandle,
    git_index_enabled: bool,
    git_index: project_git_view::View,
    git_head_enabled: bool,
    git_head: project_git_view::HeadView,
    git_head_focus: FocusHandle,
    git_open_focus: FocusHandle,
    git_close_focus: FocusHandle,
    git_refresh_focus: FocusHandle,
    git_filter: Entity<Composer>,
    git_filter_clear_focus: FocusHandle,
    snapshot: Option<Snapshot>,
    min_sequence: u64,
    selection: Option<Selection>,
    navigation_history: History,
    history_back_focus: FocusHandle,
    history_forward_focus: FocusHandle,
    row_focus: BTreeMap<Selection, FocusHandle>,
    thread_menu: Option<HistoryEntry>,
    thread_menu_focus: FocusHandle,
    project_disclosure_focus: BTreeMap<String, FocusHandle>,
    project_preview_focus: BTreeMap<String, FocusHandle>,
    jump_hint_hold: project_jump_hints::Hold,
    jump_hint_task: Option<Task<()>>,
    project_scope: ProjectScope,
    project_scope_open: bool,
    project_scope_trigger: FocusHandle,
    project_scope_all: FocusHandle,
    project_scope_rows: BTreeMap<String, FocusHandle>,
    collapsed_projects: BTreeSet<String>,
    full_project_previews: BTreeSet<String>,
    sidebar_visible: bool,
    sidebar_width: f32,
    sidebar_width_pref: Option<sidebar_width_pref::Preference>,
    sidebar_resize_dirty: bool,
    sidebar_resize_focus: FocusHandle,
    sidebar_resize_epoch: u64,
    sidebar_focus: FocusHandle,
    sidebar_toggle_focus: FocusHandle,
    sidebar_scroll: ScrollHandle,
    edit: Option<Edit>,
    // Retain the exact command and candidate ID after an unconfirmed request.
    pending: Option<(Command, Selection)>,
    input: Entity<Composer>,
    chat_input: Entity<Composer>,
    find_input: Entity<Composer>,
    chat_find: ProjectFind,
    chat_scroll: ScrollHandle,
    find_open_focus: FocusHandle,
    find_controls: [FocusHandle; 3],
    picker_input: Entity<Composer>,
    picker: CatalogPicker,
    picker_open_focus: FocusHandle,
    picker_filter_focus: FocusHandle,
    picker_mode_focus: FocusHandle,
    picker_close_focus: FocusHandle,
    chat: ProjectChat,
    chat_drafts: BTreeMap<String, String>,
    generated_settled_commands: BTreeMap<String, BTreeSet<String>>,
    wire_preview: WirePreview,
    chat_preference_retry_focus: FocusHandle,
    chat_options_focus: FocusHandle,
    chat_saved_draft_focus: [FocusHandle; 6],
    chat_send_focus: FocusHandle,
    chat_send_shortcut_focus: [FocusHandle; 3],
    chat_history_focus: FocusHandle,
    chat_end_focus: FocusHandle,
    chat_reload_focus: FocusHandle,
    chat_check_status_focus: FocusHandle,
    chat_stop_focus: FocusHandle,
    chat_plan_focus: FocusHandle,
    chat_demo_focus: FocusHandle,
    chat_plan_demo_focus: FocusHandle,
    chat_permission_focus: [FocusHandle; 2],
    chat_profile_focus: [FocusHandle; 3],
    chat_model_focus: [FocusHandle; 2],
    chat_mode_focus: [FocusHandle; 2],
    chat_poll: Option<Task<()>>,
    chat_copy_focus: BTreeMap<MessageKey, FocusHandle>,
    chat_copy_conversation_focus: FocusHandle,
    chat_copy_feedback: CopyFeedback,
    chat_copy_task: Option<Task<()>>,
    busy: bool,
    stale: bool,
    error: Option<&'static str>,
    reload_focus: FocusHandle,
    new_project_focus: FocusHandle,
    new_thread_focus: FocusHandle,
    rename_focus: FocusHandle,
    archive_focus: FocusHandle,
    thread_pins: project_thread_pins_ui::ThreadPinsView,
    thread_pin_focus: FocusHandle,
    thread_pin_move_focus: [FocusHandle; 2],
    thread_pin_reload_focus: FocusHandle,
    project_pins: Option<ProjectPinSnapshot>,
    project_pin_generation: u64,
    project_pin_error: Option<&'static str>,
    project_pin_focus: FocusHandle,
    catalog_id_focus: FocusHandle,
    copied_project_id: Option<String>,
    save_focus: FocusHandle,
    cancel_focus: FocusHandle,
    appearance_focus: [FocusHandle; 3],
    appearance_retry_focus: FocusHandle,
    appearance_save: AppearanceSave,
}

impl ProjectView {
    fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        refresh_pins: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let bound_thread = self
            .bound_handoff
            .as_ref()
            .map(|handoff| {
                handoff
                    .catalog_thread(&snapshot)
                    .ok_or("The bound catalog did not identify the approved project and thread.")
            })
            .transpose()?;
        if snapshot.sequence < self.min_sequence {
            return Err("The catalog response was older than the last confirmed change.");
        }
        self.min_sequence = snapshot.sequence;
        self.project_scope_open = false;
        self.project_scope
            .retain(|id| snapshot.projects.iter().any(|project| project.id == id));
        let mut old_scope_rows = std::mem::take(&mut self.project_scope_rows);
        self.project_scope_rows = snapshot
            .projects
            .iter()
            .map(|project| {
                let focus = old_scope_rows
                    .remove(&project.id)
                    .unwrap_or_else(|| cx.focus_handle());
                (project.id.clone(), focus)
            })
            .collect();
        self.thread_menu = None;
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
        self.collapsed_projects
            .retain(|id| snapshot.projects.iter().any(|project| &project.id == id));
        self.full_project_previews
            .retain(|id| snapshot.projects.iter().any(|project| &project.id == id));
        let mut old_disclosures = std::mem::take(&mut self.project_disclosure_focus);
        self.project_disclosure_focus = snapshot
            .projects
            .iter()
            .map(|project| {
                let focus = old_disclosures
                    .remove(&project.id)
                    .unwrap_or_else(|| cx.focus_handle());
                (project.id.clone(), focus)
            })
            .collect();
        let mut old_previews = std::mem::take(&mut self.project_preview_focus);
        self.project_preview_focus = snapshot
            .projects
            .iter()
            .map(|project| {
                let focus = old_previews
                    .remove(&project.id)
                    .unwrap_or_else(|| cx.focus_handle());
                (project.id.clone(), focus)
            })
            .collect();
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
        if self.selection.is_none()
            && let Some(thread) = bound_thread
        {
            self.selection = Some(Selection::Thread(thread));
        }
        self.thread_pins.catalog_changed(snapshot.sequence);
        self.snapshot = Some(snapshot);
        self.stale = false;
        if self.git_index.target().is_some() && self.git_index.target() != self.selected_project() {
            self.git_index.close();
            self.git_head.close();
            self.clear_git_filter(cx);
        }
        self.sync_chat(cx);
        if self.bound_handoff.is_none() {
            if refresh_pins {
                self.read_thread_pins(cx);
            }
            self.read_project_pins(cx);
        }
        Ok(())
    }

    fn project_pins_allowed(&self) -> bool {
        self.bound_handoff.is_none() && self.session.can_edit_project_pins()
    }

    fn project_pin_rank(&self, project: &str) -> Option<usize> {
        (self.project_pins_allowed() && !self.stale).then_some(())?;
        let catalog = self.snapshot.as_ref()?;
        let pins = self
            .project_pins
            .as_ref()
            .filter(|pins| pins.sequence == catalog.sequence)?;
        pins.pins.iter().position(|pin| pin.project_id == project)
    }

    fn selected_project_pin(&self) -> Option<(String, bool)> {
        if !self.project_pins_allowed()
            || !self.can_edit()
            || self.picker.open
            || self.files_open
            || self.providers_open
            || self.git_index.target().is_some()
        {
            return None;
        }
        let Selection::Project(id) = self.selection.as_ref()? else {
            return None;
        };
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.projects.iter().any(|project| project.id == *id) {
            return None;
        }
        let pins = self
            .project_pins
            .as_ref()
            .filter(|pins| pins.sequence == snapshot.sequence)?;
        Some((
            id.clone(),
            !pins.pins.iter().any(|pin| pin.project_id == *id),
        ))
    }

    fn read_project_pins(&mut self, cx: &mut Context<Self>) {
        self.project_pin_generation = self.project_pin_generation.wrapping_add(1);
        self.project_pin_error = None;
        if !self.project_pins_allowed() || self.stale {
            self.project_pins = None;
            return;
        }
        let Some(sequence) = self.snapshot.as_ref().map(|snapshot| snapshot.sequence) else {
            self.project_pins = None;
            return;
        };
        let generation = self.project_pin_generation;
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.project_pins() });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.project_pin_generation != generation || view.stale {
                    return;
                }
                match (view.snapshot.as_ref(), result) {
                    (Some(catalog), Ok(pins))
                        if catalog.sequence == sequence && exact_project_pins(catalog, &pins) =>
                    {
                        view.project_pins = Some(pins);
                    }
                    _ => {
                        view.project_pins = None;
                        view.project_pin_error =
                            Some("Project pins could not be confirmed. Reload the catalog.");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn change_project_pin(
        &mut self,
        project: &str,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .selected_project_pin()
            .is_some_and(|(id, desired)| id == project && desired == pinned)
            || self.input.read(cx).is_composing()
            || self.chat_input.read(cx).is_composing()
        {
            return;
        }
        self.busy = true;
        self.error = None;
        self.project_pin_generation = self.project_pin_generation.wrapping_add(1);
        self.focus_catalog_selection(&self.reload_focus, window);
        let command = ProjectPinCommand::Update {
            command_id: new_id(),
            project_id: project.to_owned(),
            pinned,
        };
        let session = self.session.clone();
        let request = cx.background_executor().spawn(async move {
            let receipt = session.dispatch_project_pin(&command);
            (receipt, session.project_snapshot())
        });
        cx.spawn(async move |view, cx| {
            let (receipt, catalog) = request.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                let confirmed = receipt.is_ok_and(|receipt| {
                    let advanced = receipt.sequence > view.min_sequence;
                    view.min_sequence = view.min_sequence.max(receipt.sequence);
                    advanced
                });
                let result = catalog.and_then(|snapshot| {
                    view.apply_snapshot(snapshot, true, cx)?;
                    if !confirmed {
                        view.error =
                            Some("Project pin change could not be confirmed. No retry was sent.");
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    view.stale = true;
                    view.project_pins = None;
                    view.error = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn read_thread_pins(&mut self, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some() || self.stale || !self.session.can_edit_projects() {
            return;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        let Some(read) = self.thread_pins.begin_read(snapshot.sequence) else {
            return;
        };
        let session = self.session.clone();
        let task = cx
            .background_executor()
            .spawn(async move { session.project_thread_pins() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(snapshot) = view.snapshot.as_ref()
                    && !view.stale
                    && view.thread_pins.finish_read(&read, snapshot, result)
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn change_thread_pin(
        &mut self,
        expected: &project_thread_pins_ui::PinAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit()
            || self.picker.open
            || self
                .selected_thread()
                .is_none_or(|thread| thread.id != expected.thread_id)
            || self.chat_input.read(cx).is_composing()
            || self.input.read(cx).is_composing()
        {
            return;
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        let Some(mutation) = self
            .thread_pins
            .begin_mutation(snapshot, expected, new_id())
        else {
            return;
        };
        self.busy = true;
        self.error = None;
        // The pin toggle disappears while reading/reconciling. Keep focus on
        // the exact selected row instead of stranding it on a hidden button.
        if let Some(focus) = self
            .row_focus
            .get(&Selection::Thread(expected.thread_id.clone()))
        {
            focus.focus(window);
        }
        let session = self.session.clone();
        let command = mutation.command();
        let result = cx.background_executor().spawn(async move {
            let receipt = session.dispatch_thread_pin(&command);
            let catalog = session.project_snapshot();
            let pins = session.project_thread_pins();
            (receipt, catalog, pins)
        });
        cx.spawn(async move |view, cx| {
            let (receipt, catalog, pins) = result.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                match catalog {
                    Ok(snapshot) if snapshot.sequence >= view.min_sequence => {
                        if view
                            .thread_pins
                            .finish_mutation(&mutation, &snapshot, receipt, pins)
                        {
                            view.error = view.apply_snapshot(snapshot, false, cx).err();
                        }
                    }
                    _ => {
                        view.thread_pins.clear();
                        view.stale = true;
                        view.chat.saved_message_target = None;
                        view.error =
                            Some("The pin change could not be confirmed. Reload the catalog.");
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self
            .bound_handoff
            .as_ref()
            .is_some_and(BoundComposerHandoff::busy)
            || self.busy
            || self.transcript_search_open
            || self.edit.is_some()
            || self.pending.is_some()
            || self.chat.writing
            || self.chat.saved_draft.writing()
            || self.chat.preference.active.is_some()
            || self.chat.pending.is_some()
        {
            return;
        }
        self.busy = true;
        self.error = None;
        let request = if let Some(handoff) = &self.bound_handoff {
            let (client, project, thread) = handoff.catalog_request();
            cx.background_executor()
                .spawn(async move { client.catalog(&project, &thread) })
        } else {
            let session = self.session.clone();
            cx.background_executor()
                .spawn(async move { session.project_snapshot() })
        };
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                view.busy = false;
                view.error = result
                    .and_then(|snapshot| view.apply_snapshot(snapshot, true, cx))
                    .err();
                if view.error.is_some() {
                    view.stale = true;
                    view.chat.saved_message_target = None;
                    view.sync_bound_selection();
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn can_edit(&self) -> bool {
        self.bound_handoff.is_none()
            && self.snapshot.is_some()
            && self.session.can_edit_projects()
            && !self.busy
            && !self.transcript_search_open
            && !self.stale
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.writing()
            && self.chat.preference.active.is_none()
            && self.chat.pending.is_none()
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

    fn copyable_project_id(&self) -> Option<&str> {
        let Some(Selection::Project(id)) = self.selection.as_ref() else {
            return None;
        };
        let project = self
            .snapshot
            .as_ref()?
            .projects
            .iter()
            .find(|row| row.id == *id)?;
        (!self.stale && !self.busy && self.edit.is_none() && self.pending.is_none())
            .then_some(project.id.as_str())
    }

    fn copy_project_id(&mut self, expected_id: &str, cx: &mut Context<Self>) {
        if self.copyable_project_id() != Some(expected_id) {
            return;
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(expected_id.to_owned()));
        self.copied_project_id = Some(expected_id.to_owned());
        cx.notify();
    }

    fn copyable_thread_id(&self) -> Option<&str> {
        if self.stale || self.busy || self.edit.is_some() || self.pending.is_some() {
            return None;
        }
        selected_thread_clipboard_id(self.snapshot.as_ref()?, self.selection.as_ref()?)
    }

    fn copy_thread_id(&self, expected_id: &str, cx: &mut Context<Self>) {
        // A delayed press must not copy the ID of whichever row is now selected.
        if self.copyable_thread_id() == Some(expected_id) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(expected_id.to_owned()));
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
        self.chat.saved_message_target = None;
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
        if self.bound_handoff.is_some()
            || self.busy
            || self.pending.is_some()
            || !self.session.can_edit_projects()
        {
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
        if self.bound_handoff.is_some() || self.busy || !self.session.can_edit_projects() {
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
                        let previous_history = view.current_history_entry();
                        view.min_sequence = view.min_sequence.max(receipt.sequence);
                        view.pending = None;
                        view.edit = None;
                        view.selection = Some(selection);
                        view.input
                            .update(cx, |input, cx| input.set_pending(false, true, cx));
                        view.error = snapshot
                            .and_then(|snapshot| view.apply_snapshot(snapshot, true, cx))
                            .err();
                        if view.error.is_some() {
                            view.stale = true;
                            view.chat.saved_message_target = None;
                        } else {
                            view.record_history_visit(previous_history);
                        }
                        view.reveal_and_scroll_selected_project();
                        view.focus_catalog_selection(&view.reload_focus, window);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn sync_chat(&mut self, cx: &mut Context<Self>) {
        let bound = self.sync_bound_selection();
        let next = (bound || (self.bound_handoff.is_none() && self.session.can_chat_projects()))
            .then(|| self.selected_thread().map(|thread| thread.id.clone()))
            .flatten();
        if next == self.chat.thread_id {
            if bound {
                return;
            }
            if self.chat.thread_id.is_some() {
                if self.current_saved_message_target().is_none() {
                    self.chat.saved_message_target = None;
                }
                if self
                    .selected_thread()
                    .is_some_and(|thread| thread.archived_sequence.is_some())
                {
                    self.chat.preference.invalidate();
                    self.chat.prompt_history = project_reuse_prompt::PromptHistory::default();
                    self.chat.options_open = false;
                    self.chat.saved_draft.close();
                } else if self.chat.preference.read == ChoiceRead::Idle {
                    self.load_chat_preferences(cx);
                }
            }
            return;
        }
        if let Some(previous) = self.chat.thread_id.take() {
            let draft = self.chat_input.read(cx).draft();
            if draft.is_empty() {
                self.chat_drafts.remove(&previous);
            } else {
                self.chat_drafts.insert(previous, draft.to_owned());
            }
        }
        let draft = next
            .as_ref()
            .and_then(|id| self.chat_drafts.get(id))
            .cloned()
            .unwrap_or_default();
        let epoch = self.chat.epoch.wrapping_add(1);
        let history_epoch = next.as_ref().map(|_| epoch);
        self.chat_input.update(cx, |input, cx| {
            input.set_pending(false, false, cx);
            input.set_draft(&draft, cx);
            input.set_prompt_history_epoch(history_epoch);
        });
        self.chat_poll = None;
        self.chat_copy_task = None;
        self.chat_copy_feedback = CopyFeedback::default();
        self.chat_copy_focus.clear();
        self.chat_find = ProjectFind::default();
        self.chat_scroll = ScrollHandle::new();
        self.find_input
            .update(cx, |input, cx| input.set_draft("", cx));
        self.chat = ProjectChat {
            thread_id: next,
            epoch,
            ..ProjectChat::default()
        };
        if bound {
            self.chat.initialized = true;
        } else {
            self.load_chat(false, cx);
            self.load_chat_preferences(cx);
        }
    }

    fn preference_thread(&self) -> Option<ChoiceThread> {
        let id = self.chat.thread_id.as_ref()?;
        self.selected_thread()
            .filter(|thread| thread.id == *id && thread.archived_sequence.is_none())
            .map(|_| ChoiceThread {
                id: id.clone(),
                epoch: self.chat.epoch,
            })
    }

    fn matches_preference_thread(&self, key: &ChoiceThread) -> bool {
        !self.chat.writing
            && self.chat.pending.is_none()
            && self.chat.epoch == key.epoch
            && self.chat.thread_id.as_deref() == Some(key.id.as_str())
            && self
                .selected_thread()
                .is_some_and(|thread| thread.id == key.id && thread.archived_sequence.is_none())
    }

    fn load_chat_preferences(&mut self, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some() {
            return;
        }
        let Some(key) = self.preference_thread() else {
            return;
        };
        if !self.matches_preference_thread(&key) {
            return;
        }
        let Some(generation) = self.chat.preference.begin_read() else {
            return;
        };
        let id = key.id.clone();
        let session = self.session.clone();
        let task = cx.background_executor().spawn(async move {
            session
                .project_composer_preferences(&id)
                .map(|value| AcpChoice {
                    profile: value.profile,
                    model: value.model,
                    mode: value.mode,
                })
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if !view.matches_preference_thread(&key) {
                    return;
                }
                if let Some(choice) = view.chat.preference.finish_read(generation, result) {
                    view.chat.choice = choice;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_chat_preference(&mut self, epoch: u64, choice: AcpChoice, cx: &mut Context<Self>) {
        if self.chat.epoch != epoch || !self.can_configure_chat(cx) {
            return;
        }
        let Some(thread) = self.preference_thread() else {
            return;
        };
        self.chat.choice = choice;
        if let Some(write) = self.chat.preference.begin_write(choice) {
            self.persist_chat_preference(thread, write, cx);
        }
        cx.notify();
    }

    fn persist_chat_preference(
        &mut self,
        thread: ChoiceThread,
        request: ChoiceWrite,
        cx: &mut Context<Self>,
    ) {
        let id = thread.id.clone();
        let session = self.session.clone();
        let task = cx.background_executor().spawn(async move {
            session.save_project_composer_preferences(
                &id,
                ComposerPreferences {
                    profile: request.choice.profile,
                    model: request.choice.model,
                    mode: request.choice.mode,
                },
            )
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if !view.matches_preference_thread(&thread) {
                    return;
                }
                if let Some(next) = view.chat.preference.finish_write(request, result) {
                    view.persist_chat_preference(thread, next, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_chat(&mut self, older: bool, cx: &mut Context<Self>) {
        self.load_chat_with_reconciliation(older, None, cx);
    }

    fn load_chat_with_reconciliation(
        &mut self,
        older: bool,
        pending: Option<ChatRequest>,
        cx: &mut Context<Self>,
    ) {
        if self.bound_handoff.is_some() {
            return;
        }
        if self.chat.loading
            || self.chat.writing
            || self.chat.pending.as_ref() != pending.as_ref()
            || (older && pending.is_some())
        {
            return;
        }
        let Some(thread_id) = self.chat.thread_id.clone() else {
            return;
        };
        let before = if older {
            let Some(cursor) = self.chat.before else {
                return;
            };
            if self.chat.turns.len() >= MAX_SHOWN_TURNS {
                return;
            }
            Some(cursor)
        } else {
            None
        };
        self.chat.loading = true;
        self.chat.history_error = None;
        let epoch = self.chat.epoch;
        let attempt = self.chat.run_attempt;
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.project_chat_history(&thread_id, before) });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if view.chat.epoch != epoch {
                    return;
                }
                view.chat.loading = false;
                if view.chat.pending.as_ref() != pending.as_ref()
                    || view.chat.run_attempt != attempt
                {
                    cx.notify();
                    return;
                }
                let follow_end = follow_refreshed_chat(
                    older,
                    view.chat_find.open,
                    view.chat.turns.is_empty(),
                    f32::from(view.chat_scroll.offset().y),
                    f32::from(view.chat_scroll.max_offset().height),
                );
                let installed = result.and_then(|page| {
                    // This proof must come from the new response, not a row
                    // retained earlier in the UI.
                    let confirmed = pending.as_ref().is_some_and(|request| {
                        project_chat_data::completion_in_loaded_history(&page.turns, request)
                    });
                    view.chat.install_page(page, before)?;
                    Ok(confirmed)
                });
                view.chat.history_error = installed.as_ref().err().copied();
                if let Ok(confirmed) = installed {
                    if let Some(request) = pending.as_ref() {
                        let composer = view.chat_input.read(cx).draft();
                        if let Some(clear) = view
                            .chat
                            .reconcile_saved_reply(request, confirmed, composer)
                        {
                            view.chat_poll = None;
                            view.chat_input.update(cx, |input, cx| {
                                input.set_pending(false, clear, cx);
                            });
                        }
                    }
                    view.sync_chat_copy_focus(cx);
                    if view.chat_find.open {
                        view.refresh_chat_find(cx);
                    } else if !view.try_reveal_saved_message()
                        && follow_end
                        && !view.chat.turns.is_empty()
                    {
                        view.chat_scroll.scroll_to_bottom();
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn current_saved_message_target(&self) -> Option<&SavedMessageTarget> {
        self.chat.saved_message_target.as_ref().filter(|target| {
            !self.stale
                && self.chat.thread_id.as_deref() == Some(target.thread_id.as_str())
                && target.matches_visit(self.chat.epoch, self.selected_thread())
        })
    }

    fn try_reveal_saved_message(&mut self) -> bool {
        let Some(target) = self.current_saved_message_target() else {
            self.chat.saved_message_target = None;
            return false;
        };
        if target.shown {
            return false;
        }
        if let Some(index) = target.message.row_index(&self.chat.turns) {
            self.chat_scroll.scroll_to_top_of_item(index);
            if let Some(target) = &mut self.chat.saved_message_target {
                target.shown = true;
            }
            return true;
        }
        false
    }

    /// History and locally observed Stops can overlap. Count exact command
    /// IDs, not transcript rows plus status notifications.
    fn generated_thread_exhausted(&self) -> bool {
        if !self.session.is_generated_project_composer() {
            return false;
        }
        let settled = self
            .chat
            .thread_id
            .as_ref()
            .and_then(|thread| self.generated_settled_commands.get(thread));
        self.chat
            .turns
            .iter()
            .map(|turn| turn.command_id.as_str())
            .chain(settled.into_iter().flatten().map(String::as_str))
            .collect::<BTreeSet<_>>()
            .len()
            >= self.wire_preview.command_capacity()
    }

    fn remember_generated_settlement(&mut self, key: &RunKey) {
        if self.session.is_generated_project_composer() {
            let commands = self
                .generated_settled_commands
                .entry(key.thread_id.clone())
                .or_default();
            if commands.len() < 2 {
                commands.insert(key.command_id.clone());
            }
        }
    }

    fn recall_chat_prompt(
        &mut self,
        request: &HistoryRequested,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if request.epoch != self.chat.epoch
            || self.files_open
            || self.providers_open
            || self.git_index.target().is_some()
            || self.transcript_search_open
            || self.picker.open
            || self.busy
            || self.stale
            || self.edit.is_some()
            || self.pending.is_some()
            || self.chat_find.open
            || self.chat.options_open
            || self.chat.saved_draft.open
            || !self.chat.initialized
            || self.chat.loading
            || self.chat.writing
            || self.chat.pending.is_some()
            || self.generated_thread_exhausted()
        {
            return;
        }
        let Some(key) = self.preference_thread() else {
            return;
        };
        let input = self.chat_input.read(cx);
        if !input.matches_prompt_history(request, window) {
            return;
        }
        let direction = if request.older {
            project_reuse_prompt::Direction::Older
        } else {
            project_reuse_prompt::Direction::Newer
        };
        if let Some(text) = self.chat.prompt_history.step(
            &key.id,
            key.epoch,
            &self.chat.turns,
            input.draft(),
            direction,
        ) {
            // Recall is only a local text edit. The regular Send action is
            // still required; the committed source turn is never changed.
            self.chat_input
                .update(cx, |input, cx| input.set_draft(&text, cx));
            self.chat.send_error = None;
            cx.notify();
        }
    }

    fn send_chat(&mut self, cx: &mut Context<Self>) {
        if self.selected_bound().is_some() {
            self.bound_action(BoundOp::Send, cx);
        } else {
            self.send_chat_with_preview(PreviewKind::Standard, cx);
        }
    }

    fn send_chat_with_preview(&mut self, kind: PreviewKind, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some()
            || (self.chat.pending.is_none() && self.generated_thread_exhausted())
            || self.files_open
            || self.providers_open
            || self.git_index.target().is_some()
            || self.transcript_search_open
            || self.busy
            || self.stale
            || self.edit.is_some()
            || self.pending.is_some()
            || !self.chat.initialized
            || self.chat.loading
            || self.chat.writing
            || self.chat.saved_draft.open
            || self.chat.preference.read != ChoiceRead::Ready
            || self.chat.preference.active.is_some()
            || !self
                .selected_thread()
                .is_some_and(|thread| thread.archived_sequence.is_none())
        {
            return;
        }
        if kind != PreviewKind::Standard
            && (self.chat.pending.is_some()
                || !self.can_configure_chat(cx)
                || (kind == PreviewKind::Permission && !self.chat.choice.allows_permission_demo()))
        {
            return;
        }
        if self.chat.pending.is_none() {
            let input = self.chat_input.read(cx);
            if !input.can_send() {
                return;
            }
            let text = input.draft();
            if let Err(error) = project_chat_data::validate_text(text) {
                self.chat.send_error = Some(error);
                cx.notify();
                return;
            }
            self.chat.prompt_history = project_reuse_prompt::PromptHistory::default();
            self.chat.pending = Some(self.chat.choice.request(new_id(), text.to_owned()));
            self.chat.preview_kind = kind;
            self.chat.permission = PendingPermission::default();
        }
        let (Some(thread_id), Some(request)) =
            (self.chat.thread_id.clone(), self.chat.pending.clone())
        else {
            return;
        };
        self.chat.saved_message_target = None;
        self.chat.options_open = false;
        self.chat_poll = None;
        self.chat.writing = true;
        self.chat.plan = project_plan_ui::State::default();
        self.chat.send_error = None;
        self.chat.run_notice = None;
        self.chat.phase = None;
        self.chat.provider_acknowledged = false;
        self.chat.partial.clear();
        self.chat.stop_pending = false;
        self.chat.run_attempt = self.chat.run_attempt.wrapping_add(1);
        self.chat_input
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        let key = RunKey {
            thread_id: thread_id.clone(),
            command_id: request.command_id.clone(),
            epoch: self.chat.epoch,
            attempt: self.chat.run_attempt,
        };
        let session = self.session.clone();
        let kind = self.chat.preview_kind;
        let request = cx.background_executor().spawn(async move {
            match kind {
                PreviewKind::Permission => {
                    session.project_permission_run_start(&thread_id, &request)
                }
                PreviewKind::Plan => session.project_plan_run_start(&thread_id, &request),
                PreviewKind::Standard => session.project_run_start(&thread_id, &request),
            }
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if !view.matches_run(&key) {
                    return;
                }
                match result {
                    Ok(snapshot) if view.apply_run_snapshot(&key, &snapshot, cx) => {
                        view.watch_run(key, cx);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        view.chat.writing = false;
                        view.chat.plan.close();
                        view.chat.send_error = Some(error);
                        if view.session.is_generated_project_composer()
                            && error == crate::thread::GENERATED_COMPOSER_CONFLICT
                        {
                            view.chat.pending = None;
                            view.chat_input.update(cx, |input, cx| {
                                input.set_pending(false, false, cx);
                            });
                            view.load_chat(false, cx);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn matches_run(&self, key: &RunKey) -> bool {
        key.matches(&self.chat)
    }

    // A lost send response is not evidence that the server never started.
    // Query the exact pending command before offering any other send.
    fn check_run_status(&mut self, expected: &RunKey, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some() {
            return;
        }
        if self.busy
            || self.stale
            || self.files_open
            || self.providers_open
            || self.git_index.target().is_some()
            || self.picker.open
            || self.transcript_search_open
            || self.edit.is_some()
            || self.pending.is_some()
            || !self.selected_thread().is_some_and(|thread| {
                thread.archived_sequence.is_none() && thread.id == expected.thread_id
            })
            || RunKey::status_check(&self.chat).as_ref() != Some(expected)
        {
            return;
        }
        self.chat_poll = None;
        self.chat.writing = true;
        self.chat.provider_acknowledged = false;
        self.chat.plan.close();
        self.chat.permission.close();
        self.chat.send_error = None;
        self.chat.run_attempt = self.chat.run_attempt.wrapping_add(1);
        let key = RunKey {
            attempt: self.chat.run_attempt,
            ..expected.clone()
        };
        let read_key = key.clone();
        let session = self.session.clone();
        let read = cx.background_executor().spawn(async move {
            session.project_run_status(&read_key.thread_id, &read_key.command_id)
        });
        self.chat_poll = Some(cx.spawn(async move |view, cx| {
            let result = read.await;
            let _ = view.update(cx, |view, cx| {
                if !view.matches_run(&key) {
                    return;
                }
                match result {
                    Ok(snapshot) if view.apply_run_snapshot(&key, &snapshot, cx) => {
                        view.watch_run(key, cx);
                    }
                    Ok(_) => {}
                    Err(_) => {
                        view.chat.writing = false;
                        view.chat.send_error = Some(
                            "Status could not be confirmed. The original draft and request are unchanged.",
                        );
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn watch_run(&mut self, key: RunKey, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some() {
            return;
        }
        let session = self.session.clone();
        let executor = cx.background_executor().clone();
        let limit = if self.chat.preview_kind == PreviewKind::Permission {
            PERMISSION_RUN_POLL_LIMIT
        } else {
            RUN_POLL_LIMIT
        };
        self.chat_poll = Some(cx.spawn(async move |view, cx| {
            let started = Instant::now();
            loop {
                executor.timer(RUN_POLL_INTERVAL).await;
                if started.elapsed() >= limit {
                    let _ = view.update(cx, |view, cx| {
                        if view.matches_run(&key) {
                            view.chat.writing = false;
                            view.chat.plan.close();
                            view.chat.stop_pending = false;
                            view.chat.permission.close();
                            view.chat.send_error =
                                Some("Run status was not confirmed before the deadline.");
                            cx.notify();
                        }
                    });
                    break;
                }
                let check = view.update(cx, |view, _| view.matches_run(&key) && view.chat.writing);
                if !check.unwrap_or(false) {
                    break;
                }
                let thread_id = key.thread_id.clone();
                let command_id = key.command_id.clone();
                let session = session.clone();
                let result = executor
                    .spawn(async move { session.project_run_status(&thread_id, &command_id) })
                    .await;
                let keep_going = view
                    .update(cx, |view, cx| {
                        if !view.matches_run(&key) {
                            return false;
                        }
                        match result {
                            Ok(snapshot) => view.apply_run_snapshot(&key, &snapshot, cx),
                            Err(_) => true,
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn apply_run_snapshot(
        &mut self,
        key: &RunKey,
        snapshot: &RunSnapshot,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.matches_run(key) {
            return false;
        }
        // A GET already in flight when Stop was pressed cannot update the
        // text or close/re-arm a permission. Wait for settlement or a failed
        // Stop response; neither is inferred from a delayed Running snapshot.
        match self.chat.plan_observation(snapshot.phase) {
            PlanObservation::Ignore => return true,
            PlanObservation::Observe => self.chat.plan.observe(snapshot.plan.as_ref()),
            PlanObservation::Retire => self.chat.plan.close(),
        }
        if self.chat.preview_kind == PreviewKind::Permission
            && self.chat.writing
            && !self.chat.stop_pending
            && snapshot.phase == RunPhase::Running
            && self
                .chat
                .phase
                .is_none_or(|prior| prior == RunPhase::Running)
        {
            self.chat.permission.observe(snapshot.permission.as_ref());
        } else {
            self.chat.permission.close();
        }
        match snapshot.phase {
            RunPhase::Completed => {
                self.chat.provider_acknowledged = false;
                // Do not promote ephemeral snapshots into transcript rows.
                // Confirm the receipt is bound to our exact text and then read
                // authoritative history, even after a too-late Stop.
                let confirmed = snapshot
                    .turn
                    .as_ref()
                    .zip(self.chat.pending.as_ref())
                    .is_some_and(|(turn, request)| turn.matches_submission(request));
                if !confirmed {
                    self.chat.writing = false;
                    self.chat.stop_pending = false;
                    self.chat.partial.clear();
                    self.chat.send_error = Some("Completion did not confirm this message.");
                    cx.notify();
                    return false;
                }
                self.remember_generated_settlement(key);
                if self.chat.stop_pending || self.chat.phase == Some(RunPhase::Stopping) {
                    self.chat.run_notice = Some("The reply completed before Stop took effect.");
                }
                self.chat.pending = None;
                self.chat.writing = false;
                self.chat.stop_pending = false;
                self.chat.send_error = None;
                self.chat.partial.clear();
                self.chat.initialized = false;
                self.chat_input
                    .update(cx, |input, cx| input.set_pending(false, true, cx));
                self.load_chat(false, cx);
            }
            RunPhase::Stopped | RunPhase::Failed => {
                self.chat.provider_acknowledged = false;
                let generated = self.session.is_generated_project_composer();
                self.remember_generated_settlement(key);
                self.chat.pending = None;
                self.chat.writing = false;
                self.chat.stop_pending = false;
                self.chat.send_error = None;
                self.chat.partial.clear();
                self.chat.run_notice = Some(match (snapshot.phase, generated) {
                    (RunPhase::Stopped, true) => "The generated turn was stopped.",
                    (_, true) => "The generated turn failed.",
                    (RunPhase::Stopped, false) => "Stopped. Your message remains in the composer.",
                    (_, false) => "Synthetic run failed. Your message remains in the composer.",
                });
                self.chat_input
                    .update(cx, |input, cx| input.set_pending(false, false, cx));
            }
            phase => {
                let wire_preview = self.wire_preview == WirePreview::TwoTurn;
                self.chat.observe_provisional_snapshot(
                    phase,
                    &snapshot.text,
                    wire_preview && snapshot.provider_acknowledged,
                );
                cx.notify();
                return true;
            }
        }
        self.chat.phase = Some(snapshot.phase);
        cx.notify();
        false
    }

    fn stop_chat(&mut self, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some() {
            return;
        }
        if !self.chat.writing
            || self.chat.stop_pending
            || self.chat.phase != Some(RunPhase::Running)
        {
            return;
        }
        let (Some(thread_id), Some(pending)) =
            (self.chat.thread_id.clone(), self.chat.pending.as_ref())
        else {
            return;
        };
        self.chat.stop_pending = true;
        self.chat.send_error = None;
        let key = RunKey {
            thread_id,
            command_id: pending.command_id.clone(),
            epoch: self.chat.epoch,
            attempt: self.chat.run_attempt,
        };
        let thread_id = key.thread_id.clone();
        let command_id = key.command_id.clone();
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.project_run_stop(&thread_id, &command_id) });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if !view.matches_run(&key) {
                    return;
                }
                match result {
                    Ok(snapshot) => {
                        view.apply_run_snapshot(&key, &snapshot, cx);
                    }
                    Err(error) if view.chat.finish_failed_stop(error) => cx.notify(),
                    Err(_) => {}
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn decide_permission(
        &mut self,
        key: RunKey,
        challenge: String,
        decision: PermissionDecision,
        cx: &mut Context<Self>,
    ) {
        if self.bound_handoff.is_some() {
            return;
        }
        if !self.matches_run(&key)
            || self.chat.preview_kind != PreviewKind::Permission
            || !self.chat.writing
            || self.chat.stop_pending
            || self.chat.phase != Some(RunPhase::Running)
            || !self.chat.permission.consume(&challenge)
        {
            return;
        }
        self.chat.send_error = None;
        let session = self.session.clone();
        let thread_id = key.thread_id.clone();
        let command_id = key.command_id.clone();
        let request = cx.background_executor().spawn(async move {
            session.project_run_permission(&thread_id, &command_id, &challenge, decision)
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if !view.matches_run(&key) || !view.chat.writing || view.chat.stop_pending {
                    return;
                }
                match result {
                    Ok(snapshot) => {
                        view.apply_run_snapshot(&key, &snapshot, cx);
                    }
                    Err(error) => {
                        view.chat.send_error = Some(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn render_permission_prompt(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        if !self.chat.writing
            || self.chat.stop_pending
            || self.chat.phase != Some(RunPhase::Running)
        {
            return None;
        }
        let challenge = self.chat.permission.active.as_ref()?;
        let request = self.chat.pending.as_ref()?;
        let thread_id = self.chat.thread_id.as_ref()?;
        let palette = appearance::current(cx);
        let key = RunKey {
            thread_id: thread_id.clone(),
            command_id: request.command_id.clone(),
            epoch: self.chat.epoch,
            attempt: self.chat.run_attempt,
        };
        let choices = [
            ("Allow once", PermissionDecision::AllowOnce),
            ("Deny", PermissionDecision::Deny),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (label, decision))| {
            let key = key.clone();
            let challenge = challenge.clone();
            control(
                palette,
                ("project-acp-permission", index),
                label.into(),
                &self.chat_permission_focus[index],
                window,
                cx,
                move |view, _, cx| {
                    view.decide_permission(key.clone(), challenge.clone(), decision, cx);
                },
            )
        })
        .collect::<Vec<_>>();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(palette.action))
                .p_2()
                .child(div().text_sm().child("Synthetic ACP permission"))
                .child(div().text_sm().child(project_chat_data::PERMISSION_LABEL))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("This is a preview only. No tool or command runs."),
                )
                .child(div().flex().flex_wrap().gap_2().children(choices)),
        )
    }

    fn reload_chat_without_retrying(&mut self, expected: &RunKey, cx: &mut Context<Self>) {
        if self.session.is_generated_project_composer()
            || self.busy
            || self.stale
            || self.files_open
            || self.providers_open
            || self.git_index.target().is_some()
            || self.picker.open
            || self.transcript_search_open
            || self.edit.is_some()
            || self.pending.is_some()
            || !self.selected_thread().is_some_and(|thread| {
                thread.archived_sequence.is_none() && thread.id == expected.thread_id
            })
            || RunKey::status_check(&self.chat).as_ref() != Some(expected)
        {
            return;
        }
        // An absent reply isn't proof that the send failed. Hold the exact
        // request and composer text so checking history does not enable a
        // fresh command or erase a draft before the server confirms it.
        self.load_chat_with_reconciliation(false, self.chat.pending.clone(), cx);
    }

    fn can_configure_chat(&self, cx: &App) -> bool {
        if self.bound_handoff.is_some() {
            return false;
        }
        !self.session.is_generated_project_composer()
            && !self.busy
            && !self.stale
            && !self.picker.open
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.open
            && self.chat.preference.read == ChoiceRead::Ready
            && self.chat.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
            && self
                .selected_thread()
                .is_some_and(|thread| thread.archived_sequence.is_none())
    }

    fn can_use_saved_draft(&self, cx: &App) -> bool {
        if self.bound_handoff.is_some() {
            return false;
        }
        !self.session.is_generated_project_composer()
            && self.snapshot.is_some()
            && self.preference_thread().is_some()
            && !self.files_open
            && !self.providers_open
            && self.git_index.target().is_none()
            && !self.picker.open
            && !self.chat_find.open
            && !self.stale
            && !self.busy
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && self.chat.pending.is_none()
            && self.chat.preference.active.is_none()
            && !matches!(self.chat.preference.read, ChoiceRead::Loading(_))
            && !self.chat_input.read(cx).is_composing()
    }

    fn open_saved_draft(&mut self, epoch: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.epoch != epoch || self.chat.saved_draft.open || !self.can_use_saved_draft(cx) {
            return;
        }
        self.chat.options_open = false;
        self.chat.saved_draft.open = true;
        self.chat_saved_draft_focus[1].focus(window);
        self.request_saved_draft(epoch, project_draft_ui::Action::Read, window, cx);
    }

    fn close_saved_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.chat.saved_draft.open
            || self.chat.saved_draft.writing()
            || self.chat_input.read(cx).is_composing()
        {
            return false;
        }
        self.chat.saved_draft.close();
        self.chat_saved_draft_focus[0].focus(window);
        cx.notify();
        true
    }

    fn request_saved_draft(
        &mut self,
        epoch: u64,
        action: project_draft_ui::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use project_draft_ui::Action;
        if self.chat.epoch != epoch
            || !self.can_use_saved_draft(cx)
            || !self.chat.saved_draft.open
            || self.chat.saved_draft.busy()
        {
            return;
        }
        let Some(thread) = self.preference_thread() else {
            return;
        };
        let verified = self.chat.saved_draft.saved.as_ref();
        let revision = verified
            .and_then(Option::as_ref)
            .map(|draft| draft.revision.as_str());
        let text = match &action {
            Action::Read => None,
            Action::Save(expected) if verified.is_some() && revision == expected.as_deref() => {
                let text = self.chat_input.read(cx).draft();
                if text.is_empty() {
                    self.chat.saved_draft.error = Some("Enter composer text before saving it.");
                    cx.notify();
                    return;
                }
                Some(text.to_owned())
            }
            Action::Remove(expected) if revision == Some(expected.as_str()) => None,
            _ => return,
        };
        let Some(request) = self.chat.saved_draft.begin(action.writing()) else {
            return;
        };
        if action.writing() {
            self.chat_input.read(cx).focus(window);
        } else {
            self.chat_saved_draft_focus[1].focus(window);
        }
        let id = thread.id.clone();
        let session = self.session.clone();
        let job = cx.background_executor().spawn(async move {
            let changed = match (action, text) {
                (Action::Save(revision), Some(text)) => session
                    .save_project_composer_draft(&id, &text, revision.as_deref())
                    .map(|_| Some("Saved this composer draft. Nothing was sent.")),
                (Action::Remove(revision), _) => session
                    .clear_project_composer_draft(&id, &revision)
                    .map(|()| Some("Removed the saved draft. The composer text is unchanged.")),
                _ => Ok(None),
            };
            // Refetch even after an uncertain mutation or conflict. Do not
            // retry or infer success from a lost response.
            (session.project_composer_draft(&id), changed)
        });
        cx.spawn(async move |view, cx| {
            let (read, changed) = job.await;
            let _ = view.update(cx, |view, cx| {
                if view.matches_preference_thread(&thread)
                    && view.chat.saved_draft.finish(request, read, changed)
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn load_saved_into_composer(
        &mut self,
        epoch: u64,
        gate: &project_draft_ui::LoadGate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.epoch != epoch
            || !self.can_use_saved_draft(cx)
            || !self.chat.saved_draft.matches_load_gate(gate)
        {
            return;
        }
        let Some(Some(saved)) = self.chat.saved_draft.saved.as_ref() else {
            return;
        };
        let confirm = gate.confirming();
        let local = self.chat_input.read(cx).draft();
        if !confirm && !local.is_empty() {
            self.chat.saved_draft.confirm = Some(project_draft_ui::Replace::new(saved, local));
            self.chat_saved_draft_focus[5].focus(window);
            cx.notify();
            return;
        }
        if confirm
            && !self
                .chat
                .saved_draft
                .confirm
                .as_ref()
                .is_some_and(|check| check.matches(saved, local))
        {
            self.chat.saved_draft.confirm = None;
            self.chat.saved_draft.error =
                Some("The composer changed. Review it before replacing the text.");
            cx.notify();
            return;
        }
        let replacement = saved.text.clone();
        self.chat.prompt_history = project_reuse_prompt::PromptHistory::default();
        self.chat.saved_draft.confirm = None;
        self.chat.saved_draft.error = None;
        self.chat.saved_draft.notice =
            Some("Loaded the saved draft into the composer. Nothing was sent.");
        self.chat_input
            .update(cx, |input, cx| input.set_draft(&replacement, cx));
        self.chat_input.read(cx).focus(window);
        cx.notify();
    }

    fn render_saved_draft(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let palette = appearance::current(cx);
        let epoch = self.chat.epoch;
        let state = &self.chat.saved_draft;
        if !state.open {
            return self.can_use_saved_draft(cx).then(|| {
                div().child(control(
                    palette,
                    "project-chat-draft-open",
                    "Saved draft…".into(),
                    &self.chat_saved_draft_focus[0],
                    window,
                    cx,
                    move |view, window, cx| view.open_saved_draft(epoch, window, cx),
                ))
            });
        }
        let can_act = !state.busy() && self.can_use_saved_draft(cx);
        let revision = state
            .saved
            .as_ref()
            .and_then(Option::as_ref)
            .map(|draft| draft.revision.as_str());
        let exists = revision.is_some();
        let status = if state.writing() {
            "Updating saved draft…"
        } else if state.busy() {
            "Reading saved draft…"
        } else if exists {
            "This thread has a saved draft."
        } else if state.saved.is_some() {
            "This thread has no saved draft."
        } else {
            "Saved draft status not confirmed."
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .p_2()
                .bg(rgb(palette.composer_surface))
                .child(div().text_sm().child(status))
                .child(
                    div().text_xs().text_color(rgb(palette.muted)).child(
                        "Nothing is loaded into the composer, saved, or sent automatically.",
                    ),
                )
                .children(
                    state
                        .error
                        .map(|error| div().text_xs().text_color(rgb(palette.error)).child(error)),
                )
                .children(state.notice.map(|notice| div().text_xs().child(notice)))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children((!state.writing()).then(|| {
                            control(
                                palette,
                                "project-chat-draft-close",
                                "Close".into(),
                                &self.chat_saved_draft_focus[1],
                                window,
                                cx,
                                |view, window, cx| {
                                    view.close_saved_draft(window, cx);
                                },
                            )
                        }))
                        .children(can_act.then(|| {
                            control(
                                palette,
                                "project-chat-draft-reload",
                                "Reload saved draft".into(),
                                &self.chat_saved_draft_focus[2],
                                window,
                                cx,
                                move |view, window, cx| {
                                    view.request_saved_draft(
                                        epoch,
                                        project_draft_ui::Action::Read,
                                        window,
                                        cx,
                                    )
                                },
                            )
                        }))
                        .children((can_act && state.saved.is_some()).then(|| {
                            control(
                                palette,
                                "project-chat-draft-save",
                                if exists {
                                    "Replace saved draft with current composer".into()
                                } else {
                                    "Save current composer".into()
                                },
                                &self.chat_saved_draft_focus[3],
                                window,
                                cx,
                                {
                                    let revision = revision.map(str::to_owned);
                                    move |view, window, cx| {
                                        view.request_saved_draft(
                                            epoch,
                                            project_draft_ui::Action::Save(revision.clone()),
                                            window,
                                            cx,
                                        )
                                    }
                                },
                            )
                        }))
                        .children((can_act && exists).then(|| {
                            control(
                                palette,
                                "project-chat-draft-remove",
                                "Remove saved draft (keep composer)".into(),
                                &self.chat_saved_draft_focus[4],
                                window,
                                cx,
                                {
                                    let revision = revision.map(str::to_owned);
                                    move |view, window, cx| {
                                        if let Some(revision) = revision.clone() {
                                            view.request_saved_draft(
                                                epoch,
                                                project_draft_ui::Action::Remove(revision),
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                },
                            )
                        }))
                        .children(state.load_gate().filter(|_| can_act).map(|gate| {
                            let label = if gate.confirming() {
                                "Confirm replace composer text"
                            } else if self.chat_input.read(cx).draft().is_empty() {
                                "Load saved draft into composer"
                            } else {
                                "Replace composer with saved draft…"
                            };
                            control(
                                palette,
                                "project-chat-draft-load",
                                label.into(),
                                &self.chat_saved_draft_focus[5],
                                window,
                                cx,
                                move |view, window, cx| {
                                    view.load_saved_into_composer(epoch, &gate, window, cx);
                                },
                            )
                        })),
                ),
        )
    }

    fn can_open_chat_options(&self, cx: &App) -> bool {
        self.can_configure_chat(cx)
            && !self.chat_find.open
            && !self.files_open
            && !self.providers_open
            && !self.transcript_search_open
            && self.git_index.target().is_none()
    }

    fn toggle_chat_options(
        &mut self,
        epoch: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.chat.epoch != epoch || !self.can_open_chat_options(cx) {
            return false;
        }
        self.chat.options_open = !self.chat.options_open;
        if self.chat.options_open {
            self.chat_profile_focus[profile_focus_index(self.chat.choice.profile)].focus(window);
        } else {
            self.chat_options_focus.focus(window);
        }
        cx.notify();
        true
    }

    fn render_chat_choices(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let palette = appearance::current(cx);
        let epoch = self.chat.epoch;
        let profile = self.chat.choice.profile;
        let model = self.chat.choice.model;
        let summary = div()
            .text_xs()
            .text_color(rgb(palette.muted))
            .child(format!(
                "Synthetic session path · model: {}",
                self.chat.choice.label()
            ));
        let mut body = div().flex().flex_col().gap_1();
        let can_open = self.can_open_chat_options(cx);
        if self.chat.preference.read == ChoiceRead::Ready && !can_open {
            body = body.child(summary);
        }
        let notice = match self.chat.preference.read {
            ChoiceRead::Loading(_) | ChoiceRead::Idle => {
                Some(("Loading saved synthetic choices…", None))
            }
            ChoiceRead::Failed(error) => Some((error, Some(true))),
            ChoiceRead::Ready if self.chat.preference.active.is_some() => {
                Some(("Saving synthetic choices…", None))
            }
            ChoiceRead::Ready => self.chat.preference.error.map(|error| (error, Some(false))),
        };
        if let Some((notice, retry)) = notice {
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(if retry.is_some() {
                                palette.error
                            } else {
                                palette.muted
                            }))
                            .child(notice),
                    )
                    .children(retry.map(|loading| {
                        control(
                            palette,
                            "project-chat-preference-retry",
                            if loading {
                                "Retry loading choices".into()
                            } else {
                                "Retry saving choices".into()
                            },
                            &self.chat_preference_retry_focus,
                            window,
                            cx,
                            move |view, _, cx| {
                                if view.chat.epoch != epoch {
                                    return;
                                }
                                if loading
                                    && matches!(view.chat.preference.read, ChoiceRead::Failed(_))
                                {
                                    view.load_chat_preferences(cx);
                                } else if !loading && view.chat.preference.error.is_some() {
                                    view.choose_chat_preference(epoch, view.chat.choice, cx);
                                }
                            },
                        )
                    })),
            );
        }
        if can_open {
            body = body.child(div().flex().child(control(
                palette,
                "project-chat-options",
                if self.chat.options_open {
                    "Hide ACP options".into()
                } else {
                    format!("ACP options · {}", self.chat.choice.label()).into()
                },
                &self.chat_options_focus,
                window,
                cx,
                move |view, window, cx| {
                    view.toggle_chat_options(epoch, window, cx);
                },
            )));
        }
        if can_open && self.chat.options_open {
            let profile_buttons = [
                ProjectAcpProfile::CurrentNew,
                ProjectAcpProfile::LegacyLoad,
                ProjectAcpProfile::CurrentResume,
            ]
            .into_iter()
            .map(|target| {
                let index = profile_focus_index(target);
                let active = profile == target;
                control(
                    palette,
                    ("project-chat-profile", index),
                    profile_label(target).into(),
                    &self.chat_profile_focus[index],
                    window,
                    cx,
                    move |view, _, cx| {
                        if !view.chat.options_open || !view.can_open_chat_options(cx) {
                            return;
                        }
                        view.choose_chat_preference(
                            epoch,
                            AcpChoice {
                                profile: target,
                                ..view.chat.choice
                            },
                            cx,
                        );
                    },
                )
                .bg(rgb(if active {
                    palette.action
                } else {
                    palette.composer_surface
                }))
                .text_color(rgb(if active {
                    palette.action_foreground
                } else {
                    palette.foreground
                }))
            })
            .collect::<Vec<_>>();
            let model_buttons = [ProjectAcpModel::Alternate, ProjectAcpModel::Baseline]
                .into_iter()
                .enumerate()
                .map(|(index, target)| {
                    let active = model == target;
                    control(
                        palette,
                        ("project-chat-model", index),
                        model_label(target).into(),
                        &self.chat_model_focus[index],
                        window,
                        cx,
                        move |view, _, cx| {
                            if !view.chat.options_open || !view.can_open_chat_options(cx) {
                                return;
                            }
                            view.choose_chat_preference(
                                epoch,
                                AcpChoice {
                                    model: target,
                                    ..view.chat.choice
                                },
                                cx,
                            );
                        },
                    )
                    .bg(rgb(if active {
                        palette.action
                    } else {
                        palette.composer_surface
                    }))
                    .text_color(rgb(if active {
                        palette.action_foreground
                    } else {
                        palette.foreground
                    }))
                })
                .collect::<Vec<_>>();
            let mode_buttons = [ProjectAcpMode::Selected, ProjectAcpMode::Standard]
                .into_iter()
                .enumerate()
                .map(|(index, target)| {
                    let active = self.chat.choice.mode == target;
                    control(
                        palette,
                        ("project-chat-mode", index),
                        match target {
                            ProjectAcpMode::Selected => "Selected",
                            ProjectAcpMode::Standard => "Standard",
                        }
                        .into(),
                        &self.chat_mode_focus[index],
                        window,
                        cx,
                        move |view, _, cx| {
                            if !view.chat.options_open || !view.can_open_chat_options(cx) {
                                return;
                            }
                            view.choose_chat_preference(
                                epoch,
                                AcpChoice {
                                    mode: target,
                                    ..view.chat.choice
                                },
                                cx,
                            );
                        },
                    )
                    .bg(rgb(if active {
                        palette.action
                    } else {
                        palette.composer_surface
                    }))
                    .text_color(rgb(if active {
                        palette.action_foreground
                    } else {
                        palette.foreground
                    }))
                })
                .collect::<Vec<_>>();
            body = body.child(
                div()
                    .id("project-chat-acp-options-body")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        if !event.is_held
                            && event.keystroke.key == "escape"
                            && event.keystroke.modifiers.number_of_modifiers() == 0
                            && view.chat.options_open
                            && view.toggle_chat_options(epoch, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(div().text_xs().child("Synthetic session path"))
                            .children(profile_buttons),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(div().text_xs().child("Synthetic model"))
                            .children(model_buttons),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(div().text_xs().child("Synthetic mode"))
                            .children(mode_buttons),
                    ),
            );
        }
        body
    }

    fn sync_chat_copy_focus(&mut self, cx: &mut Context<Self>) {
        let mut previous = std::mem::take(&mut self.chat_copy_focus);
        self.chat_copy_focus = self
            .chat
            .turns
            .iter()
            .take(MAX_SHOWN_TURNS)
            .flat_map(|turn| {
                [MessageRole::User, MessageRole::Assistant]
                    .into_iter()
                    .filter(|role| CopyFeedback::can_copy(role.body(turn)))
                    .map(|role| MessageKey::new(turn, role))
            })
            .map(|key| {
                let focus = previous.remove(&key).unwrap_or_else(|| cx.focus_handle());
                (key, focus)
            })
            .collect();
    }

    fn copy_chat_message(
        &mut self,
        thread_id: &str,
        epoch: u64,
        key: &MessageKey,
        cx: &mut Context<Self>,
    ) {
        if self.chat.epoch != epoch
            || self.chat.thread_id.as_deref() != Some(thread_id)
            || !matches!(&self.selection, Some(Selection::Thread(id)) if id == thread_id)
            || self.picker.open
            || self.busy
            || self.edit.is_some()
            || self.pending.is_some()
        {
            return;
        }
        let id = key.feedback_id(thread_id);
        if self.chat_copy_feedback.is_active(&id) {
            return;
        }
        let Some(payload) = key.copy_source(&self.chat.turns) else {
            return;
        };
        self.copy_chat_payload(&id, payload.to_owned(), epoch, cx);
    }

    fn copy_chat_payload(&mut self, id: &str, payload: String, epoch: u64, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(payload));
        let generation = self.chat_copy_feedback.mark(id);
        let timer = cx.background_executor().timer(Duration::from_secs(1));
        self.chat_copy_task = Some(cx.spawn(async move |view, cx| {
            timer.await;
            let _ = view.update(cx, |view, cx| {
                if view.chat.epoch == epoch && view.chat_copy_feedback.expire(generation) {
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn saved_conversation(&self, thread_id: &str, epoch: u64) -> Option<(&str, &[ChatTurn])> {
        if self.chat.epoch != epoch
            || self.chat.thread_id.as_deref() != Some(thread_id)
            || self.stale
            || self.busy
            || self.picker.open
            || self.transcript_search_open
            || self.edit.is_some()
            || self.pending.is_some()
            || self.selected_bound().is_some()
        {
            return None;
        }
        let selected = self
            .selected_thread()
            .filter(|thread| thread.id == thread_id)?;
        Some((&selected.title, self.chat.complete_saved_turns()?))
    }

    fn copy_saved_conversation(&mut self, thread_id: &str, epoch: u64, cx: &mut Context<Self>) {
        let Some((title, turns)) = self.saved_conversation(thread_id, epoch) else {
            return;
        };
        let id = format!("project-copy-conversation:{thread_id}");
        if !self.chat_copy_feedback.is_active(&id) {
            self.copy_chat_payload(&id, saved_conversation_text(title, turns), epoch, cx);
        }
    }

    fn render_chat_copy(
        &self,
        thread_id: &str,
        turn: &ChatTurn,
        role: MessageRole,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let palette = appearance::current(cx);
        let key = MessageKey::new(turn, role);
        let focus = self.chat_copy_focus.get(&key)?;
        let id = key.feedback_id(thread_id);
        let thread_id = thread_id.to_owned();
        let copied = self.chat_copy_feedback.is_active(&id);
        let epoch = self.chat.epoch;
        Some(
            control(
                palette,
                SharedString::from(id),
                if copied {
                    "Copied".into()
                } else {
                    role.copy_label().into()
                },
                focus,
                window,
                cx,
                move |view, _, cx| view.copy_chat_message(&thread_id, epoch, &key, cx),
            )
            .text_xs()
            .text_color(rgb(if copied {
                palette.action
            } else {
                palette.muted
            })),
        )
    }

    fn can_open_find(&self, cx: &App) -> bool {
        if self.bound_handoff.is_some() {
            return false;
        }
        !self.picker.open && self.can_route_to_find(cx)
    }

    fn can_route_to_find(&self, cx: &App) -> bool {
        self.chat.thread_id.is_some()
            && self.chat.initialized
            && !self.chat.saved_draft.open
            && !self.busy
            && !self.transcript_search_open
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
            && !self.find_input.read(cx).is_composing()
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_open_find(cx) {
            return false;
        }
        if !self.chat_find.open {
            self.chat.saved_message_target = None;
            self.chat.options_open = false;
            self.chat_find.open = true;
            self.chat_find.return_focus = window.focused(cx);
            self.refresh_chat_find(cx);
        } else {
            self.find_input
                .update(cx, |input, cx| input.select_for_find(cx));
        }
        self.find_input.read(cx).focus(window);
        cx.notify();
        true
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat_find.open || self.find_input.read(cx).is_composing() {
            return;
        }
        let focus = self.chat_find.return_focus.take();
        self.chat_find = ProjectFind::default();
        self.find_input
            .update(cx, |input, cx| input.set_draft("", cx));
        focus
            .as_ref()
            .unwrap_or(&self.find_open_focus)
            .focus(window);
        cx.notify();
    }

    fn refresh_chat_find(&mut self, cx: &Context<Self>) {
        let Some(thread_id) = self.chat.thread_id.as_deref() else {
            return;
        };
        let rows = loaded_find_rows(thread_id, &self.chat.turns);
        if self.chat_find.matcher.refresh(
            self.find_input.read(cx).draft(),
            rows.iter().map(|(id, body)| (id.as_str(), *body)),
        ) {
            self.scroll_to_chat_find();
        }
    }

    fn scroll_to_chat_find(&self) {
        if let Some(hit) = self.chat_find.matcher.current() {
            self.chat_scroll.scroll_to_top_of_item(hit.row_index);
        }
    }

    fn step_chat_find(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.chat_find.open
            && !self.picker.open
            && !self.find_input.read(cx).is_composing()
            && self.chat_find.matcher.step(backwards)
        {
            self.scroll_to_chat_find();
            cx.notify();
        }
    }

    fn find_keydown(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.picker.open
            || self.find_input.read(cx).is_composing()
            || self.chat_input.read(cx).is_composing()
        {
            return false;
        }
        if project_find_chord(event) {
            return self.open_find(window, cx);
        }
        if !self.chat_find.open
            || self.edit.is_some()
            || self.pending.is_some()
            || self.busy
            || event.is_held
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "escape" && modifiers.number_of_modifiers() == 0 {
            self.close_find(window, cx);
            return true;
        }
        if key == "enter"
            && modifiers.shift
            && modifiers.number_of_modifiers() == 1
            && self.find_input.read(cx).is_focused(window)
        {
            self.step_chat_find(true, cx);
            return true;
        }
        false
    }

    fn render_find(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let palette = appearance::current(cx);
        let mut bar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(div().text_sm().child("Find in loaded messages"))
            .child(
                div()
                    .id("project-find-input")
                    .min_w(px(140.))
                    .flex_1()
                    .child(self.find_input.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(self.chat_find.matcher.label()),
            );
        if self.chat_find.matcher.has_matches() {
            bar = bar
                .child(control(
                    palette,
                    "project-find-previous",
                    "Previous".into(),
                    &self.find_controls[0],
                    window,
                    cx,
                    |view, _, cx| view.step_chat_find(true, cx),
                ))
                .child(control(
                    palette,
                    "project-find-next",
                    "Next".into(),
                    &self.find_controls[1],
                    window,
                    cx,
                    |view, _, cx| view.step_chat_find(false, cx),
                ));
        }
        bar.child(control(
            palette,
            "project-find-close",
            "Close Find".into(),
            &self.find_controls[2],
            window,
            cx,
            |view, window, cx| view.close_find(window, cx),
        ))
    }

    fn can_choose_send_shortcut(&self, cx: &App) -> bool {
        self.selected_thread()
            .is_some_and(|thread| thread.archived_sequence.is_none())
            && !self.stale
            && !self.busy
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.files_open
            && !self.providers_open
            && !self.transcript_search_open
            && self.git_index.target().is_none()
            && !self.picker.open
            && !self.chat_find.open
            && !self.chat.saved_draft.open
            && !self.chat.writing
            && self.chat.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
            && self.selected_bound().map_or_else(
                || {
                    !self.chat.loading
                        && self.chat.initialized
                        && !self.generated_thread_exhausted()
                },
                |handoff| handoff.can_send(),
            )
    }

    fn render_send_shortcut(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        if !self.can_choose_send_shortcut(cx) {
            return None;
        }
        let palette = appearance::current(cx);
        let active = self.chat_input.read(cx).send_shortcut();
        let epoch = self.chat.epoch;
        Some(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Send shortcut · this window"),
                )
                .children(
                    SendShortcut::CHOICES
                        .into_iter()
                        .enumerate()
                        .map(|(index, choice)| {
                            control(
                                palette,
                                ("project-send-shortcut", index),
                                if choice == active {
                                    format!("✓ {}", choice.label()).into()
                                } else {
                                    choice.label().into()
                                },
                                &self.chat_send_shortcut_focus[index],
                                window,
                                cx,
                                move |view, window, cx| {
                                    if view.chat.epoch != epoch
                                        || !view.can_choose_send_shortcut(cx)
                                    {
                                        return;
                                    }
                                    view.chat_input.update(cx, |input, cx| {
                                        input.set_send_shortcut(choice, cx);
                                        input.focus(window);
                                    });
                                    cx.notify();
                                },
                            )
                        }),
                ),
        )
    }

    fn render_chat(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let thread_id = self.chat.thread_id.as_deref()?;
        let bound = self.selected_bound();
        let archived = self.selected_thread()?.archived_sequence.is_some();
        let palette = appearance::current(cx);
        let shortcut_picker = self.render_send_shortcut(window, cx);
        let shortcut_hint = self.chat_input.read(cx).send_shortcut().hint();
        let find_toggle =
            (bound.is_none() && !self.chat_find.open && self.can_open_find(cx)).then(|| {
                control(
                    palette,
                    "project-find-open",
                    if cfg!(target_os = "macos") {
                        "Find ⌘F".into()
                    } else {
                        "Find Ctrl+F".into()
                    },
                    &self.find_open_focus,
                    window,
                    cx,
                    |view, window, cx| {
                        view.open_find(window, cx);
                    },
                )
            });
        let find = self.chat_find.open.then(|| self.render_find(window, cx));
        let choices = (bound.is_none() && !archived).then(|| self.render_chat_choices(window, cx));
        let pending = self.chat.pending.is_some();
        let generated = self.session.is_generated_project_composer();
        let generated_thread_exhausted = self.generated_thread_exhausted();
        let can_send = !archived
            && (!generated_thread_exhausted || pending)
            && !self.stale
            && self.chat.initialized
            && !self.chat.loading
            && !self.chat.writing
            && !self.chat.saved_draft.open
            && self.chat.preference.read == ChoiceRead::Ready
            && self.chat.preference.active.is_none()
            && !self.busy;
        let send = (bound.map_or(can_send && !pending, |handoff| {
            !archived && !self.stale && handoff.can_send()
        }))
        .then(|| {
            control(
                palette,
                "project-chat-send",
                "Send".into(),
                &self.chat_send_focus,
                window,
                cx,
                |view, _, cx| view.send_chat(cx),
            )
        });
        let permission_demo = (bound.is_none()
            && !generated
            && can_send
            && !pending
            && self.chat.choice.allows_permission_demo())
        .then(|| {
            control(
                palette,
                "project-chat-permission-demo",
                "Send with permission demo".into(),
                &self.chat_demo_focus,
                window,
                cx,
                |view, _, cx| view.send_chat_with_preview(PreviewKind::Permission, cx),
            )
        });
        let plan_demo = (bound.is_none() && !generated && can_send && !pending).then(|| {
            control(
                palette,
                "project-chat-plan-demo",
                "Send with Preview Tasks".into(),
                &self.chat_plan_demo_focus,
                window,
                cx,
                |view, _, cx| view.send_chat_with_preview(PreviewKind::Plan, cx),
            )
        });
        let retry = (bound.is_none() && can_send && pending).then(|| {
            control(
                palette,
                "project-chat-retry",
                "Retry same message".into(),
                &self.chat_send_focus,
                window,
                cx,
                |view, _, cx| view.send_chat(cx),
            )
        });
        let check_status = (!archived && !self.stale)
            .then(|| RunKey::status_check(&self.chat))
            .flatten()
            .map(|key| {
                control(
                    palette,
                    "project-chat-check-status",
                    "Check run status".into(),
                    &self.chat_check_status_focus,
                    window,
                    cx,
                    move |view, _, cx| view.check_run_status(&key, cx),
                )
            });
        let recover = (bound.is_none() && !generated && !archived && !self.stale)
            .then(|| RunKey::status_check(&self.chat))
            .flatten()
            .map(|key| {
                control(
                    palette,
                    "project-chat-recover",
                    "Check saved history".into(),
                    &self.chat_reload_focus,
                    window,
                    cx,
                    move |view, _, cx| view.reload_chat_without_retrying(&key, cx),
                )
            });
        let stop = bound
            .map_or(
                self.chat.writing
                    && !self.chat.stop_pending
                    && self.chat.phase == Some(RunPhase::Running),
                |handoff| !archived && !self.stale && handoff.can_stop(),
            )
            .then(|| {
                control(
                    palette,
                    "project-chat-stop",
                    "Stop".into(),
                    &self.chat_stop_focus,
                    window,
                    cx,
                    |view, _, cx| {
                        if view.selected_bound().is_some() {
                            view.bound_action(BoundOp::Stop, cx);
                        } else {
                            view.stop_chat(cx);
                        }
                    },
                )
            });
        let bound_reads = bound
            .filter(|handoff| {
                !archived
                    && !self.stale
                    && !handoff.busy()
                    && matches!(
                        handoff.phase(),
                        BoundAttemptPhase::Unconfirmed
                            | BoundAttemptPhase::Running
                            | BoundAttemptPhase::Stopping
                    )
            })
            .map(|_| {
                [
                    control(
                        palette,
                        "bound-chat-status",
                        "Check run status".into(),
                        &self.chat_check_status_focus,
                        window,
                        cx,
                        |view, _, cx| view.bound_action(BoundOp::Status, cx),
                    ),
                    control(
                        palette,
                        "bound-chat-history",
                        "Check saved history".into(),
                        &self.chat_reload_focus,
                        window,
                        cx,
                        |view, _, cx| view.bound_action(BoundOp::History, cx),
                    ),
                ]
            });
        let bound_eligibility = bound
            .filter(|handoff| !archived && !self.stale && handoff.can_check_eligibility())
            .map(|_| {
                control(
                    palette,
                    "bound-chat-eligibility",
                    "Check if another message can be sent".into(),
                    &self.chat_check_status_focus,
                    window,
                    cx,
                    |view, _, cx| view.bound_action(BoundOp::Eligibility, cx),
                )
            });
        let history = (bound.is_none() && !self.chat.loading && !self.chat.writing && !pending)
            .then(|| {
                let older = self.chat.initialized
                    && self.chat.before.is_some()
                    && self.chat.turns.len() < MAX_SHOWN_TURNS;
                let error = self.chat.history_error.is_some();
                (older || error).then(|| {
                    control(
                        palette,
                        "project-chat-history",
                        if error {
                            "Retry history".into()
                        } else {
                            "Load older messages".into()
                        },
                        &self.chat_history_focus,
                        window,
                        cx,
                        move |view, _, cx| view.load_chat(older, cx),
                    )
                })
            })
            .flatten();
        let copy_conversation = self
            .saved_conversation(thread_id, self.chat.epoch)
            .map(|_| {
                let id = format!("project-copy-conversation:{thread_id}");
                let thread_id = thread_id.to_owned();
                let epoch = self.chat.epoch;
                let copied = self.chat_copy_feedback.is_active(&id);
                control(
                    palette,
                    SharedString::from(id),
                    if copied {
                        "Copied".into()
                    } else {
                        "Copy saved conversation".into()
                    },
                    &self.chat_copy_conversation_focus,
                    window,
                    cx,
                    move |view, _, cx| view.copy_saved_conversation(&thread_id, epoch, cx),
                )
            });
        let scroll_to_end = (!self.chat_find.open && !self.chat.turns.is_empty()).then(|| {
            let epoch = self.chat.epoch;
            control(
                palette,
                "project-chat-scroll-end",
                "Scroll to end".into(),
                &self.chat_end_focus,
                window,
                cx,
                move |view, _, cx| {
                    if view.chat.epoch == epoch && !view.chat_find.open {
                        view.chat.saved_message_target = None;
                        view.chat_scroll.scroll_to_bottom();
                        cx.notify();
                    }
                },
            )
        });
        let saved_target = self.current_saved_message_target();
        let saved_message_status = saved_target.filter(|target| !target.shown).map(|_| {
            if self.chat.loading {
                "Looking for the selected message in this history page…"
            } else if self.chat.history_error.is_some() {
                "Could not load the history page for the selected message."
            } else if self.chat.before.is_some() && self.chat.turns.len() < MAX_SHOWN_TURNS {
                "This message is not loaded. Use Load older messages to look for it."
            } else {
                "This message is not in the available history."
            }
        });
        let mut stored_rows = self
            .chat
            .turns
            .iter()
            .flat_map(|turn| {
                let choice = AcpChoice {
                    profile: turn.profile,
                    model: turn.model,
                    mode: turn.mode,
                };
                [MessageRole::User, MessageRole::Assistant].map(|role| {
                    let key = MessageKey::new(turn, role);
                    let row_id = key.feedback_id(thread_id);
                    let found = self
                        .chat_find
                        .matcher
                        .current()
                        .is_some_and(|hit| hit.message_id == row_id);
                    let selected =
                        saved_target.is_some_and(|target| target.shown && target.message == key);
                    let (label, body) = match role {
                        MessageRole::User => {
                            let matches =
                                self.chat_find.matcher.source_matches(&row_id, &turn.text);
                            ("You".to_owned(), find_message(&turn.text, matches, palette))
                        }
                        MessageRole::Assistant => (
                            if choice == AcpChoice::default() {
                                "Synthetic ACP".to_owned()
                            } else {
                                format!("Synthetic ACP · {}", choice.label())
                            },
                            div().child(crate::transcript_markup::render(&turn.reply, palette)),
                        ),
                    };
                    div()
                        .rounded_md()
                        .border_1()
                        .p_2()
                        .mb(px(if role == MessageRole::Assistant {
                            4.
                        } else {
                            0.
                        }))
                        .bg(rgb(palette.composer_surface))
                        .border_color(if found || selected {
                            rgb(palette.action)
                        } else {
                            rgba(0)
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(div().text_sm().text_color(rgb(palette.muted)).child(label))
                                .children(self.render_chat_copy(thread_id, turn, role, window, cx)),
                        )
                        .child(body)
                })
            })
            .collect::<Vec<_>>();
        for turn in bound.into_iter().flat_map(BoundComposerHandoff::turns) {
            stored_rows.extend(
                [
                    ("You", turn.text.as_str()),
                    ("Assistant", turn.reply.as_str()),
                ]
                .map(|(label, text)| {
                    div()
                        .rounded_md()
                        .p_2()
                        .bg(rgb(palette.composer_surface))
                        .child(div().text_sm().text_color(rgb(palette.muted)).child(label))
                        .child(text.to_owned())
                }),
            );
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_sm().text_color(rgb(palette.muted)).child(
                    if let Some(handoff) = bound {
                        handoff.notice()
                    } else { self.wire_preview.chat_notice().unwrap_or(if generated {
                        "Generated preview. Up to two turns per thread, including stopped turns. No real provider, account, or workspace access."
                    } else {
                        "Synthetic ACP preview. No real provider, account, or workspace access."
                    }) },
                ))
                .children((bound.is_none() && generated_thread_exhausted).then(|| {
                    let message = self.wire_preview.exhausted_notice();
                    div().text_sm().child(message)
                }))
                .children(
                    archived.then(|| div().text_sm().child("Archived threads are read-only.")),
                )
                .children(
                    self.chat
                        .loading
                        .then(|| div().text_sm().child("Loading transcript…")),
                )
                .children(
                    self.chat
                        .history_error
                        .map(|error| div().text_sm().text_color(rgb(palette.error)).child(error)),
                )
                .children(find_toggle)
                .children(find)
                .children(history)
                .children(copy_conversation)
                .children(
                    saved_message_status
                        .map(|status| div().text_sm().text_color(rgb(palette.muted)).child(status)),
                )
                .children(
                    (bound.is_none() && self.chat.initialized && self.chat.turns.is_empty()).then(|| {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("No messages yet.")
                    }),
                )
                .children((!stored_rows.is_empty()).then(|| {
                    div()
                        .id("project-chat-stored-scroll")
                        .max_h(px(
                            (f32::from(window.viewport_size().height) * 0.45).clamp(140., 480.)
                        ))
                        .overflow_y_scroll()
                        .track_scroll(&self.chat_scroll)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(stored_rows)
                }))
                .children(scroll_to_end.map(|button| div().flex().justify_center().child(button)))
                .children(
                    (!archived
                        && self.chat.writing
                        && !self.chat.stop_pending
                        && self.chat.phase == Some(RunPhase::Running))
                    .then(|| self.chat.plan.render(palette, self, window, cx))
                    .flatten(),
                )
                .children(bound.filter(|handoff| !self.stale && !archived && !handoff.prefix().is_empty()).map(|handoff| {
                    div().rounded_md().p_2().bg(rgb(palette.composer_surface))
                        .child(div().text_sm().text_color(rgb(palette.muted)).child("Live reply · not saved"))
                        .child(handoff.prefix().to_owned())
                }))
                .children(bound.and_then(|handoff| {
                    let notice = match handoff.phase() {
                        BoundAttemptPhase::Ready => return None,
                        BoundAttemptPhase::Unconfirmed if handoff.busy() => "Waiting for confirmation…",
                        BoundAttemptPhase::Unconfirmed => "Run not confirmed. Check status or history without resending.",
                        BoundAttemptPhase::Running => "Generating reply…",
                        BoundAttemptPhase::Stopping => "Stop requested. Waiting for confirmation…",
                        BoundAttemptPhase::Stopped => "Stopped. Your draft was kept.",
                        BoundAttemptPhase::Completed => "Reply saved.",
                        BoundAttemptPhase::CompletedUnavailable => "Reply saved but cannot be shown here. Your draft was kept.",
                    };
                    Some(div().text_sm().text_color(rgb(palette.muted)).child(notice))
                }))
                .children(self.chat.visible_partial().map(|text| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(palette.composer_surface))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("Live synthetic response · uncommitted"),
                        )
                        .child(text.to_owned())
                }))
                .children(
                    self.chat
                        .run_notice
                        .map(|notice| div().text_sm().text_color(rgb(palette.muted)).child(notice)),
                )
                .children(
                    (!archived)
                        .then(|| self.render_permission_prompt(window, cx))
                        .flatten(),
                )
                .children(choices)
                .children(
                    (bound.is_none() && !archived)
                        .then(|| self.render_saved_draft(window, cx))
                        .flatten(),
                )
                .children((!archived && (bound.is_some() || !generated_thread_exhausted)).then(|| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(self.chat_input.clone())
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(match bound {
                                    Some(handoff) if !handoff.can_send() => {
                                        handoff.composer_hint().to_owned()
                                    }
                                    None if !self.chat.turns.is_empty() => {
                                        format!("{shortcut_hint} · ↑ from empty recalls loaded prompts")
                                    }
                                    _ => shortcut_hint.to_owned(),
                                }),
                        )
                        .children(shortcut_picker)
                }))
                .children(
                    self.chat
                        .send_error
                        .map(|error| div().text_sm().text_color(rgb(palette.error)).child(error)),
                )
                .children(pending.then(|| {
                    div().text_sm().child(if self.chat.writing {
                        match self.chat.phase {
                            Some(RunPhase::Committing) => "Saving reply…",
                            _ if self.chat.stop_pending => {
                                "Stop requested. Waiting for confirmation…"
                            }
                            Some(RunPhase::Stopping) => "Stopping…",
                            Some(RunPhase::Running) if self.chat.permission.active.is_some() => {
                                "Waiting for your decision…"
                            }
                            Some(RunPhase::Running) if self.chat.visible_provider_acknowledgement() => {
                                "Preview provider acknowledged the prompt."
                            }
                            Some(RunPhase::Running) => "Generating synthetic reply…",
                            _ => "Starting synthetic run…",
                        }
                    } else {
                        "Run not confirmed. Check status without resending, or retry the same request ID."
                    })
                }))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(send)
                        .children(permission_demo)
                        .children(plan_demo)
                        .children(stop)
                        .children(check_status)
                        .children(bound_reads.into_iter().flatten())
                        .children(bound_eligibility)
                        .children(retry)
                        .children(recover),
                ),
        )
    }

    fn can_open_picker(&self, cx: &App) -> bool {
        !self.picker.open
            && self.snapshot.is_some()
            && !self.stale
            && !self.busy
            && !self.transcript_search_open
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.writing()
            && self.chat.preference.active.is_none()
            && self.chat.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_open_picker(cx) {
            return false;
        }
        self.thread_menu = None;
        self.project_scope_open = false;
        self.picker = CatalogPicker {
            open: true,
            return_focus: window.focused(cx),
            ..CatalogPicker::default()
        };
        self.picker_input
            .update(cx, |input, cx| input.set_draft("", cx));
        self.picker_input.read(cx).focus(window);
        cx.notify();
        true
    }

    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.picker.return_focus.take();
        self.picker = CatalogPicker::default();
        if let Some(focus) = focus {
            focus.focus(window);
        } else {
            self.picker_open_focus.focus(window);
        }
        cx.notify();
    }

    fn can_create_from_picker(&self) -> bool {
        self.can_edit()
            && !self.session.is_generated_project_composer()
            && !self.files_open
            && !self.providers_open
            && self.git_index.target().is_none()
    }

    fn change_picker_mode(
        &mut self,
        mode: PickerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.picker.open
            || self.picker.mode == mode
            || self.picker_input.read(cx).is_composing()
            || (mode == PickerMode::NewThreadIn && !self.can_create_from_picker())
        {
            return;
        }
        self.picker.mode = mode;
        self.picker.explicit_target = None;
        self.picker.presented = None;
        self.picker.scroll.scroll_to_item(0);
        self.picker_input.read(cx).focus(window);
        cx.notify();
    }

    fn picker_rows(&self, cx: &App) -> Vec<ResultRow> {
        self.snapshot
            .as_ref()
            .map(|snapshot| match self.picker.mode {
                PickerMode::Switch => project_picker::results(
                    snapshot,
                    self.picker_input.read(cx).draft(),
                    self.picker.include_archived,
                    self.selected_thread().map(|thread| thread.id.as_str()),
                ),
                PickerMode::NewThreadIn if self.can_create_from_picker() => {
                    project_picker::new_thread_targets(snapshot, self.picker_input.read(cx).draft())
                }
                PickerMode::NewThreadIn => Vec::new(),
            })
            .unwrap_or_default()
    }

    fn choose_picker(
        &mut self,
        clicked: Option<(&Rc<Presentation>, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.picker.open
            || self.picker_input.read(cx).is_composing()
            || (self.picker.mode == PickerMode::Switch && !self.picker_input.read(cx).can_send())
            || self.stale
            || self.busy
            || self.edit.is_some()
            || self.pending.is_some()
            || self.chat.writing
            || self.chat.saved_draft.writing()
            || self.chat.preference.active.is_some()
            || self.chat.pending.is_some()
            || self.chat_input.read(cx).is_composing()
        {
            return;
        }
        let Some(presented) = &self.picker.presented else {
            return;
        };
        if clicked.is_some_and(|(frame, _)| !Rc::ptr_eq(presented, frame)) {
            return;
        }
        let rows = self.picker_rows(cx);
        let Some(row) = presented.resolve(
            self.picker.mode,
            self.picker_input.read(cx).draft(),
            self.picker.include_archived,
            &rows,
            self.picker.explicit_target.as_ref(),
            clicked.map(|(_, index)| index),
        ) else {
            // A query, highlight or result changed before it was painted.
            cx.notify();
            return;
        };
        if self.picker.mode == PickerMode::NewThreadIn {
            let Some(edit) = self
                .snapshot
                .as_ref()
                .filter(|_| self.can_create_from_picker())
                .and_then(|snapshot| picker_thread_edit(snapshot, &row.target))
            else {
                return;
            };
            self.close_picker(window, cx);
            // Do not switch away from the current thread or submit anything.
            // Save separately uses the captured project, not later selection.
            self.edit(edit, window, cx);
            return;
        }
        let selection = match &row.target {
            Target::Project(id) => Selection::Project(id.clone()),
            Target::Thread(id) => Selection::Thread(id.clone()),
        };
        if !self.row_focus.contains_key(&selection) {
            return;
        }
        self.close_picker(window, cx);
        if row.current_thread {
            return;
        }
        self.select(selection, cx);
        self.reveal_and_scroll_selected_project();
        self.focus_catalog_selection(&self.picker_open_focus, window);
    }

    fn picker_keydown(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.picker.open {
            if picker_chord(event) && self.open_picker(window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        let composing = self.picker_input.read(cx).is_composing();
        if self.picker.mode == PickerMode::Switch
            && picker_find_chord(event, composing, self.can_route_to_find(cx))
        {
            // Close first so Find can return to what launched Quick Switch,
            // not the now unmounted picker input.
            self.close_picker(window, cx);
            self.open_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if composing {
            return;
        }
        let key = event.keystroke.key.as_str();
        let unmodified = event.keystroke.modifiers.number_of_modifiers() == 0;
        if picker_chord(event) || (key == "escape" && unmodified && !event.is_held) {
            self.close_picker(window, cx);
            cx.stop_propagation();
        } else if unmodified && matches!(key, "up" | "down") {
            let rows = self.picker_rows(cx);
            let up = key == "up";
            let position =
                project_picker::active_index(&rows, self.picker.explicit_target.as_ref())
                    .map_or_else(
                        || if up { rows.len().saturating_sub(1) } else { 0 },
                        |current| picker_step(current, rows.len(), up),
                    );
            if let Some(row) = rows.get(position) {
                self.picker.explicit_target = Some(row.target.clone());
                self.picker.scroll.scroll_to_item(position);
            }
            self.picker_input.read(cx).focus(window);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn render_picker(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let palette = appearance::current(cx);
        let query = self.picker_input.read(cx).draft().to_owned();
        let creating = self.picker.mode == PickerMode::NewThreadIn;
        let presented = Rc::new(Presentation::new(
            self.picker.mode,
            query.clone(),
            self.picker.include_archived,
            self.picker_rows(cx),
            self.picker.explicit_target.as_ref(),
        ));
        self.picker.presented = Some(Rc::clone(&presented));
        let empty = presented.rows().is_empty();
        let selected = presented.active();
        let results = presented
            .rows()
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, row)| {
                let active = Some(index) == selected;
                let color = if active {
                    palette.action_foreground
                } else {
                    palette.foreground
                };
                let muted = if active {
                    palette.action_foreground
                } else {
                    palette.muted
                };
                let is_project = matches!(row.target, Target::Project(_));
                let frame = Rc::clone(&presented);
                div()
                    .id(("catalog-picker-row", index))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(color))
                    .bg(rgb(if active {
                        palette.action
                    } else {
                        palette.composer_surface
                    }))
                    .child(
                        div()
                            .truncate()
                            .child(picker_highlight(row.title, &query, color)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .text_color(rgb(muted))
                            .children(row.detail.map(|title| {
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(picker_highlight(title, &query, color))
                            }))
                            .children(
                                row.archived
                                    .then(|| div().flex_shrink_0().child("Archived")),
                            )
                            .children(
                                row.current_thread
                                    .then(|| div().flex_shrink_0().child("Current thread")),
                            )
                            .children(is_project.then(|| div().child("Project"))),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.choose_picker(Some((&frame, index)), window, cx)
                    }))
            })
            .collect::<Vec<_>>();
        div()
            .size_full()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .flex()
            .items_start()
            .justify_center()
            .p_4()
            .child(
                div()
                    .w_full()
                    .max_w(px(560.))
                    .max_h(px((f32::from(window.viewport_size().height) - 32.).max(48.)))
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgba(palette.border_rgba))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(if creating {
                                "New thread in…"
                            } else {
                                "Quick Switch"
                            })
                            .child(control(
                                palette,
                                "catalog-picker-close",
                                "Close".into(),
                                &self.picker_close_focus,
                                window,
                                cx,
                                |view, window, cx| {
                                    if !view.picker_input.read(cx).is_composing() {
                                        view.close_picker(window, cx);
                                    }
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .child(self.picker_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .children((!creating).then(|| {
                                control(
                                    palette,
                                    "catalog-picker-archived",
                                    if self.picker.include_archived {
                                        "Include archived: On".into()
                                    } else {
                                        "Include archived: Off".into()
                                    },
                                    &self.picker_filter_focus,
                                    window,
                                    cx,
                                    |view, window, cx| {
                                        if view.picker_input.read(cx).is_composing() {
                                            return;
                                        }
                                        view.picker.include_archived =
                                            !view.picker.include_archived;
                                        view.picker.explicit_target = None;
                                        view.picker.scroll.scroll_to_item(0);
                                        view.picker_input.read(cx).focus(window);
                                        cx.notify();
                                    },
                                )
                            }))
                            .children((creating || self.can_create_from_picker()).then(|| {
                                let next = if creating {
                                    PickerMode::Switch
                                } else {
                                    PickerMode::NewThreadIn
                                };
                                control(
                                    palette,
                                    "catalog-picker-mode",
                                    if creating {
                                        "Back to Quick Switch".into()
                                    } else {
                                        "New thread in…".into()
                                    },
                                    &self.picker_mode_focus,
                                    window,
                                    cx,
                                    move |view, window, cx| {
                                        view.change_picker_mode(next, window, cx)
                                    },
                                )
                            }))
                            .child(div().text_xs().text_color(rgb(palette.muted)).child(
                                if creating {
                                    "Search projects · Select one to enter a thread title"
                                } else {
                                    "↑ ↓ to move · Enter to select · Esc to close"
                                },
                            ))
                            .children((!creating && self.can_route_to_find(cx)).then(|| {
                                div().text_xs().text_color(rgb(palette.muted)).child(
                                    if cfg!(target_os = "macos") {
                                        "⌘F to find in current thread"
                                    } else {
                                        "Ctrl+F to find in current thread"
                                    },
                                )
                            })),
                    )
                    .children(empty.then(|| {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(if creating {
                                "No matching projects."
                            } else {
                                "No matching projects or threads."
                            })
                    }))
                    .child(
                        div()
                            .id("catalog-picker-results")
                            .min_h_0()
                            .max_h(px(400.))
                            .overflow_y_scroll()
                            .track_scroll(&self.picker.scroll)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(results),
                    ),
            )
    }

    fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        let previous = self.current_history_entry();
        if self.set_selection(selection, cx) {
            self.record_history_visit(previous);
        }
    }

    fn set_selection(&mut self, selection: Selection, cx: &mut Context<Self>) -> bool {
        if self.git_index.target().is_none()
            && !self.transcript_search_open
            && !self.busy
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.writing()
            && self.chat.preference.active.is_none()
            && self.chat.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
            && !self.picker.open
            && self.row_focus.contains_key(&selection)
        {
            if self.selection.as_ref() != Some(&selection) {
                self.copied_project_id = None;
                if let Some(entry) = self
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| history_entry(snapshot, &selection))
                {
                    let owner = match entry {
                        HistoryEntry::Project(id) => id,
                        HistoryEntry::Thread { project, .. } => project,
                    };
                    self.project_scope.reveal_route(&owner);
                }
            }
            self.thread_menu = None;
            self.project_scope_open = false;
            self.selection = Some(selection);
            self.sync_chat(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    fn history_enabled(&self) -> bool {
        self.bound_handoff.is_none() && !self.session.is_generated_project_composer()
    }

    fn current_history_entry(&self) -> Option<HistoryEntry> {
        if !self.history_enabled() || self.stale {
            return None;
        }
        history_entry(self.snapshot.as_ref()?, self.selection.as_ref()?)
    }

    fn record_history_visit(&mut self, previous: Option<HistoryEntry>) {
        if let Some(current) = self.current_history_entry() {
            self.navigation_history.visit(previous, current);
        }
    }

    fn history_destination(
        &self,
        direction: HistoryDirection,
        cx: &App,
    ) -> Option<(usize, &HistoryEntry)> {
        if !self.history_enabled()
            || !self.can_open_picker(cx)
            || !self.can_toggle_sidebar(cx)
            || self.chat.saved_draft.open
        {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        self.navigation_history.target(direction, |entry| {
            history_selection(snapshot, entry).is_some_and(|selection| {
                self.selection.as_ref() != Some(&selection)
                    && self.row_focus.contains_key(&selection)
            })
        })
    }

    fn navigate_history(
        &mut self,
        direction: HistoryDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((position, entry)) = self.history_destination(direction, cx) else {
            return false;
        };
        let entry = entry.clone();
        let Some(selection) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| history_selection(snapshot, &entry))
        else {
            return false;
        };
        if !self.set_selection(selection, cx) {
            return false;
        }
        self.navigation_history.confirm(position, &entry);
        if let HistoryEntry::Project(id) = &entry {
            if self.sidebar_visible
                && let Some(index) = self.catalog_rows(true).iter().position(
                    |row| matches!(row, CatalogRow::Project(project) if &project.id == id),
                )
            {
                self.sidebar_scroll.scroll_to_item(index);
            }
        } else {
            self.reveal_and_scroll_selected_project();
        }
        self.focus_catalog_selection(&self.picker_open_focus, window);
        true
    }

    fn history_control(
        &self,
        direction: HistoryDirection,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let palette = appearance::current(cx);
        let (id, label, focus) = match direction {
            HistoryDirection::Back => ("catalog-history-back", "← Back", &self.history_back_focus),
            HistoryDirection::Forward => (
                "catalog-history-forward",
                "Forward →",
                &self.history_forward_focus,
            ),
        };
        if self.history_destination(direction, cx).is_some() {
            control(
                palette,
                id,
                label.into(),
                focus,
                window,
                cx,
                move |view, window, cx| {
                    view.navigate_history(direction, window, cx);
                },
            )
            .into_any_element()
        } else {
            div()
                .border_1()
                .border_color(rgba(0))
                .px_2()
                .py_1()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(label)
                .into_any_element()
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

    fn catalog_rows(&self, visible_only: bool) -> Vec<CatalogRow<'_>> {
        self.snapshot.as_ref().map_or_else(Vec::new, |snapshot| {
            let mut rows = catalog_rows(
                snapshot,
                |project| {
                    self.project_scope.contains(project)
                        && (!visible_only || !self.collapsed_projects.contains(project))
                },
                |project| self.project_pin_rank(project),
                |project| self.thread_pins.groups(snapshot, project),
                |project| visible_only.then(|| self.full_project_previews.contains(project)),
                self.selected_thread().map(|thread| thread.id.as_str()),
            );
            filter_scope_headers(&mut rows, &self.project_scope);
            rows
        })
    }

    fn can_filter_projects(&self, cx: &App) -> bool {
        self.history_enabled()
            && self.sidebar_visible
            && !self.project_scope_rows.is_empty()
            && self.can_open_picker(cx)
            && self.can_toggle_sidebar(cx)
            && !self.chat.saved_draft.open
    }

    fn close_project_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.project_scope_open = false;
        self.project_scope_trigger.focus(window);
        cx.notify();
    }

    fn apply_project_scope(
        &mut self,
        project_id: Option<&str>,
        toggle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.project_scope_open || !self.can_filter_projects(cx) {
            return;
        }
        match project_id {
            None => self.project_scope.all(),
            Some(id) if self.project_scope_rows.contains_key(id) => {
                self.project_scope.choose(id, toggle)
            }
            Some(_) => return,
        }
        // A scope change does not change selection, history, or chat.
        self.sidebar_scroll = ScrollHandle::new();
        self.scroll_to_selected_thread_if_visible();
        if toggle {
            cx.notify();
        } else {
            self.close_project_scope(window, cx);
        }
    }

    fn render_project_scope(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let palette = appearance::current(cx);
        let label = match self.project_scope.len() {
            0 => "All projects".into(),
            1 => self
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .projects
                        .iter()
                        .find(|project| self.project_scope.chosen(&project.id))
                })
                .map_or_else(
                    || "Filtered project".into(),
                    |project| project.title.clone(),
                ),
            count => format!("{count} projects"),
        };
        let toggle = control(
            palette,
            "native-project-scope",
            format!("Project filter: {label}").into(),
            &self.project_scope_trigger,
            window,
            cx,
            |view, window, cx| {
                if view.project_scope_open {
                    view.close_project_scope(window, cx);
                } else if view.can_filter_projects(cx) {
                    view.thread_menu = None;
                    view.project_scope_open = true;
                    view.project_scope_all.focus(window);
                    cx.notify();
                }
            },
        )
        .truncate();
        let mut panel = div().px_2().pb_2().flex().flex_col().gap_1().child(toggle);
        if !self.project_scope_open {
            return panel;
        }
        let all_label = if self.project_scope.len() == 0 {
            "✓ All projects"
        } else {
            "All projects"
        };
        let mut options = div()
            .id("native-project-scope-options")
            .flex()
            .flex_col()
            .min_h_0()
            .max_h(px(220.))
            .overflow_y_scroll()
            .gap_1()
            .child(control(
                palette,
                "native-project-scope-all",
                all_label.into(),
                &self.project_scope_all,
                window,
                cx,
                |view, window, cx| {
                    view.apply_project_scope(None, false, window, cx);
                },
            ));
        if let Some(snapshot) = &self.snapshot {
            for project in &snapshot.projects {
                let id = project.id.clone();
                let key_id = id.clone();
                let focus = &self.project_scope_rows[&id];
                let key_focus = focus.clone();
                let label = if self.project_scope.chosen(&id) {
                    format!("✓ {}", project.title)
                } else {
                    project.title.clone()
                };
                options = options.child(
                    control(
                        palette,
                        SharedString::from(format!("native-project-scope-{id}")),
                        label.into(),
                        focus,
                        window,
                        cx,
                        move |view, window, cx| {
                            view.apply_project_scope(Some(&id), false, window, cx)
                        },
                    )
                    .truncate()
                    .on_key_down(cx.listener(
                        move |view, event: &KeyDownEvent, window, cx| {
                            let mods = event.keystroke.modifiers;
                            if key_focus.is_focused(window)
                                && !event.is_held
                                && event.keystroke.key == "enter"
                                && mods.shift
                                && mods.number_of_modifiers() == 1
                            {
                                view.apply_project_scope(Some(&key_id), true, window, cx);
                                cx.stop_propagation();
                            }
                        },
                    )),
                );
            }
        }
        panel = panel.child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child("Shift+Enter toggles a project"),
        );
        panel.child(options)
    }

    fn toggle_project_preview(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.sidebar_visible
            || !self.can_toggle_sidebar(cx)
            || self.transcript_search_open
            || self.chat.saved_draft.open
            || self.collapsed_projects.contains(id)
            || !self.project_preview_focus.contains_key(id)
        {
            return;
        }
        if !self.full_project_previews.remove(id) {
            self.full_project_previews.insert(id.to_owned());
        }
        cx.notify();
    }

    fn toggle_project_disclosure(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.sidebar_visible
            || !self.can_toggle_sidebar(cx)
            || self.transcript_search_open
            || self.chat.saved_draft.open
            || !self.project_disclosure_focus.contains_key(id)
        {
            return;
        }
        if !self.collapsed_projects.remove(id) {
            self.collapsed_projects.insert(id.to_owned());
        }
        cx.notify();
    }

    fn scroll_to_selected_thread_if_visible(&self) {
        if !self.sidebar_visible || self.stale {
            return;
        }
        if let Some(thread) = self.selected_thread()
            && let Some(index) = catalog_thread_reveal_index(
                &self.catalog_rows(true),
                &thread.project_id,
                &thread.id,
            )
        {
            // ScrollHandle applies the default nearest strategy at prepaint,
            // after the newly visible sidebar has real row bounds.
            self.sidebar_scroll.scroll_to_item(index);
        }
    }

    fn reveal_and_scroll_selected_project(&mut self) {
        let Some(project_id) = self
            .selected_thread()
            .map(|thread| thread.project_id.clone())
        else {
            return;
        };
        self.collapsed_projects.remove(&project_id);
        self.scroll_to_selected_thread_if_visible();
    }

    fn navigate_thread_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (previous, jump) = (thread_step_chord(event), thread_jump_chord(event));
        if previous.is_none() && jump.is_none() {
            return false;
        }
        if !self.can_open_picker(cx) || !self.can_toggle_sidebar(cx) || self.chat.saved_draft.open {
            return false;
        }
        let candidate = {
            let rows = self.catalog_rows(false);
            let current = self.selected_thread().map(|thread| thread.id.as_str());
            let candidate = if let Some(previous) = previous {
                adjacent_catalog_thread(&rows, current, previous)
            } else {
                jump.and_then(|index| active_catalog_threads(&rows).nth(index))
            };
            candidate.map(|(_, thread)| Selection::Thread(thread.id.clone()))
        };
        let Some(selection) = candidate else {
            return false;
        };
        if self.selection.as_ref() != Some(&selection) {
            self.select(selection.clone(), cx);
        }
        if self.selection.as_ref() != Some(&selection) {
            return false;
        }
        self.reveal_and_scroll_selected_project();
        self.focus_catalog_selection(&self.picker_open_focus, window);
        true
    }

    fn can_use_thread_menu(&self, cx: &App) -> bool {
        self.history_enabled()
            && self.sidebar_visible
            && self.can_open_picker(cx)
            && self.can_toggle_sidebar(cx)
            && !self.chat.saved_draft.open
    }

    fn visible_thread_menu_id(&self, target: &HistoryEntry, cx: &App) -> Option<&str> {
        if !self.can_use_thread_menu(cx) {
            return None;
        }
        let id = thread_menu_clipboard_id(self.snapshot.as_ref()?, target)?;
        self.catalog_rows(true)
            .iter()
            .any(|row| matches!(row, CatalogRow::Thread(thread, _) if thread.id == id))
            .then_some(id)
    }

    fn open_thread_menu(
        &mut self,
        target: &HistoryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.visible_thread_menu_id(target, cx).is_none() {
            return false;
        }
        self.thread_menu = Some(target.clone());
        self.thread_menu_focus.focus(window);
        cx.notify();
        true
    }

    fn dismiss_thread_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.thread_menu.take() else {
            return false;
        };
        if let Some(id) = self.visible_thread_menu_id(&target, cx)
            && let Some(focus) = self.row_focus.get(&Selection::Thread(id.into()))
        {
            focus.focus(window);
        }
        cx.notify();
        true
    }

    fn thread_row_with_menu(
        &self,
        thread: &project_data::Thread,
        title: &str,
        jump_number: Option<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let selection = Selection::Thread(thread.id.clone());
        let palette = appearance::current(cx);
        let row = self
            .row(selection.clone(), title, window, cx)
            .when(jump_number.is_some(), |row| {
                row.flex().items_center().justify_between().gap_2()
            })
            .children(jump_number.map(|number| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(palette.sidebar_muted))
                    .child(if cfg!(target_os = "macos") {
                        format!("⌘{number}")
                    } else {
                        format!("Ctrl+{number}")
                    })
            }));
        if !self.can_use_thread_menu(cx) {
            return row.into_any_element();
        }
        let target = HistoryEntry::Thread {
            project: thread.project_id.clone(),
            id: thread.id.clone(),
        };
        let mouse_target = target.clone();
        let key_target = target.clone();
        let row_focus = self.row_focus[&selection].clone();
        let row = row
            .tooltip(|_, cx| cx.new(|_| ThreadRowMenuHint).into())
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |view, _, window, cx| {
                    if view.open_thread_menu(&mouse_target, window, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                let mods = event.keystroke.modifiers;
                if row_focus.is_focused(window)
                    && thread_menu_key(
                        &event.keystroke.key,
                        mods.shift,
                        mods.number_of_modifiers(),
                        event.is_held,
                    )
                    && view.open_thread_menu(&key_target, window, cx)
                {
                    cx.stop_propagation();
                }
            }));
        if self.thread_menu.as_ref() != Some(&target) {
            return row.into_any_element();
        }
        let palette = appearance::current(cx);
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(row)
            .child(
                control(
                    palette,
                    "native-thread-row-menu-copy-id",
                    "Copy thread ID".into(),
                    &self.thread_menu_focus,
                    window,
                    cx,
                    move |view, window, cx| {
                        if view.thread_menu.as_ref() != Some(&target) {
                            return;
                        }
                        if let Some(id) = view.visible_thread_menu_id(&target, cx) {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(id.into()));
                        }
                        view.dismiss_thread_menu(window, cx);
                    },
                )
                .on_mouse_down_out(cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                    if event.button == gpui::MouseButton::Left && view.thread_menu.take().is_some()
                    {
                        cx.notify();
                    }
                }))
                .ml(px(20.)),
            )
            .into_any_element()
    }

    fn jump_hint_context(&self, window: &Window, cx: &App) -> bool {
        let modifiers = window.modifiers();
        window.is_window_active()
            && modifiers.secondary()
            && modifiers.number_of_modifiers() == 1
            && self.sidebar_visible
            && self.history_enabled()
            && self.can_open_picker(cx)
            && self.can_toggle_sidebar(cx)
            && !self.chat.saved_draft.open
            && !self.project_scope_open
            && self.thread_menu.is_none()
    }

    fn update_jump_hints(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let holding = self.jump_hint_context(window, cx);
        match self.jump_hint_hold.set(holding) {
            project_jump_hints::Change::None => {}
            project_jump_hints::Change::Cancel => {
                self.jump_hint_task = None;
                cx.notify();
            }
            project_jump_hints::Change::Wait(generation) => {
                let delay = cx
                    .background_executor()
                    .timer(Duration::from_millis(project_jump_hints::DELAY_MS));
                self.jump_hint_task = Some(cx.spawn_in(window, async move |view, cx| {
                    delay.await;
                    let _ = view.update_in(cx, |view, window, cx| {
                        if view.jump_hint_context(window, cx) {
                            if view.jump_hint_hold.finish(generation) {
                                cx.notify();
                            }
                        } else {
                            view.jump_hint_hold.set(false);
                        }
                    });
                }));
            }
        }
    }

    fn list(&self, window: &Window, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let palette = appearance::current(cx);
        let hints = (self.jump_hint_hold.visible() && self.jump_hint_context(window, cx))
            .then(|| numbered_catalog_threads(&self.catalog_rows(false)));
        self.catalog_rows(true)
            .into_iter()
            .map(|row| match row {
                CatalogRow::Project(project) => {
                    let expanded = !self.collapsed_projects.contains(&project.id);
                    let id = project.id.clone();
                    let pinned_title = self
                        .project_pin_rank(&id)
                        .map(|_| format!("{} (pinned)", project.title));
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .min_w_0()
                        .child(
                            control(
                                palette,
                                SharedString::from(format!(
                                    "native-catalog-project-disclosure-{id}"
                                )),
                                if expanded { "▾" } else { "▸" }.into(),
                                &self.project_disclosure_focus[&id],
                                window,
                                cx,
                                move |view, _, cx| view.toggle_project_disclosure(&id, cx),
                            )
                            .flex_shrink_0(),
                        )
                        .child(div().flex_1().min_w_0().child(self.row(
                            Selection::Project(project.id.clone()),
                            pinned_title.as_deref().unwrap_or(&project.title),
                            window,
                            cx,
                        )))
                        .into_any_element()
                }
                CatalogRow::Heading(title) => div()
                    .pl(px(20.))
                    .pt_1()
                    .text_xs()
                    .text_color(rgb(palette.sidebar_muted))
                    .child(title)
                    .into_any_element(),
                CatalogRow::ProjectPreview(project_id, hidden_count, showing_all) => {
                    let action_project_id = project_id.to_owned();
                    control(
                        palette,
                        SharedString::from(format!("native-catalog-project-preview-{project_id}")),
                        if showing_all {
                            "Show less".into()
                        } else {
                            format!("Show {hidden_count} more").into()
                        },
                        &self.project_preview_focus[project_id],
                        window,
                        cx,
                        move |view, _, cx| view.toggle_project_preview(&action_project_id, cx),
                    )
                    .pl(px(20.))
                    .w_full()
                    .into_any_element()
                }
                CatalogRow::Thread(thread, dormant_pin) => {
                    let archived_title = dormant_pin.then(|| format!("{} (pinned)", thread.title));
                    self.thread_row_with_menu(
                        thread,
                        archived_title.as_deref().unwrap_or(&thread.title),
                        hints
                            .as_ref()
                            .and_then(|hints| hints.get(&thread.id))
                            .copied(),
                        window,
                        cx,
                    )
                }
            })
            .collect()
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

// GPUI offsets become negative as the viewport moves down. Never override
// a reader looking at history or an explicit Find target on refresh.
fn follow_refreshed_chat(older: bool, finding: bool, empty: bool, offset: f32, max: f32) -> bool {
    !older && !finding && (empty || max + offset <= 24.0)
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

const SIDEBAR_RAIL: f32 = 7.;
const SIDEBAR_DEFAULT_WIDTH: f32 = sidebar_width_pref::DEFAULT_WIDTH;

fn native_sidebar_width_limits(viewport: f32) -> (f32, f32) {
    sidebar_width_pref::effective_limits(viewport, SIDEBAR_RAIL)
}

struct SidebarResizeDrag {
    owner: gpui::EntityId,
    epoch: u64,
    offset: Cell<Option<f32>>,
}

struct SidebarResizeHint(bool);

struct ThreadRowMenuHint;

impl Render for ThreadRowMenuHint {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        div()
            .rounded_md()
            .px_2()
            .py_1()
            .text_xs()
            .bg(rgb(palette.composer_surface))
            .text_color(rgb(palette.foreground))
            .child("Thread actions: right-click or Shift+F10")
    }
}

impl Render for SidebarResizeHint {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        div().when(self.0, |tip| {
            tip.rounded_md()
                .px_2()
                .py_1()
                .text_xs()
                .bg(rgb(palette.composer_surface))
                .text_color(rgb(palette.foreground))
                .child("Resize sidebar (Left/Right, Home/End); double-click to reset")
        })
    }
}

impl ProjectView {
    fn focus_catalog_selection(&self, visible_fallback: &FocusHandle, window: &mut Window) {
        let focus = if self.sidebar_visible {
            self.selection
                .as_ref()
                .and_then(|item| {
                    if let Some(thread) = self.selected_thread()
                        && self.collapsed_projects.contains(&thread.project_id)
                    {
                        return self.project_disclosure_focus.get(&thread.project_id);
                    }
                    self.row_focus.get(item)
                })
                .unwrap_or(visible_fallback)
        } else {
            &self.sidebar_toggle_focus
        };
        focus.focus(window);
    }

    fn can_toggle_sidebar(&self, cx: &App) -> bool {
        SidebarRoute {
            picker: self.picker.open,
            files: self.files_open || self.providers_open || self.git_index.target().is_some(),
            find: self.chat_find.open,
            composing: self.input.read(cx).is_composing()
                || self.chat_input.read(cx).is_composing()
                || self.find_input.read(cx).is_composing()
                || self.picker_input.read(cx).is_composing(),
        }
        .allowed()
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_toggle_sidebar(cx) {
            return false;
        }
        self.thread_menu = None;
        self.project_scope_open = false;
        let focus = sidebar_focus_transition(
            self.sidebar_visible,
            self.sidebar_focus.contains_focused(window, cx)
                || self.sidebar_resize_focus.is_focused(window),
            self.sidebar_toggle_focus.is_focused(window),
        );
        self.finish_sidebar_drag();
        self.sidebar_visible = !self.sidebar_visible;
        self.sidebar_resize_epoch = self.sidebar_resize_epoch.wrapping_add(1);
        if self.sidebar_visible && self.history_enabled() {
            // Reopening does not widen the visible scope or recalculate
            // selection, unlike navigating to a different saved thread.
            self.scroll_to_selected_thread_if_visible();
        }
        match focus {
            SidebarFocusTransition::Keep => {}
            SidebarFocusTransition::ToToggle => self.sidebar_toggle_focus.focus(window),
            SidebarFocusTransition::ToSelection => {
                self.focus_catalog_selection(&self.sidebar_toggle_focus, window);
            }
        }
        cx.notify();
        true
    }

    fn save_sidebar_width(&mut self) {
        self.sidebar_resize_dirty = false;
        if let Some(pref) = &self.sidebar_width_pref {
            let _ = pref.save(self.sidebar_width);
        }
    }

    fn finish_sidebar_drag(&mut self) {
        if self.sidebar_resize_dirty {
            self.save_sidebar_width();
        }
    }

    fn render_sidebar_resize(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = appearance::current(cx);
        div()
            .id("native-catalog-sidebar-resize")
            .track_focus(&self.sidebar_resize_focus)
            .tab_stop(true)
            .w(px(SIDEBAR_RAIL))
            .h_full()
            .flex_shrink_0()
            .cursor_ew_resize()
            .border_l_1()
            .border_color(rgba(palette.border_rgba))
            .when(self.sidebar_resize_focus.is_focused(window), |rail| {
                rail.bg(rgba(palette.selection_rgba))
            })
            .hover(|rail| rail.bg(rgba(palette.selection_rgba)))
            .tooltip(|_, cx| cx.new(|_| SidebarResizeHint(true)).into())
            .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
                view.sidebar_resize_focus.focus(window);
                if event.click_count() == 2 && view.sidebar_visible && view.can_toggle_sidebar(cx) {
                    view.sidebar_width = SIDEBAR_DEFAULT_WIDTH;
                    view.sidebar_resize_epoch = view.sidebar_resize_epoch.wrapping_add(1);
                    view.save_sidebar_width();
                    cx.notify();
                }
            }))
            .capture_any_mouse_up(cx.listener(|view, event: &gpui::MouseUpEvent, _, _| {
                if event.button == gpui::MouseButton::Left {
                    view.finish_sidebar_drag();
                }
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !view.sidebar_visible
                    || !view.sidebar_resize_focus.is_focused(window)
                    || !view.can_toggle_sidebar(cx)
                    || event.keystroke.modifiers.number_of_modifiers() != 0
                {
                    return;
                }
                let (min, max) =
                    native_sidebar_width_limits(f32::from(window.viewport_size().width));
                let current = view.sidebar_width.clamp(min, max);
                let width = match event.keystroke.key.as_str() {
                    "left" => (current - 16.).max(min),
                    "right" => (current + 16.).min(max),
                    "home" => min,
                    "end" => max,
                    _ => return,
                };
                if width != current {
                    view.sidebar_width = width;
                    view.save_sidebar_width();
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_drag(
                SidebarResizeDrag {
                    owner: cx.entity_id(),
                    epoch: self.sidebar_resize_epoch,
                    offset: Cell::new(None),
                },
                |drag, offset, _, cx| {
                    drag.offset.set(Some(f32::from(offset.x)));
                    cx.new(|_| SidebarResizeHint(false))
                },
            )
            .on_drag_move(cx.listener(
                |view, event: &gpui::DragMoveEvent<SidebarResizeDrag>, window, cx| {
                    let drag = event.drag(cx);
                    if !view.sidebar_visible
                        || !view.can_toggle_sidebar(cx)
                        || drag.owner != cx.entity_id()
                        || drag.epoch != view.sidebar_resize_epoch
                    {
                        return;
                    }
                    let Some(offset) = drag.offset.get() else {
                        return;
                    };
                    let (min, max) =
                        native_sidebar_width_limits(f32::from(window.viewport_size().width));
                    let proposed = f32::from(event.event.position.x) - offset;
                    if !proposed.is_finite() {
                        return;
                    }
                    let width = proposed.clamp(min, max);
                    if width != view.sidebar_width.clamp(min, max) {
                        view.sidebar_width = width;
                        view.sidebar_resize_dirty = true;
                        cx.notify();
                    }
                },
            ))
            .into_any_element()
    }

    fn can_open_providers(&self, cx: &App) -> bool {
        self.providers.is_some()
            && !self.providers_open
            && !self.files_open
            && self.git_index.target().is_none()
            && !self.picker.open
            && !self.chat_find.open
            && !self.busy
            && !self.transcript_search_open
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.open
            && self.chat.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
            && !self.input.read(cx).is_composing()
    }

    fn open_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_providers(cx) {
            return;
        }
        if let Some(providers) = &self.providers {
            self.providers_open = true;
            providers.update(cx, |providers, cx| providers.open(window, cx));
            cx.notify();
        }
    }

    fn close_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.providers_open {
            return;
        }
        self.providers_open = false;
        if let Some(providers) = &self.providers {
            providers.update(cx, |providers, cx| providers.close(cx));
        }
        self.providers_focus.focus(window);
        cx.notify();
    }

    fn can_open_files(&self, cx: &App) -> bool {
        self.approved_files.is_some()
            && files_scope_matches(
                self.approved_files_project.as_deref(),
                self.selected_project(),
            )
            && !self.stale
            && !self.files_open
            && !self.providers_open
            && self.git_index.target().is_none()
            && !self.picker.open
            && !self.chat_find.open
            && !self.busy
            && !self.transcript_search_open
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.open
            && self.chat.pending.is_none()
            && !self.chat_input.read(cx).is_composing()
    }

    fn open_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_files_with_search(false, window, cx);
    }

    fn open_files_with_search(
        &mut self,
        search: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_open_files(cx) || (search && self.bound_handoff.is_some()) {
            return false;
        }
        let Some(files) = &self.approved_files else {
            return false;
        };
        self.files_open = true;
        files.update(cx, |files, cx| files.open(search, window, cx));
        cx.notify();
        true
    }

    fn close_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.files_open {
            return;
        }
        self.files_open = false;
        if let Some(files) = &self.approved_files {
            files.update(cx, |files, cx| files.close(cx));
        }
        self.files_focus.focus(window);
        cx.notify();
    }

    fn known_git_selection(&self) -> Option<&str> {
        if self.bound_handoff.is_some() || !self.git_index_enabled || self.stale {
            return None;
        }
        let selected = self.selected_project()?;
        self.snapshot
            .as_ref()?
            .projects
            .iter()
            .any(|project| project.id == selected)
            .then_some(selected)
    }

    fn can_open_git(&self, cx: &App) -> bool {
        self.known_git_selection().is_some()
            && self.git_index.target().is_none()
            && !self.picker.open
            && !self.files_open
            && !self.providers_open
            && !self.chat_find.open
            && !self.busy
            && !self.transcript_search_open
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.chat.writing
            && !self.chat.saved_draft.open
            && self.chat.pending.is_none()
            && !self.input.read(cx).is_composing()
            && !self.chat_input.read(cx).is_composing()
    }

    fn open_git(&mut self, expected: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_git(cx) || self.known_git_selection() != Some(expected) {
            return;
        }
        self.clear_git_filter(cx);
        self.git_head.close();
        self.git_filter.read(cx).focus(window);
        self.load_git(expected.to_owned(), cx);
    }

    fn reload_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.git_index.target() else {
            return;
        };
        if self.known_git_selection() != Some(target)
            || self.git_filter.read(cx).is_composing()
            || matches!(self.git_index.state, project_git_view::State::Loading)
        {
            return;
        }
        self.git_filter.read(cx).focus(window);
        self.load_git(target.to_owned(), cx);
    }

    fn load_git(&mut self, target: String, cx: &mut Context<Self>) {
        let request = self.git_index.start(target.clone());
        let session = self.session.clone();
        let load = cx
            .background_executor()
            .spawn(async move { session.project_git_inventory(&target) });
        cx.spawn(async move |view, cx| {
            let result = load.await;
            let _ = view.update(cx, |view, cx| {
                let selected = view.known_git_selection().map(str::to_owned);
                if view
                    .git_index
                    .applies(&request, selected.as_deref(), result)
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn read_git_head(&mut self, expected: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.git_head_enabled
            || self.git_index.target() != Some(expected)
            || self.known_git_selection() != Some(expected)
            || self.git_filter.read(cx).is_composing()
            || self.git_head.loading()
        {
            return;
        }
        let Some(request) = self.git_head.start(expected.to_owned()) else {
            return;
        };
        self.git_head_focus.focus(window);
        let session = self.session.clone();
        let project = request.project_id.clone();
        let load = cx
            .background_executor()
            .spawn(async move { session.project_git_head(&project) });
        cx.spawn(async move |view, cx| {
            let result = load.await;
            let _ = view.update(cx, |view, cx| {
                let selected = view.known_git_selection().map(str::to_owned);
                if view.git_index.target() == selected.as_deref()
                    && view.git_head.applies(&request, selected.as_deref(), result)
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn close_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.git_index.target().is_some();
        self.git_index.close();
        self.git_head.close();
        self.clear_git_filter(cx);
        if visible && self.can_open_git(cx) {
            self.git_open_focus.focus(window);
        } else {
            self.sidebar_toggle_focus.focus(window);
        }
        cx.notify();
    }

    fn clear_git_filter(&mut self, cx: &mut Context<Self>) {
        self.git_index.filter = project_git_view::Filter::default();
        self.git_filter
            .update(cx, |input, cx| input.set_draft("", cx));
        cx.notify();
    }

    fn render_git(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = appearance::current(cx);
        let title = self.snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .projects
                .iter()
                .find(|project| Some(project.id.as_str()) == self.git_index.target())
        });
        let retry = match self.git_index.state {
            project_git_view::State::Error(_) => Some("Retry"),
            project_git_view::State::Loaded(_) => Some("Refresh"),
            _ => None,
        };
        div()
            .id("native-project-git-index")
            .size_full()
            .min_h_0()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .child(
                div().flex().items_center().flex_wrap().gap_2()
                    .child(control(
                        palette, "native-project-git-close", "Back to projects".into(),
                        &self.git_close_focus, window, cx,
                        |view, window, cx| view.close_git(window, cx),
                    ))
                    .child("Git Index")
                    .children(retry.map(|label| control(
                        palette, "native-project-git-refresh", label.into(),
                        &self.git_refresh_focus, window, cx,
                        |view, window, cx| view.reload_git(window, cx),
                    ))),
            )
            .children(title.map(|project| div().text_sm().child(project.title.clone())))
            .children(self.git_head_enabled.then(|| {
                let target = self.git_index.target().unwrap_or_default().to_owned();
                div().flex().items_center().flex_wrap().gap_2()
                    .child(control(
                        palette, "native-project-git-read-head", self.git_head.button_label().into(),
                        &self.git_head_focus, window, cx,
                        move |view, window, cx| view.read_git_head(&target, window, cx),
                    ))
                    .children(self.git_head.render(palette))
            }))
            .child(div().text_xs().text_color(rgb(palette.muted)).child(
                "Read-only Git index. Paths and index stages only. No file contents or working-tree status.",
            ))
            .child(
                div().flex().items_center().gap_2()
                    .child(div().text_xs().text_color(rgb(palette.muted)).child("Filter loaded paths"))
                    .child(self.git_filter.clone())
                    .children((!self.git_filter.read(cx).draft().is_empty()).then(|| control(
                        palette, "native-project-git-clear-filter", "Clear".into(),
                        &self.git_filter_clear_focus, window, cx,
                        |view, window, cx| {
                            if !view.git_filter.read(cx).is_composing() {
                                view.clear_git_filter(cx);
                                view.git_filter.read(cx).focus(window);
                            }
                        },
                    ))),
            )
            .child(
                div().id("native-project-git-scroll").flex_1().min_h_0().overflow_y_scroll()
                    .child(project_git_view::results(&self.git_index.state, &self.git_index.filter, palette)),
            )
    }

    fn choose_appearance(
        &mut self,
        choice: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.bound_handoff.is_some() {
            return;
        }
        appearance::select(cx, window, choice);
        if let Some(choice) = self.appearance_save.choose(choice) {
            self.save_appearance(choice, cx);
        }
        cx.notify();
    }

    fn save_appearance(&mut self, choice: Appearance, cx: &mut Context<Self>) {
        if self.bound_handoff.is_some() {
            return;
        }
        let session = self.session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.save_project_appearance(choice) });
        cx.spawn(async move |view, cx| {
            let saved = request.await.is_ok();
            let _ = view.update(cx, |view, cx| {
                if let Some(next) = view.appearance_save.done(choice, saved) {
                    view.save_appearance(next, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_appearance(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let palette = appearance::current(cx);
        let view = cx.weak_entity();
        let chooser = appearance::selector_with(
            cx,
            window,
            &self.appearance_focus,
            move |choice, window, cx| {
                let _ = view.update(cx, |view, cx| view.choose_appearance(choice, window, cx));
            },
        );
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(chooser)
            .children(self.appearance_save.active.is_some().then(|| {
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Saving appearance…")
            }))
            .children(self.appearance_save.failed.map(|choice| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.error))
                            .child("Could not save appearance."),
                    )
                    .child(control(
                        palette,
                        "native-appearance-retry",
                        "Retry".into(),
                        &self.appearance_retry_focus,
                        window,
                        cx,
                        move |view, window, cx| {
                            if view.appearance_save.failed == Some(choice) {
                                let focus = match choice {
                                    Appearance::Dark => &view.appearance_focus[0],
                                    Appearance::Light => &view.appearance_focus[1],
                                    Appearance::System => &view.appearance_focus[2],
                                };
                                focus.focus(window);
                                view.choose_appearance(choice, window, cx);
                            }
                        },
                    ))
            }))
    }

    fn transcript_search_context(&self, cx: &App) -> bool {
        self.session.can_chat_projects()
            && self.transcript_search.is_some()
            && self.snapshot.is_some()
            && !self.stale
            && !self.busy
            && self.edit.is_none()
            && self.pending.is_none()
            && !self.files_open
            && !self.providers_open
            && self.git_index.target().is_none()
            && !self.picker.open
            && !self.chat_find.open
            && !self.chat.writing
            && self.chat.pending.is_none()
            && self.chat.preference.active.is_none()
            && !matches!(self.chat.preference.read, ChoiceRead::Loading(_))
            && !self.chat.saved_draft.open
            && !self.input.read(cx).is_composing()
            && !self.chat_input.read(cx).is_composing()
    }

    fn open_transcript_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.transcript_search_open || !self.transcript_search_context(cx) {
            return;
        }
        if let Some(search) = &self.transcript_search {
            self.transcript_search_open = true;
            search.update(cx, |search, cx| search.open(window, cx));
            cx.notify();
        }
    }

    fn close_transcript_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.transcript_search_open {
            return;
        }
        self.transcript_search_open = false;
        if let Some(search) = &self.transcript_search {
            search.update(cx, |search, cx| search.close(cx));
        }
        self.transcript_search_focus.focus(window);
        cx.notify();
    }

    fn open_transcript_hit(
        &mut self,
        hit: &project_transcript_search_ui::OpenThread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.transcript_search_open || !self.transcript_search_context(cx) {
            return;
        }
        let Some(search) = &self.transcript_search else {
            return;
        };
        if !search.read(cx).is_current_open(hit, cx) {
            return;
        }
        let target = Selection::Thread(hit.thread_id.clone());
        if !self.snapshot.as_ref().is_some_and(|snapshot| {
            transcript_catalog_matches(snapshot, &hit.project_id, &hit.thread_id, hit.archived)
        }) || !self.row_focus.contains_key(&target)
        {
            search.update(cx, |search, cx| search.reject_open(cx));
            return;
        }
        self.close_transcript_search(window, cx);
        self.select(target, cx);
        self.reveal_and_scroll_selected_project();
        self.focus_catalog_selection(&self.transcript_search_focus, window);
        let saved_target = SavedMessageTarget {
            project_id: hit.project_id.clone(),
            thread_id: hit.thread_id.clone(),
            archived: hit.archived,
            epoch: self.chat.epoch,
            message: MessageKey {
                command_id: hit.command_id.clone(),
                ordinal: hit.ordinal,
                role: match hit.role {
                    TranscriptSearchRole::User => MessageRole::User,
                    TranscriptSearchRole::Assistant => MessageRole::Assistant,
                },
            },
            shown: false,
        };
        if saved_target.matches_visit(self.chat.epoch, self.selected_thread()) {
            self.chat.saved_message_target = Some(saved_target);
            self.try_reveal_saved_message();
            cx.notify();
        }
    }

    fn open_copied_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = &self.copied_workspace {
            self.copied_workspace_open = true;
            pane.read(cx).focus(window);
            cx.notify();
        }
    }

    fn close_copied_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copied_workspace_open = false;
        self.copied_workspace_open_focus.focus(window);
        cx.notify();
    }

    fn render_catalog(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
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
                    .flex_wrap()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .children(
                        (self.bound_handoff.is_none()
                            && !self.session.is_generated_project_composer())
                        .then(|| self.render_appearance(window, cx)),
                    )
                    .children(self.copied_workspace.as_ref().map(|_| {
                        control(
                            palette,
                            "open-copied-project",
                            "Open saved project copy".into(),
                            &self.copied_workspace_open_focus,
                            window,
                            cx,
                            |view, window, cx| view.open_copied_workspace(window, cx),
                        )
                    }))
                    .children(
                        self.history_enabled()
                            .then(|| self.history_control(HistoryDirection::Back, window, cx)),
                    )
                    .children(
                        self.history_enabled()
                            .then(|| self.history_control(HistoryDirection::Forward, window, cx)),
                    )
                    .child(
                        control(
                            palette,
                            "native-catalog-sidebar-toggle",
                            if self.sidebar_visible {
                                "Toggle Sidebar"
                            } else {
                                "Show sidebar"
                            }
                            .into(),
                            &self.sidebar_toggle_focus,
                            window,
                            cx,
                            |view, window, cx| {
                                view.toggle_sidebar(window, cx);
                            },
                        )
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div().text_xs().text_color(rgb(palette.muted)).child(
                                if cfg!(target_os = "macos") {
                                    "⌘B"
                                } else {
                                    "Ctrl+B"
                                },
                            ),
                        ),
                    )
                    .child(control(
                        palette,
                        "catalog-picker-open",
                        if cfg!(target_os = "macos") {
                            "Search ⌘K".into()
                        } else {
                            "Search Ctrl+K".into()
                        },
                        &self.picker_open_focus,
                        window,
                        cx,
                        |view, window, cx| {
                            view.open_picker(window, cx);
                        },
                    ))
                    .children(
                        (!self.transcript_search_open && self.transcript_search_context(cx)).then(
                            || {
                                control(
                                    palette,
                                    "native-catalog-search-saved-messages",
                                    "Search saved messages".into(),
                                    &self.transcript_search_focus,
                                    window,
                                    cx,
                                    |view, window, cx| view.open_transcript_search(window, cx),
                                )
                            },
                        ),
                    )
                    .children(self.can_open_providers(cx).then(|| {
                        control(
                            palette,
                            "native-catalog-provider-drafts",
                            "Providers".into(),
                            &self.providers_focus,
                            window,
                            cx,
                            |view, window, cx| view.open_providers(window, cx),
                        )
                    }))
                    .children(self.can_open_files(cx).then(|| {
                        control(
                            palette,
                            "native-catalog-approved-files",
                            "Approved Files".into(),
                            &self.files_focus,
                            window,
                            cx,
                            |view, window, cx| view.open_files(window, cx),
                        )
                    }))
                    .children(
                        (!self.busy
                            && self.edit.is_none()
                            && self.pending.is_none()
                            && !self.chat.writing
                            && self.chat.pending.is_none())
                        .then(|| {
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
        let (sidebar_min, sidebar_max) =
            native_sidebar_width_limits(f32::from(window.viewport_size().width));
        let sidebar_resize = self
            .sidebar_visible
            .then(|| self.render_sidebar_resize(window, cx));
        let sidebar = self.sidebar_visible.then(|| {
            div()
                .id("native-catalog-sidebar")
                .track_focus(&self.sidebar_focus)
                .w(px(self.sidebar_width.clamp(sidebar_min, sidebar_max)))
                .flex_shrink_0()
                .h_full()
                .flex()
                .flex_col()
                .bg(rgb(palette.sidebar))
                .text_color(rgb(palette.sidebar_foreground))
                .border_r_1()
                .border_color(rgba(palette.border_rgba))
                .child(div().p_2().text_sm().child("Projects and threads"))
                .children(
                    self.can_filter_projects(cx)
                        .then(|| self.render_project_scope(window, cx)),
                )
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
                        .track_scroll(&self.sidebar_scroll)
                        .p_2()
                        .children(self.list(window, cx)),
                )
        });
        let chat = if self.edit.is_none() && self.pending.is_none() && !self.busy {
            self.render_chat(window, cx)
        } else {
            None
        };
        let selected_title = self.selected_title().map(str::to_owned);
        let is_thread = matches!(self.selection, Some(Selection::Thread(_)));
        let can_create_thread = can_edit && self.selected_project().is_some();
        let can_rename = can_edit && selected_title.is_some();
        let project_pin_action = self.selected_project_pin();
        let pin_action = self.snapshot.as_ref().and_then(|snapshot| {
            self.selected_thread()
                .and_then(|thread| self.thread_pins.action(snapshot, thread))
        });
        let pin_moves = self
            .snapshot
            .as_ref()
            .filter(|_| can_edit)
            .zip(self.selected_thread())
            .map(|(snapshot, thread)| {
                use project_thread_pins_ui::MoveDirection::{Down, Up};
                [Up, Down]
                    .into_iter()
                    .enumerate()
                    .filter_map(|(index, direction)| {
                        self.thread_pins
                            .move_action(snapshot, thread, direction)
                            .map(|action| (index, action))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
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
                .child(if self.bound_handoff.is_some() {
                    "Read-only bound project and thread."
                } else { self.wire_preview.catalog_notice().unwrap_or(if self.session.is_generated_project_composer() {
                    "Read-only generated catalog and up to two synthetic turns per thread."
                } else if self.session.can_chat_projects() {
                    "Native projects and synthetic chat preview."
                } else if self.approved_files.is_some() {
                    "Native metadata preview. Catalog records do not grant workspace access."
                } else {
                    "Native metadata preview. No messages, workspace access, or providers."
                }) }))
            .children(self.error.map(|error| {
                div().text_sm().text_color(rgb(palette.error)).child(error)
            }))
            .children((self.busy && self.pending.is_none()).then(|| div().child("Loading catalog…")))
            .children(self.stale.then(|| div().child("Reload the catalog before making more changes.")))
            .children(self.edit.as_ref().map(|edit| {
                div().flex().flex_col().gap_2()
                    .child(edit.kind.label())
                    .children(match &edit.kind {
                        EditKind::CreateThread(project) => self
                            .snapshot
                            .as_ref()
                            .and_then(|snapshot| snapshot.projects.iter().find(|row| &row.id == project))
                            .map(|row| div().text_sm().text_color(rgb(palette.muted)).child(format!("In {}", row.title))),
                        _ => None,
                    })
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
                    .children((is_thread && !self.session.can_chat_projects() && self.selected_bound().is_none()).then(|| div().child("This thread has metadata only; chat is not connected.")))
                    .children((archive_label == Some("Restore thread")).then(|| div().text_sm().child("Archived thread")))
                    .child(div().flex().flex_wrap().gap_2()
                        .children(self.copyable_project_id().map(|project_id| {
                            let id = project_id.to_owned();
                            let label = if self.copied_project_id.as_deref() == Some(project_id) {
                                "Copied project ID"
                            } else {
                                "Copy project ID"
                            };
                            control(
                                palette, "native-catalog-copy-project-id", label.into(),
                                &self.catalog_id_focus, window, cx,
                                move |view, _, cx| view.copy_project_id(&id, cx),
                            )
                        }))
                        .children(self.copyable_thread_id().map(|thread_id| {
                            let id = thread_id.to_owned();
                            control(
                                palette, "native-catalog-copy-thread-id", "Copy thread ID".into(),
                                &self.catalog_id_focus, window, cx,
                                move |view, _, cx| view.copy_thread_id(&id, cx),
                            )
                        }))
                        .children(self.known_git_selection().filter(|_| self.can_open_git(cx)).map(|project_id| {
                            let expected = project_id.to_owned();
                            control(
                                palette, "native-catalog-open-git-index", "Git Index".into(),
                                &self.git_open_focus, window, cx,
                                move |view, window, cx| view.open_git(&expected, window, cx),
                            )
                        }))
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
                        .children(project_pin_action.map(|(project, pinned)| control(
                            palette, "native-catalog-project-pin", if pinned { "Pin project".into() } else { "Unpin project".into() },
                            &self.project_pin_focus, window, cx, move |view, window, cx| view.change_project_pin(&project, pinned, window, cx),
                        )))
                        .children(pin_action.filter(|_| can_edit).map(|expected| control(
                            palette, "native-catalog-thread-pin", expected.label().into(), &self.thread_pin_focus,
                            window, cx, move |view, window, cx| view.change_thread_pin(&expected, window, cx),
                        )))
                        .children(pin_moves.into_iter().map(|(index, expected)| control(
                            palette,
                            if index == 0 { "native-catalog-thread-pin-up" } else { "native-catalog-thread-pin-down" },
                            expected.label().into(),
                            &self.thread_pin_move_focus[index],
                            window, cx,
                            move |view, window, cx| view.change_thread_pin(&expected, window, cx),
                        )))
                        .children(archive_label.filter(|_| can_edit).map(|label| control(
                            palette, "native-catalog-archive", label.into(), &self.archive_focus,
                            window, cx, |view, window, cx| view.toggle_archive(window, cx),
                        ))))
            }))
            .children(self.project_pin_error.map(|error| div().text_xs().text_color(rgb(palette.muted)).child(error)))
            .children(self.thread_pins.error().map(|error| {
                div().flex().items_center().flex_wrap().gap_2().text_xs()
                    .text_color(rgb(palette.muted)).child(error)
                    .children((!self.busy && !self.thread_pins.busy()).then(|| control(
                        palette, "native-catalog-thread-pin-reload", "Reload pins".into(),
                        &self.thread_pin_reload_focus, window, cx,
                        |view, _, cx| view.reload(cx),
                    )))
            }))
            .children(chat);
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
                    .children(sidebar)
                    .children(sidebar_resize)
                    .child(details),
            )
    }
}

impl Render for ProjectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.copied_workspace_open
            && let Some(pane) = &self.copied_workspace
        {
            let palette = appearance::current(cx);
            let close = control(
                palette,
                "close-copied-project",
                "Back to Projects".into(),
                &self.copied_workspace_close_focus,
                window,
                cx,
                |view, window, cx| view.close_copied_workspace(window, cx),
            );
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(rgb(palette.canvas))
                .text_color(rgb(palette.foreground))
                .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if !event.is_held
                        && event.keystroke.key == "escape"
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                    {
                        view.close_copied_workspace(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(div().px_3().py_2().child(close))
                .child(div().flex_1().min_h_0().min_w_0().child(pane.clone()))
                .into_any_element();
        }
        let body = if self.transcript_search_open
            && let Some(search) = &self.transcript_search
        {
            search.clone().into_any_element()
        } else if self.git_index.target().is_some()
            && self.git_index.target() == self.known_git_selection()
        {
            self.render_git(window, cx).into_any_element()
        } else if self.providers_open
            && let Some(providers) = &self.providers
        {
            providers.clone().into_any_element()
        } else if self.files_open
            && let Some(files) = &self.approved_files
        {
            files.clone().into_any_element()
        } else if self.picker.open {
            self.render_picker(window, cx).into_any_element()
        } else {
            self.render_catalog(window, cx).into_any_element()
        };
        div()
            .size_full()
            .on_modifiers_changed(cx.listener(|view, _, window, cx| {
                view.update_jump_hints(window, cx);
            }))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if view.transcript_search_open {
                    return;
                }
                if view.git_index.target().is_some() {
                    if view.git_filter.read(cx).is_composing() {
                        return;
                    }
                    if project_find_chord(event) {
                        view.git_filter.read(cx).focus(window);
                        cx.stop_propagation();
                    } else if !event.is_held
                        && event.keystroke.key == "escape"
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                    {
                        if view.git_filter.read(cx).draft().is_empty() {
                            view.close_git(window, cx);
                        } else {
                            view.clear_git_filter(cx);
                            view.git_filter.read(cx).focus(window);
                        }
                        cx.stop_propagation();
                    }
                    return;
                }
                if view.files_open || view.providers_open {
                    return;
                }
                if view.project_scope_open
                    && !event.is_held
                    && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                {
                    view.close_project_scope(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if !event.is_held
                    && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && view.can_use_thread_menu(cx)
                    && view.dismiss_thread_menu(window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                if view.chat.saved_draft.open
                    && !event.is_held
                    && event.keystroke.key == "escape"
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && view.close_saved_draft(window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                if (project_go_to_file_chord(event)
                    && view.open_files_with_search(true, window, cx))
                    || view.find_keydown(event, window, cx)
                    || (project_sidebar_chord(event) && view.toggle_sidebar(window, cx))
                    || HistoryDirection::from_bracket(
                        event.keystroke.key.as_str(),
                        event.keystroke.modifiers.secondary(),
                        event.keystroke.modifiers.number_of_modifiers(),
                        event.is_held,
                    )
                    .is_some_and(|direction| view.navigate_history(direction, window, cx))
                    || view.navigate_thread_shortcut(event, window, cx)
                {
                    cx.stop_propagation();
                } else {
                    view.picker_keydown(event, window, cx);
                }
            }))
            .child(body)
            .into_any_element()
    }
}

fn transcript_catalog_matches(
    snapshot: &Snapshot,
    project_id: &str,
    thread_id: &str,
    archived: bool,
) -> bool {
    snapshot
        .projects
        .iter()
        .any(|project| project.id == project_id)
        && snapshot.threads.iter().any(|thread| {
            thread.id == thread_id
                && thread.project_id == project_id
                && thread.archived_sequence.is_some() == archived
        })
}

/// Isolated wire composer mode selected by the exact launcher descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WirePreview {
    None,
    OneTurn,
    TwoTurn,
}

impl WirePreview {
    fn command_capacity(self) -> usize {
        match self {
            Self::OneTurn => 1,
            Self::None => 2,
            Self::TwoTurn => 2,
        }
    }

    fn chat_notice(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::OneTurn => Some(
                "ACP wire preview. One simulated turn per thread. No live provider, account, or workspace access.",
            ),
            Self::TwoTurn => Some(
                "ACP wire preview. Up to two simulated turns per thread, including stopped turns. No live provider, account, or workspace access.",
            ),
        }
    }

    fn catalog_notice(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::OneTurn => Some("Read-only ACP wire preview with one simulated turn per thread."),
            Self::TwoTurn => {
                Some("Read-only ACP wire preview with up to two simulated turns per thread.")
            }
        }
    }

    fn exhausted_notice(self) -> &'static str {
        match self {
            Self::None => {
                "This thread used both generated turns. Select the other thread to try again."
            }
            Self::OneTurn => {
                "This thread used its one preview turn. Select the other thread to try again."
            }
            Self::TwoTurn => {
                "This thread used both wire preview turns. Select the other thread to try again."
            }
        }
    }
}

fn files_scope_matches(bound: Option<&str>, selection: Option<&str>) -> bool {
    bound.is_none_or(|id| selection == Some(id))
}

/// Read only the generated three-page conversation through the same reducer
/// the projects window uses for Load older messages.
pub(crate) fn check_older_history(session: &Session, thread_id: &str) -> Result<(), &'static str> {
    const ERROR: &str = "The disposable older-history fixture did not match.";
    if !session.can_chat_projects() || session.is_generated_project_composer() {
        return Err(ERROR);
    }
    let catalog = session.project_snapshot()?;
    let [project] = catalog.projects.as_slice() else {
        return Err(ERROR);
    };
    let [thread] = catalog.threads.as_slice() else {
        return Err(ERROR);
    };
    if catalog.sequence != 2
        || project.title != "Synthetic older-history project"
        || thread.title != "Synthetic older-history thread"
        || thread.project_id != project.id
        || thread.id != thread_id
        || thread.archived_sequence.is_some()
    {
        return Err(ERROR);
    }
    let mut chat = ProjectChat::default();
    for (requested, next, expected_len) in [
        (None, Some(12), 8),
        (Some(12), Some(4), 16),
        (Some(4), None, 19),
    ] {
        let page = session.project_chat_history(thread_id, requested)?;
        if page.before != next {
            return Err(ERROR);
        }
        chat.install_page(page, requested)?;
        if chat.turns.len() != expected_len || chat.before != next {
            return Err(ERROR);
        }
    }
    // An ordinary refresh should not discard the verified older rows.
    let refreshed = session.project_chat_history(thread_id, None)?;
    chat.install_page(refreshed, None)?;
    if chat.turns.len() != 19 || chat.before.is_some() {
        return Err(ERROR);
    }
    for (i, row) in chat.turns.iter().enumerate() {
        let ordinal = (i + 1) as u64;
        let message = format!("Completed older message {ordinal} café");
        if row.ordinal != ordinal
            || row.text != message
            || row.reply != format!("ACP fixture: {message}")
            || row.profile != ProjectAcpProfile::default()
            || row.model != ProjectAcpModel::default()
            || row.mode != ProjectAcpMode::default()
        {
            return Err(ERROR);
        }
    }
    println!("Native project reopened all completed history without duplicates.");
    Ok(())
}

pub fn run(
    session: Session,
    appearance: Appearance,
    approved_files: Option<LocalWorkspace>,
    approved_files_project: Option<String>,
    git_index_enabled: bool,
    git_head_enabled: bool,
    wire_preview: WirePreview,
    bound_handoff: Option<BoundComposerHandoff>,
) {
    run_with_copy(
        session,
        appearance,
        approved_files,
        approved_files_project,
        git_index_enabled,
        git_head_enabled,
        wire_preview,
        bound_handoff,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn run_with_copy(
    session: Session,
    appearance: Appearance,
    approved_files: Option<LocalWorkspace>,
    approved_files_project: Option<String>,
    git_index_enabled: bool,
    git_head_enabled: bool,
    wire_preview: WirePreview,
    bound_handoff: Option<BoundComposerHandoff>,
    copied_input: Option<crate::copied_project_workspace::CopiedWorkspaceInput>,
) {
    let copied_input = copied_input.filter(|_| {
        bound_handoff.is_none()
            && matches!(wire_preview, WirePreview::None)
            && !session.is_generated_project_composer()
    });
    let sidebar_width_pref = (bound_handoff.is_none()
        && matches!(wire_preview, WirePreview::None)
        && !session.is_generated_project_composer())
    .then(sidebar_width_pref::Preference::from_env)
    .flatten();
    let sidebar_width = sidebar_width_pref
        .as_ref()
        .map_or(SIDEBAR_DEFAULT_WIDTH, sidebar_width_pref::Preference::load);
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, appearance);
        composer::bind(cx);
        let bounds = Bounds::centered(None, size(px(870.), px(600.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code — Projects".into()),
                    ..Default::default()
                }),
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
                    let chat_input = cx.new(|cx| {
                        Composer::project_chat(
                            if bound_handoff.is_some() {
                                "Type a message…"
                            } else {
                                "Type a synthetic message…"
                            },
                            cx,
                        )
                    });
                    cx.subscribe_in(
                        &chat_input,
                        window,
                        |view: &mut ProjectView, _, _: &SendRequested, _, cx| {
                            view.send_chat(cx);
                        },
                    )
                    .detach();
                    cx.subscribe_in(
                        &chat_input,
                        window,
                        |view: &mut ProjectView, _, request: &HistoryRequested, window, cx| {
                            view.recall_chat_prompt(request, window, cx);
                        },
                    )
                    .detach();
                    let picker_input = cx.new(|cx| {
                        Composer::with_placeholder("Find a project or thread…", true, cx)
                    });
                    cx.subscribe_in(
                        &picker_input,
                        window,
                        |view: &mut ProjectView, _, _: &SendRequested, window, cx| {
                            view.choose_picker(None, window, cx);
                        },
                    )
                    .detach();
                    cx.observe(&picker_input, |view: &mut ProjectView, input, cx| {
                        if view.picker.open {
                            let text = input.read(cx).draft();
                            if text != view.picker.last_query {
                                view.picker.last_query = text.to_owned();
                                view.picker.explicit_target = None;
                                view.picker.scroll.scroll_to_item(0);
                            }
                            cx.notify();
                        }
                    })
                    .detach();
                    let find_input =
                        cx.new(|cx| Composer::with_placeholder("Find loaded messages…", true, cx));
                    cx.subscribe_in(
                        &find_input,
                        window,
                        |view: &mut ProjectView, _, _: &SendRequested, _, cx| {
                            view.step_chat_find(false, cx);
                        },
                    )
                    .detach();
                    cx.observe(&find_input, |view: &mut ProjectView, input, cx| {
                        if view.chat_find.open && !input.read(cx).is_composing() {
                            view.refresh_chat_find(cx);
                            cx.notify();
                        }
                    })
                    .detach();
                    let ordinary_catalog = bound_handoff.is_none();
                    let approved_files =
                        approved_files.filter(|_| ordinary_catalog).map(|client| {
                            let files = cx.new(|cx| project_files::View::new(client, window, cx));
                            cx.subscribe_in(
                                &files,
                                window,
                                |view: &mut ProjectView,
                                 _,
                                 _: &project_files::Dismiss,
                                 window,
                                 cx| {
                                    view.close_files(window, cx);
                                },
                            )
                            .detach();
                            files
                        });
                    let providers =
                        (ordinary_catalog && session.can_manage_project_drafts()).then(|| {
                            let providers = cx.new(|cx| {
                                project_providers::View::new(session.clone(), window, cx)
                            });
                            cx.subscribe_in(
                                &providers,
                                window,
                                |view: &mut ProjectView,
                                 _,
                                 _: &project_providers::Dismiss,
                                 window,
                                 cx| {
                                    view.close_providers(window, cx);
                                },
                            )
                            .detach();
                            providers
                        });
                    let git_filter = cx
                        .new(|cx| Composer::with_placeholder("Type a path or filename…", true, cx));
                    cx.observe(&git_filter, |view: &mut ProjectView, input, cx| {
                        let input = input.read(cx);
                        if view.git_index.target().is_some() && !input.is_composing() {
                            let filter = project_git_view::Filter::from_input(input.draft());
                            if view.git_index.filter != filter {
                                view.git_index.filter = filter;
                                cx.notify();
                            }
                        }
                    })
                    .detach();
                    let transcript_search = (ordinary_catalog
                        && session.can_chat_projects()
                        && !session.is_generated_project_composer())
                    .then(|| {
                        let search = cx
                            .new(|cx| project_transcript_search_ui::View::new(session.clone(), cx));
                        cx.subscribe_in(
                            &search,
                            window,
                            |view: &mut ProjectView,
                             _,
                             _: &project_transcript_search_ui::Dismiss,
                             window,
                             cx| {
                                view.close_transcript_search(window, cx);
                            },
                        )
                        .detach();
                        cx.subscribe_in(
                            &search,
                            window,
                            |view: &mut ProjectView,
                             _,
                             hit: &project_transcript_search_ui::OpenThread,
                             window,
                             cx| {
                                view.open_transcript_hit(hit, window, cx);
                            },
                        )
                        .detach();
                        search
                    });
                    let copied_workspace = copied_input.map(|input| {
                        cx.new(|cx| {
                            crate::copied_project_workspace::CopiedWorkspace::new(input, cx)
                        })
                    });
                    cx.observe_window_activation(window, |view: &mut ProjectView, window, cx| {
                        view.update_jump_hints(window, cx);
                    })
                    .detach();
                    let mut view = ProjectView {
                        bound_handoff,
                        session,
                        approved_files,
                        approved_files_project: approved_files_project.clone(),
                        files_open: false,
                        files_focus: cx.focus_handle(),
                        providers,
                        providers_open: false,
                        providers_focus: cx.focus_handle(),
                        transcript_search,
                        transcript_search_open: false,
                        transcript_search_focus: cx.focus_handle(),
                        copied_workspace,
                        copied_workspace_open: false,
                        copied_workspace_open_focus: cx.focus_handle(),
                        copied_workspace_close_focus: cx.focus_handle(),
                        git_index_enabled: ordinary_catalog && git_index_enabled,
                        git_index: project_git_view::View::default(),
                        git_head_enabled: ordinary_catalog && git_head_enabled,
                        git_head: project_git_view::HeadView::default(),
                        git_head_focus: cx.focus_handle(),
                        git_open_focus: cx.focus_handle(),
                        git_close_focus: cx.focus_handle(),
                        git_refresh_focus: cx.focus_handle(),
                        git_filter,
                        git_filter_clear_focus: cx.focus_handle(),
                        input,
                        chat_input,
                        find_input,
                        chat_find: ProjectFind::default(),
                        chat_scroll: ScrollHandle::new(),
                        find_open_focus: cx.focus_handle(),
                        find_controls: std::array::from_fn(|_| cx.focus_handle()),
                        picker_input,
                        picker: CatalogPicker::default(),
                        picker_open_focus: cx.focus_handle(),
                        picker_filter_focus: cx.focus_handle(),
                        picker_mode_focus: cx.focus_handle(),
                        picker_close_focus: cx.focus_handle(),
                        chat: ProjectChat::default(),
                        chat_drafts: BTreeMap::new(),
                        generated_settled_commands: BTreeMap::new(),
                        wire_preview,
                        chat_preference_retry_focus: cx.focus_handle(),
                        chat_options_focus: cx.focus_handle(),
                        chat_saved_draft_focus: std::array::from_fn(|_| cx.focus_handle()),
                        chat_send_focus: cx.focus_handle(),
                        chat_send_shortcut_focus: std::array::from_fn(|_| cx.focus_handle()),
                        chat_history_focus: cx.focus_handle(),
                        chat_end_focus: cx.focus_handle(),
                        chat_reload_focus: cx.focus_handle(),
                        chat_check_status_focus: cx.focus_handle(),
                        chat_stop_focus: cx.focus_handle(),
                        chat_plan_focus: cx.focus_handle(),
                        chat_demo_focus: cx.focus_handle(),
                        chat_plan_demo_focus: cx.focus_handle(),
                        chat_permission_focus: std::array::from_fn(|_| cx.focus_handle()),
                        chat_profile_focus: std::array::from_fn(|_| cx.focus_handle()),
                        chat_model_focus: std::array::from_fn(|_| cx.focus_handle()),
                        chat_mode_focus: std::array::from_fn(|_| cx.focus_handle()),
                        chat_poll: None,
                        chat_copy_focus: BTreeMap::new(),
                        chat_copy_conversation_focus: cx.focus_handle(),
                        chat_copy_feedback: CopyFeedback::default(),
                        chat_copy_task: None,
                        snapshot: None,
                        min_sequence: 0,
                        selection: approved_files_project.clone().map(Selection::Project),
                        navigation_history: History::default(),
                        history_back_focus: cx.focus_handle(),
                        history_forward_focus: cx.focus_handle(),
                        row_focus: BTreeMap::new(),
                        thread_menu: None,
                        thread_menu_focus: cx.focus_handle(),
                        project_disclosure_focus: BTreeMap::new(),
                        project_preview_focus: BTreeMap::new(),
                        jump_hint_hold: project_jump_hints::Hold::default(),
                        jump_hint_task: None,
                        project_scope: ProjectScope::default(),
                        project_scope_open: false,
                        project_scope_trigger: cx.focus_handle(),
                        project_scope_all: cx.focus_handle(),
                        project_scope_rows: BTreeMap::new(),
                        collapsed_projects: BTreeSet::new(),
                        full_project_previews: BTreeSet::new(),
                        sidebar_visible: true,
                        sidebar_width,
                        sidebar_width_pref: sidebar_width_pref.clone(),
                        sidebar_resize_dirty: false,
                        sidebar_resize_focus: cx.focus_handle(),
                        sidebar_resize_epoch: 0,
                        sidebar_focus: cx.focus_handle(),
                        sidebar_toggle_focus: cx.focus_handle(),
                        sidebar_scroll: ScrollHandle::new(),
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
                        thread_pins: project_thread_pins_ui::ThreadPinsView::default(),
                        thread_pin_focus: cx.focus_handle(),
                        thread_pin_move_focus: std::array::from_fn(|_| cx.focus_handle()),
                        thread_pin_reload_focus: cx.focus_handle(),
                        project_pins: None,
                        project_pin_generation: 0,
                        project_pin_error: None,
                        project_pin_focus: cx.focus_handle(),
                        catalog_id_focus: cx.focus_handle(),
                        copied_project_id: None,
                        save_focus: cx.focus_handle(),
                        cancel_focus: cx.focus_handle(),
                        appearance_focus: std::array::from_fn(|_| cx.focus_handle()),
                        appearance_retry_focus: cx.focus_handle(),
                        appearance_save: AppearanceSave::default(),
                    };
                    if view.copied_workspace.is_some() {
                        view.copied_workspace_open_focus.focus(window);
                    } else {
                        view.picker_open_focus.focus(window);
                        view.reload(cx);
                    }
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
    #[test]
    fn thread_id_clipboard_keeps_project_and_thread_identity_separate() {
        let id = "3a70db81-4494-43ba-bfd1-af1682976262".to_owned();
        let snapshot = Snapshot {
            sequence: 2,
            projects: vec![project_data::Project {
                id: id.clone(),
                title: "Same".into(),
            }],
            threads: vec![project_data::Thread {
                id: id.clone(),
                project_id: id.clone(),
                title: "Same".into(),
                archived_sequence: None,
            }],
        }
        .checked()
        .unwrap();
        assert_eq!(
            selected_thread_clipboard_id(&snapshot, &Selection::Project(id.clone())),
            None
        );
        assert_eq!(
            selected_thread_clipboard_id(&snapshot, &Selection::Thread(id.clone())),
            Some(id.as_str())
        );
        assert_eq!(
            selected_thread_clipboard_id(&snapshot, &Selection::Thread("Same".into())),
            None
        );
    }

    #[test]
    fn thread_menu_shortcut_requires_an_exact_fresh_menu_chord() {
        assert!(thread_menu_key("f10", true, 1, false));
        assert!(thread_menu_key("menu", false, 0, false));
        assert!(thread_menu_key("contextmenu", false, 0, false));
        for (key, shift, mods, repeat) in [
            ("f10", true, 1, true),
            ("f10", false, 0, false),
            ("f10", false, 1, false),
            ("f10", true, 2, false),
            ("menu", true, 1, false),
            ("enter", false, 0, false),
        ] {
            assert!(!thread_menu_key(key, shift, mods, repeat));
        }
    }

    #[test]
    fn thread_menu_copies_the_exact_row_not_the_selected_thread_or_title() {
        let project = "3a70db81-4494-43ba-bfd1-af1682976262";
        let selected = "3a70db81-4494-43ba-bfd1-af1682976263";
        let targeted = "3a70db81-4494-43ba-bfd1-af1682976264";
        let snapshot = Snapshot {
            sequence: 3,
            projects: vec![project_data::Project {
                id: project.into(),
                title: "Project".into(),
            }],
            threads: [selected, targeted]
                .into_iter()
                .map(|id| project_data::Thread {
                    id: id.into(),
                    project_id: project.into(),
                    title: "Same title".into(),
                    archived_sequence: None,
                })
                .collect(),
        }
        .checked()
        .unwrap();
        let row = |owner: &str, id: &str| HistoryEntry::Thread {
            project: owner.into(),
            id: id.into(),
        };
        assert_eq!(
            selected_thread_clipboard_id(&snapshot, &Selection::Thread(selected.into())),
            Some(selected)
        );
        assert_eq!(
            thread_menu_clipboard_id(&snapshot, &row(project, targeted)),
            Some(targeted)
        );
        assert_eq!(
            thread_menu_clipboard_id(&snapshot, &row(selected, targeted)),
            None
        );
        assert_eq!(
            thread_menu_clipboard_id(&snapshot, &row(project, "Same title")),
            None
        );
        assert_eq!(
            thread_menu_clipboard_id(&snapshot, &HistoryEntry::Project(project.into())),
            None
        );
    }

    #[test]
    fn wire_modes_have_distinct_caps_and_descriptions() {
        assert_eq!(WirePreview::None.command_capacity(), 2); // Generated fixture.
        assert_eq!(WirePreview::OneTurn.command_capacity(), 1);
        assert_eq!(WirePreview::TwoTurn.command_capacity(), 2);
        assert!(
            WirePreview::OneTurn
                .chat_notice()
                .unwrap()
                .contains("One simulated turn")
        );
        assert!(
            WirePreview::TwoTurn
                .chat_notice()
                .unwrap()
                .contains("two simulated turns")
        );
        assert!(
            WirePreview::TwoTurn
                .catalog_notice()
                .unwrap()
                .contains("Read-only")
        );
        assert!(
            WirePreview::TwoTurn
                .exhausted_notice()
                .contains("both wire preview turns")
        );
        assert!(WirePreview::None.chat_notice().is_none());
    }

    #[test]
    fn status_reconciliation_requires_exact_unconfirmed_attempt() {
        let mut chat = ProjectChat {
            initialized: true,
            thread_id: Some("thread-a".into()),
            epoch: 4,
            run_attempt: 8,
            pending: Some(AcpChoice::default().request("command-a".into(), "draft".into())),
            ..Default::default()
        };
        let first = RunKey::status_check(&chat).unwrap();
        assert!(first.matches(&chat));
        chat.writing = true;
        assert!(RunKey::status_check(&chat).is_none());
        chat.writing = false;
        chat.stop_pending = true;
        assert!(RunKey::status_check(&chat).is_none());
        chat.stop_pending = false;
        chat.loading = true;
        assert!(RunKey::status_check(&chat).is_none());
        chat.loading = false;
        chat.run_attempt += 1;
        assert!(!first.matches(&chat));
        assert_ne!(RunKey::status_check(&chat), Some(first));
        let later = RunKey::status_check(&chat).unwrap();
        chat.epoch += 1;
        assert!(!later.matches(&chat));
        let later = RunKey::status_check(&chat).unwrap();
        chat.pending.as_mut().unwrap().command_id = "command-b".into();
        assert!(!later.matches(&chat));
        chat.pending = None;
        assert!(RunKey::status_check(&chat).is_none());
    }

    use super::*;

    #[test]
    fn project_find_keeps_stable_role_match_when_older_turns_prepend() {
        let turn = |ordinal| ChatTurn {
            ordinal,
            command_id: format!("turn-{ordinal}"),
            text: "Needle".into(),
            reply: "needle needle".into(),
            profile: ProjectAcpProfile::default(),
            model: ProjectAcpModel::default(),
            mode: ProjectAcpMode::default(),
        };
        let mut matcher = thread_find::State::default();
        let recent_turns = [turn(2)];
        let recent = loaded_find_rows("thread", &recent_turns);
        matcher.refresh(
            "needle",
            recent.iter().map(|(id, text)| (id.as_str(), *text)),
        );
        matcher.step(true);
        let prior = matcher.current().unwrap().clone();
        assert_eq!(prior.row_index, 1);
        assert_eq!(prior.occurrence, 1);
        let older_turns = [turn(1), turn(2)];
        let expanded = loaded_find_rows("thread", &older_turns);
        matcher.refresh(
            "needle",
            expanded.iter().map(|(id, text)| (id.as_str(), *text)),
        );
        let current = matcher.current().unwrap();
        assert_eq!(current.message_id, prior.message_id);
        assert_eq!(current.occurrence, prior.occurrence);
        assert_eq!(current.row_index / 2, 1);
        assert_eq!(matcher.label(), "6/6");
    }

    #[test]
    fn copy_resolves_only_the_exact_committed_turn_and_role() {
        let turn = ChatTurn {
            ordinal: 2,
            command_id: "command".into(),
            text: "  exact user text  ".into(),
            reply: "plain reply\n".into(),
            profile: ProjectAcpProfile::default(),
            model: ProjectAcpModel::default(),
            mode: ProjectAcpMode::default(),
        };
        let user = MessageKey::new(&turn, MessageRole::User);
        let reply = MessageKey::new(&turn, MessageRole::Assistant);
        let turns = [turn];
        assert_eq!(user.copy_source(&turns), Some("  exact user text  "));
        assert_eq!(reply.copy_source(&turns), Some("plain reply\n"));
        assert_ne!(user.feedback_id("thread"), reply.feedback_id("thread"));
        assert_ne!(user.feedback_id("thread"), user.feedback_id("other-thread"));
        assert_eq!(
            MessageKey {
                ordinal: 3,
                ..user.clone()
            }
            .copy_source(&turns),
            None
        );
        assert_eq!(
            MessageKey {
                command_id: "stale".into(),
                ..user
            }
            .copy_source(&turns),
            None
        );
    }

    #[test]
    fn picker_only_accepts_exact_platform_chord_and_steps_with_wrap() {
        let event = |key, is_held| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
        };
        assert!(picker_chord(&event("secondary-k", false)));
        assert!(!picker_chord(&event("secondary-k", true)));
        for key in ["k", "secondary-f", "secondary-shift-k", "secondary-alt-k"] {
            assert!(!picker_chord(&event(key, false)));
        }
        assert_eq!(picker_step(0, 3, true), 2);
        assert_eq!(picker_step(2, 3, false), 0);
        assert_eq!(picker_step(4, 0, true), 0);
    }

    #[test]
    fn picker_find_only_claims_exact_fresh_chord_when_find_is_available() {
        let event = |key, is_held| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
        };
        let find = event("secondary-f", false);
        assert!(picker_find_chord(&find, false, true));
        assert!(!picker_find_chord(&find, false, false));
        assert!(!picker_find_chord(&find, true, true));
        assert!(!picker_find_chord(&event("secondary-f", true), false, true));
        for key in ["f", "secondary-k", "secondary-shift-f", "secondary-alt-f"] {
            assert!(!picker_find_chord(&event(key, false), false, true), "{key}");
        }
    }

    #[test]
    fn sidebar_focus_follows_focused_toggle_without_stealing_composer_focus() {
        use SidebarFocusTransition::{Keep, ToSelection, ToToggle};

        assert_eq!(sidebar_focus_transition(true, true, false), ToToggle);
        assert_eq!(sidebar_focus_transition(false, false, true), ToSelection);
        assert_eq!(sidebar_focus_transition(true, false, true), Keep);
        assert_eq!(sidebar_focus_transition(true, false, false), Keep);
        assert_eq!(sidebar_focus_transition(false, false, false), Keep);
    }

    #[test]
    fn navigation_validates_the_thread_owner_against_the_current_catalog() {
        let mut snapshot = Snapshot {
            sequence: 1,
            projects: vec![
                project_data::Project {
                    id: "first".into(),
                    title: "First".into(),
                },
                project_data::Project {
                    id: "second".into(),
                    title: "Second".into(),
                },
            ],
            threads: vec![project_data::Thread {
                id: "thread".into(),
                title: "Thread".into(),
                project_id: "first".into(),
                archived_sequence: None,
            }],
        };
        let selection = Selection::Thread("thread".into());
        let entry = history_entry(&snapshot, &selection).unwrap();
        assert!(history_selection(&snapshot, &entry) == Some(selection));
        snapshot.threads[0].project_id = "second".into();
        assert!(history_selection(&snapshot, &entry).is_none());
        assert!(history_selection(&snapshot, &HistoryEntry::Project("absent".into())).is_none());
    }

    #[test]
    fn project_preview_keeps_selection_and_only_counts_unpinned_active_threads() {
        let make_thread = |id: String, archived_sequence| project_data::Thread {
            title: id.clone(),
            id,
            project_id: "project".into(),
            archived_sequence,
        };
        let mut threads = (0..9)
            .map(|index| make_thread(format!("thread-{index}"), None))
            .collect::<Vec<_>>();
        threads.push(make_thread("archived".into(), Some(4)));
        let snapshot = Snapshot {
            sequence: 4,
            projects: vec![project_data::Project {
                id: "project".into(),
                title: "Project".into(),
            }],
            threads,
        };
        let rows_for = |show_all| {
            catalog_rows(
                &snapshot,
                |_| true,
                |_| None,
                |_| project_thread_pins_ui::PinnedGroups {
                    active: vec![&snapshot.threads[0]],
                    archived: vec![&snapshot.threads[9]],
                },
                |_| show_all,
                Some("thread-8"),
            )
        };
        let short = rows_for(Some(false));
        assert!(matches!(
            short[10],
            CatalogRow::ProjectPreview("project", 1, false)
        ));
        assert!(matches!(short[9], CatalogRow::Thread(t, false) if t.id == "thread-8"));
        assert!(matches!(short[12], CatalogRow::Thread(t, true) if t.id == "archived"));
        let full = rows_for(Some(true));
        assert!(matches!(
            full[11],
            CatalogRow::ProjectPreview("project", 1, true)
        ));
        let traversal = rows_for(None);
        assert!(
            !traversal
                .iter()
                .any(|row| matches!(row, CatalogRow::ProjectPreview(..)))
        );
        assert_eq!(
            adjacent_catalog_thread(&traversal, Some("thread-8"), true)
                .map(|(_, thread)| thread.id.as_str()),
            Some("thread-7")
        );
    }

    #[test]
    fn scoped_sidebar_input_uses_exact_projects_instead_of_equal_titles() {
        let project = |id: &str| project_data::Project {
            id: id.into(),
            title: "Same title".into(),
        };
        let thread = |id: &str, project: &str| project_data::Thread {
            id: id.into(),
            title: "Thread".into(),
            project_id: project.into(),
            archived_sequence: None,
        };
        let snapshot = Snapshot {
            sequence: 4,
            projects: vec![project("alpha"), project("beta")],
            threads: vec![thread("first", "alpha"), thread("second", "beta")],
        };
        let make_rows = |scope: &ProjectScope| {
            let mut rows = catalog_rows(
                &snapshot,
                |id| scope.contains(id),
                |_| None,
                |_| Default::default(),
                |_| None,
                None,
            );
            filter_scope_headers(&mut rows, scope);
            rows
        };
        let mut scope = ProjectScope::default();
        scope.choose("beta", false);
        let rows = make_rows(&scope);
        assert!(
            matches!(rows.as_slice(), [CatalogRow::Project(project), CatalogRow::Thread(thread, _)]
            if project.id == "beta" && thread.id == "second")
        );
        assert_eq!(active_catalog_threads(&rows).count(), 1);
        assert_eq!(scope.len(), 1);
        scope.reveal_route("alpha");
        assert_eq!(active_catalog_threads(&make_rows(&scope)).count(), 2);
    }

    #[test]
    fn native_thread_step_uses_sidebar_order_and_stops_at_edges() {
        let project = |id: &str| project_data::Project {
            id: id.into(),
            title: id.into(),
        };
        let thread = |id: &str, parent: &str, archived_sequence| project_data::Thread {
            id: id.into(),
            title: id.into(),
            project_id: parent.into(),
            archived_sequence,
        };
        let snapshot = Snapshot {
            sequence: 6,
            projects: vec![project("a"), project("b")],
            threads: vec![
                thread("a-regular", "a", None),
                thread("a-pinned", "a", None),
                thread("a-dormant", "a", Some(6)),
                thread("b-active", "b", None),
            ],
        };
        use project_thread_pins_ui::PinnedGroups;
        let rows = catalog_rows(
            &snapshot,
            |_| true,
            |_| None,
            |project| match project {
                "a" => PinnedGroups {
                    active: vec![&snapshot.threads[1]],
                    archived: vec![&snapshot.threads[2]],
                },
                _ => PinnedGroups::default(),
            },
            |_| None,
            None,
        );
        assert_eq!(rows.len(), 8);
        assert!(matches!(rows[5], CatalogRow::Thread(thread, true) if thread.id == "a-dormant"));
        assert_eq!(
            catalog_thread_reveal_index(&rows, "a", "a-dormant"),
            Some(5)
        );
        assert_eq!(catalog_thread_reveal_index(&rows, "a", "b-active"), None);
        assert_eq!(catalog_thread_reveal_index(&rows, "a", "missing"), None);
        let step = |id, previous| {
            adjacent_catalog_thread(&rows, id, previous)
                .map(|(index, thread)| (index, thread.id.as_str()))
        };
        assert_eq!(
            active_catalog_threads(&rows)
                .map(|(_, thread)| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["a-pinned", "a-regular", "b-active"]
        );
        assert!(active_catalog_threads(&rows).nth(3).is_none());
        let numbered = numbered_catalog_threads(&rows);
        assert_eq!(numbered.get("a-pinned"), Some(&1));
        assert_eq!(numbered.get("a-regular"), Some(&2));
        assert_eq!(numbered.get("b-active"), Some(&3));
        assert!(!numbered.contains_key("a-dormant"));
        assert_eq!(step(None, false), Some((2, "a-pinned")));
        assert_eq!(step(None, true), Some((7, "b-active")));
        assert_eq!(step(Some("a-pinned"), false), Some((3, "a-regular")));
        assert_eq!(step(Some("a-regular"), false), Some((7, "b-active")));
        assert_eq!(step(Some("b-active"), true), Some((3, "a-regular")));
        assert_eq!(step(Some("a-pinned"), true), None);
        assert_eq!(step(Some("b-active"), false), None);
        assert_eq!(step(Some("a-dormant"), false), None);
        assert_eq!(step(Some("missing"), true), None);
        assert!(adjacent_catalog_thread(&[], None, false).is_none());
        let collapsed = catalog_rows(
            &snapshot,
            |project| project != "a",
            |_| None,
            |project| {
                assert_eq!(project, "b", "collapsed group must not load children");
                PinnedGroups::default()
            },
            |_| None,
            None,
        );
        let ranked = catalog_rows(
            &snapshot,
            |_| false,
            |id| (id == "b").then_some(0),
            |_| PinnedGroups::default(),
            |_| None,
            None,
        );
        assert!(matches!(ranked[0], CatalogRow::Project(project) if project.id == "b"));
        assert!(matches!(ranked[1], CatalogRow::Project(project) if project.id == "a"));
        use crate::thread::project_pin_data::ProjectPinRow;
        let mut pins = ProjectPinSnapshot {
            sequence: snapshot.sequence,
            pins: vec![ProjectPinRow {
                project_id: "b".into(),
                pinned_at: "2026-12-07T09:00:00Z".into(),
            }],
        };
        assert!(exact_project_pins(&snapshot, &pins));
        pins.sequence -= 1;
        assert!(!exact_project_pins(&snapshot, &pins));
        pins.sequence = snapshot.sequence;
        pins.pins[0].project_id = "missing".into();
        assert!(!exact_project_pins(&snapshot, &pins));
        assert_eq!(
            catalog_thread_reveal_index(&collapsed, "a", "a-regular"),
            None
        );
        assert_eq!(
            catalog_thread_reveal_index(&collapsed, "b", "b-active"),
            Some(2)
        );
        assert_eq!(collapsed.len(), 3);
        assert!(matches!(collapsed[0], CatalogRow::Project(project) if project.id == "a"));
        assert!(matches!(collapsed[1], CatalogRow::Project(project) if project.id == "b"));
        assert_eq!(
            adjacent_catalog_thread(&collapsed, None, false)
                .map(|(index, thread)| (index, thread.id.as_str())),
            Some((2, "b-active"))
        );
    }

    #[test]
    fn go_to_file_chord_does_not_override_shifted_or_repeated_shortcuts() {
        let event = |key, is_held| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
        };
        assert!(project_go_to_file_chord(&event("secondary-p", false)));
        assert!(!project_go_to_file_chord(&event("secondary-p", true)));
        assert!(!project_go_to_file_chord(&event(
            "secondary-shift-p",
            false
        )));
        assert!(!project_go_to_file_chord(&event("secondary-alt-p", false)));
        assert!(!project_go_to_file_chord(&event("secondary-f", false)));
        assert!(!project_go_to_file_chord(&event("p", false)));
    }

    #[test]
    fn thread_jump_chord_is_exact_and_never_auto_repeats() {
        let event = |key, is_held| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
        };
        assert_eq!(thread_jump_chord(&event("secondary-1", false)), Some(0));
        assert_eq!(thread_jump_chord(&event("secondary-9", false)), Some(8));
        assert_eq!(thread_jump_chord(&event("secondary-0", false)), None);
        assert_eq!(thread_jump_chord(&event("secondary-1", true)), None);
        assert_eq!(thread_jump_chord(&event("secondary-shift-1", false)), None);
        assert_eq!(thread_jump_chord(&event("1", false)), None);
    }

    #[test]
    fn thread_step_chord_requires_secondary_shift_and_a_fresh_bracket_press() {
        let event = |key, is_held| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
        };
        assert_eq!(
            thread_step_chord(&event("secondary-shift-[", false)),
            Some(true)
        );
        assert_eq!(
            thread_step_chord(&event("secondary-shift-}", false)),
            Some(false)
        );
        assert_eq!(thread_step_chord(&event("secondary-shift-]", true)), None);
        for key in [
            "shift-[",
            "secondary-[",
            "secondary-shift-alt-[",
            "secondary-shift-f",
        ] {
            assert_eq!(thread_step_chord(&event(key, false)), None, "{key}");
        }
    }

    #[test]
    fn synthetic_request_freezes_profile_model_and_mode() {
        let mut choice = AcpChoice {
            profile: ProjectAcpProfile::LegacyLoad,
            model: ProjectAcpModel::Baseline,
            mode: ProjectAcpMode::Selected,
        };
        let request = choice.request("command".into(), " Exact ".into());
        assert_eq!(choice.label(), "Legacy Load · Baseline");
        choice.profile = ProjectAcpProfile::CurrentResume;
        assert_eq!(request.profile, ProjectAcpProfile::LegacyLoad);
        assert_eq!(request.model, ProjectAcpModel::Baseline);
        assert_eq!(request.text, " Exact ");
        assert_eq!(choice.label(), "Current Resume · Baseline");
        choice.mode = ProjectAcpMode::Standard;
        assert_eq!(request.mode, ProjectAcpMode::Selected);
        assert_eq!(choice.label(), "Current Resume · Baseline · Standard mode");
        assert!(!choice.allows_permission_demo());
        assert!(
            !AcpChoice {
                mode: ProjectAcpMode::Standard,
                ..AcpChoice::default()
            }
            .allows_permission_demo()
        );
        assert!(AcpChoice::default().allows_permission_demo());
    }

    #[test]
    fn delayed_poll_cannot_regress_the_visible_stop_or_commit_phase() {
        assert!(phase_rank(RunPhase::Running) < phase_rank(RunPhase::Stopping));
        assert!(phase_rank(RunPhase::Stopping) < phase_rank(RunPhase::Committing));
        assert!(phase_rank(RunPhase::Committing) < phase_rank(RunPhase::Completed));
        assert!(phase_rank(RunPhase::Committing) < phase_rank(RunPhase::Stopped));
    }

    #[test]
    fn stop_fences_delayed_partial_and_failed_stop_can_show_the_previous_prefix() {
        let mut chat = ProjectChat {
            writing: true,
            pending: Some(AcpChoice::default().request("command".into(), "text".into())),
            ..ProjectChat::default()
        };
        chat.observe_provisional_snapshot(RunPhase::Running, "old", false);
        assert_eq!(chat.visible_partial(), Some("old"));
        chat.stop_pending = true;
        assert!(chat.suppress_running_snapshot(RunPhase::Running));
        chat.observe_provisional_snapshot(RunPhase::Running, "old delayed", false);
        assert_eq!(chat.visible_partial(), None);
        assert!(chat.finish_failed_stop("Stop not confirmed"));
        assert_eq!(chat.visible_partial(), Some("old"));
        chat.observe_provisional_snapshot(RunPhase::Running, "old resumed", false);
        assert_eq!(chat.visible_partial(), Some("old resumed"));

        chat.stop_pending = true;
        chat.observe_provisional_snapshot(RunPhase::Stopping, "old resumed", false);
        assert!(chat.partial.is_empty());
        assert!(!chat.finish_failed_stop("late failure"));
        chat.observe_provisional_snapshot(RunPhase::Running, "old resumed delayed", false);
        assert_eq!(chat.phase, Some(RunPhase::Stopping));
        assert_eq!(chat.visible_partial(), None);
        assert!(!chat.suppress_running_snapshot(RunPhase::Completed));
        assert!(!chat.suppress_running_snapshot(RunPhase::Stopped));
    }

    #[test]
    fn preview_acknowledgement_is_visible_only_on_the_current_running_snapshot() {
        let mut chat = ProjectChat {
            writing: true,
            pending: Some(AcpChoice::default().request("command".into(), "text".into())),
            ..ProjectChat::default()
        };
        chat.observe_provisional_snapshot(RunPhase::Running, "", false);
        assert!(!chat.visible_provider_acknowledgement());
        chat.observe_provisional_snapshot(RunPhase::Running, "", true);
        assert!(chat.visible_provider_acknowledgement());
        assert_eq!(chat.visible_partial(), None);
        assert!(chat.turns.is_empty());

        chat.observe_provisional_snapshot(RunPhase::Running, "partial", false);
        assert!(!chat.visible_provider_acknowledgement());
        assert_eq!(chat.visible_partial(), Some("partial"));
        chat.stop_pending = true;
        chat.observe_provisional_snapshot(RunPhase::Running, "delayed", true);
        assert!(!chat.visible_provider_acknowledgement());
        assert!(!chat.provider_acknowledged);
        chat.observe_provisional_snapshot(RunPhase::Stopping, "", false);
        chat.stop_pending = false;
        chat.observe_provisional_snapshot(RunPhase::Running, "delayed", true);
        assert!(!chat.visible_provider_acknowledgement());
        assert!(!chat.provider_acknowledged);
        assert!(!ProjectChat::default().visible_provider_acknowledgement());
    }

    #[test]
    fn committing_hides_unconfirmed_text_during_stop_but_does_not_regress() {
        let mut chat = ProjectChat {
            writing: true,
            pending: Some(AcpChoice::default().request("command".into(), "text".into())),
            ..ProjectChat::default()
        };
        chat.observe_provisional_snapshot(RunPhase::Running, "old", false);
        chat.stop_pending = true;
        chat.observe_provisional_snapshot(RunPhase::Committing, "old completed", false);
        assert_eq!(chat.phase, Some(RunPhase::Committing));
        assert_eq!(chat.visible_partial(), None);
        assert!(!chat.finish_failed_stop("late failure"));
        chat.observe_provisional_snapshot(RunPhase::Stopping, "old completed", false);
        assert_eq!(chat.phase, Some(RunPhase::Committing));
        assert!(!chat.suppress_running_snapshot(RunPhase::Completed));
    }

    #[test]
    fn plan_poll_without_payload_is_not_retirement_and_stop_cannot_revive_it() {
        let mut chat = ProjectChat {
            writing: true,
            preview_kind: PreviewKind::Plan,
            ..ProjectChat::default()
        };
        chat.observe_provisional_snapshot(RunPhase::Running, "partial", false);
        // The same observation action handles a Running poll with no plan;
        // State::observe(None) leaves its current valid revision unchanged.
        assert_eq!(
            chat.plan_observation(RunPhase::Running),
            PlanObservation::Observe
        );
        chat.stop_pending = true;
        assert_eq!(
            chat.plan_observation(RunPhase::Running),
            PlanObservation::Ignore
        );
        assert_eq!(
            chat.plan_observation(RunPhase::Stopping),
            PlanObservation::Retire
        );
        chat.observe_provisional_snapshot(RunPhase::Stopping, "partial", false);
        chat.stop_pending = false;
        assert_eq!(
            chat.plan_observation(RunPhase::Running),
            PlanObservation::Ignore
        );
        assert_eq!(
            chat.plan_observation(RunPhase::Stopped),
            PlanObservation::Retire
        );
    }

    #[test]
    fn files_binding_is_exact_and_never_falls_back_to_another_project() {
        assert!(files_scope_matches(None, None));
        assert!(files_scope_matches(Some("approved"), Some("approved")));
        assert!(!files_scope_matches(Some("approved"), None));
        assert!(!files_scope_matches(Some("approved"), Some("other")));
    }

    #[test]
    fn catalog_sidebar_toggle_is_an_exact_unrepeated_platform_shortcut() {
        let check = |raw, is_held| {
            project_sidebar_chord(&KeyDownEvent {
                keystroke: gpui::Keystroke::parse(raw).unwrap(),
                is_held,
            })
        };
        assert!(check("secondary-b", false));
        assert!(!check("secondary-b", true));
        for wrong in ["b", "secondary-shift-b", "secondary-alt-b", "secondary-k"] {
            assert!(!check(wrong, false));
        }
        #[cfg(target_os = "macos")]
        assert!(!check("ctrl-b", false));
        #[cfg(not(target_os = "macos"))]
        assert!(!check("cmd-b", false));
    }

    #[test]
    fn catalog_sidebar_toggle_does_not_take_over_local_input_modes() {
        assert!(SidebarRoute::default().allowed());
        for context in [
            SidebarRoute {
                picker: true,
                ..SidebarRoute::default()
            },
            SidebarRoute {
                files: true,
                ..SidebarRoute::default()
            },
            SidebarRoute {
                find: true,
                ..SidebarRoute::default()
            },
            SidebarRoute {
                composing: true,
                ..SidebarRoute::default()
            },
        ] {
            assert!(!context.allowed());
        }
    }

    #[test]
    fn fixture_permission_ignores_stale_responses_and_only_consumes_exact_challenge() {
        let prompt = PermissionPrompt {
            challenge: "expected".into(),
            label: project_chat_data::PERMISSION_LABEL.into(),
        };
        let mut permission = PendingPermission::default();
        permission.observe(None);
        permission.observe(Some(&prompt));
        assert!(!permission.consume("different"));
        assert_eq!(permission.active.as_deref(), Some("expected"));
        assert!(permission.consume("expected"));
        permission.observe(Some(&prompt));
        assert!(permission.active.is_none());
        assert!(!permission.consume("expected"));

        let mut permission = PendingPermission::default();
        permission.observe(Some(&prompt));
        permission.observe(None);
        permission.observe(Some(&prompt));
        assert!(permission.active.is_none());

        let mut permission = PendingPermission::default();
        permission.observe(Some(&prompt));
        permission.observe(Some(&PermissionPrompt {
            challenge: "unexpected".into(),
            ..prompt
        }));
        assert!(permission.active.is_none());
    }

    #[test]
    fn chat_options_open_collapsed_and_focus_the_selected_profile_index() {
        assert!(!ProjectChat::default().options_open);
        assert_eq!(profile_focus_index(ProjectAcpProfile::CurrentNew), 0);
        assert_eq!(profile_focus_index(ProjectAcpProfile::LegacyLoad), 1);
        assert_eq!(profile_focus_index(ProjectAcpProfile::CurrentResume), 2);
    }

    #[test]
    fn chat_follow_only_for_current_end_or_initial_history() {
        assert!(follow_refreshed_chat(false, false, true, 0.0, 200.0));
        assert!(follow_refreshed_chat(false, false, false, 0.0, 0.0));
        assert!(follow_refreshed_chat(false, false, false, -180.0, 200.0));
        assert!(!follow_refreshed_chat(false, false, false, -175.0, 200.0));
        assert!(!follow_refreshed_chat(true, false, false, -200.0, 200.0));
        assert!(!follow_refreshed_chat(false, true, false, -200.0, 200.0));
    }

    #[test]
    fn saved_search_target_matches_exact_loaded_turn_role_and_current_visit() {
        let selected = project_data::Thread {
            id: "thread".into(),
            title: "Preview".into(),
            project_id: "project".into(),
            archived_sequence: Some(8),
        };
        let turn = |ordinal, command: &str| ChatTurn {
            ordinal,
            command_id: command.into(),
            text: "Question".into(),
            reply: "Synthetic reply".into(),
            profile: ProjectAcpProfile::default(),
            model: ProjectAcpModel::default(),
            mode: ProjectAcpMode::default(),
        };
        let mut target = SavedMessageTarget {
            epoch: 2,
            project_id: "project".into(),
            thread_id: "thread".into(),
            archived: true,
            message: MessageKey {
                ordinal: 2,
                command_id: "match".into(),
                role: MessageRole::Assistant,
            },
            shown: false,
        };
        assert!(target.matches_visit(2, Some(&selected)));
        assert!(!target.matches_visit(3, Some(&selected)));
        assert!(!target.matches_visit(2, None));
        assert!(!target.matches_visit(
            2,
            Some(&project_data::Thread {
                archived_sequence: None,
                ..selected.clone()
            })
        ));
        assert!(!target.matches_visit(
            2,
            Some(&project_data::Thread {
                project_id: "different".into(),
                ..selected
            })
        ));
        let turns = vec![turn(1, "match"), turn(2, "different")];
        assert_eq!(target.message.row_index(&turns), None);
        let turns = vec![turn(1, "other"), turn(2, "match"), turn(3, "newer")];
        assert_eq!(target.message.row_index(&turns), Some(3));
        target.message.role = MessageRole::User;
        assert_eq!(target.message.row_index(&turns), Some(2));
    }

    #[test]
    fn read_only_check_preserves_unconfirmed_or_newer_composer_text() {
        let request = AcpChoice::default().request(new_id(), "Original café prompt".into());
        let mut chat = ProjectChat {
            pending: Some(request.clone()),
            send_error: Some("Preview not confirmed"),
            ..ProjectChat::default()
        };
        let foreign = ChatRequest {
            command_id: new_id(),
            ..request.clone()
        };
        assert_eq!(
            chat.reconcile_saved_reply(&foreign, true, &request.text),
            None
        );
        assert_eq!(
            chat.reconcile_saved_reply(&request, false, &request.text),
            None
        );
        assert_eq!(chat.pending.as_ref(), Some(&request));
        assert!(chat.send_error.is_some());

        assert_eq!(
            chat.reconcile_saved_reply(&request, true, "newer text"),
            Some(false)
        );
        assert!(chat.pending.is_none());
        assert_eq!(chat.phase, Some(RunPhase::Completed));
        assert!(chat.send_error.is_none());

        chat.pending = Some(request.clone());
        assert_eq!(
            chat.reconcile_saved_reply(&request, true, &request.text),
            Some(true)
        );
    }

    #[test]
    fn conversation_copy_requires_complete_settled_saved_history() {
        let mut chat = ProjectChat {
            initialized: true,
            turns: vec![ChatTurn {
                ordinal: 1,
                command_id: new_id(),
                text: "  original prompt ".into(),
                reply: "Saved café\nline 2".into(),
                profile: ProjectAcpProfile::default(),
                model: ProjectAcpModel::default(),
                mode: ProjectAcpMode::default(),
            }],
            partial: "not a saved reply".into(),
            ..ProjectChat::default()
        };
        assert_eq!(
            saved_conversation_text("Thread title", chat.complete_saved_turns().unwrap()),
            "Thread title\n\nUser:\n  original prompt \n\nAssistant:\nSaved café\nline 2",
        );
        chat.before = Some(1);
        assert!(chat.complete_saved_turns().is_none());
        chat.before = None;
        chat.history_error = Some("could not refresh");
        assert!(chat.complete_saved_turns().is_none());
        chat.history_error = None;
        chat.writing = true;
        assert!(chat.complete_saved_turns().is_none());
        chat.writing = false;
        chat.phase = Some(RunPhase::Committing);
        assert!(chat.complete_saved_turns().is_none());
        chat.phase = Some(RunPhase::Completed);
        chat.turns[0].ordinal = 2;
        assert!(chat.complete_saved_turns().is_none());
    }

    #[test]
    fn chat_older_page_rejects_stale_gapped_or_duplicate_rows_without_mutation() {
        let turn = |ordinal| ChatTurn {
            ordinal,
            command_id: format!("00000000-0000-4000-8000-{ordinal:012}"),
            text: "Question".into(),
            reply: "Synthetic reply".into(),
            profile: ProjectAcpProfile::default(),
            model: ProjectAcpModel::default(),
            mode: ProjectAcpMode::default(),
        };
        let page = |start, end, before| ChatPage {
            turns: (start..=end).map(turn).collect(),
            before,
        };
        let mut chat = ProjectChat::default();
        let latest = page(9, 16, Some(9));
        chat.install_page(latest.clone(), None).unwrap();
        let old = page(1, 8, None);
        assert!(chat.install_page(old.clone(), Some(10)).is_err());
        assert!(chat.install_page(page(1, 7, None), Some(9)).is_err());
        assert!(chat.install_page(page(1, 9, None), Some(9)).is_err());
        let mut duplicate = old.clone();
        duplicate.turns[0].command_id = latest.turns[0].command_id.clone();
        assert!(chat.install_page(duplicate, Some(9)).is_err());
        assert_eq!(chat.turns, latest.turns);
        assert_eq!(chat.before, Some(9));
        chat.install_page(old, Some(9)).unwrap();
        assert_eq!(chat.turns, page(1, 16, None).turns);
        assert_eq!(chat.before, None);

        chat.install_page(page(10, 17, Some(10)), None).unwrap();
        assert_eq!(chat.turns, page(1, 17, None).turns);
        assert_eq!(chat.before, None);
        let mut changed = page(10, 17, Some(10));
        changed.turns[0].reply = "A changed reply".into();
        chat.install_page(changed.clone(), None).unwrap();
        assert_eq!(chat.turns, changed.turns);
        assert_eq!(chat.before, Some(10));
    }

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
    fn project_appearance_save_runs_serially_and_coalesces_to_the_latest_choice() {
        let mut save = AppearanceSave::default();
        assert_eq!(save.active, None); // startup installs a palette, not a write
        assert_eq!(save.choose(Appearance::Dark), Some(Appearance::Dark));
        assert_eq!(save.choose(Appearance::Light), None);
        assert_eq!(save.choose(Appearance::System), None);
        assert_eq!(save.done(Appearance::Light, true), None);
        assert_eq!(save.done(Appearance::Dark, false), Some(Appearance::System));
        assert_eq!(save.failed, None);
        assert_eq!(save.done(Appearance::System, false), None);
        assert_eq!(save.failed, Some(Appearance::System));
        assert_eq!(save.choose(Appearance::System), Some(Appearance::System));
        assert_eq!(save.choose(Appearance::Light), None);
        assert_eq!(save.choose(Appearance::System), None);
        assert_eq!(save.done(Appearance::System, true), None);
        assert_eq!(save.failed, None);
    }

    #[test]
    fn composer_choice_preference_fences_reads_and_serializes_newest_explicit_write() {
        let fallback = AcpChoice::default();
        let baseline = AcpChoice {
            model: ProjectAcpModel::Baseline,
            ..fallback
        };
        let resumed = AcpChoice {
            profile: ProjectAcpProfile::CurrentResume,
            ..baseline
        };
        let mut state = ChoicePersistence::default();
        assert!(state.begin_write(baseline).is_none());
        let stale = state.begin_read().unwrap();
        state.invalidate();
        let current = state.begin_read().unwrap();
        assert_eq!(state.finish_read(stale, Ok(fallback)), None);
        assert_eq!(state.finish_read(current, Ok(baseline)), Some(baseline));
        let first = state.begin_write(fallback).unwrap();
        assert!(state.begin_write(baseline).is_none());
        assert!(state.begin_write(resumed).is_none());
        assert_eq!(state.finish_read(current, Ok(fallback)), None);
        let last = state.finish_write(first, Err("uncertain")).unwrap();
        assert_eq!(last.choice, resumed);
        assert!(state.error.is_none());
        assert_eq!(state.finish_write(first, Err("late")), None);
        assert_eq!(state.finish_write(last, Err("failed")), None);
        assert_eq!(state.error, Some("failed"));
        assert_eq!(state.begin_write(resumed).unwrap().choice, resumed);
    }

    #[test]
    fn transcript_search_open_requires_exact_known_catalog_identity_and_archive_state() {
        let snapshot = Snapshot {
            sequence: 1,
            projects: vec![project_data::Project {
                id: "project".into(),
                title: "Same name".into(),
            }],
            threads: vec![project_data::Thread {
                id: "thread".into(),
                project_id: "project".into(),
                title: "Same name".into(),
                archived_sequence: Some(1),
            }],
        };
        assert!(transcript_catalog_matches(
            &snapshot, "project", "thread", true
        ));
        assert!(!transcript_catalog_matches(
            &snapshot, "project", "thread", false
        ));
        assert!(!transcript_catalog_matches(
            &snapshot, "wrong", "thread", true
        ));
        assert!(!transcript_catalog_matches(
            &snapshot,
            "project",
            "Same name",
            true
        ));
    }

    #[test]
    fn new_thread_editor_captures_the_exact_picked_project_not_its_display_title() {
        let mut catalog = Snapshot {
            sequence: 2,
            projects: vec![
                project_data::Project {
                    id: "first".into(),
                    title: "Same".into(),
                },
                project_data::Project {
                    id: "picked".into(),
                    title: "Same".into(),
                },
            ],
            threads: vec![],
        };
        let edit = picker_thread_edit(&catalog, &Target::Project("picked".into())).unwrap();
        assert!(picker_thread_edit(&catalog, &Target::Thread("picked".into())).is_none());
        assert!(picker_thread_edit(&catalog, &Target::Project("Same".into())).is_none());
        catalog.projects.swap(0, 1);
        let (command, select) =
            edit.command_with_ids("My new thread".into(), "command".into(), || "thread".into());
        assert_eq!(
            command,
            Command::ThreadCreate {
                title: "My new thread".into(),
                command_id: "command".into(),
                project_id: "picked".into(),
                thread_id: "thread".into(),
            }
        );
        assert!(matches!(select, Selection::Thread(id) if id == "thread"));
        catalog.projects.retain(|project| project.id != "picked");
        assert!(picker_thread_edit(&catalog, &Target::Project("picked".into())).is_none());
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
