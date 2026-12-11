//! Pull request sync, auto-settle and the workspace commands through the pure
//! decider, against plans captured from the original orchestrator.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decider::{DecideInput, ProjectRow, RuntimePolicy},
    errors::Rejection,
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};

const UNPORTED: [&str; 1] = ["workspace move into a folder that is checked on disk"];

/// Covered by `orch_pr_wake`, which supplies the provider and project policy a wake needs.
const NEEDS_POLICY: [&str; 1] = ["watch sync with a wake that would send a message"];

fn projected(before: &Value) -> ThreadState {
    if before.is_null() {
        return ThreadState::default();
    }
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

fn decode(command: &Value) -> Option<ServerCommand> {
    ServerCommand::decode_client(command)
        .or_else(|_| ServerCommand::decode_internal(command))
        .ok()
}

fn decide(case: &Value, command: &ServerCommand) -> Decided {
    let projects = case["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|project| ProjectRow {
            id: project["id"].as_str().unwrap().to_owned(),
            workspace_root: project["workspaceRoot"].as_str().unwrap().to_owned(),
            archived: project["archived"] == true,
        })
        .collect();
    let policy = RuntimePolicy {
        projects,
        thread_sequence: case["sequence"].as_u64(),
        ..RuntimePolicy::default()
    };
    let now = case["events"]
        .as_array()
        .and_then(|events| events.first())
        .map_or(&case["at"], |event| &event["occurredAt"])
        .as_str()
        .unwrap_or("2026-12-10T00:00:00.000Z");
    let mut ids = IdAllocator::seeded((1..=20).map(|n| format!("event-{n}")));
    orch_engine::dispatch::decide(DecideInput {
        state: &projected(&case["before"]),
        command,
        now: Timestamp::new(now),
        ids: &mut ids,
        policy: &policy,
    })
    .expect("the thread slice claims the command")
}

fn without_id(mut event: Value) -> Value {
    event.as_object_mut().unwrap().remove("id");
    event
}

/// Every case was captured from the original orchestrator by
/// `tools/capture-orch-pr-sync.mjs`.
#[test]
fn pull_request_sync_and_workspace_plans_match_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-pr-sync-capture.json")).unwrap();
    assert_eq!(cases.len(), 46);
    for case in &cases {
        let label = case["label"].as_str().unwrap();
        let Some(command) = decode(&case["command"]) else {
            assert_eq!(case["invalid"], true, "{label}: the decode refused it");
            continue;
        };
        let decided = decide(case, &command);
        if case["invalid"] == true {
            assert!(
                matches!(decided, Err(Rejection::Dispatch { .. })),
                "{label}: {decided:?}"
            );
            continue;
        }
        if NEEDS_POLICY.contains(&label) {
            continue;
        }
        if UNPORTED.contains(&label) {
            assert!(
                matches!(decided, Err(Rejection::Unsupported { .. })),
                "{label}: {decided:?}"
            );
            continue;
        }
        if case["error"]["detail"] == "Command produced no domain events." {
            let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            assert!(plan.events.is_empty(), "{label}");
            assert!(plan.effects.is_empty(), "{label}");
            continue;
        }
        if case["accepted"] == true {
            let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            let planned: Vec<Value> = plan
                .events
                .iter()
                .map(|event| without_id(event.to_wire()))
                .collect();
            let expected: Vec<Value> = case["events"]
                .as_array()
                .unwrap()
                .iter()
                .cloned()
                .map(without_id)
                .collect();
            assert_eq!(planned, expected, "{label}");
            assert!(plan.effects.is_empty(), "{label}");
            assert!(case["effects"].as_array().unwrap().is_empty(), "{label}");
        } else {
            let rejection = decided.expect_err(label);
            assert_eq!(rejection.tag(), case["error"]["tag"], "{label}");
            assert_eq!(
                json!(rejection.user_facing_detail()),
                case["error"]["detail"],
                "{label}"
            );
        }
    }
}

#[test]
fn auto_settle_of_a_live_session_detaches_it_like_settle() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-pr-sync-capture.json")).unwrap();
    let mut case = cases
        .into_iter()
        .find(|case| case["label"] == "auto settle settles an idle thread at the time it names")
        .unwrap();
    case["before"]["providerSessions"] = json!([{
        "id": "session-1",
        "status": "ready",
        "driver": "codex",
        "providerInstanceId": "codex",
    }]);
    let command = decode(&case["command"]).unwrap();
    let plan = decide(&case, &command).unwrap();
    let types: Vec<Value> = plan
        .events
        .iter()
        .map(|event| event.to_wire()["type"].clone())
        .collect();
    assert!(types.contains(&json!("thread.settled")), "{types:?}");
    assert_eq!(plan.effects.len(), 1);
}
