//! Scheduled tasks in SQLite, in the original's tables and columns (its
//! migrations 057, 067, 080 and 126 applied), so rows read the same way.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde_json::{Value, json};

use super::schedule::Schedule;

pub const STORE_FILE: &str = "scheduled-tasks.sqlite";
pub const WEBHOOK_ROUTE_PREFIX: &str = "/api/hooks";

const SCHEMA: &str = "
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS scheduled_tasks (
  task_id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  prompt TEXT NOT NULL,
  enabled INTEGER NOT NULL,
  schedule_json TEXT NOT NULL,
  project_id TEXT NOT NULL,
  thread_id TEXT,
  workspace_strategy_json TEXT NOT NULL,
  model_selection_json TEXT NOT NULL,
  runtime_mode TEXT NOT NULL,
  interaction_mode TEXT NOT NULL,
  created_by TEXT NOT NULL,
  creation_source TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  next_run_at TEXT,
  last_run_at TEXT,
  last_run_status TEXT NOT NULL,
  last_run_error TEXT,
  run_count INTEGER NOT NULL,
  webhook_token TEXT,
  webhook_secret TEXT,
  last_run_webhook_delivery_id TEXT,
  thread_mode TEXT NOT NULL DEFAULT 'new_thread',
  pending_outcome_thread_id TEXT,
  pending_outcome_message_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_due
  ON scheduled_tasks(enabled, next_run_at) WHERE enabled = 1 AND next_run_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_project ON scheduled_tasks(project_id, updated_at);
CREATE TABLE IF NOT EXISTS scheduled_task_webhook_deliveries (
  delivery_id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL,
  received_at TEXT NOT NULL,
  method TEXT NOT NULL,
  query TEXT NOT NULL,
  headers_json TEXT NOT NULL,
  body TEXT NOT NULL,
  body_bytes INTEGER NOT NULL,
  body_truncated INTEGER NOT NULL,
  outcome TEXT NOT NULL,
  signature_verified INTEGER NOT NULL,
  missing_fields_json TEXT NOT NULL,
  rendered_prompt TEXT,
  error TEXT
);
CREATE INDEX IF NOT EXISTS idx_scheduled_task_webhook_deliveries_task
  ON scheduled_task_webhook_deliveries(task_id, received_at);
CREATE TABLE IF NOT EXISTS scheduled_task_webhook_replay_keys (
  task_id TEXT NOT NULL REFERENCES scheduled_tasks(task_id) ON DELETE CASCADE,
  replay_key TEXT NOT NULL,
  delivery_id TEXT NOT NULL,
  expires_at INTEGER NOT NULL,
  PRIMARY KEY (task_id, replay_key)
);
CREATE INDEX IF NOT EXISTS idx_webhook_replay_expiry ON scheduled_task_webhook_replay_keys(expires_at);
CREATE INDEX IF NOT EXISTS idx_webhook_replay_delivery ON scheduled_task_webhook_replay_keys(delivery_id);
CREATE TABLE IF NOT EXISTS scheduled_task_webhook_pending (
  delivery_id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES scheduled_tasks(task_id) ON DELETE CASCADE,
  coalesce_key TEXT NOT NULL,
  due_at INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'pending',
  task_json TEXT NOT NULL,
  request_json TEXT NOT NULL,
  delivery_ids_json TEXT NOT NULL
);
";

const TASK_COLUMNS: &str = "task_id, title, prompt, enabled, schedule_json, project_id, thread_id,
  thread_mode, workspace_strategy_json, model_selection_json, runtime_mode, interaction_mode,
  created_by, creation_source, created_at, updated_at, next_run_at, last_run_at, last_run_status,
  last_run_error, run_count, webhook_token, webhook_secret";

/// The read model of one task, as `ScheduledTask` describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub enabled: bool,
    pub schedule: Schedule,
    pub project_id: String,
    pub thread_id: Option<String>,
    pub thread_mode: String,
    pub workspace_strategy: Value,
    pub model_selection: Value,
    pub runtime_mode: String,
    pub interaction_mode: String,
    pub created_by: String,
    pub creation_source: String,
    pub created_at: String,
    pub updated_at: String,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_run_status: String,
    pub last_run_error: Option<String>,
    pub run_count: i64,
    /// The URL path with its token, for a webhook task.
    pub webhook_path: Option<String>,
    pub webhook_has_secret: bool,
}

impl Task {
    /// `with_webhook` is false for a session that may not see webhook URLs.
    pub fn to_json(&self, with_webhook: bool) -> Value {
        let mut task = json!({
            "id": self.id,
            "title": self.title,
            "prompt": self.prompt,
            "enabled": self.enabled,
            "schedule": self.schedule.to_json(),
            "projectId": self.project_id,
            "threadId": self.thread_id,
            "threadMode": self.thread_mode,
            "workspaceStrategy": self.workspace_strategy,
            "modelSelection": self.model_selection,
            "runtimeMode": self.runtime_mode,
            "interactionMode": self.interaction_mode,
            "createdBy": self.created_by,
            "creationSource": self.creation_source,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
            "nextRunAt": self.next_run_at,
            "lastRunAt": self.last_run_at,
            "lastRunStatus": self.last_run_status,
            "lastRunError": self.last_run_error,
            "runCount": self.run_count,
        });
        if let (true, Some(path)) = (with_webhook, &self.webhook_path) {
            // The relay is not ported, so there is no public URL, as in the
            // original without a relay.
            task["webhook"] = json!({
                "path": path,
                "url": null,
                "hasSecret": self.webhook_has_secret,
            });
        }
        task
    }
}

/// One task as the original row holds it, with its webhook credentials.
pub struct TaskRow {
    pub task: Task,
    pub webhook_token: Option<String>,
    pub webhook_secret: Option<String>,
}

/// Credentials a save writes: `None` token clears it, as for a non-webhook task.
pub struct WebhookWrite {
    pub token: Option<String>,
    pub secret: Option<String>,
    pub secret_changed: bool,
}

#[derive(Debug)]
pub enum StoreError {
    Sql,
    /// A row that does not decode as `ScheduledTask`.
    Corrupt,
}

impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        StoreError::Sql
    }
}

pub struct Store {
    conn: Mutex<Connection>,
}

/// `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn webhook_path(task_id: &str, token: &str) -> String {
    format!(
        "{WEBHOOK_ROUTE_PREFIX}/{}/{token}",
        encode_uri_component(task_id)
    )
}

struct RawRow {
    id: String,
    title: String,
    prompt: String,
    enabled: i64,
    schedule_json: String,
    project_id: String,
    thread_id: Option<String>,
    thread_mode: String,
    workspace_strategy_json: String,
    model_selection_json: String,
    runtime_mode: String,
    interaction_mode: String,
    created_by: String,
    creation_source: String,
    created_at: String,
    updated_at: String,
    next_run_at: Option<String>,
    last_run_at: Option<String>,
    last_run_status: String,
    last_run_error: Option<String>,
    run_count: i64,
    webhook_token: Option<String>,
    webhook_secret: Option<String>,
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<RawRow> {
    Ok(RawRow {
        id: row.get("task_id")?,
        title: row.get("title")?,
        prompt: row.get("prompt")?,
        enabled: row.get("enabled")?,
        schedule_json: row.get("schedule_json")?,
        project_id: row.get("project_id")?,
        thread_id: row.get("thread_id")?,
        thread_mode: row.get("thread_mode")?,
        workspace_strategy_json: row.get("workspace_strategy_json")?,
        model_selection_json: row.get("model_selection_json")?,
        runtime_mode: row.get("runtime_mode")?,
        interaction_mode: row.get("interaction_mode")?,
        created_by: row.get("created_by")?,
        creation_source: row.get("creation_source")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        next_run_at: row.get("next_run_at")?,
        last_run_at: row.get("last_run_at")?,
        last_run_status: row.get("last_run_status")?,
        last_run_error: row.get("last_run_error")?,
        run_count: row.get("run_count")?,
        webhook_token: row.get("webhook_token")?,
        webhook_secret: row.get("webhook_secret")?,
    })
}

/// The original's `decodeRow`: a row that is not a `ScheduledTask` fails.
fn decode_row(row: RawRow) -> Result<TaskRow, StoreError> {
    let corrupt = || StoreError::Corrupt;
    let schedule = serde_json::from_str::<Value>(&row.schedule_json)
        .ok()
        .and_then(|value| Schedule::from_stored(&value).ok())
        .ok_or_else(corrupt)?;
    let object = |text: &str| {
        serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(corrupt)
    };
    let workspace_strategy = object(&row.workspace_strategy_json)?;
    let model_selection = object(&row.model_selection_json)?;
    if !["new_thread", "continue", "fresh_session"].contains(&row.thread_mode.as_str())
        || !["never", "running", "succeeded", "failed"].contains(&row.last_run_status.as_str())
        || row.run_count < 0
    {
        return Err(corrupt());
    }
    let webhook_path = match (&schedule, &row.webhook_token) {
        (Schedule::Webhook(_), Some(token)) => Some(webhook_path(&row.id, token)),
        _ => None,
    };
    Ok(TaskRow {
        task: Task {
            id: row.id,
            title: row.title,
            prompt: row.prompt,
            enabled: row.enabled == 1,
            schedule,
            project_id: row.project_id,
            thread_id: row.thread_id,
            thread_mode: row.thread_mode,
            workspace_strategy,
            model_selection,
            runtime_mode: row.runtime_mode,
            interaction_mode: row.interaction_mode,
            created_by: row.created_by,
            creation_source: row.creation_source,
            created_at: row.created_at,
            updated_at: row.updated_at,
            next_run_at: row.next_run_at,
            last_run_at: row.last_run_at,
            last_run_status: row.last_run_status,
            last_run_error: row.last_run_error,
            run_count: row.run_count,
            webhook_path,
            webhook_has_secret: row.webhook_secret.is_some(),
        },
        webhook_token: row.webhook_token,
        webhook_secret: row.webhook_secret,
    })
}

/// One logged webhook request.
pub struct DeliveryRow {
    pub delivery_id: String,
    pub task_id: String,
    pub received_at: String,
    pub method: String,
    pub query: String,
    pub headers_json: String,
    pub body: String,
    pub body_bytes: i64,
    pub body_truncated: bool,
    pub outcome: String,
    pub signature_verified: bool,
    pub missing_fields_json: String,
    pub rendered_prompt: Option<String>,
    pub error: Option<String>,
    pub pending_window: bool,
}

const DELIVERY_SELECT: &str = "SELECT d.delivery_id, d.task_id, d.received_at, d.method, d.query,
  d.headers_json, d.body, d.body_bytes, d.body_truncated, d.outcome, d.signature_verified,
  d.missing_fields_json, d.rendered_prompt, d.error,
  EXISTS (SELECT 1 FROM scheduled_task_webhook_pending p
    WHERE p.delivery_id = d.delivery_id AND p.state IN ('pending', 'dispatching')) AS pending_window
  FROM scheduled_task_webhook_deliveries d";

fn delivery_row(row: &Row<'_>) -> rusqlite::Result<DeliveryRow> {
    Ok(DeliveryRow {
        delivery_id: row.get(0)?,
        task_id: row.get(1)?,
        received_at: row.get(2)?,
        method: row.get(3)?,
        query: row.get(4)?,
        headers_json: row.get(5)?,
        body: row.get(6)?,
        body_bytes: row.get(7)?,
        body_truncated: row.get::<_, i64>(8)? == 1,
        outcome: row.get(9)?,
        signature_verified: row.get::<_, i64>(10)? == 1,
        missing_fields_json: row.get(11)?,
        rendered_prompt: row.get(12)?,
        error: row.get(13)?,
        pending_window: row.get::<_, i64>(14)? == 1,
    })
}

impl Store {
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        std::fs::create_dir_all(state_dir).map_err(|_| StoreError::Sql)?;
        let conn = Connection::open(state_dir.join(STORE_FILE))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Newest first by creation, as the original lists them: toggles and runs
    /// rewrite `updated_at`, and clients render this order as-is.
    pub fn list(&self) -> Result<Vec<TaskRow>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM scheduled_tasks ORDER BY created_at DESC, task_id ASC"
        ))?;
        let rows = statement
            .query_map([], read_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter().map(decode_row).collect()
    }

    pub fn find(&self, id: &str) -> Result<Option<TaskRow>, StoreError> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {TASK_COLUMNS} FROM scheduled_tasks WHERE task_id = ?1"),
                [id],
                read_row,
            )
            .optional()?;
        row.map(decode_row).transpose()
    }

    /// The original's `saveTask`: run-state columns stay with the row, a save
    /// without a thread keeps any thread but the one it unbinds, only rotation
    /// changes a live token, and with `require_existing` a deleted task stays
    /// deleted. Returns false when nothing was written.
    pub fn save(
        &self,
        task: &Task,
        require_existing: bool,
        kept_schedule: Option<&Schedule>,
        unbound_thread_id: Option<&str>,
        webhook: &WebhookWrite,
    ) -> Result<bool, StoreError> {
        let schedule_json = task.schedule.to_json().to_string();
        let kept_json = kept_schedule.map(|schedule| schedule.to_json().to_string());
        let written = self
            .conn()
            .query_row(
                "INSERT INTO scheduled_tasks (
                  task_id, title, prompt, enabled, schedule_json, project_id, thread_id,
                  thread_mode, workspace_strategy_json, model_selection_json, runtime_mode,
                  interaction_mode, created_by, creation_source, created_at, updated_at,
                  next_run_at, last_run_at, last_run_status, last_run_error, run_count,
                  webhook_token, webhook_secret)
                SELECT :id, :title, :prompt, :enabled, :schedule, :project, :thread, :mode,
                  :strategy, :model, :runtime, :interaction, :created_by, :source, :created_at,
                  :updated_at, :next_run_at, :last_run_at, :status, :error, :run_count,
                  :token, :secret
                WHERE :require_existing = 0
                   OR EXISTS (SELECT 1 FROM scheduled_tasks WHERE task_id = :id)
                ON CONFLICT (task_id) DO UPDATE SET
                  title = excluded.title,
                  prompt = excluded.prompt,
                  enabled = excluded.enabled,
                  schedule_json = excluded.schedule_json,
                  project_id = excluded.project_id,
                  thread_id = CASE
                    WHEN excluded.thread_mode = 'new_thread' THEN NULL
                    WHEN excluded.project_id != scheduled_tasks.project_id THEN excluded.thread_id
                    ELSE COALESCE(excluded.thread_id, NULLIF(scheduled_tasks.thread_id, :unbound))
                  END,
                  thread_mode = excluded.thread_mode,
                  workspace_strategy_json = excluded.workspace_strategy_json,
                  model_selection_json = excluded.model_selection_json,
                  runtime_mode = excluded.runtime_mode,
                  interaction_mode = excluded.interaction_mode,
                  updated_at = excluded.updated_at,
                  next_run_at = CASE
                    WHEN :kept_present = 1
                      AND scheduled_tasks.schedule_json IN (excluded.schedule_json, :kept)
                      AND scheduled_tasks.enabled = excluded.enabled
                    THEN scheduled_tasks.next_run_at
                    ELSE excluded.next_run_at
                  END,
                  webhook_token = CASE
                    WHEN excluded.webhook_token IS NULL THEN NULL
                    ELSE COALESCE(scheduled_tasks.webhook_token, excluded.webhook_token)
                  END,
                  webhook_secret = CASE
                    WHEN :secret_changed = 1 THEN excluded.webhook_secret
                    ELSE scheduled_tasks.webhook_secret
                  END
                RETURNING task_id",
                named_params! {
                    ":id": task.id,
                    ":title": task.title,
                    ":prompt": task.prompt,
                    ":enabled": i64::from(task.enabled),
                    ":schedule": schedule_json,
                    ":project": task.project_id,
                    ":thread": task.thread_id,
                    ":mode": task.thread_mode,
                    ":strategy": task.workspace_strategy.to_string(),
                    ":model": task.model_selection.to_string(),
                    ":runtime": task.runtime_mode,
                    ":interaction": task.interaction_mode,
                    ":created_by": task.created_by,
                    ":source": task.creation_source,
                    ":created_at": task.created_at,
                    ":updated_at": task.updated_at,
                    ":next_run_at": task.next_run_at,
                    ":last_run_at": task.last_run_at,
                    ":status": task.last_run_status,
                    ":error": task.last_run_error,
                    ":run_count": task.run_count,
                    ":token": webhook.token,
                    ":secret": webhook.secret,
                    ":require_existing": i64::from(require_existing),
                    ":unbound": unbound_thread_id,
                    ":kept_present": i64::from(kept_json.is_some()),
                    ":kept": kept_json,
                    ":secret_changed": i64::from(webhook.secret_changed),
                },
                |_| Ok(()),
            )
            .optional()?;
        Ok(written.is_some())
    }

    /// Deletes the task and its delivery log.
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let mut conn = self.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            "DELETE FROM scheduled_task_webhook_deliveries WHERE task_id = ?1",
            [id],
        )?;
        transaction.execute("DELETE FROM scheduled_tasks WHERE task_id = ?1", [id])?;
        transaction.commit()?;
        Ok(())
    }

    pub fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
        next_run_at: Option<&str>,
        updated_at: &str,
    ) -> Result<bool, StoreError> {
        let changed = self.conn().execute(
            "UPDATE scheduled_tasks SET enabled = ?2, next_run_at = ?3, updated_at = ?4
             WHERE task_id = ?1",
            params![id, i64::from(enabled), next_run_at, updated_at],
        )?;
        Ok(changed > 0)
    }

    /// Matching `created_at` keeps a rotation off a task recreated under the same id.
    pub fn rotate_token(
        &self,
        id: &str,
        created_at: &str,
        token: &str,
        updated_at: &str,
    ) -> Result<bool, StoreError> {
        let changed = self.conn().execute(
            "UPDATE scheduled_tasks SET webhook_token = ?3, updated_at = ?4
             WHERE task_id = ?1 AND created_at = ?2",
            params![id, created_at, token, updated_at],
        )?;
        Ok(changed > 0)
    }

    pub fn mark_running(&self, id: &str, started_at: &str) -> Result<bool, StoreError> {
        self.mark_running_for(id, started_at, None)
    }

    /// `markRunning`: a webhook run records the delivery that started it.
    pub fn mark_running_for(
        &self,
        id: &str,
        started_at: &str,
        delivery_id: Option<&str>,
    ) -> Result<bool, StoreError> {
        let changed = self.conn().execute(
            "UPDATE scheduled_tasks
             SET updated_at = ?2, last_run_at = ?2, last_run_webhook_delivery_id = ?3,
                 last_run_status = 'running', last_run_error = NULL,
                 pending_outcome_thread_id = NULL, pending_outcome_message_id = NULL
             WHERE task_id = ?1",
            params![id, started_at, delivery_id],
        )?;
        Ok(changed > 0)
    }

    /// Writes only to the row this run marked running.
    #[allow(clippy::too_many_arguments)]
    pub fn mark_completed(
        &self,
        id: &str,
        started_at: &str,
        completed_at: &str,
        next_run_at: Option<&str>,
        status: &str,
        error: Option<&str>,
        pending_outcome: Option<(&str, &str)>,
    ) -> Result<bool, StoreError> {
        let changed = self.conn().execute(
            "UPDATE scheduled_tasks
             SET updated_at = ?3, next_run_at = ?4, last_run_status = ?5, last_run_error = ?6,
                 pending_outcome_thread_id = ?7, pending_outcome_message_id = ?8,
                 run_count = run_count + 1
             WHERE task_id = ?1 AND last_run_status = 'running' AND last_run_at = ?2",
            params![
                id,
                started_at,
                completed_at,
                next_run_at,
                status,
                error,
                pending_outcome.map(|(thread, _)| thread),
                pending_outcome.map(|(_, message)| message),
            ],
        )?;
        Ok(changed > 0)
    }

    /// A run that failed after it was marked running still ends as a failure.
    pub fn release_stuck_run(
        &self,
        id: &str,
        message: &str,
        next_run_at: Option<&str>,
        updated_at: &str,
    ) -> Result<(), StoreError> {
        self.conn().execute(
            "UPDATE scheduled_tasks
             SET last_run_status = 'failed', last_run_error = ?2, next_run_at = ?3,
                 updated_at = ?4, run_count = run_count + 1
             WHERE task_id = ?1 AND last_run_status = 'running'",
            params![id, message, next_run_at, updated_at],
        )?;
        Ok(())
    }

    /// The first run of a one-thread task keeps the thread it launched.
    pub fn bind_thread(&self, task: &Task, thread_id: &str) -> Result<(), StoreError> {
        self.conn().execute(
            "UPDATE scheduled_tasks SET thread_id = ?2
             WHERE task_id = ?1 AND created_at = ?3 AND project_id = ?4
               AND thread_id IS NULL AND thread_mode != 'new_thread'",
            params![task.id, thread_id, task.created_at, task.project_id],
        )?;
        Ok(())
    }

    /// Deletes the tasks bound to a thread that is gone, with their delivery
    /// logs. Returns how many were removed.
    pub fn delete_for_thread(&self, thread_id: &str) -> Result<usize, StoreError> {
        let mut conn = self.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            "DELETE FROM scheduled_task_webhook_deliveries
             WHERE task_id IN (SELECT task_id FROM scheduled_tasks WHERE thread_id = ?1)",
            [thread_id],
        )?;
        let removed = transaction.execute(
            "DELETE FROM scheduled_tasks WHERE thread_id = ?1",
            [thread_id],
        )?;
        transaction.commit()?;
        Ok(removed)
    }

    pub fn deliveries(&self, task_id: &str) -> Result<Vec<DeliveryRow>, StoreError> {
        let conn = self.conn();
        let mut statement = conn.prepare(&format!(
            "{DELIVERY_SELECT} WHERE task_id = ?1 ORDER BY received_at DESC, d.rowid DESC"
        ))?;
        let rows = statement
            .query_map([task_id], delivery_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn delivery(
        &self,
        task_id: &str,
        delivery_id: &str,
    ) -> Result<Option<DeliveryRow>, StoreError> {
        Ok(self
            .conn()
            .query_row(
                &format!("{DELIVERY_SELECT} WHERE task_id = ?1 AND delivery_id = ?2"),
                [task_id, delivery_id],
                delivery_row,
            )
            .optional()?)
    }
}

/// What `recordDelivery` writes for one webhook request.
pub struct DeliveryWrite<'a> {
    pub id: &'a str,
    pub task_id: &'a str,
    pub received_at: &'a str,
    pub method: &'a str,
    pub query: &'a str,
    pub headers_json: &'a str,
    pub body: &'a str,
    pub body_bytes: i64,
    pub body_truncated: bool,
    pub outcome: &'a str,
    pub signature_verified: bool,
    pub missing_fields_json: &'a str,
    pub rendered_prompt: Option<&'a str>,
    pub error: Option<&'a str>,
}

pub const PROMPT_TOO_LONG: &str = "The filled-in prompt is too long.";
const WEBHOOK_DELIVERY_RETENTION: i64 = 50;
const WEBHOOK_DEDUPE_DELIVERY_RETENTION: i64 = 20;
const WEBHOOK_FILTERED_DELIVERY_RETENTION: i64 = 20;

/// Each suppression bucket retains its own rows, never real run history.
fn delivery_bucket(outcome: &str, error: Option<&str>) -> &'static str {
    if outcome == "filtered" {
        "filtered"
    } else if matches!(outcome, "duplicate" | "coalesced" | "rate_limited")
        || error == Some(PROMPT_TOO_LONG)
    {
        "dedupe"
    } else {
        "main"
    }
}

fn prune_deliveries(
    conn: &Connection,
    task_id: &str,
    bucket: &str,
) -> Result<(), rusqlite::Error> {
    const ROW_BUCKET: &str = "CASE WHEN outcome = 'filtered' THEN 'filtered'
        WHEN outcome IN ('duplicate', 'coalesced', 'rate_limited') OR error = 'The filled-in prompt is too long.' THEN 'dedupe'
        ELSE 'main' END";
    let keep = match bucket {
        "main" => WEBHOOK_DELIVERY_RETENTION,
        "filtered" => WEBHOOK_FILTERED_DELIVERY_RETENTION,
        _ => WEBHOOK_DEDUPE_DELIVERY_RETENTION,
    };
    conn.execute(
        &format!(
            "DELETE FROM scheduled_task_webhook_deliveries
             WHERE task_id = ?1 AND {ROW_BUCKET} = ?2
               AND delivery_id NOT IN (
                 SELECT delivery_id FROM scheduled_task_webhook_deliveries
                 WHERE task_id = ?1 AND {ROW_BUCKET} = ?2
                 ORDER BY received_at DESC, rowid DESC LIMIT ?3)"
        ),
        params![task_id, bucket, keep],
    )?;
    Ok(())
}

impl Store {
    /// `recordDelivery`: the task must still exist, so a delete cannot leave
    /// deliveries for a recreated task.
    pub fn record_delivery(&self, write: &DeliveryWrite<'_>) -> Result<(), StoreError> {
        let mut conn = self.conn();
        let transaction = conn.transaction()?;
        transaction.execute(
            "INSERT INTO scheduled_task_webhook_deliveries (
               delivery_id, task_id, received_at, method, query, headers_json, body,
               body_bytes, body_truncated, outcome, signature_verified,
               missing_fields_json, rendered_prompt, error)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14
             WHERE EXISTS (SELECT 1 FROM scheduled_tasks WHERE task_id = ?2)
             ON CONFLICT (delivery_id) DO UPDATE SET
               outcome = excluded.outcome,
               signature_verified = excluded.signature_verified,
               missing_fields_json = excluded.missing_fields_json,
               rendered_prompt = excluded.rendered_prompt,
               error = excluded.error",
            params![
                write.id,
                write.task_id,
                write.received_at,
                write.method,
                write.query,
                write.headers_json,
                write.body,
                write.body_bytes,
                i64::from(write.body_truncated),
                write.outcome,
                i64::from(write.signature_verified),
                write.missing_fields_json,
                write.rendered_prompt,
                write.error,
            ],
        )?;
        prune_deliveries(
            &transaction,
            write.task_id,
            delivery_bucket(write.outcome, write.error),
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// `markDeliveryFailed`: a failure here changes nothing the caller can use.
    pub fn mark_delivery_failed(&self, delivery_id: &str, message: &str) {
        let mut conn = self.conn();
        let Ok(transaction) = conn.transaction() else {
            return;
        };
        let task: Option<String> = transaction
            .query_row(
                "UPDATE scheduled_task_webhook_deliveries
                 SET outcome = 'dispatch_failed', error = ?2
                 WHERE delivery_id = ?1 RETURNING task_id",
                params![delivery_id, message],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        if let Some(task) = task {
            let _ = prune_deliveries(
                &transaction,
                &task,
                delivery_bucket("dispatch_failed", Some(message)),
            );
        }
        let _ = transaction.commit();
    }

    pub fn has_replay_key(&self, task_id: &str, key: &str, now: i64) -> Result<bool, StoreError> {
        Ok(!key.is_empty()
            && self
                .conn()
                .query_row(
                    "SELECT 1 FROM scheduled_task_webhook_replay_keys
                     WHERE task_id = ?1 AND replay_key = ?2 AND expires_at > ?3",
                    params![task_id, key, now],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
    }

    pub fn claim_replay_key(
        &self,
        task_id: &str,
        key: &str,
        delivery_id: &str,
        now: i64,
    ) -> Result<(), StoreError> {
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.conn();
        conn.execute(
            "DELETE FROM scheduled_task_webhook_replay_keys WHERE expires_at <= ?1",
            [now],
        )?;
        conn.execute(
            "INSERT INTO scheduled_task_webhook_replay_keys (task_id, replay_key, delivery_id, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![task_id, key, delivery_id, now + 7 * 24 * 60 * 60 * 1000],
        )?;
        Ok(())
    }

    pub fn release_replay(&self, delivery_id: &str) {
        let _ = self.conn().execute(
            "DELETE FROM scheduled_task_webhook_replay_keys WHERE delivery_id = ?1",
            [delivery_id],
        );
    }
}
