use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    errors::Decoded,
    event::DomainEvent,
    ids::Timestamp,
    interrupt_result::{InterruptResultInput, plan_interrupt_result},
    provider::AdapterEvent,
    run_completion::RootCompletionScope,
    state::ThreadState,
};

const RUN: &str = "run /雪";
const REQUEST: &str = "turn-item:run:run%20%2F%E9%9B%AA:signal:interrupt-request";
const RESULT: &str = "turn-item:run:run%20%2F%E9%9B%AA:signal:interrupt-result";
const START: &str = "2026-12-06T19:00:00.000Z";
const REQUEST_AT: &str = "2026-12-06T19:00:00.200Z";
const TURN_END: &str = "2026-12-06T19:00:00.600Z";
const END: &str = "2026-12-06T19:00:01.000Z";

fn snapshot() -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id":"thread", "providerInstanceId":"acp-fixture",
            "activeProviderThreadId":"provider-thread", "archivedAt":null, "deletedAt":null
        })),
        runs: vec![json!({
            "id":RUN, "ordinal":7, "threadId":"thread", "providerInstanceId":"acp-fixture",
            "providerThreadId":"provider-thread", "activeAttemptId":"attempt", "rootNodeId":"node",
            "status":"running", "completedAt":null
        })],
        attempts: vec![json!({
            "id":"attempt", "runId":RUN, "rootNodeId":"node", "providerInstanceId":"acp-fixture",
            "providerThreadId":"provider-thread", "attemptOrdinal":1, "reason":"initial",
            "status":"running", "completedAt":null, "providerTurnId":null
        })],
        nodes: vec![json!({
            "id":"node", "threadId":"thread", "runId":RUN, "rootNodeId":"node",
            "providerThreadId":"provider-thread", "kind":"root_turn", "countsForRun":true,
            "status":"running", "parentNodeId":null, "runtimeRequestId":null,
            "completedAt":null, "providerTurnId":null, "checkpointScopeId":null
        })],
        provider_threads: vec![json!({
            "id":"provider-thread", "appThreadId":"thread", "providerInstanceId":"acp-fixture",
            "driver":"acp", "status":"active", "ownerNodeId":null, "pendingBackgroundTasks":[]
        })],
        provider_turns: vec![json!({
            "id":"provider-turn", "providerThreadId":"provider-thread", "nodeId":"node",
            "runAttemptId":"attempt", "ordinal":1, "status":"interrupted",
            "startedAt":START, "completedAt":TURN_END
        })],
        turn_items: vec![json!({
            "id":REQUEST, "threadId":"thread", "runId":RUN, "nodeId":"node",
            "providerThreadId":"provider-thread", "providerTurnId":"provider-turn",
            "nativeItemRef":null, "parentItemId":null, "ordinal":19, "status":"completed",
            "title":"Interrupt requested", "startedAt":REQUEST_AT, "completedAt":REQUEST_AT,
            "updatedAt":REQUEST_AT, "type":"run_interrupt_request", "message":"Stopped by user"
        })],
        ..ThreadState::default()
    }
}

fn terminal() -> Value {
    json!({
        "type":"turn.terminal", "status":"interrupted", "driver":"acp", "runOrdinal":7,
        "providerThreadId":"provider-thread", "providerTurnId":"provider-turn",
        "failure":null, "threadDisposition":"reusable", "reason":"provider reason"
    })
}

fn plan(snapshot: &ThreadState, terminal: &Value) -> Decoded<DomainEvent> {
    plan_interrupt_result(InterruptResultInput {
        snapshot,
        scope: RootCompletionScope {
            thread: &"thread".into(),
            run: &RUN.into(),
            attempt: &"attempt".into(),
            root_node: &"node".into(),
            provider_thread: &"provider-thread".into(),
            provider_turn: &"provider-turn".into(),
            checkpoint_scope: &"scope".into(),
            instance: &"acp-fixture".into(),
            driver: "acp",
        },
        source: &"acp-fixture".into(),
        terminal: &AdapterEvent::decode(terminal).unwrap(),
        completed_at: &Timestamp::new(END),
        event_id: "result-event".into(),
    })
}

#[test]
fn result_matches_pinned_payload_and_prefers_the_request_reason() {
    let before = snapshot();
    let event = plan(&before, &terminal()).unwrap();
    assert_eq!(event.kind.as_str(), "turn-item.updated");
    assert_eq!(event.base.id.as_str(), "result-event");
    assert_eq!(event.base.thread_id.as_str(), "thread");
    assert_eq!(event.base.run_id.unwrap().as_str(), RUN);
    assert_eq!(event.base.node_id.unwrap().as_str(), "node");
    assert_eq!(
        event.base.provider_instance_id.unwrap().as_str(),
        "acp-fixture"
    );
    assert!(event.base.driver.is_none() && event.base.raw_event_id.is_none());
    assert_eq!(event.base.occurred_at.as_str(), END);
    assert_eq!(
        event.payload,
        json!({
            "id":RESULT, "threadId":"thread", "runId":RUN, "nodeId":"node",
            "providerThreadId":"provider-thread", "providerTurnId":null, "nativeItemRef":null,
            "parentItemId":REQUEST, "ordinal":798, "status":"interrupted", "title":"Interrupted",
            "startedAt":END, "completedAt":END, "updatedAt":END,
            "type":"run_interrupt_result", "message":"Stopped by user"
        })
    );
    let mut with_backref = snapshot();
    with_backref.nodes[0]["providerTurnId"] = json!("provider-turn");
    assert_eq!(
        plan(&with_backref, &terminal()).unwrap().payload["providerTurnId"],
        "provider-turn"
    );
}

#[test]
fn refuses_missing_request_duplicate_result_wrong_scope_or_unobserved_terminal() {
    let mut missing = snapshot();
    missing.turn_items.clear();
    assert!(plan(&missing, &terminal()).is_err());

    let mut duplicate = snapshot();
    duplicate.turn_items.push(json!({"id":RESULT}));
    assert!(plan(&duplicate, &terminal()).is_err());

    let mut foreign_request = snapshot();
    foreign_request.turn_items[0]["providerTurnId"] = json!("different-turn");
    assert!(plan(&foreign_request, &terminal()).is_err());

    let mut foreign_attempt = snapshot();
    foreign_attempt.provider_turns[0]["runAttemptId"] = json!("different-attempt");
    assert!(plan(&foreign_attempt, &terminal()).is_err());

    let mut foreign_root = snapshot();
    foreign_root.nodes[0]["providerTurnId"] = json!("different-turn");
    assert!(plan(&foreign_root, &terminal()).is_err());

    let mut unobserved = snapshot();
    unobserved.provider_turns[0]["status"] = json!("running");
    unobserved.provider_turns[0]["completedAt"] = Value::Null;
    assert!(plan(&unobserved, &terminal()).is_err());

    let mut wrong_terminal = terminal();
    wrong_terminal["providerTurnId"] = json!("different-turn");
    assert!(plan(&snapshot(), &wrong_terminal).is_err());
    wrong_terminal["providerTurnId"] = json!("provider-turn");
    wrong_terminal["status"] = json!("completed");
    assert!(plan(&snapshot(), &wrong_terminal).is_err());
}

#[test]
fn refuses_provider_completion_before_the_stop_request_and_ordinal_overflow() {
    let mut too_early = snapshot();
    too_early.provider_turns[0]["completedAt"] = json!(START);
    assert!(plan(&too_early, &terminal()).is_err());

    let mut too_big = snapshot();
    let mut huge_terminal = terminal();
    too_big.runs[0]["ordinal"] = json!(9_007_199_254_740_991_u64);
    huge_terminal["runOrdinal"] = json!(9_007_199_254_740_991_u64);
    assert!(plan(&too_big, &huge_terminal).is_err());
}
