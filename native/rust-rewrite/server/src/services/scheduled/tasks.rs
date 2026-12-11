//! `ScheduledTaskService` of the original, minus the background poller and
//! the webhook HTTP route: saves, toggles, deletions, token rotation, manual
//! runs through a [`RunHost`], the delivery log, and the list subscription.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::host::{LaunchRequest, RunHost, SendFailure, SendRequest};
use super::input::UpsertInput;
use super::schedule::{
    Schedule, UpsertSchedule, WebhookSchedule, is_same_schedule, next_scheduled_run_at,
};
use super::store::{DeliveryRow, Store, StoreError, Task, TaskRow, WebhookWrite};
use super::time::{Clock, iso_from_ms, parse_iso_with_offset};
use crate::services::Dispatch;

mod webhook;
pub use webhook::{Outcome as WebhookOutcome, Trigger as WebhookTrigger};

/// Outcomes clients that predate `acceptAnyOutcome` can decode.
const LEGACY_DELIVERY_OUTCOMES: &[&str] = &[
    "accepted",
    "dispatch_failed",
    "rejected_signature",
    "disabled",
    "rate_limited",
    "expired",
];

/// The original's `ScheduledTaskError`.
#[derive(Debug, PartialEq)]
pub struct TaskError {
    pub message: String,
    pub task_id: Option<String>,
}

impl TaskError {
    fn new(message: &str, task_id: Option<&str>) -> Self {
        Self {
            message: message.to_owned(),
            task_id: task_id.map(str::to_owned),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({"_tag": "ScheduledTaskError", "message": self.message});
        if let Some(id) = &self.task_id {
            error["taskId"] = json!(id);
        }
        error
    }
}

type Outcome<T> = Result<T, TaskError>;

pub struct ScheduledTasks {
    store: Store,
    clock: Arc<dyn Clock>,
    time_zone: TimeZone,
    host: Arc<dyn RunHost>,
    /// Bumped on every write that changes what the list shows.
    changes: watch::Sender<u64>,
    active_runs: Mutex<HashSet<String>>,
    webhook: webhook::State,
}

/// Frees a task's run reservation however the run ends.
struct Reservation<'a> {
    runs: &'a Mutex<HashSet<String>>,
    id: String,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.id);
    }
}

fn new_webhook_token() -> Outcome<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| TaskError::new("Could not generate webhook token.", None))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

impl ScheduledTasks {
    pub fn new(
        store: Store,
        clock: Arc<dyn Clock>,
        time_zone: TimeZone,
        host: Arc<dyn RunHost>,
    ) -> Self {
        Self {
            store,
            clock,
            time_zone,
            host,
            changes: watch::Sender::new(0),
            active_runs: Mutex::new(HashSet::new()),
            webhook: webhook::State::default(),
        }
    }

    fn notify(&self) {
        self.changes.send_modify(|version| *version += 1);
    }

    fn now(&self) -> (i64, String) {
        let now = self.clock.now_ms();
        (now, iso_from_ms(now).unwrap_or_default())
    }

    fn next_run_at(&self, enabled: bool, schedule: &Schedule, from_ms: i64) -> Option<String> {
        if !enabled {
            return None;
        }
        next_scheduled_run_at(schedule, from_ms, &self.time_zone).and_then(iso_from_ms)
    }

    /// A one-time task counts from its run's start; the others never from
    /// before now, so a clock stepping back cannot hand out a slot twice.
    fn next_run_after_run(&self, task: &Task, started_ms: i64, now_ms: i64) -> Option<String> {
        let from = if task.schedule.is_once() {
            started_ms
        } else {
            started_ms.max(now_ms)
        };
        self.next_run_at(task.enabled, &task.schedule, from)
    }

    /// An enabled one-time task with a past time would never run.
    fn require_future_once(
        &self,
        enabled: bool,
        schedule: &Schedule,
        now_ms: i64,
        id: &str,
    ) -> Outcome<()> {
        if enabled && schedule.is_once() && self.next_run_at(true, schedule, now_ms).is_none() {
            return Err(TaskError::new(
                "The run time has passed. Pick a time in the future.",
                Some(id),
            ));
        }
        Ok(())
    }

    fn find(&self, id: &str) -> Outcome<Option<TaskRow>> {
        self.store.find(id).map_err(|error| match error {
            StoreError::Corrupt => TaskError::new("Could not decode schedule task row.", Some(id)),
            StoreError::Sql => TaskError::new("Could not load schedule task.", Some(id)),
        })
    }

    fn load(&self, id: &str) -> Outcome<TaskRow> {
        self.find(id)?
            .ok_or_else(|| TaskError::new("Schedule task not found.", Some(id)))
    }

    pub fn list_json(&self, with_webhook: bool) -> Outcome<Value> {
        let rows = self
            .store
            .list()
            .map_err(|_| TaskError::new("Could not list schedule tasks.", None))?;
        let tasks: Vec<Value> = rows
            .iter()
            .map(|row| row.task.to_json(with_webhook))
            .collect();
        let time_zone = self.time_zone.iana_name().unwrap_or("UTC");
        Ok(json!({"tasks": tasks, "timeZone": time_zone}))
    }

    /// The whole list now, then again after every change, coalesced for a
    /// slow reader, until the reader goes away.
    pub fn subscribe(self: &Arc<Self>, with_webhook: bool) -> Outcome<Dispatch> {
        // Subscribed before reading, so a change during the read is sent too.
        let mut changed = self.changes.subscribe();
        let initial = self.list_json(with_webhook)?;
        let (sender, updates) = mpsc::channel(8);
        let service = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = changed.changed() => if result.is_err() { break },
                    () = sender.closed() => break,
                }
                let Ok(frame) = service.list_json(with_webhook) else {
                    break;
                };
                if sender.send(vec![frame]).await.is_err() {
                    break;
                }
            }
        });
        Ok(Dispatch::Stream {
            initial: vec![initial],
            updates,
        })
    }

    pub async fn upsert(&self, input: UpsertInput) -> Outcome<Value> {
        let (now, now_iso) = self.now();
        let id = match (&input.id, &input.command_id) {
            (Some(id), _) => id.clone(),
            (None, Some(command)) => format!("scheduled-task:{command}"),
            (None, None) => format!("scheduled-task:{}", uuid::Uuid::new_v4()),
        };
        // By the resolved id, so a replayed create keeps its run history.
        let existing = self.find(&id)?;
        let existing_task = existing.as_ref().map(|row| &row.task);
        let thread_mode = match (&input.thread_mode, existing_task) {
            (Some(mode), _) => mode.clone(),
            (None, stored) => {
                let stored = stored.map_or("new_thread", |task| task.thread_mode.as_str());
                if stored == "new_thread" && input.thread_id.is_some() {
                    "continue".to_owned()
                } else {
                    stored.to_owned()
                }
            }
        };
        let kept_thread = match &input.thread_id {
            Some(thread) => Some(thread.clone()),
            None if input.unbind_thread => None,
            None => existing_task.and_then(|task| task.thread_id.clone()),
        };
        // A bound thread belongs to its project, so a moved task leaves it.
        let moved_off_thread = existing_task.is_some_and(|task| {
            task.project_id != input.project_id && kept_thread == task.thread_id
        });
        let thread_id = if thread_mode == "new_thread" || moved_off_thread {
            None
        } else {
            kept_thread
        };
        // An unchanged destination is not rechecked, so a task on an
        // archived thread stays editable.
        if let Some(thread) = &thread_id
            && Some(thread) != existing_task.and_then(|task| task.thread_id.as_ref())
        {
            self.require_destination_thread(thread, &input.project_id, &id)
                .await?;
        }
        let (schedule, webhook) = match input.schedule {
            UpsertSchedule::Plain(Schedule::Once { run_at }) => (
                Schedule::Once {
                    run_at: parse_iso_with_offset(&run_at)
                        .and_then(iso_from_ms)
                        .unwrap_or(run_at),
                },
                None,
            ),
            UpsertSchedule::Plain(schedule) => (schedule, None),
            UpsertSchedule::Webhook(webhook) => {
                let stored = match existing_task.map(|task| &task.schedule) {
                    Some(Schedule::Webhook(stored)) => Some(stored),
                    _ => None,
                };
                let schedule = Schedule::Webhook(WebhookSchedule {
                    signature: webhook.signature.as_ref().map(|input| {
                        let mut signature = input.signature.clone();
                        signature.header = signature.header.to_lowercase();
                        signature
                    }),
                    max_delivery_age_minutes: webhook.max_delivery_age_minutes,
                    // Omitted keeps what is stored, so an older client's
                    // re-save does not clear them.
                    dedupe: webhook
                        .dedupe
                        .clone()
                        .or_else(|| stored.and_then(|stored| stored.dedupe.clone())),
                    filters: webhook
                        .filters
                        .clone()
                        .or_else(|| stored.and_then(|stored| stored.filters.clone()))
                        .filter(|filters| !filters.is_empty()),
                });
                (schedule, Some(webhook))
            }
        };
        let webhook = match webhook {
            None => WebhookWrite {
                token: None,
                secret: None,
                secret_changed: true,
            },
            Some(webhook) => {
                let token = match existing.as_ref().and_then(|row| row.webhook_token.clone()) {
                    Some(token) => token,
                    None => new_webhook_token()?,
                };
                let stored_secret = existing.as_ref().and_then(|row| row.webhook_secret.clone());
                let signature = webhook.signature.as_ref();
                // A replay of a save that already spent its secretRef keeps
                // the secret that save stored.
                let replay = input.command_id.is_some() && stored_secret.is_some();
                let provided = match signature {
                    Some(signature) => match &signature.secret_ref {
                        None => signature.secret.clone(),
                        Some(secret_ref) => match self
                            .host
                            .consume_secret_ref(secret_ref.clone(), input.project_id.clone())
                            .await
                        {
                            Ok(secret) => Some(secret),
                            Err(_) if replay => None,
                            Err(message) => return Err(TaskError::new(&message, Some(&id))),
                        },
                    },
                    None => None,
                };
                let secret = signature.and(provided.clone().or(stored_secret));
                if signature.is_some() && secret.is_none() {
                    return Err(TaskError::new(
                        "A webhook signature check needs a signing secret.",
                        Some(&id),
                    ));
                }
                WebhookWrite {
                    token: Some(token),
                    secret,
                    secret_changed: signature.is_none() || provided.is_some() || existing.is_none(),
                }
            }
        };
        let schedule_unchanged = existing_task.is_some_and(|task| {
            task.enabled == input.enabled && is_same_schedule(&task.schedule, &schedule)
        });
        if !schedule_unchanged {
            self.require_future_once(input.enabled, &schedule, now, &id)?;
        }
        let next_run_at = match existing_task {
            Some(task) if schedule_unchanged => task.next_run_at.clone(),
            _ => self.next_run_at(input.enabled, &schedule, now),
        };
        let unbound = if thread_id.is_none() && input.unbind_thread {
            existing_task.and_then(|task| task.thread_id.clone())
        } else {
            None
        };
        let task = Task {
            id: id.clone(),
            title: input.title,
            prompt: input.prompt,
            enabled: input.enabled,
            schedule,
            project_id: input.project_id,
            thread_id,
            thread_mode,
            workspace_strategy: input.workspace_strategy,
            model_selection: input.model_selection,
            runtime_mode: input.runtime_mode,
            interaction_mode: input.interaction_mode,
            created_by: existing_task
                .map(|task| task.created_by.clone())
                .or(input.created_by)
                .unwrap_or_else(|| "user".to_owned()),
            creation_source: input.creation_source.unwrap_or_else(|| "web".to_owned()),
            created_at: existing_task.map_or(now_iso.clone(), |task| task.created_at.clone()),
            updated_at: now_iso,
            next_run_at,
            last_run_at: existing_task.and_then(|task| task.last_run_at.clone()),
            last_run_status: existing_task
                .map_or("never".to_owned(), |task| task.last_run_status.clone()),
            last_run_error: existing_task.and_then(|task| task.last_run_error.clone()),
            run_count: existing_task.map_or(0, |task| task.run_count),
            webhook_path: None,
            webhook_has_secret: false,
        };
        let kept_schedule = existing_task
            .filter(|_| schedule_unchanged)
            .map(|task| &task.schedule);
        let saved = self
            .store
            .save(
                &task,
                input.require_existing,
                kept_schedule,
                unbound.as_deref(),
                &webhook,
            )
            .map_err(|_| TaskError::new("Could not save schedule task.", Some(&id)))?;
        if !saved {
            return Err(TaskError::new("Schedule task not found.", Some(&id)));
        }
        self.notify();
        let stored = self.find(&id)?.map_or(task, |row| row.task);
        Ok(json!({"task": stored.to_json(true)}))
    }

    async fn require_destination_thread(
        &self,
        thread_id: &str,
        project_id: &str,
        id: &str,
    ) -> Outcome<()> {
        let shell = self
            .host
            .thread_shell(thread_id.to_owned())
            .await
            .map_err(|_| TaskError::new("Could not read the destination thread.", Some(id)))?;
        let message = match shell {
            None => "That thread no longer exists.",
            Some(shell) if shell.deleted => "That thread no longer exists.",
            Some(shell) if shell.archived => {
                "That thread is archived. Unarchive it or pick another destination."
            }
            Some(shell) if shell.project_id != project_id => {
                "That thread belongs to a different project."
            }
            Some(_) => return Ok(()),
        };
        Err(TaskError::new(message, Some(id)))
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Outcome<Value> {
        let existing = self.load(id)?.task;
        if existing.enabled == enabled {
            return Ok(json!({"task": existing.to_json(true)}));
        }
        let (now, now_iso) = self.now();
        self.require_future_once(enabled, &existing.schedule, now, id)?;
        let next = self.next_run_at(enabled, &existing.schedule, now);
        let updated = self
            .store
            .set_enabled(id, enabled, next.as_deref(), &now_iso)
            .map_err(|_| TaskError::new("Could not update schedule task.", Some(id)))?;
        if !updated {
            return Err(TaskError::new("Schedule task not found.", Some(id)));
        }
        self.notify();
        let task = Task {
            enabled,
            next_run_at: next,
            updated_at: now_iso,
            ..existing
        };
        Ok(json!({"task": task.to_json(true)}))
    }

    /// Succeeds for a task that is already gone, as the original does.
    pub fn delete(&self, id: &str) -> Outcome<Value> {
        self.store
            .delete(id)
            .map_err(|_| TaskError::new("Could not delete schedule task.", Some(id)))?;
        self.notify();
        Ok(json!({"id": id}))
    }

    pub fn rotate_webhook_token(&self, id: &str) -> Outcome<Value> {
        let task = self.load(id)?.task;
        if !task.schedule.is_webhook() {
            return Err(TaskError::new(
                "Only webhook tasks have a URL token.",
                Some(id),
            ));
        }
        let token = new_webhook_token()?;
        let (_, now_iso) = self.now();
        let rotated = self
            .store
            .rotate_token(id, &task.created_at, &token, &now_iso)
            .map_err(|_| TaskError::new("Could not rotate webhook token.", Some(id)))?;
        if !rotated {
            return Err(TaskError::new(
                "Schedule task was deleted or replaced.",
                Some(id),
            ));
        }
        self.notify();
        Ok(json!({"task": self.load(id)?.task.to_json(true)}))
    }

    /// One manual run. A dispatch the host refuses is recorded as a failed
    /// run and reported in the returned task, as in the original.
    pub async fn run_now(&self, id: &str) -> Outcome<Value> {
        let task = self.load(id)?.task;
        if task.schedule.is_webhook() {
            return Err(TaskError::new(
                "Webhook tasks run when their URL receives a request.",
                Some(id),
            ));
        }
        let reserved = self
            .active_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_owned());
        if !reserved {
            return Err(TaskError::new(
                "Schedule task is already running.",
                Some(id),
            ));
        }
        let _reservation = Reservation {
            runs: &self.active_runs,
            id: id.to_owned(),
        };
        let (started, started_iso) = self.now();
        // Re-read: the task may have been deleted since it was loaded.
        let active = self.load(id)?.task;
        let marked = self
            .store
            .mark_running(id, &started_iso)
            .map_err(|_| TaskError::new("Could not mark schedule task as running.", Some(id)))?;
        if !marked {
            return Err(TaskError::new("Schedule task not found.", Some(id)));
        }
        self.notify();
        let fire_key = format!("{id}:{started}:manual");
        let command_id = format!("scheduled-task:{fire_key}");
        let message_id = format!("scheduled-task-message:{fire_key}");
        let dispatched = self
            .dispatch_run(&active, command_id, &message_id, &active.prompt)
            .await;
        let (completed, completed_iso) = self.now();
        let recorded = self.record_run(
            &active,
            started,
            &started_iso,
            completed,
            &completed_iso,
            &message_id,
            dispatched,
        );
        match recorded {
            Ok(task) => Ok(json!({"task": task.to_json(true)})),
            Err(error) => {
                let source = match self.find(id) {
                    Ok(None) => return Err(error),
                    Ok(Some(row)) => row.task,
                    Err(_) => active,
                };
                let source = Task {
                    last_run_at: Some(started_iso.clone()),
                    ..source
                };
                let next = self.next_run_after_run(&source, started, completed);
                let _ = self.store.release_stuck_run(
                    id,
                    &error.message,
                    next.as_deref(),
                    &completed_iso,
                );
                self.notify();
                Err(error)
            }
        }
    }


    /// Starts the run: a new thread for a task with none, else a queued
    /// message on the bound one. The id of the thread it ran on.
    async fn dispatch_run(
        &self,
        active: &Task,
        command_id: String,
        message_id: &str,
        prompt: &str,
    ) -> Result<String, String> {
        match &active.thread_id {
            None => {
                let launched = self
                    .host
                    .launch_thread(LaunchRequest {
                        command_id,
                        project_id: active.project_id.clone(),
                        title: active.title.clone(),
                        model_selection: active.model_selection.clone(),
                        runtime_mode: active.runtime_mode.clone(),
                        interaction_mode: active.interaction_mode.clone(),
                        workspace_strategy: active.workspace_strategy.clone(),
                        message_id: message_id.to_owned(),
                        scheduled_task_id: active.id.clone(),
                        text: prompt.to_owned(),
                        created_by: active.created_by.clone(),
                        creation_source: active.creation_source.clone(),
                    })
                    .await;
                if let (Ok(thread), false) = (&launched, active.thread_mode == "new_thread") {
                    self.bind_first_thread(active, thread).await;
                }
                launched
            }
            Some(thread) => self
                .send_bound(active, thread, command_id, message_id, prompt)
                .await
                .map(|()| thread.clone()),
        }
    }

    /// Queues the prompt on a bound thread. A thread that moved to another
    /// project is followed; one move needs at most two retries, and the same
    /// ids replay safely.
    async fn send_bound(
        &self,
        active: &Task,
        thread: &str,
        command_id: String,
        message_id: &str,
        prompt: &str,
    ) -> Result<(), String> {
        let mut project_id = active.project_id.clone();
        let mut retries = 2;
        loop {
            let sent = self
                .host
                .send_to_thread(SendRequest {
                    project_id: project_id.clone(),
                    command_id: command_id.clone(),
                    thread_id: thread.to_owned(),
                    message_id: message_id.to_owned(),
                    scheduled_task_id: active.id.clone(),
                    text: prompt.to_owned(),
                    fresh_context: active.thread_mode == "fresh_session",
                    created_by: active.created_by.clone(),
                    creation_source: active.creation_source.clone(),
                })
                .await;
            let failure = match sent {
                Ok(()) => return Ok(()),
                Err(SendFailure::ThreadNotFound(message)) if retries > 0 => message,
                Err(failure) => return Err(failure.into_message()),
            };
            retries -= 1;
            match self.host.thread_shell(thread.to_owned()).await {
                Ok(Some(shell)) if shell.project_id != project_id => project_id = shell.project_id,
                _ => return Err(failure),
            }
        }
    }

    /// The first run of a one-thread task keeps the thread it launched; a
    /// thread already gone takes its tasks with it. Failures only cost the
    /// binding, since the run already started.
    async fn bind_first_thread(&self, active: &Task, thread: &str) {
        if self.store.bind_thread(active, thread).is_err() {
            return;
        }
        let gone = match self.host.thread_shell(thread.to_owned()).await {
            Ok(None) => true,
            Ok(Some(shell)) => shell.deleted,
            Err(_) => false,
        };
        if gone && matches!(self.store.delete_for_thread(thread), Ok(removed) if removed > 0) {
            self.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_run(
        &self,
        active: &Task,
        started: i64,
        started_iso: &str,
        completed: i64,
        completed_iso: &str,
        message_id: &str,
        dispatched: Result<String, String>,
    ) -> Outcome<Task> {
        let current = self.find(&active.id)?.map(|row| row.task);
        let source = current.clone().unwrap_or_else(|| active.clone());
        let (status, error, thread) = match &dispatched {
            Ok(thread) => ("succeeded", None, Some(thread.as_str())),
            Err(message) => ("failed", Some(message.clone()), None),
        };
        let run_source = Task {
            last_run_at: Some(started_iso.to_owned()),
            ..source.clone()
        };
        let finished = Task {
            updated_at: completed_iso.to_owned(),
            next_run_at: self.next_run_after_run(&run_source, started, completed),
            last_run_status: status.to_owned(),
            last_run_error: error,
            run_count: source.run_count + 1,
            ..run_source
        };
        let Some(current) = current else {
            return Ok(finished);
        };
        let written = self
            .store
            .mark_completed(
                &active.id,
                started_iso,
                completed_iso,
                finished.next_run_at.as_deref(),
                status,
                finished.last_run_error.as_deref(),
                thread.map(|thread| (thread, message_id)),
            )
            .map_err(|_| TaskError::new("Could not record schedule task run.", Some(&active.id)))?;
        if !written {
            // A row recreated mid-run is not this run's: report what is stored.
            return Ok(current);
        }
        self.notify();
        // The thread a first run bound shows in the stored row.
        Ok(self.find(&active.id)?.map_or(finished, |row| row.task))
    }

    pub fn list_deliveries(&self, id: &str, accept_any: bool) -> Outcome<Value> {
        let rows = self
            .store
            .deliveries(id)
            .map_err(|_| TaskError::new("Could not list webhook deliveries.", Some(id)))?;
        let deliveries: Vec<Value> = rows
            .iter()
            .filter(|row| accept_any || LEGACY_DELIVERY_OUTCOMES.contains(&row.outcome.as_str()))
            .map(delivery_summary)
            .collect();
        Ok(json!({"deliveries": deliveries}))
    }

    pub fn get_delivery(&self, id: &str, delivery_id: &str, accept_any: bool) -> Outcome<Value> {
        let row = self
            .store
            .delivery(id, delivery_id)
            .map_err(|_| TaskError::new("Could not load webhook delivery.", Some(id)))?
            .filter(|row| accept_any || LEGACY_DELIVERY_OUTCOMES.contains(&row.outcome.as_str()))
            .ok_or_else(|| TaskError::new("Webhook delivery not found.", Some(id)))?;
        let mut delivery = delivery_summary(&row);
        delivery["query"] = json!(row.query);
        delivery["headers"] = Value::Object(headers(&row));
        delivery["body"] = json!(row.body);
        delivery["bodyTruncated"] = json!(row.body_truncated);
        delivery["renderedPrompt"] = json!(row.rendered_prompt);
        Ok(json!({"delivery": delivery}))
    }
}

/// Stored headers, or none when they do not decode as a string record.
fn headers(row: &DeliveryRow) -> serde_json::Map<String, Value> {
    match serde_json::from_str::<Value>(&row.headers_json) {
        Ok(Value::Object(map)) if map.values().all(Value::is_string) => map,
        _ => serde_json::Map::new(),
    }
}

fn delivery_summary(row: &DeliveryRow) -> Value {
    let missing = match serde_json::from_str::<Value>(&row.missing_fields_json) {
        Ok(Value::Array(items)) if items.iter().all(Value::is_string) => Value::Array(items),
        _ => json!([]),
    };
    json!({
        "id": row.delivery_id,
        "taskId": row.task_id,
        "receivedAt": row.received_at,
        "method": row.method,
        "contentType": headers(row).get("content-type").cloned().unwrap_or(Value::Null),
        "bodyBytes": row.body_bytes,
        "outcome": row.outcome,
        "signatureVerified": row.signature_verified,
        "pendingWindow": row.outcome == "accepted" && row.pending_window,
        "missingFields": missing,
        "error": row.error,
    })
}
