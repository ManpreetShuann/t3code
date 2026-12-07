use serde_json::{Value, json};
use services::orch_engine::{
    ids::{
        CheckpointScopeId, IdAllocator, NodeId, ProviderInstanceId, ProviderThreadId,
        ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    projector,
    provider::AdapterEvent,
    run_completion::{
        CompletedRootRunPlan, InterruptedRootRunPlan, RootCompletionScope, plan_completed_root_run,
        plan_interrupted_root_run,
    },
    state::ThreadState,
};
use t3_native_server::services;

const START: &str = "2026-12-06T19:00:00.000Z";
const END: &str = "2026-12-06T19:00:01.000Z";

fn snapshot() -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id":"thread-1","providerInstanceId":"acp-fixture","activeProviderThreadId":"provider-thread-1",
            "archivedAt":null,"deletedAt":null
        })),
        runs: vec![json!({
            "id":"run-1","threadId":"thread-1","ordinal":1,"providerInstanceId":"acp-fixture",
            "modelSelection":{"instanceId":"acp-fixture","model":"fixture-model"},
            "providerThreadId":"provider-thread-1","userMessageId":"message-1","rootNodeId":"node-1",
            "activeAttemptId":"attempt-1","status":"running","requestedAt":START,"startedAt":START,
            "completedAt":null,"checkpointId":null,"contextHandoffId":null
        })],
        attempts: vec![json!({
            "id":"attempt-1","runId":"run-1","attemptOrdinal":1,"rootNodeId":"node-1",
            "providerInstanceId":"acp-fixture","providerThreadId":"provider-thread-1","providerTurnId":"provider-turn-1",
            "reason":"initial","status":"running","startedAt":START,"completedAt":null
        })],
        nodes: vec![json!({
            "id":"node-1","threadId":"thread-1","runId":"run-1","parentNodeId":null,"rootNodeId":"node-1",
            "kind":"root_turn","status":"running","countsForRun":true,"providerThreadId":"provider-thread-1",
            "providerTurnId":"provider-turn-1","nativeItemRef":null,"runtimeRequestId":null,
            "checkpointScopeId":null,"startedAt":START,"completedAt":null
        })],
        provider_threads: vec![json!({
            "id":"provider-thread-1","driver":"acp","providerInstanceId":"acp-fixture","providerSessionId":"session-1",
            "appThreadId":"thread-1","ownerNodeId":"node-1","nativeThreadRef":null,"nativeConversationHeadRef":null,
            "status":"active","firstRunOrdinal":1,"lastRunOrdinal":1,"handoffIds":[],"forkedFrom":null,
            "pendingBackgroundTasks":[],"createdAt":START,"updatedAt":START
        })],
        provider_turns: vec![json!({
            "id":"provider-turn-1","providerThreadId":"provider-thread-1","nodeId":"node-1","runAttemptId":"attempt-1",
            "nativeTurnRef":null,"ordinal":1,"status":"completed","startedAt":START,"completedAt":END
        })],
        checkpoint_scopes: vec![json!({
            "id":"scope-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1","parentScopeId":null,
            "providerThreadId":"provider-thread-1","kind":"root_run","ordinalWithinParent":0,
            "advancesAppRunCount":true,"cwd":"/fixture-only","createdAt":START
        })],
        ..ThreadState::default()
    }
}

fn terminal() -> Value {
    json!({
        "type":"turn.terminal","driver":"acp","providerThreadId":"provider-thread-1",
        "providerTurnId":"provider-turn-1","runOrdinal":1,"status":"completed",
        "threadDisposition":"reusable","failure":null
    })
}

fn plan(
    snapshot: &ThreadState,
    terminal: &Value,
    source: &str,
    ids: &mut IdAllocator,
) -> Result<CompletedRootRunPlan, String> {
    let terminal = AdapterEvent::decode(terminal).map_err(|error| error.0)?;
    plan_completed_root_run(
        snapshot,
        RootCompletionScope {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            attempt: &RunAttemptId::new("attempt-1"),
            root_node: &NodeId::new("node-1"),
            provider_thread: &ProviderThreadId::new("provider-thread-1"),
            provider_turn: &ProviderTurnId::new("provider-turn-1"),
            checkpoint_scope: &CheckpointScopeId::new("scope-1"),
            instance: &ProviderInstanceId::new("acp-fixture"),
            driver: "acp",
        },
        &source.into(),
        &terminal,
        &Timestamp::new(END),
        ids,
    )
    .map_err(|error| error.0)
}

#[test]
fn pins_original_event_order_allocations_full_records_and_inert_checkpoint_intent() {
    let before = snapshot();
    let mut ids = IdAllocator::seeded([
        "run-event",
        "node-event",
        "provider-thread-event",
        "attempt-event",
    ]);
    let planned = plan(&before, &terminal(), "acp-fixture", &mut ids).unwrap();
    assert_eq!(ids.issued(), 4);

    let completed = |row: &Value| {
        let mut next = row.clone();
        next["status"] = json!("completed");
        next["completedAt"] = json!(END);
        next
    };
    let attempt = completed(&before.attempts[0]);
    let run = completed(&before.runs[0]);
    let mut node = completed(&before.nodes[0]);
    node["checkpointScopeId"] = json!("scope-1");
    let mut provider_thread = before.provider_threads[0].clone();
    provider_thread["status"] = json!("idle");
    provider_thread["updatedAt"] = json!(END);

    let scope = |id: &str, kind: &str, payload| {
        json!({
            "id":id,"type":kind,"threadId":"thread-1","runId":"run-1","nodeId":"node-1",
            "providerInstanceId":"acp-fixture","occurredAt":END,"payload":payload
        })
    };
    let [attempt_row, run_row, node_row, provider_row] =
        planned.events.map(|event| event.to_wire());
    assert_eq!(
        attempt_row,
        scope("attempt-event", "run-attempt.updated", attempt)
    );
    assert_eq!(run_row, scope("run-event", "run.updated", run));
    assert_eq!(node_row, scope("node-event", "node.updated", node));
    assert_eq!(
        provider_row,
        json!({
            "id":"provider-thread-event","type":"provider-thread.updated","threadId":"thread-1",
            "providerInstanceId":"acp-fixture","occurredAt":END,"payload":provider_thread
        })
    );
    assert_eq!(
        planned.checkpoint.id.as_str(),
        "effect:checkpoint.capture:run-1"
    );
    assert_eq!(
        planned.checkpoint.command_id.as_str(),
        "command:effect:checkpoint.capture:run-1"
    );
    assert_eq!(planned.checkpoint.thread_id.as_str(), "thread-1");
    assert_eq!(
        planned.checkpoint.request,
        json!({"type":"checkpoint.capture","runId":"run-1","scopeId":"scope-1"})
    );
    assert_eq!(before, snapshot(), "planning must not mutate input");
}

#[test]
fn does_not_overwrite_a_later_delegated_completion_snapshot() {
    let mut before = snapshot();
    before.runs[0]["delegatedCompletion"] = json!({
        "parentRunId":"parent-run","generation":1,"taskIds":["task-1"]
    });
    let mut ids = IdAllocator::seeded([
        "run-event",
        "node-event",
        "provider-thread-event",
        "attempt-event",
    ]);
    let planned = plan(&before, &terminal(), "acp-fixture", &mut ids).unwrap();
    assert!(
        planned.events[1]
            .payload
            .get("delegatedCompletion")
            .is_none()
    );
    let mut after = before.clone();
    after.runs[0]["delegatedCompletion"]["generation"] = json!(2);
    for event in &planned.events {
        projector::apply(&mut after, event);
    }
    assert_eq!(after.runs[0]["delegatedCompletion"]["generation"], 2);
    assert_eq!(after.provider_turns, before.provider_turns);
    assert_eq!(after.runs[0]["checkpointId"], Value::Null);
    assert_eq!(after.checkpoint_scopes, before.checkpoint_scopes);
}

#[test]
fn refuses_other_terminal_paths_and_stale_or_cross_scope_records_before_allocating() {
    for (record, key, value) in [
        ("run", "status", json!("completed")),
        ("run", "activeAttemptId", json!("new-attempt")),
        ("attempt", "runId", json!("other-run")),
        ("attempt", "rootNodeId", json!("other-node")),
        ("node", "threadId", json!("other-thread")),
        ("node", "checkpointScopeId", json!("other-scope")),
        ("provider_thread", "ownerNodeId", json!("other-node")),
        (
            "provider_thread",
            "providerInstanceId",
            json!("other-instance"),
        ),
        ("provider_turn", "status", json!("running")),
        ("provider_turn", "runAttemptId", json!("other-attempt")),
        ("scope", "runId", json!("other-run")),
    ] {
        let mut current = snapshot();
        let row = match record {
            "run" => &mut current.runs[0],
            "attempt" => &mut current.attempts[0],
            "node" => &mut current.nodes[0],
            "provider_thread" => &mut current.provider_threads[0],
            "provider_turn" => &mut current.provider_turns[0],
            "scope" => &mut current.checkpoint_scopes[0],
            _ => unreachable!(),
        };
        row[key] = value;
        let mut ids = IdAllocator::seeded(["unused"]);
        assert!(
            plan(&current, &terminal(), "acp-fixture", &mut ids).is_err(),
            "{record}.{key}"
        );
        assert_eq!(ids.issued(), 0);
    }
    for (key, value) in [
        ("status", json!("interrupted")),
        ("reason", json!("hook asked to stop")),
        ("promptDropped", json!(true)),
        ("threadDisposition", json!("broken")),
        ("providerTurnId", json!("child-turn")),
    ] {
        let mut event = terminal();
        event[key] = value;
        let mut ids = IdAllocator::seeded(["unused"]);
        assert!(
            plan(&snapshot(), &event, "acp-fixture", &mut ids).is_err(),
            "{key}"
        );
        assert_eq!(ids.issued(), 0);
    }
    let mut current = snapshot();
    current.turn_items.push(json!({
        "id":"turn-item:run:run-1:signal:interrupt-request", "threadId":"thread-1",
        "runId":"run-1","type":"system_notice","status":"running"
    }));
    let mut ids = IdAllocator::seeded(["unused"]);
    assert!(plan(&current, &terminal(), "acp-fixture", &mut ids).is_err());
    assert!(plan(&snapshot(), &terminal(), "other-instance", &mut ids).is_err());
    assert_eq!(ids.issued(), 0);
}

#[test]
fn permits_explicit_unowned_provider_thread_but_not_missing_owner() {
    let mut current = snapshot();
    current.provider_threads[0]["ownerNodeId"] = Value::Null;
    let mut ids = IdAllocator::seeded([
        "run-event",
        "node-event",
        "provider-thread-event",
        "attempt-event",
    ]);
    let planned = plan(&current, &terminal(), "acp-fixture", &mut ids).unwrap();
    assert!(planned.events[3].payload["ownerNodeId"].is_null());
    assert_eq!(ids.issued(), 4);

    current.provider_threads[0]
        .as_object_mut()
        .unwrap()
        .remove("ownerNodeId");
    let mut ids = IdAllocator::seeded(["unused"]);
    assert!(plan(&current, &terminal(), "acp-fixture", &mut ids).is_err());
    assert_eq!(ids.issued(), 0);
}

fn interrupted_plan(
    snapshot: &ThreadState,
    terminal: &Value,
    ids: &mut IdAllocator,
) -> Result<InterruptedRootRunPlan, String> {
    let terminal = AdapterEvent::decode(terminal).map_err(|error| error.0)?;
    plan_interrupted_root_run(
        snapshot,
        RootCompletionScope {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            attempt: &RunAttemptId::new("attempt-1"),
            root_node: &NodeId::new("node-1"),
            provider_thread: &ProviderThreadId::new("provider-thread-1"),
            provider_turn: &ProviderTurnId::new("provider-turn-1"),
            checkpoint_scope: &CheckpointScopeId::new("scope-1"),
            instance: &ProviderInstanceId::new("acp-fixture"),
            driver: "acp",
        },
        &"acp-fixture".into(),
        &terminal,
        &Timestamp::new(END),
        ids,
    )
    .map_err(|error| error.0)
}

fn interrupted_snapshot() -> ThreadState {
    let mut state = snapshot();
    state.attempts[0]["providerTurnId"] = Value::Null;
    state.nodes[0]["providerTurnId"] = Value::Null;
    state.provider_threads[0]["ownerNodeId"] = Value::Null;
    state.provider_turns[0]["status"] = json!("interrupted");
    state.turn_items.push(json!({
        "id":"turn-item:run:run-1:signal:interrupt-request",
        "threadId":"thread-1","runId":"run-1","nodeId":"node-1",
        "providerThreadId":"provider-thread-1","providerTurnId":"provider-turn-1",
        "nativeItemRef":null,"parentItemId":null,"ordinal":2,"status":"completed",
        "title":"Interrupt requested","startedAt":START,"completedAt":START,"updatedAt":START,
        "type":"run_interrupt_request","message":"Stopped by user"
    }));
    state
}

#[test]
fn interrupted_root_pins_event_order_result_and_checkpoint_without_assistant_text() {
    let before = interrupted_snapshot();
    let mut terminal = terminal();
    terminal["status"] = json!("interrupted");
    terminal["reason"] = json!("Provider saw Stop");
    let mut ids = IdAllocator::seeded(["run", "node", "provider", "attempt", "result"]);
    let plan = interrupted_plan(&before, &terminal, &mut ids).unwrap();
    let [attempt, result, run, node, provider] = plan.events;
    assert_eq!(ids.issued(), 5);
    assert_eq!(
        [&attempt, &result, &run, &node, &provider].map(|event| event.kind.as_str()),
        [
            "run-attempt.updated",
            "turn-item.updated",
            "run.updated",
            "node.updated",
            "provider-thread.updated",
        ]
    );
    assert_eq!(
        [&attempt, &result, &run, &node, &provider].map(|event| event.base.id.as_str()),
        ["attempt", "result", "run", "node", "provider"]
    );
    for event in [&attempt, &run, &node] {
        assert_eq!(event.payload["status"], "interrupted");
        assert_eq!(event.payload["completedAt"], END);
    }
    assert_eq!(attempt.payload["providerTurnId"], Value::Null);
    assert_eq!(node.payload["providerTurnId"], Value::Null);
    assert_eq!(result.payload["providerTurnId"], Value::Null);
    assert_eq!(result.payload["parentItemId"], before.turn_items[0]["id"]);
    assert_eq!(result.payload["message"], "Stopped by user");
    assert_eq!(result.payload["ordinal"], 198);
    assert_eq!(node.payload["checkpointScopeId"], "scope-1");
    assert_eq!(provider.payload["status"], "idle");
    assert_eq!(provider.base.run_id, None);
    assert_eq!(provider.base.node_id, None);
    assert_eq!(
        plan.checkpoint.request,
        json!({"type":"checkpoint.capture","runId":"run-1","scopeId":"scope-1"})
    );
    assert_eq!(before, interrupted_snapshot());
}

#[test]
fn refuses_ack_only_foreign_or_unsupported_stop_before_allocating_ids() {
    let before = interrupted_snapshot();
    let mut terminal = terminal();
    terminal["status"] = json!("interrupted");
    for (key, value) in [
        ("status", json!("cancelled")),
        ("status", json!("completed")),
        ("providerTurnId", json!("foreign-turn")),
        ("threadDisposition", json!("broken")),
    ] {
        let mut wire = terminal.clone();
        wire[key] = value;
        let mut ids = IdAllocator::seeded(["unused"]);
        assert!(interrupted_plan(&before, &wire, &mut ids).is_err(), "{key}");
        assert_eq!(ids.issued(), 0);
    }
    let mut ack_only = before.clone();
    ack_only.provider_turns[0]["status"] = json!("running");
    ack_only.provider_turns[0]["completedAt"] = Value::Null;
    let mut missing_request = before.clone();
    missing_request.turn_items.clear();
    let mut duplicate_request = before.clone();
    let mut another = before.turn_items[0].clone();
    another["id"] = json!("different-interrupt-item");
    duplicate_request.turn_items.push(another);
    let mut stale_request = before.clone();
    stale_request.turn_items[0]["providerTurnId"] = json!("foreign-turn");
    let mut too_late = before.clone();
    for name in ["startedAt", "updatedAt", "completedAt"] {
        too_late.turn_items[0][name] = json!("2026-12-06T19:00:02.000Z");
    }
    for state in [
        ack_only,
        missing_request,
        duplicate_request,
        stale_request,
        too_late,
    ] {
        let mut ids = IdAllocator::seeded(["unused"]);
        assert!(interrupted_plan(&state, &terminal, &mut ids).is_err());
        assert_eq!(ids.issued(), 0);
    }
}
