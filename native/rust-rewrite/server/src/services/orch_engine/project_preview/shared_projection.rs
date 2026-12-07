//! Original bounded thread envelope over the isolated generated composer DB.
//! This is a private read seam; no imported/caller-owned database is accepted.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{PreviewError, PreviewStore, identity::is_random_uuid, model, seed};
use crate::services::orchestration::{
    events::EventStore,
    projection::{Projected, thread_projection},
};

const ROW_LIMIT: usize = 32;
const ROW_BYTES: usize = 16 * 1024;
const SNAPSHOT_BYTES: usize = 192 * 1024;
const MAX_SAFE_JSON_INTEGER: u64 = (1 << 53) - 1;

const LOCAL_ARRAYS: &[(&str, &str)] = &[
    ("runs", "runs"),
    ("attempts", "run_attempts"),
    ("nodes", "nodes"),
    ("subagents", "subagents"),
    ("providerThreads", "provider_threads"),
    ("providerTurns", "provider_turns"),
    ("runtimeRequests", "runtime_requests"),
    ("messages", "messages"),
    ("plans", "plans"),
    ("turnItems", "turn_items"),
    ("checkpointScopes", "checkpoint_scopes"),
    ("checkpoints", "checkpoints"),
    ("contextHandoffs", "context_handoffs"),
];

pub(super) fn bounded(
    store: &PreviewStore,
    project: Uuid,
    thread: Uuid,
) -> Result<Option<Value>, PreviewError> {
    if !is_random_uuid(project) || !is_random_uuid(thread) {
        return Err(PreviewError::Invalid);
    }
    let thread_id = thread.to_string();
    let project_id = project.to_string();
    let tx = store
        .db
        .connection()
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    let exists = tx
        .query_row(
            "SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [&thread_id],
            |_| Ok(()),
        )
        .optional()
        .map_err(|_| PreviewError::State)?
        .is_some();
    if !exists {
        return Ok(None);
    }
    seed::require_scope(&store.db, project, thread)?;

    // The original generic projection also reads related children. This small
    // view has no delegated/forked/deferred work and cannot traverse a relation.
    refuse_related_rows(&tx, &thread_id)?;
    let mut expected = Vec::with_capacity(LOCAL_ARRAYS.len() + 1);
    for &(key, table) in LOCAL_ARRAYS {
        let sql = format!(
            "SELECT payload_json FROM orchestration_v2_projection_{table}
             WHERE thread_id=?1 LIMIT ?2"
        );
        expected.push((key, bounded_rows(&tx, &sql, &thread_id)?));
    }
    expected.push((
        "providerSessions",
        bounded_rows(
            &tx,
            "SELECT session.payload_json
             FROM orchestration_v2_projection_provider_session_bindings AS binding
             JOIN orchestration_v2_projection_provider_sessions AS session
               ON session.provider_session_id=binding.provider_session_id
             WHERE binding.thread_id=?1 LIMIT ?2",
            &thread_id,
        )?,
    ));
    let Projected::Found(mut projection) =
        thread_projection(&tx, &thread_id).map_err(|_| PreviewError::State)?
    else {
        return Err(PreviewError::State);
    };
    for (key, count) in expected {
        let rows = projection[key].as_array().ok_or(PreviewError::State)?;
        if rows.len() != count {
            // The generic reader is tolerant of undecodable stored payloads
            // and applies its own clipping. Never claim a complete view if
            // one of those paths silently omitted an authoritative row.
            return Err(PreviewError::State);
        }
        // Reject explicitly foreign owners even if the index is local.
        if rows.iter().any(|row| {
            !row.is_object()
                || row
                    .get("threadId")
                    .is_some_and(|owner| owner.as_str() != Some(thread_id.as_str()))
                || (key == "providerThreads"
                    && row["appThreadId"].as_str() != Some(thread_id.as_str()))
        }) {
            return Err(PreviewError::State);
        }
    }
    if projection["contextTransfers"]
        .as_array()
        .is_none_or(|rows| !rows.is_empty())
    {
        return Err(PreviewError::State);
    }
    let app = projection["thread"]
        .as_object_mut()
        .ok_or(PreviewError::State)?;
    if app.get("id").and_then(Value::as_str) != Some(thread_id.as_str())
        || app.get("projectId").and_then(Value::as_str) != Some(project_id.as_str())
    {
        return Err(PreviewError::State);
    }
    // These facts are fixed for this internally seeded, parentless project
    // preview. Retain the stored title/identity/timestamps, not a catalog copy.
    for (key, value) in [
        ("createdBy", json!("system")),
        ("creationSource", json!("server")),
        ("modelSelection", Value::Object(model())),
        ("branch", Value::Null),
        (
            "lineage",
            json!({
                "parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread_id,
            }),
        ),
    ] {
        if app.get(key).is_some_and(|existing| existing != &value) {
            return Err(PreviewError::State);
        }
        app.insert(key.into(), value);
    }

    let (local, latest) = local_items(
        projection["turnItems"]
            .as_array()
            .ok_or(PreviewError::State)?,
        &thread_id,
    )?;
    let (messages, visible) = timeline(&projection, local, &thread_id)?;
    projection["messages"] = Value::Array(messages);
    projection["visibleTurnItems"] = Value::Array(visible);
    let sequence = EventStore::new(&store.db)
        .latest_agent_sequence(Some(thread_id.as_str()))
        .map_err(|_| PreviewError::State)
        .and_then(|sequence| u64::try_from(sequence).map_err(|_| PreviewError::State))?;
    if sequence > MAX_SAFE_JSON_INTEGER || (sequence == 0 && latest.is_some()) {
        return Err(PreviewError::State);
    }
    let snapshot = json!({
        "snapshotSequence":sequence,
        "projection":projection,
        "historyCursor":null,
        "hasMoreHistory":false,
        "latestLocalTurnOrdinal":latest,
    });
    if serde_json::to_vec(&snapshot)
        .map_err(|_| PreviewError::State)?
        .len()
        > SNAPSHOT_BYTES
    {
        return Err(PreviewError::State);
    }
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(Some(snapshot))
}

// This private generated writer stores assistant text as a conversation
// message, not a turn item. Derive only a display row, with the original's
// proven provenance literals, after the exact local run and provider turn
// have both completed. The raw turnItems and event watermark stay unchanged.
fn timeline(
    projection: &Value,
    local: Vec<Value>,
    thread: &str,
) -> Result<(Vec<Value>, Vec<Value>), PreviewError> {
    let array = |key: &str| projection[key].as_array().ok_or(PreviewError::State);
    let runs = array("runs")?;
    let nodes = array("nodes")?;
    let attempts = array("attempts")?;
    let provider_turns = array("providerTurns")?;
    // If the generated writer begins storing assistant turn items, that
    // needs a single authoritative representation rather than double rows.
    if local
        .iter()
        .any(|row| row["item"]["type"] == "assistant_message")
    {
        return Err(PreviewError::State);
    }
    let mut messages = Vec::new();
    let mut replies = std::collections::BTreeMap::new();
    for original in array("messages")? {
        let mut message = original.clone();
        if message["role"] != "assistant" {
            messages.push(message);
            continue;
        }
        let run_id = message["runId"].as_str().ok_or(PreviewError::State)?;
        let run = runs
            .iter()
            .find(|run| run["id"] == run_id)
            .ok_or(PreviewError::State)?;
        if run["status"] != "completed" {
            // Intake/ingestion alone is not a durable assistant reply.
            continue;
        }
        let root = run["rootNodeId"].as_str().ok_or(PreviewError::State)?;
        let provider = run["providerThreadId"]
            .as_str()
            .ok_or(PreviewError::State)?;
        let attempt = run["activeAttemptId"].as_str().ok_or(PreviewError::State)?;
        let before = local
            .iter()
            .find(|row| row["item"]["type"] == "user_message" && row["item"]["runId"] == run_id)
            .ok_or(PreviewError::State)?;
        let command = run_id
            .strip_prefix("fixture-project:run:")
            .ok_or(PreviewError::State)?;
        let id = message["id"].as_str().ok_or(PreviewError::State)?;
        let completed = run["completedAt"].as_str().ok_or(PreviewError::State)?;
        if id != format!("fixture-project:reply:fixture-project:send:{command}")
            || message["threadId"] != thread
            || message["nodeId"] != root
            || message["streaming"] != false
            || message["updatedAt"] != completed
            || !message["attachments"].as_array().is_some_and(Vec::is_empty)
            || message["text"].as_str().is_none()
            || before["item"]["messageId"] != run["userMessageId"]
            || before["item"]["nodeId"] != root
            || !nodes.iter().any(|node| {
                node["id"] == root
                    && node["runId"] == run_id
                    && node["kind"] == "root_turn"
                    && node["status"] == "completed"
                    && node["providerThreadId"] == provider
                    && node["completedAt"] == completed
            })
            || !attempts.iter().any(|row| {
                row["id"] == attempt
                    && row["runId"] == run_id
                    && row["rootNodeId"] == root
                    && row["status"] == "completed"
                    && row["providerThreadId"] == provider
                    && row["completedAt"] == completed
            })
        {
            return Err(PreviewError::State);
        }
        let turn = provider_turns
            .iter()
            .find(|turn| {
                turn["runAttemptId"] == attempt
                    && turn["nodeId"] == root
                    && turn["providerThreadId"] == provider
                    && turn["status"] == "completed"
                    && turn["completedAt"] == completed
            })
            .and_then(|turn| turn["id"].as_str())
            .ok_or(PreviewError::State)?;
        let ordinal = before["item"]["ordinal"]
            .as_u64()
            .and_then(|n| n.checked_mul(2))
            .filter(|n| *n <= MAX_SAFE_JSON_INTEGER)
            .ok_or(PreviewError::State)?;
        let item = json!({
            "id":format!("fixture-project:display:{id}"), "threadId":thread,
            "messageId":id, "runId":run_id, "nodeId":root,
            "providerThreadId":provider,"providerTurnId":turn,
            "nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,
            "status":"completed","title":null,
            "startedAt":message["createdAt"],"completedAt":completed,"updatedAt":completed,
            "type":"assistant_message","text":message["text"],"streaming":false,
        });
        if replies.insert(run_id.to_owned(), item).is_some() {
            return Err(PreviewError::State);
        }
        let body = message.as_object_mut().ok_or(PreviewError::State)?;
        for (key, value) in [("createdBy", "agent"), ("creationSource", "provider")] {
            if body
                .get(key)
                .is_some_and(|current| current.as_str() != Some(value))
            {
                return Err(PreviewError::State);
            }
            body.insert(key.into(), json!(value));
        }
        messages.push(message);
    }

    let mut visible = Vec::new();
    for mut row in local {
        let item = &mut row["item"];
        let display_ordinal = item["ordinal"]
            .as_u64()
            .and_then(|n| n.checked_mul(2))
            .and_then(|n| n.checked_sub(1))
            .filter(|n| *n <= MAX_SAFE_JSON_INTEGER)
            .ok_or(PreviewError::State)?;
        let reply = if item["type"] == "user_message" {
            item["runId"].as_str().and_then(|id| replies.remove(id))
        } else {
            None
        };
        item["ordinal"] = json!(display_ordinal);
        row["position"] = json!(visible.len());
        visible.push(row);
        if let Some(item) = reply {
            visible.push(json!({
                "position":visible.len(),"visibility":"local","sourceThreadId":thread,
                "sourceItemId":item["id"],"item":item,
            }));
        }
    }
    if !replies.is_empty() {
        return Err(PreviewError::State);
    }
    Ok((messages, visible))
}

fn refuse_related_rows(sql: &Connection, thread: &str) -> Result<(), PreviewError> {
    let related: bool = sql
        .query_row(
            "SELECT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1
                UNION ALL
                SELECT 1 FROM orchestration_v2_projection_context_transfers
                  WHERE source_thread_id=?1 OR target_thread_id=?1
                UNION ALL
                SELECT 1 FROM orchestration_v2_projection_provider_threads AS provider
                  JOIN orchestration_v2_projection_nodes AS node
                    ON node.node_id=provider.owner_node_id
                  WHERE node.thread_id=?1 AND provider.thread_id IS NOT ?1
                UNION ALL
                SELECT 1 FROM orchestration_v2_projection_provider_session_bindings AS binding
                  LEFT JOIN orchestration_v2_projection_provider_sessions AS session
                    ON session.provider_session_id=binding.provider_session_id
                  WHERE binding.thread_id=?1 AND session.thread_id IS NOT ?1
            )",
            [thread],
            |row| row.get(0),
        )
        .map_err(|_| PreviewError::State)?;
    if related {
        Err(PreviewError::State)
    } else {
        Ok(())
    }
}

fn bounded_rows(sql: &Connection, statement: &str, thread: &str) -> Result<usize, PreviewError> {
    // SQLite validates byte length before potentially oversized text crosses
    // into Rust. These inputs are small disposably written projection rows.
    let guarded = format!(
        "SELECT typeof(payload_json)='text' AND octet_length(payload_json)<=?3
             AND json_valid(payload_json)
         FROM ({statement})"
    );
    let mut statement = sql.prepare(&guarded).map_err(|_| PreviewError::State)?;
    let mut rows = statement
        .query(params![thread, ROW_LIMIT + 1, ROW_BYTES])
        .map_err(|_| PreviewError::State)?;
    let mut count = 0;
    while let Some(row) = rows.next().map_err(|_| PreviewError::State)? {
        count += 1;
        if count > ROW_LIMIT || !row.get::<_, bool>(0).map_err(|_| PreviewError::State)? {
            return Err(PreviewError::State);
        }
    }
    Ok(count)
}

fn local_items(items: &[Value], thread: &str) -> Result<(Vec<Value>, Option<u64>), PreviewError> {
    let mut visible = Vec::new();
    let mut latest = None;
    for item in items {
        let ordinal = item["ordinal"]
            .as_u64()
            .filter(|ordinal| *ordinal <= MAX_SAFE_JSON_INTEGER)
            .ok_or(PreviewError::State)?;
        if latest.is_some_and(|last| ordinal < last) || item["threadId"].as_str() != Some(thread) {
            return Err(PreviewError::State);
        }
        latest = Some(ordinal);
        let id = item["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(PreviewError::State)?;
        if matches!(
            item["type"].as_str(),
            Some("user_message" | "assistant_message")
        ) {
            visible.push(json!({
                "position":visible.len(), "visibility":"local","sourceThreadId":thread,
                "sourceItemId":id,"item":item,
            }));
        }
    }
    Ok((visible, latest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_local_collections_cannot_be_reported_as_complete() {
        let sql = Connection::open_in_memory().unwrap();
        sql.execute_batch("CREATE TABLE fixture (thread_id TEXT,payload_json TEXT)")
            .unwrap();
        let check = || {
            bounded_rows(
                &sql,
                "SELECT payload_json FROM fixture WHERE thread_id=?1 LIMIT ?2",
                "exact",
            )
        };
        assert_eq!(check(), Ok(0));

        let insert = |body: &str| {
            sql.execute("INSERT INTO fixture VALUES ('exact',?1)", [body])
                .unwrap();
        };
        insert("not json");
        assert_eq!(check(), Err(PreviewError::State));
        sql.execute("DELETE FROM fixture", []).unwrap();

        insert(&json!("a".repeat(ROW_BYTES)).to_string());
        assert_eq!(check(), Err(PreviewError::State));
        sql.execute("DELETE FROM fixture", []).unwrap();

        for _ in 0..ROW_LIMIT {
            insert("{}");
        }
        assert_eq!(check(), Ok(ROW_LIMIT));
        insert("{}");
        assert_eq!(check(), Err(PreviewError::State));
    }

    #[test]
    fn visible_items_preserve_local_text_and_unfiltered_ordinal_watermark() {
        let thread = "exact";
        let user =
            json!({"id":"user","threadId":thread,"type":"user_message","ordinal":1,"text":"héllo"});
        let control =
            json!({"id":"stop","threadId":thread,"type":"run_interrupt_request","ordinal":3});
        let (local, latest) = local_items(&[user.clone(), control.clone()], thread).unwrap();
        assert_eq!(latest, Some(3));
        assert_eq!(
            local,
            vec![
                json!({"position":0,"visibility":"local","sourceThreadId":thread,"sourceItemId":"user","item":user})
            ]
        );
        assert_eq!(
            local_items(&[control, user], thread),
            Err(PreviewError::State)
        );
        assert_eq!(
            local_items(
                &[json!({"id":"foreign","threadId":"other","ordinal":1})],
                thread
            ),
            Err(PreviewError::State),
        );
    }

    #[test]
    fn an_assistant_message_is_not_displayed_before_the_matching_run_completes() {
        let mut projection = json!({
            "runs":[{"id":"same-run","status":"running"}],
            "nodes":[],"attempts":[],"providerTurns":[],
            "messages":[{"id":"unsettled","role":"assistant","runId":"same-run",
                         "text":"must not be shown","streaming":false}],
        });
        assert_eq!(
            timeline(&projection, Vec::new(), "exact"),
            Ok((vec![], vec![]))
        );
        projection["runs"] = json!([]);
        assert_eq!(
            timeline(&projection, Vec::new(), "exact"),
            Err(PreviewError::State)
        );
    }
}
