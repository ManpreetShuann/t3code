//! Read-only SQLite input for the ordinary fresh root start planner.
//! Caller owns the transaction and separately resolves the fixture session.

use rusqlite::{ToSql, Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{
    ids::{CheckpointScopeId, Timestamp},
    run_start_sqlite::RunStartTarget,
    state::{ThreadState, field},
};
use crate::services::orchestration::db::{StoreError, Stored};

const ROW_BYTES: i64 = 128 * 1024;
const TOTAL_BYTES: usize = 768 * 1024;

/// Read the complete admitted fixture, never a filtered view of related work.
/// The session can exist as the caller's separately resolved ready session;
/// it is not copied into the planner's fresh thread aggregate.
pub fn load_ordinary_start_snapshot(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
    checkpoint: &CheckpointScopeId,
) -> Stored<ThreadState> {
    let thread = target.thread.as_str();
    let run_id = target.run.as_str();
    let attempt_id = target.attempt.as_str();
    let root = target.root_node.as_str();
    let provider = target.provider_thread.as_str();
    let scope = checkpoint.as_str();
    let instance = target.instance.as_str();
    let driver = target.driver;
    let session = target.provider_session.as_str();
    if ![thread, run_id, attempt_id, root, provider, scope, session]
        .into_iter()
        .all(entity)
        || !slug(instance)
        || !slug(driver)
    {
        return Err(refused());
    }

    let hidden: bool = tx
        .query_row(
            "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_provider_turns
              WHERE thread_id=?1 OR run_attempt_id=?3 OR node_id=?4 OR provider_thread_id=?5
            UNION ALL SELECT 1 FROM orchestration_v2_projection_subagents
              WHERE thread_id=?1 OR child_thread_id=?1 OR run_id=?2
                 OR parent_node_id=?4 OR provider_thread_id=?5
            UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests
              WHERE thread_id=?1 OR node_id=?4
            UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs
              WHERE thread_id=?1 OR target_run_id=?2 OR to_provider_thread_id=?5
            UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers
              WHERE source_thread_id=?1 OR target_thread_id=?1 OR target_run_id=?2
            UNION ALL SELECT 1 FROM orchestration_v2_projection_plans
              WHERE thread_id=?1 OR run_id=?2 OR node_id=?4
            UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints
              WHERE thread_id=?1 OR run_id=?2 OR node_id=?4 OR scope_id=?6
            UNION ALL SELECT 1 FROM orchestration_v2_thread_launch_workflows
              WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
              WHERE (thread_id=?1 OR provider_session_id=?9)
                AND NOT (thread_id=?1 AND provider_session_id=?9)
            UNION ALL SELECT 1 FROM orchestration_v2_projection_threads
              WHERE thread_id<>?1 AND (active_provider_thread_id=?5 OR
                CASE WHEN json_valid(payload_json) THEN
                  json_extract(payload_json, '$.lineage.rootThreadId')=?1
                  OR json_extract(payload_json, '$.lineage.parentThreadId')=?1
                END)
        )",
            params![
                thread, run_id, attempt_id, root, provider, scope, instance, driver, session
            ],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    if hidden {
        return Err(refused());
    }

    let base = params![
        thread, run_id, attempt_id, root, provider, scope, instance, driver, session, "", "",
        ROW_BYTES
    ];
    let mut bytes = 0;
    let mut reader = Reader {
        tx,
        args: base,
        bytes: &mut bytes,
    };
    let app = reader.one(
        "orchestration_v2_projection_threads",
        "thread_id",
        "thread_id=?1",
        "provider_instance_id=?7 AND archived_at IS NULL AND deleted_at IS NULL
         AND (active_provider_thread_id IS NULL OR active_provider_thread_id=?5)
         AND json_extract(payload_json, '$.activeProviderThreadId') IS active_provider_thread_id
         AND json_extract(payload_json, '$.runtimeMode')=runtime_mode
         AND json_extract(payload_json, '$.interactionMode')=interaction_mode
         AND json_extract(payload_json, '$.updatedAt')=updated_at",
    )?;
    fields(&app, &[("id", thread), ("providerInstanceId", instance)])?;
    if !["archivedAt", "deletedAt", "forkedFrom"]
        .into_iter()
        .all(|key| null(&app, key))
        || ["delegatedFrom", "handoff", "linkOrigin", "workflowRun"]
            .into_iter()
            .any(|key| nonnull(&app, key))
        || app.get("lineage").is_some_and(|lineage| {
            field(lineage, "rootThreadId") != Some(thread)
                || !null(lineage, "parentThreadId")
                || !null(lineage, "relationshipToParent")
                || nonnull(lineage, "sideChat")
        })
    {
        return Err(refused());
    }
    let updated_at = field(&app, "updatedAt")
        .filter(|value| utc(value))
        .map(Timestamp::new)
        .ok_or_else(refused)?;

    let run = reader.one(
        "orchestration_v2_projection_runs",
        "run_id",
        "thread_id=?1 OR run_id=?2 OR provider_thread_id=?5",
        "run_id=?2 AND thread_id=?1 AND provider=?7 AND provider_instance_id=?7
         AND provider_thread_id=?5 AND status='starting' AND ordinal=1 AND completed_at IS NULL
         AND json_extract(payload_json, '$.requestedAt')=requested_at",
    )?;
    fields(
        &run,
        &[
            ("id", run_id),
            ("threadId", thread),
            ("providerInstanceId", instance),
            ("providerThreadId", provider),
            ("activeAttemptId", attempt_id),
            ("rootNodeId", root),
            ("status", "starting"),
        ],
    )?;
    if run["ordinal"].as_u64() != Some(1)
        || field(&run["modelSelection"], "instanceId") != Some(instance)
        || !field(&run["modelSelection"], "model").is_some_and(entity)
        || !field(&run, "requestedAt").is_some_and(utc)
        || !(null(&run, "startedAt") || field(&run, "startedAt").is_some_and(utc))
        || !["completedAt", "checkpointId", "contextHandoffId"]
            .into_iter()
            .all(|key| null(&run, key))
        || [
            "delegatedCompletion",
            "delegatedTaskId",
            "sourcePlanRef",
            "restartContinuationOfRunId",
            "usageLimitContinuationOfRunId",
            "manualContinuationOfRunId",
            "outputSchema",
            "output",
            "workspacePreparation",
        ]
        .into_iter()
        .any(|key| nonnull(&run, key))
    {
        return Err(refused());
    }
    let message_id = field(&run, "userMessageId")
        .filter(|id| entity(id))
        .ok_or_else(refused)?;
    let item_id = user_turn_item_id(message_id);

    let attempt = reader.one(
        "orchestration_v2_projection_run_attempts",
        "attempt_id",
        "thread_id=?1 OR run_id=?2 OR attempt_id=?3 OR root_node_id=?4 OR provider_thread_id=?5",
        "attempt_id=?3 AND thread_id=?1 AND run_id=?2 AND root_node_id=?4
         AND provider=?7 AND provider_instance_id=?7 AND provider_thread_id=?5
         AND provider_turn_id IS NULL AND attempt_ordinal=1 AND status='pending'",
    )?;
    fields(
        &attempt,
        &[
            ("id", attempt_id),
            ("runId", run_id),
            ("rootNodeId", root),
            ("providerInstanceId", instance),
            ("providerThreadId", provider),
            ("reason", "initial"),
            ("status", "pending"),
        ],
    )?;
    if attempt["attemptOrdinal"].as_u64() != Some(1)
        || !["providerTurnId", "startedAt", "completedAt"]
            .into_iter()
            .all(|key| null(&attempt, key))
        || ["nativeThreadId", "startedModes"]
            .into_iter()
            .any(|key| attempt.get(key).is_some())
    {
        return Err(refused());
    }

    let node = reader.one(
        "orchestration_v2_projection_nodes",
        "node_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR root_node_id=?4 OR provider_thread_id=?5
         OR checkpoint_scope_id=?6",
        "node_id=?4 AND thread_id=?1 AND run_id=?2 AND parent_node_id IS NULL AND root_node_id=?4
         AND provider_thread_id=?5 AND kind='root_turn' AND status='pending'
         AND provider_turn_id IS NULL AND runtime_request_id IS NULL
         AND (checkpoint_scope_id IS NULL OR checkpoint_scope_id=?6)
         AND started_at IS NULL AND completed_at IS NULL",
    )?;
    fields(
        &node,
        &[
            ("id", root),
            ("threadId", thread),
            ("runId", run_id),
            ("rootNodeId", root),
            ("providerThreadId", provider),
            ("kind", "root_turn"),
            ("status", "pending"),
            ("checkpointScopeId", scope),
        ],
    )?;
    if node["countsForRun"].as_bool() != Some(true)
        || ![
            "parentNodeId",
            "providerTurnId",
            "nativeItemRef",
            "runtimeRequestId",
            "startedAt",
            "completedAt",
        ]
        .into_iter()
        .all(|key| null(&node, key))
    {
        return Err(refused());
    }

    let native = reader.one(
        "orchestration_v2_projection_provider_threads",
        "provider_thread_id",
        "thread_id=?1 OR owner_node_id=?4 OR provider_thread_id=?5 OR provider_session_id=?9",
        "provider_thread_id=?5 AND thread_id=?1 AND (owner_node_id IS NULL OR owner_node_id=?4)
         AND (provider_session_id IS NULL OR provider_session_id=?9)
         AND provider=?7 AND provider_instance_id=?7 AND driver=?8 AND status='not_loaded'
         AND json_extract(payload_json, '$.providerSessionId') IS provider_session_id
         AND json_extract(payload_json, '$.ownerNodeId') IS owner_node_id
         AND json_extract(payload_json, '$.firstRunOrdinal') IS first_run_ordinal
         AND json_extract(payload_json, '$.lastRunOrdinal') IS last_run_ordinal
         AND json_extract(payload_json, '$.updatedAt')=updated_at",
    )?;
    fields(
        &native,
        &[
            ("id", provider),
            ("appThreadId", thread),
            ("providerInstanceId", instance),
            ("driver", driver),
            ("status", "not_loaded"),
        ],
    )?;
    let fresh_ordinals = (null(&native, "firstRunOrdinal") && null(&native, "lastRunOrdinal"))
        || (native["firstRunOrdinal"].as_u64() == Some(1)
            && native["lastRunOrdinal"].as_u64() == Some(1));
    if !fresh_ordinals
        || !["createdAt", "updatedAt"]
            .into_iter()
            .all(|key| field(&native, key).is_some_and(utc))
        || !["nativeThreadRef", "nativeConversationHeadRef", "forkedFrom"]
            .into_iter()
            .all(|key| null(&native, key))
        || ["contextUsage", "goal", "nativeMetadata"]
            .into_iter()
            .any(|key| nonnull(&native, key))
        || !native.get("handoffIds").is_some_and(empty_array)
        || native
            .get("pendingBackgroundTasks")
            .is_some_and(|value| !empty_array(value))
    {
        return Err(refused());
    }

    let ready = reader.at_most_one(
        "orchestration_v2_projection_provider_sessions",
        "provider_session_id",
        "thread_id=?1 OR provider_session_id=?9",
        "provider_session_id=?9 AND thread_id=?1 AND provider=?7 AND provider_instance_id=?7
         AND driver=?8 AND status='ready' AND json_extract(payload_json, '$.updatedAt')=updated_at",
    )?;
    if let Some(ready) = ready {
        fields(
            &ready,
            &[
                ("id", session),
                ("driver", driver),
                ("providerInstanceId", instance),
                ("status", "ready"),
            ],
        )?;
    } else if nonnull(&native, "providerSessionId")
        || tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
                           WHERE provider_session_id=?1 AND thread_id=?2)",
                params![session, thread],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|_| refused())?
    {
        return Err(refused());
    }

    let checkpoint = reader.one(
        "orchestration_v2_projection_checkpoint_scopes",
        "scope_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR provider_thread_id=?5 OR scope_id=?6
         OR parent_scope_id=?6",
        "scope_id=?6 AND thread_id=?1 AND run_id=?2 AND node_id=?4 AND provider_thread_id=?5
         AND kind='root_run' AND parent_scope_id IS NULL AND ordinal_within_parent=0
         AND advances_app_run_count=1 AND json_extract(payload_json, '$.createdAt')=created_at",
    )?;
    fields(
        &checkpoint,
        &[
            ("id", scope),
            ("threadId", thread),
            ("runId", run_id),
            ("nodeId", root),
            ("providerThreadId", provider),
            ("kind", "root_run"),
        ],
    )?;
    if !field(&checkpoint, "cwd").is_some_and(entity)
        || !field(&checkpoint, "createdAt").is_some_and(utc)
        || !null(&checkpoint, "parentScopeId")
        || checkpoint["ordinalWithinParent"].as_u64() != Some(0)
        || checkpoint["advancesAppRunCount"].as_bool() != Some(true)
    {
        return Err(refused());
    }

    let prompt = params![
        thread, run_id, attempt_id, root, provider, scope, instance, driver, session, message_id,
        item_id, ROW_BYTES
    ];
    let mut reader = Reader {
        tx,
        args: prompt,
        bytes: &mut bytes,
    };
    let message = reader.one(
        "orchestration_v2_projection_messages", "message_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR message_id=?10",
        "message_id=?10 AND thread_id=?1 AND run_id=?2 AND node_id=?4 AND role='user' AND streaming=0
         AND json_extract(payload_json, '$.createdAt')=created_at
         AND json_extract(payload_json, '$.updatedAt')=updated_at",
    )?;
    fields(
        &message,
        &[
            ("id", message_id),
            ("threadId", thread),
            ("runId", run_id),
            ("nodeId", root),
            ("role", "user"),
            ("createdBy", "user"),
        ],
    )?;
    let text = field(&message, "text")
        .filter(|text| {
            text.len() <= 64 * 1024
                && !text.trim().is_empty()
                && !text.trim_start().starts_with('/')
        })
        .ok_or_else(refused)?;
    let source = field(&message, "creationSource")
        .filter(|source| matches!(*source, "web" | "mobile"))
        .ok_or_else(refused)?;
    if message["streaming"].as_bool() != Some(false)
        || !["createdAt", "updatedAt"]
            .into_iter()
            .all(|key| field(&message, key).is_some_and(utc))
        || !message.get("attachments").is_some_and(empty_array)
        || [
            "scheduledTaskId",
            "senderThreadId",
            "linkedSender",
            "idleCompaction",
            "workflowScript",
            "notification",
            "delegatedCompletion",
            "context",
        ]
        .into_iter()
        .any(|key| nonnull(&message, key))
    {
        return Err(refused());
    }
    let item = reader.one(
        "orchestration_v2_projection_turn_items",
        "turn_item_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR provider_thread_id=?5
         OR turn_item_id=?11 OR parent_item_id=?11",
        "turn_item_id=?11 AND thread_id=?1 AND run_id=?2 AND node_id=?4 AND provider_thread_id=?5
         AND provider_turn_id IS NULL AND parent_item_id IS NULL AND ordinal IN (1, 100)
         AND json_extract(payload_json, '$.ordinal')=ordinal
         AND type='user_message' AND status='completed' AND inline_work_output=0
         AND json_extract(payload_json, '$.updatedAt')=updated_at",
    )?;
    fields(
        &item,
        &[
            ("id", &item_id),
            ("threadId", thread),
            ("runId", run_id),
            ("nodeId", root),
            ("providerThreadId", provider),
            ("messageId", message_id),
            ("type", "user_message"),
            ("status", "completed"),
            ("inputIntent", "turn_start"),
            ("createdBy", "user"),
            ("creationSource", source),
            ("text", text),
        ],
    )?;
    if !matches!(item["ordinal"].as_u64(), Some(1 | 100))
        || !["startedAt", "completedAt", "updatedAt"]
            .into_iter()
            .all(|key| field(&item, key).is_some_and(utc))
        || !["providerTurnId", "parentItemId", "nativeItemRef", "title"]
            .into_iter()
            .all(|key| null(&item, key))
        || !item.get("attachments").is_some_and(empty_array)
        || [
            "modelSwitch",
            "context",
            "senderThreadId",
            "scheduledTaskId",
            "notification",
            "delegatedCompletion",
        ]
        .into_iter()
        .any(|key| nonnull(&item, key))
    {
        return Err(refused());
    }
    let stray_position: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_turn_item_positions
         WHERE (thread_id=?1 OR turn_item_id=?2)
         AND NOT (thread_id=?1 AND turn_item_id=?2 AND ordinal=?3))",
            params![
                thread,
                item_id,
                item["ordinal"].as_u64().ok_or_else(refused)?
            ],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    if stray_position {
        return Err(refused());
    }

    Ok(ThreadState {
        thread: Some(app),
        runs: vec![run],
        attempts: vec![attempt],
        nodes: vec![node],
        provider_threads: vec![native],
        messages: vec![message],
        turn_items: vec![item],
        checkpoint_scopes: vec![checkpoint],
        updated_at,
        ..ThreadState::default()
    })
}

struct Reader<'a, 'b, 'c> {
    tx: &'a Transaction<'b>,
    args: &'c [&'c dyn ToSql],
    bytes: &'c mut usize,
}

impl Reader<'_, '_, '_> {
    fn one(&mut self, table: &str, key: &str, related: &str, exact: &str) -> Stored<Value> {
        self.at_most_one(table, key, related, exact)?
            .ok_or_else(refused)
    }

    // Fragments are private static schema strings. Untrusted values are
    // parameters; any related but nonmatching row fails closed.
    fn at_most_one(
        &mut self,
        table: &str,
        key: &str,
        related: &str,
        exact: &str,
    ) -> Stored<Option<Value>> {
        let sql = format!(
            "SELECT {key}, CASE WHEN typeof(payload_json)='text'
                 AND octet_length(payload_json)<=?12 AND json_valid(payload_json)
                 THEN CASE WHEN ({exact}) THEN payload_json END END
             FROM {table} WHERE {related} LIMIT 2"
        );
        let mut statement = self.tx.prepare(&sql).map_err(|_| refused())?;
        let mut rows = statement.query(self.args).map_err(|_| refused())?;
        let Some(row) = rows.next().map_err(|_| refused())? else {
            return Ok(None);
        };
        let id: String = row.get(0).map_err(|_| refused())?;
        let raw = row
            .get::<_, Option<String>>(1)
            .map_err(|_| refused())?
            .ok_or_else(refused)?;
        if rows.next().map_err(|_| refused())?.is_some() {
            return Err(refused());
        }
        *self.bytes += raw.len();
        if *self.bytes > TOTAL_BYTES {
            return Err(refused());
        }
        let value: Value = serde_json::from_str(&raw).map_err(|_| refused())?;
        if !entity(&id) || field(&value, "id") != Some(id.as_str()) {
            return Err(refused());
        }
        Ok(Some(value))
    }
}

/// IdAllocator.ts derives user turn items with encodeURIComponent exactly.
fn user_turn_item_id(message_id: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut item = String::from("turn-item:message:");
    for byte in message_id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            item.push(char::from(byte));
        } else {
            item.push('%');
            item.push(char::from(HEX[usize::from(byte >> 4)]));
            item.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    item
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn fields(value: &Value, expected: &[(&str, &str)]) -> Stored<()> {
    if expected
        .iter()
        .all(|(key, expected)| field(value, key) == Some(*expected))
    {
        Ok(())
    } else {
        Err(refused())
    }
}

fn slug(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn utc(value: &str) -> bool {
    value.ends_with('Z') && value.parse::<jiff::Timestamp>().is_ok()
}

fn null(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(Value::is_null)
}

fn nonnull(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(|value| !value.is_null())
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn refused() -> StoreError {
    StoreError("ordinary root start snapshot is incomplete or outside scope".into())
}
