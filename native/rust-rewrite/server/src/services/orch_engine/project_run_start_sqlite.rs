//! Existing-row projection for the exact ordinary first-root start batch.
//!
//! Matches ProviderTurnStartService's five events, before adapter delivery.
//! A ready session must already be identical. Other records receive only the
//! pinned lifecycle changes, and no provider-turn row is created. Call inside
//! the same write transaction as the existing startup fence and event append.
use rusqlite::{OptionalExtension, Params, Transaction, params};
use serde_json::{Value, json};

use crate::services::orch_engine::{
    event::StoredEvent, run_fence_sqlite::require_current_starting_attempt,
    run_start_sqlite::RunStartTarget,
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX: i64 = 256 * 1024;
const PROTECTED: [&str; 4] = [
    "delegatedCompletion",
    "restartCancelledBackgroundWork",
    "explicitQueue",
    "output",
];

pub fn project_started_root_run(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
    rows: &[StoredEvent],
) -> Stored<()> {
    let [session, provider, run, attempt, node] = rows else {
        return Err(invalid());
    };
    let thread = target.thread.as_str();
    let run_id = target.run.as_str();
    let attempt_id = target.attempt.as_str();
    let root = target.root_node.as_str();
    let native = target.provider_thread.as_str();
    let session_id = target.provider_session.as_str();
    let instance = target.instance.as_str();
    let driver = target.driver;
    let now = run.event.base.occurred_at.as_str();
    let now_at = date(now)?;
    if [
        thread, run_id, attempt_id, root, native, session_id, instance, driver,
    ]
    .into_iter()
    .any(|id| !entity(id))
        || rows
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
    {
        return Err(invalid());
    }
    for (i, (row, tag)) in rows
        .iter()
        .zip([
            "provider-session.updated",
            "provider-thread.updated",
            "run.updated",
            "run-attempt.updated",
            "node.updated",
        ])
        .enumerate()
    {
        let base = &row.event.base;
        if row.event.kind.as_str() != tag
            || &base.thread_id != target.thread
            || base.provider_instance_id.as_ref() != Some(target.instance)
            || base.occurred_at.as_str() != now
            || base.raw_event_id.is_some()
            || !(1..=9_007_199_254_740_991).contains(&row.sequence)
            || (i < 2
                && (base.run_id.is_some()
                    || base.node_id.is_some()
                    || base.driver.as_deref() != Some(driver)))
            || (i >= 2
                && (base.run_id.as_ref() != Some(target.run)
                    || base.node_id.as_ref() != Some(target.root_node)
                    || base.driver.is_some()))
        {
            return Err(invalid());
        }
    }
    let session = &session.event.payload;
    let provider = &provider.event.payload;
    let run = &run.event.payload;
    let attempt = &attempt.event.payload;
    let node = &node.event.payload;
    fields(
        session,
        &[
            ("id", session_id),
            ("driver", driver),
            ("providerInstanceId", instance),
            ("status", "ready"),
        ],
    )?;
    fields(
        provider,
        &[
            ("id", native),
            ("appThreadId", thread),
            ("driver", driver),
            ("providerInstanceId", instance),
            ("providerSessionId", session_id),
            ("status", "active"),
            ("updatedAt", now),
        ],
    )?;
    fields(
        run,
        &[
            ("id", run_id),
            ("threadId", thread),
            ("rootNodeId", root),
            ("activeAttemptId", attempt_id),
            ("providerThreadId", native),
            ("providerInstanceId", instance),
            ("status", "running"),
        ],
    )?;
    fields(
        attempt,
        &[
            ("id", attempt_id),
            ("runId", run_id),
            ("rootNodeId", root),
            ("providerThreadId", native),
            ("providerInstanceId", instance),
            ("status", "running"),
            ("reason", "initial"),
            ("startedAt", now),
        ],
    )?;
    fields(
        node,
        &[
            ("id", root),
            ("threadId", thread),
            ("runId", run_id),
            ("rootNodeId", root),
            ("providerThreadId", native),
            ("kind", "root_turn"),
            ("status", "running"),
            ("startedAt", now),
        ],
    )?;
    let owner = match provider.get("ownerNodeId") {
        Some(Value::Null) => None,
        Some(Value::String(owner)) if owner == root => Some(root),
        _ => return Err(invalid()),
    };
    let native_ref = &provider["nativeThreadRef"];
    let native_id = field(native_ref, "nativeId")?;
    let checkpoint_id = field(node, "checkpointScopeId")?;
    if !entity(native_id)
        || !entity(checkpoint_id)
        || native_ref.as_object().is_none_or(|map| map.len() != 3)
        || native_ref["driver"] != driver
        || native_ref["strength"] != "strong"
        || attempt["nativeThreadId"] != native_id
        || !null(attempt, "providerTurnId")
        || ![
            "parentNodeId",
            "providerTurnId",
            "nativeItemRef",
            "runtimeRequestId",
            "completedAt",
        ]
        .into_iter()
        .all(|k| null(node, k))
        || node["countsForRun"] != true
        || ![
            provider["firstRunOrdinal"].as_i64(),
            provider["lastRunOrdinal"].as_i64(),
            run["ordinal"].as_i64(),
            attempt["attemptOrdinal"].as_i64(),
        ]
        .into_iter()
        .all(|n| n == Some(1))
        || !["contextUsage", "forkedFrom", "nativeConversationHeadRef"]
            .into_iter()
            .all(|k| null(provider, k))
        || !provider.get("handoffIds").is_some_and(empty)
        || provider
            .get("pendingBackgroundTasks")
            .is_some_and(|v| !empty(v))
        || !["completedAt", "checkpointId", "contextHandoffId"]
            .into_iter()
            .all(|k| null(run, k))
        || !null(attempt, "completedAt")
        || !null(session, "lastError")
        || session["capabilities"].as_object().is_none()
    {
        return Err(invalid());
    }

    require_current_starting_attempt(tx, target.thread, target.run, target.attempt)?;
    let has_turn: bool = tx.query_row(
        "SELECT EXISTS(
         SELECT 1 FROM orchestration_v2_projection_provider_turns
         WHERE thread_id=?1 OR provider_thread_id=?2 OR node_id=?3 OR run_attempt_id=?4
       )",
        params![thread, native, root, attempt_id],
        |row| row.get(0),
    )?;
    if has_turn {
        return Err(conflict());
    }
    let session_at = field(session, "updatedAt")?;
    let session_old = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_provider_sessions
         WHERE provider_session_id=?1 AND thread_id=?2 AND provider=?3 AND provider_instance_id=?3
           AND driver=?4 AND status='ready' AND updated_at=?5
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![session_id, thread, instance, driver, session_at, MAX],
    )?;
    if &session_old != session || date(session_at)? > now_at {
        return Err(conflict());
    }
    let app=load(tx,"SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND provider_instance_id=?2 AND archived_at IS NULL AND deleted_at IS NULL
           AND (active_provider_thread_id IS NULL OR active_provider_thread_id=?3)
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?4",
        params![thread,instance,native,MAX])?;
    fields(&app, &[("id", thread), ("providerInstanceId", instance)])?;
    let (active, app_at, runtime, interaction): (Option<String>, String, String, String) = tx
        .query_row(
            "SELECT active_provider_thread_id,updated_at,runtime_mode,interaction_mode
         FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    if app.get("activeProviderThreadId") != Some(&json!(active))
        || app["runtimeMode"] != runtime
        || app["interactionMode"] != interaction
        || !null(&app, "archivedAt")
        || !null(&app, "deletedAt")
        || app["updatedAt"] != app_at
        || date(&app_at)? > now_at
        || attempt["startedModes"] != json!({"runtimeMode":runtime,"interactionMode":interaction})
    {
        return Err(conflict());
    }

    let provider_old = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id=?1 AND thread_id=?2 AND owner_node_id IS ?3
           AND (provider_session_id IS NULL OR provider_session_id=?4)
           AND provider=?5 AND provider_instance_id=?5 AND driver=?6 AND status='not_loaded'
           AND ((first_run_ordinal IS NULL AND last_run_ordinal IS NULL)
                OR (first_run_ordinal=1 AND last_run_ordinal=1))
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![native, thread, owner, session_id, instance, driver, MAX],
    )?;
    fields(
        &provider_old,
        &[
            ("id", native),
            ("appThreadId", thread),
            ("driver", driver),
            ("providerInstanceId", instance),
            ("status", "not_loaded"),
        ],
    )?;
    type ReservationColumns = (Option<String>, String, Option<i64>, Option<i64>);
    let (old_session, provider_at, first, last): ReservationColumns = tx.query_row(
        "SELECT provider_session_id,updated_at,first_run_ordinal,last_run_ordinal
         FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
        [native],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    if provider_old.get("providerSessionId") != Some(&json!(old_session))
        || provider_old.get("firstRunOrdinal") != Some(&json!(first))
        || provider_old.get("lastRunOrdinal") != Some(&json!(last))
        || provider_old["updatedAt"] != provider_at
        || date(&provider_at)? > now_at
        || !["nativeThreadRef", "nativeConversationHeadRef", "forkedFrom"]
            .into_iter()
            .all(|k| null(&provider_old, k))
        || provider_old
            .get("contextUsage")
            .is_some_and(|v| !v.is_null())
        || provider_old
            .get("pendingBackgroundTasks")
            .is_some_and(|v| !empty(v))
    {
        return Err(conflict());
    }
    let mut provider_expected = provider_old;
    for key in [
        "nativeThreadRef",
        "providerSessionId",
        "firstRunOrdinal",
        "lastRunOrdinal",
        "status",
        "updatedAt",
        "contextUsage",
    ] {
        provider_expected[key] = provider[key].clone();
    }
    if &provider_expected != provider {
        return Err(conflict());
    }

    let requested = field(run, "requestedAt")?;
    let mut run_old = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE run_id=?1 AND thread_id=?2 AND provider=?3 AND provider_instance_id=?3
           AND provider_thread_id=?4 AND ordinal=1 AND status='starting'
           AND requested_at=?5 AND completed_at IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![run_id, thread, instance, native, requested, MAX],
    )?;
    if run_old.get("startedAt").is_none() || date(requested)? > now_at {
        return Err(conflict());
    }
    run_old["status"] = json!("running");
    if null(&run_old, "startedAt") {
        run_old["startedAt"] = json!(now);
    }
    if date(field(&run_old, "startedAt")?)? > now_at {
        return Err(conflict());
    }
    let run_json = preserve_run(run_old, run)?;
    let mut attempt_old = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts
         WHERE attempt_id=?1 AND thread_id=?2 AND run_id=?3 AND root_node_id=?4
           AND provider=?5 AND provider_instance_id=?5 AND provider_thread_id=?6
           AND provider_turn_id IS NULL AND attempt_ordinal=1 AND status='pending'
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![attempt_id, thread, run_id, root, instance, native, MAX],
    )?;
    if attempt_old["status"] != "pending"
        || !null(&attempt_old, "startedAt")
        || attempt_old.get("nativeThreadId").is_some()
        || attempt_old.get("startedModes").is_some()
    {
        return Err(conflict());
    }
    for key in ["status", "startedAt", "nativeThreadId", "startedModes"] {
        attempt_old[key] = attempt[key].clone();
    }
    if &attempt_old != attempt {
        return Err(conflict());
    }
    let mut node_old = load(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_nodes
         WHERE node_id=?1 AND thread_id=?2 AND run_id=?3 AND root_node_id=?1 AND kind='root_turn'
           AND provider_thread_id=?4 AND provider_turn_id IS NULL
           AND status='pending' AND started_at IS NULL AND completed_at IS NULL
           AND parent_node_id IS NULL AND runtime_request_id IS NULL
           AND (checkpoint_scope_id IS NULL OR checkpoint_scope_id=?5)
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![root, thread, run_id, native, checkpoint_id, MAX],
    )?;
    if node_old["status"] != "pending" || !null(&node_old, "startedAt") {
        return Err(conflict());
    }
    node_old["status"] = json!("running");
    node_old["startedAt"] = json!(now);
    if &node_old != node {
        return Err(conflict());
    }

    execute(tx,"UPDATE orchestration_v2_projection_provider_threads
               SET provider_session_id=?1,status='active',first_run_ordinal=1,last_run_ordinal=1,
                   updated_at=?2,payload_json=?3 WHERE provider_thread_id=?4 AND status='not_loaded'",
        params![session_id, now, encode(provider)?, native])?;
    execute(
        tx,
        "UPDATE orchestration_v2_projection_runs SET status='running',payload_json=?1
                WHERE run_id=?2 AND status='starting'",
        params![run_json, run_id],
    )?;
    execute(
        tx,
        "UPDATE orchestration_v2_projection_run_attempts SET status='running',payload_json=?1
                WHERE attempt_id=?2 AND status='pending'",
        params![encode(attempt)?, attempt_id],
    )?;
    execute(tx,"UPDATE orchestration_v2_projection_nodes
               SET status='running',started_at=?1,payload_json=?2 WHERE node_id=?3 AND status='pending'",
        params![now,encode(node)?,root])?;
    execute(
        tx,
        "UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=?1,updated_at=?2,
                  payload_json=json_set(payload_json,'$.activeProviderThreadId',?1,'$.updatedAt',?2)
                WHERE thread_id=?3 AND archived_at IS NULL AND deleted_at IS NULL",
        params![native, now, thread],
    )
}

fn preserve_run(mut old: Value, next: &Value) -> Stored<String> {
    let old = old.as_object_mut().ok_or_else(conflict)?;
    let mut next = next.as_object().ok_or_else(invalid)?.clone();
    for name in PROTECTED {
        if let Some(before) = old.remove(name)
            && (name == "output" || !next.contains_key(name))
        {
            next.insert(name.into(), before);
        }
    }
    let mut unprotected = next
        .iter()
        .filter(|(name, _)| !PROTECTED.contains(&name.as_str()));
    if old.len() != unprotected.clone().count()
        || !unprotected.all(|(name, val)| old.get(name) == Some(val))
    {
        return Err(conflict());
    }
    encode(&Value::Object(next))
}

fn load(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<Value> {
    let raw: String = tx
        .query_row(sql, args, |row| row.get(0))
        .optional()?
        .ok_or_else(conflict)?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| conflict())?;
    if parsed.is_object() {
        Ok(parsed)
    } else {
        Err(conflict())
    }
}

fn execute(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<()> {
    if tx.execute(sql, args)? == 1 {
        Ok(())
    } else {
        Err(conflict())
    }
}

fn encode(value: &Value) -> Stored<String> {
    let raw = serde_json::to_string(value).map_err(|_| invalid())?;
    if raw.len() <= MAX as usize {
        Ok(raw)
    } else {
        Err(invalid())
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Stored<&'a str> {
    value.get(key).and_then(Value::as_str).ok_or_else(invalid)
}

fn fields(value: &Value, expected: &[(&str, &str)]) -> Stored<()> {
    if expected
        .iter()
        .all(|(key, want)| field(value, key).ok() == Some(*want))
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn null(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Null)
}
fn empty(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}
fn date(raw: &str) -> Stored<jiff::Timestamp> {
    if !raw.ends_with('Z') {
        return Err(invalid());
    }
    raw.parse().map_err(|_| invalid())
}
fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
fn invalid() -> StoreError {
    StoreError("unsupported ordinary root start projection".into())
}
fn conflict() -> StoreError {
    StoreError("ordinary root start projection conflict".into())
}
