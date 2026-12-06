//! Narrow SQLite projection of provider-session.attached for an existing actor.
//!
//! The original ProjectionStore upserts the session, inserts its binding and
//! touches app activity. This path only accepts an already-identical ready
//! session row owned by this app thread, so the upsert is a no-op. It neither
//! opens a session nor implements shared sessions, replacement, or detach.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{
    event::StoredEvent,
    ids::{ProviderInstanceId, ProviderSessionId, ThreadId},
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_ROW_BYTES: i64 = 128 * 1024;

pub struct SessionBindingTarget<'a> {
    pub thread: &'a ThreadId,
    pub session: &'a ProviderSessionId,
    pub instance: &'a ProviderInstanceId,
    pub driver: &'a str,
}

/// Attaches exactly one existing, unchanged ready session to its app thread.
/// Use the caller's event-append transaction and roll it back on conflict.
pub fn project_ready_session_binding(
    tx: &Transaction<'_>,
    target: &SessionBindingTarget<'_>,
    events: &[StoredEvent],
) -> Stored<()> {
    let [row] = events else {
        return Err(unsupported());
    };
    let thread = target.thread.as_str();
    let session = target.session.as_str();
    let instance = target.instance.as_str();
    let driver = target.driver;
    let event = &row.event;
    let base = &event.base;
    let payload = &event.payload;
    if ![thread, session, instance, driver].into_iter().all(entity)
        || !(1..=9_007_199_254_740_991).contains(&row.sequence)
        || event.kind.as_str() != "provider-session.attached"
        || &base.thread_id != target.thread
        || base.provider_instance_id.as_ref() != Some(target.instance)
        || base.driver.as_deref() != Some(driver)
        || base.run_id.is_some()
        || base.node_id.is_some()
        || base.raw_event_id.is_some()
        || !fields(
            payload,
            &[
                ("id", session),
                ("providerInstanceId", instance),
                ("driver", driver),
                ("status", "ready"),
            ],
        )
        || payload.get("lastError") != Some(&Value::Null)
        || ["startupPhase", "startupPhaseThreadId"]
            .into_iter()
            .any(|key| payload.get(key).is_some_and(|v| !v.is_null()))
    {
        return Err(unsupported());
    }
    let occurred = date(base.occurred_at.as_str())?;
    let created = date(field(payload, "createdAt").ok_or_else(unsupported)?)?;
    let session_updated = field(payload, "updatedAt").ok_or_else(unsupported)?;
    let updated = date(session_updated)?;
    if created > updated || updated > occurred {
        return Err(unsupported());
    }
    let actor: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_sessions
         WHERE provider_session_id=?1 AND thread_id=?2 AND provider=?3
           AND provider_instance_id=?3 AND driver=?4 AND status='ready' AND updated_at=?5
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
            params![
                session,
                thread,
                instance,
                driver,
                session_updated,
                MAX_ROW_BYTES
            ],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(conflict)?;
    let actor: Value = serde_json::from_str(&actor).map_err(|_| conflict())?;
    if &actor != payload {
        return Err(conflict());
    }

    type AppRow = (Option<String>, String, String);
    let (pointer,app_updated,app):AppRow=tx.query_row(
        "SELECT active_provider_thread_id,updated_at,payload_json
         FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND provider_instance_id=?2 AND archived_at IS NULL AND deleted_at IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?3",
        params![thread,instance,MAX_ROW_BYTES],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).optional()?.ok_or_else(conflict)?;
    let app: Value = serde_json::from_str(&app).map_err(|_| conflict())?;
    if !fields(
        &app,
        &[
            ("id", thread),
            ("providerInstanceId", instance),
            ("updatedAt", &app_updated),
        ],
    ) || app.get("archivedAt") != Some(&Value::Null)
        || app.get("deletedAt") != Some(&Value::Null)
        || match pointer.as_deref() {
            Some(active) => {
                field(&app, "activeProviderThreadId") != Some(active) || !entity(active)
            }
            None => app.get("activeProviderThreadId") != Some(&Value::Null),
        }
    {
        return Err(conflict());
    }
    let app_time = date(&app_updated).map_err(|_| conflict())?;
    if occurred < app_time {
        return Err(conflict());
    }
    if let Some(active) = pointer {
        let same_active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads
             WHERE provider_thread_id=?1 AND thread_id=?2 AND provider_session_id=?3
               AND provider_instance_id=?4 AND driver=?5 AND status IN ('active','idle')
               AND CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?6
                            AND json_valid(payload_json) THEN
                     json_extract(payload_json,'$.id')=?1
                     AND json_extract(payload_json,'$.appThreadId')=?2
                     AND json_extract(payload_json,'$.providerSessionId')=?3
                     AND json_extract(payload_json,'$.providerInstanceId')=?4
                     AND json_extract(payload_json,'$.driver')=?5
                     AND json_extract(payload_json,'$.status')=status
                   ELSE 0 END)",
            params![active, thread, session, instance, driver, MAX_ROW_BYTES],
            |r| r.get(0),
        )?;
        if !same_active {
            return Err(conflict());
        }
    }
    let other_binding: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
              WHERE (provider_session_id=?1 AND thread_id<>?2)
                 OR (thread_id=?2 AND provider_session_id<>?1)
         )",
        params![session, thread],
        |r| r.get(0),
    )?;
    if other_binding {
        return Err(conflict());
    }

    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_session_bindings(provider_session_id,thread_id)
         VALUES (?1,?2) ON CONFLICT(provider_session_id,thread_id) DO NOTHING",
        params![session,thread],
    )?;
    if occurred > app_time
        && tx.execute(
            "UPDATE orchestration_v2_projection_threads
         SET updated_at=?1,payload_json=json_set(payload_json,'$.updatedAt',?1)
         WHERE thread_id=?2 AND updated_at=?3 AND archived_at IS NULL AND deleted_at IS NULL",
            params![canonical(occurred), thread, app_updated],
        )? != 1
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
fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
fn date(raw: &str) -> Stored<jiff::Timestamp> {
    let date = raw.parse::<jiff::Timestamp>().map_err(|_| unsupported())?;
    if !raw.ends_with('Z') || canonical(date).parse::<jiff::Timestamp>().ok() != Some(date) {
        return Err(unsupported());
    }
    Ok(date)
}
fn canonical(date: jiff::Timestamp) -> String {
    date.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}
fn unsupported() -> StoreError {
    StoreError("unsupported ordinary ready-session binding event".into())
}
fn conflict() -> StoreError {
    StoreError("ordinary ready-session binding conflict".into())
}
