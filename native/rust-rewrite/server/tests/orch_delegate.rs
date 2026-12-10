//! The `delegated_task.*` commands through the pure decider.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decider::{DecideInput, RuntimePolicy},
    delegate,
    errors::Rejection,
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};
use t3_native_server::services::provider_instances::{self, Host};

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

fn policy() -> RuntimePolicy {
    let host = Host {
        home: "/home/capture".into(),
        cwd: "/".into(),
        env: Default::default(),
    };
    RuntimePolicy {
        provider_instances: provider_instances::from_settings_text("{}", &host),
        ..RuntimePolicy::default()
    }
}

fn decide(state: &ThreadState, command: &Value, now: &str) -> Decided {
    let command = ServerCommand::decode_internal(command).unwrap();
    let mut ids = IdAllocator::seeded(
        ["message-uuid".to_owned()]
            .into_iter()
            .chain((1..=20).map(|n| format!("event-{n}"))),
    );
    orch_engine::dispatch::decide(DecideInput {
        state,
        command: &command,
        now: Timestamp::new(now),
        ids: &mut ids,
        policy: &policy(),
    })
    .expect("the slice claims the command")
}

fn without_id(mut event: Value) -> Value {
    event.as_object_mut().unwrap().remove("id");
    event
}

/// The captured events with the wake message's fresh uuid replaced by the one
/// the test seeds.
fn expected_events(events: &[Value]) -> Vec<Value> {
    let mut text = serde_json::to_string(events).unwrap();
    for event in events {
        let id = event["payload"]
            .pointer("/delegatedCompletion/delivery/messageId")
            .and_then(Value::as_str);
        if let Some(uuid) = id
            .filter(|id| id.contains(":ordinal:"))
            .and_then(|id| id.rsplit(':').next())
            .filter(|uuid| uuid.len() == 36)
        {
            text = text.replace(uuid, "message-uuid");
        }
    }
    serde_json::from_str::<Vec<Value>>(&text)
        .unwrap()
        .into_iter()
        .map(without_id)
        .collect()
}

fn unsupported(decided: Decided, label: &str) {
    assert!(
        matches!(decided, Err(Rejection::Unsupported { .. })),
        "{label}: {decided:?}"
    );
}

/// Every case was captured from the original orchestrator by
/// `tools/capture-orch-delegate.mjs`.
#[test]
fn delegated_task_plans_match_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-delegate-capture.json")).unwrap();
    assert_eq!(cases.len(), 35);
    let mut compared = 0;
    for case in cases {
        let label = case["label"].as_str().unwrap();
        let events = case["events"].as_array().unwrap();
        let now = events
            .first()
            .map_or(NOW, |event| event["occurredAt"].as_str().unwrap());
        let decided = decide(&projected(&case["before"]), &case["command"], now);
        // The child's turn and the continuation service's wake are not hosted here.
        if case["offered"] != 0
            || (case["accepted"] == true && case["command"]["type"] == "delegated_task.request")
        {
            unsupported(decided, label);
            continue;
        }
        compared += 1;
        if case["accepted"] == true {
            let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            let planned: Vec<Value> = plan
                .events
                .iter()
                .map(|event| without_id(event.to_wire()))
                .collect();
            assert_eq!(planned, expected_events(events), "{label}");
            assert!(plan.effects.is_empty(), "{label}");
            assert!(case["effects"].as_array().unwrap().is_empty(), "{label}");
        } else if case["error"]["detail"] == "Command produced no domain events." {
            // `execute` refuses an empty plan for this command type.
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
    assert_eq!(compared, 32);
}

#[test]
fn subagent_titles_cut_between_graphemes_at_the_original_lengths() {
    assert_eq!(
        delegate::subagent_thread_title("Parent", None, " \u{3000} ", 3),
        "Parent subagent 3"
    );
    assert_eq!(
        delegate::subagent_thread_title("Parent", Some("  Named  "), "prompt", 1),
        "Named"
    );
    let exact = "x".repeat(72);
    assert_eq!(delegate::subagent_thread_title("P", None, &exact, 1), exact);
    // Each family emoji is eleven UTF-16 units and one cluster.
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
    let prompt = format!("{}{}", "a".repeat(60), family.repeat(2));
    assert_eq!(
        delegate::subagent_thread_title("P", None, &prompt, 1),
        format!("{}...", "a".repeat(60))
    );
}

fn task(extra: Value) -> Value {
    let mut task = json!({
        "id": "task-1", "threadId": "parent", "runId": "run-1", "parentNodeId": "root-1",
        "origin": "app_owned", "createdBy": "agent", "driver": "codex",
        "providerInstanceId": "codex", "providerThreadId": null, "childThreadId": "child-1",
        "nativeTaskRef": null, "prompt": "Do it", "title": "Job", "model": "m",
        "status": "completed", "result": "Done.", "startedAt": NOW, "completedAt": NOW,
        "updatedAt": NOW,
    });
    task.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    task
}

fn parent(run_status: &str, tasks: Vec<Value>) -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id": "parent", "title": "Parent", "providerInstanceId": "codex",
            "archivedAt": null, "deletedAt": null,
        })),
        runs: vec![json!({
            "id": "run-1", "threadId": "parent", "ordinal": 1, "status": run_status,
            "providerInstanceId": "codex", "providerThreadId": "pt-1",
            "rootNodeId": "root-1", "activeAttemptId": null, "userMessageId": "m-1",
            "startedAt": NOW, "completedAt": null,
        })],
        nodes: vec![json!({"id": "root-1", "runId": "run-1", "kind": "root_turn"})],
        provider_threads: vec![json!({"id": "pt-1", "driver": "codex"})],
        subagents: tasks,
        ..ThreadState::default()
    }
}

fn dispatch_detail(decided: Decided) -> String {
    let rejection = decided.unwrap_err();
    assert_eq!(rejection.tag(), "OrchestratorDispatchError");
    rejection.user_facing_detail().unwrap()
}

#[test]
fn a_parent_stopping_refuses_new_tasks() {
    let mut state = parent("running", Vec::new());
    state.turn_items.push(json!({
        "id": "stop-1", "type": "run_interrupt_request", "runId": "run-1", "status": "pending",
    }));
    for command in [
        json!({"type": "delegated_task.request", "commandId": "c", "parentThreadId": "parent",
               "parentRunId": "run-1", "parentNodeId": "root-1", "task": "Do it",
               "modelSelection": {"instanceId": "codex", "model": "m"},
               "runtimeMode": "full-access", "interactionMode": "default",
               "createdBy": "agent", "creationSource": "mcp"}),
        json!({"type": "delegated_task.remote.request", "commandId": "c",
               "parentThreadId": "parent", "parentRunId": "run-1", "parentNodeId": "root-1",
               "task": "Do it", "driver": "codex",
               "modelSelection": {"instanceId": "codex", "model": "m"},
               "remoteChild": {"environmentId": "e", "threadId": "t", "label": "L"}}),
    ] {
        assert_eq!(
            dispatch_detail(decide(&state, &command, NOW)),
            "Parent run run-1 is stopping."
        );
    }
}

#[test]
fn a_wake_on_a_run_with_a_provider_thread_is_not_committed_here() {
    let state = parent(
        "completed",
        vec![task(
            json!({"completionDelivery": {"state": "pending", "observedByRunId": null}}),
        )],
    );
    let ack = json!({"type": "delegated_task.completion-delivery.acknowledge", "commandId": "c",
                     "parentThreadId": "parent", "taskId": "task-1", "observedByRunId": null});
    unsupported(decide(&state, &ack, NOW), "offered");

    let mut quiet = state.clone();
    quiet.provider_threads.clear();
    let plan = decide(&quiet, &ack, NOW).unwrap();
    let kinds: Vec<_> = plan
        .events
        .iter()
        .map(|event| event.kind.as_str())
        .collect();
    assert_eq!(kinds, ["subagent.updated", "run.updated"]);
    assert_eq!(
        plan.events[1].payload["delegatedCompletion"],
        json!({"disposition": "open", "nextGeneration": 2, "delivery": {
            "generation": 1, "messageId": "message:thread:parent:ordinal:1:message-uuid",
            "taskIds": ["task-1"]}})
    );
    assert_eq!(
        plan.update_delegated_completion_only_run_id
            .as_ref()
            .map(|run| run.as_str()),
        Some("run-1")
    );
}

#[test]
fn a_wake_detail_inlines_results_until_the_byte_budget_runs_out() {
    let long = "é".repeat(8_000);
    let tasks = vec![
        task(json!({"id": "task-1", "result": long, "completionDelivery": {"state": "claimed"}})),
        task(json!({"id": "task-2", "title": null, "childThreadId": null,
                    "completionDelivery": {"state": "claimed"}})),
        task(json!({"id": "task-3", "completionDelivery": {"state": "claimed"}})),
    ];
    let mut state = parent("starting", tasks);
    state.runs[0]["delegatedCompletion"] = json!({"disposition": "open", "nextGeneration": 2,
        "delivery": {"generation": 1, "messageId": "wake", "taskIds": ["task-3", "task-1", "task-2"]}});
    state.runs.push(
        json!({"id": "run-2", "threadId": "parent", "ordinal": 2, "status": "queued",
        "providerInstanceId": "codex", "rootNodeId": "root-2", "userMessageId": "wake"}),
    );
    state
        .messages
        .push(json!({"id": "wake", "role": "user", "runId": "run-2", "text": "old"}));
    let dispose = json!({"type": "delegated_task.completion-delivery.dispose", "commandId": "c",
                         "parentThreadId": "parent", "taskId": "task-3"});
    let plan = decide(&state, &dispose, NOW).unwrap();
    let message = &plan.events[2].payload;
    let text = message["text"].as_str().unwrap();
    // The first result takes 16 000 bytes of the budget alone, so it is not inlined.
    assert!(text.starts_with(
        "Delegated task task-1 (Job) in child thread child-1 [completed]. Use task_status"
    ));
    assert!(text.ends_with("Delegated task task-2 [completed]:\nDone."));
    assert_eq!(
        message["delegatedCompletion"]["taskIds"],
        json!(["task-1", "task-2"])
    );
}
