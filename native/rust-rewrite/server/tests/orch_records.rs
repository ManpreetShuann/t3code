//! `thread.created.record`, the four card records and `thread.handoff.update`
//! through the pure decider.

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

const NOW: &str = "2026-12-06T19:00:00.000Z";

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

fn decide(case: &Value, now: &str) -> Decided {
    let command = ServerCommand::decode_internal(&case["command"]).unwrap();
    let policy = RuntimePolicy {
        fork_source: case.get("target").map(projected),
        ..RuntimePolicy::default()
    };
    let mut ids = IdAllocator::seeded((1..=20).map(|n| format!("event-{n}")));
    orch_engine::dispatch::decide(DecideInput {
        state: &projected(&case["before"]),
        command: &command,
        now: Timestamp::new(now),
        ids: &mut ids,
        policy: &policy,
    })
    .expect("the slice claims the command")
}

fn without_id(mut event: Value) -> Value {
    event.as_object_mut().unwrap().remove("id");
    event
}

/// Every case was captured from the original orchestrator by
/// `tools/capture-orch-records.mjs`.
#[test]
fn record_and_handoff_plans_match_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-records-capture.json")).unwrap();
    assert_eq!(cases.len(), 64);
    let mut unported = 0;
    for case in &cases {
        let label = case["label"].as_str().unwrap();
        let events = case["events"].as_array().unwrap();
        let now = events
            .first()
            .map_or(NOW, |event| event["occurredAt"].as_str().unwrap());
        let decided = decide(case, now);
        // A link answer's wake and a cancelled move's queue start run steps
        // this server does not host; the capture shows what they wrote.
        let hosted_elsewhere = [
            "link_request.record with a wake tells the agent",
            "thread.handoff.update cancelling a pending move starts the queue",
        ]
        .contains(&label);
        if hosted_elsewhere {
            assert!(
                matches!(decided, Err(Rejection::Unsupported { .. })),
                "{label}: {decided:?}"
            );
            unported += 1;
            continue;
        }
        if case["accepted"] == true {
            let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            let planned: Vec<Value> = plan
                .events
                .iter()
                .map(|event| without_id(event.to_wire()))
                .collect();
            let expected: Vec<Value> = events.iter().cloned().map(without_id).collect();
            assert_eq!(planned, expected, "{label}");
            assert!(plan.effects.is_empty(), "{label}");
        } else if case["error"]["detail"] == "Command produced no domain events." {
            // `execute` refuses an empty plan for these command types.
            let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            assert!(plan.events.is_empty(), "{label}");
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
    assert_eq!(unported, 2);
}

/// A feedback answer leaves the unsent trace out, so the command decodes
/// without it (`Schema.optionalKey` in the original).
#[test]
fn a_feedback_answer_decodes_without_its_trace() {
    let command = json!({
        "type": "feedback_request.record", "commandId": "c", "threadId": "t", "runId": "r",
        "nodeId": "n", "turnItemId": "i", "feedbackStatus": "sent",
        "preview": {"kind": "bug", "subject": "s", "expected": "e", "actual": "a",
                    "workaround": "w", "trace": null},
    });
    assert!(ServerCommand::decode_internal(&command).is_ok());
}
