//! Insert-only projection for the paired result of a settled ACP Stop.
//!
//! The enclosing settlement transaction writes the interrupted core records
//! first and owns event append, fencing, and all other writes.

use rusqlite::{Transaction, params};
use serde_json::Value;

use super::{
    bound_acp_start::BoundAcpStart,
    interrupt_result::{InterruptResultBinding, InterruptResultScope},
};

use crate::services::{
    orch_engine::{event::StoredEvent, run_completion::RootCompletionScope, state::field},
    orchestration::db::{StoreError, Stored},
};

const MAX_SAFE_ORDINAL: u64 = 9_007_199_254_740_991;
const MAX_PROJECTION_BYTES: i64 = 512 * 1024;
const MAX_REASON_BYTES: usize = 64 * 1024;

/// Require the original projected request and exact interrupted core rows,
/// then insert only its result. The root's optional provider-turn link is
/// preserved, while the parent request must reference the actual provider turn.
pub fn project_interrupt_result(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    event: &StoredEvent,
) -> Stored<()> {
    project_interrupt_result_for(
        tx,
        scope,
        event,
        InterruptResultScope::Legacy(InterruptResultBinding::Ordinary),
    )
}

pub(super) fn project_generated_second_interrupt_result(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    event: &StoredEvent,
) -> Stored<()> {
    project_interrupt_result_for(
        tx,
        scope,
        event,
        InterruptResultScope::Legacy(InterruptResultBinding::GeneratedSecond),
    )
}

/// Requires the already settled wire-second core rows and their original
/// exact interrupt request. The caller still owns terminal proof and commit.
pub(super) fn project_wire_second_interrupt_result(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    event: &StoredEvent,
) -> Stored<()> {
    project_interrupt_result_for(
        tx,
        scope,
        event,
        InterruptResultScope::Legacy(InterruptResultBinding::WireSecond),
    )
}

/// Insert only the result of the exact bound second root. This is not a
/// receipt, effect acknowledgement, or permission to invoke the provider.
#[allow(dead_code, reason = "bound second Stop settlement is not wired yet")]
pub(super) fn project_bound_second_interrupt_result(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    event: &StoredEvent,
    binding: &BoundAcpStart,
) -> Stored<()> {
    project_interrupt_result_for(tx, scope, event, InterruptResultScope::BoundSecond(binding))
}

fn require_bound_second_context(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    binding: &BoundAcpStart,
) -> Stored<()> {
    let exact: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM orchestration_v2_projection_threads AS app
           JOIN projection_projects AS project ON project.project_id=app.project_id
           JOIN orchestration_v2_projection_provider_sessions AS ready ON ready.thread_id=app.thread_id
           JOIN orchestration_v2_projection_provider_session_bindings AS attached
             ON attached.thread_id=app.thread_id AND attached.provider_session_id=ready.provider_session_id
           JOIN orchestration_v2_projection_checkpoint_scopes AS ck ON ck.thread_id=app.thread_id
           JOIN orchestration_v2_projection_provider_threads AS peer
             ON peer.thread_id=app.thread_id AND peer.provider_session_id=ready.provider_session_id
           WHERE app.thread_id=?1 AND app.project_id=?2 AND project.workspace_root=?3
             AND app.archived_at IS NULL AND app.deleted_at IS NULL AND app.fork_run_ids_json IS NULL
             AND project.archived_at IS NULL AND project.deleted_at IS NULL
             AND app.provider_instance_id=?4 AND app.active_provider_thread_id=?5
             AND ready.provider_session_id=?6 AND ready.provider_instance_id=?4 AND ready.provider=?4
             AND ready.driver='acp' AND ready.status='ready' AND ready.payload_json=?7
             AND peer.provider_thread_id=?5 AND peer.provider_instance_id=?4 AND peer.driver='acp'
             AND peer.status='idle' AND peer.first_run_ordinal=1 AND peer.last_run_ordinal=2
             AND ck.scope_id=?8 AND ck.run_id=?9 AND ck.node_id=?10 AND ck.provider_thread_id=?5
             AND ck.parent_scope_id IS NULL AND ck.kind='root_run' AND ck.advances_app_run_count=1
             AND ck.ordinal_within_parent=0
             AND CASE WHEN typeof(ck.payload_json)='text' AND octet_length(ck.payload_json)<=?11
                 AND json_valid(ck.payload_json) THEN
                   json_extract(ck.payload_json,'$.cwd')=?3
                   AND NOT EXISTS(SELECT 1 FROM json_each(ck.payload_json) GROUP BY key HAVING count(*)>1)
                 ELSE 0 END
         )",
        params![scope.thread.as_str(), binding.project().as_str(), binding.cwd(), scope.instance.as_str(),
            scope.provider_thread.as_str(), binding.session().as_str(), binding.ready().to_string(),
            scope.checkpoint_scope.as_str(), scope.run.as_str(), scope.root_node.as_str(), MAX_PROJECTION_BYTES],
        |row| row.get(0),
    ).map_err(|_| conflict())?;
    if !exact {
        return Err(conflict());
    }
    Ok(())
}

fn project_interrupt_result_for(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    event: &StoredEvent,
    result_binding: InterruptResultScope<'_>,
) -> Stored<()> {
    let turn_ordinal = result_binding.ordinal();
    if !result_binding.matches_scope(scope) {
        return Err(conflict());
    }
    if let InterruptResultScope::BoundSecond(binding) = result_binding {
        require_bound_second_context(tx, scope, binding)?;
    }
    let (thread, run, attempt, root, provider_thread, turn, instance) = (
        scope.thread.as_str(),
        scope.run.as_str(),
        scope.attempt.as_str(),
        scope.root_node.as_str(),
        scope.provider_thread.as_str(),
        scope.provider_turn.as_str(),
        scope.instance.as_str(),
    );
    let base = &event.event.base;
    let payload = &event.event.payload;
    let completed_at = base.occurred_at.as_str();
    let completed = parse_time(completed_at).ok_or_else(conflict)?;
    let reason = payload
        .get("message")
        .and_then(Value::as_str)
        .filter(|reason| valid_reason(reason))
        .ok_or_else(conflict)?;
    if scope.driver != "acp"
        || ![
            thread,
            run,
            attempt,
            root,
            provider_thread,
            turn,
            instance,
            scope.checkpoint_scope.as_str(),
            base.id.as_str(),
        ]
        .into_iter()
        .all(entity)
        || event.command_id.is_some()
        || !(1..=MAX_SAFE_ORDINAL).contains(&event.sequence)
        || event.event.kind.as_str() != "turn-item.updated"
        || &base.thread_id != scope.thread
        || base.run_id.as_ref() != Some(scope.run)
        || base.node_id.as_ref() != Some(scope.root_node)
        || base.provider_instance_id.as_ref() != Some(scope.instance)
        || base.driver.is_some()
        || base.raw_event_id.is_some()
    {
        return Err(conflict());
    }
    let item_prefix = run_signal_prefix(run);
    let request_id = format!("{item_prefix}interrupt-request");
    let result_id = format!("{item_prefix}interrupt-result");
    if !payload.as_object().is_some_and(|fields| fields.len() == 16)
        || !matches_fields(
            payload,
            &[
                ("id", &result_id),
                ("threadId", thread),
                ("runId", run),
                ("nodeId", root),
                ("providerThreadId", provider_thread),
                ("parentItemId", &request_id),
                ("status", "interrupted"),
                ("title", "Interrupted"),
                ("startedAt", completed_at),
                ("completedAt", completed_at),
                ("updatedAt", completed_at),
                ("type", "run_interrupt_result"),
            ],
        )
        || !null(payload, "nativeItemRef")
        || !(null(payload, "providerTurnId") || field(payload, "providerTurnId") == Some(turn))
    {
        return Err(conflict());
    }

    let records = tx
        .query_row(
            "SELECT r.ordinal, r.payload_json, a.provider_turn_id, a.payload_json,
                    n.provider_turn_id, n.checkpoint_scope_id, n.payload_json,
                    p.payload_json, t.started_at, t.completed_at, t.payload_json,
                    q.ordinal, q.updated_at, q.payload_json
             FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_run_attempts a
               ON a.thread_id=r.thread_id AND a.run_id=r.run_id
             JOIN orchestration_v2_projection_nodes n
               ON n.thread_id=r.thread_id AND n.run_id=r.run_id
             JOIN orchestration_v2_projection_provider_threads p
               ON p.thread_id=r.thread_id AND p.provider_thread_id=r.provider_thread_id
             JOIN orchestration_v2_projection_provider_turns t
               ON t.thread_id=r.thread_id AND t.provider_thread_id=p.provider_thread_id
             JOIN orchestration_v2_projection_turn_items q
               ON q.thread_id=r.thread_id AND q.run_id=r.run_id
             WHERE r.thread_id=?1 AND r.run_id=?2 AND a.attempt_id=?3 AND n.node_id=?4
               AND p.provider_thread_id=?5 AND t.provider_turn_id=?6 AND q.turn_item_id=?7
               AND r.provider_instance_id=?8 AND r.status='interrupted' AND r.completed_at=?9
               AND a.provider_instance_id=?8 AND a.root_node_id=?4 AND a.attempt_ordinal=1
               AND a.provider_thread_id=?5 AND a.status='interrupted'
               AND (a.provider_turn_id IS NULL OR a.provider_turn_id=?6)
               AND n.root_node_id=?4 AND n.parent_node_id IS NULL AND n.runtime_request_id IS NULL
               AND n.kind='root_turn' AND n.status='interrupted' AND n.completed_at=?9
               AND n.provider_thread_id=?5 AND (n.provider_turn_id IS NULL OR n.provider_turn_id=?6)
               AND (n.checkpoint_scope_id IS NULL OR n.checkpoint_scope_id=?10)
               AND p.provider_instance_id=?8 AND p.driver='acp' AND p.owner_node_id IS NULL
               AND p.status='idle'
               AND t.node_id=?4 AND t.run_attempt_id=?3 AND t.ordinal=?12 AND t.status='interrupted'
               AND (?12=1 OR r.ordinal=2)
               AND q.node_id=?4 AND q.provider_thread_id=?5 AND q.provider_turn_id=?6
               AND q.parent_item_id IS NULL AND q.type='run_interrupt_request' AND q.status='completed'
               AND typeof(q.updated_at)='text' AND octet_length(q.updated_at)<=35
               AND typeof(t.started_at)='text' AND octet_length(t.started_at)<=35
               AND typeof(t.completed_at)='text' AND octet_length(t.completed_at)<=35
               AND typeof(r.payload_json)='text' AND octet_length(r.payload_json)<=?11
               AND typeof(a.payload_json)='text' AND octet_length(a.payload_json)<=?11
               AND typeof(n.payload_json)='text' AND octet_length(n.payload_json)<=?11
               AND typeof(p.payload_json)='text' AND octet_length(p.payload_json)<=?11
               AND typeof(t.payload_json)='text' AND octet_length(t.payload_json)<=?11
               AND typeof(q.payload_json)='text' AND octet_length(q.payload_json)<=?11",
            params![
                thread, run, attempt, root, provider_thread, turn, request_id, instance,
                completed_at, scope.checkpoint_scope.as_str(), MAX_PROJECTION_BYTES, turn_ordinal
            ],
            |row| {
                Ok(IndexedRecords {
                    run_ordinal: row.get(0)?,
                    run: row.get(1)?,
                    attempt_turn: row.get(2)?,
                    attempt: row.get(3)?,
                    root_turn: row.get(4)?,
                    root_checkpoint: row.get(5)?,
                    root: row.get(6)?,
                    provider_thread: row.get(7)?,
                    turn_start: row.get(8)?,
                    turn_end: row.get(9)?,
                    turn: row.get(10)?,
                    request_ordinal: row.get(11)?,
                    request_time: row.get(12)?,
                    request: row.get(13)?,
                })
            },
        )
        .map_err(|_| conflict())?;
    let expected_ordinal = safe_ordinal(records.run_ordinal)
        .and_then(|ordinal| ordinal.checked_mul(100))
        .and_then(|ordinal| ordinal.checked_add(98))
        .filter(|ordinal| *ordinal <= MAX_SAFE_ORDINAL)
        .ok_or_else(conflict)?;
    if payload["ordinal"].as_u64() != Some(expected_ordinal)
        || !link(payload, "providerTurnId", records.root_turn.as_deref())
    {
        return Err(conflict());
    }

    let started = parse_time(&records.turn_start).ok_or_else(conflict)?;
    let ended = parse_time(&records.turn_end).ok_or_else(conflict)?;
    let requested = parse_time(&records.request_time).ok_or_else(conflict)?;
    if !(started <= requested && requested <= ended && ended <= completed) {
        return Err(conflict());
    }
    let run_json = decode(&records.run)?;
    let attempt_json = decode(&records.attempt)?;
    let root_json = decode(&records.root)?;
    let provider_thread_json = decode(&records.provider_thread)?;
    let turn_json = decode(&records.turn)?;
    let request_json = decode(&records.request)?;

    if !matches_fields(
        &run_json,
        &[
            ("id", run),
            ("threadId", thread),
            ("rootNodeId", root),
            ("activeAttemptId", attempt),
            ("providerThreadId", provider_thread),
            ("providerInstanceId", instance),
            ("completedAt", completed_at),
            ("status", "interrupted"),
        ],
    ) || run_json["ordinal"].as_u64() != safe_ordinal(records.run_ordinal)
        || !matches_fields(
            &attempt_json,
            &[
                ("id", attempt),
                ("runId", run),
                ("rootNodeId", root),
                ("providerThreadId", provider_thread),
                ("providerInstanceId", instance),
                ("completedAt", completed_at),
                ("status", "interrupted"),
                ("reason", "initial"),
            ],
        )
        || attempt_json["attemptOrdinal"].as_u64() != Some(1)
        || !link(
            &attempt_json,
            "providerTurnId",
            records.attempt_turn.as_deref(),
        )
        || !matches_fields(
            &root_json,
            &[
                ("id", root),
                ("threadId", thread),
                ("runId", run),
                ("rootNodeId", root),
                ("providerThreadId", provider_thread),
                ("completedAt", completed_at),
                ("kind", "root_turn"),
                ("status", "interrupted"),
            ],
        )
        || root_json["countsForRun"].as_bool() != Some(true)
        || !null(&root_json, "parentNodeId")
        || !null(&root_json, "runtimeRequestId")
        || !link(&root_json, "providerTurnId", records.root_turn.as_deref())
        || !link(
            &root_json,
            "checkpointScopeId",
            records.root_checkpoint.as_deref(),
        )
        || !matches_fields(
            &provider_thread_json,
            &[
                ("id", provider_thread),
                ("appThreadId", thread),
                ("providerInstanceId", instance),
                ("driver", "acp"),
                ("status", "idle"),
            ],
        )
        || !null(&provider_thread_json, "ownerNodeId")
        || !matches_fields(
            &turn_json,
            &[
                ("id", turn),
                ("nodeId", root),
                ("runAttemptId", attempt),
                ("providerThreadId", provider_thread),
                ("status", "interrupted"),
                ("startedAt", &records.turn_start),
                ("completedAt", &records.turn_end),
            ],
        )
        || turn_json["ordinal"].as_u64() != Some(turn_ordinal)
        || !result_binding.matches_provider_refs(scope, &provider_thread_json, &turn_json)
        || matches!(result_binding, InterruptResultScope::BoundSecond(binding)
            if field(&attempt_json, "nativeThreadId") != Some(binding.native_session())
                || records.turn_end != completed_at)
        || !matches_fields(
            &request_json,
            &[
                ("id", &request_id),
                ("threadId", thread),
                ("runId", run),
                ("nodeId", root),
                ("providerThreadId", provider_thread),
                ("providerTurnId", turn),
                ("type", "run_interrupt_request"),
                ("status", "completed"),
                ("title", "Interrupt requested"),
                ("startedAt", &records.request_time),
                ("completedAt", &records.request_time),
                ("updatedAt", &records.request_time),
                ("message", reason),
            ],
        )
        || !null(&request_json, "nativeItemRef")
        || !null(&request_json, "parentItemId")
        || !request_json
            .as_object()
            .is_some_and(|fields| fields.len() == 16)
        || safe_ordinal(records.request_ordinal).is_none()
        || request_json["ordinal"].as_u64() != safe_ordinal(records.request_ordinal)
    {
        return Err(conflict());
    }

    if tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,
              parent_item_id,ordinal,type,status,updated_at,payload_json,inline_work_output)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,'run_interrupt_result','interrupted',?9,?10,0
         WHERE NOT EXISTS (
             SELECT 1 FROM orchestration_v2_projection_turn_items
             WHERE turn_item_id=?1 OR (thread_id=?2 AND run_id=?3 AND type='run_interrupt_result')
         )",
        params![
            result_id,
            thread,
            run,
            root,
            provider_thread,
            records.root_turn,
            request_id,
            expected_ordinal as i64,
            completed_at,
            payload.to_string(),
        ],
    )? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

struct IndexedRecords {
    run_ordinal: i64,
    run: String,
    attempt_turn: Option<String>,
    attempt: String,
    root_turn: Option<String>,
    root_checkpoint: Option<String>,
    root: String,
    provider_thread: String,
    turn_start: String,
    turn_end: String,
    turn: String,
    request_ordinal: i64,
    request_time: String,
    request: String,
}

fn decode(value: &str) -> Stored<Value> {
    serde_json::from_str(value).map_err(|_| conflict())
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn parse_time(value: &str) -> Option<jiff::Timestamp> {
    if value.len() <= 35 && value.ends_with('Z') {
        value.parse().ok()
    } else {
        None
    }
}

fn valid_reason(reason: &str) -> bool {
    reason.len() <= MAX_REASON_BYTES
        && !reason
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn safe_ordinal(value: i64) -> Option<u64> {
    u64::try_from(value)
        .ok()
        .filter(|ordinal| (1..=MAX_SAFE_ORDINAL).contains(ordinal))
}

fn matches_fields(record: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, value)| field(record, key) == Some(*value))
}

fn null(record: &Value, key: &str) -> bool {
    record.get(key) == Some(&Value::Null)
}

fn link(record: &Value, key: &str, indexed: Option<&str>) -> bool {
    match indexed {
        Some(id) => field(record, key) == Some(id),
        None => null(record, key),
    }
}

fn run_signal_prefix(run: &str) -> String {
    use std::fmt::Write;
    let mut prefix = String::from("turn-item:run:");
    for byte in run.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            prefix.push(char::from(byte));
        } else {
            write!(&mut prefix, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
    prefix.push_str(":signal:");
    prefix
}

fn conflict() -> StoreError {
    StoreError("interrupted result projection conflict".into())
}
