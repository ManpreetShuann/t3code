//! Notification messages against what the original orchestrator emits, captured by
//! `tools/capture-orch-notification.mjs`, then the shapes this server leaves unported.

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
    serde_json::from_str(include_str!("../fixtures/orch-notification-capture.json")).unwrap()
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
fn notifications_match_the_original_capture() {
    let cases = capture();
    assert_eq!(cases.len(), 17);
    for case in cases[..12].iter() {
        let state = projected(&case["before"]);
        let decided = decide(&state, &case["command"], case["now"].as_str().unwrap());
        check_against_capture(case, decided);
    }
}

fn effect_id(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(head, _)| head)
}

#[test]
fn a_waiting_notice_starts_the_way_the_original_starts_it() {
    use t3_native_server::services::orch_engine::decide_message::queue_drain::{self, Drained};
    let cases = capture();
    for case in cases[12..].iter() {
        let label = case["label"].as_str().unwrap();
        let command = ServerCommand::decode_internal(&case["command"]).unwrap();
        let mut state = projected(&case["before"]);
        if case["command"]["type"] == "queue.resume" {
            for stored in case["events"].as_array().unwrap() {
                let event = &stored["event"];
                if !stored["commandId"].is_null() && event["type"] == "run.updated" {
                    let payload = event["payload"].clone();
                    if let Some(run) = state.runs.iter_mut().find(|run| run["id"] == payload["id"])
                    {
                        *run = payload;
                    }
                }
            }
        }
        let mut ids = IdAllocator::seeded((1..=20).map(|n| format!("event-{n}")));
        let Drained::Write { events, effects } = queue_drain::plan(
            &state,
            &policy(),
            &Timestamp::new(case["now"].as_str().unwrap()),
            &mut ids,
            &queue_drain::options_for(&command),
        ) else {
            panic!("{label}: the drain wrote nothing");
        };
        let system = |own: bool| -> Vec<Value> {
            case["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|stored| stored["commandId"].is_null() == own)
                .map(|stored| comparable(stored["event"].clone()))
                .collect()
        };
        let planned: Vec<Value> = events
            .iter()
            .map(|event| comparable(event.to_wire()))
            .collect();
        assert_eq!(planned.len(), 3, "{label}");
        for (planned, expected) in planned.iter().zip(system(true)) {
            assert_eq!(planned, &expected, "{label}");
        }
        let started: Vec<(String, Value)> = effects
            .iter()
            .map(|effect| {
                (
                    effect_id(effect.id.as_str()).to_owned(),
                    effect.request.to_wire(),
                )
            })
            .collect();
        let expected: Vec<(String, Value)> = case["effects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|effect| {
                effect["id"]
                    .as_str()
                    .unwrap()
                    .starts_with("effect:command:system:")
            })
            .map(|effect| {
                (
                    effect_id(effect["id"].as_str().unwrap()).to_owned(),
                    effect["request"].clone(),
                )
            })
            .collect();
        assert_eq!(started, expected, "{label}");
    }
}

#[test]
fn a_waiting_task_or_pull_request_wake_is_left_waiting() {
    use t3_native_server::services::orch_engine::decide_message::queue_drain::{self, Drained};
    let cases = capture();
    let case = &cases[12];
    let command = ServerCommand::decode_internal(&case["command"]).unwrap();
    for source in [
        json!({"kind": "delegated_task", "taskIds": ["task-1"]}),
        json!({"kind": "monitor", "pullRequest": {
            "host": "github.com", "repository": "acme/app", "number": 7,
            "watchStartedAt": "2026-12-01T09:00:00.000Z", "headSha": "abc123"}}),
    ] {
        let mut state = projected(&case["before"]);
        let note = state
            .messages
            .iter_mut()
            .find(|message| message.get("notification").is_some())
            .unwrap();
        note["notification"]["source"] = source;
        assert!(matches!(
            queue_drain::plan(
                &state,
                &policy(),
                &Timestamp::new(case["now"].as_str().unwrap()),
                &mut IdAllocator::seeded((1..=20).map(|n| format!("event-{n}"))),
                &queue_drain::options_for(&command),
            ),
            Drained::Unported
        ));
    }
}
