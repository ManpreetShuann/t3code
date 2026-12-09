//! `ProjectionMaintenance.purgeDeletedThread`: the `thread-content.purge`
//! effect a delete queues. The thread row and the metadata storage cleanup
//! and usage history read stay as a tombstone; conversation text goes.
//!
//! Each statement commits on its own and checks again that the thread is
//! still deleted, as the original does, so a huge thread never holds the
//! writer for long and a re-import that restores it wins.

use rusqlite::{Connection, named_params};

/// Titles default to the first message, so a tombstone cannot keep the real one.
pub const DELETED_THREAD_TITLE: &str = "Deleted thread";

const PURGE_BATCH_SIZE: usize = 50;

/// `DELETED_THREAD_CONTENT_TABLES`: every `thread_id` table that holds
/// conversation text.
const CONTENT_TABLES: &[&str] = &[
    "orchestration_v2_turn_item_positions",
    "orchestration_v2_projection_turn_items",
    "orchestration_v2_projection_messages",
    "orchestration_v2_projection_nodes",
    "orchestration_v2_projection_runs",
    "orchestration_v2_projection_subagents",
    "orchestration_v2_projection_context_handoffs",
    "orchestration_v2_projection_runtime_requests",
    "orchestration_v2_projection_plans",
    "mcp_app_model_context",
    "projection_thread_messages",
];

const STILL_DELETED: &str = "EXISTS (
    SELECT 1 FROM orchestration_v2_projection_threads
    WHERE thread_id = :thread AND deleted_at IS NOT NULL)";

const TOMBSTONE: &str = "(
    SELECT json_remove(json_set(payload_json, '$.title', :title), '$.guestShare')
    FROM orchestration_v2_projection_threads WHERE thread_id = :thread)";

/// `purgeableThreads(deletedThreadId)`: the deleted thread, and the deleted
/// sources it was the last fork to show, unless something still reads them.
const PURGEABLE: &str = "
WITH RECURSIVE shown(thread_id) AS (
  SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL
  UNION
  SELECT transfer.source_thread_id
  FROM orchestration_v2_projection_context_transfers AS transfer
  JOIN orchestration_v2_projection_threads AS target
    ON target.thread_id = transfer.target_thread_id
  WHERE transfer.type = 'merge_back' AND transfer.status = 'pending'
    AND target.deleted_at IS NULL
  UNION
  SELECT json_extract(fork.payload_json, '$.forkedFrom.threadId')
  FROM shown
  JOIN orchestration_v2_projection_threads AS fork ON fork.thread_id = shown.thread_id
  WHERE json_extract(fork.payload_json, '$.forkedFrom.type') = 'run'
),
candidate(thread_id) AS (
  SELECT :thread
  UNION
  SELECT json_extract(fork.payload_json, '$.forkedFrom.threadId')
  FROM candidate
  JOIN orchestration_v2_projection_threads AS fork ON fork.thread_id = candidate.thread_id
  WHERE json_extract(fork.payload_json, '$.forkedFrom.type') = 'run'
)
SELECT thread.thread_id
FROM candidate
JOIN orchestration_v2_projection_threads AS thread ON thread.thread_id = candidate.thread_id
WHERE thread.deleted_at IS NOT NULL
  AND thread.thread_id NOT IN (SELECT thread_id FROM shown WHERE thread_id IS NOT NULL)
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_effect_outbox AS effect
    WHERE effect.thread_id = thread.thread_id
      AND effect.status IN ('pending', 'running')
      AND effect.effect_type NOT IN ('thread-content.purge', 'thread-title.generate')
  )
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_subagents AS task
    JOIN orchestration_v2_projection_threads AS parent ON parent.thread_id = task.thread_id
    WHERE task.child_thread_id = thread.thread_id
      AND task.status IN ('idle', 'pending', 'running', 'waiting')
      AND parent.deleted_at IS NULL
  )";

/// The stream's head row, which only holds its position.
const HEAD: &str = "(
    SELECT MAX(sequence) FROM orchestration_events
    WHERE application_event_version = 2 AND aggregate_kind = 'thread' AND stream_id = :thread)";

/// Purges `thread_id` and the deleted fork sources it releases. Returns how
/// many rows the batched deletes removed.
pub fn purge_deleted_thread(sql: &Connection, thread_id: &str) -> rusqlite::Result<usize> {
    let threads: Vec<String> = {
        let mut statement = sql.prepare(PURGEABLE)?;
        let rows = statement.query_map(named_params! {":thread": thread_id}, |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    let now = jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let mut purged = 0;
    for thread in &threads {
        purged += purge_one(sql, thread, &now)?;
    }
    Ok(purged)
}

fn purge_one(sql: &Connection, thread: &str, now: &str) -> rusqlite::Result<usize> {
    let run = |statement: &str| {
        let mut statement = sql.prepare(statement)?;
        let wanted = |name: &str| statement.parameter_index(name).ok().flatten().is_some();
        let (has_title, has_now) = (wanted(":title"), wanted(":now"));
        let mut params: Vec<(&str, &dyn rusqlite::ToSql)> = vec![(":thread", &thread)];
        if has_title {
            params.push((":title", &DELETED_THREAD_TITLE));
        }
        if has_now {
            params.push((":now", &now));
        }
        statement.execute(params.as_slice())
    };
    let mut purged = 0;
    let mut drain = |statement: &str| -> rusqlite::Result<()> {
        loop {
            let removed = run(statement)?;
            purged += removed;
            if removed < PURGE_BATCH_SIZE {
                return Ok(());
            }
        }
    };

    run(&format!(
        "UPDATE orchestration_events
         SET payload_json = json_remove(json_set(payload_json, '$.title', :title), '$.guestShare')
         WHERE application_event_version = 2 AND aggregate_kind = 'thread' AND stream_id = :thread
           AND event_type IN ('thread.created', 'thread.deleted') AND {STILL_DELETED}"
    ))?;
    // Any other head becomes the tombstone, first, so it never borrows a
    // prompt from an anchor already deleted below.
    run(&format!(
        "UPDATE orchestration_events
         SET event_type = 'thread.deleted', payload_json = {TOMBSTONE}, metadata_json = '{{}}'
         WHERE sequence = {HEAD}
           AND event_type NOT IN ('thread.created', 'thread.deleted')
           AND NOT (event_type = 'run.updated' AND json_extract(payload_json, '$.status') = 'running')
           AND {STILL_DELETED}"
    ))?;
    for table in CONTENT_TABLES {
        drain(&format!(
            "DELETE FROM {table}
             WHERE rowid IN (SELECT rowid FROM {table} WHERE thread_id = :thread LIMIT {PURGE_BATCH_SIZE})
               AND {STILL_DELETED}"
        ))?;
    }
    // Replay still delivers the deletion: keep what the pruner keeps for any stream.
    drain(&format!(
        "DELETE FROM orchestration_events
         WHERE sequence IN (
           SELECT sequence FROM orchestration_events
           WHERE application_event_version = 2 AND aggregate_kind = 'thread' AND stream_id = :thread
             AND event_type NOT IN ('thread.created', 'thread.deleted')
             AND NOT (event_type = 'run.updated' AND json_extract(payload_json, '$.status') = 'running')
             AND sequence < {HEAD}
           ORDER BY sequence DESC
           LIMIT {PURGE_BATCH_SIZE})
           AND {STILL_DELETED}"
    ))?;
    // Settled requests can hold answers, feedback and titles. A failed one stays
    // as the marker that keeps a deleted thread's worktree, so only its text goes.
    run(&format!(
        "DELETE FROM orchestration_v2_effect_outbox
         WHERE thread_id = :thread AND status IN ('succeeded', 'cancelled') AND {STILL_DELETED}"
    ))?;
    run(&format!(
        "UPDATE orchestration_v2_effect_outbox
         SET payload_json = CASE
             WHEN json_type(payload_json, '$.title') = 'text'
               THEN json_set(payload_json, '$.title', :title)
             ELSE json_remove(payload_json, '$.feedback', '$.answers')
           END,
           last_error = NULL
         WHERE thread_id = :thread AND status = 'failed' AND {STILL_DELETED}"
    ))?;
    run(&format!(
        "UPDATE orchestration_v2_legacy_imports SET transcript_imported_at = :now
         WHERE thread_id = :thread AND transcript_imported_at IS NULL AND {STILL_DELETED}"
    ))?;
    // Last, because the new title is what marks the purge as done.
    run(&format!(
        "UPDATE projection_threads SET title = :title WHERE thread_id = :thread AND {STILL_DELETED}"
    ))?;
    run(&format!(
        "UPDATE orchestration_v2_projection_threads
         SET title = :title, payload_json = {TOMBSTONE}
         WHERE thread_id = :thread AND deleted_at IS NOT NULL"
    ))?;
    Ok(purged)
}
