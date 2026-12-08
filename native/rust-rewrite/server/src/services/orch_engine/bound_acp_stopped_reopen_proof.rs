//! Read-only evidence for a generated original stopped turn. The
//! owner must first prove trusted peer EOF and reopen its exact, private
//! generated file using the sealed Event Shell genesis/identity checks.
//! This helper opens no paths and is not a general original history API.

use rusqlite::params;

use super::{
    bound_acp_actor::BoundAcpOwnerSend,
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_original_history::{BoundAcpOriginalHistory, read_bound_acp_original_history_in},
    bound_acp_start::BoundAcpStart,
    bound_acp_stop_begin::read_original_thread_stop_sequence,
    command::ServerCommand,
    first_send::FirstSendIds,
    first_send_sqlite::FirstSendRequest,
    ids::{CommandId, ProjectId, ThreadId, Timestamp},
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

/// Typed marker only: no prompt, provisional prefix, message projection,
/// file handle, peer handle, or ability to resume a run.
#[derive(Eq, PartialEq)]
pub struct StoppedReopenProof {
    project: ProjectId,
    thread: ThreadId,
    send_command: CommandId,
    stop_command: CommandId,
    stop_sequence: u64,
    terminal_sequence: u64,
}

impl StoppedReopenProof {
    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub fn commands(&self) -> (&CommandId, &CommandId) {
        (&self.send_command, &self.stop_command)
    }

    pub fn sequences(&self) -> (u64, u64) {
        (self.stop_sequence, self.terminal_sequence)
    }
}

const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;

/// Read only after the supervisor closed every writer. The exact supplied
/// original Stop command is the independently granted one already admitted
/// by the actor; never recover/synthesize it from persisted rows. The original
/// receipt reader uses a separate read transaction; exclusive ownership of
/// the retired immutable file is a precondition for this helper.
pub(super) fn prove_stopped_reopen(
    store: &Store,
    binding: &BoundAcpStart,
    send: &BoundAcpOwnerSend,
    accepted_at: &Timestamp,
    stop: &ServerCommand,
) -> Stored<StoppedReopenProof> {
    if !store.connection().is_readonly("main")?
        || !store.connection().is_autocommit()
        || stop.command_id() == send.command.command_id()
    {
        return Err(refused());
    }
    let stop_sequence = read_original_thread_stop_sequence(
        store,
        binding,
        stop,
        &send.run,
        &send.attempt,
        &send.root,
    )?;
    let tx = store.connection().unchecked_transaction()?;
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: send.command.command_id(),
    };
    let request = FirstSendRequest {
        thread: binding.thread(),
        message: &send.message,
        model: &send.model,
        accepted_at,
        provider_template: binding.idle(),
        target: FirstSendIds {
            run: &send.run,
            attempt: &send.attempt,
            root: &send.root,
            checkpoint_scope: &send.checkpoint_scope,
            provider_thread: binding.provider_thread(),
            instance: binding.instance(),
        },
    };
    if !matches!(
        read_bound_acp_original_history_in(store, &tx, scope, binding, &send.command, request)?,
        BoundAcpOriginalHistory::Interrupted
    ) {
        return Err(refused());
    }

    let turn = format!("acp-text-turn:{}:1", send.attempt.as_str());
    let effect = format!(
        "effect:{}:provider-turn.interrupt:{turn}",
        stop.command_id()
    );
    // The earlier receipt check proves this exact effect and signal were
    // accepted, not that delivery settled. Also require the original stopped
    // provider turn, acknowledged lease and matching interruption result. A
    // user message is the only persisted conversation row.
    // The interrupt result is a root-owned child of the exact Stop signal.
    // First bound ACP records the provider turn separately and intentionally
    // leaves the root/result providerTurnId null; the request links the turn.
    let settled: bool = tx.query_row(
        "SELECT
          (SELECT count(*) FROM projection_projects)=1
          AND (SELECT count(*) FROM orchestration_v2_projection_threads)=1
          AND (SELECT count(*) FROM orchestration_v2_projection_runs)=1
          AND (SELECT count(*) FROM orchestration_v2_projection_provider_turns)=1
          AND (SELECT count(*) FROM orchestration_v2_projection_messages)=1
          AND EXISTS(SELECT 1 FROM orchestration_v2_projection_messages
            WHERE thread_id=?1 AND run_id=?2 AND node_id=?3 AND message_id=?8
              AND role='user' AND streaming=0)
          AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
            WHERE type NOT IN ('user_message','run_interrupt_request','run_interrupt_result'))
          AND (SELECT count(*) FROM orchestration_v2_projection_turn_items)=3
          AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
            WHERE thread_id=?1 AND run_id=?2 AND node_id=?3 AND provider_thread_id=?6
              AND provider_turn_id IS NULL AND parent_item_id IS NULL
              AND type='user_message' AND status='completed' AND ordinal=1)
          AND EXISTS(
            SELECT 1 FROM orchestration_v2_projection_provider_turns t
            JOIN orchestration_v2_projection_runs r ON r.run_id=?2 AND r.thread_id=t.thread_id
            JOIN orchestration_v2_projection_nodes n ON n.node_id=t.node_id
              AND n.thread_id=t.thread_id AND n.run_id=r.run_id
            JOIN orchestration_v2_projection_turn_items i ON i.thread_id=n.thread_id
              AND i.run_id=n.run_id AND i.node_id=n.node_id
              AND i.provider_thread_id=n.provider_thread_id
              AND i.provider_turn_id IS n.provider_turn_id
            JOIN orchestration_v2_projection_turn_items p ON p.turn_item_id=i.parent_item_id
            WHERE t.provider_turn_id=?4 AND t.thread_id=?1 AND t.node_id=?3
              AND t.run_attempt_id=?5 AND t.provider_thread_id=?6 AND t.ordinal=1
              AND t.status='interrupted' AND r.status='interrupted'
              AND n.root_node_id=?3 AND n.parent_node_id IS NULL AND n.kind='root_turn'
              AND n.provider_thread_id=?6 AND n.provider_turn_id IS NULL AND n.status='interrupted'
              AND t.completed_at=r.completed_at AND t.completed_at=n.completed_at
              AND t.completed_at=i.updated_at
              AND i.type='run_interrupt_result' AND i.status='interrupted'
              AND CASE WHEN typeof(n.payload_json)='text' AND octet_length(n.payload_json)<=131072
                    AND json_valid(n.payload_json)
                  THEN json_type(n.payload_json,'$.providerTurnId')='null'
                  ELSE 0 END
              AND CASE WHEN typeof(i.payload_json)='text' AND octet_length(i.payload_json)<=131072
                    AND json_valid(i.payload_json)
                  THEN json_type(i.payload_json,'$.providerTurnId')='null'
                    AND json_extract(i.payload_json,'$.parentItemId')=p.turn_item_id
                  ELSE 0 END
              AND p.type='run_interrupt_request' AND p.status='completed'
              AND p.thread_id=?1 AND p.run_id=?2 AND p.node_id=?3 AND p.provider_turn_id=?4
              AND p.provider_thread_id=?6 AND p.parent_item_id IS NULL
              AND p.ordinal<i.ordinal)
          AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
            WHERE effect_id=?7 AND thread_id=?1 AND effect_type='provider-turn.interrupt'
              AND status='succeeded' AND attempt_count=1 AND lease_owner IS NULL
              AND lease_expires_at IS NULL AND last_error IS NULL
              AND completed_at IS NOT NULL AND completed_at=updated_at)",
        params![
            binding.thread().as_str(),
            send.run.as_str(),
            send.root.as_str(),
            &turn,
            send.attempt.as_str(),
            binding.provider_thread().as_str(),
            effect,
            send.message.as_str(),
        ],
        |row| row.get(0),
    )?;
    let terminal_sequence = u64::try_from(
        EventStore::new(store).latest_agent_sequence(Some(binding.thread().as_str()))?,
    )
    .map_err(|_| refused())?;
    if !settled || !settlement_sequences(stop_sequence, terminal_sequence) {
        return Err(refused());
    }
    tx.commit()?;
    Ok(StoppedReopenProof {
        project: binding.project().clone(),
        thread: binding.thread().clone(),
        send_command: send.command.command_id().clone(),
        stop_command: stop.command_id().clone(),
        stop_sequence,
        terminal_sequence,
    })
}

fn settlement_sequences(stop: u64, terminal: u64) -> bool {
    (1..terminal).contains(&stop) && terminal <= MAX_SEQUENCE
}

fn refused() -> StoreError {
    StoreError("stopped original transcript reopen is unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_receipt_alone_or_outside_wire_sequences_is_not_settlement() {
        assert!(settlement_sequences(3, 8));
        assert!(!settlement_sequences(8, 8));
        assert!(!settlement_sequences(8, 3));
        assert!(!settlement_sequences(0, 3));
        assert!(!settlement_sequences(MAX_SEQUENCE, MAX_SEQUENCE + 1));
    }
}
