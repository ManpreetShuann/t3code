//! Durable read of a single, already-bound first Send. This is not a history
//! enumerator, an authorization check, or proof that an active worker exists.

use rusqlite::params;
use serde_json::{Map, Value};

use super::super::{first_send::FirstSendIds, ordinary_text_dispatch::OrdinaryTextDispatch};

use super::{
    FirstSendRequest, ServerCommand, Store, Stored, bind_ordinary_text_dispatch, checked_replay,
    conflict,
};

const MAX_RECORD_BYTES: usize = 420 * 1024; // 64 KiB of text even with six-byte JSON escapes.
const MAX_REPLY_BYTES: usize = 64 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub enum FirstSendOutcome {
    /// Intake exists but root settlement is not recorded. It need not be running now.
    Pending,
    Interrupted,
    Completed {
        reply: String,
        completed_at: String,
    },
}

/// The caller supplies trusted expected IDs and the full original intake shape.
/// Only definite command absence is a miss. A partial or unsupported snapshot
/// fails closed; no reply is returned before root settlement, and partial output
/// from an interrupted run is not returned. The receipt and projections share
/// one SQLite snapshot. No provider, outbox, or catalog is touched.
pub fn read_first_send_outcome(
    store: &Store,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<Option<FirstSendOutcome>> {
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| conflict())?;
    let tx = if store.connection().is_autocommit() {
        Some(
            store
                .connection()
                .unchecked_transaction()
                .map_err(|_| conflict())?,
        )
    } else {
        // A caller with an existing transaction owns its snapshot.
        None
    };
    let outcome = if checked_replay(store, command, &dispatch, &request)?.is_some() {
        Some(project_bound_send_outcome(
            store,
            &dispatch,
            &request.target,
            request.model,
            1,
        )?)
    } else {
        None
    };
    if let Some(tx) = tx {
        tx.commit().map_err(|_| conflict())?;
    }
    Ok(outcome)
}

/// Internal projection read. The caller must bind an exact intake receipt
/// in the same read snapshot, including the trusted ordinal for this run.
pub(in crate::services::orch_engine) fn project_bound_send_outcome(
    store: &Store,
    dispatch: &OrdinaryTextDispatch<'_>,
    scope: &FirstSendIds<'_>,
    model: &Map<String, Value>,
    ordinal: u64,
) -> Stored<FirstSendOutcome> {
    let thread = dispatch.thread_id().as_str();
    let run = scope.run.as_str();
    let root = scope.root.as_str();
    let message = dispatch.message_id().as_str();
    let prompt = dispatch.text();
    let source = dispatch.source().as_str();
    let (status, completed, payload): (String, Option<String>, String) = store
        .connection()
        .query_row(
            "SELECT status, completed_at,
                CASE WHEN length(CAST(payload_json AS BLOB)) <= ?1 THEN payload_json END
             FROM orchestration_v2_projection_runs
             WHERE run_id=?2 AND thread_id=?3 AND ordinal=?6
               AND provider_instance_id=?4 AND provider_thread_id=?5",
            params![
                MAX_RECORD_BYTES,
                run,
                thread,
                scope.instance.as_str(),
                scope.provider_thread.as_str(),
                ordinal,
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| conflict())?;
    let payload: Value = serde_json::from_str(&payload).map_err(|_| conflict())?;
    let expected_run = [
        ("id", run),
        ("threadId", thread),
        ("rootNodeId", root),
        ("activeAttemptId", scope.attempt.as_str()),
        ("userMessageId", message),
        ("providerInstanceId", scope.instance.as_str()),
        ("providerThreadId", scope.provider_thread.as_str()),
        ("status", &status),
    ];
    if payload["ordinal"].as_u64() != Some(ordinal)
        || payload["modelSelection"].as_object() != Some(model)
        || !matches_fields(&payload, &expected_run)
    {
        return Err(conflict());
    }
    let completed = match (status.as_str(), completed) {
        ("starting" | "running", None) if payload.get("completedAt") == Some(&Value::Null) => {
            return Ok(FirstSendOutcome::Pending);
        }
        ("completed" | "interrupted", Some(at))
            if payload["completedAt"].as_str() == Some(&at)
                && at.parse::<jiff::Timestamp>().is_ok() =>
        {
            at
        }
        _ => return Err(conflict()),
    };
    // Both are written alongside the run by root settlement, not by the
    // earlier provider observation or assistant text writer.
    let (attempt_status, node_status, node_completed): (String, String, String) = store
        .connection()
        .query_row(
            "SELECT a.status, n.status, n.completed_at
             FROM orchestration_v2_projection_run_attempts a
             JOIN orchestration_v2_projection_nodes n ON n.node_id=a.root_node_id
             WHERE a.attempt_id=?1 AND a.attempt_ordinal=1
               AND a.root_node_id=?2 AND n.root_node_id=?2
               AND a.thread_id=?3 AND n.thread_id=?3
               AND a.run_id=?4 AND n.run_id=?4
               AND a.provider_instance_id=?5
               AND a.provider_thread_id=?6 AND n.provider_thread_id=?6
               AND n.kind='root_turn' AND n.parent_node_id IS NULL",
            params![
                scope.attempt.as_str(),
                root,
                thread,
                run,
                scope.instance.as_str(),
                scope.provider_thread.as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| conflict())?;
    if attempt_status != status || node_status != status || node_completed != completed {
        return Err(conflict());
    }
    if status == "interrupted" {
        return Ok(FirstSendOutcome::Interrupted);
    }

    // No unbounded lookup or "latest reply" fallback. The ordinary generated
    // turn supports exactly the bound user prompt and one final plain reply.
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT message_id, thread_id, node_id, role, streaming,
                CASE WHEN length(CAST(payload_json AS BLOB)) <= ?1 THEN payload_json END
         FROM orchestration_v2_projection_messages
         WHERE run_id=?2 LIMIT 3",
        )
        .map_err(|_| conflict())?;
    let mut rows = stmt
        .query(params![MAX_RECORD_BYTES, run])
        .map_err(|_| conflict())?;
    let mut found_prompt = false;
    let mut reply = None;
    while let Some(row) = rows.next().map_err(|_| conflict())? {
        let id: String = row.get(0).map_err(|_| conflict())?;
        let role: String = row.get(3).map_err(|_| conflict())?;
        if id.is_empty()
            || row.get::<_, String>(1).map_err(|_| conflict())? != thread
            || row.get::<_, String>(2).map_err(|_| conflict())? != root
            || row.get::<_, i64>(4).map_err(|_| conflict())? != 0
        {
            return Err(conflict());
        }
        let record: String = row.get(5).map_err(|_| conflict())?;
        let record: Value = serde_json::from_str(&record).map_err(|_| conflict())?;
        if !matches_fields(
            &record,
            &[
                ("id", &id),
                ("threadId", thread),
                ("runId", run),
                ("nodeId", root),
                ("role", &role),
            ],
        ) || record["streaming"].as_bool() != Some(false)
            || !record["attachments"].as_array().is_some_and(Vec::is_empty)
        {
            return Err(conflict());
        }
        let text = record["text"].as_str().ok_or_else(conflict)?;
        match role.as_str() {
            "user"
                if !found_prompt
                    && id == message
                    && text == prompt
                    && matches_fields(
                        &record,
                        &[("createdBy", "user"), ("creationSource", source)],
                    ) =>
            {
                found_prompt = true;
            }
            "assistant"
                if reply.is_none()
                    && id != message
                    && !text.trim().is_empty()
                    && text.len() <= MAX_REPLY_BYTES
                    && !text.contains('\0') =>
            {
                reply = Some(text.to_owned());
            }
            _ => return Err(conflict()),
        }
    }
    if !found_prompt {
        return Err(conflict());
    }
    Ok(FirstSendOutcome::Completed {
        reply: reply.ok_or_else(conflict)?,
        completed_at: completed,
    })
}

fn matches_fields(payload: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, value)| payload[*key].as_str() == Some(*value))
}
