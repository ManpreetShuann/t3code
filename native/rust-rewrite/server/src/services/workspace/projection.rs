//! Writes a committed project command into the orchestration store.
//!
//! The original keeps projects only as application events and the `projection_projects` fold
//! (`ProjectService.commit` -> `EventSink.commitProjectCommand` -> `ProjectStoreV2.apply`), which
//! is what shell snapshots, thread creation and message dispatch read. This server's project
//! catalog (`projects.json`, see `store.rs`) predates that store, so each accepted command is
//! also appended there, with its receipt, in one transaction. A command id that already has a
//! receipt is skipped, which makes a retried or replayed command safe.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use super::store::{CreateInput, ProjectError, ProjectRow, UpdateInput};
use crate::services::orch_engine::ids::IdAllocator;
use crate::services::orch_engine::sqlite_store;
use crate::services::orchestration::events::{EventStore, ProjectEvent};
use crate::services::orchestration::receipts::{Aggregate, Receipt, ReceiptStore};

/// What the accepted command changed, as far as the event it writes needs.
pub(super) enum Change<'a> {
    Created,
    Updated(&'a UpdateInput),
    Deleted,
}

fn failure(error: impl std::fmt::Display) -> ProjectError {
    ProjectError::Operation {
        detail: format!("Could not record the project command: {error}"),
    }
}

pub(super) fn record_created(
    state_dir: &Path,
    input: &CreateInput,
    row: &ProjectRow,
) -> Result<(), ProjectError> {
    record(
        state_dir,
        &input.command_id,
        "project.create",
        row,
        Change::Created,
    )
}

pub(super) fn record_updated(
    state_dir: &Path,
    input: &UpdateInput,
    row: &ProjectRow,
) -> Result<(), ProjectError> {
    record(
        state_dir,
        &input.command_id,
        "project.meta.update",
        row,
        Change::Updated(input),
    )
}

pub(super) fn record_deleted(
    state_dir: &Path,
    command_id: &str,
    row: &ProjectRow,
) -> Result<(), ProjectError> {
    record(
        state_dir,
        command_id,
        "project.delete",
        row,
        Change::Deleted,
    )
}

fn record(
    state_dir: &Path,
    command_id: &str,
    command_type: &str,
    row: &ProjectRow,
    change: Change<'_>,
) -> Result<(), ProjectError> {
    let store = sqlite_store::shared(state_dir).map_err(failure)?;
    store
        .write(|connection| apply(connection, command_id, command_type, row, change))
        .map(|_| ())
        .map_err(failure)
}

fn apply(
    connection: &Connection,
    command_id: &str,
    command_type: &str,
    row: &ProjectRow,
    change: Change<'_>,
) -> crate::services::orchestration::db::Stored<bool> {
    let tx = rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    if ReceiptStore::on_connection(&tx).get(command_id)?.is_some() {
        return Ok(false);
    }
    let existing = read_row(&tx, &row.project_id)?;
    let mut sequence = None;
    let mut append =
        |event_type: &str, occurred_at: &str, payload: &Value, command: Option<&str>| {
            let event_id = IdAllocator::random().next_event_id();
            let appended = EventStore::on_connection(&tx).append_project_event(&ProjectEvent {
                event_id: event_id.as_str(),
                aggregate_id: &row.project_id,
                event_type,
                occurred_at,
                command_id: command,
                causation_event_id: None,
                correlation_id: command,
                payload,
                metadata: &json!({}),
            })?;
            sequence = Some(appended);
            Ok::<(), crate::services::orchestration::db::StoreError>(())
        };

    // A project the catalog held before this store did has no row to change yet.
    let creates = matches!(change, Change::Created) || existing.is_none();
    if creates {
        let payload = created_payload(row);
        append(
            "project.created",
            &row.created_at,
            &payload,
            matches!(change, Change::Created).then_some(command_id),
        )?;
        fold_created(&tx, &payload)?;
    }
    match change {
        Change::Created => {}
        Change::Updated(input) => {
            let payload = updated_payload(input, row, existing.as_ref());
            append(
                "project.meta-updated",
                &row.updated_at,
                &payload,
                Some(command_id),
            )?;
            fold_updated(&tx, &payload)?;
        }
        Change::Deleted => {
            let deleted_at = row
                .deleted_at
                .clone()
                .unwrap_or_else(|| row.updated_at.clone());
            let payload = json!({"projectId": row.project_id, "deletedAt": deleted_at});
            append("project.deleted", &deleted_at, &payload, Some(command_id))?;
            tx.execute(
                "UPDATE projection_projects SET deleted_at = ?2, updated_at = ?2
                 WHERE project_id = ?1",
                params![row.project_id, deleted_at],
            )?;
        }
    }
    let sequence = sequence.unwrap_or_default();
    ReceiptStore::on_connection(&tx).insert_if_absent(&Receipt {
        command_id: command_id.to_owned(),
        aggregate_kind: Aggregate::Project,
        aggregate_id: row.project_id.clone(),
        command_type: command_type.to_owned(),
        accepted_at: row.updated_at.clone(),
        result_sequence: sequence,
        status: "accepted".into(),
        error: None,
    })?;
    tx.commit()?;
    Ok(true)
}

struct Existing {
    workspace_root: String,
}

fn read_row(
    connection: &Connection,
    project_id: &str,
) -> Result<Option<Existing>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT workspace_root FROM projection_projects WHERE project_id = ?1",
            [project_id],
            |row| {
                Ok(Existing {
                    workspace_root: row.get(0)?,
                })
            },
        )
        .optional()
}

/// `planProjectCommand`'s `project.created` payload.
fn created_payload(row: &ProjectRow) -> Value {
    let mut payload = Map::new();
    payload.insert("projectId".into(), json!(row.project_id));
    payload.insert("title".into(), json!(row.title));
    payload.insert("workspaceRoot".into(), json!(row.workspace_root));
    payload.insert(
        "defaultModelSelection".into(),
        row.default_model_selection.clone().unwrap_or(Value::Null),
    );
    payload.insert("faviconPath".into(), Value::Null);
    payload.insert("projectIcon".into(), Value::Null);
    payload.insert("scripts".into(), json!(row.scripts));
    if !row.tracked_folders.is_empty() {
        payload.insert("trackedFolders".into(), tracked_folders(row));
    }
    payload.insert("createdAt".into(), json!(row.created_at));
    payload.insert("updatedAt".into(), json!(row.created_at));
    Value::Object(payload)
}

fn tracked_folders(row: &ProjectRow) -> Value {
    json!(row.tracked_folders)
}

/// `planProjectCommand`'s `project.meta-updated` payload: only what the command named.
fn updated_payload(input: &UpdateInput, row: &ProjectRow, existing: Option<&Existing>) -> Value {
    let mut payload = Map::new();
    payload.insert("projectId".into(), json!(row.project_id));
    if input.title.is_some() {
        payload.insert("title".into(), json!(row.title));
    }
    if input.workspace_root.is_some()
        && existing.is_none_or(|existing| existing.workspace_root != row.workspace_root)
    {
        payload.insert("workspaceRoot".into(), json!(row.workspace_root));
    }
    if input.default_model_selection.is_some() {
        payload.insert(
            "defaultModelSelection".into(),
            row.default_model_selection.clone().unwrap_or(Value::Null),
        );
    }
    if input.default_thread_env_mode.is_some() {
        payload.insert(
            "defaultThreadEnvMode".into(),
            row.default_thread_env_mode
                .clone()
                .map_or(Value::Null, Value::String),
        );
    }
    if input.auto_pull.is_some() {
        payload.insert("autoPull".into(), json!(row.auto_pull.unwrap_or(false)));
    }
    if input.favicon_path.is_some() {
        payload.insert(
            "faviconPath".into(),
            row.favicon_path.clone().map_or(Value::Null, Value::String),
        );
    }
    if input.project_icon.is_some() {
        payload.insert(
            "projectIcon".into(),
            row.project_icon.clone().unwrap_or(Value::Null),
        );
    }
    if input.scripts.is_some() {
        payload.insert("scripts".into(), json!(row.scripts));
    }
    let folders_change = input.tracked_folders.is_some()
        || input.track_folders.as_ref().is_some_and(|f| !f.is_empty())
        || input
            .untrack_folders
            .as_ref()
            .is_some_and(|f| !f.is_empty())
        || (input.workspace_root.is_some()
            && existing.is_none_or(|existing| existing.workspace_root != row.workspace_root));
    if folders_change {
        payload.insert("trackedFolders".into(), tracked_folders(row));
    }
    if input.pinned.is_some() {
        payload.insert(
            "pinnedAt".into(),
            row.pinned_at.clone().map_or(Value::Null, Value::String),
        );
    }
    if input.archived.is_some() {
        payload.insert(
            "archivedAt".into(),
            row.archived_at.clone().map_or(Value::Null, Value::String),
        );
    }
    payload.insert("updatedAt".into(), json!(row.updated_at));
    Value::Object(payload)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn json_text(value: &Value) -> String {
    value.to_string()
}

/// `ProjectStoreV2.apply` for `project.created`.
fn fold_created(connection: &Connection, payload: &Value) -> Result<(), rusqlite::Error> {
    let nullable = |key: &str| {
        payload
            .get(key)
            .filter(|value| !value.is_null())
            .map(json_text)
    };
    connection.execute(
        "INSERT INTO projection_projects (
           project_id, title, has_custom_title, workspace_root, default_model_selection_json,
           default_thread_env_mode, auto_pull, favicon_path, project_icon_json, scripts_json,
           tracked_folders_json, pinned_at, archived_at, created_at, updated_at, deleted_at
         ) VALUES (?1, ?2, 0, ?3, ?4, ?5, 0, ?6, ?7, ?8, ?9, NULL, NULL, ?10, ?11, NULL)
         ON CONFLICT (project_id) DO UPDATE SET
           title = CASE
             WHEN projection_projects.has_custom_title = 1 AND excluded.has_custom_title = 0
               THEN projection_projects.title
             ELSE excluded.title
           END,
           has_custom_title = MAX(projection_projects.has_custom_title, excluded.has_custom_title),
           workspace_root = excluded.workspace_root,
           default_model_selection_json = excluded.default_model_selection_json,
           default_thread_env_mode = excluded.default_thread_env_mode,
           auto_pull = excluded.auto_pull,
           favicon_path = excluded.favicon_path,
           project_icon_json = excluded.project_icon_json,
           scripts_json = excluded.scripts_json,
           tracked_folders_json = excluded.tracked_folders_json,
           pinned_at = excluded.pinned_at,
           archived_at = excluded.archived_at,
           created_at = excluded.created_at,
           updated_at = excluded.updated_at,
           deleted_at = excluded.deleted_at",
        params![
            text(payload, "projectId"),
            text(payload, "title"),
            text(payload, "workspaceRoot"),
            nullable("defaultModelSelection"),
            text(payload, "defaultThreadEnvMode"),
            text(payload, "faviconPath"),
            nullable("projectIcon"),
            payload
                .get("scripts")
                .map_or_else(|| "[]".to_owned(), json_text),
            payload
                .get("trackedFolders")
                .map_or_else(|| "[]".to_owned(), json_text),
            text(payload, "createdAt"),
            text(payload, "updatedAt"),
        ],
    )?;
    Ok(())
}

/// `ProjectStoreV2.apply` for `project.meta-updated`: a key that is present replaces the column,
/// and a title also marks the project as custom-titled.
fn fold_updated(connection: &Connection, payload: &Value) -> Result<(), rusqlite::Error> {
    let project_id = text(payload, "projectId");
    let set = |column: &str, value: rusqlite::types::Value| -> Result<(), rusqlite::Error> {
        connection.execute(
            &format!("UPDATE projection_projects SET {column} = ?2 WHERE project_id = ?1"),
            params![project_id, value],
        )?;
        Ok(())
    };
    let optional_text = |key: &str| match payload.get(key) {
        Some(Value::String(value)) => rusqlite::types::Value::Text(value.clone()),
        _ => rusqlite::types::Value::Null,
    };
    let optional_json = |key: &str| match payload.get(key) {
        Some(Value::Null) | None => rusqlite::types::Value::Null,
        Some(value) => rusqlite::types::Value::Text(json_text(value)),
    };
    if payload.get("title").is_some() {
        set("title", optional_text("title"))?;
        set("has_custom_title", rusqlite::types::Value::Integer(1))?;
    }
    if payload.get("workspaceRoot").is_some() {
        set("workspace_root", optional_text("workspaceRoot"))?;
    }
    if payload.get("defaultModelSelection").is_some() {
        set(
            "default_model_selection_json",
            optional_json("defaultModelSelection"),
        )?;
    }
    if payload.get("defaultThreadEnvMode").is_some() {
        set(
            "default_thread_env_mode",
            optional_text("defaultThreadEnvMode"),
        )?;
    }
    if let Some(auto_pull) = payload.get("autoPull").and_then(Value::as_bool) {
        set(
            "auto_pull",
            rusqlite::types::Value::Integer(i64::from(auto_pull)),
        )?;
    }
    if payload.get("faviconPath").is_some() {
        set("favicon_path", optional_text("faviconPath"))?;
    }
    if payload.get("projectIcon").is_some() {
        set("project_icon_json", optional_json("projectIcon"))?;
    }
    if let Some(scripts) = payload.get("scripts") {
        set(
            "scripts_json",
            rusqlite::types::Value::Text(json_text(scripts)),
        )?;
    }
    if let Some(folders) = payload.get("trackedFolders") {
        set(
            "tracked_folders_json",
            rusqlite::types::Value::Text(json_text(folders)),
        )?;
    }
    if payload.get("pinnedAt").is_some() {
        set("pinned_at", optional_text("pinnedAt"))?;
    }
    if payload.get("archivedAt").is_some() {
        set("archived_at", optional_text("archivedAt"))?;
    }
    set("updated_at", optional_text("updatedAt"))
}

/// The threads a project still holds, newest first: `deleteChildThreads` reads the shell
/// snapshot's active and archived threads, which are the ones not deleted.
pub(super) fn live_threads(
    state_dir: &Path,
    project_id: &str,
) -> Result<Vec<String>, ProjectError> {
    let store = sqlite_store::shared(state_dir).map_err(failure)?;
    store
        .read(|connection| {
            let mut statement = connection.prepare(
                "SELECT thread_id FROM orchestration_v2_projection_threads
                 WHERE project_id = ?1 AND deleted_at IS NULL
                 ORDER BY created_at DESC, thread_id DESC",
            )?;
            let ids = statement
                .query_map([project_id], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ids)
        })
        .map_err(failure)
}

/// `deleteChildThread`: each thread goes through `thread.delete` under a command id derived from
/// the project command's, so a retry replays the deletions already made.
pub(super) async fn delete_threads(
    state_dir: &Path,
    command_id: &str,
    threads: &[String],
) -> Result<(), ProjectError> {
    use crate::services::orch_engine::{command::ServerCommand, decider::RuntimePolicy};
    let store = sqlite_store::shared(state_dir).map_err(failure)?;
    for thread in threads {
        let command = ServerCommand::decode_internal(&json!({
            "type": "thread.delete",
            "commandId": format!("{command_id}:delete-thread:{thread}"),
            "threadId": thread,
        }))
        .map_err(|_| failure("thread deletion did not decode"))?;
        crate::services::orch_engine::execute(store.as_ref(), &command, &RuntimePolicy::default())
            .await
            .map_err(|_| failure(format!("thread {thread} was not deleted")))?;
    }
    crate::services::orch_engine::effect_worker::wake(state_dir);
    Ok(())
}
