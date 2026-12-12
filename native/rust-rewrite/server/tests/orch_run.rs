use serde_json::json;
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decide_run::stop::{ActiveInterrupt, InterruptUnavailable, plan_active_interrupt},
    decider::{DecideInput, RuntimePolicy},
    errors::Rejection,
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
    // A live provider turn needs the runtime, so the stop is refused unrecorded.
    assert!(matches!(
        orch_engine::dispatch::decide(input(&state, &cmd, &mut ids, &policy)),
        Some(Err(Rejection::Unsupported { .. }))
    ));
    assert!(orch_engine::owns("orchestration.dispatchCommand"));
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

use orch_engine::plan::{Decided, Plan};
use serde_json::Value;

fn decide_with(state: &ThreadState, command: &Value) -> Decided {
    let command = ServerCommand::decode_internal(command).unwrap();
    let policy = RuntimePolicy::default();
    let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
    orch_engine::dispatch::decide(input(state, &command, &mut ids, &policy))
        .expect("the run-control and queue slices decide this command")
}

fn accepted(state: &ThreadState, command: &Value) -> Plan {
    decide_with(state, command).expect("the command is accepted")
}

fn unported(state: &ThreadState, command: &Value) -> bool {
    matches!(
        decide_with(state, command),
        Err(Rejection::Unsupported { .. })
    )
}

fn refused(state: &ThreadState, command: &Value) -> bool {
    match decide_with(state, command) {
        Err(Rejection::Caused { rejection, .. }) => {
            matches!(*rejection, Rejection::Dispatch { .. })
        }
        other => matches!(other, Err(Rejection::Dispatch { .. })),
    }
}

fn kinds(plan: &Plan) -> Vec<&str> {
    plan.events
        .iter()
        .map(|event| event.kind.as_str())
        .collect()
}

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

fn without_id(mut event: Value) -> Value {
    event.as_object_mut().unwrap().remove("id");
    event
}

/// Every plan here was captured from the original orchestrator by
/// `tools/capture-orch-run.mjs`.
#[test]
fn run_control_plans_match_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-run-capture.json")).unwrap();
    assert_eq!(cases.len(), 6);
    for case in cases {
        let label = case["label"].as_str().unwrap();
        assert_eq!(case["accepted"], true, "{label}");
        let state = projected(&case["before"]);
        let command = ServerCommand::decode_internal(&case["command"]).unwrap();
        let now = case["events"]
            .get(0)
            .map_or(NOW, |event| event["occurredAt"].as_str().unwrap());
        let policy = RuntimePolicy::default();
        let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
        let plan = orch_engine::dispatch::decide(DecideInput {
            state: &state,
            command: &command,
            now: Timestamp::new(now),
            ids: &mut ids,
            policy: &policy,
        })
        .unwrap()
        .unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
        let expected: Vec<Value> = case["events"]
            .as_array()
            .unwrap()
            .iter()
            .cloned()
            .map(without_id)
            .collect();
        let planned: Vec<Value> = plan
            .events
            .iter()
            .map(|event| without_id(event.to_wire()))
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
        let cancelled: Vec<&str> = plan
            .cancel_unsettled
            .iter()
            .flat_map(|cancel| cancel.effect_kinds.iter().map(|kind| kind.as_str()))
            .filter(|kind| *kind == "provider-turn.start")
            .collect();
        assert_eq!(
            json!(cancelled),
            case["cancelledEffectTypes"],
            "{label}: the pending start is cancelled"
        );
    }
}

fn idle_thread() -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id": "thread-1", "archivedAt": null, "deletedAt": null, "worktreePath": null,
            "providerInstanceId": "provider-1", "activeProviderThreadId": null,
        })),
        runs: vec![json!({
            "id": "run-1", "status": "completed", "ordinal": 1, "rootNodeId": "root-1",
            "providerThreadId": "provider-thread-1", "activeAttemptId": "attempt-1",
            "providerInstanceId": "provider-1", "userMessageId": "message-1",
            "startedAt": NOW, "completedAt": NOW,
        })],
        nodes: vec![json!({"id": "root-1", "runId": "run-1", "status": "completed"})],
        attempts: vec![json!({"id": "attempt-1", "runId": "run-1", "status": "completed"})],
        provider_threads: vec![json!({
            "id": "provider-thread-1", "providerSessionId": null, "status": "active",
            "lastRunOrdinal": 1, "driver": "codex", "providerInstanceId": "provider-1",
            "pendingBackgroundTasks": [],
        })],
        provider_turns: vec![json!({
            "id": "turn-1", "providerThreadId": "provider-thread-1",
            "runAttemptId": "attempt-1", "status": "completed",
        })],
        messages: vec![json!({"id": "message-1", "role": "user", "runId": "run-1"})],
        turn_items: vec![json!({"id": "user-1", "ordinal": 4, "type": "user_message"})],
        ..ThreadState::default()
    }
}

fn cmd(kind: &str, extra: Value) -> Value {
    let mut command = json!({"type": kind, "commandId": "command-1", "threadId": "thread-1"});
    command
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    command
}

#[test]
fn run_interrupt_refuses_a_settled_run_unless_force_stop_allows_it() {
    let state = idle_thread();
    let interrupt = cmd("run.interrupt", json!({"runId": "run-1"}));
    assert!(refused(&state, &interrupt));
    let forced = cmd(
        "run.interrupt",
        json!({"runId": "run-1", "allowAlreadySettled": true}),
    );
    assert!(accepted(&state, &forced).is_receipt_only());
    assert!(refused(
        &state,
        &cmd("run.interrupt", json!({"runId": "gone"}))
    ));
}

#[test]
fn stop_refuses_as_unported_where_the_provider_runtime_must_act() {
    let mut state = idle_thread();
    state.runs[0]["status"] = json!("running");
    state.provider_turns[0]["status"] = json!("running");
    let interrupt = cmd("run.interrupt", json!({"runId": "run-1"}));
    assert!(unported(&state, &interrupt));
    assert!(unported(&state, &cmd("thread.stop", json!({}))));

    let mut state = idle_thread();
    state.subagents.push(json!({
        "id": "task-1", "origin": "app_owned", "childThreadId": "child-1",
        "runId": "run-1", "status": "running",
    }));
    assert!(unported(&state, &cmd("thread.stop", json!({}))));
}

#[test]
fn thread_stop_cancels_pending_link_and_keeps_secrets_for_interrupts() {
    let mut state = idle_thread();
    state.turn_items.push(json!({
        "id": "link-1", "type": "link_request", "status": "waiting", "linkStatus": "pending",
        "runId": "run-1", "nodeId": "root-1", "ordinal": 5,
    }));
    let plan = accepted(&state, &cmd("thread.stop", json!({"reason": "Enough"})));
    assert_eq!(kinds(&plan), ["turn-item.updated", "turn-item.updated"]);
    let mark = &plan.events[0].payload;
    assert_eq!(mark["type"], "run_interrupt_request");
    assert_eq!(mark["message"], "Enough");
    assert_eq!(mark["ordinal"], 6);
    let link = &plan.events[1].payload;
    assert_eq!(link["linkStatus"], "cancelled");
    assert_eq!(link["status"], "cancelled");
    assert!(plan.effects.is_empty());

    // Stop already reached the run, so it is not marked again.
    state.turn_items.push(mark.clone());
    let again = accepted(&state, &cmd("thread.stop", json!({})));
    assert_eq!(kinds(&again), ["turn-item.updated"]);
}

#[test]
fn subagent_stop_follows_the_original_guards() {
    let mut state = idle_thread();
    let stop = cmd(
        "subagent.stop",
        json!({"runId": "run-1", "subagentId": "native-1"}),
    );
    assert!(refused(&state, &stop));
    state.subagents.push(json!({
        "id": "native-1", "runId": "run-1", "origin": "provider_native",
        "driver": "claudeAgent", "providerInstanceId": "provider-1", "status": "completed",
        "nativeTaskRef": {"driver": "claudeAgent", "nativeId": "task", "strength": "strong"},
    }));
    assert!(accepted(&state, &stop).is_receipt_only());
    state.subagents[0]["status"] = json!("running");
    // No live session owns the task.
    assert!(refused(&state, &stop));
    state.provider_threads[0]["providerSessionId"] = json!("session-1");
    state.provider_threads[0]["driver"] = json!("claudeAgent");
    assert!(unported(&state, &stop));
}

#[test]
fn an_unanswered_interrupt_is_flagged_once() {
    let mut state = idle_thread();
    let flag = cmd(
        "thread.interrupt.unresponsive",
        json!({"providerThreadId": "provider-thread-1", "providerTurnId": "turn-1"}),
    );
    assert!(accepted(&state, &flag).is_receipt_only());
    state.turn_items.push(json!({
        "id": "request-1", "type": "run_interrupt_request", "status": "completed",
        "runId": "run-1", "nodeId": "root-1", "ordinal": 5,
    }));
    let plan = accepted(&state, &flag);
    assert_eq!(kinds(&plan), ["turn-item.updated"]);
    assert_eq!(plan.events[0].payload["unresponsiveAt"], NOW);
    assert_eq!(plan.events[0].to_wire()["providerInstanceId"], "provider-1");
    state.turn_items[1]["unresponsiveAt"] = json!(NOW);
    assert!(accepted(&state, &flag).is_receipt_only());
}

#[test]
fn background_work_of_a_settled_run_is_ended() {
    let mut state = idle_thread();
    state.runs[0]["status"] = json!("interrupted");
    state.turn_items.push(json!({
        "id": "command-1", "type": "command_execution", "status": "running",
        "runId": "run-1", "nodeId": "root-1", "providerThreadId": "provider-thread-1",
        "ordinal": 5,
    }));
    state.provider_threads[0]["pendingBackgroundTasks"] = json!([{"taskId": "bg-1"}]);
    let settle = cmd(
        "thread.background-work.settle",
        json!({"providerThreadId": "provider-thread-1", "providerTurnId": "turn-1"}),
    );
    let plan = accepted(&state, &settle);
    assert_eq!(
        kinds(&plan),
        ["turn-item.updated", "provider-thread.updated"]
    );
    assert_eq!(plan.events[0].payload["status"], "interrupted");
    assert_eq!(plan.events[1].payload["status"], "idle");
    assert_eq!(plan.events[1].payload["pendingBackgroundTasks"], json!([]));
    assert_eq!(plan.events[1].to_wire()["driver"], "codex");

    state.provider_threads[0]["providerSessionId"] = json!("session-1");
    assert!(unported(&state, &settle));
    state.runs[0]["status"] = json!("running");
    assert!(unported(&state, &settle));
}

#[test]
fn run_output_is_accepted_while_owed() {
    let mut state = idle_thread();
    let submit = cmd(
        "run.output.submit",
        json!({"runId": "run-1", "value": {"answer": 42}}),
    );
    assert!(refused(&state, &submit));
    state.runs[0]["outputSchema"] = json!({"type": "object"});
    let plan = accepted(&state, &submit);
    assert_eq!(kinds(&plan), ["run.output-submitted"]);
    assert_eq!(
        plan.events[0].payload,
        json!({"runId": "run-1", "output": {"value": {"answer": 42}, "submittedAt": NOW}})
    );
    state.runs[0]["output"] = json!({"value": 1, "submittedAt": NOW});
    assert!(refused(&state, &submit));
}

#[test]
fn dismissing_a_message_question_cancels_it_without_a_reply() {
    let mut state = idle_thread();
    state
        .nodes
        .push(json!({"id": "ask-1", "runId": "run-1", "status": "waiting"}));
    state.runtime_requests.push(json!({
        "id": "request-1", "nodeId": "ask-1", "kind": "user_input", "status": "pending",
        "responseCapability": {"type": "message"},
    }));
    state.turn_items.push(json!({
        "id": "ask-item", "type": "user_input_request", "requestId": "request-1",
        "nodeId": "ask-1", "runId": "run-1", "status": "waiting", "ordinal": 5,
    }));
    let dismiss = cmd(
        "thread.user-input.dismiss",
        json!({"requestId": "request-1"}),
    );
    let plan = accepted(&state, &dismiss);
    assert_eq!(
        kinds(&plan),
        [
            "runtime-request.updated",
            "node.updated",
            "turn-item.updated"
        ]
    );
    assert_eq!(plan.events[0].payload["decision"], "cancel");
    assert_eq!(plan.events[0].payload["status"], "resolved");
    assert_eq!(plan.events[0].to_wire()["runId"], "run-1");
    assert_eq!(plan.events[1].payload["status"], "cancelled");
    assert_eq!(plan.events[2].payload["status"], "cancelled");
    assert!(plan.effects.is_empty());

    state.runtime_requests[0]["responseCapability"] = json!({"type": "live"});
    assert!(refused(&state, &dismiss));
    state.runtime_requests[0]["status"] = json!("resolved");
    assert!(refused(&state, &dismiss));
}

#[test]
fn queue_commands_refuse_before_the_unported_drain() {
    let mut state = idle_thread();
    let resume = cmd("queue.resume", json!({}));
    assert_eq!(
        kinds(&accepted(&state, &resume)),
        ["thread.metadata-updated"]
    );
    state.runs.push(json!({
        "id": "run-2", "status": "queued", "ordinal": 2, "userMessageId": "message-2",
        "rootNodeId": "root-2", "activeAttemptId": "attempt-2", "providerInstanceId": "provider-1",
    }));
    state
        .messages
        .push(json!({"id": "message-2", "role": "user", "runId": "run-2"}));
    assert!(unported(&state, &resume));
    let start = cmd("queued-run.start", json!({"runId": "run-2"}));
    assert!(unported(&state, &start));
    assert!(refused(
        &state,
        &cmd("queued-run.start", json!({"runId": "run-1"}))
    ));

    let promote = cmd(
        "queued-message.promote-to-steer",
        json!({"queuedRunId": "run-2", "targetRunId": "run-1"}),
    );
    // The queued run has no root node or attempt yet.
    assert!(refused(&state, &promote));
    state.nodes.push(json!({"id": "root-2", "runId": "run-2"}));
    state
        .attempts
        .push(json!({"id": "attempt-2", "runId": "run-2"}));
    assert!(unported(&state, &promote));
    state.messages[1]["notification"] = json!({"source": {"kind": "monitor"}});
    assert!(refused(&state, &promote));
    assert!(refused(&state, &start));

    state.thread.as_mut().unwrap()["archivedAt"] = json!(NOW);
    assert!(refused(&state, &resume));
}

#[test]
fn notification_acceptance_waits_for_the_delivery_port() {
    let mut state = idle_thread();
    let accept = cmd(
        "notification.delivery.accept",
        json!({"messageId": "message-1"}),
    );
    assert_eq!(
        kinds(&accept_plan(&state, &accept)),
        ["thread.metadata-updated"]
    );
    state.runs[0]["delegatedCompletion"] = json!({
        "disposition": "open", "nextGeneration": 2,
        "delivery": {"generation": 1, "messageId": "message-1", "taskIds": []},
    });
    assert!(unported(&state, &accept));
    state.thread = None;
    assert!(matches!(
        decide_with(&state, &accept),
        Err(Rejection::Projection { .. })
    ));
}

fn accept_plan(state: &ThreadState, command: &Value) -> Plan {
    accepted(state, command)
}

#[test]
fn promote_text_requires_a_bound_active_turn_and_moves_the_existing_message() {
    let mut state = state();
    state.thread =
        Some(json!({"id":"thread-1","archivedAt":null,"deletedAt":null,"activeRunId":RUN}));
    let model = json!({"instanceId":"provider-1","model":"test"});
    state.runs[0]["modelSelection"] = model.clone();
    state.runs.push(
        json!({"id":"queued","status":"queued","ordinal":2,"queuePosition":1,
        "userMessageId":"second","providerInstanceId":"provider-1","modelSelection":model,
        "rootNodeId":"queued-node","activeAttemptId":"queued-attempt"}),
    );
    state.messages = vec![
        json!({"id":"message-1","role":"user","text":"first"}),
        json!({"id":"second","role":"user","text":"also check tests","attachments":[],"runId":"queued",
            "threadId":"thread-1","createdBy":"user","creationSource":"composer"}),
    ];
    state
        .nodes
        .push(json!({"id":"queued-node","runId":"queued"}));
    state
        .attempts
        .push(json!({"id":"queued-attempt","runId":"queued"}));
    let command = ServerCommand::decode_client(&json!({"type":"queued-message.promote-to-steer",
        "threadId":"thread-1","commandId":"c","queuedRunId":"queued","targetRunId":RUN}))
    .unwrap();
    let mut policy = RuntimePolicy::default();
    let decide = |state: &ThreadState, policy: &RuntimePolicy| {
        let mut ids = IdAllocator::seeded((1..=5).map(|i| format!("event-{i}")));
        orch_engine::dispatch::decide(input(state, &command, &mut ids, policy)).unwrap()
    };
    assert!(decide(&state, &policy).is_err());
    policy
        .acp_sessions
        .push(("session-1".into(), "provider-thread-1".into()));
    let plan = decide(&state, &policy).unwrap();
    assert_eq!(
        kinds(&plan),
        [
            "run.updated",
            "run-attempt.updated",
            "node.updated",
            "message.updated",
            "turn-item.updated"
        ]
    );
    assert_eq!(plan.events[0].payload["status"], "cancelled");
    assert_eq!(plan.events[3].payload["id"], "second");
    assert_eq!(plan.events[3].payload["runId"], RUN);
    assert_eq!(
        plan.events[4].payload["inputIntent"],
        "promoted_queued_to_steer"
    );
    assert_eq!(plan.events[4].payload["ordinal"], 15);
    assert_eq!(plan.effects.len(), 1);
    assert_eq!(
        plan.effects[0].request.to_wire(),
        json!({"type":"provider-turn.steer",
        "providerSessionId":"session-1","providerThreadId":"provider-thread-1",
        "providerTurnId":"turn-1","messageId":"second","steerFollowUpAfterRunOrdinal":2})
    );
    state.runs[1]["freshContext"] = json!(true);
    assert!(decide(&state, &policy).is_err());
    state.runs[1]["freshContext"] = json!(false);
    state.provider_turns[0]["status"] = json!("completed");
    assert!(decide(&state, &policy).is_err());
}
