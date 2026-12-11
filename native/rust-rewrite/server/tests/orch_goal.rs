//! `/goal` messages against what the original orchestrator emits, captured by
//! `tools/capture-orch-goal.mjs`, then the shapes this server leaves unported.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decider::{DecideInput, RuntimePolicy},
    errors::Rejection,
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

/// What the comparison ignores: random event ids, the turn-item ordinal the
/// store renumbers on commit, and the provider-thread defaults the original's
/// event decode fills in.
fn comparable(event: Value) -> Value {
    unseeded(comparable_event(event))
}

/// A session of its own is named for the event that opened it, which is random.
fn unseeded(value: Value) -> Value {
    match value {
        Value::String(text)
            if text.starts_with("provider-session:") && text.contains(":thread:") =>
        {
            let head = text
                .rsplit_once(':')
                .map_or(text.as_str(), |(head, _)| head);
            Value::String(format!("{head}:<event>"))
        }
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, unseeded(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(unseeded).collect()),
        other => other,
    }
}

fn comparable_event(mut event: Value) -> Value {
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

fn decide(state: &ThreadState, command: &Value, now: &str) -> Decided {
    let command = ServerCommand::decode_internal(command).unwrap();
    let mut ids = IdAllocator::seeded((1..=60).map(|n| format!("event-{n}")));
    orch_engine::dispatch::decide(DecideInput {
        state,
        command: &command,
        now: Timestamp::new(now),
        ids: &mut ids,
        policy: &policy(),
    })
    .expect("the command is decided")
}

fn capture() -> Vec<Value> {
    serde_json::from_str(include_str!("../fixtures/orch-goal-capture.json")).unwrap()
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

#[test]
fn goal_messages_match_the_original_capture() {
    let cases = capture();
    assert_eq!(cases.len(), 12);
    for case in &cases {
        let state = projected(&case["before"]);
        let decided = decide(&state, &case["command"], case["now"].as_str().unwrap());
        check_against_capture(case, decided);
    }
}

fn idle_codex() -> (ThreadState, Value, String) {
    let cases = capture();
    let case = cases
        .iter()
        .find(|case| case["command"]["threadId"] == "thread:idle-set")
        .unwrap();
    (
        projected(&case["before"]),
        case["command"].clone(),
        case["now"].as_str().unwrap().to_owned(),
    )
}

fn unported(state: &ThreadState, command: &Value, now: &str) -> bool {
    matches!(
        decide(state, command, now),
        Err(Rejection::Unsupported { .. })
    )
}

#[test]
fn a_goal_beside_a_live_run_is_left_for_the_stop_it_would_need() {
    let (mut state, command, now) = idle_codex();
    assert!(!unported(&state, &command, &now));
    state.runs[0]["status"] = json!("running");
    assert!(unported(&state, &command, &now));
}

#[test]
fn a_goal_on_a_provider_whose_goal_support_is_a_capability_is_left_unported() {
    let (mut state, command, now) = idle_codex();
    let mut thread = state.thread.take().unwrap();
    thread["modelSelection"] = json!({"instanceId": "opencode", "model": "m"});
    thread["providerInstanceId"] = json!("opencode");
    state.thread = Some(thread);
    assert!(unported(&state, &command, &now));
}

#[test]
fn goal_text_with_an_unknown_argument_is_an_objective() {
    let (state, mut command, now) = idle_codex();
    for text in ["/goal Clear", "/goal   pause ", "/goal edit", "/goalpost"] {
        command["text"] = json!(text);
        assert!(
            decide(&state, &command, &now).is_ok(),
            "{text} starts a run"
        );
    }
}
