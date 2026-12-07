//! UPDATE-only projection for ordinary completed or interrupted root runs.
//!
//! The original ProjectionStore upserts these four rows and touches app-thread
//! activity. This path requires them to exist and refuses any other changes,
//! including reassignment of the app's active provider thread. Invoke inside
//! the same write transaction as the run fence and event append and roll back
//! on error. This does not publish, perform checkpoint capture, or claim RPCs.

use rusqlite::{OptionalExtension, Params, Transaction, params};
use serde_json::{Value, json};

use crate::services::orch_engine::{event::StoredEvent, run_completion::RootCompletionScope};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_PAYLOAD: i64 = 512 * 1024;
const PROTECTED: [&str; 4] = [
    "delegatedCompletion",
    "restartCancelledBackgroundWork",
    "explicitQueue",
    "output",
];

#[derive(Clone, Copy)]
enum RootTerminalStatus {
    Completed,
    Interrupted,
}

impl RootTerminalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
        }
    }
}

pub fn project_completed_root_run(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    events: &[StoredEvent],
) -> Stored<()> {
    project_terminal_root_run(tx, scope, events, RootTerminalStatus::Completed)
}

/// Project only the attempt, run, root node, and reusable provider thread,
/// in that order. The caller owns interruption-result and checkpoint policy.
pub fn project_interrupted_root_run(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    events: &[StoredEvent],
) -> Stored<()> {
    project_terminal_root_run(tx, scope, events, RootTerminalStatus::Interrupted)
}

fn project_terminal_root_run(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    events: &[StoredEvent],
    terminal: RootTerminalStatus,
) -> Stored<()> {
    let [attempt, run, node, provider] = events else {
        return Err(invalid());
    };
    let thread = scope.thread.as_str();
    let run_id = scope.run.as_str();
    let attempt_id = scope.attempt.as_str();
    let root = scope.root_node.as_str();
    let native = scope.provider_thread.as_str();
    let turn = scope.provider_turn.as_str();
    let instance = scope.instance.as_str();
    let checkpoint = scope.checkpoint_scope.as_str();
    let now = run.event.base.occurred_at.as_str();
    let time = now.parse::<jiff::Timestamp>().map_err(|_| invalid())?;
    if !now.ends_with('Z')
        || ![
            thread,
            run_id,
            attempt_id,
            root,
            native,
            turn,
            instance,
            checkpoint,
            scope.driver,
        ]
        .into_iter()
        .all(|id| {
            !id.is_empty()
                && id.len() <= 4096
                && id.trim() == id
                && !id.chars().any(char::is_control)
        })
    {
        return Err(invalid());
    }
    for (index, (event, kind)) in events
        .iter()
        .zip([
            "run-attempt.updated",
            "run.updated",
            "node.updated",
            "provider-thread.updated",
        ])
        .enumerate()
    {
        let base = &event.event.base;
        if event.event.kind.as_str() != kind
            || &base.thread_id != scope.thread
            || base.provider_instance_id.as_ref() != Some(scope.instance)
            || base.occurred_at.as_str() != now
            || base.raw_event_id.is_some()
            || base.driver.is_some()
            || (index < 3
                && (base.run_id.as_ref() != Some(scope.run)
                    || base.node_id.as_ref() != Some(scope.root_node)))
            || (index == 3 && (base.run_id.is_some() || base.node_id.is_some()))
        {
            return Err(invalid());
        }
    }

    let run_next = &run.event.payload;
    let attempt_next = &attempt.event.payload;
    let node_next = &node.event.payload;
    let provider_next = &provider.event.payload;
    require_fields(
        run_next,
        &[
            ("id", run_id),
            ("threadId", thread),
            ("rootNodeId", root),
            ("providerThreadId", native),
            ("activeAttemptId", attempt_id),
            ("providerInstanceId", instance),
            ("status", terminal.as_str()),
            ("completedAt", now),
        ],
    )?;
    require_fields(
        attempt_next,
        &[
            ("id", attempt_id),
            ("runId", run_id),
            ("rootNodeId", root),
            ("providerThreadId", native),
            ("providerInstanceId", instance),
            ("reason", "initial"),
            ("status", terminal.as_str()),
            ("completedAt", now),
        ],
    )?;
    require_fields(
        node_next,
        &[
            ("id", root),
            ("threadId", thread),
            ("runId", run_id),
            ("rootNodeId", root),
            ("providerThreadId", native),
            ("kind", "root_turn"),
            ("checkpointScopeId", checkpoint),
            ("status", terminal.as_str()),
            ("completedAt", now),
        ],
    )?;
    require_fields(
        provider_next,
        &[
            ("id", native),
            ("appThreadId", thread),
            ("providerInstanceId", instance),
            ("driver", scope.driver),
            ("status", "idle"),
            ("updatedAt", now),
        ],
    )?;
    if attempt_next["attemptOrdinal"].as_i64() != Some(1)
        || node_next.get("parentNodeId") != Some(&Value::Null)
        || node_next.get("runtimeRequestId") != Some(&Value::Null)
        || node_next["countsForRun"].as_bool() != Some(true)
        || run_next.get("contextHandoffId") != Some(&Value::Null)
        || run_next.get("delegatedTaskId").is_some()
        || provider_next.get("forkedFrom") != Some(&Value::Null)
        || !provider_next.get("handoffIds").is_some_and(empty)
        || provider_next
            .get("pendingBackgroundTasks")
            .is_some_and(|tasks| !empty(tasks))
    {
        return Err(invalid());
    }
    // Fresh starts can legitimately leave either backreference null. The
    // actual owned provider-turn row, not a preexisting reverse link, proves
    // the terminal turn. Never add, clear, or replace either backreference.
    let attempt_turn = provider_turn_link(attempt_next, turn)?;
    let node_turn = provider_turn_link(node_next, turn)?;
    require_terminal_provider_turn(tx, scope, time, terminal)?;

    let owner = match provider_next.get("ownerNodeId") {
        Some(Value::Null) => None,
        Some(Value::String(value)) if value == root => Some(root),
        _ => return Err(invalid()),
    };
    let ordinal = integer(run_next, "ordinal")?;
    let first = integer(provider_next, "firstRunOrdinal")?;
    let last = integer(provider_next, "lastRunOrdinal")?;
    if first > last || last != ordinal {
        return Err(invalid());
    }
    let session = field(provider_next, "providerSessionId")?;
    let requested = field(run_next, "requestedAt")?;
    let started = field(node_next, "startedAt")?;

    // Load all projections before any writes so unsupported batches cannot move
    // part of the state. Limit raw JSON output and compare nontransition fields
    // to the event payload across the caller's same SQLite transaction.
    let mut old_run = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE run_id = ?1 AND thread_id = ?2 AND status = 'running'
           AND provider = ?3 AND provider_instance_id = ?3 AND provider_thread_id = ?4
           AND ordinal = ?5 AND requested_at = ?6 AND completed_at IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![
            run_id,
            thread,
            instance,
            native,
            ordinal,
            requested,
            MAX_PAYLOAD
        ],
    )?;
    let mut old_attempt = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts
         WHERE attempt_id = ?1 AND thread_id = ?2 AND run_id = ?3 AND root_node_id = ?4
           AND provider = ?5 AND provider_instance_id = ?5 AND provider_thread_id = ?6
           AND provider_turn_id IS ?7 AND attempt_ordinal = 1 AND status = 'running'
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?8",
        params![
            attempt_id,
            thread,
            run_id,
            root,
            instance,
            native,
            attempt_turn,
            MAX_PAYLOAD
        ],
    )?;
    let mut old_node = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_nodes
         WHERE node_id = ?1 AND thread_id = ?2 AND run_id = ?3 AND root_node_id = ?1
           AND provider_thread_id = ?4 AND provider_turn_id IS ?5 AND kind = 'root_turn'
           AND parent_node_id IS NULL AND runtime_request_id IS NULL
           AND status = 'running' AND completed_at IS NULL AND started_at = ?6
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![
            root,
            thread,
            run_id,
            native,
            node_turn,
            started,
            MAX_PAYLOAD
        ],
    )?;
    let mut old_provider = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id = ?1 AND thread_id = ?2 AND owner_node_id IS ?3
           AND driver = ?4 AND provider = ?5 AND provider_instance_id = ?5
           AND provider_session_id = ?6 AND first_run_ordinal = ?7 AND last_run_ordinal = ?8
           AND status = 'active'
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?9",
        params![
            native,
            thread,
            owner,
            scope.driver,
            instance,
            session,
            first,
            last,
            MAX_PAYLOAD
        ],
    )?;
    let app = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id = ?1 AND active_provider_thread_id = ?2
           AND provider_instance_id = ?3 AND archived_at IS NULL AND deleted_at IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?4",
        params![thread, native, instance, MAX_PAYLOAD],
    )?;
    if require_fields(
        &app,
        &[
            ("id", thread),
            ("activeProviderThreadId", native),
            ("providerInstanceId", instance),
        ],
    )
    .is_err()
        || app.get("archivedAt") != Some(&Value::Null)
        || app.get("deletedAt") != Some(&Value::Null)
        || !not_after(&app, "updatedAt", time)
        || !not_after(&old_provider, "updatedAt", time)
        || !not_after(&old_run, "startedAt", time)
        || !not_after(&old_attempt, "startedAt", time)
        || !not_after(&old_node, "startedAt", time)
        || old_node
            .get("checkpointScopeId")
            .is_none_or(|value| !value.is_null() && value.as_str() != Some(checkpoint))
    {
        return Err(conflict());
    }
    let checkpoint_column: Option<String> = tx.query_row(
        "SELECT checkpoint_scope_id FROM orchestration_v2_projection_nodes WHERE node_id=?1",
        [root],
        |row| row.get(0),
    )?;
    if checkpoint_column
        .as_deref()
        .is_some_and(|id| id != checkpoint)
    {
        return Err(conflict());
    }

    for old in [&mut old_run, &mut old_attempt, &mut old_node] {
        if old["status"] != "running" || old.get("completedAt") != Some(&Value::Null) {
            return Err(conflict());
        }
        old["status"] = json!(terminal.as_str());
        old["completedAt"] = json!(now);
    }
    old_node["checkpointScopeId"] = json!(checkpoint);
    if old_provider["status"] != "active" {
        return Err(conflict());
    }
    old_provider["status"] = json!("idle");
    old_provider["updatedAt"] = json!(now);
    if &old_attempt != attempt_next || &old_node != node_next || &old_provider != provider_next {
        return Err(conflict());
    }
    let old_run = old_run.as_object_mut().ok_or_else(invalid)?;
    let mut run_record = run_next.as_object().ok_or_else(invalid)?.clone();
    for name in PROTECTED {
        if let Some(before) = old_run.remove(name)
            && (name == "output" || !run_record.contains_key(name))
        {
            run_record.insert(name.to_owned(), before);
        }
    }
    let mut unprotected = run_record
        .iter()
        .filter(|(name, _)| !PROTECTED.contains(&name.as_str()));
    if old_run.len() != unprotected.clone().count()
        || !unprotected.all(|(name, value)| old_run.get(name) == Some(value))
    {
        return Err(conflict());
    }

    let projected_run = encode(&Value::Object(run_record))?;
    let projected_attempt = encode(attempt_next)?;
    let projected_node = encode(node_next)?;
    let projected_provider = encode(provider_next)?;
    update_one(
        tx,
        "UPDATE orchestration_v2_projection_run_attempts SET status=?1, payload_json=?2 WHERE attempt_id=?3",
        params![terminal.as_str(), projected_attempt, attempt_id],
    )?;
    update_one(
        tx,
        "UPDATE orchestration_v2_projection_runs SET status=?1, completed_at=?2, payload_json=?3 WHERE run_id=?4",
        params![terminal.as_str(), now, projected_run, run_id],
    )?;
    // ProjectionStore's node upsert does not overwrite checkpoint_scope_id;
    // the ordinary completion only changes that value in the full JSON.
    update_one(
        tx,
        "UPDATE orchestration_v2_projection_nodes SET status=?1, completed_at=?2, payload_json=?3 WHERE node_id=?4",
        params![terminal.as_str(), now, projected_node, root],
    )?;
    update_one(
        tx,
        "UPDATE orchestration_v2_projection_provider_threads SET status='idle', updated_at=?1, payload_json=?2 WHERE provider_thread_id=?3",
        params![now, projected_provider, native],
    )?;
    update_one(tx,
        "UPDATE orchestration_v2_projection_threads
         SET updated_at=?1, payload_json=json_set(payload_json, '$.updatedAt', ?1) WHERE thread_id=?2",
        params![now, thread],
    )?;
    Ok(())
}

fn provider_turn_link<'a>(value: &Value, bound_turn: &'a str) -> Stored<Option<&'a str>> {
    match value.get("providerTurnId") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if id == bound_turn => Ok(Some(bound_turn)),
        _ => Err(invalid()),
    }
}

fn require_terminal_provider_turn(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    settled_at: jiff::Timestamp,
    terminal: RootTerminalStatus,
) -> Stored<()> {
    let turn = scope.provider_turn.as_str();
    let provider_thread = scope.provider_thread.as_str();
    let node = scope.root_node.as_str();
    let attempt = scope.attempt.as_str();
    let row = tx
        .query_row(
            "SELECT started_at,completed_at,ordinal,payload_json
         FROM orchestration_v2_projection_provider_turns
         WHERE provider_turn_id=?1 AND thread_id=?2 AND provider_thread_id=?3
           AND node_id=?4 AND run_attempt_id=?5 AND status=?6
           AND started_at IS NOT NULL AND completed_at IS NOT NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
            params![
                turn,
                scope.thread.as_str(),
                provider_thread,
                node,
                attempt,
                terminal.as_str(),
                MAX_PAYLOAD
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(conflict)?;
    let (start_at, end_at, ordinal, payload) = row;
    let value: Value = serde_json::from_str(&payload).map_err(|_| conflict())?;
    let started = start_at
        .parse::<jiff::Timestamp>()
        .map_err(|_| conflict())?;
    let stopped = end_at.parse::<jiff::Timestamp>().map_err(|_| conflict())?;
    if require_fields(
        &value,
        &[
            ("id", turn),
            ("providerThreadId", provider_thread),
            ("nodeId", node),
            ("runAttemptId", attempt),
            ("status", terminal.as_str()),
        ],
    )
    .is_err()
        || value.get("promptDropped").is_some()
        || !(1..=9_007_199_254_740_991).contains(&ordinal)
        || value["ordinal"].as_i64() != Some(ordinal)
        || ![("startedAt", started), ("completedAt", stopped)]
            .into_iter()
            .all(|(key, expected)| {
                value[key]
                    .as_str()
                    .and_then(|text| text.parse::<jiff::Timestamp>().ok())
                    == Some(expected)
            })
        || started > stopped
        || stopped > settled_at
    {
        return Err(conflict());
    }
    Ok(())
}

fn load(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<Value> {
    let raw = tx
        .query_row(sql, args, |row| row.get::<_, String>(0))
        .optional()?;
    let raw = raw.ok_or_else(conflict)?;
    let value: Value = serde_json::from_str(&raw).map_err(|_| conflict())?;
    if !value.is_object() {
        return Err(conflict());
    }
    Ok(value)
}

fn update_one(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<()> {
    if tx.execute(sql, args)? != 1 {
        return Err(conflict());
    }
    Ok(())
}

fn field<'a>(value: &'a Value, key: &str) -> Stored<&'a str> {
    value.get(key).and_then(Value::as_str).ok_or_else(invalid)
}

fn integer(value: &Value, key: &str) -> Stored<i64> {
    value
        .get(key)
        .and_then(Value::as_i64)
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or_else(invalid)
}

fn require_fields(value: &Value, expected: &[(&str, &str)]) -> Stored<()> {
    if expected
        .iter()
        .all(|(key, want)| value.get(key).and_then(Value::as_str) == Some(*want))
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn not_after(value: &Value, key: &str, at: jiff::Timestamp) -> bool {
    field(value, key).is_ok_and(|value| {
        value
            .parse::<jiff::Timestamp>()
            .is_ok_and(|value| value <= at)
    })
}

fn empty(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn encode(value: &Value) -> Stored<String> {
    let encoded = serde_json::to_string(value).map_err(|_| invalid())?;
    if encoded.len() > MAX_PAYLOAD as usize {
        return Err(invalid());
    }
    Ok(encoded)
}

fn invalid() -> StoreError {
    StoreError("unsupported root completion projection batch".into())
}

fn conflict() -> StoreError {
    StoreError("root completion projection conflict".into())
}
