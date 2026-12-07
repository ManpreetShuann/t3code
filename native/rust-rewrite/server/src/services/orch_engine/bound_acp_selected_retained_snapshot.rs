//! A read-only native transcript from an explicitly retired selected owner.
//! No original bounded/scope fallback, provider calls, or restart/reattach.

use rusqlite::Transaction;

use super::{
    bound_acp_actor::BoundAcpOwnerSend,
    bound_acp_native_history::{
        BoundAcpNativeHistory, BoundAcpNativeHistoryScope, read_bound_acp_native_history_in,
    },
    bound_acp_owned_store::SelectedRetiredArtifact,
    bound_acp_selected_enrollment::SelectedEnrollmentProof,
    bound_acp_start::BoundAcpStart,
    first_send::FirstSendIds,
    first_send_sqlite::FirstSendRequest,
    ids::{CommandId, MessageId, ProjectId, ThreadId, Timestamp},
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

/// The native saved prompt and reply, without live or executable state.
#[derive(PartialEq, Eq)]
pub struct SelectedCompletedTranscript {
    pub project_id: ProjectId,
    pub thread_id: ThreadId,
    pub command_id: CommandId,
    pub user_message_id: MessageId,
    pub assistant_message_id: MessageId,
    pub prompt: String,
    pub reply: String,
    pub completed_at: String,
    pub snapshot_sequence: u64,
}

/// In-process supervisor custody of the exact confirmed binding and admitted
/// send. It has no live handle and cannot be built from a caller's path.
pub(super) struct SelectedRetiredProof {
    binding: BoundAcpStart,
    send: BoundAcpOwnerSend,
    accepted_at: Timestamp,
}

impl SelectedRetiredProof {
    pub(super) fn new(
        binding: BoundAcpStart,
        send: BoundAcpOwnerSend,
        accepted_at: Timestamp,
    ) -> Self {
        Self {
            binding,
            send,
            accepted_at,
        }
    }

    pub(super) fn command_id(&self) -> &CommandId {
        self.send.command.command_id()
    }

    pub(super) fn validate_completed(
        &self,
        store: &Store,
        enrollment: &SelectedEnrollmentProof,
    ) -> Stored<SelectedCompletedTranscript> {
        let tx = store
            .connection()
            .unchecked_transaction()
            .map_err(|_| refused())?;
        let transcript = self
            .validate_in(store, &tx, enrollment)
            .map_err(|_| refused())?;
        tx.commit().map_err(|_| refused())?;
        Ok(transcript)
    }

    fn validate_in(
        &self,
        store: &Store,
        tx: &Transaction<'_>,
        enrollment: &SelectedEnrollmentProof,
    ) -> Stored<SelectedCompletedTranscript> {
        let binding = &self.binding;
        let thread = binding.thread();
        let send = &self.send;
        let scope = BoundAcpNativeHistoryScope {
            project: binding.project(),
            thread,
            command: self.command_id(),
        };
        let request = FirstSendRequest {
            thread,
            message: &send.message,
            target: FirstSendIds {
                run: &send.run,
                attempt: &send.attempt,
                root: &send.root,
                provider_thread: binding.provider_thread(),
                checkpoint_scope: &send.checkpoint_scope,
                instance: binding.instance(),
            },
            provider_template: binding.idle(),
            model: &send.model,
            accepted_at: &self.accepted_at,
        };
        let (BoundAcpNativeHistory::Completed(turn), Some((user, assistant))) =
            read_bound_acp_native_history_in(store, tx, scope, binding, &send.command, request)?
        else {
            return Err(refused());
        };
        enrollment.verify_completed_scope_in(tx, binding, &turn.completed_at)?;
        let sequence =
            u64::try_from(EventStore::new(store).latest_agent_sequence(Some(thread.as_str()))?)
                .ok()
                .filter(|seq| (1..=9_007_199_254_740_991).contains(seq))
                .ok_or_else(refused)?;
        Ok(SelectedCompletedTranscript {
            project_id: binding.project().clone(),
            thread_id: thread.clone(),
            command_id: turn.command_id,
            user_message_id: user,
            assistant_message_id: assistant,
            prompt: turn.text,
            reply: turn.reply,
            completed_at: turn.completed_at,
            snapshot_sequence: sequence,
        })
    }
}

impl SelectedRetiredArtifact {
    /// Re-open only the one completed native pair for this exact command.
    /// The original writer is gone, and no provider or outbox is opened.
    pub fn read_completed(&self, expected: &CommandId) -> Stored<SelectedCompletedTranscript> {
        if expected != self.proof().command_id() {
            return Err(refused());
        }
        let store = self.open_readonly()?;
        self.proof().validate_completed(&store, self.enrollment())
    }
}

fn refused() -> StoreError {
    StoreError("selected retired ACP transcript unavailable".into())
}
