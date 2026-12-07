//! The existing project composer can be given exactly one launch-owned ACP route.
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
    turn: Option<BoundTurn>,
    in_flight: Option<BoundAttemptKey>,
    last_observed: Option<BoundAttemptKey>,
    active_visit: bool,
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
            turn: None,
            in_flight: None,
            last_observed: None,
            active_visit: false,
        })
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
            && thread.archived_sequence.is_none())
        .then(|| thread.id.clone())
    }

    pub(super) fn phase(&self) -> BoundAttemptPhase {
        self.attempt.phase()
    }

    pub(super) fn prefix(&self) -> &str {
        self.attempt.prefix()
    }

    pub(super) fn turn(&self) -> Option<&BoundTurn> {
        self.turn.as_ref()
    }

    pub(super) fn busy(&self) -> bool {
        self.in_flight.is_some()
    }

    pub(super) fn can_send(&self) -> bool {
        self.attempt.can_send() && !self.busy()
    }
}

#[derive(Clone, Copy)]
pub(super) enum BoundOp {
    Send,
    Stop,
    Status,
    History,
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
                handoff.attempt.select(active);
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
        let input = self.chat_input.read(cx);
        let draft = input.draft();
        let Some(handoff) = &mut self.bound_handoff else {
            return;
        };
        if !handoff.active_visit || (handoff.busy() && !matches!(op, BoundOp::Stop)) {
            return;
        }
        let key = match op {
            BoundOp::Send if input.can_send() => handoff.attempt.begin_send(draft),
            BoundOp::Send => None,
            BoundOp::Stop => handoff.attempt.begin_stop(),
            BoundOp::Status | BoundOp::History => handoff.attempt.begin_read(),
        };
        let Some(key) = key else { return };
        handoff.in_flight = Some(key);
        handoff.last_observed = None;
        let client = handoff.client.clone();
        let command = handoff.attempt.command_id().to_owned();
        let submitted = handoff.attempt.submitted().map(str::to_owned);
        let executor = cx.background_executor().clone();
        let request = executor.spawn(async move {
            match op {
                BoundOp::Send => submitted
                    .as_deref()
                    .ok_or("The original draft was not captured.")
                    .and_then(|draft| client.send(&command, draft)),
                BoundOp::Stop => client.stop(&command, submitted.as_deref()),
                BoundOp::Status => client.status(&command, submitted.as_deref()),
                BoundOp::History => client.history(&command, submitted.as_deref()),
            }
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let keep_polling = view
                .update(cx, |view, cx| {
                    if !view.sync_bound_selection() {
                        return false;
                    }
                    let Some(handoff) = &mut view.bound_handoff else {
                        return false;
                    };
                    if handoff.in_flight != Some(key) {
                        return false;
                    }
                    handoff.in_flight = None;
                    handoff.last_observed = Some(key);
                    if let Some(turn) = handoff.attempt.apply(key, result) {
                        view.chat_input.update(cx, |input, cx| {
                            if input.draft() == turn.text.as_str() {
                                input.set_draft("", cx);
                            }
                        });
                        handoff.turn = Some(turn);
                    }
                    let keep_polling = matches!(
                        handoff.phase(),
                        BoundAttemptPhase::Running | BoundAttemptPhase::Stopping
                    );
                    cx.notify();
                    keep_polling
                })
                .unwrap_or(false);
            if keep_polling && polls_left > 0 {
                executor.timer(Duration::from_secs(1)).await;
                let _ = view.update(cx, |view, cx| {
                    let current = view.selected_bound().is_some_and(|handoff| {
                        handoff.active_visit
                            && handoff.last_observed == Some(key)
                            && matches!(
                                handoff.phase(),
                                BoundAttemptPhase::Running | BoundAttemptPhase::Stopping
                            )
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_data::{Project, Snapshot, Thread};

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
}
