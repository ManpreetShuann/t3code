//! Atomic natural completion of the exact second owned native ACP run.
//! Does not accept Stop, retry, restore a provider, or register a route.

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::{
    assistant_text_sqlite::persist_bound_acp_second_assistant_text_in,
    bound_acp_assistant_item::{
        BoundAcpSecondItemPredecessor, persist_bound_acp_second_assistant_item_in,
    },
    bound_acp_continuation_prepare::BoundAcpContinuationPreparation,
    bound_acp_continuation_proof::{BoundAcpContinuationInput, require_bound_predecessor_terminal},
    bound_acp_run_outcome::BoundAcpCompletionFrames,
    bound_acp_second_owner::SecondGenesis,
    completion_snapshot_sqlite::load_bound_second_completion_snapshot,
    event::StoredEvent,
    ids::{IdAllocator, ProviderTurnId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_bound_acp_continuation,
        normalize_completed_root_terminal, normalize_running_bound_acp_continuation,
    },
    provider_turn_sqlite::persist_completed_provider_turn_in,
    run_completion::RootCompletionScope,
    run_completion_sqlite::settle_root_completion_in,
    run_fence_sqlite::require_current_running_attempt,
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

pub fn settle_bound_acp_continuation_completion(
    store: &Store,
    preparation: &BoundAcpContinuationPreparation<'_>,
    frames: BoundAcpCompletionFrames<'_>,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_bound_continuation_with_genesis(
        store,
        preparation,
        frames,
        ids,
        SecondGenesis::native(),
        None,
    )
}

pub(super) fn settle_bound_continuation_with_genesis(
    store: &Store,
    preparation: &BoundAcpContinuationPreparation<'_>,
    frames: BoundAcpCompletionFrames<'_>,
    ids: &mut IdAllocator,
    genesis: SecondGenesis<'_>,
    selected_start: Option<&Timestamp>,
) -> Stored<Vec<StoredEvent>> {
    let selected = match (genesis, selected_start) {
        (
            SecondGenesis::Selected(witness) | SecondGenesis::SelectedStoppable(witness),
            Some(started),
        ) => Some((witness, started)),
        (SecondGenesis::Selected(_) | SecondGenesis::SelectedStoppable(_), None) | (_, Some(_)) => {
            return Err(conflict());
        }
        (_, None) => None,
    };
    let predecessor = preparation.predecessor;
    let bound = predecessor.binding();
    let live = predecessor.live();
    let request = preparation.request;
    let target = request.target;
    let turn = ProviderTurnId::new(format!("acp-text-turn:{}:2", target.attempt));
    if predecessor.command_id() != preparation.first_command.command_id()
        || predecessor.scope().run != preparation.first.target.run
        || predecessor.scope().attempt != preparation.first.target.attempt
        || request.thread != bound.thread()
        || request.project != bound.project()
        || preparation.command.thread_id() != bound.thread()
        || target.instance != bound.instance()
        || target.provider_thread != bound.provider_thread()
        || request.prior_ordinal != 1
        || request.prior_run != preparation.first.target.run
        || !(request.model == preparation.first.model && live.provider_session() == bound.ready())
    {
        return Err(conflict());
    }
    let scope = RootCompletionScope {
        thread: bound.thread(),
        run: target.run,
        attempt: target.attempt,
        root_node: target.root,
        provider_thread: bound.provider_thread(),
        provider_turn: &turn,
        checkpoint_scope: target.checkpoint_scope,
        instance: bound.instance(),
        driver: "acp",
    };
    let binding = || TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    let pending = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let update = || ProviderTurnUpdateScope {
        attempt: scope.attempt,
        ordinal: 2,
        native_turn_id: None,
        native_thread_id: Some(bound.native_session()),
        pending: pending(),
    };
    let started = frames
        .running
        .field("providerTurn")
        .and_then(|v| v.get("startedAt"))
        .and_then(Value::as_str)
        .ok_or_else(conflict)?;
    let completed = frames
        .provider
        .field("providerTurn")
        .and_then(|v| v.get("completedAt"))
        .and_then(Value::as_str)
        .ok_or_else(conflict)?;
    let at = Timestamp::new(completed);
    let mut stamp = |time: &str| ProviderTurnEventStamp {
        event_id: ids.next_event_id(),
        raw_event_id: None,
        occurred_at: Timestamp::new(time),
    };
    let running = normalize_running_bound_acp_continuation(
        bound,
        binding(),
        scope.instance,
        frames.running,
        update(),
        stamp(started),
    )
    .map_err(|_| conflict())?;
    let provider = normalize_completed_bound_acp_continuation(
        bound,
        binding(),
        scope.instance,
        frames.provider,
        update(),
        stamp(completed),
    )
    .map_err(|_| conflict())?;
    let mut expected = running.payload.clone();
    expected["status"] = json!("completed");
    expected["completedAt"] = json!(completed);
    if provider.payload != expected
        || !normalize_completed_root_terminal(
            binding(),
            scope.instance,
            frames.terminal,
            2,
            pending(),
        )
        .map_err(|_| conflict())?
        .is_empty()
    {
        return Err(conflict());
    }
    let mut reply = normalize_assistant_text(
        binding(),
        scope.instance,
        frames.reply,
        ids.next_event_id(),
        None,
        at.clone(),
    )
    .map_err(|_| conflict())?;
    if reply.kind.as_str() != "message.updated"
        || reply.payload["id"] != format!("acp-text-reply:{turn}")
        || reply.payload["streaming"] != false
        || reply.payload["createdAt"].as_str() != Some(started)
        || reply.payload["updatedAt"].as_str() != Some(completed)
        || reply.payload["text"].as_str().is_none_or(|text| {
            text.trim().is_empty() || text.len() > 64 * 1024 || text.contains('\0')
        })
    {
        return Err(conflict());
    }
    reply.payload["createdBy"] = json!("agent");
    reply.payload["creationSource"] = json!("provider");
    let first = &preparation.first;
    let intake = BoundAcpContinuationInput {
        binding: bound,
        live,
        first_command: preparation.first_command,
        first: super::first_send_sqlite::FirstSendRequest {
            thread: first.thread,
            message: first.message,
            target: first.target,
            provider_template: first.provider_template,
            model: first.model,
            accepted_at: first.accepted_at,
        },
        second_command: preparation.command,
        second: super::continuation_sqlite::ContinuationRequest {
            project: request.project,
            thread: request.thread,
            message: request.message,
            target,
            prior_run: request.prior_run,
            prior_ordinal: request.prior_ordinal,
            model: request.model,
            accepted_at: request.accepted_at,
        },
    };

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, scope.thread, scope.run, scope.attempt)?;
    require_bound_predecessor_terminal(
        store,
        &tx,
        bound,
        intake.first_command,
        &intake.first,
        live,
    )?;
    require_running_record(
        &tx,
        preparation,
        &scope,
        &running.payload,
        started,
        completed,
    )?;
    if let Some((witness, local_start)) = selected {
        // The local Start time is held by the owner, not supplied by the
        // provider frame (which can start later). Prove before any writes.
        witness.verify_completed_scope_in(&tx, bound, local_start.as_str())?;
    }
    let mut events =
        persist_bound_acp_second_assistant_text_in(&tx, &binding(), scope.attempt, &reply)?;
    let item = persist_bound_acp_second_assistant_item_in(
        &tx,
        &binding(),
        scope.attempt,
        BoundAcpSecondItemPredecessor {
            first: first.target,
            first_message: first.message,
            second_message: request.message,
        },
        &reply,
        ids.next_event_id(),
    )?;
    events.push(persist_completed_provider_turn_in(
        &tx,
        &binding(),
        scope.attempt,
        &provider,
    )?);
    let snapshot = load_bound_second_completion_snapshot(store, &tx, &intake, &scope, genesis)?;
    if snapshot.messages.len() != 2
        || !snapshot
            .messages
            .iter()
            .any(|message| message == &reply.payload)
        || snapshot.turn_items.len() != 2
        || snapshot.turn_items[0]["type"] != "user_message"
        || snapshot.turn_items[1] != item.event.payload
    {
        return Err(conflict());
    }
    events.insert(1, item);
    events.extend(settle_root_completion_in(
        &tx,
        &snapshot,
        &scope,
        scope.instance,
        frames.terminal,
        &at,
        ids,
    )?);
    if let Some((witness, _)) = selected {
        // Reject if any later settlement projection changed the selected
        // row beyond its terminal clock, in the same writer transaction.
        witness.verify_completed_scope_in(&tx, bound, completed)?;
    }
    tx.commit()?;
    Ok(events)
}

fn require_running_record(
    tx: &Transaction<'_>,
    prep: &BoundAcpContinuationPreparation<'_>,
    scope: &RootCompletionScope<'_>,
    running: &Value,
    started: &str,
    completed: &str,
) -> Stored<()> {
    let lease = prep.lease;
    let command = prep.command.command_id();
    let expected_effect = format!("effect:{command}:provider-turn.start:{}", scope.run);
    if lease.id.as_str() != expected_effect
        || &lease.command_id != command
        || &lease.thread_id != scope.thread
        || lease.attempt_count != 1
    {
        return Err(conflict());
    }
    let (raw, acknowledged): (String, String) = tx
        .query_row(
            "SELECT turn.payload_json,e.completed_at
         FROM orchestration_v2_projection_provider_turns turn
         JOIN orchestration_v2_effect_outbox e ON e.thread_id=turn.thread_id
         WHERE turn.provider_turn_id=?1 AND turn.thread_id=?2 AND turn.provider_thread_id=?3
           AND turn.node_id=?4 AND turn.run_attempt_id=?5 AND turn.started_at=?6
           AND turn.ordinal=2 AND turn.status='running' AND turn.completed_at IS NULL
           AND typeof(turn.payload_json)='text' AND octet_length(turn.payload_json)<=131072
           AND e.effect_id=?7 AND e.command_id=?8 AND e.effect_type='provider-turn.start'
           AND e.status='succeeded' AND e.attempt_count=1 AND e.last_error IS NULL
           AND e.lease_owner IS NULL AND e.lease_expires_at IS NULL
           AND e.completed_at=e.updated_at AND e.created_at=?9 AND e.available_at=?9
           AND e.payload_json=?10
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages
                          WHERE thread_id=?2 AND run_id=?11 AND role='assistant')",
            params![
                scope.provider_turn.as_str(),
                scope.thread.as_str(),
                scope.provider_thread.as_str(),
                scope.root_node.as_str(),
                scope.attempt.as_str(),
                started,
                expected_effect,
                command.as_str(),
                prep.request.accepted_at.as_str(),
                json!({"type":"provider-turn.start","runId":scope.run}).to_string(),
                scope.run.as_str(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| conflict())?;
    let canonical = running.to_string();
    if raw != canonical
        || !timestamp_ordered(started, &acknowledged)?
        || !timestamp_ordered(started, completed)?
    {
        return Err(conflict());
    }
    Ok(())
}

fn timestamp_ordered(first: &str, second: &str) -> Stored<bool> {
    Ok(first.parse::<jiff::Timestamp>().map_err(|_| conflict())?
        <= second.parse::<jiff::Timestamp>().map_err(|_| conflict())?)
}

fn conflict() -> StoreError {
    StoreError("bound ACP second completion conflicts with its owner".into())
}
