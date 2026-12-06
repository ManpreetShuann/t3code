//! Existing thread-row projection for archive/unarchive events only.
//!
//! ProjectionStore.ts's apply switch encodes the entire AppThread into
//! payload_json and writes its indexed columns. This intentionally takes only
//! the update half of that upsert: a lifecycle event must not create a thread.
//! It assumes normalized domain events from the engine. It does not run the
//! full AppThread wire codec, cascade to other threads, apply run changes, or
//! consume effects. The caller must guard snapshot freshness: this is not a
//! compare-and-swap. The caller owns the transaction and must roll it back on error.

use rusqlite::{Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{event::StoredEvent, ids::ThreadId};
use crate::services::orchestration::db::{StoreError, Stored};

pub fn project_existing_thread_lifecycle(
    transaction: &Transaction<'_>,
    expected_thread: &ThreadId,
    events: &[StoredEvent],
) -> Stored<()> {
    let rows = events
        .iter()
        .map(|event| LifecycleRow::from_event(expected_thread, event))
        .collect::<Stored<Vec<_>>>()?;
    for row in rows {
        let changed = transaction.execute(
            "UPDATE orchestration_v2_projection_threads SET
                project_id = ?1, title = ?2, default_provider = ?3,
                provider_instance_id = ?3, runtime_mode = ?4, interaction_mode = ?5,
                active_provider_thread_id = ?6, created_at = ?7, updated_at = ?8,
                archived_at = ?9, payload_json = ?10
             WHERE thread_id = ?11 AND deleted_at IS NULL",
            params![
                row.project,
                row.title,
                row.provider,
                row.runtime,
                row.interaction,
                row.active_provider_thread,
                row.created,
                row.updated,
                row.archived,
                row.payload_json,
                expected_thread.as_str(),
            ],
        )?;
        if changed != 1 {
            return Err(StoreError(
                "existing non-deleted thread projection not found".into(),
            ));
        }
    }
    Ok(())
}

struct LifecycleRow<'a> {
    project: &'a str,
    title: &'a str,
    provider: &'a str,
    runtime: &'a str,
    interaction: &'a str,
    active_provider_thread: Option<&'a str>,
    created: &'a str,
    updated: &'a str,
    archived: Option<&'a str>,
    payload_json: String,
}

impl<'a> LifecycleRow<'a> {
    fn from_event(expected_thread: &ThreadId, stored: &'a StoredEvent) -> Stored<Self> {
        let event = &stored.event;
        let must_be_archived = match event.kind.as_str() {
            "thread.archived" => true,
            "thread.unarchived" => false,
            _ => {
                return Err(StoreError(
                    "unsupported thread lifecycle projection event".into(),
                ));
            }
        };
        let payload = &event.payload;
        if event.thread_id() != expected_thread
            || required(payload, "id")? != expected_thread.as_str()
        {
            return Err(StoreError("thread lifecycle projection ID mismatch".into()));
        }
        let archived = optional_timestamp(payload, "archivedAt")?;
        if archived.is_some() != must_be_archived {
            return Err(StoreError("thread lifecycle archive state mismatch".into()));
        }
        if nullable(payload, "deletedAt")?.is_some() {
            return Err(StoreError(
                "deleted thread lifecycle projection payload".into(),
            ));
        }
        Ok(Self {
            project: required(payload, "projectId")?,
            title: required(payload, "title")?,
            provider: required(payload, "providerInstanceId")?,
            runtime: required(payload, "runtimeMode")?,
            interaction: required(payload, "interactionMode")?,
            active_provider_thread: nullable(payload, "activeProviderThreadId")?,
            created: timestamp(required(payload, "createdAt")?, "createdAt")?,
            updated: timestamp(required(payload, "updatedAt")?, "updatedAt")?,
            archived,
            payload_json: serde_json::to_string(payload)
                .map_err(|err| StoreError(err.to_string()))?,
        })
    }
}

fn required<'a>(payload: &'a Value, key: &str) -> Stored<&'a str> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| StoreError(format!("invalid thread lifecycle projection field: {key}")))
}

fn nullable<'a>(payload: &'a Value, key: &str) -> Stored<Option<&'a str>> {
    match payload.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(StoreError(format!(
            "invalid thread lifecycle projection field: {key}"
        ))),
    }
}

fn optional_timestamp<'a>(payload: &'a Value, key: &str) -> Stored<Option<&'a str>> {
    nullable(payload, key)?
        .map(|value| timestamp(value, key))
        .transpose()
}

fn timestamp<'a>(value: &'a str, key: &str) -> Stored<&'a str> {
    value.parse::<jiff::Timestamp>().map_err(|_| {
        StoreError(format!(
            "invalid thread lifecycle projection timestamp: {key}"
        ))
    })?;
    Ok(value)
}
