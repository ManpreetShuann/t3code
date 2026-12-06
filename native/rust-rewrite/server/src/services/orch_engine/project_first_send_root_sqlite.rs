//! Insert the four root-side projections of the narrow first-send batch.
//! Its caller is responsible for the pristine aggregate check, receipt,
//! remaining projections, effect, and commit in this same transaction.

use rusqlite::{Transaction, params};
use serde_json::Value;

use super::{event::StoredEvent, ids::ThreadId};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;

pub(super) fn project_first_send_root(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    events: &[StoredEvent],
) -> Stored<()> {
    let [provider_row, run_row, attempt_row, node_row] = events else {
        return Err(invalid());
    };
    let provider = &provider_row.event.payload;
    let run = &run_row.event.payload;
    let attempt = &attempt_row.event.payload;
    let node = &node_row.event.payload;
    let thread_id = thread.as_str();
    let provider_id = id(provider, "id")?;
    let instance = id(provider, "providerInstanceId")?;
    let session = id(provider, "providerSessionId")?;
    let run_id = id(run, "id")?;
    let attempt_id = id(attempt, "id")?;
    let node_id = id(node, "id")?;
    let scope_id = id(node, "checkpointScopeId")?;
    id(run, "userMessageId")?;
    let command = provider_row.command_id.as_ref().ok_or_else(invalid)?;
    let now = provider_row.event.base.occurred_at.as_str();
    if !entity(thread_id)
        || !entity(command.as_str())
        || now.len() > 64
        || !now.ends_with('Z')
        || now.parse::<jiff::Timestamp>().is_err()
        || events
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
    {
        return Err(invalid());
    }
    for (index, (row, kind)) in events
        .iter()
        .zip([
            "provider-thread.updated",
            "run.created",
            "run-attempt.created",
            "node.updated",
        ])
        .enumerate()
    {
        let base = &row.event.base;
        if row.command_id.as_ref() != Some(command)
            || row.event.kind.as_str() != kind
            || &base.thread_id != thread
            || base.provider_instance_id.as_ref().map(|id| id.as_str()) != Some(instance)
            || base.occurred_at.as_str() != now
            || base.raw_event_id.is_some()
            || !(1..=MAX_SEQUENCE).contains(&row.sequence)
            || if index == 0 {
                base.run_id.is_some()
                    || base.node_id.is_some()
                    || base.driver.as_deref() != Some("acp")
            } else {
                base.run_id.as_ref().map(|id| id.as_str()) != Some(run_id)
                    || base.node_id.as_ref().map(|id| id.as_str()) != Some(node_id)
                    || base.driver.is_some()
            }
        {
            return Err(invalid());
        }
    }
    if !fields(
        provider,
        &[
            ("appThreadId", thread_id),
            ("driver", "acp"),
            ("status", "not_loaded"),
            ("createdAt", now),
            ("updatedAt", now),
        ],
    ) || !nulls(
        provider,
        &[
            "nativeThreadRef",
            "ownerNodeId",
            "forkedFrom",
            "nativeConversationHeadRef",
            "contextUsage",
        ],
    ) || !["pendingBackgroundTasks", "handoffIds"].iter().all(|key| {
        provider
            .get(*key)
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    }) || provider["firstRunOrdinal"].as_u64() != Some(1)
        || provider["lastRunOrdinal"].as_u64() != Some(1)
        || !fields(
            run,
            &[
                ("threadId", thread_id),
                ("providerInstanceId", instance),
                ("providerThreadId", provider_id),
                ("rootNodeId", node_id),
                ("activeAttemptId", attempt_id),
                ("status", "starting"),
                ("requestedAt", now),
            ],
        )
        || !nulls(
            run,
            &[
                "startedAt",
                "completedAt",
                "checkpointId",
                "contextHandoffId",
                "queuePosition",
            ],
        )
        || run["ordinal"].as_u64() != Some(1)
        || run["modelSelection"]["instanceId"].as_str() != Some(instance)
        || !fields(
            attempt,
            &[
                ("runId", run_id),
                ("rootNodeId", node_id),
                ("providerInstanceId", instance),
                ("providerThreadId", provider_id),
                ("reason", "initial"),
                ("status", "pending"),
            ],
        )
        || !nulls(attempt, &["providerTurnId", "startedAt", "completedAt"])
        || attempt["attemptOrdinal"].as_u64() != Some(1)
        || !fields(
            node,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("rootNodeId", node_id),
                ("kind", "root_turn"),
                ("status", "pending"),
                ("providerThreadId", provider_id),
            ],
        )
        || !nulls(
            node,
            &[
                "parentNodeId",
                "providerTurnId",
                "nativeItemRef",
                "runtimeRequestId",
                "startedAt",
                "completedAt",
            ],
        )
        || node["countsForRun"].as_bool() != Some(true)
    {
        return Err(invalid());
    }

    let ready = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_provider_sessions
            WHERE provider_session_id=?1 AND thread_id=?2 AND provider=?3
              AND provider_instance_id=?3 AND driver='acp' AND status='ready'
              AND CASE WHEN length(CAST(payload_json AS BLOB)) <= 262144
                            AND json_valid(payload_json)
                       THEN json_extract(payload_json, '$.id')=provider_session_id
                        AND json_extract(payload_json, '$.driver')=driver
                        AND json_extract(payload_json, '$.providerInstanceId')=provider_instance_id
                        AND json_extract(payload_json, '$.status')=status
                        AND json_extract(payload_json, '$.updatedAt')=updated_at
                       ELSE 0
                  END
        )",
        params![session, thread_id, instance],
        |row| row.get::<_, bool>(0),
    )?;
    if !ready {
        return Err(invalid());
    }
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
         (provider_thread_id,thread_id,owner_node_id,provider,driver,provider_instance_id,
          provider_session_id,status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
         VALUES (?1,?2,NULL,?3,'acp',?3,?4,'not_loaded',1,1,?5,?6)",
        params![
            provider_id,
            thread_id,
            instance,
            session,
            now,
            provider.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
         (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES (?1,?2,1,?3,?3,?4,'starting',?5,?6)",
        params![run_id, thread_id, instance, provider_id, now, run.to_string()],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
         (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
          provider_thread_id,status,payload_json)
         VALUES (?1,?2,?3,1,?4,?5,?5,?6,'pending',?7)",
        params![
            attempt_id,
            thread_id,
            run_id,
            node_id,
            instance,
            provider_id,
            attempt.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
         (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,checkpoint_scope_id,payload_json)
         VALUES (?1,?2,?3,?1,'root_turn','pending',?4,?5,?6)",
        params![node_id, thread_id, run_id, provider_id, scope_id, node.to_string()],
    )?;
    Ok(())
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
fn id<'a>(value: &'a Value, key: &str) -> Stored<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|id| entity(id))
        .ok_or_else(invalid)
}
fn fields(value: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, text)| value.get(*key).and_then(Value::as_str) == Some(*text))
}
fn nulls(value: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| value.get(*key) == Some(&Value::Null))
}
fn invalid() -> StoreError {
    StoreError("unsupported ordinary first-send root projection".into())
}
