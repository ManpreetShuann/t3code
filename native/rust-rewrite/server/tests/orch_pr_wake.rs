//! The wake a pull request watch read sends, against what the original
//! orchestrator emits, captured by `tools/capture-orch-pr-wake.mjs`.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decider::{DecideInput, ProjectRow, RuntimePolicy},
    errors::Rejection,
    ids::{IdAllocator, Timestamp},
    state::ThreadState,
};
use t3_native_server::services::provider_instances::{self, Host};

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
    if kind == "thread.metadata-updated"
        && payload.get("lastVisitedAt").is_some_and(|v| !v.is_null())
    {
        // One clock reading here against two in the capture's two writes.
        payload.insert("lastVisitedAt".into(), json!("<now>"));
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

/// The capture ran on the real clock, so each write read it a few
/// milliseconds apart; any instant after the clock reading before the
/// dispatch is the dispatch's own.
fn unclock(value: Value, before: &str) -> Value {
    match value {
        Value::String(text)
            if text.len() == 24
                && text.starts_with("20")
                && text.ends_with('Z')
                && text.as_str() > before =>
        {
            Value::String("<now>".into())
        }
        // The capture's runtime ran in a scratch directory, not the project root.
        Value::String(text) if text.starts_with("/tmp/t3-orchestrator-v2-capture-") => {
            Value::String("/work/demo".into())
        }
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, unclock(value, before)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| unclock(item, before))
                .collect(),
        ),
        other => other,
    }
}

fn policy(case: &Value) -> RuntimePolicy {
    let host = Host {
        home: "/home/capture".into(),
        cwd: "/".into(),
        env: Default::default(),
    };
    let projects: Vec<ProjectRow> = case["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|project| ProjectRow {
            id: project["id"].as_str().unwrap().to_owned(),
            workspace_root: project["workspaceRoot"].as_str().unwrap().to_owned(),
            archived: project["archived"] == true,
        })
        .collect();
    RuntimePolicy {
        provider_instances: provider_instances::from_settings_text("{}", &host),
        project_workspace_root: projects
            .first()
            .map(|project| project.workspace_root.clone()),
        projects,
        thread_sequence: case["sequence"].as_u64(),
        ..RuntimePolicy::default()
    }
}

#[test]
fn a_watch_reads_wake_matches_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-pr-wake-capture.json")).unwrap();
    assert_eq!(cases.len(), 7);
    for case in &cases {
        let label = case["label"].as_str().unwrap();
        let command = ServerCommand::decode_internal(&case["command"]).unwrap();
        let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
        let now = case["events"][0]["occurredAt"].as_str().unwrap();
        let at = case["at"].as_str().unwrap();
        let plan = orch_engine::dispatch::decide(DecideInput {
            state: &projected(&case["before"]),
            command: &command,
            now: Timestamp::new(now),
            ids: &mut ids,
            policy: &policy(case),
        })
        .expect("the thread slice claims the command")
        .unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
        let expected: Vec<Value> = case["events"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(|event| unclock(comparable(event), at))
            .collect();
        let planned: Vec<Value> = plan
            .events
            .iter()
            .map(|event| unclock(comparable(event.to_wire()), at))
            .collect();
        assert_eq!(planned.len(), expected.len(), "{label}");
        for (planned, expected) in planned.iter().zip(&expected) {
            assert_eq!(planned, expected, "{label}");
        }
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
}

#[test]
fn a_wake_beside_work_the_drain_would_start_first_is_left_unported() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-pr-wake-capture.json")).unwrap();
    let case = &cases[0];
    let mut state = projected(&case["before"]);
    state.runs.push(json!({
        "id": "run-queued", "status": "queued", "ordinal": 1, "userMessageId": "message-q",
        "rootNodeId": "root-q", "activeAttemptId": "attempt-q", "providerInstanceId": "codex",
    }));
    let command = ServerCommand::decode_internal(&case["command"]).unwrap();
    let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
    let decided = orch_engine::dispatch::decide(DecideInput {
        state: &state,
        command: &command,
        now: Timestamp::new(case["events"][0]["occurredAt"].as_str().unwrap()),
        ids: &mut ids,
        policy: &policy(case),
    })
    .unwrap();
    assert!(matches!(decided, Err(Rejection::Unsupported { .. })));
}
