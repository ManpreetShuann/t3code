//! Read-side portion of EventSink.writeIfRunCurrent for ordinary completion.
//!
//! Run this on the same transaction as the finalization writes. A caller
//! using a read-only or expired transaction must not treat the result as a
//! durable claim. No optional interrupt-marker or handoff-specific gate is
//! applied here; a Stop request does not by itself settle a running attempt.

use rusqlite::{OptionalExtension, Transaction};
use serde::Deserialize;

use crate::services::orch_engine::ids::{RunAttemptId, RunId, ThreadId};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_RUN_PAYLOAD_BYTES: i64 = 512 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunFenceRecord {
    id: String,
    thread_id: String,
    status: String,
    active_attempt_id: Option<String>,
}

/// Refuses if the exact thread/run row no longer contains the requested
/// running attempt. An invalid or contradictory projection also fails closed.
/// Callers must propagate the error so the enclosing writes roll back.
pub fn require_current_running_attempt(
    transaction: &Transaction<'_>,
    thread: &ThreadId,
    run: &RunId,
    attempt: &RunAttemptId,
) -> Stored<()> {
    if ![thread.as_str(), run.as_str(), attempt.as_str()]
        .into_iter()
        .all(entity)
    {
        return Err(StoreError("invalid run finalization fence identity".into()));
    }
    let row = transaction
        .query_row(
            "SELECT status, CASE
                 WHEN typeof(payload_json) = 'text' AND length(CAST(payload_json AS BLOB)) <= ?3
                 THEN payload_json END
             FROM orchestration_v2_projection_runs
             WHERE run_id = ?1 AND thread_id = ?2",
            (run.as_str(), thread.as_str(), MAX_RUN_PAYLOAD_BYTES),
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(|_| StoreError("could not read run finalization fence".into()))?;
    let (status, payload) = row.ok_or_else(conflict)?;
    let payload = payload.ok_or_else(corrupt)?;
    let record: RunFenceRecord = serde_json::from_str(&payload).map_err(|_| corrupt())?;
    if record.id != run.as_str()
        || record.thread_id != thread.as_str()
        || record.status != status
        || record
            .active_attempt_id
            .as_deref()
            .is_some_and(|id| !entity(id))
    {
        return Err(corrupt());
    }
    if status != "running" || record.active_attempt_id.as_deref() != Some(attempt.as_str()) {
        return Err(conflict());
    }
    Ok(())
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4_096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("run finalization fence conflict".into())
}

fn corrupt() -> StoreError {
    StoreError("invalid run projection for finalization fence".into())
}
