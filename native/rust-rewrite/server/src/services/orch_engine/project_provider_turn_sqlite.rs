//! UPDATE-only projection for normalized completed and interrupted root provider turns.
//!
//! The pinned upsert keeps recorded tokenUsage if the event omits it. This
//! slice preserves every other existing nontransition field and refuses
//! changes to identity/configuration instead of upserting a missing row.
//! Call within the same transaction as the event append and roll back on
//! any refusal. No runtime or checkpoint operation occurs here.

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::services::orch_engine::{
    event::StoredEvent, ids::RunAttemptId, ingest::TextBinding,
    run_fence_sqlite::require_current_running_attempt,
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_JSON_BYTES: i64 = 128 * 1024;

#[derive(Clone, Copy)]
enum TerminalStatus {
    Completed,
    Interrupted,
}

impl TerminalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
        }
    }
}

pub fn project_completed_provider_turn(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[StoredEvent],
) -> Stored<()> {
    project_terminal_provider_turn(tx, binding, attempt, events, TerminalStatus::Completed)
}

/// Project only a provider fact, not a command-attributed Stop request.
/// The active run itself remains running until separate terminal settlement.
pub fn project_interrupted_provider_turn(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[StoredEvent],
) -> Stored<()> {
    project_terminal_provider_turn(tx, binding, attempt, events, TerminalStatus::Interrupted)
        .map_err(|err| match err.0.as_str() {
            "unsupported completed provider turn projection" => {
                StoreError("unsupported interrupted provider turn projection".into())
            }
            "completed provider turn projection conflict" => {
                StoreError("interrupted provider turn projection conflict".into())
            }
            _ => err,
        })
}

fn project_terminal_provider_turn(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[StoredEvent],
    terminal: TerminalStatus,
) -> Stored<()> {
    let [record] = events else {
        return Err(unsupported());
    };
    let provider_thread = binding.provider_thread.ok_or_else(unsupported)?.as_str();
    let turn = binding.provider_turn.ok_or_else(unsupported)?.as_str();
    let thread = binding.thread.as_str();
    let run = binding.run.as_str();
    let node = binding.node.as_str();
    let instance = binding.instance.as_str();
    let attempt_id = attempt.as_str();
    if ![
        provider_thread,
        turn,
        thread,
        run,
        node,
        instance,
        attempt_id,
        binding.driver,
    ]
    .into_iter()
    .all(entity)
    {
        return Err(unsupported());
    }
    let event = &record.event;
    let base = &event.base;
    if event.kind.as_str() != "provider-turn.updated"
        || (matches!(terminal, TerminalStatus::Interrupted) && record.command_id.is_some())
        || &base.thread_id != binding.thread
        || base.run_id.as_ref() != Some(binding.run)
        || base.node_id.as_ref() != Some(binding.node)
        || base.driver.as_deref() != Some(binding.driver)
        || base.provider_instance_id.as_ref() != Some(binding.instance)
        || !(1..=9_007_199_254_740_991).contains(&record.sequence)
    {
        return Err(unsupported());
    }
    let next = turn_fields(&event.payload, binding.driver)?;
    if !has_fields(
        next,
        &[
            ("id", turn),
            ("providerThreadId", provider_thread),
            ("nodeId", node),
            ("runAttemptId", attempt_id),
            ("status", terminal.as_str()),
        ],
    ) {
        return Err(unsupported());
    }
    let ordinal = next
        .get("ordinal")
        .and_then(Value::as_i64)
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or_else(unsupported)?;
    let occurred = date(base.occurred_at.as_str())?;
    let start = date(str_field(next, "startedAt").ok_or_else(unsupported)?)?;
    let completed = date(str_field(next, "completedAt").ok_or_else(unsupported)?)?;
    if start > completed || completed > occurred {
        return Err(unsupported());
    }

    require_current_running_attempt(tx, binding.thread, binding.run, attempt)?;
    let app = current_app_activity(tx, binding, attempt)?;
    if occurred < app {
        return Err(conflict());
    }
    let pending: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests
         WHERE provider_turn_id=?1 AND status='pending')",
        [turn],
        |row| row.get(0),
    )?;
    if pending {
        return Err(conflict());
    }
    let started_at = canonical(start);
    let completed_at = canonical(completed);
    let raw: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns
         WHERE provider_turn_id=?1 AND thread_id=?2 AND provider_thread_id=?3
           AND node_id=?4 AND run_attempt_id=?5 AND ordinal=?6 AND status='running'
           AND completed_at IS NULL AND started_at=?7
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?8",
            params![
                turn,
                thread,
                provider_thread,
                node,
                attempt_id,
                ordinal,
                started_at,
                MAX_JSON_BYTES
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(conflict)?;
    let old: Value = serde_json::from_str(&raw).map_err(|_| conflict())?;
    let mut old = turn_fields(&old, binding.driver)
        .map_err(|_| conflict())?
        .clone();
    if str_field(&old, "status") != Some("running") || old.get("completedAt") != Some(&Value::Null)
    {
        return Err(conflict());
    }
    let mut projected = next.clone();
    if !projected.contains_key("tokenUsage")
        && let Some(recorded) = old.get("tokenUsage")
    {
        projected.insert("tokenUsage".into(), recorded.clone());
    }
    old.insert("status".into(), Value::from(terminal.as_str()));
    old.insert("completedAt".into(), Value::from(completed_at.as_str()));
    // Effect's DateTime JSON uses canonical UTC milliseconds.
    let old_started =
        date(str_field(&old, "startedAt").ok_or_else(conflict)?).map_err(|_| conflict())?;
    if old_started != start {
        return Err(conflict());
    }
    old.insert("startedAt".into(), Value::from(started_at.as_str()));
    projected.insert("startedAt".into(), Value::from(started_at.as_str()));
    projected.insert("completedAt".into(), Value::from(completed_at.as_str()));
    if old != projected {
        return Err(conflict());
    }
    let projected = serde_json::to_string(&projected).map_err(|_| unsupported())?;
    if projected.len() > MAX_JSON_BYTES as usize {
        return Err(unsupported());
    }
    if tx.execute(
        "UPDATE orchestration_v2_projection_provider_turns
         SET status=?1,completed_at=?2,payload_json=?3
         WHERE provider_turn_id=?4 AND thread_id=?5 AND status='running'",
        params![terminal.as_str(), completed_at, projected, turn, thread],
    )? != 1
    {
        return Err(conflict());
    }
    if tx.execute(
        "UPDATE orchestration_v2_projection_threads
         SET updated_at=?1,payload_json=json_set(payload_json,'$.updatedAt',?1)
         WHERE thread_id=?2 AND active_provider_thread_id=?3
           AND archived_at IS NULL AND deleted_at IS NULL",
        params![canonical(occurred), thread, provider_thread],
    )? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

fn current_app_activity(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
) -> Stored<jiff::Timestamp> {
    let (activity, node_link, node_payload, attempt_link, attempt_payload) = tx.query_row(
        "SELECT threads.updated_at,nodes.provider_turn_id,nodes.payload_json,
                attempts.provider_turn_id,attempts.payload_json
         FROM orchestration_v2_projection_threads AS threads
         JOIN orchestration_v2_projection_runs AS runs ON runs.thread_id=threads.thread_id
         JOIN orchestration_v2_projection_nodes AS nodes
           ON nodes.thread_id=threads.thread_id AND nodes.run_id=runs.run_id
         JOIN orchestration_v2_projection_run_attempts AS attempts
           ON attempts.thread_id=threads.thread_id AND attempts.run_id=runs.run_id
         JOIN orchestration_v2_projection_provider_threads AS native
           ON native.thread_id=threads.thread_id AND native.provider_thread_id=threads.active_provider_thread_id
         WHERE threads.thread_id=?1 AND runs.run_id=?2 AND nodes.node_id=?3
           AND attempts.attempt_id=?4 AND threads.active_provider_thread_id=?5
           AND threads.archived_at IS NULL AND threads.deleted_at IS NULL
           AND threads.provider_instance_id=?7 AND runs.provider_instance_id=?7
           AND runs.provider_thread_id=?5 AND nodes.provider_thread_id=?5
           AND nodes.kind='root_turn' AND nodes.root_node_id=?3 AND nodes.parent_node_id IS NULL
           AND nodes.status='running' AND nodes.completed_at IS NULL
           AND (nodes.provider_turn_id IS NULL OR nodes.provider_turn_id=?6)
           AND typeof(nodes.payload_json)='text' AND octet_length(nodes.payload_json)<=?9
           AND attempts.root_node_id=?3 AND attempts.provider_instance_id=?7
           AND attempts.provider_thread_id=?5
           AND (attempts.provider_turn_id IS NULL OR attempts.provider_turn_id=?6)
           AND typeof(attempts.payload_json)='text' AND octet_length(attempts.payload_json)<=?9
           AND attempts.status='running' AND attempts.attempt_ordinal=1
           AND (native.owner_node_id IS NULL OR native.owner_node_id=?3)
           AND native.provider_instance_id=?7 AND native.driver=?8 AND native.status='active'
           AND CASE WHEN typeof(threads.payload_json)='text' AND octet_length(threads.payload_json)<=?9
                        AND json_valid(threads.payload_json) THEN
                   json_extract(threads.payload_json,'$.id')=?1
                   AND json_extract(threads.payload_json,'$.providerInstanceId')=?7
                   AND json_extract(threads.payload_json,'$.activeProviderThreadId')=?5
                   AND json_extract(threads.payload_json,'$.updatedAt')=threads.updated_at
                   AND json_type(threads.payload_json,'$.archivedAt')='null'
                   AND json_type(threads.payload_json,'$.deletedAt')='null'
                   AND (json_type(threads.payload_json,'$.lineage') IS NULL
                        OR json_type(threads.payload_json,'$.lineage')='null'
                        OR (json_type(threads.payload_json,'$.lineage.parentThreadId')='null'
                            AND json_type(threads.payload_json,'$.lineage.relationshipToParent')='null'))
               ELSE 0 END",
        params![
            binding.thread.as_str(),binding.run.as_str(),binding.node.as_str(),attempt.as_str(),
            binding.provider_thread.map(|id|id.as_str()),binding.provider_turn.map(|id|id.as_str()),
            binding.instance.as_str(),binding.driver,MAX_JSON_BYTES
        ],
        |row| Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, String>(4)?,
        )),
    ).optional()?.ok_or_else(conflict)?;
    // The initial provider-turn fact does not backfill either record. Null
    // is a legitimate ordinary ACP state; the separate turn row still has
    // to match the thread, root node and run attempt exactly.
    check_turn_backref(&node_payload, node_link.as_deref())?;
    check_turn_backref(&attempt_payload, attempt_link.as_deref())?;
    date(&activity).map_err(|_| conflict())
}

fn check_turn_backref(payload: &str, indexed: Option<&str>) -> Stored<()> {
    #[derive(Deserialize)]
    struct Backref {
        // Required even when null; a duplicate key is also rejected.
        #[serde(rename = "providerTurnId")]
        link: Value,
    }
    let Backref { link } = serde_json::from_str(payload).map_err(|_| conflict())?;
    match (indexed, &link) {
        (None, Value::Null) => Ok(()),
        (Some(expected), Value::String(actual)) if expected == actual => Ok(()),
        _ => Err(conflict()),
    }
}

fn turn_fields<'a>(value: &'a Value, driver: &str) -> Stored<&'a Map<String, Value>> {
    let obj = value.as_object().ok_or_else(unsupported)?;
    const ALLOWED: &[&str] = &[
        "id",
        "providerThreadId",
        "nodeId",
        "runAttemptId",
        "ordinal",
        "status",
        "startedAt",
        "completedAt",
        "nativeTurnRef",
        "nativeThreadRef",
        "tokenUsage",
        "turnTokenUsage",
        "model",
    ];
    if !obj.keys().all(|key| ALLOWED.contains(&key.as_str()))
        || obj
            .get("nativeTurnRef")
            .is_none_or(|v| !v.is_null() && !valid_ref(v, driver))
        || obj
            .get("nativeThreadRef")
            .is_some_and(|v| !valid_ref(v, driver))
        || ["tokenUsage", "turnTokenUsage"]
            .into_iter()
            .any(|key| obj.get(key).is_some_and(|v| !v.is_object()))
        || obj
            .get("model")
            .is_some_and(|v| !v.as_str().is_some_and(entity))
    {
        return Err(unsupported());
    }
    Ok(obj)
}

fn valid_ref(value: &Value, driver: &str) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    has_fields(obj, &[("driver", driver)])
        && matches!(str_field(obj, "strength"), Some("strong" | "weak" | "none"))
        && obj
            .get("nativeId")
            .is_some_and(|v| v.is_null() || v.as_str().is_some_and(entity))
        && obj
            .get("fingerprint")
            .is_none_or(|v| v.as_str().is_some_and(entity))
        && obj
            .get("ordinal")
            .is_none_or(|v| v.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991))
        && obj.keys().all(|key| {
            matches!(
                key.as_str(),
                "driver" | "nativeId" | "strength" | "fingerprint" | "ordinal"
            )
        })
}

fn str_field<'a>(obj: &'a Map<String, Value>, field: &str) -> Option<&'a str> {
    obj.get(field).and_then(Value::as_str)
}

fn has_fields(obj: &Map<String, Value>, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, value)| str_field(obj, key) == Some(*value))
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn date(value: &str) -> Stored<jiff::Timestamp> {
    let time = value
        .parse::<jiff::Timestamp>()
        .map_err(|_| unsupported())?;
    if !value.ends_with('Z') || canonical(time).parse::<jiff::Timestamp>().ok() != Some(time) {
        return Err(unsupported());
    }
    Ok(time)
}

fn canonical(time: jiff::Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn unsupported() -> StoreError {
    StoreError("unsupported completed provider turn projection".into())
}

fn conflict() -> StoreError {
    StoreError("completed provider turn projection conflict".into())
}
