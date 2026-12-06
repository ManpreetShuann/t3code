//! Behavior of the terminal family through its real dispatch entry point,
//! with `/bin/sh` in temporary directories.

use std::{path::Path, time::Duration};

use serde_json::{Map, Value, json};
use t3_native_server::services::{
    Dispatch, ServiceContext,
    terminal::{self, TerminalOptions},
};
use tempfile::TempDir;
use tokio::{sync::mpsc, time::timeout};

const WAIT: Duration = Duration::from_secs(15);
const BOTH: &[&str] = &["terminal:operate", "terminal:read"];

struct Fixture {
    state: TempDir,
    workspace: TempDir,
    ctx: ServiceContext,
}

impl Fixture {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(adjust: impl FnOnce(&mut TerminalOptions)) -> Self {
        let state = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let mut options = TerminalOptions {
            shell: Some("/bin/sh".into()),
            base_env: vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("HOME".into(), workspace.path().display().to_string()),
            ],
            kill_grace: Duration::from_millis(500),
            ..TerminalOptions::default()
        };
        adjust(&mut options);
        terminal::configure(state.path(), options);
        let ctx = context(state.path(), workspace.path(), BOTH);
        Self {
            state,
            workspace,
            ctx,
        }
    }

    fn cwd(&self) -> String {
        self.workspace.path().display().to_string()
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        terminal::dispatch(&self.ctx, tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is a terminal method"))
    }

    async fn ok(&self, tag: &str, payload: Value) -> Value {
        success(self.call(tag, payload).await)
    }

    async fn open(&self, thread: &str) -> Value {
        self.ok(
            "terminal.open",
            json!({ "threadId": thread, "terminalId": "term-1", "cwd": self.cwd() }),
        )
        .await
    }

    async fn attach(&self, thread: &str, extra: Value) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        let mut payload = json!({ "threadId": thread, "terminalId": "term-1" });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        stream(self.call("terminal.attach", payload).await)
    }

    async fn write(&self, thread: &str, data: &str) {
        let written = self
            .ok(
                "terminal.write",
                json!({ "threadId": thread, "terminalId": "term-1", "data": data }),
            )
            .await;
        assert_eq!(written, Value::Null);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        terminal::shutdown(self.state.path());
    }
}

fn context(state: &Path, workspace: &Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state.to_path_buf(),
        workspace_root: workspace.to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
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

/// Collects stream events until `done` holds for the output so far or an event.
async fn collect_until(
    updates: &mut mpsc::Receiver<Vec<Value>>,
    mut done: impl FnMut(&str, &Value) -> bool,
) -> (Vec<Value>, String) {
    let mut events = Vec::new();
    let mut output = String::new();
    let result = timeout(WAIT, async {
        loop {
            let batch = updates.recv().await.expect("stream stays open");
            for event in batch {
                if event["type"] == "output" {
                    output.push_str(event["data"].as_str().unwrap());
                }
                let finished = done(&output, &event);
                events.push(event);
                if finished {
                    return;
                }
            }
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "timed out; events so far: {events:?}; output: {output:?}"
    );
    (events, output)
}

async fn wait_for_output(updates: &mut mpsc::Receiver<Vec<Value>>, needle: &str) -> String {
    collect_until(updates, |output, _| output.contains(needle))
        .await
        .1
}

async fn wait_for_event(updates: &mut mpsc::Receiver<Vec<Value>>, kind: &str) -> Value {
    let (events, _) = collect_until(updates, |_, event| event["type"] == kind).await;
    events.last().cloned().unwrap()
}

/// The number after the first `label=` that a shell printed, not the typed command.
fn printed_number(output: &str, label: &str) -> i32 {
    output
        .match_indices(label)
        .find_map(|(index, _)| {
            let digits: String = output[index + label.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse().ok()
        })
        .unwrap_or_else(|| panic!("no {label}<number> in {output:?}"))
}

/// Whether a process is running; a zombie has already ended.
fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rfind(')')
            .and_then(|end| stat[end + 2..].chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X'),
        Err(_) => false,
    }
}

async fn assert_ends(pids: &[i32]) {
    let ended = timeout(WAIT, async {
        while pids.iter().any(|pid| alive(*pid)) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(ended.is_ok(), "processes still running: {pids:?}");
}

#[tokio::test]
async fn open_runs_a_shell_in_the_cwd_and_attach_streams_output() {
    let fixture = Fixture::new();
    let snapshot = fixture.open("thread-a").await;
    assert_eq!(snapshot["status"], "running");
    assert_eq!(snapshot["cwd"], fixture.cwd());
    assert_eq!(snapshot["worktreePath"], Value::Null);
    assert_eq!(snapshot["label"], "Terminal 1");
    assert_eq!(
        (snapshot["cols"].as_u64(), snapshot["rows"].as_u64()),
        (Some(120), Some(30))
    );
    assert_eq!(snapshot["supportsConditionalWrites"], true);
    assert!(snapshot["pid"].as_i64().is_some_and(|pid| pid > 0));

    let (initial, mut updates) = fixture.attach("thread-a", json!({})).await;
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["type"], "snapshot");
    assert_eq!(initial[0]["snapshot"]["pid"], snapshot["pid"]);

    fixture
        .write(
            "thread-a",
            "echo sum=$((40+2)) where=$(pwd) thread=$T3CODE_THREAD_ID\n",
        )
        .await;
    let output = wait_for_output(&mut updates, "thread=thread-a").await;
    assert!(output.contains("sum=42"), "{output:?}");
    let real_cwd = std::fs::canonicalize(fixture.workspace.path()).unwrap();
    assert!(
        output.contains(&format!("where={}", real_cwd.display())),
        "{output:?}"
    );

    // The same terminal opened again keeps its process.
    let again = fixture.open("thread-a").await;
    assert_eq!(again["pid"], snapshot["pid"]);
}

#[tokio::test]
async fn cwd_errors_match_the_original() {
    let fixture = Fixture::new();
    let missing = fixture.workspace.path().join("missing");
    let error = failure(
        fixture
            .call(
                "terminal.open",
                json!({ "threadId": "t", "terminalId": "term-1", "cwd": missing }),
            )
            .await,
    );
    assert_eq!(
        error,
        json!({ "_tag": "TerminalCwdNotFoundError", "cwd": missing.display().to_string() })
    );

    let file = fixture.workspace.path().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let error = failure(
        fixture
            .call(
                "terminal.open",
                json!({ "threadId": "t", "terminalId": "term-1", "cwd": file }),
            )
            .await,
    );
    assert_eq!(error["_tag"], "TerminalCwdNotDirectoryError");

    // A cwd that fails also fails an attach that would open the terminal.
    let error = failure(
        fixture
            .call(
                "terminal.attach",
                json!({ "threadId": "t", "terminalId": "term-1", "cwd": missing }),
            )
            .await,
    );
    assert_eq!(error["_tag"], "TerminalCwdNotFoundError");
    // An attach without a cwd cannot open one.
    let error = failure(
        fixture
            .call(
                "terminal.attach",
                json!({ "threadId": "t", "terminalId": "term-1" }),
            )
            .await,
    );
    assert_eq!(
        error,
        json!({ "_tag": "TerminalSessionLookupError", "threadId": "t", "terminalId": "term-1" })
    );
}

#[tokio::test]
async fn malformed_payloads_fail_with_a_tagged_error() {
    let fixture = Fixture::new();
    let long = "x".repeat(65_537);
    let cases = [
        (
            "terminal.open",
            json!({ "threadId": "t", "terminalId": "term-1" }),
        ),
        (
            "terminal.open",
            json!({ "threadId": " ", "terminalId": "term-1", "cwd": "/" }),
        ),
        (
            "terminal.open",
            json!({ "threadId": "t", "terminalId": "term-1", "cwd": "/", "cols": 0 }),
        ),
        (
            "terminal.open",
            json!({ "threadId": "t", "terminalId": "term-1", "cwd": "/", "env": { "GOOD": 5 } }),
        ),
        (
            "terminal.attach",
            json!({ "threadId": "t", "terminalId": "x".repeat(129) }),
        ),
        ("terminal.observe", json!([])),
        (
            "terminal.write",
            json!({ "threadId": "t", "terminalId": "term-1", "data": long }),
        ),
        (
            "terminal.write",
            json!({ "threadId": "t", "terminalId": "term-1", "data": "", "plainWrite": "start" }),
        ),
        (
            "terminal.resize",
            json!({ "threadId": "t", "terminalId": "term-1", "cols": 80, "rows": 501 }),
        ),
        ("terminal.clear", json!({ "threadId": "t" })),
        (
            "terminal.close",
            json!({ "threadId": "t", "deleteHistory": "yes" }),
        ),
        ("subscribeTerminalMetadata", json!(null)),
    ];
    for (tag, payload) in cases {
        let error = failure(fixture.call(tag, payload.clone()).await);
        assert_eq!(error["_tag"], "InvalidPayload", "{tag} {payload}");
        assert_eq!(error["method"], tag);
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
    }
    assert!(
        terminal::dispatch(&fixture.ctx, "terminal.restart", &json!({}))
            .await
            .is_none()
    );
    assert!(
        terminal::dispatch(&fixture.ctx, "git.status", &json!({}))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn missing_scopes_are_denied_before_any_work() {
    let fixture = Fixture::new();
    let read_only = context(
        fixture.state.path(),
        fixture.workspace.path(),
        &["terminal:read"],
    );
    let operate_only = context(
        fixture.state.path(),
        fixture.workspace.path(),
        &["terminal:operate"],
    );
    let open = json!({ "threadId": "t", "terminalId": "term-1", "cwd": fixture.cwd() });
    let session = json!({ "threadId": "t", "terminalId": "term-1" });
    let operate_methods = [
        ("terminal.open", open.clone()),
        ("terminal.attach", session.clone()),
        (
            "terminal.write",
            json!({ "threadId": "t", "terminalId": "term-1", "data": "x" }),
        ),
        (
            "terminal.resize",
            json!({ "threadId": "t", "terminalId": "term-1", "cols": 80, "rows": 24 }),
        ),
        ("terminal.clear", session.clone()),
        ("terminal.close", json!({ "threadId": "t" })),
    ];
    for (tag, payload) in operate_methods {
        let error = failure(terminal::dispatch(&read_only, tag, &payload).await.unwrap());
        assert_eq!(
            error,
            json!({
                "_tag": "EnvironmentAuthorizationError",
                "requiredScope": "terminal:operate",
                "requiredPermission": "terminal:operate",
                "message": "The authenticated token is missing required scope: terminal:operate.",
            }),
            "{tag}"
        );
    }
    for (tag, payload) in [
        ("terminal.observe", session.clone()),
        ("subscribeTerminalMetadata", json!({})),
    ] {
        let error = failure(
            terminal::dispatch(&operate_only, tag, &payload)
                .await
                .unwrap(),
        );
        assert_eq!(error["requiredPermission"], "terminal:read", "{tag}");
    }
    // Nothing was started by the denied open.
    let (initial, _updates) = stream(fixture.call("subscribeTerminalMetadata", json!({})).await);
    assert_eq!(initial[0]["terminals"], json!([]));
}

#[tokio::test]
async fn attach_replays_history_within_the_requested_bounds() {
    let fixture = Fixture::with(|options| options.history_line_limit = 40);
    fixture.open("thread-h").await;
    let (_, mut updates) = fixture.attach("thread-h", json!({})).await;
    fixture
        .write(
            "thread-h",
            "i=0; while [ $i -lt 300 ]; do echo line-$i; i=$((i+1)); done; echo done=$((1+1))\n",
        )
        .await;
    wait_for_output(&mut updates, "done=2").await;

    let (initial, _bounded) = fixture
        .attach("thread-h", json!({ "maxHistoryBytes": 200 }))
        .await;
    let history = initial[0]["snapshot"]["history"].as_str().unwrap();
    assert!(history.len() <= 200, "{} bytes", history.len());
    assert!(history.contains("line-299"), "{history:?}");

    let (initial, _observer) = stream(
        fixture
            .call(
                "terminal.observe",
                json!({ "threadId": "thread-h", "terminalId": "term-1" }),
            )
            .await,
    );
    let history = initial[0]["snapshot"]["history"].as_str().unwrap();
    assert!(
        history.lines().count() <= 40,
        "{} lines",
        history.lines().count()
    );
    assert!(history.contains("line-299") && !history.contains("line-200\r\n"));
}

#[tokio::test]
async fn resize_and_clear_reach_the_terminal() {
    let fixture = Fixture::new();
    fixture.open("thread-r").await;
    let (_, mut updates) = fixture.attach("thread-r", json!({})).await;
    let resized = fixture
        .ok(
            "terminal.resize",
            json!({ "threadId": "thread-r", "terminalId": "term-1", "cols": 90, "rows": 20 }),
        )
        .await;
    assert_eq!(resized, Value::Null);
    let activity = wait_for_event(&mut updates, "activity").await;
    assert_eq!(
        (activity["cols"].as_u64(), activity["rows"].as_u64()),
        (Some(90), Some(20))
    );

    fixture
        .write("thread-r", "stty size; echo marker=$((6*7))\n")
        .await;
    let output = wait_for_output(&mut updates, "marker=42").await;
    assert!(output.contains("20 90"), "{output:?}");

    let cleared = fixture
        .ok(
            "terminal.clear",
            json!({ "threadId": "thread-r", "terminalId": "term-1" }),
        )
        .await;
    assert_eq!(cleared, Value::Null);
    let event = wait_for_event(&mut updates, "cleared").await;
    assert_eq!(event["threadId"], "thread-r");
    let (initial, _observer) = stream(
        fixture
            .call(
                "terminal.observe",
                json!({ "threadId": "thread-r", "terminalId": "term-1" }),
            )
            .await,
    );
    let snapshot = &initial[0]["snapshot"];
    assert!(!snapshot["history"].as_str().unwrap().contains("marker=42"));
    assert_eq!(
        (snapshot["cols"].as_u64(), snapshot["rows"].as_u64()),
        (Some(90), Some(20))
    );

    let missing = failure(
        fixture
            .call(
                "terminal.clear",
                json!({ "threadId": "nope", "terminalId": "term-1" }),
            )
            .await,
    );
    assert_eq!(missing["_tag"], "TerminalSessionLookupError");
}

#[tokio::test]
async fn exits_and_the_metadata_stream_follow_the_session() {
    let fixture = Fixture::new();
    let (initial, mut metadata) =
        stream(fixture.call("subscribeTerminalMetadata", json!({})).await);
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["type"], "snapshot");
    assert_eq!(initial[0]["terminals"], json!([]));
    assert!(
        initial[0]["managerId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );

    let snapshot = fixture.open("thread-m").await;
    let upsert = wait_for_event(&mut metadata, "upsert").await;
    assert_eq!(upsert["terminal"]["threadId"], "thread-m");
    assert_eq!(upsert["terminal"]["status"], "running");
    assert_eq!(upsert["terminal"]["pid"], snapshot["pid"]);
    assert_eq!(upsert["terminal"]["hasRunningSubprocess"], false);

    let (_, mut updates) = fixture.attach("thread-m", json!({})).await;
    fixture.write("thread-m", "exit 3\n").await;
    let exited = wait_for_event(&mut updates, "exited").await;
    assert_eq!(
        (exited["exitCode"].as_i64(), exited["exitSignal"].as_i64()),
        (Some(3), Some(0))
    );
    let (events, _) = collect_until(&mut metadata, |_, event| {
        event["type"] == "upsert" && event["terminal"]["status"] == "exited"
    })
    .await;
    let exited = &events.last().unwrap()["terminal"];
    assert_eq!(
        (exited["exitCode"].as_i64(), exited["pid"].clone()),
        (Some(3), Value::Null)
    );

    // Writing to an exited terminal is ignored; a changed process is reported.
    fixture.write("thread-m", "ignored\n").await;
    let changed = failure(
        fixture
            .call(
                "terminal.write",
                json!({ "threadId": "thread-m", "terminalId": "term-1", "data": "x", "expectedPid": 1 }),
            )
            .await,
    );
    assert_eq!(changed, json!({ "_tag": "TerminalProcessChangedError" }));

    let closed = fixture
        .ok("terminal.close", json!({ "threadId": "thread-m" }))
        .await;
    assert_eq!(closed, Value::Null);
    let removed = wait_for_event(&mut metadata, "remove").await;
    assert_eq!(
        removed,
        json!({ "type": "remove", "threadId": "thread-m", "terminalId": "term-1" })
    );
    let closed = wait_for_event(&mut updates, "closed").await;
    assert_eq!(closed["terminalId"], "term-1");

    let missing = failure(
        fixture
            .call(
                "terminal.observe",
                json!({ "threadId": "thread-m", "terminalId": "term-1" }),
            )
            .await,
    );
    assert_eq!(missing["_tag"], "TerminalSessionLookupError");
    let missing = failure(
        fixture
            .call(
                "terminal.write",
                json!({ "threadId": "thread-m", "terminalId": "term-1", "data": "x" }),
            )
            .await,
    );
    assert_eq!(missing["_tag"], "TerminalSessionLookupError");
    // A resumed attach to a closed terminal reports it closed instead of reopening it.
    let (initial, _) = fixture
        .attach("thread-m", json!({ "cwd": fixture.cwd(), "resume": true }))
        .await;
    assert_eq!(
        initial,
        vec![json!({ "type": "closed", "threadId": "thread-m", "terminalId": "term-1" })]
    );
}

#[tokio::test]
async fn split_writes_hold_other_writers_until_they_end() {
    let fixture = Fixture::new();
    fixture.open("thread-s").await;
    let (_, mut updates) = fixture.attach("thread-s", json!({})).await;
    let part = |data: &str, phase: &str| json!({ "threadId": "thread-s", "terminalId": "term-1", "data": data, "plainWrite": phase });
    let viewer = |name: &'static str, payload: Value| {
        let ctx = context(fixture.state.path(), fixture.workspace.path(), BOTH);
        async move {
            terminal::dispatch_for_viewer(&ctx, name, "terminal.write", &payload)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        success(viewer("a", part("echo spl", "start")).await),
        Value::Null
    );
    let waiting = tokio::spawn(viewer(
        "b",
        json!({ "threadId": "thread-s", "terminalId": "term-1", "data": "echo after=$((3+4))\n" }),
    ));
    assert_eq!(
        success(viewer("a", part("it=$((2", "continue")).await),
        Value::Null
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !waiting.is_finished(),
        "a plain write waits for the split write"
    );
    assert_eq!(
        success(viewer("a", part("+3))\n", "end")).await),
        Value::Null
    );
    assert_eq!(
        success(timeout(WAIT, waiting).await.unwrap().unwrap()),
        Value::Null
    );
    let output = wait_for_output(&mut updates, "after=7").await;
    let split = output.find("split=5").expect("the split write ran whole");
    assert!(split < output.find("after=7").unwrap(), "{output:?}");

    let stale = failure(viewer("a", part("x", "continue")).await);
    assert_eq!(stale["_tag"], "TerminalWriteError");
    assert_eq!(
        stale["cause"]["message"],
        "Split terminal write is no longer active"
    );
    assert_eq!(success(viewer("a", part("", "abort")).await), Value::Null);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn close_ends_the_shell_and_its_jobs() {
    let fixture = Fixture::new();
    let snapshot = fixture.open("thread-c").await;
    let shell = i32::try_from(snapshot["pid"].as_i64().unwrap()).unwrap();
    let (_, mut updates) = fixture.attach("thread-c", json!({})).await;
    fixture
        .write(
            "thread-c",
            "sleep 1000 & echo bg=$!; (trap '' HUP TERM; sleep 1001) & echo stubborn=$!; echo ready=$((1+1))\n",
        )
        .await;
    let output = wait_for_output(&mut updates, "ready=2").await;
    let background = printed_number(&output, "bg=");
    let stubborn = printed_number(&output, "stubborn=");
    assert!(alive(shell) && alive(background) && alive(stubborn));

    fixture
        .ok(
            "terminal.close",
            json!({ "threadId": "thread-c", "terminalId": "term-1" }),
        )
        .await;
    assert_ends(&[shell, background, stubborn]).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutting_down_the_service_ends_its_processes() {
    let fixture = Fixture::new();
    let snapshot = fixture.open("thread-d").await;
    let shell = i32::try_from(snapshot["pid"].as_i64().unwrap()).unwrap();
    let (_, mut updates) = fixture.attach("thread-d", json!({})).await;
    fixture
        .write("thread-d", "sleep 1002 & echo bg=$!; echo ready=$((2+2))\n")
        .await;
    let output = wait_for_output(&mut updates, "ready=4").await;
    let background = printed_number(&output, "bg=");
    assert!(alive(shell) && alive(background));

    assert!(terminal::shutdown(fixture.state.path()));
    assert_ends(&[shell, background]).await;
    // The stream ends once its service is gone.
    let ended = timeout(WAIT, async { while updates.recv().await.is_some() {} }).await;
    assert!(ended.is_ok());
}

#[tokio::test]
async fn history_survives_close_and_can_be_deleted() {
    let fixture = Fixture::new();
    fixture.open("thread-p").await;
    let (_, mut updates) = fixture.attach("thread-p", json!({})).await;
    fixture.write("thread-p", "echo kept=$((5*5))\n").await;
    wait_for_output(&mut updates, "kept=25").await;
    fixture
        .ok(
            "terminal.close",
            json!({ "threadId": "thread-p", "terminalId": "term-1" }),
        )
        .await;

    let log = fixture
        .state
        .path()
        .join("logs/terminals/terminal_dGhyZWFkLXA.log");
    assert!(std::fs::read_to_string(&log).unwrap().contains("kept=25"));
    let reopened = fixture.open("thread-p").await;
    assert!(reopened["history"].as_str().unwrap().contains("kept=25"));

    fixture
        .ok(
            "terminal.close",
            json!({ "threadId": "thread-p", "deleteHistory": true }),
        )
        .await;
    assert!(!log.exists());
    let fresh = fixture.open("thread-p").await;
    assert!(!fresh["history"].as_str().unwrap().contains("kept=25"));
}

#[tokio::test]
async fn provider_instances_are_reported_missing() {
    // This port has no provider registry, so every named instance is unknown.
    let fixture = Fixture::new();
    let provider = failure(
        fixture
            .call(
                "terminal.open",
                json!({ "threadId": "t", "terminalId": "term-1", "cwd": fixture.cwd(), "providerInstanceId": "codex" }),
            )
            .await,
    );
    assert_eq!(
        provider,
        json!({ "_tag": "TerminalProviderInstanceNotFoundError", "providerInstanceId": "codex" })
    );
}

#[test]
fn dispatch_futures_can_move_between_threads() {
    fn assert_send<T: Send>(_: &T) {}
    let ctx = context(Path::new("/nonexistent-state"), Path::new("/"), BOTH);
    let payload = json!({});
    let future = terminal::dispatch(&ctx, "terminal.write", &payload);
    assert_send(&future);
}

// Wire shapes. The same samples are decoded with the original Effect schemas
// (see tasks/RUST-SWARM-TERM.md); set T3_TERMINAL_FIXTURE_WRITE to regenerate.

fn normalize(value: &mut Value, cwd: &str) {
    match value {
        Value::Object(fields) => normalize_fields(fields, cwd),
        Value::Array(items) => items.iter_mut().for_each(|item| normalize(item, cwd)),
        _ => {}
    }
}

fn normalize_fields(fields: &mut Map<String, Value>, cwd: &str) {
    for (key, value) in fields.iter_mut() {
        match key.as_str() {
            "pid" | "terminalPid" if !value.is_null() => *value = json!(4242),
            "updatedAt" => *value = json!("2026-01-01T00:00:00.000Z"),
            "managerId" => *value = json!("manager"),
            "sequence" => *value = json!(1),
            "history" => *value = json!(""),
            "data" => *value = json!("output"),
            "cwd" | "worktreePath" if value.as_str().is_some_and(|path| path.starts_with(cwd)) => {
                *value = json!("/workspace");
            }
            _ => normalize(value, cwd),
        }
    }
}

fn first_of(events: &[Value], kind: &str) -> Value {
    events
        .iter()
        .find(|event| event["type"] == kind)
        .cloned()
        .unwrap_or_else(|| panic!("no {kind} event in {events:?}"))
}

#[tokio::test]
async fn responses_match_the_pinned_wire_fixture() {
    let fixture = Fixture::new();
    let cwd = fixture.cwd();
    let mut samples: Vec<Value> = Vec::new();
    let mut sample = |method: &str, kind: &str, mut value: Value| {
        normalize(&mut value, &cwd);
        samples.push(json!({ "method": method, "kind": kind, "value": value }));
    };
    let session = json!({ "threadId": "thread-w", "terminalId": "term-1" });

    let (metadata_initial, mut metadata) =
        stream(fixture.call("subscribeTerminalMetadata", json!({})).await);
    sample(
        "subscribeTerminalMetadata",
        "chunk",
        metadata_initial[0].clone(),
    );
    let opened = fixture
        .ok(
            "terminal.open",
            json!({ "threadId": "thread-w", "terminalId": "term-1", "cwd": cwd, "worktreePath": cwd }),
        )
        .await;
    sample("terminal.open", "success", opened);
    sample(
        "subscribeTerminalMetadata",
        "chunk",
        wait_for_event(&mut metadata, "upsert").await,
    );
    let (initial, mut updates) = fixture.attach("thread-w", json!({})).await;
    sample("terminal.attach", "chunk", initial[0].clone());
    let (observed, _observer) = stream(
        fixture
            .call(
                "terminal.observe",
                json!({ "threadId": "thread-w", "terminalId": "term-1", "supportsSnapshotSequenceState": true }),
            )
            .await,
    );
    sample("terminal.observe", "chunk", observed[0].clone());

    let resized = fixture
        .ok(
            "terminal.resize",
            json!({ "threadId": "thread-w", "terminalId": "term-1", "cols": 100, "rows": 40 }),
        )
        .await;
    sample("terminal.resize", "success", resized);
    fixture.write("thread-w", "echo wire=$((3*3))\n").await;
    sample("terminal.write", "success", Value::Null);
    let (mut events, _) = collect_until(&mut updates, |output, _| output.contains("wire=9")).await;
    let cleared = fixture.ok("terminal.clear", session.clone()).await;
    sample("terminal.clear", "success", cleared);
    events.push(wait_for_event(&mut updates, "cleared").await);
    fixture.write("thread-w", "exit 7\n").await;
    events.push(wait_for_event(&mut updates, "exited").await);
    let closed = fixture
        .ok("terminal.close", json!({ "threadId": "thread-w" }))
        .await;
    sample("terminal.close", "success", closed);
    events.push(wait_for_event(&mut updates, "closed").await);
    for kind in ["output", "activity", "cleared", "exited", "closed"] {
        sample("terminal.attach", "chunk", first_of(&events, kind));
    }
    sample(
        "subscribeTerminalMetadata",
        "chunk",
        wait_for_event(&mut metadata, "remove").await,
    );

    let lookup = failure(fixture.call("terminal.observe", session.clone()).await);
    sample("terminal.observe", "failure", lookup);
    let missing_cwd = format!("{cwd}/missing");
    let not_found = failure(
        fixture
            .call(
                "terminal.open",
                json!({ "threadId": "thread-w", "terminalId": "term-1", "cwd": missing_cwd }),
            )
            .await,
    );
    sample("terminal.open", "failure", not_found);
    let provider = failure(
        fixture
            .call(
                "terminal.attach",
                json!({ "threadId": "thread-w", "terminalId": "term-2", "cwd": cwd, "providerInstanceId": "codex" }),
            )
            .await,
    );
    sample("terminal.attach", "failure", provider);
    fixture.open("thread-w").await;
    let changed = failure(
        fixture
            .call(
                "terminal.write",
                json!({ "threadId": "thread-w", "terminalId": "term-1", "data": "x", "expectedPid": 1 }),
            )
            .await,
    );
    sample("terminal.write", "failure", changed);
    let stale = failure(
        fixture
            .call(
                "terminal.write",
                json!({ "threadId": "thread-w", "terminalId": "term-1", "data": "x", "plainWrite": "continue" }),
            )
            .await,
    );
    sample("terminal.write", "failure", stale);
    let read_only = context(
        fixture.state.path(),
        fixture.workspace.path(),
        &["terminal:read"],
    );
    let denied = failure(
        terminal::dispatch(
            &read_only,
            "terminal.close",
            &json!({ "threadId": "thread-w" }),
        )
        .await
        .unwrap(),
    );
    sample("terminal.close", "failure", denied);

    let actual = serde_json::to_string_pretty(&samples).unwrap() + "\n";
    if let Some(path) = std::env::var_os("T3_TERMINAL_FIXTURE_WRITE") {
        std::fs::write(path, &actual).unwrap();
        return;
    }
    let pinned: Value =
        serde_json::from_str(include_str!("../fixtures/terminal-wire.json")).unwrap();
    assert_eq!(Value::Array(samples), pinned);
}
