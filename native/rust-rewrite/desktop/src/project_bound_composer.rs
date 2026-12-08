//! Launch-owned ACP composer with a first and optionally preissued second slot.
use std::sync::Arc;

use crate::{
    bound_acp_project_attempt::{BoundAttemptKey, BoundAttemptPhase, BoundProjectAttempt},
    bound_acp_project_client::BoundAcpProjectClient,
    bound_acp_project_wire::{BoundTurn, valid_command_id},
};

use super::{Context, Duration, ProjectView};

pub(crate) struct BoundComposerHandoff {
    project: String,
    thread: String,
    client: Arc<BoundAcpProjectClient>,
    attempt: BoundProjectAttempt,
    second: Option<BoundProjectAttempt>,
    selected_preview: SelectedPreview,
    turns: [Option<BoundTurn>; 2],
    in_flight: Option<(BoundSlot, BoundAttemptKey)>,
    last_observed: Option<(BoundSlot, BoundAttemptKey)>,
    eligibility: Eligibility,
    visit: u64,
    active_visit: bool,
}

const SELECTED_THREAD_TITLE: &str = "Selected demo thread";

#[derive(Clone, Copy, Eq, PartialEq)]
enum SelectedPreview {
    None,
    NaturalOnly,
    SecondStop,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum BoundSlot {
    First,
    Second,
}

impl BoundSlot {
    fn ordinal(self) -> u64 {
        match self {
            Self::First => 1,
            Self::Second => 2,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::First => 0,
            Self::Second => 1,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Eligibility {
    Unchecked,
    Checking,
    Eligible,
    Refused,
}

impl BoundComposerHandoff {
    pub(crate) fn new(
        project: String,
        thread: String,
        command: &str,
        client: BoundAcpProjectClient,
    ) -> Option<Self> {
        if !valid_command_id(&project) || !valid_command_id(&thread) {
            return None;
        }
        Some(Self {
            project,
            thread,
            client: Arc::new(client),
            attempt: BoundProjectAttempt::new(command)?,
            second: None,
            selected_preview: SelectedPreview::None,
            turns: [None, None],
            in_flight: None,
            last_observed: None,
            eligibility: Eligibility::Unchecked,
            visit: 0,
            active_visit: false,
        })
    }

    /// Keep the one-Send default. The only additional command is an exact,
    /// distinct ID received in the explicit trusted startup handoff.
    pub(crate) fn with_second_command(
        mut self,
        command: Option<String>,
        allow_second_stop: bool,
    ) -> Option<Self> {
        if let Some(command) = command {
            if self.second.is_some()
                || [self.attempt.command_id(), &self.thread, &self.project]
                    .contains(&command.as_str())
                || (allow_second_stop != self.client.can_stop_second(&command))
            {
                return None;
            }
            let attempt = BoundProjectAttempt::new_for_ordinal(&command, 2)?;
            self.second = Some(if allow_second_stop {
                attempt.with_second_stop()?
            } else {
                attempt
            });
        } else if allow_second_stop {
            return None;
        }
        Some(self)
    }

    /// A dedicated capability of the selected window launch, not inferred
    /// from an absent second Stop grant on ordinary two-slot handoffs.
    pub(crate) fn with_selected_natural_followup(
        self,
        command: Option<String>,
        allow_second_stop: bool,
    ) -> Option<Self> {
        if allow_second_stop || command.is_none() {
            return None;
        }
        let mut handoff = self.with_second_command(command, false)?;
        handoff.selected_preview = SelectedPreview::NaturalOnly;
        Some(handoff)
    }

    /// The selected Stop preview requires an explicit, scoped second Stop grant.
    pub(crate) fn with_selected_second_stop(
        self,
        command: Option<String>,
        allow_second_stop: bool,
    ) -> Option<Self> {
        if !allow_second_stop || command.is_none() {
            return None;
        }
        let mut handoff = self.with_second_command(command, true)?;
        handoff.selected_preview = SelectedPreview::SecondStop;
        Some(handoff)
    }

    pub(crate) fn verify_selected_preview_catalog(&self) -> Result<(), &'static str> {
        let snapshot = self.client.catalog(&self.project, &self.thread)?;
        if self.selected_preview == SelectedPreview::None
            || self.catalog_thread(&snapshot).is_none()
        {
            return Err("The selected ACP preview did not confirm the exact demo thread.");
        }
        Ok(())
    }

    fn active_slot(&self) -> BoundSlot {
        if self.second.as_ref().is_some_and(|second| {
            second.submitted().is_some() || self.eligibility == Eligibility::Eligible
        }) {
            BoundSlot::Second
        } else {
            BoundSlot::First
        }
    }

    fn active_attempt(&self) -> &BoundProjectAttempt {
        self.second
            .as_ref()
            .filter(|_| self.active_slot() == BoundSlot::Second)
            .unwrap_or(&self.attempt)
    }

    fn attempt_mut(&mut self, slot: BoundSlot) -> Option<&mut BoundProjectAttempt> {
        match slot {
            BoundSlot::First => Some(&mut self.attempt),
            BoundSlot::Second => self.second.as_mut(),
        }
    }

    pub(super) fn catalog_request(&self) -> (Arc<BoundAcpProjectClient>, String, String) {
        (
            self.client.clone(),
            self.project.clone(),
            self.thread.clone(),
        )
    }

    pub(super) fn catalog_thread(&self, snapshot: &super::Snapshot) -> Option<String> {
        let [project] = snapshot.projects.as_slice() else {
            return None;
        };
        let [thread] = snapshot.threads.as_slice() else {
            return None;
        };
        (project.id == self.project
            && thread.project_id == self.project
            && thread.id == self.thread
            && thread.archived_sequence.is_none()
            && (self.selected_preview == SelectedPreview::None
                || thread.title == SELECTED_THREAD_TITLE))
            .then(|| thread.id.clone())
    }

    pub(super) fn phase(&self) -> BoundAttemptPhase {
        self.active_attempt().phase()
    }

    pub(super) fn prefix(&self) -> &str {
        self.active_attempt().prefix()
    }

    pub(super) fn turns(&self) -> impl Iterator<Item = &BoundTurn> {
        self.turns.iter().flatten()
    }

    pub(super) fn busy(&self) -> bool {
        self.in_flight.is_some() || self.eligibility == Eligibility::Checking
    }

    pub(super) fn can_send(&self) -> bool {
        self.active_attempt().can_send() && !self.busy()
    }

    pub(super) fn can_stop(&self) -> bool {
        self.allows_stop() && self.active_visit && self.active_attempt().can_stop()
    }

    fn allows_stop(&self) -> bool {
        match self.selected_preview {
            SelectedPreview::None => true,
            SelectedPreview::NaturalOnly => false,
            SelectedPreview::SecondStop => self.active_slot() == BoundSlot::Second,
        }
    }

    pub(super) fn can_check_eligibility(&self) -> bool {
        self.active_visit
            && self.turns[0].is_some()
            && self
                .second
                .as_ref()
                .is_some_and(|slot| slot.submitted().is_none())
            && !self.busy()
            && self.eligibility != Eligibility::Eligible
    }

    pub(super) fn notice(&self) -> &'static str {
        if self.selected_preview == SelectedPreview::NaturalOnly {
            "Selected thread preview · two simulated turns · Stop unavailable"
        } else if self.selected_preview == SelectedPreview::SecondStop {
            "Selected thread preview · two simulated turns · Stop on second turn only"
        } else if self.second.is_some() {
            "Bound ACP composer · up to two approved messages"
        } else {
            "Bound ACP composer · one approved message"
        }
    }

    pub(super) fn composer_hint(&self) -> &'static str {
        if self.eligibility == Eligibility::Checking {
            "Checking whether another message can be sent…"
        } else if self.can_check_eligibility() {
            "Another Send requires confirmation from the bound session."
        } else if self.can_send() {
            "Enter to send · Shift+Enter for a new line"
        } else {
            "This handoff does not allow another Send."
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum BoundOp {
    Send,
    Stop,
    Status,
    History,
    Eligibility,
}

impl ProjectView {
    pub(super) fn selected_bound(&self) -> Option<&BoundComposerHandoff> {
        let handoff = self.bound_handoff.as_ref()?;
        let thread = self.selected_thread()?;
        (thread.id == handoff.thread && thread.project_id == handoff.project).then_some(handoff)
    }

    pub(super) fn sync_bound_selection(&mut self) -> bool {
        let matches = self.selected_bound().is_some();
        let active = matches
            && !self.stale
            && self
                .selected_thread()
                .is_some_and(|thread| thread.archived_sequence.is_none());
        if let Some(handoff) = &mut self.bound_handoff {
            if handoff.active_visit != active {
                handoff.active_visit = active;
                handoff.in_flight = None;
                handoff.last_observed = None;
                handoff.eligibility = Eligibility::Unchecked;
                handoff.visit = handoff.visit.wrapping_add(1);
                handoff.attempt.select(active);
                if let Some(second) = &mut handoff.second {
                    second.select(active);
                }
            }
        }
        matches
    }

    pub(super) fn bound_action(&mut self, op: BoundOp, cx: &mut Context<Self>) {
        self.dispatch_bound(op, 48, cx);
    }

    fn dispatch_bound(&mut self, op: BoundOp, polls_left: u8, cx: &mut Context<Self>) {
        if !self.sync_bound_selection()
            || self.files_open
            || self.providers_open
            || self.git_index.target().is_some()
            || self.picker.open
            || self.transcript_search_open
            || self.busy
            || self.edit.is_some()
            || self.pending.is_some()
        {
            return;
        }
        if matches!(op, BoundOp::Eligibility) {
            self.check_bound_eligibility(cx);
            return;
        }
        let input = self.chat_input.read(cx);
        let draft = input.draft();
        let Some(handoff) = &mut self.bound_handoff else {
            return;
        };
        if !handoff.active_visit
            || (matches!(op, BoundOp::Stop) && !handoff.allows_stop())
            || (handoff.busy() && !matches!(op, BoundOp::Stop))
        {
            return;
        }
        let slot = handoff.active_slot();
        let can_send = handoff.can_send();
        let Some(attempt) = handoff.attempt_mut(slot) else {
            return;
        };
        let key = match op {
            BoundOp::Send if input.can_send() && can_send => attempt.begin_send(draft),
            BoundOp::Send => None,
            BoundOp::Stop => attempt.begin_stop(),
            BoundOp::Status | BoundOp::History
                if slot == BoundSlot::First || attempt.submitted().is_some() =>
            {
                attempt.begin_read()
            }
            BoundOp::Status | BoundOp::History => None,
            BoundOp::Eligibility => unreachable!(),
        };
        let Some(key) = key else { return };
        let command = attempt.command_id().to_owned();
        let submitted = attempt.submitted().map(str::to_owned);
        handoff.in_flight = Some((slot, key));
        handoff.last_observed = None;
        let client = handoff.client.clone();
        let ordinal = slot.ordinal();
        let executor = cx.background_executor().clone();
        let request = executor.spawn(async move {
            match op {
                BoundOp::Send => submitted
                    .as_deref()
                    .ok_or("The original draft was not captured.")
                    .and_then(|draft| client.send_slot(&command, draft, ordinal)),
                BoundOp::Stop => client.stop_slot(&command, submitted.as_deref(), ordinal),
                BoundOp::Status => client.status_slot(&command, submitted.as_deref(), ordinal),
                BoundOp::History => client.history_slot(&command, submitted.as_deref(), ordinal),
                BoundOp::Eligibility => unreachable!(),
            }
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            // Slot two acknowledges durable submission without claiming a
            // provider was reached. Only the exact status is polled; a
            // failed write is never resent and keeps manual reconciliation.
            let accepted_second = slot == BoundSlot::Second
                && matches!(op, BoundOp::Send | BoundOp::Status)
                && matches!(
                    &result,
                    Ok(crate::bound_acp_project_wire::BoundRun::Unconfirmed)
                );
            let (keep_polling, check_eligibility) = view
                .update(cx, |view, cx| {
                    if !view.sync_bound_selection() {
                        return (false, false);
                    }
                    let Some(handoff) = &mut view.bound_handoff else {
                        return (false, false);
                    };
                    if handoff.in_flight != Some((slot, key)) {
                        return (false, false);
                    }
                    handoff.in_flight = None;
                    handoff.last_observed = Some((slot, key));
                    let Some(attempt) = handoff.attempt_mut(slot) else {
                        return (false, false);
                    };
                    let mut check_eligibility = false;
                    if let Some(turn) = attempt.apply(key, result) {
                        view.chat_input.update(cx, |input, cx| {
                            if input.draft() == turn.text.as_str() {
                                input.set_draft("", cx);
                            }
                        });
                        handoff.turns[slot.index()] = Some(turn);
                        check_eligibility =
                            slot == BoundSlot::First && handoff.can_check_eligibility();
                    }
                    let keep_polling = should_poll_bound(handoff.phase(), accepted_second);
                    cx.notify();
                    (keep_polling, check_eligibility)
                })
                .unwrap_or((false, false));
            if check_eligibility {
                let _ = view.update(cx, |view, cx| {
                    view.dispatch_bound(BoundOp::Eligibility, 0, cx)
                });
            }
            if keep_polling && polls_left > 0 {
                executor.timer(Duration::from_secs(1)).await;
                let _ = view.update(cx, |view, cx| {
                    let current = view.selected_bound().is_some_and(|handoff| {
                        handoff.active_visit
                            && handoff.last_observed == Some((slot, key))
                            && handoff.active_slot() == slot
                            && should_poll_bound(handoff.phase(), accepted_second)
                    });
                    if current {
                        view.dispatch_bound(BoundOp::Status, polls_left - 1, cx);
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn check_bound_eligibility(&mut self, cx: &mut Context<Self>) {
        let Some(handoff) = &mut self.bound_handoff else {
            return;
        };
        if !handoff.can_check_eligibility() {
            return;
        }
        let Some(second) = handoff.second.as_ref() else {
            return;
        };
        let command = second.command_id().to_owned();
        let client = handoff.client.clone();
        let visit = handoff.visit;
        handoff.eligibility = Eligibility::Checking;
        let request = cx
            .background_executor()
            .spawn(async move { client.second_eligible(&command) });
        cx.spawn(async move |view, cx| {
            let eligible = request.await == Ok(true);
            let _ = view.update(cx, |view, cx| {
                if !view.sync_bound_selection() {
                    return;
                }
                let Some(handoff) = &mut view.bound_handoff else {
                    return;
                };
                if !handoff.active_visit
                    || handoff.visit != visit
                    || handoff.eligibility != Eligibility::Checking
                {
                    return;
                }
                handoff.eligibility = if eligible {
                    Eligibility::Eligible
                } else {
                    Eligibility::Refused
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn should_poll_bound(phase: BoundAttemptPhase, accepted_second: bool) -> bool {
    matches!(
        phase,
        BoundAttemptPhase::Running | BoundAttemptPhase::Stopping
    ) || (accepted_second && phase == BoundAttemptPhase::Unconfirmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bound_acp_project_wire::BoundRun;
    use crate::project_data::{Project, Snapshot, Thread};

    #[test]
    fn accepted_second_reconciles_only_by_read_while_unconfirmed() {
        assert!(should_poll_bound(BoundAttemptPhase::Unconfirmed, true));
        assert!(!should_poll_bound(BoundAttemptPhase::Unconfirmed, false));
        assert!(!should_poll_bound(BoundAttemptPhase::Completed, true));
    }

    #[test]
    fn only_exact_active_single_thread_catalog_can_attach() {
        const PROJECT: &str = "417195bb-38c8-4659-8380-60f06db746a9";
        const THREAD: &str = "2deee2d5-9f43-435d-8ff1-f6766cda6fd4";
        const COMMAND: &str = "f469df95-7a13-4b75-8e53-6835f5405398";
        let client =
            BoundAcpProjectClient::new("127.0.0.1:20000".parse().unwrap(), &"a".repeat(64))
                .unwrap();
        let handoff =
            BoundComposerHandoff::new(PROJECT.into(), THREAD.into(), COMMAND, client).unwrap();
        let mut snapshot = Snapshot {
            sequence: 2,
            projects: vec![Project {
                id: PROJECT.into(),
                title: "Approved project".into(),
            }],
            threads: vec![Thread {
                id: THREAD.into(),
                project_id: PROJECT.into(),
                title: "Approved thread".into(),
                archived_sequence: None,
            }],
        };
        assert_eq!(handoff.catalog_thread(&snapshot).as_deref(), Some(THREAD));
        snapshot.threads[0].archived_sequence = Some(2);
        assert!(handoff.catalog_thread(&snapshot).is_none());
        snapshot.threads[0].archived_sequence = None;
        snapshot.threads[0].project_id = THREAD.into();
        assert!(handoff.catalog_thread(&snapshot).is_none());
        snapshot.threads[0].project_id = PROJECT.into();
        snapshot.threads.push(snapshot.threads[0].clone());
        assert!(handoff.catalog_thread(&snapshot).is_none());
    }

    #[test]
    fn selected_windows_require_exact_two_command_catalog_and_only_allow_granted_stop() {
        const PROJECT: &str = "417195bb-38c8-4659-8380-60f06db746a9";
        const THREAD: &str = "2deee2d5-9f43-435d-8ff1-f6766cda6fd4";
        const FIRST: &str = "f469df95-7a13-4b75-8e53-6835f5405398";
        const SECOND: &str = "3fd656d4-36c8-4627-908e-c039e9746a2b";
        let new = |grant| {
            let client =
                BoundAcpProjectClient::new("127.0.0.1:20000".parse().unwrap(), &"a".repeat(64))
                    .unwrap();
            let client = if grant {
                client.with_second_stop_command(SECOND).unwrap()
            } else {
                client
            };
            BoundComposerHandoff::new(PROJECT.into(), THREAD.into(), FIRST, client).unwrap()
        };

        assert!(
            new(false)
                .with_selected_natural_followup(None, false)
                .is_none()
        );
        for id in [PROJECT, THREAD, FIRST, "malformed"] {
            assert!(
                new(false)
                    .with_selected_natural_followup(Some(id.into()), false)
                    .is_none()
            );
        }
        assert!(
            new(false)
                .with_selected_natural_followup(Some(SECOND.into()), true)
                .is_none()
        );
        let mut selected = new(false)
            .with_selected_natural_followup(Some(SECOND.into()), false)
            .unwrap();
        assert!(new(true).with_selected_second_stop(None, true).is_none());
        assert!(
            new(true)
                .with_selected_second_stop(Some(SECOND.into()), false)
                .is_none()
        );
        assert!(
            new(false)
                .with_selected_second_stop(Some(SECOND.into()), true)
                .is_none()
        );
        for id in [PROJECT, THREAD, FIRST, "malformed"] {
            assert!(
                new(true)
                    .with_selected_second_stop(Some(id.into()), true)
                    .is_none()
            );
        }
        let mut stoppable = new(true)
            .with_selected_second_stop(Some(SECOND.into()), true)
            .unwrap();
        let mut legacy = new(false)
            .with_second_command(Some(SECOND.into()), false)
            .unwrap();

        let mut snapshot = Snapshot {
            sequence: 2,
            projects: vec![Project {
                id: PROJECT.into(),
                title: "Demo".into(),
            }],
            threads: vec![Thread {
                id: THREAD.into(),
                project_id: PROJECT.into(),
                title: "Unrelated thread".into(),
                archived_sequence: None,
            }],
        };
        assert!(selected.catalog_thread(&snapshot).is_none());
        assert!(stoppable.catalog_thread(&snapshot).is_none());
        assert_eq!(legacy.catalog_thread(&snapshot).as_deref(), Some(THREAD));
        snapshot.threads[0].title = "Selected demo thread".into();
        assert_eq!(selected.catalog_thread(&snapshot).as_deref(), Some(THREAD));

        assert_eq!(stoppable.catalog_thread(&snapshot).as_deref(), Some(THREAD));

        for handoff in [&mut selected, &mut stoppable, &mut legacy] {
            handoff.active_visit = true;
            handoff.attempt.select(true);
            let send = handoff.attempt.begin_send("First prompt").unwrap();
            handoff.attempt.apply(
                send,
                Ok(BoundRun::Running {
                    prefix: String::new(),
                }),
            );
        }
        assert!(selected.attempt.can_stop());
        assert!(!selected.can_stop());
        assert!(legacy.can_stop());

        assert!(stoppable.attempt.can_stop());
        assert!(!stoppable.allows_stop());
        assert!(!stoppable.can_stop());

        for handoff in [&mut selected, &mut stoppable] {
            handoff.eligibility = Eligibility::Eligible;
            assert!(!handoff.can_stop());
            let second = handoff.second.as_mut().unwrap();
            second.select(true);
            let send = second.begin_send("Second prompt").unwrap();
            second.apply(
                send,
                Ok(BoundRun::Running {
                    prefix: String::new(),
                }),
            );
            assert!(matches!(handoff.active_slot(), BoundSlot::Second));
        }
        assert!(!selected.can_stop());
        assert!(stoppable.can_stop());
        stoppable.active_visit = false;
        assert!(!stoppable.can_stop());
    }

    #[test]
    fn completed_first_cannot_arm_second_without_server_confirmation() {
        const PROJECT: &str = "417195bb-38c8-4659-8380-60f06db746a9";
        const THREAD: &str = "2deee2d5-9f43-435d-8ff1-f6766cda6fd4";
        const FIRST: &str = "f469df95-7a13-4b75-8e53-6835f5405398";
        const SECOND: &str = "3fd656d4-36c8-4627-908e-c039e9746a2b";
        let client =
            BoundAcpProjectClient::new("127.0.0.1:20000".parse().unwrap(), &"a".repeat(64))
                .unwrap();
        let mut handoff = BoundComposerHandoff::new(PROJECT.into(), THREAD.into(), FIRST, client)
            .unwrap()
            .with_second_command(Some(SECOND.into()), false)
            .unwrap();
        handoff.active_visit = true;
        handoff.attempt.select(true);
        handoff.second.as_mut().unwrap().select(true);
        let key = handoff.attempt.begin_send("First exact prompt").unwrap();
        let first = BoundTurn {
            ordinal: 1,
            command_id: FIRST.into(),
            text: "First exact prompt".into(),
            reply: "First reply".into(),
            completed_at: "2026-12-07T00:00:01.000Z".into(),
        };
        handoff.turns[0] = handoff.attempt.apply(key, Ok(BoundRun::Completed(first)));
        assert_eq!(handoff.turns().count(), 1);
        assert!(handoff.can_check_eligibility());
        assert!(!handoff.can_send());
        handoff.eligibility = Eligibility::Refused;
        assert!(!handoff.can_send());

        handoff.eligibility = Eligibility::Eligible;
        assert!(handoff.can_send());
        let key = handoff
            .attempt_mut(BoundSlot::Second)
            .unwrap()
            .begin_send("Different prompt")
            .unwrap();
        assert!(!handoff.can_send());
        let second = BoundTurn {
            ordinal: 2,
            command_id: SECOND.into(),
            text: "Different prompt".into(),
            reply: "Second reply".into(),
            completed_at: "2026-12-07T00:00:02.000Z".into(),
        };
        handoff.turns[1] = handoff
            .attempt_mut(BoundSlot::Second)
            .unwrap()
            .apply(key, Ok(BoundRun::Completed(second)));
        assert_eq!(
            handoff.turns().map(|turn| turn.ordinal).collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(!handoff.can_check_eligibility());
        assert!(!handoff.can_send());
        assert!(!handoff.can_stop());
    }

    #[test]
    fn exact_second_stop_keeps_the_first_saved_turn_and_never_enables_another_send() {
        const PROJECT: &str = "417195bb-38c8-4659-8380-60f06db746a9";
        const THREAD: &str = "2deee2d5-9f43-435d-8ff1-f6766cda6fd4";
        const FIRST: &str = "f469df95-7a13-4b75-8e53-6835f5405398";
        const SECOND: &str = "3fd656d4-36c8-4627-908e-c039e9746a2b";
        let client =
            BoundAcpProjectClient::new("127.0.0.1:20000".parse().unwrap(), &"a".repeat(64))
                .unwrap()
                .with_second_stop_command(SECOND)
                .unwrap();
        let mut handoff = BoundComposerHandoff::new(PROJECT.into(), THREAD.into(), FIRST, client)
            .unwrap()
            .with_second_command(Some(SECOND.into()), true)
            .unwrap();
        handoff.active_visit = true;
        handoff.eligibility = Eligibility::Eligible;
        handoff.turns[0] = Some(BoundTurn {
            ordinal: 1,
            command_id: FIRST.into(),
            text: "First prompt".into(),
            reply: "First saved reply".into(),
            completed_at: "2026-12-07T00:00:01.000Z".into(),
        });
        let second = handoff.second.as_mut().unwrap();
        second.select(true);
        let send = second.begin_send("Keep second draft").unwrap();
        second.apply(
            send,
            Ok(BoundRun::Running {
                prefix: String::new(),
            }),
        );
        assert!(handoff.can_stop());
        let second = handoff.second.as_mut().unwrap();
        let stop = second.begin_stop().unwrap();
        assert!(second.apply(stop, Ok(BoundRun::Stopped)).is_none());
        assert_eq!(second.submitted(), Some("Keep second draft"));
        assert_eq!(handoff.phase(), BoundAttemptPhase::Stopped);
        assert_eq!(
            handoff.turns().map(|turn| turn.ordinal).collect::<Vec<_>>(),
            [1]
        );
        assert!(!handoff.can_send() && !handoff.can_stop());
        assert!(!handoff.can_check_eligibility());
    }
}
