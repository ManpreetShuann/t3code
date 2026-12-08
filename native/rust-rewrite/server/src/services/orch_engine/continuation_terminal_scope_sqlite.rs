//! Proves the sole historical rows a second ACP preview terminal may omit.

use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use uuid::{Uuid, Variant, Version};

use super::{
    bound_acp_continuation_checkpoint::CANCELLED_BOUND_ACP_CHECKPOINT_REASON,
    bound_acp_continuation_proof::{BoundAcpContinuationInput, require_bound_predecessor_terminal},
    bound_acp_second_owner::SecondGenesis,
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    continuation_outcome_sqlite::read_second_send_outcome,
    continuation_plan::{ContinuationPredecessor, plan_continuation_in_cwd},
    continuation_proof_sqlite::PreviewIdentity,
    continuation_sqlite::ContinuationRequest,
    continuation_start_snapshot_sqlite::{ContinuationStartScope, load_terminal_predecessor},
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendOutcome, FirstSendRequest, read_first_send_outcome},
    ids::{CheckpointScopeId, IdAllocator, MessageId, NodeId, RunAttemptId, Timestamp},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    project_preview::PREVIEW_MODEL,
    run_completion::RootCompletionScope,
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    continuation_outcome_sqlite::read_wire_second_send_outcome,
    continuation_proof_sqlite::require_wire_turn_ref,
    continuation_start_snapshot_sqlite::load_preview_terminal_predecessor,
};

const MAX: i64 = 16 * 1024;
const BOUND_MAX: i64 = 128 * 1024;

pub(super) struct ProvedHistory {
    run: String,
    attempt: String,
    node: String,
    turn: String,
    checkpoint: String,
    messages: Vec<String>,
    items: Vec<String>,
}

impl ProvedHistory {
    pub(super) fn omitted(&self, table: &str) -> &[String] {
        match table {
            "orchestration_v2_projection_runs" => std::slice::from_ref(&self.run),
            "orchestration_v2_projection_run_attempts" => std::slice::from_ref(&self.attempt),
            "orchestration_v2_projection_nodes" => std::slice::from_ref(&self.node),
            "orchestration_v2_projection_provider_turns" => std::slice::from_ref(&self.turn),
            "orchestration_v2_projection_checkpoint_scopes" => {
                std::slice::from_ref(&self.checkpoint)
            }
            "orchestration_v2_projection_messages" => &self.messages,
            "orchestration_v2_projection_turn_items" => &self.items,
            _ => &[],
        }
    }
}

pub(super) fn prove_second_terminal(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    terminal: &RootCompletionScope<'_>,
) -> Stored<ProvedHistory> {
    prove_preview_second_terminal(store, tx, current, terminal, PreviewIdentity::Generated)
}

pub(super) fn prove_wire_second_terminal(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    terminal: &RootCompletionScope<'_>,
) -> Stored<ProvedHistory> {
    prove_preview_second_terminal(store, tx, current, terminal, PreviewIdentity::Wire)
}

/// Prove the first and second immutable intake scopes and the observed
/// terminal second provider row before hiding only the exact first artifacts.
pub(super) fn prove_bound_second_terminal(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    terminal: &RootCompletionScope<'_>,
    genesis: SecondGenesis<'_>,
) -> Stored<ProvedHistory> {
    prove_bound_second_terminal_for(
        store,
        tx,
        input,
        terminal,
        BoundTerminalStatus::Completed,
        genesis,
    )
}

/// Prove the exact second interrupted projection and immutable first history.
/// This reads state only: it does not validate or acknowledge a Stop delivery.
pub(super) fn prove_bound_second_interrupted_terminal(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    terminal: &RootCompletionScope<'_>,
    genesis: SecondGenesis<'_>,
) -> Stored<ProvedHistory> {
    prove_bound_second_terminal_for(
        store,
        tx,
        input,
        terminal,
        BoundTerminalStatus::Interrupted,
        genesis,
    )
}

enum BoundTerminalStatus {
    Completed,
    Interrupted,
}

impl BoundTerminalStatus {
    const fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
        }
    }
}

fn prove_bound_second_terminal_for(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    terminal: &RootCompletionScope<'_>,
    status: BoundTerminalStatus,
    genesis: SecondGenesis<'_>,
) -> Stored<ProvedHistory> {
    let bound = input.binding;
    let first = &input.first;
    let second = &input.second;
    let old = first.target;
    let next = second.target;
    let thread = bound.thread().as_str();
    let provider = bound.provider_thread().as_str();
    let instance = bound.instance().as_str();
    let command = input.second_command;
    let first_command = input.first_command;
    let second_turn = format!("acp-text-turn:{}:2", next.attempt);
    if (matches!(status, BoundTerminalStatus::Interrupted) && !genesis.allows_stop())
        || !std::ptr::eq(store.connection(), &**tx)
        || tx.is_autocommit()
        || terminal.thread != bound.thread()
        || terminal.thread != second.thread
        || terminal.run != next.run
        || terminal.attempt != next.attempt
        || terminal.root_node != next.root
        || terminal.provider_thread != bound.provider_thread()
        || terminal.provider_thread != next.provider_thread
        || terminal.instance != bound.instance()
        || terminal.instance != next.instance
        || terminal.checkpoint_scope != next.checkpoint_scope
        || terminal.driver != "acp"
        || terminal.provider_turn.as_str() != second_turn
        || second.project != bound.project()
        || second.prior_run != old.run
        || second.prior_ordinal != 1
        || first.model != second.model
        || old.run == next.run
        || old.attempt == next.attempt
        || old.root == next.root
        || old.checkpoint_scope == next.checkpoint_scope
        || first.message == second.message
        || first_command.command_id() == command.command_id()
    {
        return Err(refused());
    }

    // Native scratch starts with its first Send. Both alternate streams
    // must independently prove their own exact creation event at version 0.
    let first_offset = match genesis {
        SecondGenesis::Native(_) => 0,
        #[cfg(unix)]
        SecondGenesis::EventShell(witness) => {
            witness.verify_activated_in_transaction(tx, bound)?;
            1
        }
        SecondGenesis::Selected(witness) | SecondGenesis::SelectedStoppable(witness) => {
            witness.verify_immutable_creation_in(tx)?;
            1
        }
    };
    bound_batch_limited(
        tx,
        first_command.command_id().as_str(),
        thread,
        true,
        first_offset,
        BOUND_MAX,
    )?;
    let completed =
        require_bound_predecessor_terminal(store, tx, bound, first_command, first, input.live)?;
    if utc(&completed)? > utc(second.accepted_at.as_str())? {
        return Err(refused());
    }
    let mut history = ProvedHistory {
        run: old.run.to_string(),
        attempt: old.attempt.to_string(),
        node: old.root.to_string(),
        turn: format!("acp-text-turn:{}:1", old.attempt),
        checkpoint: old.checkpoint_scope.to_string(),
        messages: Vec::with_capacity(2),
        items: Vec::with_capacity(2),
    };
    let prior = HistoricalArtifactScope {
        thread,
        run: old.run.as_str(),
        node: old.root.as_str(),
        provider,
        limit: BOUND_MAX,
    };
    prove_bound_first_root(tx, &prior, old, &history.turn, &completed)?;
    let previous = read_early_thread_replay(store, first_command)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let [
        _,
        first_run,
        _,
        _,
        first_checkpoint,
        first_prompt,
        first_item,
    ] = previous.stored_events.as_slice()
    else {
        return Err(refused());
    };
    if first_run.event.payload["ordinal"] != 1 {
        return Err(refused());
    }
    prove_bound_checkpoint(
        tx,
        &prior,
        old.checkpoint_scope.as_str(),
        bound.cwd(),
        &first_checkpoint.event.payload,
    )?;
    let prior_prompt = first.message.as_str();
    prove_message(
        tx,
        &prior,
        prior_prompt,
        "user",
        &first_prompt.event.payload,
    )?;
    let prior_item = first_item.event.payload["id"]
        .as_str()
        .ok_or_else(refused)?;
    prove_item(
        tx,
        &prior,
        prior_item,
        "user_message",
        "completed",
        (None, None),
        Some(&first_item.event.payload),
    )?;

    let prior_reply = format!("acp-text-reply:{}", history.turn);
    let prior_reply_item = bound_message_item_id(&prior_reply);
    let reply_fact = canonical_wire_reply(read_historical_fact(
        tx,
        &prior,
        &prior_reply,
        "message.updated",
    )?)?;
    prove_message(tx, &prior, &prior_reply, "assistant", &reply_fact)?;
    let reply_item_fact = read_historical_fact(tx, &prior, &prior_reply_item, "turn-item.updated")?;
    prove_item(
        tx,
        &prior,
        &prior_reply_item,
        "assistant_message",
        "completed",
        (Some(&history.turn), None),
        Some(&reply_item_fact),
    )?;
    if first_item.event.payload["ordinal"] != 1
        || reply_item_fact["messageId"] != prior_reply
        || reply_item_fact["phase"] != "final_answer"
        || reply_item_fact["text"] != reply_fact["text"]
        || reply_item_fact["streaming"] != false
        || reply_item_fact["updatedAt"] != completed
        || reply_item_fact["completedAt"] != completed
    {
        return Err(refused());
    }
    let next_item_ordinal = reply_item_fact["ordinal"]
        .as_u64()
        .and_then(|v| v.checked_add(1))
        .filter(|v| (3..=9_007_199_254_740_991).contains(v))
        .ok_or_else(refused)?;
    history
        .messages
        .extend([prior_prompt.to_owned(), prior_reply]);
    history
        .items
        .extend([prior_item.to_owned(), prior_reply_item]);

    bound_batch_limited(
        tx,
        command.command_id().as_str(),
        thread,
        false,
        first_offset,
        BOUND_MAX,
    )?;
    let receipt = read_early_thread_replay(store, command)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let [
        provider_event,
        _,
        _,
        _,
        checkpoint_event,
        message_event,
        item_event,
    ] = receipt.stored_events.as_slice()
    else {
        return Err(refused());
    };
    let provider_created = provider_event.event.payload["createdAt"]
        .as_str()
        .ok_or_else(refused)?;
    if utc(provider_created)? > utc(&completed)? {
        return Err(refused());
    }
    let mut prior_provider = bound.idle().clone();
    prior_provider["firstRunOrdinal"] = json!(1);
    prior_provider["lastRunOrdinal"] = json!(1);
    prior_provider["createdAt"] = json!(provider_created);
    prior_provider["updatedAt"] = json!(completed);
    let dispatch = bind_ordinary_text_dispatch(command, second.thread, second.message)
        .map_err(|_| refused())?;
    let mut recorded = IdAllocator::seeded(
        receipt
            .stored_events
            .iter()
            .map(|row| row.event.base.id.as_str()),
    );
    let plan = plan_continuation_in_cwd(
        &dispatch,
        next,
        ContinuationPredecessor {
            run: old.run,
            ordinal: 1,
            provider: &prior_provider,
            item_ordinal: next_item_ordinal,
        },
        second.model,
        second.accepted_at,
        &mut recorded,
        bound.cwd(),
    )
    .map_err(|_| refused())?;
    if !receipt
        .stored_events
        .iter()
        .map(|row| &row.event)
        .eq(plan.events.iter())
    {
        return Err(refused());
    }

    let successor = HistoricalArtifactScope {
        thread,
        run: next.run.as_str(),
        node: next.root.as_str(),
        provider,
        limit: BOUND_MAX,
    };
    prove_bound_checkpoint(
        tx,
        &successor,
        next.checkpoint_scope.as_str(),
        bound.cwd(),
        &checkpoint_event.event.payload,
    )?;
    prove_message(
        tx,
        &successor,
        second.message.as_str(),
        "user",
        &message_event.event.payload,
    )?;
    let successor_item = item_event.event.payload["id"]
        .as_str()
        .ok_or_else(refused)?;
    prove_item(
        tx,
        &successor,
        successor_item,
        "user_message",
        "completed",
        (None, None),
        Some(&item_event.event.payload),
    )?;

    let checkpoint = format!("effect:checkpoint.capture:{}", old.run);
    let (started, ended, ack, app_at, turn_raw): (String,String,String,String,String) = tx.query_row(
        "SELECT turn.started_at,turn.completed_at,start.completed_at,app.updated_at,turn.payload_json
         FROM orchestration_v2_projection_provider_turns turn
         JOIN orchestration_v2_projection_provider_threads peer
           ON peer.thread_id=turn.thread_id AND peer.provider_thread_id=turn.provider_thread_id
         JOIN orchestration_v2_projection_threads app ON app.thread_id=turn.thread_id
         JOIN orchestration_v2_effect_outbox start ON start.thread_id=turn.thread_id
         JOIN orchestration_v2_effect_outbox capture ON capture.thread_id=turn.thread_id
         JOIN orchestration_command_receipts receipt ON receipt.command_id=start.command_id
         WHERE turn.thread_id=?1 AND turn.provider_turn_id=?2 AND turn.provider_thread_id=?3
           AND turn.node_id=?4 AND turn.run_attempt_id=?5 AND turn.ordinal=2 AND turn.status=?20
           AND turn.completed_at IS NOT NULL AND turn.started_at IS NOT NULL
           AND typeof(turn.payload_json)='text' AND octet_length(turn.payload_json)<=?6
           AND peer.provider_session_id=?7 AND peer.provider_instance_id=?8 AND peer.driver='acp'
           AND peer.status='active' AND peer.owner_node_id IS NULL
           AND peer.first_run_ordinal=1 AND peer.last_run_ordinal=2
           AND app.project_id=?9 AND app.provider_instance_id=?8 AND app.active_provider_thread_id=?3
           AND app.archived_at IS NULL AND app.deleted_at IS NULL AND app.fork_run_ids_json IS NULL
           AND start.effect_id=?10 AND start.command_id=?11 AND start.effect_type='provider-turn.start'
           AND start.status='succeeded' AND start.attempt_count=1 AND start.lease_owner IS NULL
           AND start.lease_expires_at IS NULL AND start.last_error IS NULL
           AND start.created_at=?12 AND start.available_at=?12 AND start.completed_at=start.updated_at
           AND start.payload_json=?13
           AND receipt.aggregate_kind='thread' AND receipt.aggregate_id=?1
           AND receipt.status='accepted' AND receipt.error IS NULL AND receipt.command_type='message.dispatch'
           AND receipt.accepted_at=?12 AND receipt.result_sequence=?14
           AND capture.effect_id=?15 AND capture.command_id=?16 AND capture.effect_type='checkpoint.capture'
           AND capture.status='cancelled' AND capture.attempt_count=0 AND capture.lease_owner IS NULL
           AND capture.lease_expires_at IS NULL AND capture.last_error=?17
           AND capture.created_at=?18 AND capture.available_at=?18 AND capture.payload_json=?19
           AND capture.completed_at=?12 AND capture.updated_at=?12
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox other
               WHERE other.thread_id=?1 AND other.status IN ('pending','running','failed'))
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_turn_item_positions pos
               WHERE pos.thread_id=?1 AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items item
                   WHERE item.thread_id=pos.thread_id AND item.turn_item_id=pos.turn_item_id AND item.ordinal=pos.ordinal))",
        params![thread,second_turn,provider,next.root.as_str(),next.attempt.as_str(),BOUND_MAX,
            bound.session().as_str(),instance,bound.project().as_str(),plan.effect.id.as_str(),
            command.command_id().as_str(),second.accepted_at.as_str(),plan.effect.request.to_wire().to_string(),
            receipt.sequence,checkpoint,format!("command:{checkpoint}"),CANCELLED_BOUND_ACP_CHECKPOINT_REASON,
            completed,json!({"type":"checkpoint.capture","runId":old.run,"scopeId":old.checkpoint_scope}).to_string(),status.as_str()],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    ).map_err(|_| refused())?;
    let turn = value(&turn_raw)?;
    // The provider-terminal projector already advanced the application
    // clock to the exact completed observation. Neither a zero-duration
    // turn nor a local Start ACK preceding wire completion is required.
    if utc(second.accepted_at.as_str())? > utc(&started)?
        || utc(&app_at)? != utc(&ended)?
        || utc(&started)? > utc(&ack)?
        || utc(&started)? > utc(&ended)?
        || turn.get("promptDropped").is_some()
        || turn["nativeThreadRef"]
            != json!({"driver":"acp","nativeId":bound.native_session(),"strength":"strong"})
        || turn.get("nativeTurnRef") != Some(&Value::Null)
        || turn["completedAt"] != ended
    {
        return Err(refused());
    }
    if let SecondGenesis::Selected(witness) | SecondGenesis::SelectedStoppable(witness) = genesis {
        // The prior projector may advance only the clock of the exact
        // enrolled thread. Recheck the whole scope at the terminal clock.
        witness.verify_completed_scope_in(tx, bound, &ended)?;
    }
    Ok(history)
}

fn prove_bound_checkpoint(
    tx: &Transaction<'_>,
    scope: &HistoricalArtifactScope<'_>,
    id: &str,
    cwd: &str,
    fact: &Value,
) -> Stored<()> {
    let raw: String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
         WHERE scope_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4 AND provider_thread_id=?5
           AND kind='root_run' AND parent_scope_id IS NULL AND ordinal_within_parent=0
           AND advances_app_run_count=1 AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![id,scope.thread,scope.run,scope.node,scope.provider,scope.limit], |row| row.get(0),
    ).map_err(|_| refused())?;
    if value(&raw)? != *fact || fact["cwd"] != cwd {
        return Err(refused());
    }
    Ok(())
}

fn prove_bound_first_root(
    tx: &Transaction<'_>,
    scope: &HistoricalArtifactScope<'_>,
    ids: FirstSendIds<'_>,
    turn: &str,
    completed: &str,
) -> Stored<()> {
    let (run, attempt, node): (String, String, String) = tx.query_row(
        "SELECT r.payload_json,a.payload_json,n.payload_json
         FROM orchestration_v2_projection_runs r
         JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id
            AND a.thread_id=r.thread_id AND a.attempt_id=?2
         JOIN orchestration_v2_projection_nodes n ON n.node_id=a.root_node_id
            AND n.thread_id=r.thread_id AND n.run_id=r.run_id
         WHERE r.run_id=?1 AND r.thread_id=?3 AND r.provider_thread_id=?4
           AND r.provider_instance_id=?5 AND r.ordinal=1 AND r.status='completed' AND r.completed_at=?6
           AND a.root_node_id=?7 AND a.provider_thread_id=?4 AND a.provider_instance_id=?5
           AND a.attempt_ordinal=1 AND a.status='completed'
           AND (a.provider_turn_id IS NULL OR a.provider_turn_id=?8)
           AND n.root_node_id=?7 AND n.provider_thread_id=?4 AND n.kind='root_turn'
           AND n.parent_node_id IS NULL AND n.runtime_request_id IS NULL
           AND n.status='completed' AND n.completed_at=?6 AND n.checkpoint_scope_id=?9
           AND (n.provider_turn_id IS NULL OR n.provider_turn_id=?8)
           AND typeof(r.payload_json)='text' AND octet_length(r.payload_json)<=?10
           AND typeof(a.payload_json)='text' AND octet_length(a.payload_json)<=?10
           AND typeof(n.payload_json)='text' AND octet_length(n.payload_json)<=?10",
        params![scope.run,ids.attempt.as_str(),scope.thread,scope.provider,ids.instance.as_str(),
            completed,scope.node,turn,ids.checkpoint_scope.as_str(),scope.limit],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).map_err(|_| refused())?;
    for (raw, event, id) in [
        (run, "run.updated", scope.run),
        (attempt, "run-attempt.updated", ids.attempt.as_str()),
        (node, "node.updated", scope.node),
    ] {
        let record = value(&raw)?;
        if record["id"] != id
            || record["completedAt"] != completed
            || record["status"] != "completed"
        {
            return Err(refused());
        }
        let unique: bool = tx
            .query_row(
                "SELECT COUNT(*)=1 FROM (
               SELECT 1 FROM orchestration_events
               WHERE aggregate_kind='thread' AND stream_id=?1 AND application_event_version=2
                 AND stream_version BETWEEN 7 AND 63 AND command_id IS NULL
                 AND event_type=?2 AND occurred_at=?3 AND payload_json=?4
                 AND CASE WHEN typeof(metadata_json)='text' AND octet_length(metadata_json)<=?8
                         AND json_valid(metadata_json)
                     THEN json_extract(metadata_json,'$.runId')=?5
                      AND json_extract(metadata_json,'$.nodeId')=?6
                      AND json_extract(metadata_json,'$.providerInstanceId')=?7
                     ELSE 0 END
               LIMIT 2
             )",
                params![
                    scope.thread,
                    event,
                    completed,
                    raw,
                    scope.run,
                    scope.node,
                    ids.instance.as_str(),
                    scope.limit
                ],
                |row| row.get(0),
            )
            .map_err(|_| refused())?;
        if !unique {
            return Err(refused());
        }
    }
    Ok(())
}

fn bound_message_item_id(message: &str) -> String {
    use std::fmt::Write;
    let mut output = String::from("turn-item:message:");
    for b in message.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            output.push(char::from(b));
        } else {
            write!(&mut output, "%{b:02X}").expect("writing to String cannot fail");
        }
    }
    output
}

fn prove_preview_second_terminal(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    terminal: &RootCompletionScope<'_>,
    identity: PreviewIdentity,
) -> Stored<ProvedHistory> {
    let target = &current.target;
    let expected_turn = match identity {
        PreviewIdentity::Generated => format!(
            "fixture-project:provider-turn:{}",
            current.command.command_id()
        ),
        PreviewIdentity::Wire => format!("acp-text-turn:{}:2", target.attempt),
    };
    if !std::ptr::eq(store.connection(), &**tx)
        || target.thread != terminal.thread
        || target.run != terminal.run
        || target.attempt != terminal.attempt
        || target.root_node != terminal.root_node
        || target.provider_thread != terminal.provider_thread
        || target.instance != terminal.instance
        || current.checkpoint_scope != terminal.checkpoint_scope
        || target.driver != terminal.driver
        || target.driver != "acp"
        || terminal.provider_turn.as_str() != expected_turn
    {
        return Err(refused());
    }
    identity.require(
        current.project.as_str(),
        target.thread,
        target.instance,
        target.provider_thread,
    )?;
    let thread = target.thread.as_str();
    let provider = target.provider_thread.as_str();
    let session = target.provider_session.as_str();
    if session != format!("fixture-project:provider-session:{thread}") {
        return Err(refused());
    }
    let generated = |kind, suffix| format!("fixture-project:{kind}:{thread}:{suffix}");
    let prior = suffix(current.prior_run.as_str(), "run", thread)?;
    let second = suffix(current.command.command_id().as_str(), "send", thread)?;
    if prior == second
        || target.run.as_str() != generated("run", second)
        || target.attempt.as_str() != generated("attempt", second)
        || target.root_node.as_str() != generated("root", second)
        || current.message.as_str() != generated("message", second)
        || current.checkpoint_scope.as_str() != generated("checkpoint", second)
    {
        return Err(refused());
    }
    let old = match identity {
        PreviewIdentity::Generated => load_terminal_predecessor(tx, current, prior)?,
        PreviewIdentity::Wire => load_preview_terminal_predecessor(tx, current, prior, identity)?,
    };
    let prior_attempt = generated("attempt", prior);
    let prior_turn = match identity {
        PreviewIdentity::Generated => {
            format!("fixture-project:provider-turn:{}", generated("send", prior))
        }
        PreviewIdentity::Wire => format!("acp-text-turn:{prior_attempt}:1"),
    };
    let mut history = ProvedHistory {
        run: current.prior_run.to_string(),
        attempt: prior_attempt,
        node: generated("root", prior),
        turn: prior_turn,
        checkpoint: generated("checkpoint", prior),
        messages: Vec::with_capacity(2),
        items: Vec::with_capacity(3),
    };
    let model = Map::from_iter([
        ("instanceId".into(), json!(target.instance)),
        ("model".into(), json!(PREVIEW_MODEL)),
    ]);
    let second_command = current.command.command_id().as_str();
    bound_batch(tx, second_command, thread, false)?;
    let record = read_early_thread_replay(store, current.command)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let [provider_event, _, _, _, _, prompt_event, current_item_event] =
        record.stored_events.as_slice()
    else {
        return Err(refused());
    };
    if provider_event.event.payload["providerSessionId"] != session
        || !identity.matches_recorded_binding(target.thread, &provider_event.event.payload)
    {
        return Err(refused());
    }
    let accepted = &provider_event.event.base.occurred_at;
    let second_request = ContinuationRequest {
        project: current.project,
        thread: target.thread,
        message: current.message,
        target: FirstSendIds {
            run: target.run,
            attempt: target.attempt,
            root: target.root_node,
            provider_thread: target.provider_thread,
            checkpoint_scope: current.checkpoint_scope,
            instance: target.instance,
        },
        prior_run: current.prior_run,
        prior_ordinal: 1,
        model: &model,
        accepted_at: accepted,
    };
    let pending = match identity {
        PreviewIdentity::Generated => {
            read_second_send_outcome(store, current.command, &second_request)?
        }
        PreviewIdentity::Wire => {
            read_wire_second_send_outcome(store, current.command, &second_request)?
        }
    };
    if pending != Some(FirstSendOutcome::Pending) {
        return Err(refused());
    }
    let success = format!("effect:{second_command}:provider-turn.start:{}", target.run);
    let (lease, ack, started, app_at): (String,String,String,String) = tx.query_row(
        "SELECT e.payload_json,e.completed_at,v.started_at,p.updated_at
         FROM orchestration_v2_effect_outbox e
         JOIN orchestration_v2_projection_provider_turns v
            ON v.thread_id=e.thread_id AND v.provider_turn_id=?5 AND v.provider_thread_id=?6
            AND v.node_id=?7 AND v.run_attempt_id=?8 AND v.ordinal=2
            AND v.status IN ('completed','interrupted') AND v.completed_at IS NOT NULL
         JOIN orchestration_v2_projection_threads p ON p.thread_id=e.thread_id AND p.project_id=?9
         WHERE e.effect_id=?1 AND e.command_id=?2 AND e.thread_id=?3 AND e.created_at=?4 AND e.available_at=?4
            AND e.effect_type='provider-turn.start' AND e.status='succeeded' AND e.attempt_count=1
            AND e.lease_owner IS NULL AND e.lease_expires_at IS NULL AND e.last_error IS NULL
            AND e.completed_at=e.updated_at AND typeof(e.payload_json)='text'
            AND octet_length(e.payload_json)<=4096",
        params![success,second_command,thread,accepted.as_str(),terminal.provider_turn.as_str(),
            provider,target.root_node.as_str(),target.attempt.as_str(), current.project.as_str()],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).map_err(|_| refused())?;
    if value(&lease)? != json!({"type":"provider-turn.start","runId":target.run})
        || utc(accepted.as_str())? > utc(&started)?
        || utc(&old[4])? > utc(&started)?
        || utc(&started)? > utc(&ack)?
        || utc(&app_at)? < utc(&started)?
    {
        return Err(refused());
    }
    if identity == PreviewIdentity::Wire {
        require_wire_terminal_binding(tx, current, terminal)?;
    }
    let current_message: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_messages
          WHERE message_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4 AND role='user'
            AND streaming=0 AND created_at=?5 AND updated_at=?5
            AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
            params![
                current.message.as_str(),
                thread,
                target.run.as_str(),
                target.root_node.as_str(),
                accepted.as_str(),
                MAX
            ],
            |r| r.get(0),
        )
        .map_err(|_| refused())?;
    if value(&current_message)? != prompt_event.event.payload {
        return Err(refused());
    }

    let current_item = current_item_event.event.payload["id"]
        .as_str()
        .ok_or_else(refused)?;
    prove_item(
        tx,
        &HistoricalArtifactScope {
            thread,
            run: target.run.as_str(),
            node: target.root_node.as_str(),
            provider,
            limit: MAX,
        },
        current_item,
        "user_message",
        "completed",
        (None, None),
        Some(&current_item_event.event.payload),
    )?;

    let first_command = generated("send", prior);
    bound_batch(tx, &first_command, thread, true)?;
    let first_prompt: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_events
           WHERE aggregate_kind='thread' AND stream_id=?1 AND stream_version=5
             AND command_id=?2 AND application_event_version=2 AND event_type='message.updated'
             AND typeof(payload_json)='text' AND octet_length(payload_json)<=?3",
            params![thread, first_command, MAX],
            |r| r.get(0),
        )
        .map_err(|_| refused())?;
    let prompt = value(&first_prompt)?;
    let first_message = MessageId::new(generated("message", prior));
    let text = prompt["text"]
        .as_str()
        .filter(|s| s.len() <= 512)
        .ok_or_else(refused)?;
    let command = ServerCommand::decode_client(&json!({
        "type":"message.dispatch", "commandId":first_command, "threadId":thread,
        "messageId":first_message, "text":text, "createdBy":"user", "creationSource":"web",
        "attachments":[], "dispatchMode":{"type":"start_immediately"},
    }))
    .map_err(|_| refused())?;
    let first_attempt = RunAttemptId::new(history.attempt.clone());
    let first_node = NodeId::new(history.node.clone());
    let first_checkpoint = CheckpointScopeId::new(history.checkpoint.clone());
    let provider_template = json!({"providerSessionId":session});
    let first_accepted = Timestamp::new(prompt["createdAt"].as_str().ok_or_else(refused)?);
    let first_record = read_early_thread_replay(store, &command)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let [
        _first_provider_event,
        run_event,
        _,
        _,
        scope_event,
        _,
        item_event,
    ] = first_record.stored_events.as_slice()
    else {
        return Err(refused());
    };
    let first_provider = &_first_provider_event.event.payload;
    let first_intake_matches = match identity {
        PreviewIdentity::Generated => true,
        PreviewIdentity::Wire => {
            first_provider["id"] == provider
                && first_provider["appThreadId"] == thread
                && first_provider["providerSessionId"] == session
                && first_provider["providerInstanceId"] == target.instance.as_str()
                && first_provider["driver"] == "acp"
                && first_provider["status"] == "not_loaded"
                && first_provider.get("nativeThreadRef") == Some(&Value::Null)
        }
    };
    if !first_intake_matches
        || run_event.event.payload["ordinal"] != 1
        || scope_event.event.payload["cwd"] != "/fixture-not-executed"
    {
        return Err(refused());
    }
    let outcome = read_first_send_outcome(
        store,
        &command,
        FirstSendRequest {
            thread: target.thread,
            message: &first_message,
            target: FirstSendIds {
                run: current.prior_run,
                attempt: &first_attempt,
                root: &first_node,
                provider_thread: target.provider_thread,
                checkpoint_scope: &first_checkpoint,
                instance: target.instance,
            },
            provider_template: &provider_template,
            model: &model,
            accepted_at: &first_accepted,
        },
    )?
    .ok_or_else(refused)?;
    let run = history.run.as_str();
    let node = history.node.as_str();
    let stored_scope: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
         WHERE scope_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4 AND provider_thread_id=?5
         AND kind='root_run' AND parent_scope_id IS NULL AND advances_app_run_count=1
         AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
            params![history.checkpoint, thread, run, node, provider, MAX],
            |r| r.get(0),
        )
        .map_err(|_| refused())?;
    if value(&stored_scope)? != scope_event.event.payload {
        return Err(refused());
    }
    let historical = HistoricalArtifactScope {
        thread,
        run,
        node,
        provider,
        limit: MAX,
    };
    prove_message(tx, &historical, first_message.as_str(), "user", &prompt)?;
    history.messages.push(first_message.to_string());
    let first_item = item_event.event.payload["id"]
        .as_str()
        .ok_or_else(refused)?;
    prove_item(
        tx,
        &historical,
        first_item,
        "user_message",
        "completed",
        (None, None),
        Some(&item_event.event.payload),
    )?;
    history.items.push(first_item.into());
    match outcome {
        FirstSendOutcome::Completed { reply, .. } => {
            let assistant = match identity {
                PreviewIdentity::Generated => format!("fixture-project:reply:{first_command}"),
                PreviewIdentity::Wire => format!("acp-text-reply:{}", history.turn),
            };
            let fact = read_historical_fact(tx, &historical, &assistant, "message.updated")?;
            let fact = match identity {
                PreviewIdentity::Generated => fact,
                PreviewIdentity::Wire => canonical_wire_reply(fact)?,
            };
            if fact["text"] != reply {
                return Err(refused());
            }
            prove_message(tx, &historical, &assistant, "assistant", &fact)?;
            history.messages.push(assistant);
        }
        FirstSendOutcome::Interrupted => {
            let prefix = signal_prefix(run);
            let request = format!("{prefix}interrupt-request");
            let result = format!("{prefix}interrupt-result");
            let root = value(&old[2])?;
            let result_turn = if root["providerTurnId"].is_null() {
                None
            } else if root["providerTurnId"] == history.turn {
                Some(history.turn.as_str())
            } else {
                return Err(refused());
            };
            prove_item(
                tx,
                &historical,
                &request,
                "run_interrupt_request",
                "completed",
                (Some(&history.turn), None),
                None,
            )?;
            prove_item(
                tx,
                &historical,
                &result,
                "run_interrupt_result",
                "interrupted",
                (result_turn, Some(&request)),
                None,
            )?;
            history.items.extend([request, result]);
        }
        FirstSendOutcome::Pending => return Err(refused()),
    }
    Ok(history)
}

/// The projection stores equivalent UTC millisecond spellings. Do not
/// conflate observations with different submillisecond values.
fn canonical_wire_reply(mut fact: Value) -> Stored<Value> {
    for key in ["createdAt", "updatedAt"] {
        let raw = fact[key].as_str().ok_or_else(refused)?;
        let at = utc(raw)?;
        let canonical = at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        if utc(&canonical)? != at {
            return Err(refused());
        }
        fact[key] = Value::String(canonical);
    }
    Ok(fact)
}

fn require_wire_terminal_binding(
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    terminal: &RootCompletionScope<'_>,
) -> Stored<()> {
    let target = &current.target;
    let (provider_raw, turn_raw, status, end): (String, String, String, String) = tx
        .query_row(
            "SELECT p.payload_json,v.payload_json,v.status,v.completed_at
         FROM orchestration_v2_projection_provider_turns v
         JOIN orchestration_v2_projection_provider_threads p
           ON p.provider_thread_id=v.provider_thread_id AND p.thread_id=v.thread_id
         JOIN orchestration_v2_projection_provider_sessions s
           ON s.provider_session_id=p.provider_session_id AND s.thread_id=p.thread_id
         WHERE v.provider_turn_id=?1 AND v.thread_id=?2 AND v.provider_thread_id=?3
           AND v.node_id=?4 AND v.run_attempt_id=?5 AND v.ordinal=2
           AND v.status IN ('completed','interrupted') AND v.completed_at IS NOT NULL
           AND p.provider_session_id=?6 AND p.provider_instance_id=?7
           AND p.provider=?7 AND p.driver='acp' AND p.status='active'
           AND p.first_run_ordinal=1 AND p.last_run_ordinal=2 AND p.owner_node_id IS NULL
           AND s.provider_instance_id=?7 AND s.provider=?7 AND s.driver='acp' AND s.status='ready'
           AND typeof(v.payload_json)='text' AND octet_length(v.payload_json)<=?8
           AND typeof(p.payload_json)='text' AND octet_length(p.payload_json)<=?8",
            params![
                terminal.provider_turn.as_str(),
                target.thread.as_str(),
                target.provider_thread.as_str(),
                target.root_node.as_str(),
                target.attempt.as_str(),
                target.provider_session.as_str(),
                target.instance.as_str(),
                MAX
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|_| refused())?;
    let provider = value(&provider_raw)?;
    let turn = value(&turn_raw)?;
    let native = PreviewIdentity::Wire.native_thread(target.thread.as_str());
    if !PreviewIdentity::Wire.matches_recorded_binding(target.thread, &provider)
        || provider["id"] != target.provider_thread.as_str()
        || provider["appThreadId"] != target.thread.as_str()
        || provider["providerInstanceId"] != target.instance.as_str()
        || provider["driver"] != target.driver
        || provider["status"] != "active"
        || provider["firstRunOrdinal"] != 1
        || provider["lastRunOrdinal"] != 2
        || !require_wire_turn_ref(
            &turn,
            terminal.provider_turn.as_str(),
            target.attempt.as_str(),
            2,
        )
        || turn["id"] != terminal.provider_turn.as_str()
        || turn["providerThreadId"] != target.provider_thread.as_str()
        || turn["nodeId"] != target.root_node.as_str()
        || turn["runAttemptId"] != target.attempt.as_str()
        || turn["ordinal"] != 2
        || turn["status"] != status
        || turn["completedAt"] != end
        || turn["nativeThreadRef"] != json!({"driver":"acp","nativeId":native,"strength":"strong"})
    {
        return Err(refused());
    }
    Ok(())
}

struct HistoricalArtifactScope<'a> {
    thread: &'a str,
    run: &'a str,
    node: &'a str,
    provider: &'a str,
    limit: i64,
}

fn prove_message(
    tx: &Transaction<'_>,
    s: &HistoricalArtifactScope<'_>,
    id: &str,
    role: &str,
    fact: &Value,
) -> Stored<()> {
    let raw:String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_messages
         WHERE message_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4 AND role=?5 AND streaming=0
         AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![id,s.thread,s.run,s.node,role,s.limit], |r|r.get(0),
    ).map_err(|_|refused())?;
    if value(&raw)? != *fact
        || fact["threadId"] != s.thread
        || fact["runId"] != s.run
        || fact["nodeId"] != s.node
        || fact["id"] != id
        || fact["role"] != role
        || fact["streaming"] != false
    {
        return Err(refused());
    }
    Ok(())
}

fn prove_item(
    tx: &Transaction<'_>,
    s: &HistoricalArtifactScope<'_>,
    id: &str,
    kind: &str,
    status: &str,
    links: (Option<&str>, Option<&str>),
    fact: Option<&Value>,
) -> Stored<()> {
    let (turn, parent) = links;
    let raw:String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE turn_item_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4
         AND provider_thread_id=?5 AND provider_turn_id IS ?6 AND parent_item_id IS ?7
         AND type=?8 AND status=?9 AND typeof(payload_json)='text' AND octet_length(payload_json)<=?10",
        params![id,s.thread,s.run,s.node,s.provider,turn,parent,kind,status,s.limit], |r|r.get(0),
    ).map_err(|_|refused())?;
    let v = value(&raw)?;
    if v["id"] != id
        || v["threadId"] != s.thread
        || v["runId"] != s.run
        || v["nodeId"] != s.node
        || v["providerThreadId"] != s.provider
        || v["providerTurnId"] != json!(turn)
        || v["parentItemId"] != json!(parent)
        || v["type"] != kind
        || v["status"] != status
    {
        return Err(refused());
    }
    let owned;
    let fact = if let Some(fact) = fact {
        fact
    } else {
        owned = read_historical_fact(tx, s, id, "turn-item.updated")?;
        &owned
    };
    if v != *fact {
        return Err(refused());
    }
    Ok(())
}

fn read_historical_fact(
    tx: &Transaction<'_>,
    s: &HistoricalArtifactScope<'_>,
    id: &str,
    kind: &str,
) -> Stored<Value> {
    let mut stmt=tx.prepare("SELECT payload_json FROM (
          SELECT event_type,payload_json FROM orchestration_events
          WHERE aggregate_kind='thread' AND stream_id=?1 AND application_event_version=2 AND stream_version BETWEEN 7 AND 63
         ) WHERE event_type=?2 AND CASE
         WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?3 AND json_valid(payload_json)
         THEN json_extract(payload_json,'$.id')=?4 ELSE 0 END LIMIT 2")?;
    let mut rows = stmt.query(params![s.thread, kind, s.limit, id])?;
    let raw: String = rows.next()?.ok_or_else(refused)?.get(0)?;
    if rows.next()?.is_some() {
        return Err(refused());
    }
    value(&raw)
}

fn signal_prefix(run: &str) -> String {
    use std::fmt::Write;
    let mut output = String::from("turn-item:run:");
    for b in run.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            output.push(char::from(b));
        } else {
            write!(&mut output, "%{b:02X}").expect("writing to String cannot fail");
        }
    }
    output.push_str(":signal:");
    output
}

fn bound_batch(tx: &Transaction<'_>, command: &str, thread: &str, first: bool) -> Stored<()> {
    bound_batch_limited(tx, command, thread, first, 0, MAX)
}

fn bound_batch_limited(
    tx: &Transaction<'_>,
    command: &str,
    thread: &str,
    first: bool,
    first_offset: i64,
    cap: i64,
) -> Stored<()> {
    let exact:bool=tx.query_row("SELECT COUNT(*)=7 AND SUM(CASE WHEN aggregate_kind='thread'
            AND stream_id=?2 AND application_event_version=2
            AND CASE WHEN ?3 THEN stream_version BETWEEN ?5 AND (?5+6) ELSE stream_version>(?5+6) END
            AND typeof(payload_json)='text' AND octet_length(payload_json)<=?4
            AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=?4 THEN 1 ELSE 0 END)=7
          FROM (SELECT * FROM orchestration_events WHERE command_id=?1 LIMIT 8)",
        params![command,thread,first,cap,first_offset],|r|r.get(0))?;
    if exact { Ok(()) } else { Err(refused()) }
}

fn suffix<'a>(id: &'a str, kind: &str, thread: &str) -> Stored<&'a str> {
    let raw = id
        .strip_prefix(&format!("fixture-project:{kind}:{thread}:"))
        .ok_or_else(refused)?;
    let uuid = Uuid::try_parse(raw).map_err(|_| refused())?;
    if uuid.get_version() != Some(Version::Random)
        || uuid.get_variant() != Variant::RFC4122
        || uuid.to_string() != raw
    {
        return Err(refused());
    }
    Ok(raw)
}

fn value(raw: &str) -> Stored<Value> {
    let data: Value = serde_json::from_str(raw).map_err(|_| refused())?;
    data.is_object().then_some(data).ok_or_else(refused)
}

fn utc(raw: &str) -> Stored<jiff::Timestamp> {
    if raw.len() > 35 || !raw.ends_with('Z') {
        return Err(refused());
    }
    raw.parse().map_err(|_| refused())
}

fn refused() -> StoreError {
    StoreError("incomplete generated second terminal proof".into())
}
