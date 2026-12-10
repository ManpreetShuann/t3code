//! `getThreadProjection`: the whole stored projection of one thread.
//!
//! Ported from `ProjectionStore.readCanonicalProjection`'s unfiltered path,
//! which each array reads with `WHERE thread_id = ?` and its own order. Two
//! parts of `getThreadSnapshotWindow` are gaps, both recorded in the task
//! log: the inherited prefix a fork shows from its source thread, and
//! `visibleTurnItems`, the conversation projection the client can derive from
//! `turnItems` itself.

use rusqlite::Connection;
use serde_json::{Value, json};

use super::db::Stored;
use super::reads::SNAPSHOT_ROW_LIMIT;

/// Whether the thread exists and is not deleted.
pub enum Projected {
    Found(Value),
    NotFound,
}

/// `readCanonicalProjection` for one thread, bounded like
/// `getThreadSnapshotWindow`: the newest `SNAPSHOT_ROW_LIMIT` turn items.
pub fn thread_projection(sql: &Connection, thread_id: &str) -> Stored<Projected> {
    read_projection(sql, thread_id, true)
}

/// `getThreadSnapshot`'s unfiltered projection: every turn item, as a live
/// subscription's snapshot carries it.
pub fn full_thread_projection(sql: &Connection, thread_id: &str) -> Stored<Projected> {
    read_projection(sql, thread_id, false)
}

fn read_projection(sql: &Connection, thread_id: &str, bounded: bool) -> Stored<Projected> {
    let Some(thread) = payload(
        sql,
        "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id = ?1 LIMIT 1",
        thread_id,
    )?
    else {
        return Ok(Projected::NotFound);
    };
    if thread
        .get("deletedAt")
        .is_some_and(|value| !value.is_null())
    {
        return Ok(Projected::NotFound);
    }

    let mut turn_items = payloads(
        sql,
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE thread_id = ?1 ORDER BY ordinal ASC, turn_item_id ASC",
        thread_id,
    )?;
    // A pending request outlives its turn's window; the client reads its
    // prompt from the card, so those rows are kept whatever the bound.
    let pending_cards = payloads(
        sql,
        "SELECT item.payload_json
         FROM orchestration_v2_projection_runtime_requests AS request
         CROSS JOIN orchestration_v2_projection_turn_items AS item
           ON item.node_id = request.node_id
           AND item.type IN ('approval_request', 'user_input_request')
           AND json_extract(item.payload_json, '$.requestId') = request.runtime_request_id
         WHERE request.thread_id = ?1 AND request.status = 'pending'
           AND item.thread_id = ?1",
        thread_id,
    )?;
    if bounded {
        bound_turn_items(&mut turn_items, &pending_cards);
    }

    Ok(Projected::Found(json!({
        "thread": thread,
        "runs": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_runs
             WHERE thread_id = ?1 ORDER BY ordinal ASC",
            thread_id,
        )?,
        "attempts": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_run_attempts
             WHERE thread_id = ?1 ORDER BY run_id ASC, attempt_ordinal ASC",
            thread_id,
        )?,
        "nodes": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_nodes AS node
             WHERE thread_id = ?1
             ORDER BY COALESCE(node.started_at, ''), node.node_id ASC",
            thread_id,
        )?,
        "subagents": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_subagents
             WHERE thread_id = ?1 ORDER BY COALESCE(started_at, ''), subagent_id ASC",
            thread_id,
        )?,
        "providerSessions": payloads(
            sql,
            "SELECT DISTINCT sessions.payload_json
             FROM orchestration_v2_projection_provider_sessions AS sessions
             INNER JOIN orchestration_v2_projection_provider_session_bindings AS bindings
               ON bindings.provider_session_id = sessions.provider_session_id
             WHERE bindings.thread_id = ?1
             ORDER BY sessions.updated_at ASC, sessions.provider_session_id ASC",
            thread_id,
        )?,
        "providerThreads": payloads(
            sql,
            // A subagent's provider thread belongs to its own records, so the
            // owning node and the subagent rows widen the read.
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
             WHERE (thread_id = ?1
               OR owner_node_id IN (
                 SELECT node_id FROM orchestration_v2_projection_nodes WHERE thread_id = ?1
               )
               OR provider_thread_id IN (
                 SELECT provider_thread_id FROM orchestration_v2_projection_subagents
                 WHERE thread_id = ?1 AND provider_thread_id IS NOT NULL
               ))
             ORDER BY COALESCE(first_run_ordinal, 0), provider_thread_id ASC",
            thread_id,
        )?,
        "providerTurns": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns
             WHERE thread_id = ?1 ORDER BY provider_thread_id ASC, ordinal ASC",
            thread_id,
        )?,
        "runtimeRequests": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_runtime_requests
             WHERE thread_id = ?1 ORDER BY created_at ASC, runtime_request_id ASC",
            thread_id,
        )?,
        "messages": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_messages
             WHERE thread_id = ?1 ORDER BY created_at ASC, message_id ASC",
            thread_id,
        )?,
        "plans": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_plans
             WHERE thread_id = ?1 ORDER BY plan_id ASC",
            thread_id,
        )?,
        "turnItems": turn_items,
        "checkpointScopes": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
             WHERE thread_id = ?1 ORDER BY ordinal_within_parent ASC, scope_id ASC",
            thread_id,
        )?,
        "checkpoints": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_checkpoints
             WHERE thread_id = ?1 ORDER BY scope_id ASC, ordinal_within_scope ASC",
            thread_id,
        )?,
        "contextHandoffs": payloads(
            sql,
            "SELECT payload_json FROM orchestration_v2_projection_context_handoffs
             WHERE thread_id = ?1 ORDER BY rowid ASC",
            thread_id,
        )?,
        "contextTransfers": payloads(
            sql,
            // A transfer belongs to both ends, so either side names it.
            "SELECT payload_json FROM orchestration_v2_projection_context_transfers
             WHERE source_thread_id = ?1 OR target_thread_id = ?1
             ORDER BY rowid ASC",
            thread_id,
        )?,
        // Gap: the conversation projection is not ported, so the client
        // derives the visible items from `turnItems`, as it does for a
        // server that sends none.
        "visibleTurnItems": json!([]),
        "updatedAt": thread.get("updatedAt").cloned().unwrap_or(Value::Null),
    })))
}

/// Keep the newest `SNAPSHOT_ROW_LIMIT` items, then add back any pending card
/// the bound dropped, in ordinal order.
fn bound_turn_items(items: &mut Vec<Value>, pending_cards: &[Value]) {
    let limit = usize::try_from(SNAPSHOT_ROW_LIMIT).unwrap_or(usize::MAX);
    if items.len() > limit {
        items.drain(..items.len() - limit);
    }
    let retained: Vec<Option<String>> = items
        .iter()
        .map(|item| super::shell::text(item, "id"))
        .collect();
    for card in pending_cards {
        let id = super::shell::text(card, "id");
        if retained.contains(&id) {
            continue;
        }
        items.push(card.clone());
    }
    items.sort_by(|left, right| {
        let key = |item: &Value| {
            (
                item.get("ordinal").and_then(Value::as_i64).unwrap_or(0),
                super::shell::text(item, "id").unwrap_or_default(),
            )
        };
        key(left).cmp(&key(right))
    });
}

/// One `payload_json` column, parsed.
fn payload(sql: &Connection, statement: &str, thread_id: &str) -> Stored<Option<Value>> {
    let text: Option<String> = sql
        .query_row(statement, [thread_id], |row| row.get(0))
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
}

/// Every `payload_json` column of a statement taking one thread id.
fn payloads(sql: &Connection, statement: &str, thread_id: &str) -> Stored<Vec<Value>> {
    let mut prepared = sql.prepare(statement)?;
    let rows = prepared
        .query_map([thread_id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .iter()
        .filter_map(|text| serde_json::from_str(text).ok())
        .collect())
}
