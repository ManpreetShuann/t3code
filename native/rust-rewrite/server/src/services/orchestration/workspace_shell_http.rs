//! Cold, untrimmed original HTTP shell for one corroborated workspace owner.
//! A single read-only SQLite transaction covers ownership, rows and cursor.
//! No live subscriptions, replay, repository enrichment or routes are mounted here.
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::Path,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OpenFlags, Transaction};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    super::{
        Lane,
        workspace::{HttpThreadProjectError, with_http_thread_project},
    },
    db::DATABASE_FILE,
    projects,
    shell::{PROJECTION_SCHEMA_VERSION, ShellQuery, read_shell_snapshot},
};

const MAX_THREADS: usize = 512;
const MAX_DB_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
const MAX_WIRE_BYTES: usize = 8 * 1024 * 1024;
const MAX_SAFE_SEQUENCE: i64 = 9_007_199_254_740_991;
static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum WorkspaceShellReadError {
    MissingWorkspace,
    Storage,
}

use WorkspaceShellReadError::{MissingWorkspace, Storage};
type Read<T> = Result<T, WorkspaceShellReadError>;

impl From<rusqlite::Error> for WorkspaceShellReadError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

pub(crate) async fn read_workspace_shell(lane: &Lane) -> Read<Value> {
    let permit = READERS.try_acquire().map_err(|_| Storage)?;
    let database = lane.state_dir.join(DATABASE_FILE);
    let root = lane.workspace_root.clone();
    with_http_thread_project(&lane.state_dir, &lane.workspace_root, move |project_id| {
        let _permit = permit;
        read_database(&database, &root, &project_id)
    })
    .await
    .map_err(|error| match error {
        HttpThreadProjectError::Missing => MissingWorkspace,
        HttpThreadProjectError::Unavailable => Storage,
    })?
}

fn read_database(database: &Path, root: &Path, project_id: &str) -> Read<Value> {
    let before = match database.symlink_metadata() {
        Ok(meta) if meta.is_file() && (1..=MAX_DB_BYTES).contains(&meta.len()) => meta,
        Ok(_) => return Err(Storage),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(MissingWorkspace),
        Err(_) => return Err(Storage),
    };
    let mut connection = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    if !connection.is_readonly(rusqlite::MAIN_DB)? {
        return Err(Storage);
    }
    connection.busy_timeout(Duration::from_millis(150))?;
    connection.pragma_update(None, "trusted_schema", false)?;
    connection.pragma_update(None, "query_only", true)?;
    let tx = connection.transaction()?;
    let response = read_in(&tx, root, project_id)?;
    tx.commit()?;
    let after = database.symlink_metadata().map_err(|_| Storage)?;
    if !after.is_file() || (after.dev(), after.ino()) != (before.dev(), before.ino()) {
        return Err(Storage);
    }
    Ok(response)
}

fn read_in(tx: &Transaction<'_>, root: &Path, project_id: &str) -> Read<Value> {
    assert_tables(tx)?;
    let root = root.to_str().ok_or(Storage)?;
    let project = read_project(tx, root, project_id)?;
    let active = read_threads(tx, project_id)?;

    // The original cursor covers all projects (including old versions) and all
    // V2 thread events. Refuse mixed/unowned/orphan streams, rather than
    // returning a filtered view with a foreign or misleading global cursor.
    let foreign: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM main.orchestration_events e
            WHERE (e.aggregate_kind='project' AND e.stream_id IS NOT ?1 COLLATE BINARY)
               OR (e.aggregate_kind='thread' AND e.application_event_version=2
                   AND NOT EXISTS (SELECT 1 FROM main.orchestration_v2_projection_threads t
                     WHERE t.thread_id=e.stream_id COLLATE BINARY AND t.project_id=?1 COLLATE BINARY))
         )",
        [project_id],
        |row| row.get(0),
    )?;
    if foreign {
        return Err(Storage);
    }
    let cursor: i64 = tx.query_row(
        "SELECT COALESCE(MAX(sequence),0) FROM main.orchestration_events
         INDEXED BY idx_orchestration_events_application_high_water
         WHERE aggregate_kind='project' OR (application_event_version=2 AND aggregate_kind='thread')",
        [],
        |row| row.get(0),
    )?;
    if !(0..=MAX_SAFE_SEQUENCE).contains(&cursor) {
        return Err(Storage);
    }

    let snapshot = read_shell_snapshot(
        tx,
        &ShellQuery {
            location: Some("active"),
            project_id: Some(project_id.to_owned()),
            ..ShellQuery::default()
        },
    )
    .map_err(|_| Storage)?;
    let actual = snapshot
        .threads
        .iter()
        .map(|row| {
            let id = row.get("id").and_then(Value::as_str).ok_or(Storage)?;
            if row["projectId"] != project_id
                || row.get("archivedAt") != Some(&Value::Null)
                || row.get("deletedAt") != Some(&Value::Null)
                || row.get("forkedFrom") != Some(&Value::Null)
                || row.get("worktreePath") != Some(&Value::Null)
                || row.get("pendingRuntimeRequest") != Some(&Value::Null)
                || ["itemCount", "visibleItemCount"].iter().any(|key| {
                    !row[*key]
                        .as_i64()
                        .is_some_and(|count| (0..=MAX_SAFE_SEQUENCE).contains(&count))
                })
                || ["latestUserMessageAt", "latestUserAuthoredMessageAt"]
                    .iter()
                    .any(|key| !row[*key].is_null() && !date(&row[*key]))
            {
                return Err(Storage);
            }
            Ok(id)
        })
        .collect::<Read<BTreeSet<_>>>()?;
    if !snapshot.archived_threads.is_empty()
        || actual.len() != snapshot.threads.len()
        || !actual.into_iter().eq(active.iter().map(String::as_str))
    {
        return Err(Storage);
    }

    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(
        serde_json::to_vec(&json!([project_id, null])).map_err(|_| Storage)?,
    ));
    let result = json!({
        "schemaVersion": PROJECTION_SCHEMA_VERSION,
        "snapshotSequence": cursor,
        "projects": [project],
        "projectIdentities": digest,
        "threads": snapshot.threads,
        "archivedThreads": [],
    });
    if serde_json::to_vec(&result).map_err(|_| Storage)?.len() > MAX_WIRE_BYTES {
        return Err(Storage);
    }
    Ok(result)
}

fn assert_tables(tx: &Transaction<'_>) -> Read<()> {
    for table in [
        "projection_projects",
        "orchestration_events",
        "orchestration_v2_projection_threads",
        "orchestration_v2_projection_messages",
        "orchestration_v2_projection_plans",
        "orchestration_v2_projection_provider_session_bindings",
        "orchestration_v2_projection_provider_sessions",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_runtime_requests",
        "orchestration_v2_projection_subagents",
        "orchestration_v2_projection_thread_item_counts",
        "orchestration_v2_projection_turn_item_counts",
        "orchestration_v2_projection_turn_items",
    ] {
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_list
             WHERE schema='main' AND name=?1 AND type='table')",
            [table],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Storage);
        }
    }
    Ok(())
}

fn read_project(tx: &Transaction<'_>, root: &str, id: &str) -> Read<Value> {
    let mut query = tx.prepare(
        "SELECT project_id,title,workspace_root,has_custom_title,
                default_model_selection_json,default_thread_env_mode,auto_pull,
                favicon_path,project_icon_json,scripts_json,tracked_folders_json,
                pinned_at,archived_at,created_at,updated_at
         FROM main.projection_projects
         WHERE deleted_at IS NULL LIMIT 2",
    )?;
    let mut rows = query.query([])?;
    let Some(row) = rows.next()? else {
        return Err(MissingWorkspace);
    };
    if row.get_ref(0)?.as_str().ok() != Some(id)
        || row.get_ref(2)?.as_str().ok() != Some(root)
        || row.get::<_, Option<String>>(12)?.is_some()
    {
        return Err(MissingWorkspace);
    }
    for column in 0..15 {
        if let rusqlite::types::ValueRef::Text(text) = row.get_ref(column)?
            && text.len() > MAX_PAYLOAD_BYTES
        {
            return Err(Storage);
        }
    }
    let custom = row.get::<_, i64>(3)? == 1;
    let mut project = projects::project(row).map_err(|_| Storage)?;
    let object = project.as_object_mut().ok_or(Storage)?;
    object.remove("deletedAt");
    object.insert("hasCustomTitle".into(), Value::Bool(custom));
    if rows.next()?.is_some() {
        return Err(Storage);
    }
    Ok(project)
}

struct Lineage {
    root: String,
    parent: Option<String>,
}

fn read_threads(tx: &Transaction<'_>, project: &str) -> Read<BTreeSet<String>> {
    let mut query = tx.prepare(
        "SELECT thread_id,project_id,title,provider_instance_id,runtime_mode,
                interaction_mode,created_at,updated_at,archived_at,deleted_at,
                CASE WHEN length(CAST(payload_json AS BLOB))<=?1 THEN payload_json END,
                fork_run_ids_json IS NOT NULL, active_provider_thread_id IS NOT NULL
         FROM main.orchestration_v2_projection_threads ORDER BY thread_id LIMIT ?2",
    )?;
    let mut rows = query.query([MAX_PAYLOAD_BYTES as i64, (MAX_THREADS + 1) as i64])?;
    let mut active = BTreeSet::new();
    let mut lineage = BTreeMap::new();
    let mut total = 0;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        let id: String = row.get(0)?;
        if count > MAX_THREADS || !label(&id) || row.get_ref(1)?.as_str().ok() != Some(project) {
            return Err(Storage);
        }
        if row.get::<_, Option<String>>(9)?.is_some() {
            continue;
        }
        let raw: String = row.get(10)?;
        total += raw.len();
        if total > MAX_WIRE_BYTES || row.get::<_, bool>(11)? || row.get::<_, bool>(12)? {
            return Err(Storage);
        }
        let value: Value = serde_json::from_str(&raw).map_err(|_| Storage)?;
        for (column, key) in [
            (0, "id"),
            (1, "projectId"),
            (2, "title"),
            (3, "providerInstanceId"),
            (4, "runtimeMode"),
            (5, "interactionMode"),
            (6, "createdAt"),
            (7, "updatedAt"),
        ] {
            if row.get_ref(column)?.as_str().ok() != Some(text(&value, key)?) {
                return Err(Storage);
            }
        }
        let archived: Option<String> = row.get(8)?;
        if value.get("archivedAt") != Some(&json!(archived))
            || [
                "deletedAt",
                "forkedFrom",
                "activeProviderThreadId",
                "worktreePath",
            ]
            .iter()
            .any(|key| value.get(key) != Some(&Value::Null))
        {
            return Err(Storage);
        }
        lineage.insert(id.clone(), validate_payload(&value)?);
        if archived.is_none() {
            active.insert(id);
        }
    }
    for (id, entry) in &lineage {
        let mut seen = BTreeSet::new();
        let mut cursor = id.as_str();
        loop {
            let step = lineage.get(cursor).ok_or(Storage)?;
            if !seen.insert(cursor) || step.root != entry.root {
                return Err(Storage);
            }
            if let Some(parent) = step.parent.as_deref() {
                cursor = parent;
            } else if cursor == entry.root {
                break;
            } else {
                return Err(Storage);
            }
        }
    }

    // The existing shell reducer intentionally leaves background work empty.
    // Refuse those and unproven cross-reference-bearing state rather than
    // reporting a thread as settled or forwarding any of its structured links.
    for table in [
        "orchestration_v2_projection_provider_session_bindings",
        "orchestration_v2_projection_provider_sessions",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_runtime_requests",
        "orchestration_v2_projection_subagents",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_plans",
    ] {
        if tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM main.{table})"),
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Storage);
        }
    }
    // Only cold local text can reach this reducer. The application shell
    // may read message timestamps and item counts; verify their exact owners.
    for table in [
        "orchestration_v2_projection_turn_items",
        "orchestration_v2_projection_messages",
        "orchestration_v2_projection_thread_item_counts",
        "orchestration_v2_projection_turn_item_counts",
    ] {
        if tx.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM main.{table} child
             WHERE NOT EXISTS(SELECT 1 FROM main.orchestration_v2_projection_threads t
               WHERE t.thread_id=child.thread_id COLLATE BINARY AND t.project_id=?1 COLLATE BINARY))"),
            [project],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Storage);
        }
    }
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.orchestration_v2_projection_turn_items
         WHERE type NOT IN ('user_message','assistant_message')
           OR status IS NOT 'completed' OR run_id IS NOT NULL OR provider_thread_id IS NOT NULL)",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Err(Storage);
    }
    let unsupported_message: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.orchestration_v2_projection_messages
         WHERE role NOT IN ('user','assistant') OR streaming IS NOT 0 OR run_id IS NOT NULL
           OR node_id IS NOT NULL OR length(CAST(payload_json AS BLOB))>?1
           OR NOT json_valid(payload_json)
           OR json_extract(payload_json,'$.role') IS NOT role
           OR json_extract(payload_json,'$.threadId') IS NOT thread_id
           OR json_extract(payload_json,'$.updatedAt') IS NOT updated_at)",
        [MAX_PAYLOAD_BYTES as i64],
        |row| row.get(0),
    )?;
    if unsupported_message {
        return Err(Storage);
    }
    Ok(active)
}

fn label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn text<'a>(value: &'a Value, key: &str) -> Read<&'a str> {
    value.get(key).and_then(Value::as_str).ok_or(Storage)
}

fn date(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.parse::<jiff::Timestamp>().is_ok())
}

fn validate_payload(thread: &Value) -> Read<Lineage> {
    use Value::Null;
    if !matches!(text(thread, "createdBy")?, "user" | "agent" | "system")
        || !matches!(
            text(thread, "creationSource")?,
            "web" | "mobile" | "mcp" | "provider" | "server"
        )
        || !matches!(
            text(thread, "runtimeMode")?,
            "approval-required" | "auto-accept-edits" | "auto" | "full-access"
        )
        || !matches!(text(thread, "interactionMode")?, "default" | "plan")
        || !label(text(thread, "providerInstanceId")?)
        || !date(&thread["createdAt"])
        || !date(&thread["updatedAt"])
        || !matches!(
            thread.get("settledOverride"),
            Some(Null) | Some(Value::String(_))
        )
        || !matches!(
            thread["settledOverride"].as_str(),
            None | Some("settled" | "active")
        )
        || thread.get("settledAt").is_none()
        || thread.get("branch") != Some(&Null)
    {
        return Err(Storage);
    }
    for key in [
        "archivedAt",
        "settledAt",
        "unsettledAt",
        "snoozedUntil",
        "snoozedAt",
        "pinnedAt",
        "autoSettleDisabledAt",
        "lastVisitedAt",
    ] {
        if let Some(value) = thread.get(key)
            && !value.is_null()
            && !date(value)
        {
            return Err(Storage);
        }
    }
    for key in ["pinOrderKey", "activeOrderKey"] {
        if let Some(value) = thread.get(key)
            && !value.is_null()
            && !value.as_str().is_some_and(label)
        {
            return Err(Storage);
        }
    }
    for key in [
        "linkedPullRequest",
        "branchPullRequest",
        "linkOrigin",
        "delegatedFrom",
        "workflowRun",
        "handoff",
        "toolOverrides",
        "opens",
        "titleRegeneration",
        "lastTitleRegeneration",
        "limitRecovery",
        "guestShare",
    ] {
        if thread.get(key).is_some_and(|value| !value.is_null()) {
            return Err(Storage);
        }
        // These optional fields are not nullable in the original contract;
        // the existing shell reducer forwards them verbatim if present.
        if matches!(
            key,
            "linkOrigin" | "delegatedFrom" | "workflowRun" | "handoff" | "toolOverrides"
        ) && thread.get(key).is_some()
        {
            return Err(Storage);
        }
    }
    for key in ["pullRequests", "issues", "tags"] {
        if thread
            .get(key)
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
        {
            return Err(Storage);
        }
    }
    if thread
        .get("historyOrigin")
        .is_some_and(|v| !matches!(v.as_str(), Some("native" | "v1_import")))
    {
        return Err(Storage);
    }
    let model = thread["modelSelection"].as_object().ok_or(Storage)?;
    if model.len() != 2
        || model.get("instanceId") != thread.get("providerInstanceId")
        || !model
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(label)
    {
        return Err(Storage);
    }

    let lineage = &thread["lineage"];
    let fields = lineage.as_object().ok_or(Storage)?;
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "parentThreadId"
                | "relationshipToParent"
                | "rootThreadId"
                | "sideChat"
                | "workflowStep"
        )
    }) || fields.get("sideChat").is_some_and(|v| !v.is_boolean())
        || fields
            .get("workflowStep")
            .is_some_and(|v| v.as_bool() != Some(false))
    {
        return Err(Storage);
    }
    let parent = match (
        lineage.get("parentThreadId"),
        lineage.get("relationshipToParent"),
    ) {
        (Some(Null), Some(Null)) => None,
        (Some(parent), Some(rel)) if matches!(rel.as_str(), Some("subagent" | "fork")) => Some(
            parent
                .as_str()
                .filter(|id| label(id))
                .ok_or(Storage)?
                .to_owned(),
        ),
        _ => return Err(Storage),
    };
    let root = text(lineage, "rootThreadId")?;
    if !label(root) {
        return Err(Storage);
    }
    Ok(Lineage {
        root: root.to_owned(),
        parent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn original_workspace_shell_keeps_children_and_project_highwater_without_foreign_rows() {
        let mut sql = Connection::open_in_memory().unwrap();
        for ddl in include_str!("schema.sql").split("\n--;\n") {
            sql.execute_batch(ddl).unwrap();
        }
        let tx = sql.transaction().unwrap();
        let fixture: Value =
            serde_json::from_str(include_str!("../../../fixtures/launch-thread.json")).unwrap();
        let root = "/generated/workspace";
        let project = fixture["thread"]["projectId"].as_str().unwrap();
        let fixture_id = fixture["thread"]["id"].as_str().unwrap();
        let now = fixture["thread"]["updatedAt"].as_str().unwrap();
        tx.execute(
            "INSERT INTO projection_projects
            (project_id, title, workspace_root, scripts_json, created_at, updated_at, has_custom_title)
            VALUES(?1,'Saved project',?2,'[]',?3,?3,1)",
            params![project, root, now],
        )
        .unwrap();
        for (id, parent, archived) in [
            (fixture_id, None, None),
            ("owned-child", Some(fixture_id), None),
            ("owned-archive", None, Some(now)),
        ] {
            let mut thread = fixture["thread"].clone();
            thread["id"] = json!(id);
            thread["archivedAt"] = json!(archived);
            thread["lineage"] = json!({
                "parentThreadId": parent,
                "relationshipToParent": parent.map(|_| "subagent"),
                "rootThreadId": parent.unwrap_or(id),
            });
            tx.execute(
                "INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                 created_at,updated_at,archived_at,payload_json,provider_instance_id)
                VALUES(?1,?2,?3,'codex','full-access','default',?4,?5,?6,?7,'codex')",
                params![
                    id,
                    project,
                    thread["title"].as_str().unwrap(),
                    thread["createdAt"].as_str().unwrap(),
                    now,
                    archived,
                    thread.to_string()
                ],
            )
            .unwrap();
        }
        for (event_id, kind, stream, version) in [
            ("chat", "thread", fixture_id, 2),
            ("project", "project", project, 1),
            ("prior-version", "thread", "not-application", 1),
        ] {
            tx.execute(
                "INSERT INTO orchestration_events
                 (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,
                  actor_kind,payload_json,metadata_json,application_event_version)
                 VALUES(?1,?2,?3,0,'fixture',?4,'system','{}','{}',?5)",
                params![event_id, kind, stream, now, version],
            )
            .unwrap();
        }
        let result = read_in(&tx, Path::new(root), project).unwrap();
        assert_eq!(result["snapshotSequence"], 2);
        assert_eq!(result["projects"][0]["hasCustomTitle"], true);
        assert_eq!(result["archivedThreads"], json!([]));
        assert_eq!(result["threads"].as_array().unwrap().len(), 2);
        assert!(
            result["threads"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == "owned-child")
        );
        assert_eq!(
            read_in(&tx, Path::new("/foreign"), project),
            Err(MissingWorkspace)
        );
        tx.execute(
            "UPDATE orchestration_events SET application_event_version=2 WHERE event_id='prior-version'",
            [],
        )
        .unwrap();
        assert_eq!(read_in(&tx, Path::new(root), project), Err(Storage));
        tx.execute(
            "DELETE FROM orchestration_events WHERE event_id='prior-version'",
            [],
        )
        .unwrap();
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET payload_json=json_set(payload_json,'$.lineage.parentThreadId','foreign')
             WHERE thread_id='owned-child'",
            [],
        )
        .unwrap();
        assert_eq!(read_in(&tx, Path::new(root), project), Err(Storage));
    }
}
