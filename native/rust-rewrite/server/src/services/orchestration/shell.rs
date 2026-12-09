//! The thread shell: the row every list, search and family read answers with.
//!
//! Ported from `orchestration-v2/ProjectionStore.ts`
//! (`selectShellThreadRows`, `shellThreadStateFromRow`, `shellFromState`).
//! Most of a shell is the stored thread payload passed through; the rest is
//! derived from index columns the SQL picks out of the runs, turn items,
//! messages, runtime requests and plans of the thread.
//!
//! The original's SQL is carried across as written, because it is the
//! specification: the planner hints (`INDEXED BY`) and the `json_extract`
//! comparisons decide which rows a shell read sees.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, types::Value as SqlValue};
use serde_json::{Map, Value, json};

use super::db::Stored;

/// A run's ordinal and, when it was rolled back, the time it was.
type RunOrdinals = HashMap<String, (i64, Option<String>)>;

/// `ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION`.
pub const PROJECTION_SCHEMA_VERSION: i64 = 1;

/// The whitespace `String.prototype.trim` strips, which the original's SQL
/// passes to `trim()` so SQLite folds the same set.
pub const JAVASCRIPT_TRIM_WHITESPACE: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\
     \u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

/// `IDLE_COMPACTION_TEXT`'s prompt, which marks a run the shell hides.
const IDLE_COMPACTION_TEXT: &str = "continue";

/// Which threads a shell read covers (`ShellSnapshotOptions`).
#[derive(Default)]
pub struct ShellQuery {
    /// `active` keeps unarchived threads, `archive` only archived ones.
    pub location: Option<&'static str>,
    pub project_id: Option<String>,
    pub thread_id: Option<String>,
    pub thread_ids: Option<Vec<String>>,
    /// Every thread sharing one thread's `lineage.rootThreadId`.
    pub family_of: Option<String>,
    pub worktree_path: Option<String>,
    pub unsettled_only: bool,
    pub listed_only: bool,
    pub include_deleted: bool,
}

/// One row of the shell query, the original's `ShellThreadRow`.
pub struct ShellRow {
    pub thread_id: String,
    pub payload_json: String,
    pub fork_run_ids_json: Option<String>,
    pub forked_from_run_source_thread_id: Option<String>,
    pub worktree_path: Option<String>,
    pub latest_run_id: Option<String>,
    pub latest_run_status: Option<String>,
    pub latest_run_requested_at: Option<String>,
    pub latest_run_started_at: Option<String>,
    pub latest_run_completed_at: Option<String>,
    pub latest_run_stop_requested: bool,
    pub latest_run_background_wake: bool,
    pub active_run_id: Option<String>,
    pub active_run_status: Option<String>,
    pub activity_run_status: Option<String>,
    pub activity_run_started_at: Option<String>,
    pub last_error: Option<String>,
    pub terminal_failure_payload_json: Option<String>,
    pub blocking_run_id: Option<String>,
    pub blocking_run_requested_at: Option<String>,
    pub blocking_run_started_at: Option<String>,
    pub blocking_run_completed_at: Option<String>,
    pub blocking_run_stop_requested: bool,
    pub blocking_run_background_wake: bool,
    pub blocking_failure_payload_json: Option<String>,
    pub pending_request_payload_json: Option<String>,
    pub pending_secret_request_payload_json: Option<String>,
    pub pending_link_request_payload_json: Option<String>,
    pub latest_user_message_at: Option<String>,
    pub latest_user_authored_message_at: Option<String>,
    pub has_actionable_proposed_plan: bool,
}

/// What one thread's shell needs beyond its own row.
struct ShellState {
    thread: Value,
    latest_run_id: Option<String>,
    latest_run_status: String,
    latest_run_requested_at: Option<String>,
    latest_run_started_at: Option<String>,
    latest_run_completed_at: Option<String>,
    latest_run_stop_requested: bool,
    latest_run_background_wake: bool,
    active_run_id: Option<String>,
    blocked_on_thread_wait: bool,
    activity_run_started_at: Option<String>,
    activity_run_status: Option<String>,
    usage_limit_reset_at: Option<String>,
    last_error: Option<String>,
    last_error_class: Option<String>,
    last_error_code: Option<String>,
    pending_runtime_request: Value,
    latest_user_message_at: Option<String>,
    latest_user_authored_message_at: Option<String>,
    has_actionable_proposed_plan: bool,
    provider_instance_history: Vec<String>,
    goal: Value,
    item_count: i64,
    runless_item_count: i64,
    /// `run_id` to `(ordinal, rolled_back_at)`.
    runs: HashMap<String, (i64, Option<String>)>,
    inherited_run_ids: Option<HashSet<String>>,
    item_count_by_run: BTreeMap<String, i64>,
}

/// The failure of the latest executed run when it hit a usage limit, which
/// makes the shell present that run instead of the newest one.
fn usage_limit_blocking_failure(row: &ShellRow) -> Option<Value> {
    row.blocking_run_id.as_ref()?;
    let item: Value = serde_json::from_str(row.blocking_failure_payload_json.as_deref()?).ok()?;
    let summary = thread_error_summary(failure_of(&item).as_ref(), row.last_error.as_deref());
    (summary.class.as_deref() == Some("usage_limit")).then_some(item)
}

/// `getThreadShell(threadId).latestRunCompletedAt` for one live thread.
pub fn latest_run_completed_at(sql: &Connection, thread_id: &str) -> Stored<Option<String>> {
    let rows = select_shell_thread_rows(
        sql,
        &ShellQuery {
            thread_id: Some(thread_id.to_owned()),
            ..ShellQuery::default()
        },
    )?;
    Ok(rows.first().and_then(|row| {
        if usage_limit_blocking_failure(row).is_some() {
            row.blocking_run_completed_at.clone()
        } else {
            row.latest_run_completed_at.clone()
        }
    }))
}

/// A shell read's answer: the sequence it was taken at and the rows.
pub struct ShellSnapshot {
    pub snapshot_sequence: i64,
    pub threads: Vec<Value>,
    pub archived_threads: Vec<Value>,
}

/// `readShellSnapshot`: the rows the query names, plus any fork source whose
/// history a listed fork still shows.
pub fn read_shell_snapshot(sql: &Connection, query: &ShellQuery) -> Stored<ShellSnapshot> {
    let worktree_key = query.worktree_path.as_deref().map(normalize_project_path);
    let target_rows: Vec<ShellRow> = select_shell_thread_rows(sql, query)?
        .into_iter()
        // SQLite's lower() folds only ASCII, so the original keeps the exact
        // comparison here as well as in SQL.
        .filter(|row| match (&worktree_key, &row.worktree_path) {
            (None, _) => true,
            (Some(key), Some(path)) => &normalize_project_path(path) == key,
            (Some(_), None) => false,
        })
        .collect();
    let target_ids: HashSet<String> = target_rows
        .iter()
        .map(|row| row.thread_id.clone())
        .collect();

    let mut rows_by_thread: BTreeMap<String, ShellRow> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for row in target_rows {
        order.push(row.thread_id.clone());
        rows_by_thread.insert(row.thread_id.clone(), row);
    }
    // A retained fork still shows the history of its source's runs, so the
    // source rows are read too, deleted ones included.
    let mut requested: HashSet<String> = target_ids.clone();
    let mut sources: Vec<String> = fork_source_ids(rows_by_thread.values());
    while !sources.is_empty() {
        let next: Vec<String> = sources
            .into_iter()
            .filter(|id| !requested.contains(id))
            .collect();
        if next.is_empty() {
            break;
        }
        for id in &next {
            requested.insert(id.clone());
        }
        let rows = select_shell_thread_rows(
            sql,
            &ShellQuery {
                thread_ids: Some(next),
                include_deleted: true,
                ..ShellQuery::default()
            },
        )?;
        sources = fork_source_ids(rows.iter());
        for row in rows {
            if !rows_by_thread.contains_key(&row.thread_id) {
                order.push(row.thread_id.clone());
            }
            rows_by_thread.insert(row.thread_id.clone(), row);
        }
    }

    let thread_ids: Vec<String> = rows_by_thread.keys().cloned().collect();
    let fork_sources = fork_source_ids(rows_by_thread.values());
    let runs = select_shell_run_rows(sql, &fork_sources)?;
    let run_item_counts = select_shell_run_item_counts(sql, &fork_sources)?;
    let item_counts = select_shell_item_counts(sql, &thread_ids)?;
    let provider_threads = select_shell_provider_thread_rows(sql, &thread_ids)?;
    let active_run_ids: Vec<String> = rows_by_thread
        .values()
        .filter(|row| row.active_run_status.as_deref() == Some("running"))
        .filter_map(|row| row.active_run_id.clone())
        .collect();
    let pending_items = select_shell_pending_turn_items(sql, &thread_ids, &active_run_ids)?;
    let snapshot_sequence: i64 = sql
        .query_row(
            "SELECT MAX(sequence) FROM orchestration_events
             WHERE application_event_version = 2 AND aggregate_kind = 'thread'",
            [],
            |row| row.get::<_, Option<i64>>(0),
        )?
        .unwrap_or(0);

    let mut states: BTreeMap<String, ShellState> = BTreeMap::new();
    for id in &order {
        let Some(row) = rows_by_thread.get(id) else {
            continue;
        };
        states.insert(
            id.clone(),
            shell_state_from_row(
                row,
                &runs,
                &run_item_counts,
                &item_counts,
                &provider_threads,
                &pending_items,
            ),
        );
    }

    let mut threads = Vec::new();
    let mut archived_threads = Vec::new();
    for id in &order {
        if !target_ids.contains(id) {
            continue;
        }
        let Some(state) = states.get(id) else {
            continue;
        };
        let visible_item_count = visible_item_count_for_shell(id, &states, &mut HashSet::new());
        let shell = shell_from_state(state, visible_item_count);
        if shell.get("archivedAt").is_some_and(|value| value.is_null()) {
            threads.push(shell);
        } else {
            archived_threads.push(shell);
        }
    }
    Ok(ShellSnapshot {
        snapshot_sequence,
        threads,
        archived_threads,
    })
}

/// `isIdleCompactionMessage`: the "continue" prompt an idle compaction sends,
/// which makes its run silent.
fn is_idle_compaction_message(alias: &str) -> String {
    format!(
        "(
        {alias}.role = 'user'
        AND lower(trim(json_extract({alias}.payload_json, '$.text'), '{trim}')) = '{text}'
        AND coalesce(json_array_length({alias}.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract({alias}.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
            json_extract({alias}.payload_json, '$.createdBy') = 'agent'
            AND json_extract({alias}.payload_json, '$.creationSource') = 'server'
          )
        )
      )",
        trim = JAVASCRIPT_TRIM_WHITESPACE,
        text = IDLE_COMPACTION_TEXT,
    )
}

/// `isSilentShellRun`: mirrors `isSilentRunForShell`.
fn is_silent_shell_run(alias: &str) -> String {
    format!(
        "(
        {alias}.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract({alias}.payload_json, '$.userMessageId')
            AND {prompt}
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = {alias}.thread_id AND compaction.run_id = {alias}.run_id
            AND compaction.type = 'compaction'
            AND compaction.status = 'failed'
        )
      )",
        prompt = is_idle_compaction_message("prompt"),
    )
}

/// `presentedShellRunId`: the newest run not held or outlived before it
/// started, matching `latestUnheldRun`.
fn presented_shell_run_id(thread_id: &str) -> String {
    format!(
        "(
      SELECT candidate.run_id
      FROM orchestration_v2_projection_runs candidate
      WHERE candidate.thread_id = {thread_id}
        AND NOT (
          candidate.status = 'queued'
          AND json_extract(candidate.payload_json, '$.queueHeld') IS 1
        )
        AND NOT (
          candidate.status = 'cancelled'
          AND json_extract(candidate.payload_json, '$.startedAt') IS NULL
          AND candidate.completed_at IS NOT NULL
          AND EXISTS (
            SELECT 1 FROM orchestration_v2_projection_runs earlier
            WHERE earlier.thread_id = candidate.thread_id
              AND earlier.ordinal < candidate.ordinal
              AND earlier.status <> 'queued'
              AND NOT {earlier}
              AND (
                earlier.completed_at IS NULL
                OR julianday(earlier.completed_at) >= julianday(candidate.completed_at)
              )
          )
        )
        AND NOT {candidate}
      ORDER BY candidate.ordinal DESC, candidate.run_id DESC
      LIMIT 1
    )",
        earlier = is_silent_shell_run("earlier"),
        candidate = is_silent_shell_run("candidate"),
    )
}

/// `isBackgroundWakeShellRun`: mirrors `isBackgroundWakeRunForShell`. Stored
/// sources keep the legacy encoding, where a command is `background_command`
/// and a subagent is `background_task` with work "subagent".
fn is_background_wake_shell_run(alias: &str) -> String {
    format!(
        "EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages wake
        WHERE wake.message_id = json_extract({alias}.payload_json, '$.userMessageId')
          AND json_extract(wake.payload_json, '$.notification.source.kind')
            IN ('background_task', 'background_command', 'command', 'monitor')
          AND json_extract(wake.payload_json, '$.notification.source.work') IS NULL
          AND json_extract(wake.payload_json, '$.notification.outcome') = 'updated'
          AND json_extract(wake.payload_json, '$.delegatedCompletion') IS NULL
      ) AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages steer
        WHERE steer.run_id = {alias}.run_id
          AND json_extract(steer.payload_json, '$.createdBy') = 'user'
      )"
    )
}

/// `selectShellThreadRows`.
pub fn select_shell_thread_rows(sql: &Connection, query: &ShellQuery) -> Stored<Vec<ShellRow>> {
    let mut filters = String::new();
    let mut bound: Vec<SqlValue> = Vec::new();
    let next = |bound: &mut Vec<SqlValue>, value: SqlValue| -> String {
        bound.push(value);
        format!("?{}", bound.len())
    };
    filters.push_str(if query.include_deleted {
        "1 = 1"
    } else {
        "t.deleted_at IS NULL"
    });
    if query.listed_only {
        filters.push_str(
            " AND json_extract(t.payload_json, '$.lineage.relationshipToParent') IS NOT 'subagent'
              AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1",
        );
    }
    if let Some(thread_id) = &query.thread_id {
        let slot = next(&mut bound, SqlValue::Text(thread_id.clone()));
        filters.push_str(&format!(" AND t.thread_id = {slot}"));
    }
    if let Some(project_id) = &query.project_id {
        let slot = next(&mut bound, SqlValue::Text(project_id.clone()));
        filters.push_str(&format!(" AND t.project_id = {slot}"));
    }
    match query.location {
        Some("active") => filters.push_str(" AND t.archived_at IS NULL"),
        Some("archive") => filters.push_str(" AND t.archived_at IS NOT NULL"),
        _ => {}
    }
    if query.unsettled_only {
        filters.push_str(
            " AND json_extract(t.payload_json, '$.settledAt') IS NULL
              AND json_extract(t.payload_json, '$.settledOverride') IS NOT 'settled'",
        );
    }
    if let Some(family_of) = &query.family_of {
        let slot = next(&mut bound, SqlValue::Text(family_of.clone()));
        filters.push_str(&format!(
            " AND CASE WHEN json_valid(t.payload_json)
                THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END = (
                SELECT json_extract(member.payload_json, '$.lineage.rootThreadId')
                FROM orchestration_v2_projection_threads member
                WHERE member.thread_id = {slot}
              )"
        ));
    }
    if let Some(worktree_path) = &query.worktree_path {
        let slot = next(&mut bound, SqlValue::Text(worktree_path.clone()));
        // Matches orchestration_v2_projection_threads_worktree_path_key_idx,
        // so this never scans.
        filters.push_str(&format!(
            r" AND CASE WHEN json_valid(t.payload_json)
                THEN lower(rtrim(replace(trim(json_extract(t.payload_json, '$.worktreePath')), '\', '/'), '/'))
              END = lower(rtrim(replace(trim({slot}), '\', '/'), '/'))"
        ));
    }
    if let Some(thread_ids) = &query.thread_ids {
        let slot = next(&mut bound, SqlValue::Text(id_list(thread_ids)));
        filters.push_str(&format!(
            " AND t.thread_id IN (SELECT value FROM json_each({slot}))"
        ));
    }

    let statement = format!(
        "SELECT
              t.thread_id,
              t.payload_json,
              t.fork_run_ids_json,
              CASE
                WHEN json_extract(t.payload_json, '$.forkedFrom.type') = 'run'
                  AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1
                  THEN json_extract(t.payload_json, '$.forkedFrom.threadId')
                ELSE NULL
              END AS forked_from_run_source_thread_id,
              json_extract(t.payload_json, '$.worktreePath') AS worktree_path,
              presented.run_id AS latest_run_id,
              presented.status AS latest_run_status,
              presented.requested_at AS latest_run_requested_at,
              json_extract(presented.payload_json, '$.startedAt') AS latest_run_started_at,
              presented.completed_at AS latest_run_completed_at,
              EXISTS (
                SELECT 1 FROM orchestration_v2_projection_turn_items stop_request
                  INDEXED BY orchestration_v2_projection_turn_items_stop_request_idx
                WHERE stop_request.thread_id = t.thread_id AND stop_request.run_id = presented.run_id
                  AND stop_request.type = 'run_interrupt_request' AND stop_request.status <> 'cancelled'
              ) AS latest_run_stop_requested,
              {latest_wake} AS latest_run_background_wake,
              active.run_id AS active_run_id,
              active.status AS active_run_status,
              (
                SELECT r.status
                -- Read active runs by status. Walking the ordinal index to skip this sort
                -- reads every run of a thread with none active.
                FROM orchestration_v2_projection_runs r
                  INDEXED BY orchestration_v2_projection_runs_thread_status_idx
                WHERE r.thread_id = t.thread_id
                  AND r.status IN ('preparing', 'starting', 'running', 'waiting')
                  AND NOT {silent_r}
                ORDER BY r.ordinal DESC, r.run_id DESC
                LIMIT 1
              ) AS activity_run_status,
              (
                -- Mirrors orchestrationV2RunWorkStartedAt.
                SELECT COALESCE(
                  json_extract(r.payload_json, '$.workStartedAt'),
                  json_extract(r.payload_json, '$.startedAt'),
                  r.requested_at
                )
                FROM orchestration_v2_projection_runs r
                  INDEXED BY orchestration_v2_projection_runs_thread_status_idx
                WHERE r.thread_id = t.thread_id
                  AND r.status IN ('preparing', 'starting', 'running', 'waiting')
                  AND NOT {silent_r}
                ORDER BY r.ordinal DESC, r.run_id DESC
                LIMIT 1
              ) AS activity_run_started_at,
              (
                SELECT json_extract(session.payload_json, '$.lastError')
                -- Keep bindings outermost: one provider instance can hold every session.
                FROM orchestration_v2_projection_provider_session_bindings binding
                CROSS JOIN orchestration_v2_projection_provider_sessions session
                  ON session.provider_session_id = binding.provider_session_id
                WHERE binding.thread_id = t.thread_id
                  AND session.provider_instance_id = t.provider_instance_id
                ORDER BY session.updated_at DESC, session.provider_session_id DESC
                LIMIT 1
              ) AS last_error,
              (
                SELECT item.payload_json
                FROM orchestration_v2_projection_turn_items item
                WHERE presented.status = 'failed'
                  AND item.thread_id = t.thread_id
                  AND item.run_id = presented.run_id
                  AND item.type = 'error' AND item.status = 'failed'
                  AND item.node_id IS json_extract(presented.payload_json, '$.rootNodeId')
                ORDER BY item.updated_at DESC, item.ordinal DESC, item.turn_item_id DESC
                LIMIT 1
              ) AS terminal_failure_payload_json,
              blocked.run_id AS blocking_run_id,
              blocked.requested_at AS blocking_run_requested_at,
              json_extract(blocked.payload_json, '$.startedAt') AS blocking_run_started_at,
              blocked.completed_at AS blocking_run_completed_at,
              EXISTS (
                SELECT 1 FROM orchestration_v2_projection_turn_items stop_request
                  INDEXED BY orchestration_v2_projection_turn_items_stop_request_idx
                WHERE stop_request.thread_id = t.thread_id AND stop_request.run_id = blocked.run_id
                  AND stop_request.type = 'run_interrupt_request' AND stop_request.status <> 'cancelled'
              ) AS blocking_run_stop_requested,
              {blocked_wake} AS blocking_run_background_wake,
              (
                SELECT item.payload_json
                FROM orchestration_v2_projection_turn_items item
                WHERE item.thread_id = t.thread_id
                  AND item.run_id = blocked.run_id
                  AND item.type = 'error' AND item.status = 'failed'
                  AND item.node_id IS json_extract(blocked.payload_json, '$.rootNodeId')
                ORDER BY item.updated_at DESC, item.ordinal DESC, item.turn_item_id DESC
                LIMIT 1
              ) AS blocking_failure_payload_json,
              (
                SELECT request.payload_json
                FROM orchestration_v2_projection_runtime_requests request
                WHERE request.thread_id = t.thread_id
                  AND request.status = 'pending'
                ORDER BY (request.kind = 'user_input') ASC,
                  request.created_at DESC, request.runtime_request_id DESC
                LIMIT 1
              ) AS pending_request_payload_json,
              (
                SELECT secret.payload_json
                -- Keep runs outermost so completed history is never scanned for a pending secret.
                FROM orchestration_v2_projection_runs r
                  INDEXED BY orchestration_v2_projection_runs_thread_status_idx
                CROSS JOIN orchestration_v2_projection_turn_items secret
                  INDEXED BY orchestration_v2_projection_turn_items_thread_run_idx
                WHERE r.thread_id = t.thread_id
                  AND r.status IN ('preparing', 'starting', 'running', 'waiting')
                  AND secret.thread_id = t.thread_id AND secret.run_id = r.run_id
                  AND secret.type = 'secret_request' AND secret.status = 'waiting'
                ORDER BY secret.updated_at DESC, secret.turn_item_id DESC
                LIMIT 1
              ) AS pending_secret_request_payload_json,
              (
                SELECT link.payload_json
                FROM orchestration_v2_projection_turn_items link
                  INDEXED BY orchestration_v2_projection_turn_items_waiting_link_idx
                WHERE link.thread_id = t.thread_id
                  AND link.type = 'link_request' AND link.status = 'waiting'
                  -- linkCardStillAsks: a later completed run has moved past the card.
                  AND NOT EXISTS (
                    SELECT 1 FROM orchestration_v2_projection_runs later
                    WHERE later.thread_id = t.thread_id AND later.status = 'completed'
                      AND later.requested_at > COALESCE(
                        json_extract(link.payload_json, '$.startedAt'), link.updated_at
                      )
                      AND NOT {silent_later}
                  )
                ORDER BY link.updated_at DESC, link.turn_item_id DESC
                LIMIT 1
              ) AS pending_link_request_payload_json,
              (
                SELECT message.updated_at
                FROM orchestration_v2_projection_messages message
                WHERE message.thread_id = t.thread_id
                  AND message.role = 'user'
                  AND NOT {idle_message}
                ORDER BY message.updated_at DESC, message.message_id DESC
                LIMIT 1
              ) AS latest_user_message_at,
              (
                SELECT message.updated_at
                FROM orchestration_v2_projection_messages message
                WHERE message.thread_id = t.thread_id
                  AND message.role = 'user'
                  AND json_extract(message.payload_json, '$.createdBy') = 'user'
                  AND NOT {idle_message}
                ORDER BY message.updated_at DESC, message.message_id DESC
                LIMIT 1
              ) AS latest_user_authored_message_at,
              EXISTS (
                SELECT 1
                FROM orchestration_v2_projection_plans plan
                WHERE plan.thread_id = t.thread_id
                  AND plan.kind = 'proposed_plan'
                  AND plan.status = 'active'
              ) AS has_actionable_proposed_plan
            FROM orchestration_v2_projection_threads t
            LEFT JOIN orchestration_v2_projection_runs active ON active.run_id = (
              SELECT r.run_id
              FROM orchestration_v2_projection_runs r
                INDEXED BY orchestration_v2_projection_runs_thread_status_idx
              WHERE r.thread_id = t.thread_id
                AND r.status IN ('preparing', 'starting', 'running')
                AND NOT {silent_r}
              ORDER BY r.ordinal DESC, r.run_id DESC
              LIMIT 1
            )
            LEFT JOIN orchestration_v2_projection_runs presented
              ON presented.run_id = {presented}
            LEFT JOIN orchestration_v2_projection_runs blocked ON blocked.run_id = (
              SELECT candidate.run_id
              FROM orchestration_v2_projection_runs candidate
              WHERE candidate.thread_id = t.thread_id
                AND candidate.status <> 'queued'
                AND NOT (
                  candidate.status = 'cancelled'
                  AND json_extract(candidate.payload_json, '$.startedAt') IS NULL
                )
              -- latestExecutedRun: the run that ended last (runRanAfter).
              ORDER BY candidate.completed_at IS NULL DESC, candidate.completed_at DESC,
                candidate.ordinal DESC, candidate.run_id DESC
              LIMIT 1
            ) AND blocked.status = 'failed'
            WHERE {filters}
            ORDER BY t.updated_at ASC, t.thread_id ASC",
        latest_wake = is_background_wake_shell_run("presented"),
        blocked_wake = is_background_wake_shell_run("blocked"),
        silent_r = is_silent_shell_run("r"),
        silent_later = is_silent_shell_run("later"),
        idle_message = is_idle_compaction_message("message"),
        presented = presented_shell_run_id("t.thread_id"),
    );

    let mut prepared = sql.prepare(&statement)?;
    let rows = prepared
        .query_map(rusqlite::params_from_iter(bound.iter()), |row| {
            Ok(ShellRow {
                thread_id: row.get(0)?,
                payload_json: row.get(1)?,
                fork_run_ids_json: row.get(2)?,
                forked_from_run_source_thread_id: row.get(3)?,
                worktree_path: row.get(4)?,
                latest_run_id: row.get(5)?,
                latest_run_status: row.get(6)?,
                latest_run_requested_at: row.get(7)?,
                latest_run_started_at: row.get(8)?,
                latest_run_completed_at: row.get(9)?,
                latest_run_stop_requested: row.get::<_, i64>(10)? == 1,
                latest_run_background_wake: row.get::<_, i64>(11)? == 1,
                active_run_id: row.get(12)?,
                active_run_status: row.get(13)?,
                activity_run_status: row.get(14)?,
                activity_run_started_at: row.get(15)?,
                last_error: row.get(16)?,
                terminal_failure_payload_json: row.get(17)?,
                blocking_run_id: row.get(18)?,
                blocking_run_requested_at: row.get(19)?,
                blocking_run_started_at: row.get(20)?,
                blocking_run_completed_at: row.get(21)?,
                blocking_run_stop_requested: row.get::<_, i64>(22)? == 1,
                blocking_run_background_wake: row.get::<_, i64>(23)? == 1,
                blocking_failure_payload_json: row.get(24)?,
                pending_request_payload_json: row.get(25)?,
                pending_secret_request_payload_json: row.get(26)?,
                pending_link_request_payload_json: row.get(27)?,
                latest_user_message_at: row.get(28)?,
                latest_user_authored_message_at: row.get(29)?,
                has_actionable_proposed_plan: row.get::<_, i64>(30)? == 1,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// `selectShellRunRows`: each fork source's runs, with the rollback time a
/// fork's inherited prefix is measured against.
fn select_shell_run_rows(
    sql: &Connection,
    thread_ids: &[String],
) -> Stored<HashMap<String, RunOrdinals>> {
    let mut runs: HashMap<String, RunOrdinals> = HashMap::new();
    if thread_ids.is_empty() {
        return Ok(runs);
    }
    let mut statement = sql.prepare(
        "SELECT thread_id, run_id, ordinal,
           CASE WHEN status = 'rolled_back' THEN completed_at END AS rolled_back_at
         FROM orchestration_v2_projection_runs
         WHERE thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map([id_list(thread_ids)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, run_id, ordinal, rolled_back_at) in rows {
        runs.entry(thread_id)
            .or_default()
            .insert(run_id, (ordinal, rolled_back_at));
    }
    Ok(runs)
}

/// `selectShellRunItemCounts`: each run's item count, less the queued input a
/// fork does not inherit.
fn select_shell_run_item_counts(
    sql: &Connection,
    thread_ids: &[String],
) -> Stored<HashMap<String, BTreeMap<String, i64>>> {
    let mut counts: HashMap<String, BTreeMap<String, i64>> = HashMap::new();
    if thread_ids.is_empty() {
        return Ok(counts);
    }
    let mut statement = sql.prepare(
        "SELECT per_run.thread_id, per_run.run_key AS run_id,
          per_run.item_count - CASE
            WHEN EXISTS (
              SELECT 1
              FROM orchestration_v2_projection_runs AS run
                INDEXED BY orchestration_v2_projection_runs_run_status_idx
              WHERE run.run_id = per_run.run_key
                AND (
                  run.status IN ('queued', 'cancelled')
                  OR (
                    run.status = 'rolled_back'
                    AND EXISTS (
                      SELECT 1
                      FROM orchestration_v2_projection_run_attempts AS attempt
                      WHERE attempt.run_id = run.run_id
                        AND attempt.status = 'cancelled'
                    )
                  )
                )
            ) THEN (
              SELECT COUNT(*)
              FROM orchestration_v2_projection_turn_items AS held
                INDEXED BY orchestration_v2_projection_turn_items_queued_input_idx
              WHERE held.run_id = per_run.run_key
                AND held.type = 'user_message'
                AND json_valid(held.payload_json)
                AND json_extract(held.payload_json, '$.inputIntent') = 'queued_turn'
                AND NOT EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_runs AS started
                  WHERE started.run_id = held.run_id
                    AND started.status <> 'queued'
                    AND json_extract(started.payload_json, '$.startedAt') IS NOT NULL
                )
            )
            ELSE 0
          END AS item_count
        FROM orchestration_v2_projection_turn_item_counts AS per_run
        WHERE per_run.run_key <> ''
          AND per_run.thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map([id_list(thread_ids)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, run_id, item_count) in rows {
        counts
            .entry(thread_id)
            .or_default()
            .insert(run_id, item_count);
    }
    Ok(counts)
}

/// `selectShellItemCounts`: a thread's visible item count and the items that
/// belong to no run, which a V1 import keeps.
fn select_shell_item_counts(
    sql: &Connection,
    thread_ids: &[String],
) -> Stored<HashMap<String, (i64, i64)>> {
    let mut counts = HashMap::new();
    if thread_ids.is_empty() {
        return Ok(counts);
    }
    let mut statement = sql.prepare(
        "SELECT totals.thread_id,
          totals.item_count - COALESCE((
            SELECT SUM(CASE WHEN r.status = 'rolled_back' THEN counts.item_count ELSE (
              SELECT COUNT(*)
              FROM orchestration_v2_projection_turn_items held
              INDEXED BY orchestration_v2_projection_turn_items_queued_input_idx
              WHERE held.run_id = counts.run_key
                AND held.type = 'user_message'
                AND json_valid(held.payload_json)
                AND json_extract(held.payload_json, '$.inputIntent') = 'queued_turn'
                AND NOT EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_runs AS started
                  WHERE started.run_id = held.run_id
                    AND started.status <> 'queued'
                    AND json_extract(started.payload_json, '$.startedAt') IS NOT NULL
                )
            ) END)
            FROM orchestration_v2_projection_runs r
              INDEXED BY orchestration_v2_projection_runs_hidden_items_idx
            JOIN orchestration_v2_projection_turn_item_counts counts
              ON counts.thread_id = r.thread_id AND counts.run_key = r.run_id
            WHERE r.thread_id = totals.thread_id
              AND r.status IN ('rolled_back', 'queued', 'cancelled')
          ), 0) AS item_count,
          COALESCE((
            SELECT runless.item_count
            FROM orchestration_v2_projection_turn_item_counts runless
            WHERE runless.thread_id = totals.thread_id AND runless.run_key = ''
          ), 0) AS runless_item_count
        FROM orchestration_v2_projection_thread_item_counts totals
        WHERE totals.thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map([id_list(thread_ids)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, item_count, runless) in rows {
        counts.insert(thread_id, (item_count, runless));
    }
    Ok(counts)
}

/// `selectShellProviderThreadRows`.
fn select_shell_provider_thread_rows(
    sql: &Connection,
    thread_ids: &[String],
) -> Stored<HashMap<String, Vec<Value>>> {
    let mut by_thread: HashMap<String, Vec<Value>> = HashMap::new();
    if thread_ids.is_empty() {
        return Ok(by_thread);
    }
    let mut statement = sql.prepare(
        "SELECT thread_id, payload_json
         FROM orchestration_v2_projection_provider_threads
         WHERE thread_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = statement
        .query_map([id_list(thread_ids)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, payload) in rows {
        if let Ok(value) = serde_json::from_str::<Value>(&payload) {
            by_thread.entry(thread_id).or_default().push(value);
        }
    }
    Ok(by_thread)
}

/// `selectShellPendingTurnItemRows`: the open work rows a shell derives
/// `blockedOnThreadWait` and its background tasks from.
fn select_shell_pending_turn_items(
    sql: &Connection,
    thread_ids: &[String],
    active_run_ids: &[String],
) -> Stored<HashMap<String, Vec<Value>>> {
    let mut by_thread: HashMap<String, Vec<Value>> = HashMap::new();
    if thread_ids.is_empty() {
        return Ok(by_thread);
    }
    let active = if active_run_ids.is_empty() {
        String::new()
    } else {
        // Preserve the pending-item partial index; read other work only from
        // running runs.
        "UNION ALL
         SELECT i.thread_id, i.payload_json, NULL AS owning_provider_instance_id
         FROM orchestration_v2_projection_turn_items i
         WHERE i.run_id IN (SELECT value FROM json_each(?2))
           AND i.type IN ('file_change', 'file_search', 'web_search', 'compaction')
           AND i.status IN ('running', 'waiting')"
            .to_owned()
    };
    let statement = format!(
        "SELECT i.thread_id, i.payload_json, p.provider_instance_id AS owning_provider_instance_id
         FROM orchestration_v2_projection_turn_items i
           INDEXED BY orchestration_v2_projection_turn_items_shell_pending_idx
         LEFT JOIN orchestration_v2_projection_provider_threads p
           ON p.provider_thread_id = i.provider_thread_id
         LEFT JOIN orchestration_v2_projection_runs r ON r.run_id = i.run_id
         WHERE i.type IN ('command_execution', 'dynamic_tool', 'subagent')
           AND i.status NOT IN ('completed', 'interrupted', 'failed', 'cancelled')
           AND (i.run_id IS NULL OR r.status <> 'rolled_back')
           AND i.thread_id IN (SELECT value FROM json_each(?1))
         UNION ALL
         SELECT i.thread_id, json_set(i.payload_json, '$.status', 'waiting') AS payload_json,
           NULL AS owning_provider_instance_id
         FROM orchestration_v2_projection_subagents task
           INDEXED BY orchestration_v2_projection_subagents_settled_idx
         CROSS JOIN orchestration_v2_projection_runs r ON r.run_id = task.run_id
         CROSS JOIN orchestration_v2_projection_turn_items i
           INDEXED BY orchestration_v2_projection_turn_items_node_ordinal_idx
           ON i.node_id = task.subagent_id AND i.thread_id = task.thread_id
             AND i.type = 'subagent'
         WHERE task.status IN ('completed', 'interrupted', 'failed', 'cancelled')
           AND r.status <> 'rolled_back'
           AND task.completion_delivery_state IN ('claimed', 'pending')
           AND task.origin = 'app_owned'
           AND task.thread_id IN (SELECT value FROM json_each(?1))
           AND i.status IN ('completed', 'interrupted', 'failed', 'cancelled')
           AND json_extract(r.payload_json, '$.delegatedCompletion.disposition') = 'open'
           AND json_extract(r.payload_json, '$.delegatedCompletion.delivery.messageId') IS NOT NULL
         {active}"
    );
    let mut prepared = sql.prepare(&statement)?;
    let ids = id_list(thread_ids);
    let runs = id_list(active_run_ids);
    let bound: Vec<&dyn rusqlite::ToSql> = if active_run_ids.is_empty() {
        vec![&ids]
    } else {
        vec![&ids, &runs]
    };
    let rows = prepared
        .query_map(&bound[..], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (thread_id, payload) in rows {
        if let Ok(value) = serde_json::from_str::<Value>(&payload) {
            by_thread.entry(thread_id).or_default().push(value);
        }
    }
    Ok(by_thread)
}

/// `shellThreadStateFromRow`.
fn shell_state_from_row(
    row: &ShellRow,
    runs: &HashMap<String, RunOrdinals>,
    run_item_counts: &HashMap<String, BTreeMap<String, i64>>,
    item_counts: &HashMap<String, (i64, i64)>,
    provider_threads: &HashMap<String, Vec<Value>>,
    pending_items: &HashMap<String, Vec<Value>>,
) -> ShellState {
    let thread: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
    let thread_id = text(&thread, "id").unwrap_or_else(|| row.thread_id.clone());
    let parse = |json: &Option<String>| -> Option<Value> {
        json.as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
    };

    // A waiting secret or link card stands in for the pending request when it
    // is at least as new as one, since only the user can answer it.
    let mut waiting_cards: Vec<Value> = [
        parse(&row.pending_secret_request_payload_json),
        parse(&row.pending_link_request_payload_json),
    ]
    .into_iter()
    .flatten()
    .collect();
    waiting_cards.sort_by(|left, right| {
        text(right, "updatedAt")
            .unwrap_or_default()
            .cmp(&text(left, "updatedAt").unwrap_or_default())
    });
    let mut pending_runtime_request = parse(&row.pending_request_payload_json)
        .map(|request| pending_runtime_request_summary(&request))
        .unwrap_or(Value::Null);
    // A card only the user can answer stands in for a pending request when it
    // is at least as new as one.
    let open_to_a_card = pending_runtime_request.is_null()
        || text(&pending_runtime_request, "kind").as_deref() == Some("user_input");
    if open_to_a_card
        && let Some(card) = waiting_cards
            .first()
            .and_then(secret_request_as_pending_input)
    {
        let card_at = text(&card, "createdAt").unwrap_or_default();
        let request_at = text(&pending_runtime_request, "createdAt").unwrap_or_default();
        if pending_runtime_request.is_null() || card_at >= request_at {
            pending_runtime_request = card;
        }
    }

    let mut terminal_failure = parse(&row.terminal_failure_payload_json);
    let mut latest_run_id = row.latest_run_id.clone();
    let mut latest_run_status =
        shell_status_from_stored_run_status(row.latest_run_status.as_deref());
    let mut latest_run_requested_at = row.latest_run_requested_at.clone();
    let mut latest_run_started_at = row.latest_run_started_at.clone();
    let mut latest_run_completed_at = row.latest_run_completed_at.clone();
    let mut latest_run_stop_requested = row.latest_run_stop_requested;
    let mut latest_run_background_wake = row.latest_run_background_wake;
    // A usage-limit failure blocks the queue, so the shell presents that run
    // instead of the newest one.
    if let Some(blocking_failure) = usage_limit_blocking_failure(row) {
        terminal_failure = Some(blocking_failure);
        latest_run_id = row.blocking_run_id.clone();
        latest_run_stop_requested = row.blocking_run_stop_requested;
        latest_run_background_wake = row.blocking_run_background_wake;
        latest_run_status = "failed".to_owned();
        latest_run_requested_at = row.blocking_run_requested_at.clone();
        latest_run_started_at = row.blocking_run_started_at.clone();
        latest_run_completed_at = row.blocking_run_completed_at.clone();
    }
    let error = thread_error_summary(
        terminal_failure.as_ref().and_then(failure_of).as_ref(),
        row.last_error.as_deref(),
    );

    let thread_provider_threads = provider_threads
        .get(&thread_id)
        .cloned()
        .unwrap_or_default();
    let thread_pending_items = pending_items.get(&thread_id).cloned().unwrap_or_default();
    let (item_count, runless_item_count) = item_counts.get(&thread_id).copied().unwrap_or((0, 0));

    ShellState {
        latest_run_id,
        latest_run_status,
        latest_run_requested_at,
        latest_run_started_at,
        latest_run_completed_at,
        latest_run_stop_requested,
        latest_run_background_wake,
        active_run_id: row.active_run_id.clone(),
        blocked_on_thread_wait: derive_blocked_on_thread_wait(
            row.active_run_id
                .as_deref()
                .filter(|_| row.active_run_status.as_deref() == Some("running")),
            &thread_pending_items,
        ),
        activity_run_started_at: row.activity_run_started_at.clone(),
        activity_run_status: row.activity_run_status.clone().filter(|status| {
            matches!(
                status.as_str(),
                "preparing" | "starting" | "running" | "waiting"
            )
        }),
        usage_limit_reset_at: error.usage_limit_reset_at,
        last_error: error.message,
        last_error_class: error.class,
        last_error_code: error.code,
        pending_runtime_request,
        latest_user_message_at: row.latest_user_message_at.clone(),
        latest_user_authored_message_at: row.latest_user_authored_message_at.clone(),
        has_actionable_proposed_plan: row.has_actionable_proposed_plan,
        provider_instance_history: provider_instance_history_for_shell(
            &thread_id,
            &thread_provider_threads,
        ),
        goal: active_provider_goal_for_shell(
            &thread_provider_threads,
            text(&thread, "activeProviderThreadId").as_deref(),
        ),
        item_count,
        runless_item_count,
        runs: runs.get(&thread_id).cloned().unwrap_or_default(),
        inherited_run_ids: row.fork_run_ids_json.as_deref().and_then(|json| {
            serde_json::from_str::<Vec<String>>(json)
                .ok()
                .map(|ids| ids.into_iter().collect())
        }),
        item_count_by_run: run_item_counts.get(&thread_id).cloned().unwrap_or_default(),
        thread,
    }
}

/// `shellFromState`.
fn shell_from_state(state: &ShellState, visible_item_count: i64) -> Value {
    let thread = &state.thread;
    let mut shell = Map::new();
    let mut set = |key: &str, value: Value| {
        shell.insert(key.to_owned(), value);
    };
    // Required fields the stored payload carries straight through.
    for key in [
        "createdBy",
        "creationSource",
        "id",
        "projectId",
        "title",
        "providerInstanceId",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "branch",
        "worktreePath",
        "lineage",
        "forkedFrom",
        "activeProviderThreadId",
        "createdAt",
        "archivedAt",
        "settledOverride",
        "settledAt",
        "deletedAt",
    ] {
        set(key, thread.get(key).cloned().unwrap_or(Value::Null));
    }
    set("pullRequests", thread_pull_requests_of(thread));
    // Optional fields, present only when the payload has them.
    for key in [
        "linkedPullRequest",
        "branchPullRequest",
        "issues",
        "activeOrderKey",
        "historyOrigin",
        "linkOrigin",
        "delegatedFrom",
        "workflowRun",
        "handoff",
        "toolOverrides",
    ] {
        if let Some(value) = thread.get(key) {
            set(key, value.clone());
        }
    }
    if thread
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| !tags.is_empty())
    {
        set("tags", thread["tags"].clone());
    }
    // Fields the payload keeps but the shell reports as null when absent.
    for key in [
        "unsettledAt",
        "snoozedUntil",
        "snoozedAt",
        "pinnedAt",
        "autoSettleDisabledAt",
        "pinOrderKey",
        "lastVisitedAt",
        "opens",
        "titleRegeneration",
        "lastTitleRegeneration",
        "limitRecovery",
    ] {
        set(
            key,
            thread
                .get(key)
                .cloned()
                .filter(|value| !value.is_null())
                .unwrap_or(Value::Null),
        );
    }
    set("latestRunId", json!(state.latest_run_id));
    set("latestRunRequestedAt", json!(state.latest_run_requested_at));
    set("latestRunStartedAt", json!(state.latest_run_started_at));
    set("latestRunCompletedAt", json!(state.latest_run_completed_at));
    set(
        "latestRunStopRequested",
        json!(state.latest_run_stop_requested),
    );
    set(
        "latestRunBackgroundWake",
        json!(state.latest_run_background_wake),
    );
    set("activeRunId", json!(state.active_run_id));
    set("blockedOnThreadWait", json!(state.blocked_on_thread_wait));
    set("activityRunStatus", json!(state.activity_run_status));
    set("activityRunStartedAt", json!(state.activity_run_started_at));
    set("status", json!(state.latest_run_status));
    set("lastError", json!(state.last_error));
    set("lastErrorClass", json!(state.last_error_class));
    set("lastErrorCode", json!(state.last_error_code));
    set("usageLimitResetAt", json!(state.usage_limit_reset_at));
    set(
        "pendingRuntimeRequest",
        state.pending_runtime_request.clone(),
    );
    set(
        "pendingGuestMessageCount",
        json!(pending_guest_message_count(thread)),
    );
    // `shellFromState` always sends null here; a list row shows no message.
    set("latestVisibleMessage", Value::Null);
    set("latestUserMessageAt", json!(state.latest_user_message_at));
    set(
        "latestUserAuthoredMessageAt",
        json!(state.latest_user_authored_message_at),
    );
    set(
        "hasActionableProposedPlan",
        json!(state.has_actionable_proposed_plan),
    );
    // Gap: derivePendingBackgroundWork is not ported yet, so a thread with
    // open background work reports none. The field decodes as empty.
    set("pendingBackgroundTasks", json!([]));
    set(
        "providerInstanceHistory",
        json!(state.provider_instance_history),
    );
    set("goal", state.goal.clone());
    set("itemCount", json!(state.item_count));
    set("visibleItemCount", json!(visible_item_count));
    set(
        "updatedAt",
        thread.get("updatedAt").cloned().unwrap_or(Value::Null),
    );
    Value::Object(shell)
}

/// `visibleItemCountForShell`: a fork counts the prefix it inherited from its
/// source, then its own items.
fn visible_item_count_for_shell(
    thread_id: &str,
    states: &BTreeMap<String, ShellState>,
    seen: &mut HashSet<String>,
) -> i64 {
    let Some(state) = states.get(thread_id) else {
        return 0;
    };
    let Some((source_thread_id, run_id)) = inherited_run_fork(&state.thread) else {
        return state.item_count;
    };
    if !seen.insert(thread_id.to_owned()) {
        return state.item_count;
    }
    let Some(source) = states.get(&source_thread_id) else {
        return state.item_count;
    };
    let inherited_prefix = if inherited_run_fork(&source.thread).is_some() {
        visible_item_count_for_shell(&source_thread_id, states, seen) - source.item_count
    } else {
        0
    };
    inherited_prefix
        + item_count_through_run(
            source,
            &run_id,
            text(&state.thread, "createdAt").as_deref(),
            state.inherited_run_ids.as_ref(),
        )
        + 1
        + state.item_count
}

/// `inheritedRunFork`: the source thread and run a fork continues from.
fn inherited_run_fork(thread: &Value) -> Option<(String, String)> {
    let forked_from = thread.get("forkedFrom")?;
    if forked_from.get("type")?.as_str()? != "run" {
        return None;
    }
    if thread
        .get("lineage")
        .and_then(|lineage| lineage.get("sideChat"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return None;
    }
    Some((text(forked_from, "threadId")?, text(forked_from, "runId")?))
}

/// `itemCountThroughRun`.
fn item_count_through_run(
    state: &ShellState,
    run_id: &str,
    fork_created_at: Option<&str>,
    inherited_run_ids: Option<&HashSet<String>>,
) -> i64 {
    let Some((run_ordinal, _)) = state.runs.get(run_id) else {
        return 0;
    };
    let mut count = if text(&state.thread, "historyOrigin").as_deref() == Some("v1_import") {
        state.runless_item_count
    } else {
        0
    };
    for (item_run_id, item_count) in &state.item_count_by_run {
        let Some((ordinal, rolled_back_at)) = state.runs.get(item_run_id) else {
            continue;
        };
        if ordinal > run_ordinal {
            continue;
        }
        let inherited = match inherited_run_ids {
            Some(ids) => ids.contains(item_run_id),
            // A run rolled back before the fork existed left no history in it.
            None => !matches!(
                (rolled_back_at.as_deref(), fork_created_at),
                (Some(rolled_back), Some(created)) if rolled_back < created
            ),
        };
        if inherited {
            count += item_count;
        }
    }
    count
}

/// `shellStatusFromStoredRunStatus`.
fn shell_status_from_stored_run_status(status: Option<&str>) -> String {
    match status {
        None => "idle".to_owned(),
        Some(
            status @ ("preparing" | "queued" | "starting" | "running" | "waiting" | "completed"
            | "interrupted" | "failed" | "cancelled" | "rolled_back"),
        ) => status.to_owned(),
        Some(_) => "failed".to_owned(),
    }
}

struct ErrorSummary {
    usage_limit_reset_at: Option<String>,
    message: Option<String>,
    class: Option<String>,
    code: Option<String>,
}

/// `threadErrorSummary`: a session error that differs from the run's failure
/// wins, and then the failure's class and code no longer describe it.
fn thread_error_summary(failure: Option<&Value>, session_error: Option<&str>) -> ErrorSummary {
    let failure_message = failure.and_then(|failure| text(failure, "message"));
    let current = match session_error {
        Some(error) if Some(error) != failure_message.as_deref() => None,
        _ => failure,
    };
    let class = current.and_then(|failure| text(failure, "class"));
    ErrorSummary {
        usage_limit_reset_at: match class.as_deref() {
            Some("usage_limit") => current.and_then(|failure| text(failure, "resetAt")),
            _ => None,
        },
        message: session_error.map(str::to_owned).or(failure_message),
        code: current.and_then(|failure| text(failure, "code")),
        class,
    }
}

/// The failure of an `error` turn item, which carries the run's own failure.
fn failure_of(item: &Value) -> Option<Value> {
    (item.get("type")?.as_str()? == "error")
        .then(|| item.get("failure").cloned())
        .flatten()
}

/// `pendingRuntimeRequestSummary`.
fn pending_runtime_request_summary(request: &Value) -> Value {
    json!({
        "id": request.get("id").cloned().unwrap_or(Value::Null),
        "kind": request.get("kind").cloned().unwrap_or(Value::Null),
        "createdAt": request.get("createdAt").cloned().unwrap_or(Value::Null),
        "blocking": request
            .get("responseCapability")
            .and_then(|capability| capability.get("type"))
            .and_then(Value::as_str)
            != Some("message"),
    })
}

/// `secretRequestAsPendingInput`: a card only the user can answer stands in
/// for a pending request.
fn secret_request_as_pending_input(item: &Value) -> Option<Value> {
    let kind = item.get("type")?.as_str()?;
    if !matches!(kind, "secret_request" | "link_request") {
        return None;
    }
    if item.get("nodeId").is_none_or(Value::is_null) {
        return None;
    }
    Some(json!({
        "id": item.get("id").cloned().unwrap_or(Value::Null),
        "kind": "user_input",
        "createdAt": item
            .get("startedAt")
            .filter(|value| !value.is_null())
            .or_else(|| item.get("updatedAt"))
            .cloned()
            .unwrap_or(Value::Null),
        "blocking": true,
        "userOnly": true,
    }))
}

/// `providerInstanceHistoryForShell`: the thread's own provider threads, in
/// the order they were created, each instance named once.
fn provider_instance_history_for_shell(thread_id: &str, provider_threads: &[Value]) -> Vec<String> {
    let mut own: Vec<&Value> = provider_threads
        .iter()
        .filter(|thread| text(thread, "appThreadId").as_deref() == Some(thread_id))
        .filter(|thread| thread.get("ownerNodeId").is_none_or(Value::is_null))
        .collect();
    own.sort_by(|left, right| {
        text(left, "createdAt")
            .cmp(&text(right, "createdAt"))
            .then_with(|| text(left, "id").cmp(&text(right, "id")))
    });
    let mut history: Vec<String> = Vec::new();
    for thread in own {
        if let Some(instance) = text(thread, "providerInstanceId")
            && !history.contains(&instance)
        {
            history.push(instance);
        }
    }
    history
}

/// `activeProviderGoalForShell`.
fn active_provider_goal_for_shell(
    provider_threads: &[Value],
    active_provider_thread_id: Option<&str>,
) -> Value {
    provider_threads
        .iter()
        .find(|thread| text(thread, "id").as_deref() == active_provider_thread_id)
        .and_then(|thread| thread.get("goal").cloned())
        .filter(|goal| !goal.is_null())
        .unwrap_or(Value::Null)
}

/// `pendingGuestMessageCount`.
fn pending_guest_message_count(thread: &Value) -> usize {
    thread
        .get("guestShare")
        .and_then(|share| share.get("messages"))
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .filter(|message| text(message, "status").as_deref() == Some("pending"))
                .count()
        })
        .unwrap_or(0)
}

/// `threadPullRequestsOf`. Migration 064 canonicalized stored links, so a
/// current database always holds the array. Gap: the legacy single-link
/// fallback needs the source-control host registry and is not ported.
fn thread_pull_requests_of(thread: &Value) -> Value {
    thread
        .get("pullRequests")
        .cloned()
        .unwrap_or_else(|| json!([]))
}

/// `deriveBlockedOnThreadWait`: a running run whose only open execution rows
/// are waits on another thread.
fn derive_blocked_on_thread_wait(active_run_id: Option<&str>, turn_items: &[Value]) -> bool {
    /// `EXECUTION_TURN_ITEM_TYPES`.
    const EXECUTION: &[&str] = &[
        "command_execution",
        "dynamic_tool",
        "subagent",
        "file_change",
        "file_search",
        "web_search",
        "compaction",
    ];
    let Some(active_run_id) = active_run_id else {
        return false;
    };
    let mut has_wait = false;
    for item in turn_items {
        let kind = text(item, "type").unwrap_or_default();
        let status = text(item, "status").unwrap_or_default();
        if text(item, "runId").as_deref() != Some(active_run_id)
            || !EXECUTION.contains(&kind.as_str())
            || !matches!(status.as_str(), "running" | "waiting")
            // App-owned rows track the child, including the child a blocking
            // delegate is waiting for.
            || (kind == "subagent" && text(item, "origin").as_deref() == Some("app_owned"))
        {
            continue;
        }
        if kind != "dynamic_tool" {
            return false;
        }
        let tool = resolve_wait_tool_id(text(item, "toolName").as_deref());
        let waits = tool.as_deref() == Some("t3_thread_wait")
            || (tool.as_deref() == Some("delegate_task")
                && item
                    .get("input")
                    .and_then(|input| input.get("mode"))
                    .and_then(Value::as_str)
                    == Some("wait"));
        if !waits {
            return false;
        }
        has_wait = true;
    }
    has_wait
}

/// `resolveT3McpToolId`, restricted to the two ids this read asks about. Any
/// other known tool makes `deriveBlockedOnThreadWait` return false either
/// way, so the restriction does not change its answer.
fn resolve_wait_tool_id(tool_name: Option<&str>) -> Option<String> {
    /// The tool ids `deriveBlockedOnThreadWait` treats as a wait.
    const WAIT_TOOLS: [&str; 2] = ["t3_thread_wait", "delegate_task"];
    /// `T3_MCP_SERVER_ALIASES`, the server names the tool may be namespaced
    /// under, longest first so `t3-code-direct` wins over `t3-code`.
    const SERVERS: [&str; 5] = [
        "t3-code-direct",
        "t3_code_direct",
        "t3code",
        "t3-code",
        "t3_code",
    ];
    /// What may separate the server name from the tool name.
    const SEPARATORS: [&str; 6] = ["__", "_", "-", ".", ":", "/"];

    // `normalizeT3McpToolLabel` drops the " complete" an OpenCode label ends
    // with, then the name is matched without case.
    let label = tool_name?.trim();
    let lowered = label.to_lowercase();
    let bare = ["  complete", " completed", " complete"]
        .iter()
        .find_map(|suffix| lowered.strip_suffix(suffix))
        .unwrap_or(&lowered)
        .trim();
    // `mcp__<server>__<tool>`, and the same with one separator.
    let tail = bare
        .strip_prefix("mcp__")
        .or_else(|| bare.strip_prefix("mcp_"));
    for candidate in [tail.unwrap_or(bare), bare] {
        if let Some(tool) = WAIT_TOOLS.iter().find(|tool| candidate == **tool) {
            return Some((*tool).to_owned());
        }
        for server in SERVERS {
            let Some(rest) = candidate.strip_prefix(server) else {
                continue;
            };
            for separator in SEPARATORS {
                if let Some(tool) = rest.strip_prefix(separator)
                    && WAIT_TOOLS.contains(&tool)
                {
                    return Some(tool.to_owned());
                }
            }
        }
    }
    // An OpenCode 2 thread prefix can hold underscores, so a name under the
    // `t3-code-` server takes the longest known tool-name suffix.
    if !bare.starts_with("t3-code-") {
        return None;
    }
    WAIT_TOOLS
        .iter()
        .filter(|tool| bare.ends_with(&format!("_{tool}")))
        .max_by_key(|tool| tool.len())
        .map(|tool| (*tool).to_owned())
}

/// `shellForkSourceIds`.
fn fork_source_ids<'a>(rows: impl Iterator<Item = &'a ShellRow>) -> Vec<String> {
    let mut seen = HashSet::new();
    rows.filter_map(|row| row.forked_from_run_source_thread_id.clone())
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

/// `normalizeProjectPathForComparison`.
pub fn normalize_project_path(path: &str) -> String {
    let replaced = path.trim().replace('\\', "/");
    replaced.trim_end_matches('/').to_lowercase()
}

/// An id list as the JSON array the original's `json_each` filters read.
pub fn id_list(ids: &[String]) -> String {
    serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_owned())
}

/// A string field of a JSON value, when it is a string.
pub fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}
