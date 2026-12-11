//! `orchestration.launchThread` end to end on the services lane: a thread and
//! its first message in one call, the run waiting in `preparing` until
//! `prepared-run.release`, replays, and the original's launch errors.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::sqlite_store;
use t3_native_server::services::orch_engine::store::Store;
use t3_native_server::services::{Dispatch, ServiceContext, route};

const SCOPES: [&str; 3] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
];
const PROJECT: &str = "5f8e2f0c-3d0e-4e56-8d31-0b6a5c2f7a10";
const WAIT: Duration = Duration::from_secs(10);
const ERRORS: &str = include_str!("../fixtures/launch-errors-capture.json");
const WIRE: &str = "fixtures/launch-thread-wire.json";

struct Fixture {
    _temp: tempfile::TempDir,
    ctx: ServiceContext,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        std::fs::create_dir_all(workspace.join("app")).unwrap();
        let fixture = Self {
            ctx: ServiceContext {
                state_dir: root.join("state"),
                workspace_root: workspace,
                granted_scopes: SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
            },
            _temp: temp,
        };
        fixture
            .ok(
                "projects.mutate",
                json!({
                    "type": "project.create", "commandId": "create-project", "projectId": PROJECT,
                    "title": "App", "workspaceRoot": fixture.app(),
                }),
            )
            .await;
        fixture
    }

    fn app(&self) -> String {
        self.ctx
            .workspace_root
            .join("app")
            .to_string_lossy()
            .into_owned()
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        route(&self.ctx, "viewer", tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} went unanswered"))
    }

    async fn ok(&self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn fail(&self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Failure(error) => error,
            _ => panic!("{tag} was expected to fail"),
        }
    }

    fn database(&self) -> t3_native_server::services::orchestration::db::Store {
        t3_native_server::services::orchestration::db::Store::open(&self.ctx.state_dir).unwrap()
    }

    /// Waits for the background release to move the run out of `preparing`.
    async fn until_released(
        &self,
        committed: &mut tokio::sync::broadcast::Receiver<
            std::sync::Arc<t3_native_server::services::orch_engine::event::StoredEvent>,
        >,
    ) {
        tokio::time::timeout(WAIT, async {
            loop {
                let stored = committed
                    .recv()
                    .await
                    .expect("the commit stream stays open");
                if stored.event.kind.as_str() == "run.updated"
                    && stored.event.payload["status"] == "starting"
                {
                    return;
                }
            }
        })
        .await
        .expect("the run is released within the wait");
    }
}

fn launch(command_id: &str, thread_id: &str) -> Value {
    json!({
        "commandId": command_id,
        "threadId": thread_id,
        "projectId": PROJECT,
        "title": "First look",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5.1-codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "workspaceStrategy": {"type": "root"},
        "initialMessage": {
            "messageId": format!("message:{thread_id}:first"),
            "text": "first",
            "attachments": [],
        },
    })
}

fn events(
    database: &t3_native_server::services::orchestration::db::Store,
    thread: &str,
) -> Vec<(String, Value)> {
    let mut statement = database
        .connection()
        .prepare(
            "SELECT event_type, payload_json FROM orchestration_events
             WHERE stream_id = ?1 AND aggregate_kind = 'thread' ORDER BY sequence",
        )
        .unwrap();
    statement
        .query_map([thread], |row| {
            Ok((
                row.get::<_, String>(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?).unwrap(),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Timestamps are the one thing a launch takes from the clock.
fn normalized(value: &Value) -> Value {
    match value {
        Value::String(text)
            if text.len() == 24 && text.ends_with('Z') && text.as_bytes()[10] == b'T' =>
        {
            json!("2026-01-01T00:00:00.000Z")
        }
        Value::Array(items) => Value::Array(items.iter().map(normalized).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), normalized(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[tokio::test]
async fn a_launch_creates_the_thread_and_holds_its_first_run_in_preparing() {
    let fixture = Fixture::new().await;
    let committed = sqlite_store::shared(&fixture.ctx.state_dir)
        .unwrap()
        .subscribe_committed();
    let mut committed = committed;

    let reply = fixture
        .ok(
            "orchestration.launchThread",
            launch("launch-1", "thread:release"),
        )
        .await;
    assert_eq!(reply["threadId"], "thread:release");
    assert_eq!(reply["resumed"], false);
    assert!(reply["sequence"].as_u64().unwrap() > 0);

    let projection = &reply["projection"];
    assert_eq!(projection["thread"]["projectId"], PROJECT);
    assert_eq!(projection["thread"]["title"], "First look");
    assert_eq!(projection["thread"]["createdBy"], "user");
    assert_eq!(projection["thread"]["creationSource"], "web");
    assert_eq!(projection["thread"]["branch"], Value::Null);
    assert_eq!(projection["thread"]["worktreePath"], Value::Null);
    assert_eq!(projection["messages"][0]["text"], "first");

    // The run the original's `defer_start` leaves, pinned against the preparing
    // run `tools/capture-orch-prepared.mjs` captured from the original
    // orchestrator (a worktree launch there, a root launch here).
    let captured: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-prepared-capture.json")).unwrap();
    let before = &captured
        .iter()
        .find(|case| case["command"]["threadId"] == "thread:release")
        .expect("the release case")["before"];
    let comparable = |value: &Value| {
        let mut value = normalized(value);
        for record in value.as_array_mut().into_iter().flatten() {
            let Some(record) = record.as_object_mut() else {
                continue;
            };
            record.remove("workspacePreparation");
            record.remove("ordinal");
        }
        value
    };
    assert_eq!(comparable(&projection["runs"]), comparable(&before["runs"]));
    assert_eq!(
        comparable(&projection["nodes"]),
        comparable(&before["nodes"])
    );
    assert_eq!(
        comparable(&projection["messages"]),
        comparable(&before["messages"])
    );
    assert_eq!(
        comparable(&projection["turnItems"]),
        comparable(&before["turnItems"])
    );
    assert_eq!(
        projection["turnItems"][1]["ordinal"].as_u64().unwrap(),
        projection["turnItems"][0]["ordinal"].as_u64().unwrap() + 1
    );
    assert_eq!(
        projection["runs"][0]["workspacePreparation"],
        json!({"type": "root"})
    );

    fixture.until_released(&mut committed).await;
    let database = fixture.database();
    let kinds: Vec<String> = events(&database, "thread:release")
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(kinds.first().map(String::as_str), Some("thread.created"));
    assert!(kinds.iter().any(|kind| kind == "run.created"));
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| *kind == "checkpoint-scope.created")
            .count(),
        1,
        "the scope opens at the release, not at the launch"
    );
    let effects: i64 = database
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE thread_id = 'thread:release'
             AND effect_type = 'provider-turn.start'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(effects, 1, "one provider turn is requested, by the release");

    let read = fixture
        .ok(
            "orchestration.getThreadProjection",
            json!({"threadId": "thread:release"}),
        )
        .await;
    assert_eq!(read["runs"][0]["status"], "starting");
    assert_eq!(read["nodes"][0]["checkpointScopeId"].is_string(), true);
    assert_eq!(read["turnItems"][1]["status"], "completed");
    assert_eq!(read["turnItems"][1]["title"], "Workspace ready");
}

#[tokio::test]
async fn a_retried_launch_answers_the_same_thread_without_writing_again() {
    let fixture = Fixture::new().await;
    let mut committed = sqlite_store::shared(&fixture.ctx.state_dir)
        .unwrap()
        .subscribe_committed();
    let mut request = launch("launch-1", "thread:retry");
    request.as_object_mut().unwrap().remove("threadId");
    request["initialMessage"]["messageId"] = json!("message:retry:first");

    let first = fixture
        .ok("orchestration.launchThread", request.clone())
        .await;
    let thread = first["threadId"].as_str().unwrap().to_owned();
    assert!(thread.starts_with(&format!("thread:project:{PROJECT}:")));
    fixture.until_released(&mut committed).await;
    let written = events(&fixture.database(), &thread).len();

    let again = fixture.ok("orchestration.launchThread", request).await;
    assert_eq!(again["threadId"], thread.as_str());
    assert_eq!(again["resumed"], true);
    assert_eq!(again["sequence"], first["sequence"]);
    assert_eq!(again["projection"]["runs"].as_array().unwrap().len(), 1);
    assert_eq!(events(&fixture.database(), &thread).len(), written);
}

#[tokio::test]
async fn a_launch_without_a_message_makes_only_the_thread() {
    let fixture = Fixture::new().await;
    let mut request = launch("launch-1", "thread:empty");
    request.as_object_mut().unwrap().remove("initialMessage");

    let reply = fixture
        .ok("orchestration.launchThread", request.clone())
        .await;
    assert_eq!(reply["resumed"], false);
    assert!(reply.get("sequence").is_none());
    assert_eq!(reply["projection"]["runs"], json!([]));

    let again = fixture.ok("orchestration.launchThread", request).await;
    assert_eq!(again["resumed"], true);
}

#[tokio::test]
async fn a_launch_reuses_an_empty_thread_and_refuses_a_used_one() {
    let fixture = Fixture::new().await;
    let mut empty = launch("launch-1", "thread:draft");
    empty.as_object_mut().unwrap().remove("initialMessage");
    fixture.ok("orchestration.launchThread", empty).await;

    let mut reuse = launch("launch-2", "thread:draft");
    reuse["reuseExistingThread"] = json!(true);
    let reply = fixture.ok("orchestration.launchThread", reuse).await;
    assert_eq!(reply["threadId"], "thread:draft");
    assert_eq!(reply["projection"]["runs"][0]["status"], "preparing");

    let mut used = launch("launch-3", "thread:draft");
    used["reuseExistingThread"] = json!(true);
    let refused = fixture.fail("orchestration.launchThread", used).await;
    assert_eq!(refused["_tag"], "OrchestrationV2ThreadLaunchError");
    assert_eq!(
        refused["cause"]["message"],
        "Thread launch launch-3 failed during update-thread."
    );
    assert_eq!(
        refused["cause"]["cause"],
        "Only an empty active thread in the target project can change workspace during launch."
    );

    let mut without_thread = launch("launch-4", "thread:draft");
    without_thread.as_object_mut().unwrap().remove("threadId");
    without_thread["reuseExistingThread"] = json!(true);
    let missing = fixture
        .fail("orchestration.launchThread", without_thread)
        .await;
    assert_eq!(
        missing["cause"]["cause"],
        "Reusing an existing thread requires a thread id."
    );
}

fn the_capture(label: &str) -> Value {
    let captured: Vec<Value> = serde_json::from_str(ERRORS).unwrap();
    captured
        .into_iter()
        .find(|case| case["label"] == label)
        .unwrap_or_else(|| panic!("no capture named {label}"))["wire"]
        .clone()
}

/// The original's own encoding, with the capture's ids put in place of ours.
fn as_captured(mut error: Value) -> Value {
    error["commandId"] = json!("command:launch");
    error["projectId"] = json!("project:launch");
    error
}

#[tokio::test]
async fn launch_errors_are_the_ones_the_original_encodes() {
    let fixture = Fixture::new().await;

    let mut gone = launch("launch-1", "thread:gone");
    gone["projectId"] = json!("project:launch");
    let error = fixture.fail("orchestration.launchThread", gone).await;
    let mut expected = the_capture("the project is gone");
    expected["commandId"] = json!("launch-1");
    expected["cause"]["message"] = json!("Thread launch launch-1 failed during resolve-project.");
    assert_eq!(error, expected);

    fixture
        .ok(
            "orchestration.launchThread",
            launch("launch-2", "thread:taken"),
        )
        .await;
    let error = fixture
        .fail(
            "orchestration.launchThread",
            launch("launch-3", "thread:taken"),
        )
        .await;
    let mut expected = the_capture("the requested thread id belongs to another thread");
    expected["commandId"] = json!("launch-3");
    expected["projectId"] = json!(PROJECT);
    expected["cause"]["message"] = json!("Thread launch launch-3 failed during create-thread.");
    expected["cause"]["cause"]["message"] =
        json!("Thread thread:taken already exists. Use a new thread id.");
    assert_eq!(error, expected);
    assert_eq!(as_captured(error.clone())["threadIdTaken"], true);

    std::fs::write(
        fixture.ctx.state_dir.join("settings.json"),
        json!({"projectSettingsOverrides": {
            PROJECT: {"providerInstances": {"codex": {"enabled": false}}}
        }})
        .to_string(),
    )
    .unwrap();
    let error = fixture
        .fail(
            "orchestration.launchThread",
            launch("launch-4", "thread:off"),
        )
        .await;
    let mut expected = the_capture("the provider instance is disabled for the project");
    expected["commandId"] = json!("launch-4");
    expected["projectId"] = json!(PROJECT);
    let message = format!("Provider instance \"codex\" is disabled for project {PROJECT}.");
    expected["message"] = json!(message);
    expected["cause"]["message"] = json!(message);
    assert_eq!(error, expected);
}

#[tokio::test]
async fn a_worktree_launch_needs_a_repository_and_one_cannot_be_provisioned_here() {
    let fixture = Fixture::new().await;
    let mut request = launch("launch-1", "thread:plain");
    request["workspaceStrategy"] = json!({"type": "worktree", "baseRef": "main"});
    // The project folder is not a repository, so the request runs in the folder.
    let reply = fixture.ok("orchestration.launchThread", request).await;
    assert_eq!(
        reply["projection"]["runs"][0]["workspacePreparation"],
        json!({"type": "root"})
    );

    let init = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(fixture.app())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !init {
        return;
    }
    let mut request = launch("launch-2", "thread:repository");
    request["workspaceStrategy"] = json!({"type": "worktree", "baseRef": "main"});
    let refused = fixture.fail("orchestration.launchThread", request).await;
    assert_eq!(refused["_tag"], "OrchestrationV2ThreadLaunchError");
    assert_eq!(
        refused["cause"]["message"],
        "Thread launch launch-2 failed during provision-worktree."
    );
    let thread = fixture
        .call(
            "orchestration.getThreadProjection",
            json!({"threadId": "thread:repository"}),
        )
        .await;
    assert!(
        matches!(thread, Dispatch::Failure(_)),
        "nothing was created"
    );

    // A root launch records the checked-out branch, as the composer does.
    let status = std::process::Command::new("git")
        .args(["symbolic-ref", "HEAD", "refs/heads/trunk"])
        .current_dir(fixture.app())
        .status()
        .unwrap();
    assert!(status.success());
    let reply = fixture
        .ok(
            "orchestration.launchThread",
            launch("launch-3", "thread:branch"),
        )
        .await;
    assert_eq!(reply["projection"]["thread"]["branch"], "trunk");
}

#[tokio::test]
async fn a_launch_needs_the_operate_scope_and_a_decodable_payload() {
    let fixture = Fixture::new().await;
    let reader = ServiceContext {
        granted_scopes: vec!["orchestration:read".to_owned()],
        ..ServiceContext {
            state_dir: fixture.ctx.state_dir.clone(),
            workspace_root: fixture.ctx.workspace_root.clone(),
            granted_scopes: Vec::new(),
        }
    };
    match route(
        &reader,
        "viewer",
        "orchestration.launchThread",
        &launch("launch-1", "thread:scope"),
    )
    .await
    {
        Some(Dispatch::Failure(error)) => {
            assert_eq!(error["_tag"], "EnvironmentAuthorizationError")
        }
        _ => panic!("a reader launched a thread"),
    }

    let mut bad = launch("launch-1", "thread:bad");
    bad["runtimeMode"] = json!("reckless");
    let error = fixture.fail("orchestration.launchThread", bad).await;
    assert_eq!(error["_tag"], "RpcInvalidPayload");
    let mut bad = launch("launch-1", "thread:bad");
    bad["title"] = json!("   ");
    assert_eq!(
        fixture.fail("orchestration.launchThread", bad).await["_tag"],
        "RpcInvalidPayload"
    );
}

/// Writes the wire fixture `tools/verify-launch.mjs` checks with the original
/// codecs when `T3_WRITE_LAUNCH_FIXTURE` is set, and otherwise holds the reply to it.
#[tokio::test]
async fn the_launch_reply_matches_its_pinned_wire_fixture() {
    let fixture = Fixture::new().await;
    let request = launch("launch-1", "thread:wire");
    let reply = fixture
        .ok("orchestration.launchThread", request.clone())
        .await;
    let wire = json!({"request": request, "reply": normalized(&reply)});
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(WIRE);
    if std::env::var_os("T3_WRITE_LAUNCH_FIXTURE").is_some() {
        let text = serde_json::to_string_pretty(&wire).unwrap();
        std::fs::write(&path, format!("{text}\n")).unwrap();
    }
    let pinned: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(pinned["request"], wire["request"]);
    for record in ["runs", "nodes", "messages", "turnItems", "checkpointScopes"] {
        assert_eq!(
            pinned["reply"]["projection"][record], wire["reply"]["projection"][record],
            "{record}"
        );
    }
    assert_eq!(pinned["reply"]["threadId"], wire["reply"]["threadId"]);
}

#[tokio::test]
async fn concurrent_worktree_retries_provision_one_checkout() {
    let mut fixture = Fixture::new().await;
    let cwd = fixture.app();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&cwd)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
    let mut request = launch("create-linked", "thread:linked");
    request.as_object_mut().unwrap().remove("threadId");
    request["workspaceStrategy"] = json!({"type":"worktree","baseRef":"main"});
    fixture
        .fail("orchestration.launchThread", request.clone())
        .await;
    assert_eq!(git(&["worktree", "list"]).lines().count(), 1);
    fixture
        .ctx
        .granted_scopes
        .push("source-control:write".into());
    let (left, right) = tokio::join!(
        fixture.ok("orchestration.launchThread", request.clone()),
        fixture.ok("orchestration.launchThread", request.clone())
    );
    assert_eq!(left["threadId"], right["threadId"]);
    let path = &left["projection"]["thread"]["worktreePath"];
    assert!(Path::new(path.as_str().unwrap()).join(".git").is_file());
    assert_eq!(*path, right["projection"]["thread"]["worktreePath"]);
    assert_ne!(left["resumed"], right["resumed"]);
    assert_eq!(git(&["worktree", "list"]).lines().count(), 2);
}
