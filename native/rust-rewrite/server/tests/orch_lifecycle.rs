//! Message and turn lifecycle plans against what the original orchestrator
//! emits, captured by `tools/capture-orch-lifecycle.mjs`, then the cases the
//! capture cannot reach without a provider runtime.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decider::{DecideInput, ProjectRow, RuntimePolicy},
    errors::{CeilingRefusal, Rejection, RuntimeMode},
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};
use t3_native_server::services::provider_instances::{self, Host};

const WORKSPACE: &str = "/capture-workspace";

fn projected(before: &Value) -> ThreadState {
    let list = |key: &str| before[key].as_array().cloned().unwrap_or_default();
    ThreadState {
        thread: Some(before["thread"].clone()),
        runs: list("runs"),
        attempts: list("attempts"),
        nodes: list("nodes"),
        subagents: list("subagents"),
        provider_sessions: list("providerSessions"),
        provider_threads: list("providerThreads"),
        provider_turns: list("providerTurns"),
        runtime_requests: list("runtimeRequests"),
        messages: list("messages"),
        plans: list("plans"),
        turn_items: list("turnItems"),
        checkpoint_scopes: list("checkpointScopes"),
        checkpoints: list("checkpoints"),
        context_handoffs: list("contextHandoffs"),
        context_transfers: list("contextTransfers"),
        ..ThreadState::default()
    }
}

/// The capture writes a long run of one character as `{"$repeat", "count"}`.
fn expand(value: Value) -> Value {
    match value {
        Value::Object(map) if map.contains_key("$repeat") => {
            let text = map["$repeat"].as_str().unwrap();
            Value::String(text.repeat(map["count"].as_u64().unwrap() as usize))
        }
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, expand(v))).collect()),
        Value::Array(items) => Value::Array(items.into_iter().map(expand).collect()),
        other => other,
    }
}

/// What the comparison ignores: random event ids, the turn-item ordinal the
/// store renumbers on commit, and the provider-thread defaults the original's
/// event decode fills in.
fn comparable(mut event: Value) -> Value {
    let object = event.as_object_mut().unwrap();
    object.remove("id");
    let kind = object["type"].as_str().unwrap().to_owned();
    let payload = object.get_mut("payload").unwrap().as_object_mut().unwrap();
    if kind == "turn-item.updated" {
        payload.remove("ordinal");
    }
    if kind == "provider-thread.updated" {
        for (key, default) in [
            ("pendingBackgroundTasks", json!([])),
            ("contextUsage", Value::Null),
            ("nativeMetadata", Value::Null),
            ("goal", Value::Null),
        ] {
            if payload.get(key) == Some(&default) {
                payload.remove(key);
            }
        }
    }
    event
}

fn policy() -> RuntimePolicy {
    let host = Host {
        home: "/home/capture".into(),
        cwd: "/".into(),
        env: Default::default(),
    };
    RuntimePolicy {
        provider_instances: provider_instances::from_settings_text("{}", &host),
        project_workspace_root: Some(WORKSPACE.to_owned()),
        ..RuntimePolicy::default()
    }
}

fn decide(state: &ThreadState, command: &Value, now: &str, policy: &RuntimePolicy) -> Decided {
    let command = ServerCommand::decode_internal(command).unwrap();
    let mut ids = IdAllocator::seeded((1..=60).map(|n| format!("event-{n}")));
    orch_engine::dispatch::decide(DecideInput {
        state,
        command: &command,
        now: Timestamp::new(now),
        ids: &mut ids,
        policy,
    })
    .expect("the command is decided")
}

fn case<'a>(cases: &'a [Value], label: &str) -> &'a Value {
    cases
        .iter()
        .find(|case| case["label"] == label)
        .unwrap_or_else(|| panic!("no capture for {label}"))
}

fn check_against_capture(case: &Value, decided: Decided) {
    let label = case["label"].as_str().unwrap();
    if case["accepted"] == false {
        let rejection = decided.expect_err(label);
        let error = &case["error"];
        assert_eq!(rejection.tag(), error["tag"], "{label}");
        assert_eq!(rejection.message(), error["message"], "{label}");
        assert_eq!(
            rejection
                .user_facing_detail()
                .map(Value::String)
                .unwrap_or(Value::Null),
            error["detail"],
            "{label}"
        );
        return;
    }
    let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
    let expected: Vec<Value> = case["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stored| comparable(stored["event"].clone()))
        .collect();
    let planned: Vec<Value> = plan
        .events
        .iter()
        .map(|event| comparable(event.to_wire()))
        .collect();
    assert_eq!(planned, expected, "{label}");
    let effects: Vec<Value> = plan
        .effects
        .iter()
        .map(|effect| json!({"id": effect.id.as_str(), "request": effect.request.to_wire()}))
        .collect();
    assert_eq!(
        effects,
        case["effects"].as_array().unwrap().clone(),
        "{label}"
    );
}

fn capture() -> Vec<Value> {
    serde_json::from_str::<Vec<Value>>(include_str!("../fixtures/orch-lifecycle-capture.json"))
        .unwrap()
        .into_iter()
        .map(expand)
        .collect()
}

fn state_of(case: &Value) -> ThreadState {
    if case["before"].is_null() {
        ThreadState::default()
    } else {
        projected(&case["before"])
    }
}

mod first_message {
    use super::*;

    const FIRST_MESSAGE_CASES: &[&str] = &[
        "a thread created with a first message starts its first run",
        "a first message with a title seed names the thread and generates a title",
        "a first message carries its attachments and context",
        "an agent's first message from a scheduled task keeps its sender",
        "a first message over the input limit is refused with the thread",
        "a first message for a thread that exists is refused",
        "a thread created without a first message is only created",
    ];

    #[test]
    fn creates_match_the_original_capture() {
        let cases = capture();
        for label in FIRST_MESSAGE_CASES {
            let case = case(&cases, label);
            let decided = decide(
                &state_of(case),
                &case["command"],
                case["now"].as_str().unwrap(),
                &policy(),
            );
            check_against_capture(case, decided);
        }
    }

    fn create_with(initial: Value, extra: Value) -> Value {
        let mut command = json!({
            "type": "thread.create", "commandId": "create-1", "threadId": "thread-1",
            "projectId": "project-1", "title": "New thread",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5.1-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
            "branch": null, "worktreePath": null,
            "createdBy": "user", "creationSource": "web",
            "initialMessage": initial,
        });
        for (key, value) in extra.as_object().unwrap() {
            command[key] = value.clone();
        }
        command
    }

    fn first() -> Value {
        json!({"messageId": "message-1", "text": "hello", "attachments": []})
    }

    #[test]
    fn the_project_root_comes_from_the_project_rows_when_the_policy_has_none() {
        let now = "2026-12-01T10:00:01.000Z";
        let command = create_with(first(), json!({}));
        let bare = RuntimePolicy {
            project_workspace_root: None,
            ..policy()
        };
        let refused = decide(&ThreadState::default(), &command, now, &bare).unwrap_err();
        assert_eq!(refused.user_facing_detail().unwrap(), "Project not found.");

        let with_rows = RuntimePolicy {
            projects: vec![ProjectRow {
                id: "project-1".into(),
                workspace_root: WORKSPACE.into(),
                archived: false,
            }],
            ..bare
        };
        let plan = decide(&ThreadState::default(), &command, now, &with_rows).unwrap();
        let scope = plan
            .events
            .iter()
            .find(|event| event.kind.as_str() == "checkpoint-scope.created")
            .expect("the first run has a checkpoint scope");
        assert_eq!(scope.payload["cwd"], WORKSPACE);
    }

    #[test]
    fn the_first_message_rides_on_the_creates_id_and_provenance() {
        let command = create_with(
            first(),
            json!({"createdBy": "agent", "creationSource": "server"}),
        );
        let plan = decide(
            &ThreadState::default(),
            &command,
            "2026-12-01T10:00:01.000Z",
            &policy(),
        )
        .unwrap();
        let kinds: Vec<_> = plan
            .events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(kinds[0], "thread.created");
        assert_eq!(*kinds.last().unwrap(), "turn-item.updated");
        let message = plan
            .events
            .iter()
            .find(|event| event.kind.as_str() == "message.updated")
            .unwrap();
        assert_eq!(message.payload["createdBy"], "agent");
        assert_eq!(message.payload["creationSource"], "server");
        assert_eq!(
            plan.effects[0].id.as_str(),
            format!(
                "effect:create-1:provider-turn.start:{}",
                plan.events
                    .iter()
                    .find(|event| event.kind.as_str() == "run.created")
                    .unwrap()
                    .payload["id"]
                    .as_str()
                    .unwrap()
            )
        );
    }

    #[test]
    fn seams_the_message_path_lacks_are_not_available_yet() {
        let now = "2026-12-01T10:00:01.000Z";
        for initial in [
            json!({"messageId": "m", "text": "hi", "attachments": [],
                   "workspaceStrategy": {"type": "root"}}),
            json!({"messageId": "m", "text": "hi", "attachments": [],
                   "outputSchema": {"type": "object"}}),
        ] {
            let decided = decide(
                &ThreadState::default(),
                &create_with(initial.clone(), json!({})),
                now,
                &policy(),
            );
            assert!(
                matches!(decided, Err(Rejection::Unsupported { .. })),
                "{initial}"
            );
        }
    }

    #[test]
    fn the_runtime_mode_ceiling_refuses_a_thread_created_above_it() {
        let ceiling = RuntimePolicy {
            max_runtime_mode: Some(RuntimeMode::Auto),
            organization: "Acme".into(),
            ..policy()
        };
        for command in [create_with(first(), json!({})), {
            let mut bare = create_with(first(), json!({}));
            bare.as_object_mut().unwrap().remove("initialMessage");
            bare
        }] {
            let refused = decide(
                &ThreadState::default(),
                &command,
                "2026-12-01T10:00:01.000Z",
                &ceiling,
            )
            .unwrap_err();
            assert!(matches!(
                refused,
                Rejection::RuntimeModeAboveCeiling {
                    refused: CeilingRefusal::Mode,
                    ..
                }
            ));
        }
    }

    #[test]
    fn a_dispatch_mode_limit_does_not_apply_to_a_thread_that_does_not_exist_yet() {
        let limited = RuntimePolicy {
            dispatch_mode_limit: Some(RuntimeMode::ApprovalRequired),
            ..policy()
        };
        let plan = decide(
            &ThreadState::default(),
            &create_with(first(), json!({})),
            "2026-12-01T10:00:01.000Z",
            &limited,
        )
        .unwrap();
        assert!(
            plan.events
                .iter()
                .any(|event| event.kind.as_str() == "run.created")
        );
    }
}

mod through_sqlite {
    use super::*;
    use t3_native_server::services::orch_engine::{DISPATCH_COMMAND, sqlite_store};
    use t3_native_server::services::orchestration::db::Store;
    use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

    pub const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
    pub const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
    pub const ROOT: &str = "/work/engine";

    pub fn context(state_dir: &std::path::Path) -> ServiceContext {
        Lane {
            state_dir: state_dir.to_owned(),
            workspace_root: std::env::temp_dir(),
        }
        .context(&["orchestration:operate", "orchestration:read"])
    }

    pub async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
        match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
            Some(Dispatch::Success(value)) => Ok(value),
            Some(Dispatch::Failure(error)) => Err(error),
            _ => panic!("dispatchCommand went unanswered"),
        }
    }

    pub async fn projection(ctx: &ServiceContext, thread: &str) -> Value {
        match services::route(
            ctx,
            "viewer",
            "orchestration.getThreadProjection",
            &json!({"threadId": thread}),
        )
        .await
        {
            Some(Dispatch::Success(value)) => value,
            _ => panic!("projection read failed"),
        }
    }

    pub fn add_project(dir: &std::path::Path) {
        Store::open(dir)
            .unwrap()
            .connection()
            .execute(
                "INSERT INTO projection_projects
                     (project_id, title, workspace_root, scripts_json, created_at, updated_at)
                 VALUES (?1, 'Engine', ?2, '[]', '2026-12-01T00:00:00.000Z',
                         '2026-12-01T00:00:00.000Z')",
                [PROJECT, ROOT],
            )
            .unwrap();
    }

    pub fn create(command_id: &str, thread: &str, extra: Value) -> Value {
        let mut command = json!({
            "type": "thread.create", "commandId": command_id, "threadId": thread,
            "projectId": PROJECT, "title": "Port the engine",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
            "branch": null, "worktreePath": null,
            "createdBy": "agent", "creationSource": "web",
        });
        for (key, value) in extra.as_object().unwrap() {
            command[key] = value.clone();
        }
        command
    }

    pub fn effect_ids(dir: &std::path::Path) -> Vec<String> {
        let store = Store::open(dir).unwrap();
        let mut statement = store
            .connection()
            .prepare("SELECT effect_id FROM orchestration_v2_effect_outbox ORDER BY rowid")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    pub fn server_policy(dir: &std::path::Path) -> RuntimePolicy {
        RuntimePolicy {
            provider_instances: t3_native_server::services::provider_instances::load(dir),
            projects: vec![ProjectRow {
                id: PROJECT.into(),
                workspace_root: ROOT.into(),
                archived: false,
            }],
            ..RuntimePolicy::default()
        }
    }

    pub async fn projection_missing(ctx: &ServiceContext, thread: &str) -> bool {
        matches!(
            services::route(
                ctx,
                "viewer",
                "orchestration.getThreadProjection",
                &json!({"threadId": thread}),
            )
            .await,
            Some(Dispatch::Failure(_))
        )
    }

    #[tokio::test]
    async fn a_clients_first_message_is_dropped_and_its_provenance_stamped() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        add_project(dir.path());
        dispatch(
            &ctx,
            &create(
                "cmd-create",
                THREAD,
                json!({
                    "initialMessage": {"messageId": "m-1", "text": "hello", "attachments": []},
                    "linkOrigin": {"kind": "forged"},
                }),
            ),
        )
        .await
        .unwrap();
        let read = projection(&ctx, THREAD).await;
        assert_eq!(read["thread"]["createdBy"], "user");
        assert!(read["thread"].get("linkOrigin").is_none());
        assert_eq!(read["runs"].as_array().unwrap().len(), 0);
        assert!(effect_ids(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_servers_first_message_commits_with_its_thread_and_run() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        add_project(dir.path());
        let store = sqlite_store::shared(dir.path()).unwrap();
        let command = ServerCommand::decode_internal(&create(
            "cmd-first",
            THREAD,
            json!({"initialMessage": {"messageId": "m-1", "text": "hello", "attachments": []}}),
        ))
        .unwrap();
        let policy = server_policy(dir.path());
        let first = orch_engine::execute(store.as_ref(), &command, &policy)
            .await
            .unwrap();
        let again = orch_engine::execute(store.as_ref(), &command, &policy)
            .await
            .unwrap();
        assert_eq!(again.sequence, first.sequence);
        assert!(again.replayed);

        let read = projection(&ctx, THREAD).await;
        let run_id = format!("run:thread:{THREAD}:ordinal:1");
        let runs = read["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["id"], run_id.as_str());
        assert_eq!(runs[0]["status"], "starting");
        assert_eq!(read["thread"]["createdBy"], "agent");
        assert_eq!(read["messages"][0]["id"], "m-1");
        assert!(!read["thread"]["lastVisitedAt"].is_null());
        assert_eq!(
            effect_ids(dir.path()),
            [format!("effect:cmd-first:provider-turn.start:{run_id}")]
        );

        // A message too long for the provider refuses the whole create.
        let other = "9a1c2d3e-0000-4000-8000-000000000001";
        let long = ServerCommand::decode_internal(&create(
            "cmd-long",
            other,
            json!({"initialMessage": {
                "messageId": "m-2", "text": "x".repeat(120_001), "attachments": [],
            }}),
        ))
        .unwrap();
        let refused = orch_engine::execute(store.as_ref(), &long, &policy)
            .await
            .unwrap_err();
        assert_eq!(refused.tag(), "OrchestratorCommandRejectedError");
        assert!(
            projection_missing(&ctx, other).await,
            "the refused thread was not committed"
        );
    }
}
