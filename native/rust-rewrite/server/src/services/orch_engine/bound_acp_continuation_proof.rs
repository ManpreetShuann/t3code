//! Read-only proof for the same already-owned, nonretained bound ACP session.
//! The caller must retain the actual in-memory transport from the first Send.
use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};

use super::{
    bound_acp_model_policy::{BoundAcpModelPreference, authorize_first_model},
    bound_acp_owned_store::is_retained_bound_acp_thread,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    continuation_sqlite::ContinuationRequest,
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendOutcome, FirstSendRequest, read_scoped_first_send_outcome},
    ids::{EffectId, Timestamp},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    provider::ProviderSession,
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

const MAX: i64 = 128 * 1024;
const MAX_SAFE_ORDINAL: u64 = 9_007_199_254_740_991;

pub struct BoundAcpContinuationInput<'a> {
    pub binding: &'a BoundAcpStart,
    pub live: &'a dyn ProviderSession,
    pub first_command: &'a ServerCommand,
    pub first: FirstSendRequest<'a>,
    pub second_command: &'a ServerCommand,
    pub second: ContinuationRequest<'a>,
}

#[derive(Clone, Copy)]
pub(super) enum BoundAcpContinuationPhase {
    Fresh,
    /// Exact successor receipt/events staged in the admission writer tx,
    /// before successor projections, checkpoint disposition, or Start.
    Staged,
}

#[derive(PartialEq, Eq)]
pub(super) struct BoundAcpContinuationProof {
    pub provider: Value,
    pub provider_raw: String,
    pub model: Map<String, Value>,
    pub item_ordinal: u64,
    pub completed_at: Timestamp,
    pub checkpoint: EffectId,
}

pub(super) fn prove_bound_acp_continuation(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    phase: BoundAcpContinuationPhase,
) -> Stored<BoundAcpContinuationProof> {
    let b = input.binding;
    let first = &input.first;
    let next = &input.second;
    let before = first.target;
    let after = next.target;
    let command = input.second_command;
    if next.project != b.project()
        || next.thread != b.thread()
        || next.prior_ordinal != 1
        || next.prior_run != before.run
        || after.instance != b.instance()
        || after.provider_thread != b.provider_thread()
        || first.model != next.model
        || !distinct(
            input.first_command.command_id().as_str(),
            command.command_id().as_str(),
        )
        || !distinct(first.message.as_str(), next.message.as_str())
        || !distinct(before.run.as_str(), after.run.as_str())
        || !distinct(before.root.as_str(), after.root.as_str())
        || !distinct(before.attempt.as_str(), after.attempt.as_str())
        || !distinct(
            before.checkpoint_scope.as_str(),
            after.checkpoint_scope.as_str(),
        )
    {
        return Err(conflict());
    }
    bind_ordinary_text_dispatch(command, next.thread, next.message).map_err(|_| conflict())?;
    let completed_at =
        require_bound_predecessor_terminal(store, tx, b, input.first_command, first, input.live)?;
    if utc(&completed_at)? > utc(next.accepted_at.as_str())? {
        return Err(conflict());
    }
    let thread = b.thread().as_str();
    let provider_raw: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id=?1 AND thread_id=?2 AND provider_session_id=?3
           AND provider_instance_id=?4 AND driver='acp' AND status='idle'
           AND first_run_ordinal=1 AND last_run_ordinal=1 AND owner_node_id IS NULL
           AND updated_at=?5 AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
            params![
                b.provider_thread().as_str(),
                thread,
                b.session().as_str(),
                b.instance().as_str(),
                completed_at,
                MAX
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    let provider: Value = serde_json::from_str(&provider_raw).map_err(|_| conflict())?;
    let created = provider["createdAt"].as_str().ok_or_else(conflict)?;
    if utc(created)? > utc(&completed_at)? {
        return Err(conflict());
    }
    let mut expected = b.idle().clone();
    expected["firstRunOrdinal"] = json!(1);
    expected["lastRunOrdinal"] = json!(1);
    expected["createdAt"] = json!(created);
    expected["updatedAt"] = json!(completed_at);
    if provider != expected || !exact_successor_scope(tx, input, phase)? {
        return Err(conflict());
    }
    let item_ordinal: u64 = tx.query_row(
        "SELECT MAX(ordinal) FROM (
           SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
           UNION ALL SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
         )",
        [thread], |row| row.get(0),
    ).map_err(|_| conflict())?;
    let item_ordinal = item_ordinal
        .checked_add(1)
        .filter(|n| (3..=MAX_SAFE_ORDINAL).contains(n))
        .ok_or_else(conflict)?;
    let checkpoint = prove_unclaimed_first_checkpoint(
        tx,
        input.binding,
        input.first_command,
        input.first.target,
        &completed_at,
    )?;
    Ok(BoundAcpContinuationProof {
        provider,
        provider_raw,
        model: next.model.clone(),
        item_ordinal,
        completed_at: Timestamp::new(completed_at),
        checkpoint,
    })
}

/// Immutable predecessor proof: does not infer ownership from old Start ACK,
/// or require the mutable provider last run ordinal still be one.
pub(super) fn require_bound_predecessor_terminal(
    store: &Store,
    tx: &Transaction<'_>,
    b: &BoundAcpStart,
    first_command: &ServerCommand,
    first: &FirstSendRequest<'_>,
    live: &dyn ProviderSession,
) -> Stored<String> {
    let ids = first.target;
    if !std::ptr::eq(store.connection(), &**tx)
        || tx.is_autocommit()
        || first.thread != b.thread()
        || first_command.thread_id() != b.thread()
        || ids.instance != b.instance()
        || ids.provider_thread != b.provider_thread()
        || first.provider_template != b.idle()
        || live.provider_session() != b.ready()
        || is_retained_bound_acp_thread(tx, b.project(), b.thread(), b.instance())?
    {
        return Err(conflict());
    }
    let model = first
        .model
        .get("model")
        .and_then(Value::as_str)
        .ok_or_else(conflict)?;
    if first.model.len() != 2
        || first.model.get("instanceId").and_then(Value::as_str) != Some(b.instance().as_str())
        || authorize_first_model(
            BoundAcpModelPreference::Exact(model),
            live.confirmed_startup_model(),
            true,
        )
        .is_err()
    {
        return Err(conflict());
    }
    let Some(FirstSendOutcome::Completed {
        completed_at,
        reply,
    }) = read_scoped_first_send_outcome(
        store,
        b.project(),
        first_command,
        FirstSendRequest {
            thread: first.thread,
            message: first.message,
            target: ids,
            provider_template: first.provider_template,
            model: first.model,
            accepted_at: first.accepted_at,
        },
    )?
    else {
        return Err(conflict());
    };

    let turn = format!("acp-text-turn:{}:1", ids.attempt);
    let reply_id = format!("acp-text-reply:{turn}");
    let (ready, fact): (String, String) = tx.query_row(
        "SELECT ready.payload_json, turn.payload_json
         FROM orchestration_v2_projection_provider_turns turn
         JOIN orchestration_v2_projection_provider_threads peer
           ON peer.thread_id=turn.thread_id AND peer.provider_thread_id=turn.provider_thread_id
         JOIN orchestration_v2_projection_provider_sessions ready
           ON ready.provider_session_id=peer.provider_session_id AND ready.thread_id=turn.thread_id
         JOIN orchestration_v2_projection_provider_session_bindings bind
           ON bind.provider_session_id=ready.provider_session_id AND bind.thread_id=turn.thread_id
         JOIN orchestration_v2_projection_threads app
           ON app.thread_id=turn.thread_id AND app.active_provider_thread_id=peer.provider_thread_id
         JOIN projection_projects p ON p.project_id=app.project_id
         JOIN orchestration_v2_projection_run_attempts a ON a.attempt_id=turn.run_attempt_id
           AND a.run_id=?10 AND a.status='completed'
           AND (a.provider_turn_id IS NULL OR a.provider_turn_id=turn.provider_turn_id)
           AND a.thread_id=turn.thread_id
         JOIN orchestration_v2_projection_checkpoint_scopes ck ON ck.scope_id=?11
           AND ck.thread_id=turn.thread_id AND ck.node_id=turn.node_id AND ck.run_id=?10
           AND ck.kind='root_run' AND ck.parent_scope_id IS NULL
           AND ck.provider_thread_id=peer.provider_thread_id
         JOIN orchestration_v2_projection_messages msg ON msg.message_id=?9 AND msg.run_id=?10
           AND msg.thread_id=turn.thread_id AND msg.node_id=turn.node_id
           AND msg.role='assistant' AND msg.streaming=0 AND msg.updated_at=?6
         JOIN orchestration_v2_projection_turn_items item ON item.turn_item_id=?15
           AND item.thread_id=turn.thread_id AND item.run_id=?10 AND item.node_id=turn.node_id
           AND item.provider_thread_id=peer.provider_thread_id AND item.provider_turn_id=turn.provider_turn_id
           AND item.type='assistant_message' AND item.status='completed' AND item.updated_at=?6
         WHERE turn.provider_turn_id=?1 AND turn.thread_id=?2 AND turn.provider_thread_id=?3
           AND turn.node_id=?4 AND turn.run_attempt_id=?5 AND turn.ordinal=1
           AND turn.status='completed' AND turn.completed_at=?6
           AND peer.provider_session_id=?7 AND peer.provider_instance_id=?8 AND peer.driver='acp'
           AND ready.driver='acp' AND ready.status='ready' AND ready.provider_instance_id=?8
           AND p.project_id=?12 AND p.workspace_root=?13 AND p.archived_at IS NULL AND p.deleted_at IS NULL
           AND ready.model IS ?14
           AND typeof(ready.payload_json)='text' AND octet_length(ready.payload_json)<=?16
           AND typeof(turn.payload_json)='text' AND octet_length(turn.payload_json)<=?16
           AND CASE WHEN json_valid(ck.payload_json) AND octet_length(ck.payload_json)<=?16
                    THEN json_extract(ck.payload_json,'$.cwd')=?13 ELSE 0 END
           AND CASE WHEN json_valid(a.payload_json) AND octet_length(a.payload_json)<=?16
                    THEN json_extract(a.payload_json,'$.nativeThreadId')=?17
                      AND (json_type(a.payload_json,'$.providerTurnId')='null'
                            OR json_extract(a.payload_json,'$.providerTurnId')=?1)
                    ELSE 0 END
           AND CASE WHEN json_valid(item.payload_json) AND octet_length(item.payload_json)<=?16
                    THEN json_extract(item.payload_json,'$.phase')='final_answer'
                      AND json_extract(item.payload_json,'$.messageId')=?9
                      AND json_extract(item.payload_json,'$.text')=?18 ELSE 0 END
           AND NOT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_provider_session_bindings other
             WHERE (other.thread_id=turn.thread_id AND other.provider_session_id<>?7)
                OR (other.provider_session_id=?7 AND other.thread_id<>turn.thread_id)
           )",
        params![turn, b.thread().as_str(), b.provider_thread().as_str(), ids.root.as_str(),
            ids.attempt.as_str(), completed_at, b.session().as_str(), b.instance().as_str(),
            reply_id, ids.run.as_str(), ids.checkpoint_scope.as_str(), b.project().as_str(), b.cwd(),
            b.ready()["model"].as_str(), item_id_for_message(&reply_id), MAX, b.native_session(), reply],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|_| conflict())?;
    let ready: Value = serde_json::from_str(&ready).map_err(|_| conflict())?;
    let fact: Value = serde_json::from_str(&fact).map_err(|_| conflict())?;
    if &ready != b.ready()
        || fact["id"].as_str() != Some(&turn)
        || fact["runAttemptId"].as_str() != Some(ids.attempt.as_str())
        || fact["nodeId"].as_str() != Some(ids.root.as_str())
        || fact["providerThreadId"].as_str() != Some(b.provider_thread().as_str())
        || fact["status"] != "completed"
        || fact["ordinal"] != 1
        || fact.get("nativeTurnRef") != Some(&Value::Null)
        || fact["nativeThreadRef"]
            != json!({"driver":"acp","nativeId":b.native_session(),"strength":"strong"})
        || fact["completedAt"].as_str() != Some(&completed_at)
        || fact.get("promptDropped").is_some()
    {
        return Err(conflict());
    }
    Ok(completed_at)
}

fn exact_successor_scope(
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    phase: BoundAcpContinuationPhase,
) -> Stored<bool> {
    let second = &input.second;
    let target = second.target;
    let first = input.first.target;
    let command = input.second_command.command_id().as_str();
    let first_turn = format!("acp-text-turn:{}:1", first.attempt);
    tx.query_row(
        "SELECT NOT EXISTS(
           SELECT 1 FROM orchestration_v2_projection_runs WHERE run_id=?1 OR (thread_id=?2 AND run_id<>?3)
           UNION ALL SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE attempt_id=?4 OR (thread_id=?2 AND attempt_id<>?5)
           UNION ALL SELECT 1 FROM orchestration_v2_projection_nodes WHERE node_id=?6 OR (thread_id=?2 AND node_id<>?7)
           UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id=?8 OR (thread_id=?2 AND run_id IS NOT ?3)
           UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes WHERE scope_id=?9 OR (thread_id=?2 AND scope_id<>?10)
           UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?2 AND provider_thread_id<>?11
           UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=?2 AND provider_turn_id<>?12
           UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?2
           UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?2
             AND (run_id IS NOT ?3 OR turn_item_id NOT IN (?17,?18))
           UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions pos WHERE pos.thread_id=?2
             AND NOT EXISTS(
               SELECT 1 FROM orchestration_v2_projection_turn_items item
               WHERE item.thread_id=pos.thread_id AND item.turn_item_id=pos.turn_item_id
                 AND item.ordinal=pos.ordinal AND item.turn_item_id IN (?17,?18)
             )
           UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE effect_id=?13 OR command_id=?14
           UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE command_id=?14
         ) AND (
           (?15 AND NOT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?14)
                AND NOT EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?14))
           OR (NOT ?15 AND EXISTS(
               SELECT 1 FROM orchestration_command_receipts
               WHERE command_id=?14 AND aggregate_kind='thread' AND aggregate_id=?2
                 AND command_type='message.dispatch' AND status='accepted' AND error IS NULL
                 AND accepted_at=?16 AND result_sequence=0
             ) AND (SELECT COUNT(*) FROM (
               SELECT 1 FROM orchestration_events WHERE command_id=?14 AND aggregate_kind='thread'
                 AND stream_id=?2 AND application_event_version=2 AND occurred_at=?16 LIMIT 8
             ))=7 AND (SELECT COUNT(*) FROM (
               SELECT 1 FROM orchestration_events WHERE command_id=?14 LIMIT 8
             ))=7 AND EXISTS(
               SELECT 1 FROM orchestration_events WHERE command_id=?14 AND event_type='run.created'
                 AND CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?19
                               AND json_valid(payload_json)
                          THEN json_extract(payload_json,'$.id')=?1 AND json_extract(payload_json,'$.ordinal')=2
                          ELSE 0 END
             ))
         )",
        params![target.run.as_str(), second.thread.as_str(), second.prior_run.as_str(),
            target.attempt.as_str(), first.attempt.as_str(), target.root.as_str(), first.root.as_str(),
            second.message.as_str(), target.checkpoint_scope.as_str(), first.checkpoint_scope.as_str(),
            target.provider_thread.as_str(), first_turn, format!("effect:{command}:provider-turn.start:{}", target.run),
            command, matches!(phase, BoundAcpContinuationPhase::Fresh), second.accepted_at.as_str(),
            item_id_for_message(input.first.message.as_str()), item_id_for_message(&format!("acp-text-reply:{first_turn}")), MAX],
        |row| row.get(0),
    ).map_err(|_| conflict())
}

/// Prove the one inert checkpoint expected after exact native completion.
/// Never claim the checkpoint here; continuation and read-only reopen both
/// require the same unclaimed, exact-scoped row and succeeded prompt effect.
pub(super) fn prove_unclaimed_first_checkpoint(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    first_command: &ServerCommand,
    prior: FirstSendIds<'_>,
    completed_at: &str,
) -> Stored<EffectId> {
    let command = first_command.command_id().as_str();
    let effect = format!("effect:checkpoint.capture:{}", prior.run);
    let prior_start = format!("effect:{command}:provider-turn.start:{}", prior.run);
    let born = utc(completed_at)?
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let exact: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM orchestration_v2_effect_outbox WHERE effect_id=?1 AND command_id=?2
             AND thread_id=?3 AND effect_type='checkpoint.capture' AND status='pending'
             AND attempt_count=0 AND lease_owner IS NULL AND lease_expires_at IS NULL
             AND completed_at IS NULL AND last_error IS NULL
             AND updated_at=?4 AND created_at=?4 AND available_at=?4 AND payload_json=?5
         ) AND EXISTS(
           SELECT 1 FROM orchestration_v2_effect_outbox WHERE effect_id=?6 AND command_id=?7
             AND thread_id=?3 AND effect_type='provider-turn.start' AND status='succeeded'
             AND attempt_count=1 AND lease_owner IS NULL AND lease_expires_at IS NULL
             AND completed_at IS NOT NULL AND last_error IS NULL AND payload_json=?8
         ) AND NOT EXISTS(
           SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?3
             AND effect_id<>?1 AND status IN ('pending','running')
         )",
        params![effect, format!("command:{effect}"), binding.thread().as_str(), born,
            json!({"type":"checkpoint.capture","runId":prior.run,"scopeId":prior.checkpoint_scope}).to_string(),
            prior_start, command, json!({"type":"provider-turn.start","runId":prior.run}).to_string()],
        |row| row.get(0),
    ).map_err(|_| conflict())?;
    exact.then(|| EffectId::new(effect)).ok_or_else(conflict)
}

fn distinct(left: &str, right: &str) -> bool {
    left != right
        && [left, right].into_iter().all(|id| {
            !id.is_empty()
                && id.len() <= 512
                && id.trim() == id
                && !id.chars().any(char::is_control)
        })
}

fn item_id_for_message(message: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut id = String::from("turn-item:message:");
    for byte in message.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            id.push(char::from(byte));
        } else {
            id.push('%');
            id.push(char::from(HEX[usize::from(byte >> 4)]));
            id.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    id
}

fn utc(value: &str) -> Stored<jiff::Timestamp> {
    if !value.ends_with('Z') || value.len() > 35 {
        return Err(conflict());
    }
    value.parse().map_err(|_| conflict())
}

fn conflict() -> StoreError {
    StoreError("bound ACP continuation scope conflict".into())
}
