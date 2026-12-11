//! The queue drain's handling of a queued pull request watch wake, against what the
//! original emits, captured by `tools/capture-orch-pr-wake-drain.mjs`.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    decide_message::queue_drain::{self, Drained},
    decider::{ProjectRow, RuntimePolicy},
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

/// The effect id without the event id it ends in, which is random.
fn effect_id(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(head, _)| head)
}

#[test]
fn a_queued_watch_wake_is_started_cancelled_or_rewritten_as_the_original_does() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-pr-wake-drain-capture.json")).unwrap();
    assert_eq!(cases.len(), 10);
    for case in &cases {
        let label = case["label"].as_str().unwrap();
        let command = ServerCommand::decode_internal(&case["command"]).unwrap();
        let at = case["at"].as_str().unwrap();
        let system: Vec<&Value> = case["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|stored| stored["commandId"].is_null())
            .collect();
        let now = system[0]["event"]["occurredAt"].as_str().unwrap();
        let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
        let drained = queue_drain::plan(
            &projected(&unclock(case["before"].clone(), "9999")),
            &policy(case),
            &Timestamp::new(now),
            &mut ids,
            &queue_drain::options_for(&command),
        );
        let (events, effects) = match drained {
            Drained::Write { events, effects } => (events, effects),
            Drained::Nothing => panic!("{label}: the drain found nothing to do"),
            Drained::Unported => panic!("{label}: the drain declined"),
            Drained::AwaitsCapture => panic!("{label}: the drain awaits a capture"),
        };
        let expected: Vec<Value> = system
            .iter()
            .map(|stored| unclock(comparable(stored["event"].clone()), at))
            .collect();
        let planned: Vec<Value> = events
            .iter()
            .map(|event| unclock(comparable(event.to_wire()), at))
            .collect();
        assert_eq!(planned.len(), expected.len(), "{label}");
        for (planned, expected) in planned.iter().zip(&expected) {
            assert_eq!(planned, expected, "{label}");
        }
        let expected_effects: Vec<(String, Value)> = case["effects"]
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
                    unclock(effect["request"].clone(), at),
                )
            })
            .collect();
        let planned_effects: Vec<(String, Value)> = effects
            .iter()
            .map(|effect| {
                (
                    effect_id(effect.id.as_str()).to_owned(),
                    unclock(effect.request.to_wire(), at),
                )
            })
            .collect();
        assert_eq!(planned_effects, expected_effects, "{label}");
    }
}

#[test]
fn a_wake_on_a_thread_that_only_has_the_legacy_link_is_left_unported() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-pr-wake-drain-capture.json")).unwrap();
    let case = &cases[0];
    let mut before = unclock(case["before"].clone(), "9999");
    before["thread"]
        .as_object_mut()
        .unwrap()
        .remove("pullRequests");
    before["thread"]["linkedPullRequest"] = json!({
        "repository": "acme/app", "number": 7, "url": "https://github.com/acme/app/pull/7"
    });
    let command = ServerCommand::decode_internal(&case["command"]).unwrap();
    let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
    let drained = queue_drain::plan(
        &projected(&before),
        &policy(case),
        &Timestamp::new(case["at"].as_str().unwrap()),
        &mut ids,
        &queue_drain::options_for(&command),
    );
    assert!(matches!(drained, Drained::Unported));
}
