//! Read the non-forked local chat subset of the original detail and transcript
//! contracts from the workspace orchestration database. This is not the
//! fixture store, the browser's alternate read lane, or a history window.
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};

use super::{
    super::{
        Lane,
        workspace::{HttpThreadProjectError, with_http_thread_project},
    },
    db::DATABASE_FILE,
};

const MAX_ID_BYTES: usize = 256;
const MAX_ROWS: i64 = 1024;
const MAX_STORED_BYTES: i64 = 4 * 1024 * 1024;
const MAX_WIRE_BYTES: usize = 8 * 1024 * 1024;
const TRANSCRIPT_MAX_BYTES: usize = 50 * 1024 * 1024;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Clone, Copy)]
pub(crate) enum WorkspaceThreadView {
    Detail,
    Transcript,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorkspaceThreadReadError {
    MissingThread,
    TranscriptTooLarge,
    Storage,
}

use WorkspaceThreadReadError::{MissingThread, Storage, TranscriptTooLarge};

type Read<T> = Result<T, WorkspaceThreadReadError>;

impl From<rusqlite::Error> for WorkspaceThreadReadError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

/// Requires an authenticated workspace owner. The HTTP adapter rechecks that
/// exact owner's live session after this read and before emitting any result.
/// A read never creates or prepares a database, opens a repository, or
/// accesses a provider. The store path is fixed within the configured lane.
pub(crate) async fn read_workspace_thread(
    lane: &Lane,
    thread_id: &str,
    view: WorkspaceThreadView,
) -> Read<Value> {
    if !label(thread_id, MAX_ID_BYTES) {
        return Err(MissingThread);
    }
    let permit = READERS.try_acquire().map_err(|_| Storage)?;
    let db = lane.state_dir.join(DATABASE_FILE);
    let root = lane.workspace_root.clone();
    let thread_id = thread_id.to_owned();
    with_http_thread_project(&lane.state_dir, &lane.workspace_root, move |project_id| {
        let _permit = permit;
        read_database(&db, &root, &project_id, &thread_id, view)
    })
    .await
    .map_err(|error| match error {
        HttpThreadProjectError::Missing => MissingThread,
        HttpThreadProjectError::Unavailable => Storage,
    })?
}

fn read_database(
    db: &Path,
    root: &Path,
    project_id: &str,
    thread_id: &str,
    view: WorkspaceThreadView,
) -> Read<Value> {
    let meta = match db.symlink_metadata() {
        Ok(meta) if meta.file_type().is_file() => meta,
        Ok(_) => return Err(Storage),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(MissingThread),
        Err(_) => return Err(Storage),
    };
    if meta.len() == 0 || !clean_absolute(root) {
        return Err(Storage);
    }
    let mut sql = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    if !sql.is_readonly(rusqlite::MAIN_DB)? {
        return Err(Storage);
    }
    sql.busy_timeout(Duration::from_millis(150))?;
    sql.pragma_update(None, "trusted_schema", false)?;
    sql.pragma_update(None, "query_only", true)?;
    let tx = sql.transaction()?;
    let response = read_in(&tx, root, project_id, thread_id, view)?;
    tx.commit()?;
    Ok(response)
}

fn clean_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|part| {
            matches!(
                part,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}

fn label(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text.trim() == text
        && !text.chars().any(char::is_control)
}

fn text<'a>(value: &'a Value, field: &str) -> Read<&'a str> {
    value.get(field).and_then(Value::as_str).ok_or(Storage)
}

fn timestamp(value: &str) -> Read<time::OffsetDateTime> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map_err(|_| Storage)
}

fn as_object(raw: &str) -> Read<Value> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .filter(Value::is_object)
        .ok_or(Storage)
}

fn exact_nullable(value: &Value, field: &str, expected: Option<&str>) -> bool {
    match expected {
        Some(expected) => value.get(field).and_then(Value::as_str) == Some(expected),
        None => value.get(field) == Some(&Value::Null),
    }
}

fn read_in(
    tx: &Transaction<'_>,
    root: &Path,
    project_id: &str,
    thread_id: &str,
    view: WorkspaceThreadView,
) -> Read<Value> {
    // SQLite scalar ownership must agree with its canonical JSON. The
    // independently-implemented JSON project catalog does not confer access
    // to SQLite records; only the active owner row in this same transaction does.
    // Reject a foreign schema that puts a view or virtual table at an
    // authority/projection name. Only plain main-database tables are read.
    for table in [
        "projection_projects",
        "orchestration_v2_projection_threads",
        "orchestration_v2_legacy_imports",
        "orchestration_v2_projection_provider_session_bindings",
        "orchestration_events",
    ]
    .into_iter()
    .chain(VECTORS.iter().map(|(_, table, _, _)| *table))
    {
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_list
                           WHERE schema='main' AND name=?1 AND type='table')",
            [table],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Storage);
        }
    }
    let row = tx
        .query_row(
            "SELECT t.project_id, p.workspace_root, t.title, t.created_at, t.updated_at,
                t.archived_at, t.provider_instance_id, t.runtime_mode, t.interaction_mode,
                CASE WHEN length(CAST(t.payload_json AS BLOB)) <= ?2 THEN t.payload_json END
         FROM main.orchestration_v2_projection_threads t
         JOIN main.projection_projects p ON p.project_id=t.project_id COLLATE BINARY
         WHERE t.thread_id=?1 COLLATE BINARY AND p.project_id=?3 COLLATE BINARY
           AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
            params![thread_id, MAX_STORED_BYTES, project_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()?
        .ok_or(MissingThread)?;
    let (
        project,
        workspace_root,
        title,
        created,
        updated,
        archived,
        provider,
        runtime,
        interaction,
        raw,
    ) = row;
    let path = PathBuf::from(workspace_root);
    if !clean_absolute(&path) || path != root {
        return Err(MissingThread);
    }
    let raw = raw.ok_or(Storage)?;
    let mut budget = MAX_STORED_BYTES - i64::try_from(raw.len()).map_err(|_| Storage)?;
    let mut thread = as_object(&raw)?;
    if !label(&project, MAX_ID_BYTES)
        || !label(&title, 16 * 1024)
        || text(&thread, "id")? != thread_id
        || text(&thread, "projectId")? != project
        || text(&thread, "title")? != title
        || text(&thread, "createdAt")? != created
        || text(&thread, "updatedAt")? != updated
        || !exact_nullable(&thread, "archivedAt", archived.as_deref())
        || !exact_nullable(&thread, "deletedAt", None)
        || !exact_nullable(&thread, "forkedFrom", None)
        || !exact_nullable(&thread, "worktreePath", None)
        || Some(text(&thread, "providerInstanceId")?) != provider.as_deref()
        || text(&thread, "runtimeMode")? != runtime
        || text(&thread, "interactionMode")? != interaction
        || thread.get("historyOrigin").and_then(Value::as_str) == Some("v1_import")
    {
        return Err(Storage);
    }
    // AppThread decoding/encoding keeps exactly these top-level fields.
    // Refuse new/opaque payloads rather than returning storage-only data.
    fields(&thread, THREAD_REQUIRED, THREAD_OPTIONAL)?;
    require_unset(
        &thread,
        "linkedPullRequest branchPullRequest linkOrigin delegatedFrom workflowRun handoff
        limitRecovery guestShare toolOverrides opens rollbackFailure",
    )?;
    for key in [
        "pullRequests",
        "issues",
        "dismissedJiraIssueKeys",
        "tags",
        "rollbackUnrestored",
    ] {
        empty_if_present(&thread, key)?;
    }
    if let Some(mark) = non_null(&thread, "titleRegeneration") {
        fields(mark, "requestId startedAt", "")?;
        text(mark, "requestId")?;
        timestamp(text(mark, "startedAt")?)?;
    }
    require_unset(&thread, "lastTitleRegeneration")?;
    let lineage = thread.get("lineage").ok_or(Storage)?;
    fields(
        lineage,
        "parentThreadId relationshipToParent rootThreadId",
        "",
    )?;
    if text(lineage, "rootThreadId")? != thread_id
        || !exact_nullable(lineage, "parentThreadId", None)
        || !exact_nullable(lineage, "relationshipToParent", None)
        || !matches!(
            runtime.as_str(),
            "approval-required" | "auto-accept-edits" | "auto" | "full-access"
        )
        || !matches!(interaction.as_str(), "default" | "plan")
        || !matches!(text(&thread, "createdBy")?, "user" | "agent" | "system")
    {
        return Err(Storage);
    }
    basic_model(thread.get("modelSelection").ok_or(Storage)?)?;
    timestamp(&created)?;
    timestamp(&updated)?;
    if let Some(value) = archived {
        timestamp(&value)?;
    }
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.orchestration_v2_legacy_imports
                       WHERE thread_id=?1 AND transcript_imported_at IS NULL)",
        [thread_id],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(Storage);
    }
    // The original decoder fills in these defaults before writing its DTO.
    let thread_fields = thread.as_object_mut().ok_or(Storage)?;
    for key in ["settledOverride", "settledAt", "lastVisitedAt"] {
        thread_fields.entry(key).or_insert(Value::Null);
    }

    // Each array is the original unwindowed local query in canonical order.
    // Provider cross-node/subagent expansion and transformed records are not
    // projected by this slice. Require their absence instead of dropping rows.
    let mut projection = Map::new();
    for (key, table, predicate, order) in VECTORS {
        let select = format!(
            "SELECT CASE WHEN length(CAST(payload_json AS BLOB)) <= ?3 THEN payload_json END
             FROM main.{table} WHERE {predicate} ORDER BY {order} LIMIT ?2"
        );
        let values = payloads(tx, &select, thread_id, &mut budget)?;
        if !matches!(
            *key,
            "runs"
                | "attempts"
                | "nodes"
                | "providerThreads"
                | "providerTurns"
                | "messages"
                | "turnItems"
                | "checkpointScopes"
                | "checkpoints"
        ) && !values.is_empty()
        {
            return Err(Storage);
        }
        for row in &values {
            validate_record(key, row, thread_id)?;
        }
        if values.iter().any(|row| {
            row.get("threadId")
                .and_then(Value::as_str)
                .is_some_and(|stored| stored != thread_id)
        }) {
            return Err(Storage);
        }
        projection.insert((*key).into(), Value::Array(values));
    }
    // Sessions are reachable by bindings, not scoped by their payload's
    // threadId. No standalone provider credential or linked session is read.
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.orchestration_v2_projection_provider_session_bindings
                       WHERE thread_id=?1)",
        [thread_id],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(Storage);
    }
    projection.insert("providerSessions".into(), json!([]));

    let items = array(&projection, "turnItems")?;
    let runs = array(&projection, "runs")?;
    let mut ordered_messages = BTreeMap::new();
    let mut visible = Vec::new();
    for item in items {
        let id = text(item, "id")?;
        let ordinal = item.get("ordinal").and_then(Value::as_i64).ok_or(Storage)?;
        if !label(id, MAX_ID_BYTES)
            || !(0..=MAX_SAFE_INTEGER).contains(&ordinal)
            || text(item, "threadId")? != thread_id
        {
            return Err(Storage);
        }
        let kind = text(item, "type")?;
        // These variants do not need WireProjection.ts text/body rewriting.
        // Other variants (especially command/tool output) must never escape
        // here unprojected, even if the projection belongs to the owner.
        validate_turn_item(kind, item)?;
        match kind {
            "user_message" | "assistant_message" => {
                let message = text(item, "messageId")?;
                if !label(message, MAX_ID_BYTES) {
                    return Err(Storage);
                }
                text(item, "text")?;
                ordered_messages
                    .entry(message)
                    .and_modify(|prev: &mut i64| *prev = (*prev).min(ordinal))
                    .or_insert(ordinal);
            }
            "reasoning" | "proposed_plan" => {}
            "checkpoint" => {
                if item
                    .get("files")
                    .and_then(Value::as_array)
                    .is_none_or(|f| f.len() > 200)
                {
                    return Err(Storage);
                }
            }
            _ => return Err(Storage),
        }
        let run_id = match item.get("runId") {
            Some(Value::Null) => None,
            Some(Value::String(run_id)) => Some(run_id),
            _ => return Err(Storage),
        };
        if let Some(run_id) = run_id {
            let run = runs
                .iter()
                .find(|run| run.get("id").and_then(Value::as_str) == Some(run_id))
                .ok_or(Storage)?;
            let status = text(run, "status")?;
            if status == "rolled_back"
                || (kind == "user_message"
                    && item.get("inputIntent").and_then(Value::as_str) == Some("queued_turn")
                    && (status == "queued"
                        || (status == "cancelled"
                            && run.get("startedAt").is_none_or(Value::is_null))))
            {
                continue;
            }
        }
        visible.push(json!({
            "position": visible.len(),
            "visibility":"local", "sourceThreadId":thread_id, "sourceItemId":id,
            "item":item,
        }));
    }

    let response = match view {
        WorkspaceThreadView::Transcript => {
            // Row bytes are a lower bound for the original portable transcript
            // representation. With the much smaller local safety budget we
            // generally reject an unsupported export before the 50 MiB cap.
            let bytes = serde_json::to_vec(&visible).map_err(|_| Storage)?.len();
            if bytes > TRANSCRIPT_MAX_BYTES {
                return Err(TranscriptTooLarge);
            }
            json!({"threadId":thread_id,"title":title,"updatedAt":updated,"items":visible})
        }
        WorkspaceThreadView::Detail => {
            let mut sorted = Vec::new();
            for message in array(&projection, "messages")? {
                let id = text(message, "id")?;
                if text(message, "threadId")? != thread_id || !label(id, MAX_ID_BYTES) {
                    return Err(Storage);
                }
                let rank = ordered_messages
                    .get(id)
                    .copied()
                    .unwrap_or(MAX_SAFE_INTEGER);
                let time =
                    timestamp(text(message, "createdAt")?)?.unix_timestamp_nanos() / 1_000_000;
                sorted.push((rank, time, message.clone()));
            }
            sorted.sort_by_key(|(rank, time, _)| (*rank, *time));
            // Original localeCompare tie ordering is intentionally not
            // approximated by ASCII/SQLite binary collation.
            if sorted
                .windows(2)
                .any(|p| (p[0].0, p[0].1) == (p[1].0, p[1].1))
            {
                return Err(Storage);
            }
            if array(&projection, "checkpoints")?.iter().any(|c| {
                c.get("files")
                    .and_then(Value::as_array)
                    .is_none_or(|f| f.len() > 200)
            }) {
                return Err(Storage);
            }
            projection.insert(
                "messages".into(),
                json!(
                    sorted
                        .into_iter()
                        .map(|(_, _, item)| item)
                        .collect::<Vec<_>>()
                ),
            );
            projection.insert("thread".into(), thread);
            projection.insert("updatedAt".into(), json!(updated));
            projection.insert("visibleTurnItems".into(), json!(visible));
            let snapshot_sequence: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM main.orchestration_events
                 WHERE aggregate_kind='thread' AND application_event_version=2
                   AND stream_id=?1 COLLATE BINARY",
                [thread_id],
                |row| row.get(0),
            )?;
            if !(0..=MAX_SAFE_INTEGER).contains(&snapshot_sequence) {
                return Err(Storage);
            }
            json!({"snapshotSequence":snapshot_sequence,"projection":projection})
        }
    };
    if serde_json::to_vec(&response).map_err(|_| Storage)?.len() > MAX_WIRE_BYTES {
        return Err(Storage);
    }
    Ok(response)
}

const THREAD_REQUIRED: &str =
    "createdBy creationSource id projectId title providerInstanceId modelSelection runtimeMode
     interactionMode branch worktreePath activeProviderThreadId lineage forkedFrom createdAt updatedAt archivedAt deletedAt";
const THREAD_OPTIONAL: &str =
    "linkedPullRequest pullRequests branchPullRequest issues dismissedJiraIssueKeys historyOrigin
     linkOrigin delegatedFrom workflowRun handoff settledOverride settledAt unsettledAt snoozedUntil
     snoozedAt lastSnoozeWakeAt limitRecovery guestShare pinnedAt autoSettleDisabledAt pinOrderKey
     activeOrderKey tags toolOverrides lastVisitedAt opens titleRegeneration lastTitleRegeneration
     titleRenamed rollbackRequestId rollbackFailure rollbackUnrestored";

fn fields(value: &Value, required: &str, optional: &str) -> Read<()> {
    let object = value.as_object().ok_or(Storage)?;
    if required
        .split_whitespace()
        .any(|key| !object.contains_key(key))
        || object.keys().any(|key| {
            !required
                .split_whitespace()
                .chain(optional.split_whitespace())
                .any(|allowed| key == allowed)
        })
    {
        return Err(Storage);
    }
    Ok(())
}

fn non_null<'a>(object: &'a Value, key: &str) -> Option<&'a Value> {
    object.get(key).filter(|value| !value.is_null())
}

fn require_unset(row: &Value, keys: &str) -> Read<()> {
    if keys
        .split_whitespace()
        .any(|key| non_null(row, key).is_some())
    {
        return Err(Storage);
    }
    Ok(())
}

fn empty_if_present(row: &Value, key: &str) -> Read<()> {
    if non_null(row, key).is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty)) {
        return Err(Storage);
    }
    Ok(())
}

fn provider_ref_if_present(row: &Value, key: &str) -> Read<()> {
    if let Some(reference) = non_null(row, key) {
        fields(reference, "driver nativeId strength", "fingerprint ordinal")?;
    }
    Ok(())
}

fn known_checkpoint_files(row: &Value) -> Read<()> {
    for file in row.get("files").and_then(Value::as_array).ok_or(Storage)? {
        fields(file, "path kind additions deletions", "")?;
    }
    if let Some(totals) = non_null(row, "filesTotal") {
        fields(totals, "count additions deletions", "")?;
    }
    Ok(())
}

fn basic_model(model: &Value) -> Read<()> {
    fields(model, "instanceId model", "options")?;
    if !label(text(model, "instanceId")?, MAX_ID_BYTES)
        || !label(text(model, "model")?, MAX_ID_BYTES)
    {
        return Err(Storage);
    }
    if let Some(options) = model.get("options") {
        for option in options.as_array().ok_or(Storage)? {
            fields(option, "id value", "")?;
            text(option, "id")?;
            if !option["value"].is_string() && !option["value"].is_boolean() {
                return Err(Storage);
            }
        }
    }
    Ok(())
}

fn validate_record(key: &str, row: &Value, owner: &str) -> Read<()> {
    let (required, optional, owner_key) = match key {
        "runs" => (
            "id threadId ordinal providerInstanceId modelSelection providerThreadId userMessageId rootNodeId activeAttemptId status requestedAt startedAt completedAt checkpointId contextHandoffId",
            "queuePosition queueHeld explicitQueue steerWhenReadyRunId restartContinuationOfRunId manualContinuationOfRunId usageLimitContinuationOfRunId delegatedTaskId workStartedAt restartCancelledBackgroundWork sourcePlanRef delegatedCompletion workspacePreparation freshContext outputSchema output",
            Some("threadId"),
        ),
        "attempts" => (
            "id runId attemptOrdinal rootNodeId providerInstanceId providerThreadId providerTurnId reason status startedAt completedAt",
            "nativeThreadId startedModes",
            None,
        ),
        "nodes" => (
            "id threadId runId parentNodeId rootNodeId kind status countsForRun providerThreadId providerTurnId nativeItemRef runtimeRequestId checkpointScopeId startedAt completedAt",
            "",
            Some("threadId"),
        ),
        "providerThreads" => (
            "id driver providerInstanceId providerSessionId appThreadId ownerNodeId nativeThreadRef nativeConversationHeadRef status firstRunOrdinal lastRunOrdinal handoffIds forkedFrom createdAt updatedAt",
            "pendingBackgroundTasks contextUsage nativeMetadata goal",
            None,
        ),
        "providerTurns" => (
            "id providerThreadId nodeId runAttemptId nativeTurnRef ordinal status startedAt completedAt",
            "nativeThreadRef tokenUsage turnTokenUsage model promptDropped",
            None,
        ),
        "messages" => (
            "createdBy creationSource id threadId runId nodeId role text attachments streaming createdAt updatedAt",
            "notification scheduledTaskId followsThreadSelection senderThreadId linkedSender idleCompaction workflowScript context delegatedCompletion",
            Some("threadId"),
        ),
        "checkpointScopes" => (
            "id threadId runId nodeId parentScopeId providerThreadId kind ordinalWithinParent advancesAppRunCount cwd createdAt",
            "label repositoryPath",
            Some("threadId"),
        ),
        "checkpoints" => (
            "id threadId scopeId runId nodeId parentCheckpointId ordinalWithinScope appRunOrdinal ref status files capturedAt",
            "filesTotal",
            Some("threadId"),
        ),
        // Turn item fields depend on their variant; unsupported collection rows
        // are rejected immediately by the caller.
        _ => return Ok(()),
    };
    fields(row, required, optional)?;
    if !label(text(row, "id")?, MAX_ID_BYTES)
        || owner_key.is_some_and(|field| row.get(field).and_then(Value::as_str) != Some(owner))
    {
        return Err(Storage);
    }
    if key == "messages"
        && (!matches!(text(row, "role")?, "user" | "assistant" | "system")
            || row
                .get("attachments")
                .and_then(Value::as_array)
                .is_none_or(|a| !a.is_empty())
            || row.get("context").is_some_and(|v| !v.is_null()))
    {
        return Err(Storage);
    }
    if key == "providerThreads"
        && (!exact_nullable(row, "providerSessionId", None)
            || !exact_nullable(row, "appThreadId", Some(owner)))
    {
        return Err(Storage);
    }
    match key {
        "runs" => {
            basic_model(row.get("modelSelection").ok_or(Storage)?)?;
            require_unset(
                row,
                "contextHandoffId sourcePlanRef delegatedCompletion
                restartCancelledBackgroundWork outputSchema output",
            )?;
            if let Some(strategy) = non_null(row, "workspacePreparation") {
                fields(strategy, "type", "")?;
                if text(strategy, "type")? != "root" {
                    return Err(Storage);
                }
            }
        }
        "attempts" => {
            if let Some(modes) = non_null(row, "startedModes") {
                fields(modes, "runtimeMode interactionMode", "")?;
            }
        }
        "nodes" => {
            provider_ref_if_present(row, "nativeItemRef")?;
        }
        "providerThreads" => {
            provider_ref_if_present(row, "nativeThreadRef")?;
            provider_ref_if_present(row, "nativeConversationHeadRef")?;
            require_unset(row, "forkedFrom contextUsage nativeMetadata goal")?;
            empty_if_present(row, "handoffIds")?;
            empty_if_present(row, "pendingBackgroundTasks")?;
        }
        "providerTurns" => {
            provider_ref_if_present(row, "nativeTurnRef")?;
            provider_ref_if_present(row, "nativeThreadRef")?;
            require_unset(row, "tokenUsage turnTokenUsage")?;
        }
        "messages" => {
            require_unset(
                row,
                "notification context linkedSender idleCompaction delegatedCompletion",
            )?;
        }
        "checkpoints" => {
            known_checkpoint_files(row)?;
        }
        _ => {}
    }
    Ok(())
}

fn validate_turn_item(kind: &str, item: &Value) -> Read<()> {
    // Reuse the checked-in shape captured from the original schema; reject
    // unknown fields rather than exposing unencoded storage-only metadata.
    const FIELDS: &str = include_str!("../orch_engine/turn-items.tsv");
    let raw = FIELDS
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(tag, fields)| (tag == kind).then_some(fields))
        .ok_or(Storage)?;
    let properties = item.as_object().ok_or(Storage)?;
    if text(item, "type")? != kind
        || raw
            .split(',')
            .filter_map(|field| field.strip_suffix(":req"))
            .any(|name| !properties.contains_key(name))
        || properties.keys().any(|name| {
            name != "type"
                && !raw
                    .split(',')
                    .any(|field| field.split_once(':').is_some_and(|(key, _)| name == key))
        })
        || properties.get("context").is_some_and(|v| !v.is_null())
        || properties
            .get("attachments")
            .is_some_and(|v| !v.as_array().is_some_and(Vec::is_empty))
        || properties.get("linkedSender").is_some_and(|v| !v.is_null())
    {
        return Err(Storage);
    }
    timestamp(text(item, "updatedAt")?)?;
    require_unset(
        item,
        "deferredWork toolSurface toolIcon toolSource modelSwitch
        idleCompaction delivery senderThreadId scheduledTaskId",
    )?;
    provider_ref_if_present(item, "nativeItemRef")?;
    if kind == "checkpoint" {
        known_checkpoint_files(item)?;
    }
    Ok(())
}

fn array<'a>(projection: &'a Map<String, Value>, key: &str) -> Read<&'a [Value]> {
    projection
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or(Storage)
}

fn payloads(
    tx: &Transaction<'_>,
    select: &str,
    thread: &str,
    budget: &mut i64,
) -> Read<Vec<Value>> {
    let mut stmt = tx.prepare(select)?;
    let mut rows = stmt.query(params![thread, MAX_ROWS + 1, *budget])?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        if values.len() >= MAX_ROWS as usize {
            return Err(Storage);
        }
        let raw = row.get::<_, Option<String>>(0)?.ok_or(Storage)?;
        *budget -= i64::try_from(raw.len()).map_err(|_| Storage)?;
        if *budget < 0 {
            return Err(Storage);
        }
        values.push(as_object(&raw)?);
    }
    Ok(values)
}

type Vector = (&'static str, &'static str, &'static str, &'static str);
const OWNER: &str = "thread_id = ?1 COLLATE BINARY";
const VECTORS: &[Vector] = &[
    ("runs", "orchestration_v2_projection_runs", OWNER, "ordinal ASC"),
    ("attempts", "orchestration_v2_projection_run_attempts", OWNER, "run_id ASC, attempt_ordinal ASC"),
    ("nodes", "orchestration_v2_projection_nodes", OWNER, "COALESCE(started_at, ''), node_id ASC"),
    ("subagents", "orchestration_v2_projection_subagents", OWNER, "COALESCE(started_at, ''), subagent_id ASC"),
    ("providerThreads", "orchestration_v2_projection_provider_threads",
     "(thread_id = ?1 COLLATE BINARY OR owner_node_id IN
        (SELECT node_id FROM main.orchestration_v2_projection_nodes WHERE thread_id=?1 COLLATE BINARY))",
     "COALESCE(first_run_ordinal,0), provider_thread_id ASC"),
    ("providerTurns", "orchestration_v2_projection_provider_turns", OWNER, "provider_thread_id ASC, ordinal ASC"),
    ("runtimeRequests", "orchestration_v2_projection_runtime_requests", OWNER, "created_at ASC, runtime_request_id ASC"),
    ("messages", "orchestration_v2_projection_messages", OWNER, "created_at ASC, message_id ASC"),
    ("plans", "orchestration_v2_projection_plans", OWNER, "plan_id ASC"),
    ("turnItems", "orchestration_v2_projection_turn_items", OWNER, "ordinal ASC, turn_item_id ASC"),
    ("checkpointScopes", "orchestration_v2_projection_checkpoint_scopes", OWNER, "ordinal_within_parent ASC, scope_id ASC"),
    ("checkpoints", "orchestration_v2_projection_checkpoints", OWNER, "scope_id ASC, ordinal_within_scope ASC"),
    ("contextHandoffs", "orchestration_v2_projection_context_handoffs", OWNER, "rowid ASC"),
    ("contextTransfers", "orchestration_v2_projection_context_transfers",
     "(source_thread_id = ?1 COLLATE BINARY OR target_thread_id = ?1 COLLATE BINARY)", "rowid ASC"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_items_follow_pinned_fields_and_refuse_opaque_properties() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../fixtures/launch-thread.json"))
                .expect("checked launch history");
        for item in fixture["turnItems"]
            .as_array()
            .expect("launch history items")
        {
            let kind = item["type"].as_str().expect("declared variant");
            validate_turn_item(kind, item).expect("original ordinary text item shape");
            let mut opaque = item.clone();
            opaque["opaque_debug"] = json!(true);
            assert_eq!(validate_turn_item(kind, &opaque), Err(Storage));
        }
    }
}
