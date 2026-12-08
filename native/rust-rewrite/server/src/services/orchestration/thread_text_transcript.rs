//! Display-only text taken from the pinned original turn-item format for
//! one approved project and exact local thread. This is NOT the original
//! HTTP ThreadTranscript: that includes visible/inherited positions,
//! provider metadata, attachments, tool activity and other actionable rows.

use std::collections::HashSet;

use rusqlite::{Connection, Row, Transaction, params, types::ValueRef};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{
    db::{StoreError, Stored},
    shell::JAVASCRIPT_TRIM_WHITESPACE,
};

const MAX_ITEMS: usize = 512;
const MAX_ID: usize = 256;
const MAX_TITLE: usize = 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_ROW: usize = 256 * 1024;
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
const MAX_ORDINAL: i64 = 9_007_199_254_740_991;

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedThreadTextTranscript {
    pub thread_id: String,
    pub title: String,
    pub updated_at: String,
    pub items: Vec<SavedTextItem>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTextItem {
    pub item_id: String,
    pub message_id: String,
    pub ordinal: u64,
    pub role: TextRole,
    pub text: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TextRole {
    User,
    Assistant,
}

/// Returns stored user/assistant text from completed local runs, ordered by
/// the original ordinal and turn item ID. Never follows inherited history,
/// linked messages, action cards, attachments, or provider-backed references.
/// Authored text is literal, not sanitized into markup for a renderer.
pub fn read_persisted_thread_text_transcript(
    sql: &Connection,
    approved_project_id: &str,
    exact_thread_id: &str,
) -> Stored<SavedThreadTextTranscript> {
    if !valid_label(approved_project_id, MAX_ID)
        || !valid_label(exact_thread_id, MAX_ID)
        || !sql.is_readonly("main").map_err(unavailable)?
    {
        return Err(invalid());
    }
    let tx = sql.unchecked_transaction().map_err(unavailable)?;
    let transcript = read_thread_text_in_snapshot(&tx, approved_project_id, exact_thread_id)?;
    tx.commit().map_err(unavailable)?;
    Ok(transcript)
}

pub(super) fn read_thread_text_in_snapshot(
    tx: &Transaction<'_>,
    approved_project_id: &str,
    exact_thread_id: &str,
) -> Stored<SavedThreadTextTranscript> {
    if !valid_label(approved_project_id, MAX_ID) || !valid_label(exact_thread_id, MAX_ID) {
        return Err(invalid());
    }
    for table in [
        "projection_projects",
        "orchestration_v2_projection_threads",
        "orchestration_v2_projection_turn_items",
        "orchestration_v2_projection_runs",
    ] {
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_list
                           WHERE schema='main' AND name=?1 AND type='table')",
                [table],
                |row| row.get(0),
            )
            .map_err(unavailable)?;
        if !exists {
            return Err(invalid());
        }
    }

    let (title, updated_at) =
        {
            let mut select = tx.prepare(
            "SELECT t.thread_id,t.project_id,t.title,t.updated_at,t.archived_at,t.payload_json
             FROM main.orchestration_v2_projection_threads t
             JOIN main.projection_projects p ON p.project_id=t.project_id COLLATE BINARY
             WHERE t.thread_id=?1 COLLATE BINARY AND t.project_id=?2 COLLATE BINARY
               AND p.deleted_at IS NULL AND t.deleted_at IS NULL LIMIT 2"
        ).map_err(unavailable)?;
            let mut rows = select
                .query(params![exact_thread_id, approved_project_id])
                .map_err(unavailable)?;
            let row = rows.next().map_err(unavailable)?.ok_or_else(invalid)?;
            let title = label(row, 2, MAX_TITLE)?.to_owned();
            let updated = label(row, 3, 64)?.to_owned();
            let archived = nullable(row, 4, 64)?;
            let payload = object(row, 5)?;
            if label(row, 0, MAX_ID)? != exact_thread_id
                || label(row, 1, MAX_ID)? != approved_project_id
                || field(&payload, "id")? != exact_thread_id
                || field(&payload, "projectId")? != approved_project_id
                || field(&payload, "title")? != title
                || field(&payload, "updatedAt")? != updated
                || nullable_field(&payload, "archivedAt")? != archived
                || payload.get("deletedAt") != Some(&Value::Null)
                || payload.get("forkedFrom") != Some(&Value::Null)
            {
                return Err(invalid());
            }
            date(&updated)?;
            if let Some(value) = archived {
                date(value)?;
            }
            if rows.next().map_err(unavailable)?.is_some() {
                return Err(invalid());
            }
            (title, updated)
        };

    let items = {
        // Do not read payloads for cards, tools, or other threads. SQL bounds
        // the candidate rows; this does not silently truncate an export.
        let mut select = tx
            .prepare(
                "SELECT i.turn_item_id,i.ordinal,i.type,i.status,i.run_id,i.updated_at,
                    i.payload_json,r.status,r.payload_json
             FROM main.orchestration_v2_projection_turn_items i
             LEFT JOIN main.orchestration_v2_projection_runs r
               ON r.run_id=i.run_id COLLATE BINARY AND r.thread_id=i.thread_id COLLATE BINARY
             WHERE i.thread_id=?1 COLLATE BINARY AND i.type IN ('user_message','assistant_message')
             ORDER BY i.ordinal ASC, i.turn_item_id COLLATE BINARY ASC LIMIT ?2",
            )
            .map_err(unavailable)?;
        let mut rows = select
            .query(params![exact_thread_id, (MAX_ITEMS + 1) as i64])
            .map_err(unavailable)?;
        let mut count = 0;
        let mut bytes = 0usize;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        while let Some(row) = rows.next().map_err(unavailable)? {
            count += 1;
            if count > MAX_ITEMS {
                return Err(invalid());
            }
            if let Some(item) = item(row, exact_thread_id)? {
                if !seen.insert(item.item_id.clone()) {
                    return Err(invalid());
                }
                bytes = bytes
                    .saturating_add(serde_json::to_vec(&item).map_err(|_| invalid())?.len() + 1);
                if bytes > MAX_OUTPUT {
                    return Err(invalid());
                }
                items.push(item);
            }
        }
        items
    };
    Ok(SavedThreadTextTranscript {
        thread_id: exact_thread_id.into(),
        title,
        updated_at,
        items,
    })
}

fn item(row: &Row<'_>, thread: &str) -> Stored<Option<SavedTextItem>> {
    let id = label(row, 0, MAX_ID)?;
    let ordinal: i64 = row.get(1).map_err(unavailable)?;
    let kind = label(row, 2, 32)?;
    let status = label(row, 3, 32)?;
    let run_id = nullable(row, 4, MAX_ID)?;
    let updated = label(row, 5, 64)?;
    date(updated)?;
    let payload = object(row, 6)?;
    if !(0..=MAX_ORDINAL).contains(&ordinal)
        || field(&payload, "id")? != id
        || field(&payload, "threadId")? != thread
        || field(&payload, "type")? != kind
        || field(&payload, "status")? != status
        || field(&payload, "updatedAt")? != updated
        || nullable_field(&payload, "runId")? != run_id
        || payload.get("ordinal").and_then(Value::as_i64) != Some(ordinal)
        || !matches!(
            status,
            "idle"
                | "pending"
                | "running"
                | "waiting"
                | "completed"
                | "failed"
                | "cancelled"
                | "interrupted"
        )
    {
        return Err(invalid());
    }

    // Runless messages are not part of this completed-run subset. An item
    // with a run ID must match a same-thread authoritative persisted run.
    let Some(run_id) = run_id else {
        return Ok(None);
    };
    let run_status = label(row, 7, 32)?;
    let run = object(row, 8)?;
    if field(&run, "id")? != run_id
        || field(&run, "threadId")? != thread
        || field(&run, "status")? != run_status
        || !matches!(
            run_status,
            "preparing"
                | "queued"
                | "starting"
                | "running"
                | "waiting"
                | "completed"
                | "interrupted"
                | "failed"
                | "cancelled"
                | "rolled_back"
        )
    {
        return Err(invalid());
    }
    // Pinned timeline hides rolled-back runs and undelivered queued user
    // prompts. Our settled-only subset also omits other noncompleted runs.
    if status != "completed" || run_status != "completed" {
        return Ok(None);
    }
    let role = match kind {
        "user_message" => {
            match field(&payload, "createdBy")? {
                "user" => {}
                "agent" | "system" => return Ok(None),
                _ => return Err(invalid()),
            }
            if !matches!(
                field(&payload, "inputIntent")?,
                "turn_start" | "queued_turn" | "steer" | "promoted_queued_to_steer"
            ) {
                return Err(invalid());
            }
            if [
                "linkedSender",
                "senderThreadId",
                "scheduledTaskId",
                "idleCompaction",
                "workflowScript",
            ]
            .iter()
            .any(|key| payload.get(*key).is_some_and(|value| !value.is_null()))
            {
                return Ok(None);
            }
            TextRole::User
        }
        "assistant_message" => {
            match payload.get("streaming").and_then(Value::as_bool) {
                Some(false) => {}
                Some(true) => return Ok(None),
                None => return Err(invalid()),
            }
            if let Some(delivery) = payload.get("delivery") {
                if delivery.as_str() == Some("async") {
                    return Ok(None);
                }
                return Err(invalid());
            }
            match payload.get("phase") {
                None => {}
                Some(value) if value.as_str() == Some("final_answer") => {}
                Some(value) if matches!(value.as_str(), Some("commentary" | "partial_answer")) => {
                    return Ok(None);
                }
                _ => return Err(invalid()),
            }
            TextRole::Assistant
        }
        _ => return Err(invalid()),
    };
    // Never attempt to resolve a deferred/deduplicated body or its source.
    if payload.contains_key("textOmitted") {
        return Err(invalid());
    }
    let message_id = field(&payload, "messageId")?;
    let text = field(&payload, "text")?;
    if !valid_label(message_id, MAX_ID)
        || text.len() > MAX_BODY
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(invalid());
    }
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(SavedTextItem {
        item_id: id.into(),
        message_id: message_id.into(),
        ordinal: ordinal as u64,
        role,
        text: text.into(),
    }))
}

fn valid_label(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim_matches(|c| JAVASCRIPT_TRIM_WHITESPACE.contains(c)) == value
        && !value.chars().any(char::is_control)
}

fn raw<'a>(row: &'a Row<'_>, column: usize, max: usize) -> Stored<&'a str> {
    let ValueRef::Text(bytes) = row.get_ref(column).map_err(unavailable)? else {
        return Err(invalid());
    };
    if bytes.len() > max {
        return Err(invalid());
    }
    std::str::from_utf8(bytes).map_err(|_| invalid())
}

fn label<'a>(row: &'a Row<'_>, column: usize, max: usize) -> Stored<&'a str> {
    let value = raw(row, column, max)?;
    if !valid_label(value, max) {
        return Err(invalid());
    }
    Ok(value)
}

fn nullable<'a>(row: &'a Row<'_>, column: usize, max: usize) -> Stored<Option<&'a str>> {
    if matches!(row.get_ref(column).map_err(unavailable)?, ValueRef::Null) {
        return Ok(None);
    }
    label(row, column, max).map(Some)
}

fn object(row: &Row<'_>, column: usize) -> Stored<Map<String, Value>> {
    serde_json::from_str(raw(row, column, MAX_ROW)?).map_err(|_| invalid())
}

fn field<'a>(map: &'a Map<String, Value>, key: &str) -> Stored<&'a str> {
    map.get(key).and_then(Value::as_str).ok_or_else(invalid)
}

fn nullable_field<'a>(map: &'a Map<String, Value>, key: &str) -> Stored<Option<&'a str>> {
    if map.get(key) == Some(&Value::Null) {
        return Ok(None);
    }
    field(map, key).map(Some)
}

fn date(value: &str) -> Stored<()> {
    value
        .parse::<jiff::Timestamp>()
        .map(|_| ())
        .map_err(|_| invalid())
}

fn invalid() -> StoreError {
    StoreError("saved thread text transcript unavailable".into())
}
fn unavailable(_: rusqlite::Error) -> StoreError {
    invalid()
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use rusqlite::OpenFlags;
    use serde_json::json;

    use super::*;

    const PROJECT: &str = "project-declared";
    const THREAD: &str = "thread-selected";
    const DATE: &str = "2026-05-01T10:00:00.000Z";

    fn read(path: &Path, project: &str, thread: &str) -> Stored<SavedThreadTextTranscript> {
        let sql = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(unavailable)?;
        read_persisted_thread_text_transcript(&sql, project, thread)
    }

    fn fixture(path: &Path) -> Connection {
        let sql = Connection::open(path).unwrap();
        for name in [
            "projection_projects",
            "orchestration_v2_projection_threads",
            "orchestration_v2_projection_turn_items",
            "orchestration_v2_projection_runs",
        ] {
            let prefix = format!("CREATE TABLE {name} (");
            let ddl = include_str!("schema.sql")
                .split("\n--;\n")
                .find(|ddl| ddl.trim_start().starts_with(&prefix))
                .unwrap();
            sql.execute_batch(ddl).unwrap();
        }
        for project in [PROJECT, "foreign-project", "deleted-project"] {
            let deleted = (project == "deleted-project").then_some(DATE);
            sql.execute(
                "INSERT INTO projection_projects
                (project_id,title,workspace_root,scripts_json,created_at,updated_at,deleted_at)
                VALUES(?1,'Project','inert-workspace','[]',?2,?2,?3)",
                params![project, DATE, deleted],
            )
            .unwrap();
        }
        for (thread, project, deleted, fork) in [
            (THREAD, PROJECT, None, Value::Null),
            ("foreign-thread", "foreign-project", None, Value::Null),
            ("deleted-thread", PROJECT, Some(DATE), Value::Null),
            (
                "thread-under-deleted-project",
                "deleted-project",
                None,
                Value::Null,
            ),
            (
                "fork-thread",
                PROJECT,
                None,
                json!({"type":"run","threadId":"foreign-thread","runId":"foreign-run"}),
            ),
        ] {
            let payload = json!({"id":thread,"projectId":project,"title":"Authored thread",
                "updatedAt":DATE,"deletedAt":deleted,"archivedAt":null,"forkedFrom":fork,
                "worktreePath":"inert-path-not-returned"});
            sql.execute("INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                 created_at,updated_at,deleted_at,payload_json)
                VALUES(?1,?2,'Authored thread','fixture','approval-required','default',?3,?3,?4,?5)",
                params![thread,project,DATE,deleted,payload.to_string()]).unwrap();
        }
        for (run, thread, ordinal, status) in [
            ("settled", THREAD, 1, "completed"),
            ("held", THREAD, 2, "queued"),
            ("rollback", THREAD, 3, "rolled_back"),
            ("foreign-run", "foreign-thread", 1, "completed"),
        ] {
            let payload = json!({"id":run,"threadId":thread,"status":status});
            sql.execute(
                "INSERT INTO orchestration_v2_projection_runs
                (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                VALUES(?1,?2,?3,'fixture',?4,?5,?6)",
                params![run, thread, ordinal, status, DATE, payload.to_string()],
            )
            .unwrap();
        }
        sql
    }

    fn put(
        sql: &Connection,
        thread: &str,
        run: &str,
        id: &str,
        ordinal: i64,
        kind: &str,
        text: &str,
    ) {
        let payload = json!({
            "id":id,"threadId":thread,"runId":run,"ordinal":ordinal,"type":kind,
            "status":"completed","updatedAt":DATE,"messageId":format!("message-{id}"),
            "text":text,"createdBy":"user","inputIntent":"turn_start","streaming":false,
            "attachments":[{"name":"inert-attachment-not-returned"}],
            "context":{"ref":"inert-context-not-returned"},
            "nativeItemRef":{"ref":"inert-reference-not-returned"},
        });
        sql.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
            VALUES(?1,?2,?3,?4,?5,'completed',?6,?7)",
            params![id, thread, run, ordinal, kind, DATE, payload.to_string()],
        )
        .unwrap();
    }

    #[test]
    fn reads_only_settled_local_text_and_original_ids_in_original_order() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        let sql = fixture(&path);
        put(
            &sql,
            THREAD,
            "settled",
            "item-z",
            100,
            "assistant_message",
            "Answer\nsecond line",
        );
        put(
            &sql,
            THREAD,
            "settled",
            "item-a",
            100,
            "user_message",
            "Prompt <literal>",
        );
        put(
            &sql,
            THREAD,
            "held",
            "held-item",
            200,
            "user_message",
            "Never delivered",
        );
        put(
            &sql,
            THREAD,
            "rollback",
            "rolled-item",
            50,
            "assistant_message",
            "Not visible",
        );
        put(
            &sql,
            THREAD,
            "settled",
            "card",
            110,
            "command_execution",
            "Do not return this",
        );
        put(
            &sql,
            "foreign-thread",
            "foreign-run",
            "foreign-item",
            100,
            "assistant_message",
            "Foreign",
        );
        // Corrupt unrelated payloads to prove they don't underwrite our export.
        sql.execute(
            "UPDATE orchestration_v2_projection_turn_items SET payload_json='{'
                     WHERE turn_item_id IN ('foreign-item','card')",
            [],
        )
        .unwrap();
        assert!(read_persisted_thread_text_transcript(&sql, PROJECT, THREAD).is_err());
        drop(sql);
        let before = fs::read(&path).unwrap();
        let actual = read(&path, PROJECT, THREAD).unwrap();
        assert_eq!(
            serde_json::to_value(&actual).unwrap(),
            json!({
                "threadId":THREAD,"title":"Authored thread","updatedAt":DATE,"items":[
                    {"itemId":"item-a","messageId":"message-item-a","ordinal":100,"role":"user","text":"Prompt <literal>"},
                    {"itemId":"item-z","messageId":"message-item-z","ordinal":100,"role":"assistant","text":"Answer\nsecond line"},
                ]
            })
        );
        assert_eq!(read(&path, PROJECT, THREAD).unwrap(), actual);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(temp.path().read_dir().unwrap().count(), 1);
        for (project, thread) in [
            (PROJECT, "foreign-thread"),
            ("foreign-project", THREAD),
            (PROJECT, "deleted-thread"),
            ("deleted-project", "thread-under-deleted-project"),
            (PROJECT, "fork-thread"),
            (PROJECT, "unknown"),
        ] {
            assert!(read(&path, project, thread).is_err());
        }
    }

    #[test]
    fn refuses_invalid_schema_mismatched_scoped_rows_and_body_overflow() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("statev2.sqlite");
        assert!(read(&path, PROJECT, THREAD).is_err());
        assert!(!path.exists());
        drop(Connection::open(&path).unwrap());
        assert!(read(&path, PROJECT, THREAD).is_err());
        fs::remove_file(&path).unwrap();

        let sql = fixture(&path);
        assert!(read(&path, PROJECT, THREAD).unwrap().items.is_empty());
        put(
            &sql,
            THREAD,
            "settled",
            "item-a",
            100,
            "user_message",
            "Valid",
        );
        put(
            &sql,
            THREAD,
            "settled",
            "item-b",
            101,
            "assistant_message",
            "Answer",
        );
        let original: String = sql
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_turn_items
            WHERE turn_item_id='item-b'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let payload: Value = serde_json::from_str(&original).unwrap();
        for (key, value) in [
            ("threadId", json!("foreign-thread")),
            ("runId", json!("foreign-run")),
            ("id", json!("not-the-item")),
            ("type", json!("user_message")),
            ("ordinal", json!(42)),
            ("streaming", Value::Null),
            ("textOmitted", json!(true)),
            ("text", json!("x".repeat(MAX_BODY + 1))),
        ] {
            let mut bad = payload.clone();
            bad[key] = value;
            sql.execute(
                "UPDATE orchestration_v2_projection_turn_items SET payload_json=?1
                WHERE turn_item_id='item-b'",
                [bad.to_string()],
            )
            .unwrap();
            assert!(
                read(&path, PROJECT, THREAD).is_err(),
                "{key} should fail closed"
            );
        }
        sql.execute(
            "UPDATE orchestration_v2_projection_turn_items SET payload_json=?1
            WHERE turn_item_id='item-b'",
            [original],
        )
        .unwrap();
        sql.execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json='{}'
            WHERE run_id='settled'",
            [],
        )
        .unwrap();
        assert!(read(&path, PROJECT, THREAD).is_err());
    }
}
