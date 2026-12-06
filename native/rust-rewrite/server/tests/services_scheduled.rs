//! `scheduledTasks.*` and `workflows.*` through the family's dispatch, with a
//! fixed clock, a fake orchestration host and temporary state directories.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::tz::TimeZone;
use serde_json::{Value, json};
use t3_native_server::services::scheduled::{
    self, Clock, HostFuture, LaunchRequest, NO_ENGINE, NO_ORCHESTRATION, NoOrchestration, RunHost,
    SECRET_REF_UNAVAILABLE, STORE_FILE, ScheduledOptions, ScheduledServices, SendFailure,
    SendRequest, ThreadShell, WORKFLOWS_OFF,
};
use t3_native_server::services::{Dispatch, ServiceContext};
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const FILESYSTEM_READ: &str = "filesystem:read";
const TERMINAL_OPERATE: &str = "terminal:operate";
const ALL: &[&str] = &[READ, OPERATE, FILESYSTEM_READ, TERMINAL_OPERATE];

fn ms(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}

const NOW: &str = "2026-03-01T12:00:00.000Z";

struct FixedClock(AtomicI64);

impl FixedClock {
    fn set(&self, iso: &str) {
        self.0.store(ms(iso), Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Records what a run asks of orchestration and answers as told.
struct FakeHost {
    launches: Mutex<Vec<LaunchRequest>>,
    sends: Mutex<Vec<SendRequest>>,
    threads: Mutex<HashMap<String, ThreadShell>>,
    launched_thread: String,
    /// Off, a launched thread is already gone when the run binds it.
    keep_launched: bool,
    send_failures: Mutex<VecDeque<SendFailure>>,
    secrets: Mutex<HashMap<String, String>>,
    /// When set, a launch waits for one notification.
    gate: Option<Arc<Notify>>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            launches: Mutex::default(),
            sends: Mutex::default(),
            threads: Mutex::default(),
            launched_thread: "thread-launched".into(),
            keep_launched: true,
            send_failures: Mutex::default(),
            secrets: Mutex::default(),
            gate: None,
        }
    }

    fn thread(&self, id: &str, project: &str, archived: bool) {
        self.threads.lock().unwrap().insert(
            id.into(),
            ThreadShell {
                project_id: project.into(),
                archived,
                deleted: false,
            },
        );
    }
}

impl RunHost for FakeHost {
    fn launch_thread(&self, request: LaunchRequest) -> HostFuture<'_, Result<String, String>> {
        Box::pin(async move {
            if self.keep_launched {
                self.thread(&self.launched_thread, &request.project_id, false);
            }
            self.launches.lock().unwrap().push(request);
            if let Some(gate) = &self.gate {
                gate.notified().await;
            }
            Ok(self.launched_thread.clone())
        })
    }

    fn send_to_thread(&self, request: SendRequest) -> HostFuture<'_, Result<(), SendFailure>> {
        Box::pin(async move {
            self.sends.lock().unwrap().push(request);
            match self.send_failures.lock().unwrap().pop_front() {
                Some(failure) => Err(failure),
                None => Ok(()),
            }
        })
    }

    fn thread_shell(
        &self,
        thread_id: String,
    ) -> HostFuture<'_, Result<Option<ThreadShell>, String>> {
        Box::pin(async move { Ok(self.threads.lock().unwrap().get(&thread_id).cloned()) })
    }

    fn consume_secret_ref(
        &self,
        secret_ref: String,
        _project_id: String,
    ) -> HostFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.secrets
                .lock()
                .unwrap()
                .remove(&secret_ref)
                .ok_or_else(|| SECRET_REF_UNAVAILABLE.to_owned())
        })
    }
}

struct Harness {
    dir: TempDir,
    clock: Arc<FixedClock>,
    host: Arc<FakeHost>,
    services: Arc<ScheduledServices>,
}

fn time_zone() -> TimeZone {
    TimeZone::get("America/New_York").unwrap()
}

impl Harness {
    fn new() -> Self {
        Self::with_host(FakeHost::new())
    }

    fn with_host(host: FakeHost) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FixedClock(AtomicI64::new(ms(NOW))));
        let host = Arc::new(host);
        let services = Arc::new(ScheduledServices::new(
            dir.path(),
            ScheduledOptions {
                clock: clock.clone(),
                time_zone: time_zone(),
                host: host.clone(),
            },
        ));
        Self {
            dir,
            clock,
            host,
            services,
        }
    }

    /// The port's default host: no orchestration engine.
    fn without_orchestration() -> Self {
        let harness = Self::new();
        let services = Arc::new(ScheduledServices::new(
            harness.dir.path(),
            ScheduledOptions {
                clock: harness.clock.clone(),
                time_zone: time_zone(),
                host: Arc::new(NoOrchestration),
            },
        ));
        Self {
            services,
            ..harness
        }
    }

    fn ctx(&self, scopes: &[&str]) -> ServiceContext {
        ServiceContext {
            state_dir: self.dir.path().to_path_buf(),
            workspace_root: self.dir.path().to_path_buf(),
            granted_scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
        }
    }

    async fn call_as(&self, scopes: &[&str], tag: &str, payload: Value) -> Dispatch {
        self.services
            .dispatch(&self.ctx(scopes), tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is not owned"))
    }

    async fn ok(&self, tag: &str, payload: Value) -> Value {
        success(self.call_as(ALL, tag, payload).await)
    }

    async fn err(&self, tag: &str, payload: Value) -> Value {
        failure(self.call_as(ALL, tag, payload).await)
    }

    async fn upsert(&self, payload: Value) -> Value {
        self.ok("scheduledTasks.upsert", payload).await["task"].clone()
    }

    fn enable_workflows(&self) {
        std::fs::write(
            self.dir.path().join(scheduled::SETTINGS_FILE),
            r#"{"workflowsEnabled": true}"#,
        )
        .unwrap();
    }
}

fn success(dispatch: Dispatch) -> Value {
    match dispatch {
        Dispatch::Success(value) => value,
        Dispatch::Failure(error) => panic!("expected success, got failure {error}"),
        Dispatch::Stream { .. } => panic!("expected success, got a stream"),
    }
}

fn failure(dispatch: Dispatch) -> Value {
    match dispatch {
        Dispatch::Failure(error) => error,
        Dispatch::Success(value) => panic!("expected failure, got success {value}"),
        Dispatch::Stream { .. } => panic!("expected failure, got a stream"),
    }
}

fn stream(dispatch: Dispatch) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
    match dispatch {
        Dispatch::Stream { initial, updates } => (initial, updates),
        Dispatch::Success(value) => panic!("expected a stream, got success {value}"),
        Dispatch::Failure(error) => panic!("expected a stream, got failure {error}"),
    }
}

async fn next_frame(updates: &mut mpsc::Receiver<Vec<Value>>) -> Value {
    let batch = tokio::time::timeout(Duration::from_secs(5), updates.recv())
        .await
        .expect("a frame within five seconds")
        .expect("the stream is still open");
    assert_eq!(batch.len(), 1);
    batch.into_iter().next().unwrap()
}

async fn no_frame(updates: &mut mpsc::Receiver<Vec<Value>>) {
    let waited = tokio::time::timeout(Duration::from_millis(100), updates.recv()).await;
    assert!(waited.is_err(), "unexpected frame {waited:?}");
}

fn task_error(message: &str, task_id: Option<&str>) -> Value {
    let mut error = json!({"_tag": "ScheduledTaskError", "message": message});
    if let Some(id) = task_id {
        error["taskId"] = json!(id);
    }
    error
}

fn interval_task(extra: Value) -> Value {
    let mut payload = json!({
        "title": "  Repo summary ",
        "prompt": "Summarize what changed.",
        "enabled": true,
        "schedule": {"type": "interval", "everyMs": 3_600_000},
        "projectId": "project-1",
        "workspaceStrategy": {"type": "root"},
        "modelSelection": {"instanceId": "codex", "model": "gpt-5"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
    });
    for (key, value) in extra.as_object().unwrap() {
        payload[key] = value.clone();
    }
    payload
}

fn webhook_task(extra: Value) -> Value {
    let mut payload = interval_task(json!({
        "commandId": "cmd-hook",
        "schedule": {"type": "webhook"},
    }));
    for (key, value) in extra.as_object().unwrap() {
        payload[key] = value.clone();
    }
    payload
}

fn token_of(task: &Value) -> String {
    let path = task["webhook"]["path"].as_str().unwrap();
    path.rsplit('/').next().unwrap().to_owned()
}

fn insert_delivery(dir: &Path, id: &str, task: &str, received_at: &str, outcome: &str) {
    let conn = rusqlite::Connection::open(dir.join(STORE_FILE)).unwrap();
    conn.execute(
        "INSERT INTO scheduled_task_webhook_deliveries (delivery_id, task_id, received_at, method,
           query, headers_json, body, body_bytes, body_truncated, outcome, signature_verified,
           missing_fields_json, rendered_prompt, error)
         VALUES (?1, ?2, ?3, 'POST', 'ref=main',
           '{\"content-type\":\"application/json\",\"x-github-event\":\"issues\"}',
           '{\"issue\":7}', 11, 0, ?4, 1, '[\"body.title\"]', 'Triage issue 7', NULL)",
        rusqlite::params![id, task, received_at, outcome],
    )
    .unwrap();
}

fn hold_delivery_window(dir: &Path, delivery: &str, task: &str) {
    let conn = rusqlite::Connection::open(dir.join(STORE_FILE)).unwrap();
    conn.execute(
        "INSERT INTO scheduled_task_webhook_pending (delivery_id, task_id, coalesce_key, due_at,
           state, task_json, request_json, delivery_ids_json)
         VALUES (?1, ?2, 'key', 0, 'pending', '{}', '{}', '[]')",
        rusqlite::params![delivery, task],
    )
    .unwrap();
}

#[tokio::test]
async fn foreign_tags_are_not_owned() {
    let harness = Harness::new();
    let ctx = harness.ctx(ALL);
    for tag in [
        "server.getConfig",
        "scheduledTasks.list",
        "workflows.answer",
        "workflows",
    ] {
        assert!(
            harness
                .services
                .dispatch(&ctx, tag, &json!({}))
                .await
                .is_none(),
            "{tag}"
        );
        assert!(
            scheduled::dispatch(&ctx, tag, &json!({})).await.is_none(),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn scopes_are_checked_after_the_payload_decodes() {
    let harness = Harness::new();
    let denied = |scope: &str| {
        json!({
            "_tag": "EnvironmentAuthorizationError",
            // Older clients decode only the original enum: the legacy parent.
            "requiredScope": match scope {
                "filesystem:read" | "diagnostics:read" => "orchestration:read",
                "terminal:read" => "terminal:operate",
                "orchestration:read" | "orchestration:operate" | "terminal:operate" => scope,
                _ => "orchestration:operate",
            },
            "requiredPermission": scope,
            "message": format!("The authenticated token is missing required scope: {scope}."),
        })
    };
    let cases = [
        ("scheduledTasks.upsert", interval_task(json!({})), OPERATE),
        (
            "scheduledTasks.setEnabled",
            json!({"id": "t", "enabled": true}),
            OPERATE,
        ),
        ("scheduledTasks.delete", json!({"id": "t"}), OPERATE),
        ("scheduledTasks.runNow", json!({"id": "t"}), OPERATE),
        (
            "scheduledTasks.rotateWebhookToken",
            json!({"id": "t"}),
            OPERATE,
        ),
        (
            "scheduledTasks.listWebhookDeliveries",
            json!({"id": "t"}),
            OPERATE,
        ),
        (
            "scheduledTasks.getWebhookDelivery",
            json!({"id": "t", "deliveryId": "d"}),
            OPERATE,
        ),
        ("scheduledTasks.subscribe", json!({}), READ),
        ("workflows.subscribe", json!({}), READ),
        ("workflows.counts", json!({"changes": true}), READ),
        ("workflows.get", json!({"runId": "r"}), READ),
        ("workflows.about", json!({"subject": "https://x"}), READ),
        ("workflows.getDefinition", json!({}), FILESYSTEM_READ),
        (
            "workflows.saveDefinition",
            json!({"name": "a.ts", "source": ""}),
            TERMINAL_OPERATE,
        ),
        (
            "workflows.deleteDefinition",
            json!({"name": "a.ts"}),
            TERMINAL_OPERATE,
        ),
    ];
    for (tag, payload, scope) in cases {
        let others: Vec<&str> = ALL
            .iter()
            .copied()
            .filter(|granted| *granted != scope)
            .collect();
        assert_eq!(
            failure(harness.call_as(&others, tag, payload).await),
            denied(scope),
            "{tag}"
        );
    }
    // A malformed payload fails before authorization.
    let malformed = failure(
        harness
            .call_as(&[], "scheduledTasks.runNow", json!({}))
            .await,
    );
    assert_eq!(malformed["_tag"], "ScheduledTaskError");
    let malformed = failure(
        harness
            .call_as(&[], "workflows.get", json!({"runId": 3}))
            .await,
    );
    assert_eq!(malformed["_tag"], "WorkflowRequestError");
    // Nothing was written by the denied calls.
    let (initial, _) = stream(
        harness
            .call_as(ALL, "scheduledTasks.subscribe", json!({}))
            .await,
    );
    assert_eq!(initial[0]["tasks"], json!([]));
}

#[tokio::test]
async fn upsert_creates_an_interval_task() {
    let harness = Harness::new();
    let task = harness
        .upsert(interval_task(json!({"commandId": "cmd-1"})))
        .await;
    assert_eq!(
        task,
        json!({
            "id": "scheduled-task:cmd-1",
            "title": "Repo summary",
            "prompt": "Summarize what changed.",
            "enabled": true,
            "schedule": {"type": "interval", "everyMs": 3_600_000},
            "projectId": "project-1",
            "threadId": null,
            "threadMode": "new_thread",
            "workspaceStrategy": {"type": "root"},
            "modelSelection": {"instanceId": "codex", "model": "gpt-5"},
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "createdBy": "user",
            "creationSource": "web",
            "createdAt": NOW,
            "updatedAt": NOW,
            "nextRunAt": "2026-03-01T13:00:00.000Z",
            "lastRunAt": null,
            "lastRunStatus": "never",
            "lastRunError": null,
            "runCount": 0,
        })
    );
    // Without an id or command id, the id is a fresh UUID.
    let other = harness.upsert(interval_task(json!({}))).await;
    let id = other["id"].as_str().unwrap();
    let uuid = id.strip_prefix("scheduled-task:").unwrap();
    assert!(uuid::Uuid::parse_str(uuid).is_ok(), "{id}");
}

#[tokio::test]
async fn fixed_time_and_once_schedules_use_the_server_zone() {
    let harness = Harness::new();
    // 07:00 New York is 12:00Z in winter; at 12:00Z it has passed today.
    let task = harness
        .upsert(interval_task(json!({
            "schedule": {"type": "fixed_time", "timeOfDay": "07:00", "weekdays": [1, 3]},
        })))
        .await;
    // 2026-03-01 is a Sunday: the next Monday is the 2nd.
    assert_eq!(task["nextRunAt"], "2026-03-02T12:00:00.000Z");
    // The run time is stored in UTC.
    let once = harness
        .upsert(interval_task(json!({
            "schedule": {"type": "once", "runAt": "2026-03-08T03:30:00-05:00"},
        })))
        .await;
    assert_eq!(once["schedule"]["runAt"], "2026-03-08T08:30:00.000Z");
    assert_eq!(once["nextRunAt"], "2026-03-08T08:30:00.000Z");
    // Across the spring-forward night the wall-clock time holds.
    harness.clock.set("2026-03-07T12:30:00.000Z");
    let daily = harness
        .upsert(interval_task(json!({
            "schedule": {"type": "fixed_time", "timeOfDay": "07:00"},
        })))
        .await;
    assert_eq!(daily["nextRunAt"], "2026-03-08T11:00:00.000Z");
}

#[tokio::test]
async fn upsert_rejects_invalid_input_and_limits() {
    let harness = Harness::new();
    let filter = json!({"path": "body.action", "op": "exists"});
    let invalid = [
        interval_task(json!({"schedule": {"type": "interval", "everyMs": 59_999}})),
        interval_task(json!({"title": "   "})),
        interval_task(json!({"runtimeMode": "yolo"})),
        interval_task(json!({"schedule": {"type": "fixed_time", "timeOfDay": "25:00"}})),
        interval_task(json!({"schedule": {"type": "once", "runAt": "2026-03-08T03:30:00"}})),
        webhook_task(json!({"schedule": {"type": "webhook", "maxDeliveryAgeMinutes": 1441}})),
        webhook_task(json!({"schedule": {"type": "webhook", "filters": vec![filter.clone(); 17]}})),
        interval_task(json!({"workspaceStrategy": {
            "type": "worktree",
            "baseRef": "main",
            "repositories": vec![json!({"path": "a"}); 129],
        }})),
    ];
    for payload in invalid {
        let error = harness.err("scheduledTasks.upsert", payload.clone()).await;
        assert_eq!(error["_tag"], "ScheduledTaskError", "{payload}");
        assert!(error.get("taskId").is_none());
    }
    // At the limits it saves.
    harness
        .upsert(webhook_task(json!({"schedule": {
            "type": "webhook",
            "maxDeliveryAgeMinutes": 1440,
            "filters": vec![filter; 16],
        }})))
        .await;
    let past = harness
        .err(
            "scheduledTasks.upsert",
            interval_task(json!({
                "commandId": "cmd-past",
                "schedule": {"type": "once", "runAt": "2026-03-01T11:59:59Z"},
            })),
        )
        .await;
    assert_eq!(
        past,
        task_error(
            "The run time has passed. Pick a time in the future.",
            Some("scheduled-task:cmd-past")
        )
    );
    // A paused one-time task in the past can be saved.
    let paused = harness
        .upsert(interval_task(json!({
            "enabled": false,
            "schedule": {"type": "once", "runAt": "2026-03-01T11:59:59Z"},
        })))
        .await;
    assert_eq!(paused["nextRunAt"], Value::Null);
}

#[tokio::test]
async fn command_id_replay_keeps_the_task_and_its_history() {
    let harness = Harness::new();
    let first = harness
        .upsert(interval_task(json!({"commandId": "cmd-1"})))
        .await;
    harness.clock.set("2026-03-01T12:30:00.000Z");
    let replay = harness
        .upsert(interval_task(
            json!({"commandId": "cmd-1", "title": "Renamed"}),
        ))
        .await;
    assert_eq!(replay["id"], first["id"]);
    assert_eq!(replay["title"], "Renamed");
    assert_eq!(replay["createdAt"], NOW);
    assert_eq!(replay["updatedAt"], "2026-03-01T12:30:00.000Z");
    // An unchanged schedule keeps its due run.
    assert_eq!(replay["nextRunAt"], "2026-03-01T13:00:00.000Z");
    // A changed one starts its clock again.
    let changed = harness
        .upsert(interval_task(json!({
            "id": "scheduled-task:cmd-1",
            "schedule": {"type": "interval", "everyMs": 7_200_000},
        })))
        .await;
    assert_eq!(changed["nextRunAt"], "2026-03-01T14:30:00.000Z");
    let missing = harness
        .err(
            "scheduledTasks.upsert",
            interval_task(json!({"id": "scheduled-task:gone", "requireExisting": true})),
        )
        .await;
    assert_eq!(
        missing,
        task_error("Schedule task not found.", Some("scheduled-task:gone"))
    );
}

#[tokio::test]
async fn set_enabled_pauses_and_resumes() {
    let harness = Harness::new();
    let task = harness
        .upsert(interval_task(json!({"commandId": "c"})))
        .await;
    let id = task["id"].as_str().unwrap();
    harness.clock.set("2026-03-01T12:10:00.000Z");
    let paused = harness
        .ok(
            "scheduledTasks.setEnabled",
            json!({"id": id, "enabled": false}),
        )
        .await["task"]
        .clone();
    assert_eq!(paused["enabled"], false);
    assert_eq!(paused["nextRunAt"], Value::Null);
    assert_eq!(paused["updatedAt"], "2026-03-01T12:10:00.000Z");
    // The same state again changes nothing.
    harness.clock.set("2026-03-01T12:20:00.000Z");
    let same = harness
        .ok(
            "scheduledTasks.setEnabled",
            json!({"id": id, "enabled": false}),
        )
        .await["task"]
        .clone();
    assert_eq!(same, paused);
    let resumed = harness
        .ok(
            "scheduledTasks.setEnabled",
            json!({"id": id, "enabled": true}),
        )
        .await["task"]
        .clone();
    assert_eq!(resumed["nextRunAt"], "2026-03-01T13:20:00.000Z");
    let missing = harness
        .err(
            "scheduledTasks.setEnabled",
            json!({"id": "nope", "enabled": true}),
        )
        .await;
    assert_eq!(
        missing,
        task_error("Schedule task not found.", Some("nope"))
    );
}

#[tokio::test]
async fn delete_removes_the_task_and_its_delivery_log() {
    let harness = Harness::new();
    let task = harness.upsert(webhook_task(json!({}))).await;
    let id = task["id"].as_str().unwrap();
    insert_delivery(
        harness.dir.path(),
        "d-1",
        id,
        "2026-03-01T12:01:00.000Z",
        "accepted",
    );
    let removed = harness.ok("scheduledTasks.delete", json!({"id": id})).await;
    assert_eq!(removed, json!({"id": id}));
    let listed = harness
        .ok("scheduledTasks.listWebhookDeliveries", json!({"id": id}))
        .await;
    assert_eq!(listed, json!({"deliveries": []}));
    // Deleting what is gone still succeeds, as in the original.
    assert_eq!(
        harness.ok("scheduledTasks.delete", json!({"id": id})).await,
        json!({"id": id})
    );
}

#[tokio::test]
async fn webhook_tasks_mint_keep_and_rotate_their_token() {
    let harness = Harness::new();
    let task = harness.upsert(webhook_task(json!({}))).await;
    assert_eq!(
        task["schedule"],
        json!({"type": "webhook", "signature": null, "maxDeliveryAgeMinutes": null})
    );
    assert_eq!(task["nextRunAt"], Value::Null);
    let token = token_of(&task);
    assert_eq!(token.len(), 43);
    assert!(
        token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    assert_eq!(
        task["webhook"],
        json!({
            "path": format!("/api/hooks/scheduled-task%3Acmd-hook/{token}"),
            "url": null,
            "hasSecret": false,
        })
    );
    // A re-save keeps the token; only rotation changes it.
    let saved = harness
        .upsert(webhook_task(json!({"title": "Hook 2"})))
        .await;
    assert_eq!(token_of(&saved), token);
    harness.clock.set("2026-03-01T12:05:00.000Z");
    let rotated = harness
        .ok(
            "scheduledTasks.rotateWebhookToken",
            json!({"id": "scheduled-task:cmd-hook"}),
        )
        .await["task"]
        .clone();
    assert_ne!(token_of(&rotated), token);
    assert_eq!(rotated["updatedAt"], "2026-03-01T12:05:00.000Z");
    let run = harness
        .err(
            "scheduledTasks.runNow",
            json!({"id": "scheduled-task:cmd-hook"}),
        )
        .await;
    assert_eq!(
        run,
        task_error(
            "Webhook tasks run when their URL receives a request.",
            Some("scheduled-task:cmd-hook")
        )
    );
    // Turning a webhook task into a timed one drops its URL.
    let timed = harness
        .upsert(interval_task(json!({"commandId": "cmd-hook"})))
        .await;
    assert!(timed.get("webhook").is_none());
    let not_webhook = harness
        .err(
            "scheduledTasks.rotateWebhookToken",
            json!({"id": "scheduled-task:cmd-hook"}),
        )
        .await;
    assert_eq!(
        not_webhook,
        task_error(
            "Only webhook tasks have a URL token.",
            Some("scheduled-task:cmd-hook")
        )
    );
    let missing = harness
        .err("scheduledTasks.rotateWebhookToken", json!({"id": "x"}))
        .await;
    assert_eq!(missing, task_error("Schedule task not found.", Some("x")));
}

#[tokio::test]
async fn webhook_signature_needs_a_secret() {
    let harness = Harness::new();
    let signature = |extra: Value| {
        let mut signature =
            json!({"header": "X-Hub-Signature-256", "encoding": "hex", "prefix": "sha256="});
        for (key, value) in extra.as_object().unwrap() {
            signature[key] = value.clone();
        }
        webhook_task(json!({"schedule": {"type": "webhook", "signature": signature}}))
    };
    let none = harness
        .err("scheduledTasks.upsert", signature(json!({})))
        .await;
    assert_eq!(
        none,
        task_error(
            "A webhook signature check needs a signing secret.",
            Some("scheduled-task:cmd-hook")
        )
    );
    let unknown_ref = harness
        .err(
            "scheduledTasks.upsert",
            signature(json!({"secretRef": "ref-1"})),
        )
        .await;
    assert_eq!(
        unknown_ref,
        task_error(SECRET_REF_UNAVAILABLE, Some("scheduled-task:cmd-hook"))
    );
    harness
        .host
        .secrets
        .lock()
        .unwrap()
        .insert("ref-1".into(), "s3cret".into());
    let task = harness
        .upsert(signature(json!({"secretRef": "ref-1"})))
        .await;
    assert_eq!(task["webhook"]["hasSecret"], true);
    assert_eq!(
        task["schedule"]["signature"]["header"],
        "x-hub-signature-256"
    );
    // A replay of the save keeps the secret the spent reference stored.
    let replay = harness
        .upsert(signature(json!({"secretRef": "ref-1"})))
        .await;
    assert_eq!(replay["webhook"]["hasSecret"], true);
    // Dropping the signature drops the secret.
    let unsigned = harness.upsert(webhook_task(json!({}))).await;
    assert_eq!(unsigned["webhook"]["hasSecret"], false);
    let plain = harness.upsert(signature(json!({"secret": "plain"}))).await;
    assert_eq!(plain["webhook"]["hasSecret"], true);
}

#[tokio::test]
async fn run_now_without_orchestration_records_a_failed_run() {
    let harness = Harness::without_orchestration();
    let task = harness
        .upsert(interval_task(json!({"commandId": "c"})))
        .await;
    let id = task["id"].as_str().unwrap();
    harness.clock.set("2026-03-01T12:15:00.000Z");
    let ran = harness.ok("scheduledTasks.runNow", json!({"id": id})).await["task"].clone();
    assert_eq!(ran["lastRunStatus"], "failed");
    assert_eq!(ran["lastRunError"], NO_ORCHESTRATION);
    assert_eq!(ran["lastRunAt"], "2026-03-01T12:15:00.000Z");
    assert_eq!(ran["runCount"], 1);
    assert_eq!(ran["nextRunAt"], "2026-03-01T13:15:00.000Z");
    assert_eq!(ran["threadId"], Value::Null);
    let missing = harness
        .err("scheduledTasks.runNow", json!({"id": "nope"}))
        .await;
    assert_eq!(
        missing,
        task_error("Schedule task not found.", Some("nope"))
    );
    // A save that names a thread cannot check it without orchestration.
    let bound = harness
        .err(
            "scheduledTasks.upsert",
            interval_task(json!({"id": id, "threadId": "thread-1"})),
        )
        .await;
    assert_eq!(
        bound,
        task_error("Could not read the destination thread.", Some(id))
    );
}

#[tokio::test]
async fn run_now_launches_then_reuses_a_continue_thread() {
    let harness = Harness::new();
    let task = harness
        .upsert(interval_task(
            json!({"commandId": "c", "threadMode": "continue"}),
        ))
        .await;
    let id = task["id"].as_str().unwrap().to_owned();
    let ran = harness.ok("scheduledTasks.runNow", json!({"id": id})).await["task"].clone();
    assert_eq!(ran["lastRunStatus"], "succeeded");
    assert_eq!(ran["lastRunError"], Value::Null);
    assert_eq!(ran["threadId"], "thread-launched");
    assert_eq!(ran["runCount"], 1);
    let launch = harness.host.launches.lock().unwrap()[0].clone();
    let fire = format!("{id}:{}:manual", ms(NOW));
    assert_eq!(launch.command_id, format!("scheduled-task:{fire}"));
    assert_eq!(launch.message_id, format!("scheduled-task-message:{fire}"));
    assert_eq!(launch.title, "Repo summary");
    assert_eq!(launch.text, "Summarize what changed.");
    assert_eq!(launch.scheduled_task_id, id);
    assert_eq!(launch.workspace_strategy, json!({"type": "root"}));
    // The second run goes to the bound thread.
    harness.clock.set("2026-03-01T12:01:00.000Z");
    let again = harness.ok("scheduledTasks.runNow", json!({"id": id})).await["task"].clone();
    assert_eq!(again["runCount"], 2);
    let send = harness.host.sends.lock().unwrap()[0].clone();
    assert_eq!(send.thread_id, "thread-launched");
    assert_eq!(send.project_id, "project-1");
    assert!(!send.fresh_context);
    assert_eq!(harness.host.launches.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_launched_thread_that_is_already_gone_takes_its_task() {
    let harness = Harness::with_host(FakeHost {
        keep_launched: false,
        ..FakeHost::new()
    });
    let task = harness
        .upsert(interval_task(
            json!({"commandId": "c", "threadMode": "continue"}),
        ))
        .await;
    let (_, mut updates) = stream(
        harness
            .call_as(ALL, "scheduledTasks.subscribe", json!({}))
            .await,
    );
    let ran = harness
        .ok("scheduledTasks.runNow", json!({"id": task["id"]}))
        .await["task"]
        .clone();
    // The run is still reported, from the row it started on.
    assert_eq!(ran["lastRunStatus"], "succeeded");
    assert_eq!(ran["runCount"], 1);
    let mut last = next_frame(&mut updates).await;
    while let Ok(Some(batch)) =
        tokio::time::timeout(Duration::from_millis(100), updates.recv()).await
    {
        last = batch.into_iter().next().unwrap();
    }
    assert_eq!(last["tasks"], json!([]));
}

#[tokio::test]
async fn run_now_leaves_a_new_thread_task_unbound() {
    let harness = Harness::new();
    let task = harness
        .upsert(interval_task(json!({"commandId": "c"})))
        .await;
    let ran = harness
        .ok("scheduledTasks.runNow", json!({"id": task["id"]}))
        .await["task"]
        .clone();
    assert_eq!(ran["lastRunStatus"], "succeeded");
    assert_eq!(ran["threadId"], Value::Null);
}

#[tokio::test]
async fn run_now_follows_a_thread_that_moved_project() {
    let harness = Harness::new();
    harness.host.thread("thread-5", "project-1", false);
    let task = harness
        .upsert(interval_task(json!({
            "commandId": "c",
            "threadId": "thread-5",
            "threadMode": "fresh_session",
        })))
        .await;
    assert_eq!(task["threadId"], "thread-5");
    harness.host.thread("thread-5", "project-2", false);
    harness
        .host
        .send_failures
        .lock()
        .unwrap()
        .push_back(SendFailure::ThreadNotFound("Thread not found.".into()));
    let ran = harness
        .ok("scheduledTasks.runNow", json!({"id": task["id"]}))
        .await["task"]
        .clone();
    assert_eq!(ran["lastRunStatus"], "succeeded");
    let sends = harness.host.sends.lock().unwrap().clone();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].project_id, "project-1");
    assert_eq!(sends[1].project_id, "project-2");
    assert!(sends[1].fresh_context);
    // A refusal is recorded as the run's error.
    harness
        .host
        .send_failures
        .lock()
        .unwrap()
        .push_back(SendFailure::Refused("The thread is busy.".into()));
    harness.clock.set("2026-03-01T12:02:00.000Z");
    let refused = harness
        .ok("scheduledTasks.runNow", json!({"id": task["id"]}))
        .await["task"]
        .clone();
    assert_eq!(refused["lastRunStatus"], "failed");
    assert_eq!(refused["lastRunError"], "The thread is busy.");
    assert_eq!(refused["runCount"], 2);
}

#[tokio::test]
async fn run_now_refuses_a_second_run_while_one_is_running() {
    let gate = Arc::new(Notify::new());
    let host = FakeHost {
        gate: Some(gate.clone()),
        ..FakeHost::new()
    };
    let harness = Harness::with_host(host);
    let task = harness
        .upsert(interval_task(json!({"commandId": "c"})))
        .await;
    let id = task["id"].as_str().unwrap().to_owned();
    let services = harness.services.clone();
    let ctx = harness.ctx(ALL);
    let payload = json!({"id": id});
    let first = tokio::spawn(async move {
        services
            .dispatch(&ctx, "scheduledTasks.runNow", &payload)
            .await
    });
    for _ in 0..500 {
        if !harness.host.launches.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The list shows the run in progress.
    let (initial, _) = stream(
        harness
            .call_as(ALL, "scheduledTasks.subscribe", json!({}))
            .await,
    );
    assert_eq!(initial[0]["tasks"][0]["lastRunStatus"], "running");
    let second = harness
        .err("scheduledTasks.runNow", json!({"id": id}))
        .await;
    assert_eq!(
        second,
        task_error("Schedule task is already running.", Some(&id))
    );
    gate.notify_one();
    let done = success(first.await.unwrap().unwrap())["task"].clone();
    assert_eq!(done["lastRunStatus"], "succeeded");
    // Released, so the next run starts.
    gate.notify_one();
    let next = harness.ok("scheduledTasks.runNow", json!({"id": id})).await["task"].clone();
    assert_eq!(next["runCount"], 2);
}

#[tokio::test]
async fn destination_threads_are_checked_on_save() {
    let harness = Harness::new();
    harness.host.thread("archived", "project-1", true);
    harness.host.thread("elsewhere", "project-2", false);
    harness.host.thread("good", "project-1", false);
    let cases = [
        ("missing", "That thread no longer exists."),
        (
            "archived",
            "That thread is archived. Unarchive it or pick another destination.",
        ),
        ("elsewhere", "That thread belongs to a different project."),
    ];
    for (thread, message) in cases {
        let error = harness
            .err(
                "scheduledTasks.upsert",
                interval_task(json!({"commandId": "c", "threadId": thread})),
            )
            .await;
        assert_eq!(
            error,
            task_error(message, Some("scheduled-task:c")),
            "{thread}"
        );
    }
    let bound = harness
        .upsert(interval_task(json!({"commandId": "c", "threadId": "good"})))
        .await;
    assert_eq!(bound["threadId"], "good");
    assert_eq!(bound["threadMode"], "continue");
    // An unchanged destination is not checked again, so an archived thread
    // keeps its task editable.
    harness.host.thread("good", "project-1", true);
    let edited = harness
        .upsert(interval_task(json!({"commandId": "c", "title": "Edited"})))
        .await;
    assert_eq!(edited["threadId"], "good");
    let unbound = harness
        .upsert(interval_task(
            json!({"commandId": "c", "unbindThread": true}),
        ))
        .await;
    assert_eq!(unbound["threadId"], Value::Null);
}

#[tokio::test]
async fn subscribe_sends_the_list_then_every_change() {
    let harness = Harness::new();
    let (initial, mut updates) = stream(
        harness
            .call_as(ALL, "scheduledTasks.subscribe", json!({}))
            .await,
    );
    assert_eq!(
        initial,
        vec![json!({"tasks": [], "timeZone": "America/New_York"})]
    );
    let (_, mut readers) = stream(
        harness
            .call_as(&[READ], "scheduledTasks.subscribe", json!({}))
            .await,
    );
    harness.upsert(webhook_task(json!({}))).await;
    let frame = next_frame(&mut updates).await;
    assert_eq!(frame["tasks"].as_array().unwrap().len(), 1);
    assert!(frame["tasks"][0]["webhook"]["path"].is_string());
    // A session that may not operate sees the task without its URL.
    let read_only = next_frame(&mut readers).await;
    assert!(read_only["tasks"][0].get("webhook").is_none());
    assert_eq!(read_only["tasks"][0]["id"], "scheduled-task:cmd-hook");
    // Newest first.
    harness.clock.set("2026-03-01T12:01:00.000Z");
    harness
        .upsert(interval_task(json!({"commandId": "later"})))
        .await;
    let frame = next_frame(&mut updates).await;
    let ids: Vec<&str> = frame["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["scheduled-task:later", "scheduled-task:cmd-hook"]);
    harness
        .ok(
            "scheduledTasks.delete",
            json!({"id": "scheduled-task:later"}),
        )
        .await;
    let frame = next_frame(&mut updates).await;
    assert_eq!(frame["tasks"].as_array().unwrap().len(), 1);
    no_frame(&mut updates).await;
}

#[tokio::test]
async fn free_dispatch_shares_one_service_per_state_directory() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ServiceContext {
        state_dir: dir.path().to_path_buf(),
        workspace_root: dir.path().to_path_buf(),
        granted_scopes: ALL.iter().map(|scope| scope.to_string()).collect(),
    };
    let (_, mut updates) = stream(
        scheduled::dispatch(&ctx, "scheduledTasks.subscribe", &json!({}))
            .await
            .unwrap(),
    );
    let saved = success(
        scheduled::dispatch(&ctx, "scheduledTasks.upsert", &interval_task(json!({})))
            .await
            .unwrap(),
    );
    let frame = next_frame(&mut updates).await;
    assert_eq!(frame["tasks"][0]["id"], saved["task"]["id"]);
    assert!(dir.path().join(STORE_FILE).is_file());
}

#[tokio::test]
async fn tasks_survive_a_restart() {
    let harness = Harness::new();
    let task = harness
        .upsert(interval_task(json!({"commandId": "c"})))
        .await;
    let restarted = ScheduledServices::new(
        harness.dir.path(),
        ScheduledOptions {
            clock: harness.clock.clone(),
            time_zone: time_zone(),
            host: Arc::new(NoOrchestration),
        },
    );
    let listed = restarted
        .dispatch(&harness.ctx(ALL), "scheduledTasks.subscribe", &json!({}))
        .await
        .unwrap();
    let (initial, _) = stream(listed);
    assert_eq!(initial[0]["tasks"], json!([task]));
}

#[tokio::test]
async fn webhook_deliveries_are_listed_and_read() {
    let harness = Harness::new();
    let task = harness.upsert(webhook_task(json!({}))).await;
    let id = task["id"].as_str().unwrap();
    let dir = harness.dir.path();
    insert_delivery(dir, "d-old", id, "2026-03-01T12:01:00.000Z", "accepted");
    insert_delivery(dir, "d-new", id, "2026-03-01T12:02:00.000Z", "accepted");
    insert_delivery(
        dir,
        "d-filtered",
        id,
        "2026-03-01T12:03:00.000Z",
        "filtered",
    );
    insert_delivery(
        dir,
        "d-other",
        "another-task",
        "2026-03-01T12:04:00.000Z",
        "accepted",
    );
    hold_delivery_window(dir, "d-new", id);
    let listed = harness
        .ok("scheduledTasks.listWebhookDeliveries", json!({"id": id}))
        .await;
    let ids: Vec<&str> = listed["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|delivery| delivery["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["d-new", "d-old"]);
    assert_eq!(
        listed["deliveries"][0],
        json!({
            "id": "d-new",
            "taskId": id,
            "receivedAt": "2026-03-01T12:02:00.000Z",
            "method": "POST",
            "contentType": "application/json",
            "bodyBytes": 11,
            "outcome": "accepted",
            "signatureVerified": true,
            "pendingWindow": true,
            "missingFields": ["body.title"],
            "error": null,
        })
    );
    assert_eq!(listed["deliveries"][1]["pendingWindow"], false);
    let any = harness
        .ok(
            "scheduledTasks.listWebhookDeliveries",
            json!({"id": id, "acceptAnyOutcome": true}),
        )
        .await;
    assert_eq!(any["deliveries"][0]["id"], "d-filtered");
    let detail = harness
        .ok(
            "scheduledTasks.getWebhookDelivery",
            json!({"id": id, "deliveryId": "d-old"}),
        )
        .await["delivery"]
        .clone();
    assert_eq!(detail["query"], "ref=main");
    assert_eq!(
        detail["headers"],
        json!({"content-type": "application/json", "x-github-event": "issues"})
    );
    assert_eq!(detail["body"], "{\"issue\":7}");
    assert_eq!(detail["bodyTruncated"], false);
    assert_eq!(detail["renderedPrompt"], "Triage issue 7");
    for (delivery, any) in [
        ("d-filtered", false),
        ("d-missing", true),
        ("d-other", true),
    ] {
        let error = harness
            .err(
                "scheduledTasks.getWebhookDelivery",
                json!({"id": id, "deliveryId": delivery, "acceptAnyOutcome": any}),
            )
            .await;
        assert_eq!(
            error,
            task_error("Webhook delivery not found.", Some(id)),
            "{delivery}"
        );
    }
    let filtered = harness
        .ok(
            "scheduledTasks.getWebhookDelivery",
            json!({"id": id, "deliveryId": "d-filtered", "acceptAnyOutcome": true}),
        )
        .await;
    assert_eq!(filtered["delivery"]["outcome"], "filtered");
}

#[tokio::test]
async fn workflows_off_refuse_like_the_original() {
    let harness = Harness::new();
    let off = json!({"_tag": "WorkflowRequestError", "message": WORKFLOWS_OFF});
    assert_eq!(
        harness
            .err("workflows.get", json!({"runId": "run-1"}))
            .await,
        off
    );
    assert_eq!(
        harness
            .err("workflows.about", json!({"subject": "https://x"}))
            .await,
        off
    );
    let directory = harness
        .dir
        .path()
        .join("workflows")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        harness.ok("workflows.getDefinition", json!({})).await,
        json!({
            "directory": directory,
            "single": false,
            "files": [],
            "problems": [{"message": WORKFLOWS_OFF}],
            "revision": 0,
            "problem": null,
        })
    );
    let refused = json!({"changed": false, "problems": [{"message": WORKFLOWS_OFF}]});
    assert_eq!(
        harness
            .ok(
                "workflows.saveDefinition",
                json!({"name": "a.ts", "source": "x"})
            )
            .await,
        refused
    );
    assert_eq!(
        harness
            .ok("workflows.deleteDefinition", json!({"name": "a.ts"}))
            .await,
        refused
    );
    let (initial, mut updates) = stream(
        harness
            .call_as(ALL, "workflows.subscribe", json!({"changes": true}))
            .await,
    );
    assert_eq!(
        initial,
        vec![json!({"workflows": [], "runs": [], "questions": []})]
    );
    no_frame(&mut updates).await;
    let (counts, _) = stream(harness.call_as(ALL, "workflows.counts", json!({})).await);
    assert_eq!(
        counts,
        vec![json!({"needsYou": 0, "active": 0, "total": 0})]
    );
    // Nothing was created on disk while off.
    assert!(!harness.dir.path().join("workflows").exists());
}

#[tokio::test]
async fn workflows_on_list_and_change_definition_files() {
    let harness = Harness::new();
    harness.enable_workflows();
    let folder = harness.dir.path().join("workflows");
    assert_eq!(
        harness.ok("workflows.getDefinition", json!({})).await["revision"],
        0
    );
    assert!(folder.is_dir());
    std::fs::write(folder.join("release.ts"), "T3.workflow({})").unwrap();
    std::fs::write(folder.join("bad name.ts"), "").unwrap();
    std::fs::write(folder.join(".draft.ts"), "").unwrap();
    let read = harness.ok("workflows.getDefinition", json!({})).await;
    let naming = "Name the file with letters, digits, dashes, underscores and dots, ending in .ts: for example release.ts.";
    assert_eq!(
        read,
        json!({
            "directory": folder.to_string_lossy(),
            "single": false,
            "files": [{
                "name": "release.ts",
                "source": "T3.workflow({})",
                "workflows": [],
                "problems": [{"message": NO_ENGINE, "file": "release.ts"}],
            }],
            "problems": [{"message": format!("It is not loaded. {naming}"), "file": "bad name.ts"}],
            "revision": 1,
            "problem": format!("release.ts: {NO_ENGINE}\nbad name.ts: It is not loaded. {naming}"),
        })
    );
    // Reading again without a change keeps the revision.
    assert_eq!(
        harness.ok("workflows.getDefinition", json!({})).await["revision"],
        1
    );
    assert_eq!(
        harness
            .ok(
                "workflows.saveDefinition",
                json!({"name": "../x.ts", "source": ""})
            )
            .await,
        json!({"changed": false, "problems": [{"message": naming}]})
    );
    // No file loads here, so none is written.
    assert_eq!(
        harness
            .ok(
                "workflows.saveDefinition",
                json!({"name": "new.ts", "source": "x"})
            )
            .await,
        json!({"changed": false, "problems": [{"message": NO_ENGINE, "file": "new.ts"}]})
    );
    assert!(!folder.join("new.ts").exists());
    assert_eq!(
        harness
            .ok("workflows.deleteDefinition", json!({"name": "release.ts"}))
            .await,
        json!({"changed": true, "problems": []})
    );
    assert!(!folder.join("release.ts").exists());
    let gone = harness
        .ok("workflows.deleteDefinition", json!({"name": "release.ts"}))
        .await;
    assert_eq!(gone["changed"], false);
    assert!(
        gone["problems"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Could not delete release.ts: ")
    );
    let read = harness.ok("workflows.getDefinition", json!({})).await;
    assert_eq!(read["files"], json!([]));
    assert_eq!(read["revision"], 2);
    assert_eq!(
        read["problem"],
        format!("bad name.ts: It is not loaded. {naming}")
    );
    assert_eq!(
        harness
            .err("workflows.get", json!({"runId": "run-1"}))
            .await,
        json!({"_tag": "WorkflowRequestError", "message": "Workflow run run-1 was not found."})
    );
    assert_eq!(
        harness
            .ok(
                "workflows.about",
                json!({"subject": "https://github.com/o/r/issues/1"})
            )
            .await,
        json!({"runs": [], "questions": []})
    );
}

#[tokio::test]
async fn workflow_streams_follow_definition_changes() {
    let harness = Harness::new();
    harness.enable_workflows();
    let (initial, mut updates) =
        stream(harness.call_as(ALL, "workflows.subscribe", json!({})).await);
    assert_eq!(
        initial,
        vec![json!({
            "workflows": [],
            "runs": [],
            "questions": [],
            "definition": {"revision": 0, "problem": null},
        })]
    );
    let (counts, mut count_updates) =
        stream(harness.call_as(ALL, "workflows.counts", json!({})).await);
    assert_eq!(
        counts,
        vec![json!({"needsYou": 0, "active": 0, "total": 0})]
    );
    let folder = harness.dir.path().join("workflows");
    std::fs::write(folder.join("a.ts"), "x").unwrap();
    harness.ok("workflows.getDefinition", json!({})).await;
    let frame = next_frame(&mut updates).await;
    assert_eq!(
        frame["definition"],
        json!({"revision": 1, "problem": format!("a.ts: {NO_ENGINE}")})
    );
    assert_eq!(
        next_frame(&mut count_updates).await,
        json!({"needsYou": 0, "active": 0, "total": 0})
    );
    harness
        .ok("workflows.deleteDefinition", json!({"name": "a.ts"}))
        .await;
    let frame = next_frame(&mut updates).await;
    assert_eq!(frame["definition"], json!({"revision": 2, "problem": null}));
}

/// One response of each method, pinned in a fixture that a Node script
/// decodes with the original contracts (see the task log). The random
/// webhook token and the temporary directory are replaced by placeholders.
#[tokio::test]
async fn wire_samples_match_the_pinned_fixture() {
    let harness = Harness::without_orchestration();
    let mut samples = serde_json::Map::new();
    let mut add = |key: &str, value: Value| {
        samples.insert(key.to_owned(), value);
    };
    add(
        "scheduledTasks.upsert",
        harness
            .ok(
                "scheduledTasks.upsert",
                interval_task(json!({
                    "commandId": "cmd-daily",
                    "schedule": {"type": "fixed_time", "timeOfDay": "09:30", "weekdays": [1, 2, 3, 4, 5]},
                    "threadMode": "continue",
                    "workspaceStrategy": {"type": "worktree", "baseRef": "main", "branch": "t3/daily"},
                    "modelSelection": {"instanceId": "codex", "model": "gpt-5", "options": [{"id": "effort", "value": "high"}]},
                    "createdBy": "agent",
                    "creationSource": "mcp",
                })),
            )
            .await,
    );
    add(
        "scheduledTasks.upsert#webhook",
        harness
            .ok(
                "scheduledTasks.upsert",
                webhook_task(json!({"schedule": {
                    "type": "webhook",
                    "signature": {"header": "X-Hub-Signature-256", "encoding": "hex", "prefix": "sha256=", "secret": "s"},
                    "maxDeliveryAgeMinutes": 30,
                    "filters": [{"path": "headers.x-github-event", "op": "equals", "value": "issues"}],
                }})),
            )
            .await,
    );
    add(
        "scheduledTasks.setEnabled",
        harness
            .ok(
                "scheduledTasks.setEnabled",
                json!({"id": "scheduled-task:cmd-daily", "enabled": false}),
            )
            .await,
    );
    harness
        .ok(
            "scheduledTasks.setEnabled",
            json!({"id": "scheduled-task:cmd-daily", "enabled": true}),
        )
        .await;
    add(
        "scheduledTasks.runNow",
        harness
            .ok(
                "scheduledTasks.runNow",
                json!({"id": "scheduled-task:cmd-daily"}),
            )
            .await,
    );
    add(
        "scheduledTasks.rotateWebhookToken",
        harness
            .ok(
                "scheduledTasks.rotateWebhookToken",
                json!({"id": "scheduled-task:cmd-hook"}),
            )
            .await,
    );
    let (initial, _) = stream(
        harness
            .call_as(ALL, "scheduledTasks.subscribe", json!({}))
            .await,
    );
    add("scheduledTasks.subscribe", initial[0].clone());
    let (initial, _) = stream(
        harness
            .call_as(&[READ], "scheduledTasks.subscribe", json!({}))
            .await,
    );
    add("scheduledTasks.subscribe#read", initial[0].clone());
    let dir = harness.dir.path();
    insert_delivery(
        dir,
        "d-1",
        "scheduled-task:cmd-hook",
        "2026-03-01T12:01:00.000Z",
        "accepted",
    );
    hold_delivery_window(dir, "d-1", "scheduled-task:cmd-hook");
    add(
        "scheduledTasks.listWebhookDeliveries",
        harness
            .ok(
                "scheduledTasks.listWebhookDeliveries",
                json!({"id": "scheduled-task:cmd-hook"}),
            )
            .await,
    );
    add(
        "scheduledTasks.getWebhookDelivery",
        harness
            .ok(
                "scheduledTasks.getWebhookDelivery",
                json!({"id": "scheduled-task:cmd-hook", "deliveryId": "d-1"}),
            )
            .await,
    );
    add(
        "scheduledTasks.delete",
        harness
            .ok(
                "scheduledTasks.delete",
                json!({"id": "scheduled-task:cmd-daily"}),
            )
            .await,
    );
    add(
        "scheduledTasks.runNow#error",
        harness
            .err(
                "scheduledTasks.runNow",
                json!({"id": "scheduled-task:cmd-hook"}),
            )
            .await,
    );
    add(
        "scheduledTasks.upsert#denied",
        failure(
            harness
                .call_as(&[READ], "scheduledTasks.upsert", interval_task(json!({})))
                .await,
        ),
    );
    let (initial, _) = stream(harness.call_as(ALL, "workflows.subscribe", json!({})).await);
    add("workflows.subscribe#off", initial[0].clone());
    add(
        "workflows.getDefinition#off",
        harness.ok("workflows.getDefinition", json!({})).await,
    );
    add(
        "workflows.get#error",
        harness
            .err("workflows.get", json!({"runId": "run-1"}))
            .await,
    );
    harness.enable_workflows();
    std::fs::create_dir_all(dir.join("workflows")).unwrap();
    std::fs::write(
        dir.join("workflows").join("release.ts"),
        "export default []",
    )
    .unwrap();
    add(
        "workflows.getDefinition",
        harness.ok("workflows.getDefinition", json!({})).await,
    );
    let (initial, _) = stream(
        harness
            .call_as(ALL, "workflows.subscribe", json!({"changes": true}))
            .await,
    );
    add("workflows.subscribe", initial[0].clone());
    let (initial, _) = stream(harness.call_as(ALL, "workflows.counts", json!({})).await);
    add("workflows.counts", initial[0].clone());
    add(
        "workflows.about",
        harness
            .ok(
                "workflows.about",
                json!({"subject": "https://github.com/o/r/pull/2"}),
            )
            .await,
    );
    add(
        "workflows.saveDefinition",
        harness
            .ok(
                "workflows.saveDefinition",
                json!({"name": "new.ts", "source": "x"}),
            )
            .await,
    );
    add(
        "workflows.deleteDefinition",
        harness
            .ok("workflows.deleteDefinition", json!({"name": "release.ts"}))
            .await,
    );

    let first_token = token_of(&samples["scheduledTasks.upsert#webhook"]["task"]);
    let token = token_of(&samples["scheduledTasks.rotateWebhookToken"]["task"]);
    let text = serde_json::to_string_pretty(&Value::Object(samples))
        .unwrap()
        .replace(&first_token, "FIRST_TOKEN")
        .replace(&token, "TOKEN")
        .replace(&dir.to_string_lossy().into_owned(), "/state");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scheduled_wire.json");
    if std::env::var_os("T3_BLESS_FIXTURES").is_some() {
        std::fs::write(&fixture, format!("{text}\n")).unwrap();
    }
    let pinned = std::fs::read_to_string(&fixture).expect("the pinned fixture");
    assert_eq!(text.trim_end(), pinned.trim_end());
}
