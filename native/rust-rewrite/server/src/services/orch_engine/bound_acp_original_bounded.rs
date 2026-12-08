//! Complete local one-turn bounded snapshot for the private ACP owner.
//! The original history reader proves the authored timeline in the same
//! SQLite read snapshot. No split read, synthetic item, or guessed cursor.

use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_original_history::{BoundAcpOriginalHistory, read_bound_acp_original_history_in},
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    first_send_sqlite::FirstSendRequest,
};

#[path = "bound_acp_original_starting.rs"]
mod starting;
pub use starting::{BoundAcpStartingProjection, read_bound_acp_original_starting};

const MAX_ROW_BYTES: i64 = 128 * 1024;
const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;

pub enum BoundAcpOriginalBounded {
    Absent,
    Pending,
    Interrupted,
    Completed(Box<Value>),
}

pub fn read_bound_acp_original_bounded(
    store: &Store,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpOriginalBounded> {
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    let result = read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?;
    tx.commit().map_err(|_| conflict())?;
    Ok(result)
}

pub(super) fn read_bound_acp_original_bounded_in(
    store: &Store,
    tx: &Transaction<'_>,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpOriginalBounded> {
    let thread = scope.thread.as_str();
    let project = scope.project.as_str();
    let model = Value::Object(request.model.clone());
    let ids = request.target;
    let user_message_id = request.message.as_str();
    let result = match read_bound_acp_original_history_in(
        store, tx, scope, binding, command, request,
    )? {
        BoundAcpOriginalHistory::Absent => BoundAcpOriginalBounded::Absent,
        BoundAcpOriginalHistory::Pending => BoundAcpOriginalBounded::Pending,
        BoundAcpOriginalHistory::Interrupted => BoundAcpOriginalBounded::Interrupted,
        BoundAcpOriginalHistory::Completed(page) => {
            let reader = ScopedReader { tx, thread };
            let [user, assistant] = &page.items;
            let completed = id(&assistant.item, "completedAt")?;
            let started = id(&assistant.item, "startedAt")?;
            let provider_turn_id = id(&assistant.item, "providerTurnId")?;
            let assistant_message_id = id(&assistant.item, "messageId")?;
            let app = reader.one("threads", "thread_id", thread)?;
            let run = reader.one("runs", "run_id", ids.run.as_str())?;
            let attempt = reader.one("run_attempts", "attempt_id", ids.attempt.as_str())?;
            let node = reader.one("nodes", "node_id", ids.root.as_str())?;
            let peer = reader.one(
                "provider_threads",
                "provider_thread_id",
                binding.provider_thread().as_str(),
            )?;
            let provider_turn =
                reader.one("provider_turns", "provider_turn_id", provider_turn_id)?;
            let checkpoint = reader.one(
                "checkpoint_scopes",
                "scope_id",
                ids.checkpoint_scope.as_str(),
            )?;
            let session = reader.session(binding.session().as_str())?;
            let messages = reader.rows("messages", "message_id", 2)?;
            let prompt = find_exact(&messages, "id", user_message_id)?;
            let reply = find_exact(&messages, "id", assistant_message_id)?;
            let provider_thread = binding.provider_thread().as_str();
            let instance = binding.instance().as_str();
            let root = ids.root.as_str();
            let run_id = ids.run.as_str();
            let attempt_id = ids.attempt.as_str();

            if !exact(
                &app,
                &[
                    ("id", json!(thread)),
                    ("projectId", json!(project)),
                    ("providerInstanceId", json!(instance)),
                    ("modelSelection", model.clone()),
                    ("activeProviderThreadId", json!(provider_thread)),
                    ("forkedFrom", Value::Null),
                    ("worktreePath", Value::Null),
                    ("archivedAt", Value::Null),
                    ("deletedAt", Value::Null),
                    ("branch", Value::Null),
                    ("runtimeMode", json!("approval-required")),
                    ("interactionMode", json!("default")),
                    (
                        "lineage",
                        json!({"parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread}),
                    ),
                ],
            ) || !exact(
                &run,
                &[
                    ("id", json!(run_id)),
                    ("threadId", json!(thread)),
                    ("ordinal", json!(1)),
                    ("providerInstanceId", json!(instance)),
                    ("modelSelection", model),
                    ("providerThreadId", json!(provider_thread)),
                    ("rootNodeId", json!(root)),
                    ("activeAttemptId", json!(attempt_id)),
                    ("userMessageId", json!(user_message_id)),
                    ("status", json!("completed")),
                    ("queuePosition", Value::Null),
                    ("completedAt", json!(completed)),
                    ("checkpointId", Value::Null),
                    ("contextHandoffId", Value::Null),
                ],
            ) || !exact(
                &attempt,
                &[
                    ("id", json!(attempt_id)),
                    ("runId", json!(run_id)),
                    ("rootNodeId", json!(root)),
                    ("providerInstanceId", json!(instance)),
                    ("providerThreadId", json!(provider_thread)),
                    ("attemptOrdinal", json!(1)),
                    ("status", json!("completed")),
                    ("reason", json!("initial")),
                    ("nativeThreadId", json!(binding.native_session())),
                    (
                        "startedModes",
                        json!({"runtimeMode":"approval-required","interactionMode":"default"}),
                    ),
                    ("completedAt", json!(completed)),
                ],
            ) || !exact(
                &node,
                &[
                    ("id", json!(root)),
                    ("threadId", json!(thread)),
                    ("runId", json!(run_id)),
                    ("rootNodeId", json!(root)),
                    ("providerThreadId", json!(provider_thread)),
                    ("kind", json!("root_turn")),
                    ("status", json!("completed")),
                    ("completedAt", json!(completed)),
                    ("countsForRun", json!(true)),
                    ("parentNodeId", Value::Null),
                    ("runtimeRequestId", Value::Null),
                    ("nativeItemRef", Value::Null),
                    ("checkpointScopeId", json!(ids.checkpoint_scope)),
                ],
            ) || !exact(
                &peer,
                &[
                    ("id", json!(provider_thread)),
                    ("appThreadId", json!(thread)),
                    ("status", json!("idle")),
                    ("driver", json!("acp")),
                    ("providerSessionId", json!(binding.session())),
                    ("providerInstanceId", json!(instance)),
                    ("firstRunOrdinal", json!(1)),
                    ("lastRunOrdinal", json!(1)),
                    ("nativeThreadRef", binding.idle()["nativeThreadRef"].clone()),
                    ("nativeConversationHeadRef", Value::Null),
                    ("ownerNodeId", Value::Null),
                    ("forkedFrom", Value::Null),
                    ("handoffIds", json!([])),
                    ("contextUsage", Value::Null),
                ],
            ) || !exact(
                &provider_turn,
                &[
                    ("id", json!(provider_turn_id)),
                    ("nodeId", json!(root)),
                    ("runAttemptId", json!(attempt_id)),
                    ("providerThreadId", json!(provider_thread)),
                    ("ordinal", json!(1)),
                    ("status", json!("completed")),
                    ("nativeTurnRef", Value::Null),
                    ("nativeThreadRef", binding.idle()["nativeThreadRef"].clone()),
                    ("startedAt", json!(started)),
                    ("completedAt", json!(completed)),
                ],
            ) || !exact(
                &checkpoint,
                &[
                    ("id", json!(ids.checkpoint_scope)),
                    ("threadId", json!(thread)),
                    ("runId", json!(run_id)),
                    ("nodeId", json!(root)),
                    ("providerThreadId", json!(provider_thread)),
                    ("parentScopeId", Value::Null),
                    ("kind", json!("root_run")),
                    ("ordinalWithinParent", json!(0)),
                    ("advancesAppRunCount", json!(true)),
                    ("cwd", json!(binding.cwd())),
                ],
            ) || &session != binding.ready()
                || !nullable_id(&attempt, "providerTurnId", provider_turn_id)
                || !nullable_id(&node, "providerTurnId", provider_turn_id)
                || !date(&app, "updatedAt")
                || !date(&app, "createdAt")
                || id(&app, "title").is_err()
                || !date(&run, "requestedAt")
                || !date(&run, "startedAt")
                || !date(&attempt, "startedAt")
                || !date(&node, "startedAt")
                || !date(&peer, "createdAt")
                || !date(&peer, "updatedAt")
                || !date(&checkpoint, "createdAt")
                || peer
                    .get("pendingBackgroundTasks")
                    .is_some_and(|tasks| !tasks.as_array().is_some_and(Vec::is_empty))
            {
                return Err(conflict());
            }
            for (message, row, role, author, source) in [
                (prompt, user, "user", "user", "web"),
                (reply, assistant, "assistant", "agent", "provider"),
            ] {
                if !exact(
                    message,
                    &[
                        ("threadId", json!(thread)),
                        ("runId", json!(run_id)),
                        ("nodeId", json!(root)),
                        ("role", json!(role)),
                        ("text", row.item["text"].clone()),
                        ("attachments", json!([])),
                        ("streaming", json!(false)),
                        ("createdBy", json!(author)),
                        ("creationSource", json!(source)),
                        ("createdAt", row.item["startedAt"].clone()),
                        ("updatedAt", row.item["updatedAt"].clone()),
                    ],
                ) || !keys(message, MESSAGE_FIELDS)
                {
                    return Err(conflict());
                }
            }
            verify_app_origin(tx, binding, &app)?;
            if !keys(&run, RUN_FIELDS)
                || !keys(&attempt, ATTEMPT_FIELDS)
                || !keys(&node, NODE_FIELDS)
                || !keys(&peer, PEER_FIELDS)
                || !keys(&provider_turn, TURN_FIELDS)
                || !keys(&checkpoint, CHECKPOINT_FIELDS)
            {
                return Err(conflict());
            }
            reader.require_no_unrepresented_work(
                run_id,
                root,
                provider_thread,
                provider_turn_id,
                ids.checkpoint_scope.as_str(),
            )?;
            let ordinal = assistant.item["ordinal"].as_u64().ok_or_else(conflict)?;
            let updated_at = app["updatedAt"].clone();
            let snapshot = json!({
                "snapshotSequence":page.snapshot_sequence,
                "projection":{
                    "thread": app, "runs":[run], "attempts":[attempt], "nodes":[node],
                    "subagents":[], "providerSessions":[session], "providerThreads":[peer],
                    "providerTurns":[provider_turn], "runtimeRequests":[], "messages":[prompt,reply],
                    "plans":[], "turnItems":[user.item,assistant.item], "checkpointScopes":[checkpoint],
                    "checkpoints":[], "contextHandoffs":[], "contextTransfers":[],
                    "visibleTurnItems": page.items, "updatedAt":updated_at,
                },
                "historyCursor":null,"hasMoreHistory":false,"latestLocalTurnOrdinal":ordinal,
            });
            if serde_json::to_vec(&snapshot).map_err(|_| conflict())?.len() > MAX_SNAPSHOT_BYTES {
                return Err(conflict());
            }
            BoundAcpOriginalBounded::Completed(Box::new(snapshot))
        }
    };
    Ok(result)
}

struct ScopedReader<'a, 'b> {
    tx: &'a Transaction<'b>,
    thread: &'a str,
}

impl ScopedReader<'_, '_> {
    /// Only fixed source-code table/key literals reach this query. Require the
    /// exact row count (never a silent LIMIT); verify JSON ID against its key.
    fn rows(&self, table: &str, key: &str, count: usize) -> Stored<Vec<Value>> {
        let sql = format!(
            "SELECT {key}, CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                AND json_valid(payload_json) AND json_type(payload_json)='object'
                AND NOT EXISTS(SELECT 1 FROM json_each(payload_json) GROUP BY key HAVING COUNT(*)>1)
                THEN payload_json END
             FROM orchestration_v2_projection_{table} WHERE thread_id=?1 LIMIT ?3"
        );
        let mut statement = self.tx.prepare(&sql)?;
        let mut rows = statement.query(params![self.thread, MAX_ROW_BYTES, count + 1])?;
        let mut values = Vec::with_capacity(count);
        while let Some(row) = rows.next()? {
            if values.len() == count {
                return Err(conflict());
            }
            values.push(parse_row(row.get(0)?, row.get(1)?)?);
        }
        if values.len() != count {
            return Err(conflict());
        }
        Ok(values)
    }

    fn one(&self, table: &str, key: &str, expected: &str) -> Stored<Value> {
        let row = self.rows(table, key, 1)?.pop().ok_or_else(conflict)?;
        if id(&row, "id")? != expected {
            return Err(conflict());
        }
        Ok(row)
    }

    fn session(&self, expected: &str) -> Stored<Value> {
        let mut statement = self.tx.prepare(
            "SELECT b.thread_id, s.provider_session_id, CASE WHEN typeof(s.payload_json)='text'
                AND octet_length(s.payload_json)<=?2 AND json_valid(s.payload_json)
                AND json_type(s.payload_json)='object'
                AND NOT EXISTS(SELECT 1 FROM json_each(s.payload_json) GROUP BY key HAVING COUNT(*)>1)
                THEN s.payload_json END
             FROM orchestration_v2_projection_provider_session_bindings AS b
             LEFT JOIN orchestration_v2_projection_provider_sessions AS s
               ON s.provider_session_id=b.provider_session_id AND (s.thread_id IS NULL OR s.thread_id=?1)
             WHERE b.thread_id=?1 OR b.provider_session_id=?3 LIMIT 2"
        )?;
        let mut rows = statement.query(params![self.thread, MAX_ROW_BYTES, expected])?;
        let row = rows.next()?.ok_or_else(conflict)?;
        let bound_thread: String = row.get(0)?;
        let value = parse_row(row.get(1)?, row.get(2)?)?;
        if bound_thread != self.thread || id(&value, "id")? != expected || rows.next()?.is_some() {
            return Err(conflict());
        }
        Ok(value)
    }

    fn require_no_unrepresented_work(
        &self,
        run: &str,
        node: &str,
        peer: &str,
        turn: &str,
        checkpoint: &str,
    ) -> Stored<()> {
        let related: bool = self.tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM orchestration_v2_projection_subagents
                       WHERE thread_id=?1 OR child_thread_id=?1 OR run_id=?2
                          OR parent_node_id=?3 OR provider_thread_id=?4
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests
                       WHERE thread_id=?1 OR node_id=?3 OR provider_turn_id=?5
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_plans
                       WHERE thread_id=?1 OR run_id=?2 OR node_id=?3
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints
                       WHERE thread_id=?1 OR run_id=?2 OR node_id=?3 OR scope_id=?6
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs
                       WHERE thread_id=?1 OR target_run_id=?2 OR to_provider_thread_id=?4
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers
                       WHERE source_thread_id=?1 OR target_thread_id=?1 OR target_run_id=?2
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items
                       WHERE thread_id<>?1 AND (run_id=?2 OR node_id=?3 OR provider_thread_id=?4 OR provider_turn_id=?5)
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_messages
                       WHERE thread_id<>?1 AND (run_id=?2 OR node_id=?3)
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads
                       WHERE thread_id IS NOT ?1 AND owner_node_id=?3
             )",
            params![self.thread, run, node, peer, turn, checkpoint], |row| row.get(0),
        )?;
        if related { Err(conflict()) } else { Ok(()) }
    }
}

fn verify_app_origin(tx: &Transaction<'_>, binding: &BoundAcpStart, app: &Value) -> Stored<()> {
    if exact(
        app,
        &[
            ("createdBy", json!("system")),
            ("creationSource", json!("server")),
            ("historyOrigin", json!("native")),
        ],
    ) && keys(app, APP_FIELDS)
    {
        return Ok(());
    }
    // Generated original event-shell roots retain their authored birth.
    // Accept only the known empty lifecycle fields plus exact proof that
    // activation changed nothing except provider binding and updatedAt.
    if app.get("historyOrigin").is_some()
        || !exact(
            app,
            &[
                ("createdBy", json!("user")),
                ("creationSource", json!("web")),
                ("pullRequests", json!([])),
                ("settledOverride", Value::Null),
                ("settledAt", Value::Null),
                ("snoozedUntil", Value::Null),
                ("snoozedAt", Value::Null),
                ("lastVisitedAt", Value::Null),
            ],
        )
        || !app.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                APP_FIELDS.contains(&key.as_str()) || GENERATED_APP_FIELDS.contains(&key.as_str())
            })
        })
    {
        return Err(conflict());
    }
    #[cfg(unix)]
    {
        super::bound_acp_event_shell_reopen::verify_generated_original_projection(tx, binding, app)
            .map_err(|_| conflict())
    }
    #[cfg(not(unix))]
    {
        let _ = (tx, binding);
        Err(conflict())
    }
}

const GENERATED_APP_FIELDS: &[&str] = &[
    "pullRequests",
    "settledOverride",
    "settledAt",
    "snoozedUntil",
    "snoozedAt",
    "lastVisitedAt",
];

const APP_FIELDS: &[&str] = &[
    "id",
    "projectId",
    "providerInstanceId",
    "title",
    "modelSelection",
    "runtimeMode",
    "interactionMode",
    "createdAt",
    "updatedAt",
    "archivedAt",
    "deletedAt",
    "activeProviderThreadId",
    "forkedFrom",
    "worktreePath",
    "branch",
    "createdBy",
    "creationSource",
    "historyOrigin",
    "lineage",
];
const RUN_FIELDS: &[&str] = &[
    "id",
    "threadId",
    "ordinal",
    "providerInstanceId",
    "modelSelection",
    "providerThreadId",
    "userMessageId",
    "rootNodeId",
    "activeAttemptId",
    "status",
    "queuePosition",
    "requestedAt",
    "startedAt",
    "completedAt",
    "checkpointId",
    "contextHandoffId",
];
const ATTEMPT_FIELDS: &[&str] = &[
    "id",
    "runId",
    "attemptOrdinal",
    "rootNodeId",
    "providerInstanceId",
    "providerThreadId",
    "providerTurnId",
    "reason",
    "status",
    "startedAt",
    "completedAt",
    "nativeThreadId",
    "startedModes",
];
const NODE_FIELDS: &[&str] = &[
    "id",
    "threadId",
    "runId",
    "parentNodeId",
    "rootNodeId",
    "kind",
    "status",
    "countsForRun",
    "providerThreadId",
    "providerTurnId",
    "nativeItemRef",
    "runtimeRequestId",
    "checkpointScopeId",
    "startedAt",
    "completedAt",
];
const PEER_FIELDS: &[&str] = &[
    "id",
    "driver",
    "providerInstanceId",
    "providerSessionId",
    "appThreadId",
    "ownerNodeId",
    "nativeThreadRef",
    "nativeConversationHeadRef",
    "status",
    "firstRunOrdinal",
    "lastRunOrdinal",
    "handoffIds",
    "forkedFrom",
    "pendingBackgroundTasks",
    "contextUsage",
    "createdAt",
    "updatedAt",
];
const TURN_FIELDS: &[&str] = &[
    "id",
    "providerThreadId",
    "nodeId",
    "runAttemptId",
    "nativeTurnRef",
    "nativeThreadRef",
    "ordinal",
    "status",
    "startedAt",
    "completedAt",
];
const CHECKPOINT_FIELDS: &[&str] = &[
    "id",
    "threadId",
    "runId",
    "nodeId",
    "parentScopeId",
    "providerThreadId",
    "kind",
    "ordinalWithinParent",
    "advancesAppRunCount",
    "cwd",
    "createdAt",
];
const MESSAGE_FIELDS: &[&str] = &[
    "id",
    "threadId",
    "runId",
    "nodeId",
    "role",
    "text",
    "attachments",
    "streaming",
    "createdAt",
    "updatedAt",
    "createdBy",
    "creationSource",
];

fn parse_row(row_id: String, raw: Option<String>) -> Stored<Value> {
    let raw = raw.ok_or_else(conflict)?;
    let value = serde_json::from_str(&raw).map_err(|_| conflict())?;
    if id(&value, "id")? != row_id {
        return Err(conflict());
    }
    Ok(value)
}

fn find_exact<'a>(rows: &'a [Value], key: &str, expected: &str) -> Stored<&'a Value> {
    let mut found = rows
        .iter()
        .filter(|row| row[key].as_str() == Some(expected));
    let value = found.next().ok_or_else(conflict)?;
    if found.next().is_some() {
        return Err(conflict());
    }
    Ok(value)
}

fn id<'a>(value: &'a Value, key: &str) -> Stored<&'a str> {
    value[key]
        .as_str()
        .filter(|v| {
            !v.is_empty() && v.len() <= 4096 && v.trim() == *v && !v.chars().any(char::is_control)
        })
        .ok_or_else(conflict)
}

fn date(value: &Value, key: &str) -> bool {
    id(value, key).is_ok_and(|text| text.ends_with('Z') && text.parse::<jiff::Timestamp>().is_ok())
}

fn exact(record: &Value, fields: &[(&str, Value)]) -> bool {
    fields
        .iter()
        .all(|(key, value)| record.get(key) == Some(value))
}

fn keys(record: &Value, allowed: &[&str]) -> bool {
    record
        .as_object()
        .is_some_and(|fields| fields.keys().all(|key| allowed.contains(&key.as_str())))
}

fn nullable_id(record: &Value, key: &str, expected: &str) -> bool {
    record
        .get(key)
        .is_some_and(|v| v.is_null() || v.as_str() == Some(expected))
}

fn conflict() -> StoreError {
    StoreError("private ACP bounded snapshot unavailable".into())
}
