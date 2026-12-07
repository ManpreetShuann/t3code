//! Verify the fresh second Start on the exact retained first ACP handle.
//! No lease acquisition, provider call, or session creation occurs here.

use super::{
    bound_acp_continuation_proof::require_bound_predecessor_terminal,
    bound_acp_dispatch::BoundAcpRunning,
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    continuation_sqlite::ContinuationRequest,
    effect::EffectStatus,
    first_send_sqlite::FirstSendRequest,
    ids::ProviderTurnId,
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    outbox::EffectRow,
    provider::{ProviderSession, TurnInput},
    run_fence_sqlite::require_current_running_attempt,
    run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::{StartDeliveryClaim, require_current_start_claim},
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_text_turn},
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

const MAX_RECORD_BYTES: i64 = 128 * 1024;

/// A serial owner still holds the first dispatch and its actual transport.
pub struct BoundAcpContinuationPreparation<'a> {
    pub predecessor: &'a BoundAcpRunning<'a>,
    pub first_command: &'a ServerCommand,
    pub first: FirstSendRequest<'a>,
    pub command: &'a ServerCommand,
    pub request: &'a ContinuationRequest<'a>,
    pub lease: &'a EffectRow,
}

/// An exact input/read proof, not provider acceptance or a restart token.
#[must_use]
pub struct PreparedBoundAcpContinuation<'a> {
    live: &'a dyn ProviderSession,
    turn: TurnInput,
    provider_turn: ProviderTurnId,
}

impl<'a> PreparedBoundAcpContinuation<'a> {
    /// Consume once under the same serialized owner; never retry on ambiguity.
    pub fn into_parts(self) -> (&'a dyn ProviderSession, TurnInput, ProviderTurnId) {
        (self.live, self.turn, self.provider_turn)
    }
}

pub fn prepare_bound_acp_continuation<'a>(
    store: &Store,
    adapter: &AcpProviderAdapter,
    preparation: BoundAcpContinuationPreparation<'a>,
) -> Stored<PreparedBoundAcpContinuation<'a>> {
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| refused())?;
    let turn = prepare_bound_acp_continuation_in(store, &tx, adapter, &preparation)?;
    tx.commit().map_err(|_| refused())?;
    Ok(turn)
}

pub(super) fn prepare_bound_acp_continuation_in<'a>(
    store: &Store,
    tx: &Transaction<'_>,
    adapter: &AcpProviderAdapter,
    preparation: &BoundAcpContinuationPreparation<'a>,
) -> Stored<PreparedBoundAcpContinuation<'a>> {
    let BoundAcpContinuationPreparation {
        predecessor,
        first_command,
        first,
        command,
        request,
        lease,
    } = preparation;
    let binding = predecessor.binding();
    let previous = predecessor.scope();
    let live = predecessor.live();
    let ids = request.target;
    if predecessor.command_id() != first_command.command_id()
        || previous.run != first.target.run
        || previous.attempt != first.target.attempt
        || previous.root_node != first.target.root
        || previous.checkpoint_scope != first.target.checkpoint_scope
        || request.prior_run != previous.run
        || previous.provider_turn.as_str() != format!("acp-text-turn:{}:1", previous.attempt)
        || request.prior_ordinal != 1
        || ids.run == previous.run
        || ids.attempt == previous.attempt
        || ids.root == previous.root_node
        || ids.checkpoint_scope == previous.checkpoint_scope
        || request.message == first.message
        || command.command_id() == first_command.command_id()
        || request.thread != binding.thread()
        || request.project != binding.project()
        || ids.instance != binding.instance()
        || ids.provider_thread != binding.provider_thread()
        || request.model != first.model
        || live.provider_session() != binding.ready()
        || lease.id.as_str()
            != format!(
                "effect:{}:provider-turn.start:{}",
                command.command_id(),
                ids.run
            )
        || &lease.thread_id != binding.thread()
        || &lease.command_id != command.command_id()
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
        || &lease.created_at != request.accepted_at
        || &lease.available_at != request.accepted_at
        || lease.request.to_wire() != json!({"type":"provider-turn.start","runId":ids.run})
    {
        return Err(refused());
    }
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| refused())?;
    let previous_completed =
        require_bound_predecessor_terminal(store, tx, binding, first_command, first, live)?;
    let target = RunStartTarget {
        thread: binding.thread(),
        run: ids.run,
        attempt: ids.attempt,
        root_node: ids.root,
        provider_thread: binding.provider_thread(),
        provider_session: binding.session(),
        instance: binding.instance(),
        driver: "acp",
    };
    require_current_running_attempt(tx, target.thread, target.run, target.attempt)?;
    require_current_start_claim(
        tx,
        &StartDeliveryClaim {
            effect: &lease.id,
            worker_id: lease.lease_owner.as_deref().ok_or_else(refused)?,
            claim_attempt_count: 1,
        },
        &target,
    )?;
    let unique: bool = tx
        .query_row(
            "SELECT (SELECT count(*) FROM (
            SELECT 1 FROM orchestration_v2_effect_outbox WHERE effect_id=?1 OR command_id=?2 LIMIT 2
         ))=1 AND EXISTS (
            SELECT 1 FROM orchestration_v2_effect_outbox WHERE effect_id=?1 AND command_id=?2
              AND updated_at=?3 AND created_at=?4 AND available_at=?5
         )",
            params![
                lease.id.as_str(),
                lease.command_id.as_str(),
                lease.updated_at.as_str(),
                lease.created_at.as_str(),
                lease.available_at.as_str()
            ],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    let event_bound: (u64, u64) = tx.query_row(
        "SELECT count(*), COALESCE(SUM(typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                                      AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=?2),0)
         FROM (SELECT payload_json,metadata_json FROM orchestration_events
               INDEXED BY idx_orch_events_command_id WHERE command_id=?1 LIMIT 8)",
        params![command.command_id().as_str(), MAX_RECORD_BYTES],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|_| refused())?;
    if !unique || event_bound != (7, 7) {
        return Err(refused());
    }
    let replay = read_early_thread_replay(store, command)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let [provider, run, attempt, node, checkpoint, message, item] = replay.stored_events.as_slice()
    else {
        return Err(refused());
    };
    for (i, (row, tag)) in replay
        .stored_events
        .iter()
        .zip([
            "provider-thread.updated",
            "run.created",
            "run-attempt.created",
            "node.updated",
            "checkpoint-scope.created",
            "message.updated",
            "turn-item.updated",
        ])
        .enumerate()
    {
        let base = &row.event.base;
        if row.event.kind.as_str() != tag
            || row.command_id.as_ref() != Some(command.command_id())
            || &base.thread_id != target.thread
            || &base.occurred_at != request.accepted_at
            || base.provider_instance_id.as_ref() != Some(target.instance)
            || base.raw_event_id.is_some()
            || (i == 0
                && (base.driver.as_deref() != Some("acp")
                    || base.run_id.is_some()
                    || base.node_id.is_some()))
            || (i != 0
                && (base.driver.is_some()
                    || base.run_id.as_ref() != Some(target.run)
                    || base.node_id.as_ref() != Some(target.root_node)))
        {
            return Err(refused());
        }
    }

    let [
        app,
        active,
        ready,
        prompt,
        durable_checkpoint,
        prompt_item,
        live_run,
        live_attempt,
        live_node,
    ] = prepared_records(tx, request, &target)?;
    let accepted = request.accepted_at.as_str();
    let started = live_run["startedAt"].as_str().ok_or_else(refused)?;
    if !ordered(&[
        &previous_completed,
        accepted,
        lease.updated_at.as_str(),
        started,
    ]) || app["projectId"].as_str() != Some(binding.project().as_str())
        || &ready != binding.ready()
        || prompt != message.event.payload
        || durable_checkpoint != checkpoint.event.payload
        || prompt_item != item.event.payload
        || prompt["id"].as_str() != Some(request.message.as_str())
        || prompt["text"].as_str() != Some(dispatch.text())
        || prompt["creationSource"].as_str() != Some(dispatch.source().as_str())
        || prompt["createdAt"] != accepted
        || prompt["updatedAt"] != accepted
        || durable_checkpoint["id"].as_str() != Some(ids.checkpoint_scope.as_str())
        || durable_checkpoint["cwd"].as_str() != Some(binding.cwd())
        || prompt_item["type"] != "user_message"
        || prompt_item["messageId"].as_str() != Some(request.message.as_str())
        || prompt_item["text"].as_str() != Some(dispatch.text())
        || prompt_item["ordinal"].as_u64().is_none_or(|n| n < 3)
    {
        return Err(refused());
    }
    let mut admitted = binding.idle().clone();
    admitted["createdAt"] = active["createdAt"].clone();
    admitted["updatedAt"] = json!(accepted);
    admitted["firstRunOrdinal"] = json!(1);
    admitted["lastRunOrdinal"] = json!(2);
    if admitted != provider.event.payload {
        return Err(refused());
    }
    let mut expected_active = admitted;
    expected_active["status"] = json!("active");
    expected_active["updatedAt"] = json!(started);
    let mut expected_run = run.event.payload.clone();
    let mut expected_attempt = attempt.event.payload.clone();
    let mut expected_node = node.event.payload.clone();
    if expected_run["id"].as_str() != Some(ids.run.as_str())
        || expected_run["activeAttemptId"].as_str() != Some(ids.attempt.as_str())
        || expected_run["rootNodeId"].as_str() != Some(ids.root.as_str())
        || expected_run["userMessageId"].as_str() != Some(request.message.as_str())
        || expected_run["ordinal"] != 2
        || expected_run["modelSelection"].as_object() != Some(request.model)
        || expected_run["status"] != "starting"
        || expected_attempt["id"].as_str() != Some(ids.attempt.as_str())
        || expected_attempt["status"] != "pending"
        || expected_node["id"].as_str() != Some(ids.root.as_str())
        || expected_node["status"] != "pending"
    {
        return Err(refused());
    }
    for record in [&mut expected_run, &mut expected_attempt, &mut expected_node] {
        record["status"] = json!("running");
        record["startedAt"] = json!(started);
    }
    expected_attempt["nativeThreadId"] = json!(binding.native_session());
    expected_attempt["startedModes"] =
        json!({"runtimeMode":"approval-required","interactionMode":"default"});
    if active != expected_active
        || live_run != expected_run
        || live_attempt != expected_attempt
        || live_node != expected_node
    {
        return Err(refused());
    }
    let turn = prepare_text_turn(
        BoundTextTurn {
            thread: binding.thread(),
            session_id: binding.session(),
            provider_thread: binding.provider_thread(),
            instance: binding.instance(),
            driver: "acp",
        },
        adapter,
        live,
        TextTurnRequest {
            run: ids.run,
            attempt: ids.attempt,
            root_node: ids.root,
            run_ordinal: 2,
            provider_turn_ordinal: 2,
            app_thread: &app,
            provider_thread: &active,
            message: &prompt,
            model_selection: request.model,
        },
        Some(binding.native_session()),
    )
    .map_err(|_| refused())?;
    if turn.provider_thread != active {
        return Err(refused());
    }
    Ok(PreparedBoundAcpContinuation {
        live,
        turn,
        provider_turn: ProviderTurnId::new(format!("acp-text-turn:{}:2", ids.attempt)),
    })
}

fn prepared_records(
    tx: &Transaction<'_>,
    request: &ContinuationRequest<'_>,
    target: &RunStartTarget<'_>,
) -> Stored<[Value; 9]> {
    let raw: [String; 9] = tx.query_row(
        "SELECT app.payload_json,p.payload_json,ready.payload_json,m.payload_json,c.payload_json,
                i.payload_json,r.payload_json,a.payload_json,n.payload_json
         FROM orchestration_v2_projection_threads app
         JOIN projection_projects project ON project.project_id=app.project_id
         JOIN orchestration_v2_projection_provider_threads p ON p.thread_id=app.thread_id
         JOIN orchestration_v2_projection_provider_sessions ready ON ready.thread_id=app.thread_id
         JOIN orchestration_v2_projection_provider_session_bindings b
           ON b.thread_id=app.thread_id AND b.provider_session_id=ready.provider_session_id
         JOIN orchestration_v2_projection_runs r ON r.thread_id=app.thread_id
         JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=app.thread_id AND a.run_id=r.run_id
         JOIN orchestration_v2_projection_nodes n ON n.thread_id=app.thread_id AND n.run_id=r.run_id
         JOIN orchestration_v2_projection_messages m ON m.thread_id=app.thread_id AND m.run_id=r.run_id AND m.node_id=n.node_id
         JOIN orchestration_v2_projection_checkpoint_scopes c ON c.thread_id=app.thread_id AND c.run_id=r.run_id AND c.node_id=n.node_id
         JOIN orchestration_v2_projection_turn_items i ON i.thread_id=app.thread_id AND i.run_id=r.run_id AND i.node_id=n.node_id
         WHERE app.thread_id=?1 AND app.project_id=?2 AND app.active_provider_thread_id=?3
           AND app.archived_at IS NULL AND app.deleted_at IS NULL AND app.fork_run_ids_json IS NULL
           AND project.archived_at IS NULL AND project.deleted_at IS NULL
           AND p.provider_thread_id=?3 AND p.driver='acp' AND p.provider_instance_id=?4
           AND p.provider_session_id=?5 AND p.status='active' AND p.owner_node_id IS NULL
           AND p.first_run_ordinal=1 AND p.last_run_ordinal=2
           AND ready.provider_session_id=?5 AND ready.driver='acp' AND ready.provider_instance_id=?4 AND ready.status='ready'
           AND r.run_id=?6 AND r.ordinal=2 AND r.status='running' AND r.completed_at IS NULL
           AND r.provider_instance_id=?4 AND r.provider_thread_id=?3 AND r.requested_at=?10
           AND a.attempt_id=?7 AND a.attempt_ordinal=1 AND a.status='running'
           AND a.root_node_id=?8 AND a.provider_instance_id=?4 AND a.provider_thread_id=?3 AND a.provider_turn_id IS NULL
           AND n.node_id=?8 AND n.root_node_id=?8 AND n.parent_node_id IS NULL AND n.kind='root_turn'
           AND n.status='running' AND n.provider_thread_id=?3 AND n.provider_turn_id IS NULL
           AND n.runtime_request_id IS NULL AND n.checkpoint_scope_id=?9 AND n.completed_at IS NULL
           AND n.started_at=p.updated_at
           AND m.message_id=?11 AND m.role='user' AND m.streaming=0 AND m.created_at=?10 AND m.updated_at=?10
           AND c.scope_id=?9 AND c.parent_scope_id IS NULL AND c.provider_thread_id=?3
           AND c.kind='root_run' AND c.ordinal_within_parent=0 AND c.advances_app_run_count=1 AND c.created_at=?10
           AND i.type='user_message' AND i.status='completed' AND i.provider_thread_id=?3
           AND i.provider_turn_id IS NULL AND i.parent_item_id IS NULL AND i.updated_at=?10
           AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_provider_turns
                           WHERE thread_id=?1 AND (run_attempt_id=?7 OR ordinal>=2))
           AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 LIMIT 3))=2
           AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_messages WHERE run_id=?6 LIMIT 2))=1
           AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_turn_items WHERE run_id=?6 LIMIT 2))=1
           AND max(octet_length(app.payload_json),octet_length(p.payload_json),octet_length(ready.payload_json),
                   octet_length(m.payload_json),octet_length(c.payload_json),octet_length(i.payload_json),
                   octet_length(r.payload_json),octet_length(a.payload_json),octet_length(n.payload_json))<=?12",
        params![target.thread.as_str(), request.project.as_str(), target.provider_thread.as_str(),
            target.instance.as_str(), target.provider_session.as_str(), target.run.as_str(),
            target.attempt.as_str(), target.root_node.as_str(), request.target.checkpoint_scope.as_str(),
            request.accepted_at.as_str(), request.message.as_str(), MAX_RECORD_BYTES],
        |row| Ok([row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,
                   row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?]),
    ).map_err(|_| refused())?;
    let [a, b, c, d, e, f, g, h, i] = raw.map(|raw| {
        let value: Value = serde_json::from_str(&raw).map_err(|_| refused())?;
        if !value.is_object() || serde_json::to_string(&value).ok().as_deref() != Some(raw.as_str())
        {
            return Err(refused());
        }
        Ok(value)
    });
    Ok([a?, b?, c?, d?, e?, f?, g?, h?, i?])
}

fn ordered(values: &[&str]) -> bool {
    let mut last = None;
    for text in values {
        if text.len() != 24 || !text.ends_with('Z') {
            return false;
        }
        let Ok(at) = text.parse::<jiff::Timestamp>() else {
            return false;
        };
        if last.is_some_and(|previous| previous > at) {
            return false;
        }
        last = Some(at);
    }
    true
}

fn refused() -> StoreError {
    StoreError("bound ACP continuation preparation conflict".into())
}
