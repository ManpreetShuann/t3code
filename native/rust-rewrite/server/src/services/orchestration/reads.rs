//! The read methods that answer from the projection tables directly:
//! titles, link metadata, worktree ids, the thread family, the archived
//! shell, older settled threads, one turn item and a workflow script.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Map, Value, json};

use super::db::Stored;
use super::shell::{
    PROJECTION_SCHEMA_VERSION, ShellQuery, id_list, read_shell_snapshot, text as field,
};

/// `THREAD_HISTORY_SNAPSHOT_ROW_LIMIT`: how many turn items a compatibility
/// snapshot carries, so a pre-pagination client cannot ask for everything.
pub const SNAPSHOT_ROW_LIMIT: i64 = 400;

/// `getThreadTitles`: the titles of the threads that exist, archived ones
/// included. Deleted and unknown ids are absent.
pub fn thread_titles(sql: &Connection, thread_ids: &[String]) -> Stored<Value> {
    let mut titles = Map::new();
    if thread_ids.is_empty() {
        return Ok(Value::Object(titles));
    }
    let mut statement = sql.prepare(
        "SELECT thread_id, title
         FROM orchestration_v2_projection_threads
         WHERE deleted_at IS NULL
           AND thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map([id_list(thread_ids)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, title) in rows {
        titles.insert(thread_id, Value::String(title));
    }
    Ok(Value::Object(titles))
}

/// `getThreadLinkMetadata`.
pub fn thread_link_metadata(sql: &Connection, thread_ids: &[String]) -> Stored<Value> {
    let mut metadata = Map::new();
    if thread_ids.is_empty() {
        return Ok(Value::Object(metadata));
    }
    let mut statement = sql.prepare(
        "SELECT thread_id, title, project_id
         FROM orchestration_v2_projection_threads
         WHERE deleted_at IS NULL
           AND thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map([id_list(thread_ids)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, title, project_id) in rows {
        metadata.insert(thread_id, json!({"title": title, "projectId": project_id}));
    }
    Ok(Value::Object(metadata))
}

/// `getThreadFamily`: the active threads that share the requested thread's
/// root, in any run state. An unknown thread has an empty family.
pub fn thread_family(sql: &Connection, thread_id: &str, sequence: i64) -> Stored<Value> {
    let snapshot = read_shell_snapshot(
        sql,
        &ShellQuery {
            location: Some("active"),
            family_of: Some(thread_id.to_owned()),
            ..ShellQuery::default()
        },
    )?;
    Ok(json!({
        "snapshotSequence": sequence,
        "threads": snapshot.threads,
    }))
}

/// `getWorktreeThreadIds`: the active threads on a worktree path, including
/// subagent children a shell may leave out.
pub fn worktree_thread_ids(sql: &Connection, worktree_path: &str) -> Stored<Value> {
    let snapshot = read_shell_snapshot(
        sql,
        &ShellQuery {
            location: Some("active"),
            worktree_path: Some(worktree_path.to_owned()),
            ..ShellQuery::default()
        },
    )?;
    let ids: Vec<Value> = snapshot
        .threads
        .iter()
        .filter_map(|thread| thread.get("id").cloned())
        .collect();
    Ok(json!({"threadIds": ids}))
}

/// `getArchivedShellSnapshot`.
pub fn archived_shell_snapshot(sql: &Connection, sequence: i64) -> Stored<Value> {
    let snapshot = read_shell_snapshot(
        sql,
        &ShellQuery {
            location: Some("archive"),
            listed_only: true,
            ..ShellQuery::default()
        },
    )?;
    Ok(json!({
        "schemaVersion": PROJECTION_SCHEMA_VERSION,
        "snapshotSequence": sequence,
        "projects": project_shells(sql)?,
        "threads": snapshot.archived_threads,
    }))
}

/// `ProjectStoreV2.listShells` with `toShell`. Gap: `enrichProjectShells`,
/// which fills `repositoryIdentity` and resolves a project icon from the
/// workspace, is not ported; `toShell`'s own `null` stands.
pub fn project_shells(sql: &Connection) -> Stored<Vec<Value>> {
    let mut statement = sql.prepare(
        "SELECT project_id, title, has_custom_title, workspace_root,
                default_model_selection_json, default_thread_env_mode, auto_pull,
                favicon_path, project_icon_json, scripts_json, tracked_folders_json,
                pinned_at, archived_at, created_at, updated_at
         FROM projection_projects
         WHERE deleted_at IS NULL
         ORDER BY created_at ASC, project_id ASC",
    )?;
    let shells = statement
        .query_map([], |row| {
            let json_column = |index: usize| -> rusqlite::Result<Value> {
                Ok(row
                    .get::<_, Option<String>>(index)?
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .unwrap_or(Value::Null))
            };
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "title": row.get::<_, String>(1)?,
                "hasCustomTitle": row.get::<_, i64>(2)? == 1,
                "workspaceRoot": row.get::<_, String>(3)?,
                "repositoryIdentity": Value::Null,
                "defaultModelSelection": json_column(4)?,
                "defaultThreadEnvMode": row.get::<_, Option<String>>(5)?,
                "autoPull": row.get::<_, i64>(6)? == 1,
                "faviconPath": row.get::<_, Option<String>>(7)?,
                "projectIcon": json_column(8)?,
                "scripts": array_or_empty(json_column(9)?),
                "trackedFolders": array_or_empty(json_column(10)?),
                "pinnedAt": row.get::<_, Option<String>>(11)?,
                "archivedAt": row.get::<_, Option<String>>(12)?,
                "createdAt": row.get::<_, String>(13)?,
                "updatedAt": row.get::<_, String>(14)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(shells)
}

fn array_or_empty(value: Value) -> Value {
    if value.is_array() { value } else { json!([]) }
}

/// Where a page of older settled threads starts.
pub struct OlderSettledCursor<'a> {
    pub settled_at: &'a str,
    pub thread_id: Option<&'a str>,
    pub project_ids: Option<&'a [String]>,
    pub limit: i64,
}

/// `getOlderSettledThreads`: `listOlderSettledThreads` then the shell rows
/// for the ids it returned, in the page's own order.
pub fn older_settled_threads(
    sql: &Connection,
    cursor: &OlderSettledCursor<'_>,
    sequence: i64,
) -> Stored<Value> {
    // ISO strings in one format, so string order is time order.
    let older = format!(
        "SELECT t.thread_id, t.project_id,
           json_extract(t.payload_json, '$.settledAt') AS settled_at
         FROM orchestration_v2_projection_threads t
         WHERE t.deleted_at IS NULL
           AND t.archived_at IS NULL
           AND json_extract(t.payload_json, '$.lineage.relationshipToParent') IS NOT 'subagent'
           AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1
           AND json_type(t.payload_json, '$.delegatedFrom') IS NOT 'object'
           AND json_extract(t.payload_json, '$.settledOverride') = 'settled'
           AND json_extract(t.payload_json, '$.settledAt') IS NOT NULL{projects}",
        projects = match cursor.project_ids {
            None => String::new(),
            Some(_) => " AND t.project_id IN (SELECT value FROM json_each(?3))".to_owned(),
        },
    );
    // A cursor without an id is strict.
    let below = match cursor.thread_id {
        None => "older.settled_at < ?1".to_owned(),
        Some(_) => "(older.settled_at < ?1
              OR (older.settled_at = ?1 AND older.thread_id > ?2))"
            .to_owned(),
    };
    let bind = |statement: &mut rusqlite::Statement<'_>| -> rusqlite::Result<()> {
        statement.raw_bind_parameter(1, cursor.settled_at)?;
        if let Some(thread_id) = cursor.thread_id {
            statement.raw_bind_parameter(2, thread_id)?;
        }
        if let Some(project_ids) = cursor.project_ids {
            statement.raw_bind_parameter(3, id_list(project_ids))?;
        }
        Ok(())
    };

    let mut page_ids: Vec<String> = Vec::new();
    let mut counts: Vec<Value> = Vec::new();
    if cursor.limit == 0 {
        // `limit: 0` reads only the counts.
        let statement = format!(
            "WITH older AS ({older})
             SELECT older.project_id, COUNT(*) AS count FROM older
             WHERE {below}
             GROUP BY older.project_id"
        );
        let mut prepared = sql.prepare(&statement)?;
        bind(&mut prepared)?;
        let mut rows = prepared.raw_query();
        while let Some(row) = rows.next()? {
            counts.push(json!({
                "projectId": row.get::<_, String>(0)?,
                "count": row.get::<_, i64>(1)?,
            }));
        }
    } else {
        let statement = format!(
            "WITH older AS ({older})
             SELECT older.thread_id FROM older
             WHERE {below}
             ORDER BY older.settled_at DESC, older.thread_id ASC
             LIMIT {limit}",
            limit = cursor.limit,
        );
        let mut prepared = sql.prepare(&statement)?;
        bind(&mut prepared)?;
        let mut rows = prepared.raw_query();
        while let Some(row) = rows.next()? {
            page_ids.push(row.get::<_, String>(0)?);
        }
    }

    let mut threads: Vec<Value> = Vec::new();
    if !page_ids.is_empty() {
        let snapshot = read_shell_snapshot(
            sql,
            &ShellQuery {
                location: Some("active"),
                thread_ids: Some(page_ids.clone()),
                ..ShellQuery::default()
            },
        )?;
        // The page's order is the cursor's, not the shell read's.
        let mut by_id: BTreeMap<String, Value> = snapshot
            .threads
            .into_iter()
            .filter_map(|thread| field(&thread, "id").map(|id| (id, thread)))
            .collect();
        threads = page_ids.iter().filter_map(|id| by_id.remove(id)).collect();
    }
    Ok(json!({
        "snapshotSequence": sequence,
        "threads": threads,
        "counts": counts,
    }))
}

/// `getTurnItem`.
pub fn turn_item(sql: &Connection, thread_id: &str, item_id: &str) -> Stored<Value> {
    let payload: Option<String> = sql
        .query_row(
            "SELECT payload_json
             FROM orchestration_v2_projection_turn_items
             WHERE turn_item_id = ?1 AND thread_id = ?2",
            [item_id, thread_id],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    let Some(item) = payload.and_then(|text| serde_json::from_str::<Value>(&text).ok()) else {
        return Ok(json!({"item": Value::Null}));
    };
    Ok(json!({"item": with_repaired_notification_detail(sql, thread_id, item)?}))
}

/// The legacy command notice carries no command id, so the original finds the
/// command by its summary's truncated prefix. A unique prefix within the same
/// run is enough.
fn with_repaired_notification_detail(
    sql: &Connection,
    thread_id: &str,
    item: Value,
) -> Stored<Value> {
    let needs_detail = field(&item, "type").as_deref() == Some("notification")
        && field(&item, "detail").is_none_or(|detail| super::decode::js_trim(&detail).is_empty())
        && item.get("runId").is_some_and(|run| !run.is_null());
    if !needs_detail {
        return Ok(item);
    }
    let Some(prefix) = truncated_command_notification_prefix(&item) else {
        return Ok(item);
    };
    let mut statement = sql.prepare(
        "SELECT DISTINCT trim(json_extract(payload_json, '$.input'), ?1) AS command
         FROM orchestration_v2_projection_turn_items
         WHERE thread_id = ?2 AND run_id = ?3
           AND ordinal < ?4 AND type = 'command_execution'
           AND provider_thread_id IS ?5
           AND substr(ltrim(json_extract(payload_json, '$.input'), ?1), 1, length(?6)) = ?6
         LIMIT 2",
    )?;
    let commands = statement
        .query_map(
            rusqlite::params![
                super::shell::JAVASCRIPT_TRIM_WHITESPACE,
                thread_id,
                field(&item, "runId"),
                item.get("ordinal").and_then(Value::as_i64).unwrap_or(0),
                field(&item, "providerThreadId"),
                prefix,
            ],
            |row| row.get::<_, Option<String>>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let [Some(command)] = commands.as_slice() else {
        return Ok(item);
    };
    let mut repaired = item;
    if let Some(map) = repaired.as_object_mut() {
        map.insert("detail".to_owned(), Value::String(command.clone()));
    }
    Ok(repaired)
}

/// `truncatedCommandNotificationPrefix`: the command of the single-command
/// summary `backgroundWorkNotification` writes.
fn truncated_command_notification_prefix(item: &Value) -> Option<String> {
    let notification = item.get("notification").unwrap_or(item);
    let source_kind = notification
        .get("source")
        .and_then(|source| source.get("kind"))
        .and_then(Value::as_str)?;
    if source_kind != "command" {
        return None;
    }
    // /^Command "(.+)…" (?:finished|failed|was stopped|updated)( \(exit -?\d+\))?$/u
    let summary = field(notification, "summary")?;
    let body = summary.strip_prefix("Command \"")?;
    let (command, rest) = body.rsplit_once("…\" ")?;
    let rest = match rest.strip_suffix(')') {
        None => rest,
        Some(head) => {
            let (before, exit) = head.rsplit_once(" (exit ")?;
            let digits = exit.strip_prefix('-').unwrap_or(exit);
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            before
        }
    };
    if !matches!(rest, "finished" | "failed" | "was stopped" | "updated") || command.is_empty() {
        return None;
    }
    Some(command.to_owned())
}

/// Why a workflow script could not be read, in the original's reasons.
pub struct WorkflowFileError {
    pub reason: &'static str,
    pub path: String,
}

const SCRIPT_BYTE_CAP: usize = 256 * 1024;

/// `readWorkflowScript`, which is `readContainedWorkflowFile` with the `.js`
/// extension and a 256 KiB cap. `configDir` is `CLAUDE_CONFIG_DIR`.
pub fn workflow_script(
    script_path: &str,
    home: &Path,
    config_dir: Option<&str>,
) -> Result<Value, WorkflowFileError> {
    let requested = Path::new(script_path);
    let fail = |reason: &'static str, path: &Path| WorkflowFileError {
        reason,
        path: path.to_string_lossy().into_owned(),
    };
    if !requested.is_absolute() || requested.extension().is_none_or(|ext| ext != "js") {
        return Err(fail("invalid-path", requested));
    }
    let root = config_dir
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| home.join(".claude"), PathBuf::from)
        .join("projects");
    let root = root
        .canonicalize()
        .map_err(|_| fail("root-unavailable", requested))?;
    // Resolve the file itself; a contained directory can still hold an
    // escaping symlink.
    let resolved = requested
        .canonicalize()
        .map_err(|_| fail("not-found", requested))?;
    if resolved != root && !resolved.starts_with(&root) {
        return Err(fail("outside-root", &resolved));
    }
    if resolved.extension().is_none_or(|ext| ext != "js") {
        return Err(fail("not-js", &resolved));
    }
    let opened = std::fs::File::open(&resolved).map_err(|_| fail("read-failed", &resolved))?;
    let stat = opened
        .metadata()
        .map_err(|_| fail("read-failed", &resolved))?;
    if !stat.is_file() {
        return Err(fail("not-regular-file", &resolved));
    }
    // An inode check catches a leaf swap; the 0700 root restricts an
    // intermediate directory swap to our own uid.
    let on_path =
        std::fs::symlink_metadata(&resolved).map_err(|_| fail("read-failed", &resolved))?;
    if !same_file(&stat, &on_path) {
        return Err(fail("changed-during-read", &resolved));
    }
    let size = usize::try_from(stat.len()).unwrap_or(usize::MAX);
    let wanted = size.min(SCRIPT_BYTE_CAP);
    let mut bytes = vec![0_u8; wanted];
    let read = read_at(&opened, &mut bytes).map_err(|_| fail("read-failed", &resolved))?;
    bytes.truncate(read);
    let truncated = size > wanted;
    // A character the cap split is held back rather than emitted as U+FFFD.
    let contents = match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_owned(),
        Err(error) if truncated => {
            String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
    };
    Ok(json!({
        "scriptPath": resolved.to_string_lossy(),
        "contents": contents,
        "truncated": truncated,
    }))
}

#[cfg(unix)]
fn same_file(left: &std::fs::Metadata, right: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.ino() == right.ino() && left.dev() == right.dev()
}

#[cfg(not(unix))]
fn same_file(_left: &std::fs::Metadata, _right: &std::fs::Metadata) -> bool {
    true
}

fn read_at(file: &std::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read;
    let mut handle = file;
    let mut filled = 0;
    while filled < buffer.len() {
        match handle.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}
