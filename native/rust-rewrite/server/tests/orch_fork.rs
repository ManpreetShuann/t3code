//! `thread.fork`, `thread.merge_back`, `checkpoint.rollback` and
//! `checkpoint.rollback.fail` through the pure decider.

use serde_json::{Map, Value, json};
use t3_native_server::services::orch_engine::{
    self, checkpoint,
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

fn decide(
    state: &ThreadState,
    source: Option<ThreadState>,
    command: &Value,
    now: &str,
    groups: bool,
) -> Decided {
    let command = ServerCommand::decode_internal(command).unwrap();
    let policy = RuntimePolicy {
        thread_groups_enabled: groups,
        fork_source: source,
        ..RuntimePolicy::default()
    };
    let mut ids = IdAllocator::seeded(
        ["transfer-uuid", "group-uuid"]
            .into_iter()
            .map(str::to_owned)
            .chain((1..=20).map(|n| format!("event-{n}"))),
    );
    orch_engine::dispatch::decide(DecideInput {
        state,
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

/// The captured events with the original's fresh uuids replaced by the ones
/// the test seeds: the new transfer's suffix, and a group made for the source.
fn expected_events(events: &[Value]) -> Vec<Value> {
    let mut text = serde_json::to_string(events).unwrap();
    for event in events {
        if event["type"] == "context-transfer.created" {
            let id = event["payload"]["id"].as_str().unwrap();
            let uuid = id.rsplit(':').next().unwrap();
            text = text.replace(uuid, "transfer-uuid");
        }
        if event["type"] == "thread.tags-updated" {
            let group = event["payload"]["group"]["id"].as_str().unwrap();
            text = text.replace(group, "group-uuid");
        }
    }
    serde_json::from_str::<Vec<Value>>(&text)
        .unwrap()
        .into_iter()
        .map(without_id)
        .collect()
}

/// Every case was captured from the original orchestrator by
/// `tools/capture-orch-fork.mjs`, with Thread groups on.
#[test]
fn fork_merge_back_and_rollback_plans_match_the_original_capture() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-fork-capture.json")).unwrap();
    assert_eq!(cases.len(), 12);
    for case in cases {
        let label = case["label"].as_str().unwrap();
        let events = case["events"].as_array().unwrap();
        let now = events
            .first()
            .map_or(NOW, |event| event["occurredAt"].as_str().unwrap());
        let source = (!case["source"].is_null()).then(|| projected(&case["source"]));
        let decided = decide(
            &projected(&case["before"]),
            source,
            &case["command"],
            now,
            true,
        );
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

fn source_thread() -> Value {
    json!({
        "id": "parent", "title": "Parent", "providerInstanceId": "codex",
        "modelSelection": {"instanceId": "codex", "model": "m"},
        "runtimeMode": "full-access", "interactionMode": "default",
        "worktreePath": null, "deletedAt": null, "archivedAt": null,
        "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "parent"},
        "pullRequests": [{"url": "https://example.com/pr/1", "watch": {"since": NOW}}],
    })
}

fn fork_command(extra: Value) -> Value {
    let mut command = json!({
        "type": "thread.fork", "commandId": "fork-1", "sourceThreadId": "parent",
        "targetThreadId": "child", "sourcePoint": {"type": "run", "runId": "run-1"},
        "createdBy": "user", "creationSource": "web",
    });
    command
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    command
}

fn completed_source() -> ThreadState {
    ThreadState {
        thread: Some(source_thread()),
        runs: vec![json!({
            "id": "run-1", "ordinal": 1, "status": "completed", "checkpointId": "checkpoint-1",
            "providerInstanceId": "codex", "providerThreadId": "pt-1", "activeAttemptId": "attempt-1",
        })],
        provider_threads: vec![json!({
            "id": "pt-1", "nativeThreadRef": {"id": "native-1", "strength": "strong"},
        })],
        provider_turns: vec![
            json!({"id": "turn-1", "runAttemptId": "attempt-1", "ordinal": 1,
                   "nativeTurnRef": {"id": "native-turn-1"}, "tokenUsage": {"total": 3}}),
            json!({"id": "turn-2", "runAttemptId": "attempt-1", "ordinal": 2,
                   "nativeTurnRef": {"id": "native-turn-2"}, "tokenUsage": {"total": 9}}),
        ],
        ..ThreadState::default()
    }
}

#[test]
fn a_native_fork_keeps_token_usage_and_drops_the_source_watch() {
    let plan = decide(
        &ThreadState::default(),
        Some(completed_source()),
        &fork_command(json!({"sourcePoint": {"type": "latest_stable"}})),
        NOW,
        false,
    )
    .unwrap();
    assert_eq!(plan.events.len(), 2, "no group while Thread groups is off");
    let thread = &plan.events[0].payload;
    assert_eq!(thread["title"], "Parent fork");
    assert_eq!(
        thread["pullRequests"],
        json!([{"url": "https://example.com/pr/1"}])
    );
    assert!(thread.get("group").is_none());
    let transfer = &plan.events[1].payload;
    assert_eq!(
        transfer["id"],
        "context-transfer:type:fork:source-thread:parent:target-thread:child:transfer-uuid"
    );
    assert_eq!(transfer["error"], Value::Null);
    assert_eq!(transfer["sourceTokenUsage"], json!({"total": 9}));
    assert_eq!(
        transfer["sourcePoint"],
        json!({"threadId": "parent", "runId": "run-1", "checkpointId": "checkpoint-1",
               "providerThreadRef": {"id": "native-1", "strength": "strong"},
               "providerTurnRef": {"id": "native-turn-2"}})
    );
}

#[test]
fn a_fork_joins_its_source_group_and_names_a_new_one_from_the_title() {
    let mut grouped = completed_source();
    grouped.thread.as_mut().unwrap()["group"] = json!({"id": "g", "name": "Existing"});
    let plan = decide(
        &ThreadState::default(),
        Some(grouped),
        &fork_command(json!({})),
        NOW,
        true,
    )
    .unwrap();
    assert_eq!(plan.events.len(), 2, "the source is already grouped");
    assert_eq!(
        plan.events[0].payload["group"],
        json!({"id": "g", "name": "Existing"})
    );

    let mut long = completed_source();
    long.thread.as_mut().unwrap()["title"] =
        json!(format!(" \u{feff}{}\u{7f}\u{3000}tail", "é".repeat(79)));
    let plan = decide(
        &ThreadState::default(),
        Some(long),
        &fork_command(json!({})),
        NOW,
        true,
    )
    .unwrap();
    assert_eq!(plan.events[1].kind.as_str(), "thread.tags-updated");
    assert_eq!(plan.events[1].thread_id().as_str(), "parent");
    assert_eq!(
        plan.events[1].payload["group"],
        json!({"id": "group-uuid", "name": "é".repeat(79)})
    );
}

fn dispatch_detail(decided: Decided) -> String {
    let rejection = decided.unwrap_err();
    assert_eq!(rejection.tag(), "OrchestratorDispatchError");
    rejection.user_facing_detail().unwrap()
}

#[test]
fn fork_refusals_follow_the_original_order() {
    let mut deleted = completed_source();
    deleted.thread.as_mut().unwrap()["deletedAt"] = json!(NOW);
    assert_eq!(
        dispatch_detail(decide(
            &ThreadState::default(),
            Some(deleted),
            &fork_command(json!({})),
            NOW,
            false
        )),
        "Thread parent was deleted."
    );
    let missing = decide(
        &ThreadState::default(),
        None,
        &fork_command(json!({})),
        NOW,
        false,
    );
    assert_eq!(missing.unwrap_err().tag(), "OrchestratorProjectionError");

    let mut preparing = completed_source();
    preparing.runs = vec![json!({
        "id": "run-1", "ordinal": 1, "status": "preparing", "startedAt": null,
        "workspacePreparation": {"type": "worktree"},
    })];
    assert_eq!(
        dispatch_detail(decide(
            &ThreadState::default(),
            Some(preparing),
            &fork_command(json!({"sideChat": true})),
            NOW,
            false
        )),
        "Thread parent has no worktree yet. Start the side chat once its worktree is set up."
    );

    let mut subagent = completed_source();
    subagent.thread.as_mut().unwrap()["lineage"]["relationshipToParent"] = json!("subagent");
    assert_eq!(
        dispatch_detail(decide(
            &ThreadState::default(),
            Some(subagent),
            &fork_command(json!({"sideChat": true})),
            NOW,
            false
        )),
        "A subagent cannot start a side chat."
    );
}

fn merge_command() -> Value {
    json!({
        "type": "thread.merge_back", "commandId": "merge-1", "sourceThreadId": "child",
        "targetThreadId": "parent", "sourcePoint": {"type": "run", "runId": "child-run"},
        "createdBy": "user", "creationSource": "web",
    })
}

fn fork_child() -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id": "child", "deletedAt": null, "runtimeMode": "full-access",
            "interactionMode": "default",
            "lineage": {"parentThreadId": "parent", "relationshipToParent": "fork", "rootThreadId": "parent"},
        })),
        runs: vec![json!({"id": "child-run", "ordinal": 1, "status": "waiting",
                          "providerInstanceId": "claude", "providerThreadId": null})],
        context_transfers: vec![
            json!({"id": "fork-t", "type": "fork", "sourceThreadId": "parent",
                                       "targetThreadId": "child", "sourcePoint": {"threadId": "parent"}}),
        ],
        ..ThreadState::default()
    }
}

#[test]
fn merge_back_refuses_a_target_holding_another_threads_context() {
    let target = ThreadState {
        thread: Some(source_thread()),
        context_transfers: vec![
            json!({"id": "other", "type": "merge_back", "status": "pending",
                                       "sourceThreadId": "elsewhere", "targetThreadId": "parent"}),
        ],
        ..ThreadState::default()
    };
    assert_eq!(
        dispatch_detail(decide(
            &target,
            Some(fork_child()),
            &merge_command(),
            NOW,
            false
        )),
        "Thread parent already has pending context from another side chat or fork. Send a message there first."
    );
    let plan = decide(
        &ThreadState {
            thread: Some(source_thread()),
            ..ThreadState::default()
        },
        Some(fork_child()),
        &merge_command(),
        NOW,
        false,
    )
    .unwrap();
    let transfer = &plan.events[0].payload;
    assert_eq!(transfer["basePoint"], json!({"threadId": "parent"}));
    assert_eq!(
        transfer["error"],
        "Source merge-back run has no provider thread."
    );
    assert_eq!(
        plan.events[0]
            .base
            .provider_instance_id
            .as_ref()
            .unwrap()
            .as_str(),
        "claude"
    );
}

fn rollback_thread(worktree: Value) -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id": "thread-1", "deletedAt": null, "providerInstanceId": "codex",
            "modelSelection": {"instanceId": "codex", "model": "m"},
            "activeProviderThreadId": "pt-1", "worktreePath": worktree,
            "rollbackRequestId": null,
        })),
        runs: vec![json!({"id": "run-1", "ordinal": 1, "status": "completed",
                          "activeAttemptId": "attempt-1"})],
        provider_threads: vec![json!({"id": "pt-1", "providerSessionId": "session-1"})],
        provider_turns: vec![
            json!({"id": "turn-1", "runAttemptId": "attempt-1", "ordinal": 1,
                                    "providerThreadId": "pt-1"}),
        ],
        checkpoint_scopes: vec![json!({"id": "scope-1", "kind": "root_run"})],
        checkpoints: vec![
            json!({"id": "checkpoint-1", "scopeId": "scope-1", "runId": "run-1",
                                 "appRunOrdinal": 1, "ordinalWithinScope": 1, "status": "ready"}),
        ],
        ..ThreadState::default()
    }
}

fn rollback_command(restore_files: Option<bool>) -> Value {
    let mut command = json!({"type": "checkpoint.rollback", "commandId": "rollback-1",
                             "threadId": "thread-1", "scopeId": "scope-1",
                             "checkpointId": "checkpoint-1"});
    if let Some(restore) = restore_files {
        command["restoreFiles"] = json!(restore);
    }
    command
}

fn capabilities(rollback_snapshot: bool) -> Map<String, Value> {
    json!({
        "threads": {"canRollbackThread": true},
        "checkpointing": {"providerCanRollbackConversation": true,
                          "providerRollbackReturnsSnapshot": rollback_snapshot},
        "context": {"canConsumeHandoffSummaries": false},
    })
    .as_object()
    .cloned()
    .unwrap()
}

fn rollback_with(
    state: &ThreadState,
    command: &Value,
    capabilities: Option<&Map<String, Value>>,
) -> Decided {
    let command = ServerCommand::decode_client(command).unwrap();
    let mut ids = IdAllocator::seeded((1..=5).map(|n| format!("event-{n}")));
    checkpoint::rollback(
        DecideInput {
            state,
            command: &command,
            now: Timestamp::new(NOW),
            ids: &mut ids,
            policy: &RuntimePolicy::default(),
        },
        capabilities,
    )
}

#[test]
fn a_conversation_rollback_requests_the_provider_rollback() {
    let state = rollback_thread(Value::Null);
    let caps = capabilities(true);
    let plan = rollback_with(&state, &rollback_command(Some(false)), Some(&caps)).unwrap();
    let kinds: Vec<_> = plan
        .events
        .iter()
        .map(|event| event.kind.as_str())
        .collect();
    assert_eq!(
        kinds,
        ["thread.metadata-updated", "checkpoint.rollback-requested"]
    );
    assert_eq!(plan.events[0].payload["rollbackRequestId"], "rollback-1");
    assert_eq!(plan.events[0].payload["updatedAt"], NOW);
    assert_eq!(
        plan.events[1].payload,
        json!({"scopeId": "scope-1", "checkpointId": "checkpoint-1", "requestedAt": NOW})
    );
    assert_eq!(plan.effects.len(), 1);
    assert_eq!(
        plan.effects[0].id.as_str(),
        "effect:rollback-1:provider-thread.rollback:pt-1:checkpoint-1"
    );
    assert_eq!(
        plan.effects[0].request.to_wire(),
        json!({"type": "provider-thread.rollback", "restoreFiles": false,
               "providerThreadId": "pt-1", "checkpointId": "checkpoint-1", "scopeId": "scope-1"})
    );
}

#[test]
fn rollback_refusals_and_unported_seams() {
    let unported = |decided: Decided| {
        assert!(matches!(
            decided.unwrap_err(),
            Rejection::Unsupported { .. }
        ));
    };
    let caps = capabilities(true);
    // No provider runtime hosted here, so no capabilities to check.
    unported(
        orch_engine::dispatch::decide(DecideInput {
            state: &rollback_thread(Value::Null),
            command: &ServerCommand::decode_client(&rollback_command(Some(false))).unwrap(),
            now: Timestamp::new(NOW),
            ids: &mut IdAllocator::seeded(["event-1"]),
            policy: &RuntimePolicy::default(),
        })
        .unwrap(),
    );
    // A file restore into a worktree reads task folders on disk.
    unported(rollback_with(
        &rollback_thread(json!("/work/tree")),
        &rollback_command(None),
        Some(&caps),
    ));
    assert_eq!(
        dispatch_detail(rollback_with(
            &rollback_thread(Value::Null),
            &rollback_command(None),
            Some(&caps)
        )),
        checkpoint::SHARED_WORKSPACE_RESTORE_MESSAGE
    );
    assert_eq!(
        dispatch_detail(rollback_with(
            &rollback_thread(Value::Null),
            &rollback_command(Some(false)),
            Some(&capabilities(false))
        )),
        "codex cannot satisfy rollback_snapshot for command rollback-1: rollback must return a providerInstanceId thread snapshot"
    );
    let mut other_thread = rollback_thread(Value::Null);
    other_thread.provider_turns[0]["providerThreadId"] = json!("pt-0");
    assert_eq!(
        dispatch_detail(rollback_with(
            &other_thread,
            &rollback_command(Some(false)),
            Some(&caps)
        )),
        "Cannot roll back provider thread pt-1 to checkpoint checkpoint-1: target provider turn turn-1 belongs to provider thread pt-0."
    );
    let mut stale = rollback_thread(Value::Null);
    stale.checkpoints[0]["status"] = json!("stale");
    assert_eq!(
        dispatch_detail(rollback_with(
            &stale,
            &rollback_command(Some(false)),
            Some(&caps)
        )),
        "Checkpoint checkpoint-1 is stale and cannot be restored."
    );
    let mut sessionless = rollback_thread(Value::Null);
    sessionless.provider_threads[0]["providerSessionId"] = Value::Null;
    assert_eq!(
        dispatch_detail(rollback_with(
            &sessionless,
            &rollback_command(Some(false)),
            None
        )),
        "Provider thread pt-1 has no provider session."
    );
}

#[test]
fn a_rollback_failure_is_recorded_on_the_current_rollback_only() {
    let mut state = rollback_thread(Value::Null);
    state.thread.as_mut().unwrap()["rollbackRequestId"] = json!("rollback-1");
    let command = json!({"type": "checkpoint.rollback.fail", "commandId": "fail-1",
                         "threadId": "thread-1", "requestId": "rollback-1", "message": "No."});
    let plan = decide(&state, None, &command, NOW, false).unwrap();
    assert_eq!(plan.events.len(), 1);
    assert_eq!(
        plan.events[0].payload["rollbackFailure"],
        json!({"requestId": "rollback-1", "message": "No."})
    );
    assert_eq!(plan.events[0].payload["updatedAt"], NOW);

    state.thread.as_mut().unwrap()["deletedAt"] = json!(NOW);
    let plan = decide(&state, None, &command, NOW, false).unwrap();
    assert!(plan.is_receipt_only(), "a deleted thread records nothing");
}
