//! Read-only pre-delivery covenant for the fresh ordinary-root fixture.
//!
//! ProviderTurnStartService checks that the same attempt is still running
//! immediately before calling startTurn. This narrower fixture also verifies
//! the exact projected root/provider/session binding and that a provider
//! turn has not yet been recorded. It neither resolves a live session nor
//! claims an effect or fences a caller that later leaves this transaction.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{
    run_fence_sqlite::require_current_running_attempt, run_start_sqlite::RunStartTarget,
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_ROW_BYTES: i64 = 128 * 1024;

pub fn require_ordinary_start_delivery(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
) -> Stored<()> {
    let thread = target.thread.as_str();
    let run = target.run.as_str();
    let attempt = target.attempt.as_str();
    let node = target.root_node.as_str();
    let provider_thread = target.provider_thread.as_str();
    let session = target.provider_session.as_str();
    let instance = target.instance.as_str();
    let driver = target.driver;
    if ![
        thread,
        run,
        attempt,
        node,
        provider_thread,
        session,
        instance,
        driver,
    ]
    .into_iter()
    .all(entity)
    {
        return Err(conflict());
    }
    require_current_running_attempt(tx, target.thread, target.run, target.attempt)?;

    // Keys and denormalized bindings must match, as must the corresponding
    // payload fields below. A valid-looking payload cannot repair a foreign
    // index row, or vice versa. Keep materialized JSON output bounded.
    let owned: Option<[String; 6]> = tx.query_row(
        "SELECT app.payload_json,runs.payload_json,attempts.payload_json,
                nodes.payload_json,native.payload_json,sessions.payload_json
         FROM orchestration_v2_projection_threads AS app
         JOIN orchestration_v2_projection_runs AS runs ON runs.thread_id=app.thread_id
         JOIN orchestration_v2_projection_run_attempts AS attempts
           ON attempts.thread_id=app.thread_id AND attempts.run_id=runs.run_id
         JOIN orchestration_v2_projection_nodes AS nodes
           ON nodes.thread_id=app.thread_id AND nodes.run_id=runs.run_id
         JOIN orchestration_v2_projection_provider_threads AS native
           ON native.thread_id=app.thread_id AND native.provider_thread_id=app.active_provider_thread_id
         JOIN orchestration_v2_projection_provider_sessions AS sessions
           ON sessions.thread_id=app.thread_id AND sessions.provider_session_id=native.provider_session_id
         WHERE app.thread_id=?1 AND runs.run_id=?2 AND attempts.attempt_id=?3 AND nodes.node_id=?4
           AND native.provider_thread_id=?5 AND sessions.provider_session_id=?6
           AND app.provider_instance_id=?7 AND app.archived_at IS NULL AND app.deleted_at IS NULL
           AND runs.provider_instance_id=?7 AND runs.provider_thread_id=?5 AND runs.ordinal=1
           AND runs.status='running' AND runs.completed_at IS NULL
           AND attempts.provider_instance_id=?7 AND attempts.status='running' AND attempts.attempt_ordinal=1
           AND attempts.root_node_id=?4 AND attempts.provider_thread_id=?5 AND attempts.provider_turn_id IS NULL
           AND nodes.root_node_id=?4 AND nodes.kind='root_turn' AND nodes.status='running'
           AND nodes.parent_node_id IS NULL AND nodes.runtime_request_id IS NULL AND nodes.completed_at IS NULL
           AND nodes.started_at IS NOT NULL AND nodes.provider_thread_id=?5 AND nodes.provider_turn_id IS NULL
           AND native.driver=?8 AND native.provider_instance_id=?7 AND native.status='active'
           AND (native.owner_node_id IS NULL OR native.owner_node_id=?4)
           AND native.first_run_ordinal=1 AND native.last_run_ordinal=1
           AND sessions.driver=?8 AND sessions.provider_instance_id=?7 AND sessions.status='ready'
           AND typeof(app.payload_json)='text' AND octet_length(app.payload_json)<=?9
           AND typeof(runs.payload_json)='text' AND octet_length(runs.payload_json)<=?9
           AND typeof(attempts.payload_json)='text' AND octet_length(attempts.payload_json)<=?9
           AND typeof(nodes.payload_json)='text' AND octet_length(nodes.payload_json)<=?9
           AND typeof(native.payload_json)='text' AND octet_length(native.payload_json)<=?9
           AND typeof(sessions.payload_json)='text' AND octet_length(sessions.payload_json)<=?9
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns AS turns
               WHERE turns.thread_id=?1 OR turns.provider_thread_id=?5 OR turns.node_id=?4 OR turns.run_attempt_id=?3)",
        params![thread,run,attempt,node,provider_thread,session,instance,driver,MAX_ROW_BYTES],
        |row| Ok([row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?]),
    ).optional().map_err(|_| conflict())?;
    let [
        app,
        running_run,
        active_attempt,
        root_node,
        native,
        ready_session,
    ] = owned.ok_or_else(conflict)?;
    let [
        app,
        running_run,
        active_attempt,
        root_node,
        native,
        ready_session,
    ] = [
        app,
        running_run,
        active_attempt,
        root_node,
        native,
        ready_session,
    ]
    .map(|raw| serde_json::from_str::<Value>(&raw));

    let app = app.map_err(|_| conflict())?;
    let running_run = running_run.map_err(|_| conflict())?;
    let active_attempt = active_attempt.map_err(|_| conflict())?;
    let root_node = root_node.map_err(|_| conflict())?;
    let native = native.map_err(|_| conflict())?;
    let ready_session = ready_session.map_err(|_| conflict())?;
    let native_ref = &native["nativeThreadRef"];
    let native_id = field(native_ref, "nativeId")
        .filter(|v| entity(v))
        .ok_or_else(conflict)?;
    let owner = native.get("ownerNodeId");
    let runtime = field(&app, "runtimeMode")
        .filter(|v| {
            matches!(
                *v,
                "approval-required" | "auto-accept-edits" | "auto" | "full-access"
            )
        })
        .ok_or_else(conflict)?;
    let interaction = field(&app, "interactionMode")
        .filter(|v| matches!(*v, "default" | "plan"))
        .ok_or_else(conflict)?;
    let app_mode: (String,String) = tx.query_row(
        "SELECT runtime_mode,interaction_mode FROM orchestration_v2_projection_threads WHERE thread_id=?1",
        [thread], |row|Ok((row.get(0)?,row.get(1)?)),
    ).map_err(|_|conflict())?;
    let provider_owner: Option<String> = tx.query_row(
        "SELECT owner_node_id FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
        [provider_thread], |row|row.get(0),
    ).map_err(|_|conflict())?;
    if !fields(
        &app,
        &[
            ("id", thread),
            ("providerInstanceId", instance),
            ("activeProviderThreadId", provider_thread),
        ],
    ) || !null(&app, "archivedAt")
        || !null(&app, "deletedAt")
        || app.get("lineage").is_some_and(|v| {
            !v.is_null()
                && !(field(v, "rootThreadId") == Some(thread)
                    && null(v, "parentThreadId")
                    && null(v, "relationshipToParent"))
        })
        || app_mode.0 != runtime
        || app_mode.1 != interaction
        || !fields(
            &running_run,
            &[
                ("id", run),
                ("threadId", thread),
                ("status", "running"),
                ("activeAttemptId", attempt),
                ("rootNodeId", node),
                ("providerThreadId", provider_thread),
                ("providerInstanceId", instance),
            ],
        )
        || !null(&running_run, "completedAt")
        || running_run["ordinal"].as_u64() != Some(1)
        || !fields(
            &active_attempt,
            &[
                ("id", attempt),
                ("runId", run),
                ("rootNodeId", node),
                ("status", "running"),
                ("providerThreadId", provider_thread),
                ("providerInstanceId", instance),
                ("reason", "initial"),
                ("nativeThreadId", native_id),
            ],
        )
        || active_attempt["attemptOrdinal"].as_u64() != Some(1)
        || !null(&active_attempt, "providerTurnId")
        || !null(&active_attempt, "completedAt")
        || !fields(
            &active_attempt["startedModes"],
            &[("runtimeMode", runtime), ("interactionMode", interaction)],
        )
        || !fields(
            &root_node,
            &[
                ("id", node),
                ("threadId", thread),
                ("runId", run),
                ("rootNodeId", node),
                ("kind", "root_turn"),
                ("status", "running"),
                ("providerThreadId", provider_thread),
            ],
        )
        || ![
            "providerTurnId",
            "parentNodeId",
            "runtimeRequestId",
            "completedAt",
        ]
        .into_iter()
        .all(|key| null(&root_node, key))
        || root_node["countsForRun"].as_bool() != Some(true)
        || !fields(
            &native,
            &[
                ("id", provider_thread),
                ("appThreadId", thread),
                ("providerSessionId", session),
                ("providerInstanceId", instance),
                ("driver", driver),
                ("status", "active"),
            ],
        )
        || native["firstRunOrdinal"].as_u64() != Some(1)
        || native["lastRunOrdinal"].as_u64() != Some(1)
        || match (owner, provider_owner.as_deref()) {
            (Some(Value::Null), None) => false,
            (Some(Value::String(value)), Some(bound)) if value == node && bound == node => false,
            _ => true,
        }
        || native_ref.as_object().is_none_or(|parts| parts.len() != 3)
        || !fields(native_ref, &[("driver", driver), ("strength", "strong")])
        || !fields(
            &ready_session,
            &[
                ("id", session),
                ("driver", driver),
                ("providerInstanceId", instance),
                ("status", "ready"),
            ],
        )
        || !null(&ready_session, "lastError")
    {
        return Err(conflict());
    }
    Ok(())
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}
fn fields(value: &Value, needed: &[(&str, &str)]) -> bool {
    needed
        .iter()
        .all(|(key, want)| field(value, key) == Some(*want))
}
fn null(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Null)
}
fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
fn conflict() -> StoreError {
    StoreError("ordinary root start delivery fence conflict".into())
}
