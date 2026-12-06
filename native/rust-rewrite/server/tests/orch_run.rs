use serde_json::json;
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decide_run::stop::{ActiveInterrupt, InterruptUnavailable, plan_active_interrupt},
    decider::{DecideInput, RuntimePolicy},
    ids::{IdAllocator, Timestamp},
    state::ThreadState,
};

const NOW: &str = "2026-12-06T19:00:00.000Z";
const RUN: &str = "run:one/雪";

fn state() -> ThreadState {
    ThreadState {
        thread: Some(json!({"id": "thread-1", "deletedAt": null})),
        runs: vec![json!({
            "id": RUN, "status": "running", "rootNodeId": "root-1",
            "providerThreadId": "provider-thread-1", "activeAttemptId": "attempt-1",
            "providerInstanceId": "provider-1", "userMessageId": "message-1",
        })],
        nodes: vec![json!({"id": "root-1"})],
        provider_threads: vec![json!({
            "id": "provider-thread-1", "providerSessionId": "session-1"
        })],
        provider_turns: vec![
            json!({"id": "turn-1", "providerThreadId": "provider-thread-1",
                   "runAttemptId": "attempt-1", "status": "running"}),
            json!({"id": "wrong-thread", "providerThreadId": "another-thread",
                   "runAttemptId": "attempt-1", "status": "running"}),
        ],
        turn_items: vec![json!({"ordinal": 14})],
        ..ThreadState::default()
    }
}

fn command(hold_queue: Option<bool>) -> ServerCommand {
    let mut command = json!({
        "type": "run.interrupt", "commandId": "command-1",
        "threadId": "thread-1", "runId": RUN,
    });
    if let Some(hold) = hold_queue {
        command["holdQueue"] = json!(hold);
    }
    ServerCommand::decode_client(&command).unwrap()
}

fn facts(supported: bool) -> ActiveInterrupt<'static> {
    ActiveInterrupt {
        live_session_id: "session-1",
        supports_interrupt: supported,
        next_turn_item_ordinal: 12,
    }
}

fn input<'a>(
    state: &'a ThreadState,
    command: &'a ServerCommand,
    ids: &'a mut IdAllocator,
    policy: &'a RuntimePolicy,
) -> DecideInput<'a> {
    DecideInput {
        state,
        command,
        now: Timestamp::new(NOW),
        ids,
        policy,
    }
}

#[test]
fn active_interrupt_plans_original_turn_item_and_process_bound_effect() {
    let state = state();
    let cmd = command(None);
    let policy = RuntimePolicy::default();
    let mut ids = IdAllocator::seeded(["event-1"]);
    let plan = plan_active_interrupt(input(&state, &cmd, &mut ids, &policy), facts(true)).unwrap();
    assert_eq!(ids.issued(), 1);
    assert_eq!(plan.events.len(), 1);
    assert_eq!(plan.effects.len(), 1);
    assert_eq!(
        plan.events[0].to_wire(),
        json!({
            "id":"event-1", "type":"turn-item.updated", "occurredAt":NOW,
            "threadId":"thread-1", "runId":RUN, "nodeId":"root-1",
            "providerInstanceId":"provider-1",
            "payload": {
                "id":"turn-item:run:run%3Aone%2F%E9%9B%AA:signal:interrupt-request",
                "type":"run_interrupt_request", "message":"Stopped by user",
                "title":"Interrupt requested", "ordinal":15,
                "threadId":"thread-1", "runId":RUN, "nodeId":"root-1",
                "providerThreadId":"provider-thread-1", "providerTurnId":"turn-1",
                "nativeItemRef":null, "parentItemId":null, "status":"completed",
                "startedAt":NOW, "completedAt":NOW, "updatedAt":NOW
            },
        })
    );
    assert_eq!(
        plan.effects[0].id.as_str(),
        "effect:command-1:provider-turn.interrupt:turn-1"
    );
    assert_eq!(
        plan.effects[0].request.to_wire(),
        json!({
            "type":"provider-turn.interrupt", "providerSessionId":"session-1",
            "providerThreadId":"provider-thread-1", "providerTurnId":"turn-1"
        })
    );
    assert!(
        plan.cancel_unsettled.is_none(),
        "provider terminal remains separate"
    );
    assert!(plan.update_delegated_completion_only_run_id.is_none());
}

#[test]
fn storage_ordinal_and_custom_reason_are_preserved() {
    let state = state();
    let mut message = command(Some(false)).to_payload();
    message["reason"] = json!("Pause this");
    let cmd = ServerCommand::decode_client(&message).unwrap();
    let mut ids = IdAllocator::seeded(["event-1"]);
    let policy = RuntimePolicy::default();
    let plan = plan_active_interrupt(
        input(&state, &cmd, &mut ids, &policy),
        ActiveInterrupt {
            next_turn_item_ordinal: 70,
            ..facts(true)
        },
    )
    .unwrap();
    let item = &plan.events[0].payload;
    assert_eq!(item["ordinal"], 70);
    assert_eq!(item["message"], "Pause this");
}

#[test]
fn unsupported_sessions_cohorts_and_turns_do_not_allocate_or_enqueue() {
    let mut state = state();
    let cmd = command(None);
    let hold = command(Some(true));
    let policy = RuntimePolicy::default();
    let mut ids = IdAllocator::seeded(["event-1"]);
    assert_eq!(
        plan_active_interrupt(input(&state, &cmd, &mut ids, &policy), facts(false)),
        Err(InterruptUnavailable::InterruptUnsupported)
    );
    assert_eq!(
        plan_active_interrupt(
            input(&state, &cmd, &mut ids, &policy),
            ActiveInterrupt {
                live_session_id: "stale-session",
                ..facts(true)
            },
        ),
        Err(InterruptUnavailable::SessionUnavailable)
    );
    assert_eq!(
        plan_active_interrupt(input(&state, &hold, &mut ids, &policy), facts(true)),
        Err(InterruptUnavailable::UnsupportedCohortOrQueue)
    );
    state
        .messages
        .push(json!({"id":"message-1","delegatedCompletion":{"taskIds":["child"]}}));
    assert_eq!(
        plan_active_interrupt(input(&state, &cmd, &mut ids, &policy), facts(true)),
        Err(InterruptUnavailable::UnsupportedCohortOrQueue)
    );
    state.messages.clear();
    state.provider_turns.remove(0);
    assert_eq!(
        plan_active_interrupt(input(&state, &cmd, &mut ids, &policy), facts(true)),
        Err(InterruptUnavailable::RunNotInterruptible)
    );
    assert_eq!(ids.issued(), 0);
}

#[test]
fn deleted_thread_stop_is_receipt_only_without_claiming_rpc() {
    let mut state = state();
    state.thread.as_mut().unwrap()["deletedAt"] = json!(NOW);
    let cmd = ServerCommand::decode_client(&json!({
        "type":"thread.stop", "commandId":"stop-1", "threadId":"thread-1"
    }))
    .unwrap();
    let policy = RuntimePolicy::default();
    let mut ids = IdAllocator::seeded(["event-1"]);
    assert!(
        orch_engine::dispatch::decide(input(&state, &cmd, &mut ids, &policy))
            .unwrap()
            .unwrap()
            .is_receipt_only()
    );
    assert_eq!(ids.issued(), 0);
    state.thread.as_mut().unwrap()["deletedAt"] = serde_json::Value::Null;
    assert!(orch_engine::dispatch::decide(input(&state, &cmd, &mut ids, &policy)).is_none());
    assert!(!orch_engine::owns("orchestration.dispatchCommand"));
    assert!(!orch_engine::owns("orchestration.forceStopThread"));
}

fn preparing_thread() -> ThreadState {
    let mut state = state();
    state.runs[0]["status"] = json!("preparing");
    state.attempts = vec![
        json!({"id":"attempt-1","runId":RUN,"status":"preparing","retained":"attempt metadata"}),
    ];
    state.provider_turns.clear();
    state.turn_items.push(json!({
        "id":"preparation", "type":"command_execution","runId":RUN,
        "input":"Preparing workspace", "status":"running", "ordinal":20,
    }));
    state
}

#[test]
fn pre_provider_interrupt_closes_start_records_and_fences_pending_start() {
    use orch_engine::decide_run::stop::plan_pre_provider_interrupt;
    let state = preparing_thread();
    let cmd = command(None);
    let policy = RuntimePolicy::default();
    let mut ids = IdAllocator::seeded(["1", "2", "3", "4", "5", "6"]);
    let plan = plan_pre_provider_interrupt(input(&state, &cmd, &mut ids, &policy), 21).unwrap();
    let kinds: Vec<_> = plan
        .events
        .iter()
        .map(|event| event.kind.as_str())
        .collect();
    assert_eq!(
        kinds,
        [
            "turn-item.updated",
            "turn-item.updated",
            "turn-item.updated",
            "run-attempt.updated",
            "node.updated",
            "run.updated",
        ]
    );
    let request = &plan.events[0].payload;
    let result = &plan.events[1].payload;
    assert_eq!(request["ordinal"], 21);
    assert_eq!(result["ordinal"], 22);
    assert_eq!(result["parentItemId"], request["id"]);
    assert_eq!(result["providerTurnId"], serde_json::Value::Null);
    assert_eq!(result["message"], "Run interrupted before provider start");
    assert_eq!(
        plan.events[2].payload["output"],
        "Interrupted before provider start"
    );
    assert_eq!(plan.events[3].payload["retained"], "attempt metadata");
    for event in &plan.events[1..] {
        assert_eq!(event.payload["status"], "interrupted");
        assert_eq!(event.payload["completedAt"], NOW);
        assert_eq!(event.to_wire()["providerInstanceId"], "provider-1");
    }
    assert!(plan.effects.is_empty());
    let fence = plan.cancel_unsettled.unwrap();
    assert_eq!(
        fence
            .effect_kinds
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>(),
        ["provider-turn.start", "provider-turn.restart"]
    );
    assert_eq!(
        fence.reason,
        format!("Run {RUN} was interrupted before its provider turn started.")
    );
}

#[test]
fn pre_provider_interrupt_refuses_restarts_competing_runs_and_ordinal_overflow() {
    use orch_engine::decide_run::stop::plan_pre_provider_interrupt;
    let mut state = preparing_thread();
    let cmd = command(None);
    let policy = RuntimePolicy::default();
    let mut ids = IdAllocator::seeded(["event-1"]);
    state.attempts.push(json!({"id":"older","runId":RUN}));
    assert_eq!(
        plan_pre_provider_interrupt(input(&state, &cmd, &mut ids, &policy), 0),
        Err(InterruptUnavailable::RunNotInterruptible)
    );
    state.attempts.pop();
    state.runs.push(json!({"id":"other","status":"starting"}));
    assert_eq!(
        plan_pre_provider_interrupt(input(&state, &cmd, &mut ids, &policy), 0),
        Err(InterruptUnavailable::UnsupportedCohortOrQueue)
    );
    state.runs.pop();
    assert_eq!(
        plan_pre_provider_interrupt(
            input(&state, &cmd, &mut ids, &policy),
            9_007_199_254_740_991
        ),
        Err(InterruptUnavailable::OrdinalOverflow)
    );
    assert_eq!(ids.issued(), 0);
}
