use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    decide_message,
    decider::{DecideInput, RuntimePolicy},
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};

fn run(id: &str, ordinal: u64, position: Value) -> Value {
    json!({
        "id": id, "threadId": "thread-1", "status": "queued", "ordinal": ordinal,
        "queuePosition": position, "providerInstanceId": "provider-1",
        "userMessageId": format!("msg-{id}"), "rootNodeId": if id == "b" { json!("node-b") } else { Value::Null },
        "futureField": ["carried unchanged"],
    })
}

fn fixture() -> ThreadState {
    ThreadState {
        thread: Some(json!({"id":"thread-1"})),
        runs: vec![
            run("a", 1, json!(2)),
            run("b", 2, json!(3)),
            run("c", 3, Value::Null),
            run("done", 4, Value::Null),
        ],
        messages: vec![
            json!({"id":"msg-a","role":"user"}),
            json!({"id":"msg-b","role":"user"}),
            json!({"id":"msg-c","role":"user","delegatedCompletion":{}}),
        ],
        ..ThreadState::default()
    }
}

fn decide(state: &ThreadState, moving: &str, before: Value) -> (Decided, usize) {
    let command = ServerCommand::decode_client(&json!({
        "type":"queued-run.reorder", "commandId":"command-1", "threadId":"thread-1",
        "runId":moving, "beforeRunId":before,
    }))
    .unwrap();
    let mut ids = IdAllocator::seeded(["event-1", "event-2", "event-3"]);
    let answer = decide_message::decide(DecideInput {
        state,
        command: &command,
        now: Timestamp::new("2026-12-06T18:00:00Z"),
        ids: &mut ids,
        policy: &RuntimePolicy::default(),
    })
    .unwrap();
    (answer, ids.issued())
}

#[test]
fn leaves_completion_first_and_emits_only_changed_rows() {
    let mut state = fixture();
    state.runs[3]["status"] = json!("completed");
    state.runs[1]["queuePosition"] = json!(2);
    let unchanged = state.runs[1].clone();
    let (result, issued) = decide(&state, "a", Value::Null);
    let plan = result.unwrap();
    assert_eq!(issued, 2);
    assert!(plan.effects.is_empty());
    assert_eq!(
        plan.events
            .iter()
            .map(|event| (
                event.kind.as_str(),
                event.base.run_id.as_ref().unwrap().as_str(),
                event.payload["queuePosition"].as_u64().unwrap(),
            ))
            .collect::<Vec<_>>(),
        [("run.updated", "c", 1), ("run.updated", "a", 3)]
    );
    assert_eq!(state.runs[1], unchanged);
    assert_eq!(
        plan.events[0].payload["futureField"],
        json!(["carried unchanged"])
    );
    assert_eq!(plan.events[0].base.id.as_str(), "event-1");
    assert_eq!(
        plan.events[0]
            .base
            .provider_instance_id
            .as_ref()
            .unwrap()
            .as_str(),
        "provider-1"
    );
    assert!(plan.events[0].base.node_id.is_none());
}

#[test]
fn preserves_event_order_and_node_when_inserting_before_a_normal_run() {
    let mut state = fixture();
    state.runs.pop();
    let (result, issued) = decide(&state, "b", json!("a"));
    let plan = result.unwrap();
    assert_eq!(issued, 3);
    assert_eq!(plan.events[1].base.run_id.as_ref().unwrap().as_str(), "b");
    assert_eq!(
        plan.events[1].base.node_id.as_ref().unwrap().as_str(),
        "node-b"
    );
    assert_eq!(plan.events[1].payload["queuePosition"], 2);
    assert_eq!(plan.events[2].payload["queuePosition"], 3);
}

#[test]
fn already_ordered_move_is_receipt_only_and_uses_no_id() {
    let mut state = fixture();
    state.runs.pop();
    state.runs[2]["queuePosition"] = json!(1);
    let (result, issued) = decide(&state, "a", json!("b"));
    assert!(result.unwrap().is_receipt_only());
    assert_eq!(issued, 0);
}

#[test]
fn rejects_automatic_moving_rows_automatic_targets_and_self_targets() {
    let mut state = fixture();
    state.runs.pop();
    for (moving, before) in [("c", Value::Null), ("a", json!("c")), ("a", json!("a"))] {
        let (result, issued) = decide(&state, moving, before);
        assert_eq!(result.unwrap_err().tag(), "OrchestratorDispatchError");
        assert_eq!(issued, 0);
    }
    state.messages[0]["notification"] = json!({});
    let (result, issued) = decide(&state, "a", Value::Null);
    assert!(result.is_err());
    assert_eq!(issued, 0);
}

#[test]
fn refuses_incomplete_or_cross_thread_aggregates_without_events() {
    let mut state = fixture();
    let (result, issued) = decide(&state, "a", Value::Null);
    assert!(
        result.is_err(),
        "unknown message may be an automatic delivery"
    );
    assert_eq!(issued, 0);
    state.runs.pop();
    state.runs[1]["threadId"] = json!("other");
    let (result, issued) = decide(&state, "a", Value::Null);
    assert!(result.is_err());
    assert_eq!(issued, 0);
}

fn editable() -> ThreadState {
    let mut state = fixture();
    let attachments = json!([{"id":"file-3","type":"file","name":"archive.txt","mimeType":"text/plain","sizeBytes":12}]);
    state.messages[1] = json!({
        "id":"msg-b","role":"user","threadId":"thread-1","runId":"b","text":"old",
        "updatedAt":"2026-12-05T18:00:00Z","attachments":attachments,
        "context":{},"followsThreadSelection":true,"futureField":"preserve",
    });
    state.turn_items.push(json!({
        "id":"item-b","type":"user_message","messageId":"msg-b","threadId":"thread-1","runId":"b",
        "text":"old","updatedAt":"2026-12-05T18:00:00Z","attachments":attachments,
    }));
    state
}

fn decide_edit(state: &ThreadState, text: Value, extra: Value) -> (Decided, usize) {
    let mut body = json!({
        "type":"queued-run.edit","commandId":"command-edit","threadId":"thread-1","runId":"b","text":text,
    });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let command = ServerCommand::decode_client(&body).unwrap();
    let mut ids = IdAllocator::seeded(["event-msg", "event-item", "event-third"]);
    let answer = decide_message::decide(DecideInput {
        state,
        command: &command,
        now: Timestamp::new("2026-12-06T18:00:00Z"),
        ids: &mut ids,
        policy: &RuntimePolicy::default(),
    })
    .unwrap();
    (answer, ids.issued())
}

#[test]
fn queued_text_edit_preserves_full_projections_and_event_order() {
    let state = editable();
    let (answer, issued) = decide_edit(&state, json!("  revised\ntext "), json!({}));
    let plan = answer.unwrap();
    assert_eq!(issued, 2);
    assert!(plan.effects.is_empty());
    for (event, kind, id, source) in [
        (
            &plan.events[0],
            "message.updated",
            "event-msg",
            &state.messages[1],
        ),
        (
            &plan.events[1],
            "turn-item.updated",
            "event-item",
            &state.turn_items[0],
        ),
    ] {
        let mut expected = source.clone();
        expected["text"] = json!("  revised\ntext ");
        expected["updatedAt"] = json!("2026-12-06T18:00:00Z");
        assert_eq!(event.payload, expected);
        assert_eq!(event.kind.as_str(), kind);
        assert_eq!(event.base.id.as_str(), id);
        assert_eq!(
            event.base.provider_instance_id.as_ref().unwrap().as_str(),
            "provider-1"
        );
        assert_eq!(event.base.node_id.as_ref().unwrap().as_str(), "node-b");
        assert_eq!(event.base.run_id.as_ref().unwrap().as_str(), "b");
    }
}

#[test]
fn absent_turn_item_does_not_prevent_message_edit() {
    let mut state = editable();
    state.turn_items.clear();
    let (answer, issued) = decide_edit(&state, json!(" revised "), json!({}));
    assert_eq!(issued, 1);
    assert_eq!(answer.unwrap().events.len(), 1);
}

#[test]
fn queued_edit_rejects_unsupported_inputs_before_allocating_ids() {
    let state = editable();
    for (text, extra) in [
        (json!(" \t"), json!({})),
        (json!(null), json!({})),
        (json!(" \u{feff}/goal clear"), json!({})),
        (
            json!("new"),
            json!({"attachments":[{"id":"another-thread"}]}),
        ),
        (json!("new"), json!({"context":{}})),
        (json!("new"), json!({"modelSelection":{}})),
    ] {
        let (answer, issued) = decide_edit(&state, text, extra);
        assert_eq!(answer.unwrap_err().tag(), "OrchestratorDispatchError");
        assert_eq!(issued, 0);
    }
}

#[test]
fn queued_edit_rejects_automatic_guest_ambiguous_and_incomplete_state() {
    for (record, key, value) in [
        ("message", "notification", json!({})),
        ("message", "delegatedCompletion", json!({})),
        ("message", "context", json!({"guest":{}})),
        ("message", "attachments", json!(null)),
        ("run", "status", json!("running")),
        ("run", "outputSchema", json!({})),
        ("run", "steerWhenReadyRunId", json!("other")),
        ("item", "threadId", json!("other")),
    ] {
        let mut state = editable();
        match record {
            "message" => state.messages[1][key] = value,
            "run" => state.runs[1][key] = value,
            _ => state.turn_items[0][key] = value,
        }
        let (answer, issued) = decide_edit(&state, json!("new"), json!({}));
        assert!(answer.is_err(), "{record}.{key}");
        assert_eq!(issued, 0);
    }
    let mut state = editable();
    state.turn_items.push(state.turn_items[0].clone());
    let (answer, issued) = decide_edit(&state, json!("new"), json!({}));
    assert!(answer.is_err());
    assert_eq!(issued, 0);
}

fn cancellable() -> ThreadState {
    let mut state = editable();
    state.runs[1]["activeAttemptId"] = json!("attempt-b");
    state.nodes.push(json!({
        "id":"node-b","threadId":"thread-1","runId":"b","rootNodeId":"node-b",
        "parentNodeId":null,"status":"pending","completedAt":null,"futureField":"node",
    }));
    state.attempts.push(json!({
        "id":"attempt-b","runId":"b","rootNodeId":"node-b","providerInstanceId":"provider-1",
        "status":"pending","completedAt":null,"futureField":"attempt",
    }));
    state
}

fn decide_cancel(state: &ThreadState) -> (Decided, usize) {
    let command = ServerCommand::decode_client(&json!({
        "type":"queued-run.cancel","commandId":"command-cancel","threadId":"thread-1","runId":"b",
    }))
    .unwrap();
    let mut ids = IdAllocator::seeded(["event-run", "event-attempt", "event-node"]);
    let answer = decide_message::decide(DecideInput {
        state,
        command: &command,
        now: Timestamp::new("2026-12-06T18:00:00Z"),
        ids: &mut ids,
        policy: &RuntimePolicy::default(),
    })
    .unwrap();
    (answer, ids.issued())
}

#[test]
fn cancel_emits_run_attempt_and_root_in_order_and_preserves_other_fields() {
    let state = cancellable();
    let (answer, issued) = decide_cancel(&state);
    let plan = answer.unwrap();
    assert_eq!(issued, 3);
    assert!(plan.effects.is_empty());
    for (event, (kind, id, original)) in plan.events.iter().zip([
        ("run.updated", "event-run", &state.runs[1]),
        ("run-attempt.updated", "event-attempt", &state.attempts[0]),
        ("node.updated", "event-node", &state.nodes[0]),
    ]) {
        let mut expected = original.clone();
        expected["status"] = json!("cancelled");
        expected["completedAt"] = json!("2026-12-06T18:00:00Z");
        if kind == "run.updated" {
            expected["queuePosition"] = Value::Null;
        }
        assert_eq!(event.payload, expected);
        assert_eq!(event.kind.as_str(), kind);
        assert_eq!(event.base.id.as_str(), id);
        assert_eq!(event.base.node_id.as_ref().unwrap().as_str(), "node-b");
        assert_eq!(event.base.run_id.as_ref().unwrap().as_str(), "b");
        assert_eq!(
            event.base.provider_instance_id.as_ref().unwrap().as_str(),
            "provider-1",
        );
    }
}

#[test]
fn cancel_supports_an_unstarted_run_without_node_or_attempt() {
    let mut state = cancellable();
    state.runs[1]["rootNodeId"] = Value::Null;
    state.runs[1]["activeAttemptId"] = Value::Null;
    let (answer, issued) = decide_cancel(&state);
    let plan = answer.unwrap();
    assert_eq!(issued, 1);
    assert_eq!(plan.events[0].kind.as_str(), "run.updated");
    assert!(plan.events[0].base.node_id.is_none());
}

#[test]
fn cancel_refuses_guest_automatic_cross_scope_and_missing_companions() {
    for (record, key, value) in [
        ("message", "context", json!({"guest":{}})),
        ("message", "delegatedCompletion", json!({})),
        ("message", "notification", json!({})),
        ("message", "runId", json!("other")),
        ("run", "status", json!("running")),
        ("run", "activeAttemptId", json!("missing")),
        ("run", "rootNodeId", json!("missing")),
        ("node", "threadId", json!("other")),
        ("attempt", "providerInstanceId", json!("other")),
    ] {
        let mut state = cancellable();
        match record {
            "message" => state.messages[1][key] = value,
            "run" => state.runs[1][key] = value,
            "node" => state.nodes[0][key] = value,
            _ => state.attempts[0][key] = value,
        };
        let (answer, issued) = decide_cancel(&state);
        assert_eq!(
            answer.unwrap_err().tag(),
            "OrchestratorDispatchError",
            "{record}.{key}"
        );
        assert_eq!(issued, 0);
    }
    let mut state = cancellable();
    state.nodes.push(state.nodes[0].clone());
    let (answer, issued) = decide_cancel(&state);
    assert!(answer.is_err());
    assert_eq!(issued, 0);
}

// `message.dispatch` against plans captured from the original orchestrator
// by `tools/capture-orch-message.mjs`, then the cases the capture cannot
// reach without a provider runtime.
mod dispatch {
    use serde_json::{Value, json};
    use t3_native_server::services::orch_engine::{
        self,
        command::ServerCommand,
        decider::{DecideInput, RuntimePolicy},
        errors::{Rejection, RuntimeMode},
        ids::{IdAllocator, Timestamp},
        plan::Decided,
        state::ThreadState,
    };
    use t3_native_server::services::provider_instances::{self, Host};

    const WORKSPACE: &str = "/capture-workspace";
    const NOW: &str = "2026-12-01T10:00:00.000Z";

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

    /// The capture writes a long run of one character as `{"$repeat", "count"}`.
    fn expand(value: Value) -> Value {
        match value {
            Value::Object(map) if map.contains_key("$repeat") => {
                let text = map["$repeat"].as_str().unwrap();
                Value::String(text.repeat(map["count"].as_u64().unwrap() as usize))
            }
            Value::Object(map) => {
                Value::Object(map.into_iter().map(|(k, v)| (k, expand(v))).collect())
            }
            Value::Array(items) => Value::Array(items.into_iter().map(expand).collect()),
            other => other,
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

    fn registry() -> provider_instances::ProviderInstances {
        let host = Host {
            home: "/home/capture".into(),
            cwd: "/".into(),
            env: Default::default(),
        };
        provider_instances::from_settings_text("{}", &host)
    }

    fn policy() -> RuntimePolicy {
        RuntimePolicy {
            provider_instances: registry(),
            project_workspace_root: Some(WORKSPACE.to_owned()),
            ..RuntimePolicy::default()
        }
    }

    fn decide(state: &ThreadState, command: &Value, now: &str, policy: &RuntimePolicy) -> Decided {
        let command = ServerCommand::decode_client(command).unwrap();
        let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
        orch_engine::dispatch::decide(DecideInput {
            state,
            command: &command,
            now: Timestamp::new(now),
            ids: &mut ids,
            policy,
        })
        .expect("message.dispatch is decided")
    }

    #[test]
    fn message_plans_match_the_original_capture() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../fixtures/orch-message-capture.json")).unwrap();
        assert_eq!(cases.len(), 18);
        for case in cases.into_iter().map(expand) {
            let label = case["label"].as_str().unwrap();
            let state = if case["before"].is_null() {
                ThreadState::default()
            } else {
                projected(&case["before"])
            };
            let decided = decide(
                &state,
                &case["command"],
                case["now"].as_str().unwrap(),
                &policy(),
            );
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
                continue;
            }
            let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            let expected: Vec<Value> = case["events"]
                .as_array()
                .unwrap()
                .iter()
                .cloned()
                .map(comparable)
                .collect();
            let planned: Vec<Value> = plan
                .events
                .iter()
                .map(|event| comparable(event.to_wire()))
                .collect();
            assert_eq!(planned, expected, "{label}");
            let effects: Vec<Value> = plan
                .effects
                .iter()
                .map(
                    |effect| json!({"id": effect.id.as_str(), "request": effect.request.to_wire()}),
                )
                .collect();
            assert_eq!(
                effects,
                case["effects"].as_array().unwrap().clone(),
                "{label}"
            );
        }
    }

    fn idle() -> ThreadState {
        ThreadState {
            thread: Some(json!({
                "createdBy": "user", "creationSource": "web", "id": "thread-1",
                "projectId": "project-1", "title": "Named", "providerInstanceId": "codex",
                "modelSelection": {"instanceId": "codex", "model": "gpt-5.1-codex"},
                "runtimeMode": "full-access", "interactionMode": "default", "branch": null,
                "worktreePath": null, "pullRequests": [], "activeProviderThreadId": null,
                "lineage": {"parentThreadId": null, "relationshipToParent": null,
                            "rootThreadId": "thread-1"},
                "forkedFrom": null, "createdAt": NOW, "updatedAt": NOW, "archivedAt": null,
                "settledOverride": null, "settledAt": null, "snoozedUntil": null, "snoozedAt": null,
                "lastVisitedAt": NOW, "deletedAt": null,
            })),
            ..ThreadState::default()
        }
    }

    fn send(extra: Value) -> Value {
        let mut command = json!({
            "type": "message.dispatch", "commandId": "command-1", "threadId": "thread-1",
            "messageId": "message-1", "text": "hello", "attachments": [],
            "dispatchMode": {"type": "start_immediately"}, "createdBy": "user",
            "creationSource": "web",
        });
        for (key, value) in extra.as_object().unwrap() {
            command[key] = value.clone();
        }
        command
    }

    fn unported(decided: Decided) -> bool {
        matches!(decided, Err(Rejection::Unsupported { .. }))
    }

    fn detail(decided: Decided) -> String {
        decided
            .unwrap_err()
            .user_facing_detail()
            .unwrap_or_default()
    }

    #[test]
    fn seams_without_a_runtime_are_not_available_yet() {
        let state = idle();
        for extra in [
            json!({"restartContinuationOfRunId": "run-0"}),
            json!({"manualContinuationOfRunId": "run-0"}),
            json!({"steerFollowUpOfRunId": "run-0"}),
            json!({"idleCompaction": "beforeCacheExpires"}),
            json!({"sourcePlanRef": {"threadId": "thread-1", "planId": "plan-1"}}),
            json!({"dispatchMode": {"type": "defer_start"}}),
            json!({"createdBy": "agent", "creationSource": "server",
               "dispatchMode": {"type": "queue_after_active"},
               "notification": {"source": {"kind": "delegated_task", "taskIds": ["task-1"]},
                                "outcome": "updated", "summary": "Ping"}}),
        ] {
            assert!(
                unported(decide(&state, &send(extra.clone()), NOW, &policy())),
                "{extra}"
            );
        }
        // A provider that waits on a secret, and one whose session sharing a probe decides.
        let mut with_opencode = state.clone();
        with_opencode.thread.as_mut().unwrap()["modelSelection"] =
            json!({"instanceId": "opencode", "model": "m"});
        with_opencode.thread.as_mut().unwrap()["providerInstanceId"] = json!("opencode");
        let settings = r#"{"providerInstances":{"opencode":{"driver":"opencode","enabled":true}}}"#;
        let opencode = RuntimePolicy {
            provider_instances: provider_instances::from_settings_text(
                settings,
                &Host {
                    home: "/h".into(),
                    cwd: "/".into(),
                    env: Default::default(),
                },
            ),
            ..policy()
        };
        assert!(unported(decide(
            &with_opencode,
            &send(json!({})),
            NOW,
            &opencode
        )));
    }

    #[test]
    fn refusals_carry_the_original_details() {
        let state = idle();
        let mut subagent = state.clone();
        let thread = subagent.thread.as_mut().unwrap();
        thread["creationSource"] = json!("provider");
        thread["lineage"]["relationshipToParent"] = json!("subagent");
        assert!(matches!(
            decide(&subagent, &send(json!({})), NOW, &policy()),
            Err(Rejection::SubagentThreadReadOnly { .. })
        ));

        let mut moved = state.clone();
        moved.thread.as_mut().unwrap()["handoff"] = json!({"state": "departed", "label": "Laptop"});
        let refused = decide(&moved, &send(json!({})), NOW, &policy()).unwrap_err();
        assert_eq!(
            refused.message(),
            "This thread moved to Laptop. Continue it there."
        );

        assert_eq!(
            detail(decide(
                &state,
                &send(json!({"delegatedCompletion": {"parentRunId": "run-0", "generation": 1}})),
                NOW,
                &policy()
            )),
            "Delegated completion delivery must be a server-created queued message."
        );
        assert_eq!(
            detail(decide(
                &state,
                &send(json!({"guestMessageId": "guest-1"})),
                NOW,
                &policy()
            )),
            "This thread has no guest link."
        );

        let no_project = RuntimePolicy {
            project_workspace_root: None,
            ..policy()
        };
        assert_eq!(
            detail(decide(&state, &send(json!({})), NOW, &no_project)),
            "Project not found."
        );

        let unknown = send(json!({"modelSelection": {"instanceId": "nowhere", "model": "m"}}));
        let refused = decide(&state, &unknown, NOW, &policy()).unwrap_err();
        assert_eq!(refused.tag(), "OrchestratorProviderAdapterError");
        assert_eq!(
            refused.user_facing_detail().unwrap(),
            "No orchestration provider adapter is registered for nowhere."
        );

        let ceiling = RuntimePolicy {
            max_runtime_mode: Some(RuntimeMode::Auto),
            organization: "Acme".into(),
            ..policy()
        };
        assert_eq!(
            detail(decide(&state, &send(json!({})), NOW, &ceiling)),
            "Acme limits threads to Auto. Switch this thread's mode to continue."
        );
    }

    #[test]
    fn a_user_send_releases_a_held_queue_and_waits_behind_the_active_run() {
        let mut state = idle();
        state.provider_threads = vec![json!({
            "id": "provider-thread-1", "driver": "codex", "providerInstanceId": "codex",
            "providerSessionId": null, "appThreadId": "thread-1", "ownerNodeId": null,
            "firstRunOrdinal": 1, "lastRunOrdinal": 1, "updatedAt": NOW,
        })];
        state.thread.as_mut().unwrap()["activeProviderThreadId"] = json!("provider-thread-1");
        let run = |id: &str, ordinal: u64, status: &str, extra: Value| {
            let mut run = json!({
                "id": id, "threadId": "thread-1", "ordinal": ordinal, "status": status,
                "providerInstanceId": "codex", "providerThreadId": "provider-thread-1",
                "modelSelection": {"instanceId": "codex", "model": "gpt-5.1-codex"},
                "userMessageId": format!("message-{id}"), "rootNodeId": null,
                "activeAttemptId": null, "startedAt": null, "completedAt": null,
                "requestedAt": NOW,
            });
            for (key, value) in extra.as_object().unwrap() {
                run[key] = value.clone();
            }
            run
        };
        state.runs = vec![
            run("run-1", 1, "running", json!({"startedAt": NOW})),
            run(
                "run-2",
                2,
                "queued",
                json!({"queueHeld": true, "queuePosition": 4}),
            ),
        ];
        let plan = decide(&state, &send(json!({})), NOW, &policy()).unwrap();
        let kinds: Vec<&str> = plan
            .events
            .iter()
            .map(|event| event.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "run.updated",
                "run.created",
                "run-attempt.created",
                "node.updated",
                "checkpoint-scope.created",
                "message.updated"
            ]
        );
        assert_eq!(plan.events[0].payload["queueHeld"], false);
        let queued = &plan.events[1].payload;
        assert_eq!(queued["status"], "queued");
        assert_eq!(queued["queuePosition"], 5);
        assert!(
            queued.get("queueHeld").is_none(),
            "a released queue holds nothing new"
        );
        assert!(plan.effects.is_empty());

        // A server send leaves the hold, and its run joins it.
        let server = send(json!({"createdBy": "agent", "creationSource": "server",
                             "dispatchMode": {"type": "queue_after_active"}}));
        let plan = decide(&state, &server, NOW, &policy()).unwrap();
        assert_eq!(plan.events[0].kind.as_str(), "run.created");
        assert_eq!(plan.events[0].payload["queueHeld"], true);

        // Nothing runs, but a queued run that is not held would start first.
        state.runs[0]["status"] = json!("completed");
        state.runs[1]["queueHeld"] = json!(false);
        assert!(unported(decide(&state, &send(json!({})), NOW, &policy())));
    }

    #[test]
    fn a_maintenance_command_neither_marks_the_visit_nor_titles_the_thread() {
        let mut state = idle();
        state.thread.as_mut().unwrap()["lastVisitedAt"] = Value::Null;
        let plan = decide(&state, &send(json!({"text": " /COMPACT "})), NOW, &policy()).unwrap();
        assert_eq!(plan.events[0].kind.as_str(), "provider-thread.updated");
        assert_eq!(plan.effects.len(), 1);
        // A placeholder title is replaced by a seed.
        state.thread.as_mut().unwrap()["title"] = json!("Codex thread 3");
        let plan = decide(&state, &send(json!({"titleSeed": "Hello"})), NOW, &policy()).unwrap();
        assert_eq!(plan.events[1].payload["title"], "Hello");
        assert_eq!(
            plan.effects[0].id.as_str(),
            "effect:command-1:thread-title.generate"
        );
    }
}

#[test]
fn edit_can_remove_owned_uploads_and_pin_the_queued_model() {
    let mut state = editable();
    let id =
        t3_native_server::services::server_misc::attachments::create_id("thread-1", Some("txt"))
            .unwrap();
    state.messages[1]["attachments"][0]["id"] = json!(id);
    state.turn_items[0]["attachments"] = state.messages[1]["attachments"].clone();
    let (result, n) = decide_edit(
        &state,
        json!("revision"),
        json!({"attachments":[],
        "modelSelection":{"instanceId":"provider-1","model":"new-model"}}),
    );
    let plan = result.unwrap();
    assert_eq!(n, 3);
    assert_eq!(
        plan.events[0].payload["modelSelection"]["model"],
        "new-model"
    );
    assert!(
        plan.events[1]
            .payload
            .get("followsThreadSelection")
            .is_none()
    );
    for e in &plan.events[1..] {
        assert_eq!(e.payload["attachments"], json!([]));
    }
    assert_eq!(
        plan.effects[0].request.to_wire(),
        json!({"type":"attachment.cleanup","attachmentIds":[id],"skipReferenced":true})
    );
}
