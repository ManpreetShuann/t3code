use std::collections::BTreeSet;

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    decide_thread::OWNED_COMMANDS,
    decider::{DecideInput, RuntimePolicy},
    dispatch,
    errors::Rejection,
    handoff,
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};
use t3_native_server::services::provider_instances::{Host, ProviderInstances, from_settings_text};

const NOW: &str = "2026-01-04T00:00:00.000Z";
fn cases() -> Vec<Value> {
    let baseline: Value =
        serde_json::from_str(include_str!("../fixtures/orchestration-wire.json")).unwrap();
    let baseline = baseline["threadProjection"]["reply"]["thread"]
        .as_object()
        .unwrap();
    let mut cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-thread-wire.json")).unwrap();
    for row in &mut cases {
        let mut thread = baseline.clone();
        thread.extend(row["thread"].as_object().unwrap().clone());
        let mut expected = thread.clone();
        expected.extend(row["event"]["payload"].as_object().unwrap().clone());
        row["thread"] = Value::Object(thread);
        row["event"]["payload"] = Value::Object(expected);
    }
    cases
}

/// The registry a settings document configures, on a fixed host.
fn registry(settings: &str) -> ProviderInstances {
    let host = Host {
        home: "/home/tester".into(),
        cwd: "/".into(),
        env: Default::default(),
    };
    from_settings_text(settings, &host)
}

fn decide(command: &Value, thread: Option<Value>, event_id: &str) -> (Option<Decided>, usize) {
    decide_with(command, thread, None, event_id, &RuntimePolicy::default())
}

fn decide_with(
    command: &Value,
    thread: Option<Value>,
    latest_run_completed_at: Option<String>,
    event_id: &str,
    policy: &RuntimePolicy,
) -> (Option<Decided>, usize) {
    let command = ServerCommand::decode_client(command)
        .or_else(|_| ServerCommand::decode_internal(command))
        .unwrap();
    let mut ids = IdAllocator::seeded([event_id]);
    let decision = dispatch::decide(DecideInput {
        state: &ThreadState {
            thread,
            latest_run_completed_at,
            ..ThreadState::default()
        },
        command: &command,
        now: Timestamp::new(NOW),
        ids: &mut ids,
        policy,
    });
    (decision, ids.issued())
}

#[test]
fn thread_matrix_matches_full_wire_events_for_each_claimed_command() {
    let mut covered = BTreeSet::new();
    for case in cases() {
        let command = &case["command"];
        covered.insert(command["type"].as_str().unwrap().to_owned());
        let policy = RuntimePolicy {
            thread_groups_enabled: case["policy"]["threadGroupsEnabled"] == true,
            provider_instances: case["policy"]["settings"]
                .as_str()
                .map(registry)
                .unwrap_or_default(),
            ..RuntimePolicy::default()
        };
        let (decision, identifiers) = decide_with(
            command,
            Some(case["thread"].clone()),
            case["latestRunCompletedAt"].as_str().map(str::to_owned),
            case["event"]["id"].as_str().unwrap(),
            &policy,
        );
        let label = case["label"].as_str().unwrap();
        let plan = decision
            .unwrap_or_else(|| panic!("missing thread dispatch route: {label}"))
            .expect(label);
        assert_eq!(identifiers, 1, "{label}");
        assert_eq!(
            plan.effects
                .iter()
                .map(|effect| Value::String(effect.id.to_string()))
                .collect::<Vec<_>>(),
            case["effects"].as_array().cloned().unwrap_or_default(),
            "{label}",
        );
        assert!(plan.cancel_unsettled.is_none(), "{label}");
        assert_eq!(
            plan.events
                .iter()
                .map(|event| event.to_wire())
                .collect::<Vec<_>>(),
            [case["event"].clone()],
            "{label}",
        );
    }
    // Visit and delete do not replay the thread as their payload; tested below.
    covered.extend(["thread.delete".to_owned(), "thread.visit".to_owned()]);
    // These are pinned against their own captures from the original.
    for capture in [
        include_str!("../fixtures/orch-pr-sync-capture.json"),
        include_str!("../fixtures/orch-prepared-capture.json"),
        include_str!("../fixtures/orch-records-capture.json"),
    ] {
        let cases: Vec<Value> = serde_json::from_str(capture).unwrap();
        covered.extend(
            cases
                .iter()
                .map(|case| case["command"]["type"].as_str().unwrap().to_owned())
                .filter(|tag| {
                    OWNED_COMMANDS.contains(&tag.as_str())
                        || handoff::OWNED_COMMANDS.contains(&tag.as_str())
                }),
        );
    }
    assert_eq!(
        covered,
        OWNED_COMMANDS
            .iter()
            .chain(handoff::OWNED_COMMANDS)
            .map(|s| s.to_string())
            .collect()
    );
}

#[test]
fn refusal_paths_do_not_allocate_or_emit() {
    let base = cases()[0]["thread"].clone();
    let archived = json!("2026-01-01T00:00:00.000Z");
    let mut deleted = base.clone();
    deleted["deletedAt"] = archived.clone();
    let mut archived_row = base.clone();
    archived_row["archivedAt"] = archived.clone();
    let mut pinned = base.clone();
    pinned["pinnedAt"] = archived;
    for (tag, args, thread) in [
        ("thread.pin", json!({}), deleted),
        ("thread.unpin", json!({}), archived_row),
        (
            "thread.pin.reorder",
            json!({"orderKey":"mine"}),
            base.clone(),
        ),
        ("thread.active.reorder", json!({"orderKey":"mine"}), pinned),
        (
            "thread.active.reorder",
            json!({"orderKey":"   "}),
            base.clone(),
        ),
        ("thread.pin", json!({"orderKey":null}), base.clone()),
        (
            "thread.tag.set",
            json!({"tag":"tag\nname","tagged":true}),
            base.clone(),
        ),
        (
            "thread.tag.set",
            json!({"tag":"🙂".repeat(33),"tagged":true}),
            base.clone(),
        ),
        (
            "thread.unsnooze",
            json!({"reason":"automatic"}),
            base.clone(),
        ),
        (
            "thread.unsettle",
            json!({"reason":"user","restoreUnsettledAt":"not a timestamp"}),
            base.clone(),
        ),
        (
            "thread.interaction-mode.set",
            json!({"interactionMode":"auto"}),
            base.clone(),
        ),
        (
            "thread.auto-settle.set",
            json!({"enabled":"no"}),
            base.clone(),
        ),
    ] {
        let mut command = json!({"type":tag,"commandId":"reject","threadId":"t1"});
        command
            .as_object_mut()
            .unwrap()
            .extend(args.as_object().unwrap().clone());
        let (answer, allocations) = decide(&command, Some(thread), "should-not-use");
        assert!(
            answer
                .as_ref()
                .is_some_and(|answer| answer.as_ref().is_err_and(dispatch_refusal)),
            "{tag}"
        );
        assert_eq!(allocations, 0, "{tag}");
    }

    let (answer, allocations) = decide(
        &json!({"type":"thread.pin","commandId":"missing","threadId":"t1"}),
        None,
        "unused",
    );
    assert!(matches!(answer, Some(Err(Rejection::Projection { .. }))));
    assert_eq!(allocations, 0);
}

#[test]
fn issue_commands_refuse_invalid_keys_and_deleted_threads() {
    let row = cases()
        .into_iter()
        .find(|case| case["command"]["type"] == "thread.issue.link")
        .unwrap();
    for (field, invalid) in [
        ("tracker", json!("Jira")),
        ("tracker", json!("x".repeat(65))),
        ("host", json!(" ")),
        ("scope", json!(null)),
        ("source", json!(" automatic ")),
        ("title", json!(" ")),
    ] {
        let mut command = row["command"].clone();
        command[field] = invalid;
        let (answer, allocations) = decide(&command, Some(row["thread"].clone()), "unused");
        assert!(
            answer
                .as_ref()
                .is_some_and(|answer| answer.as_ref().is_err_and(dispatch_refusal)),
            "{field}"
        );
        assert_eq!(allocations, 0);
    }

    let mut deleted = row["thread"].clone();
    deleted["deletedAt"] = json!(NOW);
    let (answer, allocations) = decide(&row["command"], Some(deleted), "unused");
    assert!(
        answer
            .as_ref()
            .is_some_and(|answer| answer.as_ref().is_err_and(dispatch_refusal))
    );
    assert_eq!(allocations, 0);
}

#[test]
fn archive_detaches_live_sessions_and_refuses_busy_threads() {
    let thread = cases()[0]["thread"].clone();
    let session = |id: &str, status: &str| json!({"id": id, "status": status, "driver": "codex", "providerInstanceId": "i1"});
    let command = ServerCommand::decode_client(
        &json!({"type":"thread.archive","commandId":"cmd-1","threadId":"t1"}),
    )
    .unwrap();
    let decide_state = |state: ThreadState| {
        let mut ids = IdAllocator::seeded(["event-1", "event-2"]);
        dispatch::decide(DecideInput {
            state: &state,
            command: &command,
            now: Timestamp::new(NOW),
            ids: &mut ids,
            policy: &RuntimePolicy::default(),
        })
        .unwrap()
    };

    let plan = decide_state(ThreadState {
        thread: Some(thread.clone()),
        provider_sessions: vec![session("ps-live", "ready"), session("ps-old", "stopped")],
        ..ThreadState::default()
    })
    .unwrap();
    let detached = plan.events[1].to_wire();
    assert_eq!(detached["type"], "provider-session.detached");
    assert_eq!(detached["driver"], "codex");
    assert_eq!(
        detached["payload"],
        json!({"providerSessionId": "ps-live", "detachedAt": NOW, "reason": "Thread archived."})
    );
    assert_eq!(plan.events.len(), 2);
    let effects: Vec<_> = plan.effects.iter().map(|e| e.request.to_wire()).collect();
    assert_eq!(
        effects,
        [
            json!({"type": "provider-session.detach", "providerSessionId": "ps-live",
                   "detail": "Thread archived.", "revokeMcpCredential": true}),
            json!({"type": "terminal.cleanup"}),
        ]
    );

    // Cancelling queued work is a later slice: refused as unavailable, not as a failure.
    let queued = decide_state(ThreadState {
        thread: Some(thread),
        runs: vec![json!({"id": "run-1", "status": "queued", "ordinal": 1})],
        ..ThreadState::default()
    });
    assert!(matches!(queued, Err(Rejection::Unsupported { .. })));
}

fn decide_state(command: Value, state: ThreadState) -> Decided {
    let command = ServerCommand::decode_client(&command).unwrap();
    let mut ids = IdAllocator::seeded(["event-1", "event-2", "event-3", "event-4"]);
    dispatch::decide(DecideInput {
        state: &state,
        command: &command,
        now: Timestamp::new(NOW),
        ids: &mut ids,
        policy: &RuntimePolicy::default(),
    })
    .unwrap()
}

#[test]
fn a_visit_moves_read_state_forward_and_scores_opens() {
    let mut thread = cases()[0]["thread"].clone();
    thread["lastVisitedAt"] = json!("2026-01-03T00:00:00.000Z");
    let state = |thread: &Value| ThreadState {
        thread: Some(thread.clone()),
        ..ThreadState::default()
    };
    let visit = |at: &str| json!({"type":"thread.visit","commandId":"cmd-1","threadId":"t1","visitedAt":at});

    // A stale visit changes nothing.
    let stale = decide_state(visit("2026-01-02T00:00:00Z"), state(&thread)).unwrap();
    assert!(stale.events.is_empty());

    let forward = decide_state(visit("2026-01-03T12:00:00Z"), state(&thread)).unwrap();
    assert_eq!(
        forward.events[0].to_wire(),
        json!({
            "type": "thread.visit-recorded", "id": "event-1", "threadId": "t1",
            "providerInstanceId": "i1", "occurredAt": NOW,
            "payload": {"lastVisitedAt": "2026-01-03T12:00:00.000Z"},
        })
    );

    // An open from search records the folded pick, timed by the server clock.
    let mut opened = visit("2026-01-02T00:00:00Z");
    opened["opened"] = json!(true);
    opened["searchQuery"] = json!("  \"Fix   SIDEBAR\" ");
    let plan = decide_state(opened, state(&thread)).unwrap();
    let now_ms = 1_767_484_800_000_i64;
    assert_eq!(
        plan.events[0].to_wire()["payload"],
        json!({
            "lastVisitedAt": "2026-01-03T00:00:00.000Z",
            "opens": {"openedAt": now_ms, "score": 1, "picks": [{"query": "fix sidebar", "at": now_ms}]},
        })
    );
}

#[test]
fn delete_cancels_active_work_and_queues_cleanup() {
    let thread = cases()[0]["thread"].clone();
    let state = ThreadState {
        thread: Some(thread),
        runs: vec![
            json!({"id": "run-1", "status": "running", "ordinal": 1, "providerInstanceId": "i1"}),
        ],
        provider_sessions: vec![
            json!({"id": "ps-1", "status": "error", "driver": "codex", "providerInstanceId": "i1"}),
        ],
        ..ThreadState::default()
    };
    let plan = decide_state(
        json!({"type":"thread.delete","commandId":"cmd-1","threadId":"t1"}),
        state.clone(),
    )
    .unwrap();
    let kinds: Vec<_> = plan
        .events
        .iter()
        .map(|e| e.to_wire()["type"].clone())
        .collect();
    assert_eq!(
        kinds,
        ["thread.deleted", "run.updated", "provider-session.detached"]
    );
    assert_eq!(plan.events[0].to_wire()["payload"]["deletedAt"], NOW);
    assert_eq!(plan.events[1].to_wire()["payload"]["status"], "cancelled");
    let effects: Vec<_> = plan.effects.iter().map(|e| e.id.to_string()).collect();
    assert_eq!(
        effects,
        [
            "effect:cmd-1:provider-session.detach:ps-1",
            "effect:cmd-1:scheduled-tasks.cleanup",
            "effect:cmd-1:terminal.cleanup",
            "effect:cmd-1:preview.cleanup",
            "effect:cmd-1:thread-content.purge",
        ]
    );
    assert_eq!(plan.cancel_unsettled.unwrap().effect_kinds.len(), 4);

    // An unused-only delete of a thread with work succeeds without a change.
    let kept = decide_state(
        json!({"type":"thread.delete","commandId":"cmd-1","threadId":"t1","onlyIfUnused":true}),
        state,
    )
    .unwrap();
    assert!(kept.events.is_empty() && kept.effects.is_empty());
}

#[test]
fn mark_unread_needs_a_completed_run() {
    let (answer, allocations) = decide(
        &json!({"type":"thread.mark-unread","commandId":"cmd-1","threadId":"t1"}),
        Some(cases()[0]["thread"].clone()),
        "unused",
    );
    assert!(
        answer
            .as_ref()
            .is_some_and(|answer| answer.as_ref().is_err_and(dispatch_refusal))
    );
    assert_eq!(allocations, 0);
}

#[test]
fn watching_refuses_threads_that_cannot_watch() {
    let watch = json!({
        "type": "thread.pull-request.watch", "commandId": "cmd-1", "threadId": "t1",
        "host": "github.com", "repository": "o/r", "number": 1, "watching": true,
        "link": {"url": "https://github.com/o/r/pull/1", "source": "agent"},
    });
    let base = cases()[0]["thread"].clone();

    let mut archived = base.clone();
    archived["archivedAt"] = json!(NOW);
    let (answer, _) = decide(&watch, Some(archived.clone()), "event-1");
    assert!(
        answer
            .as_ref()
            .is_some_and(|answer| answer.as_ref().is_err_and(dispatch_refusal))
    );
    // Stopping a watch is still allowed there.
    let mut stop = watch.clone();
    stop["watching"] = json!(false);
    let (answer, _) = decide(&stop, Some(archived), "event-1");
    assert!(matches!(answer, Some(Ok(_))));

    let mut provider_child = base.clone();
    provider_child["lineage"]["relationshipToParent"] = json!("subagent");
    provider_child["creationSource"] = json!("provider");
    let (answer, _) = decide(&watch, Some(provider_child), "event-1");
    assert!(matches!(
        answer,
        Some(Err(Rejection::SubagentThreadReadOnly { .. }))
    ));

    // An agent's watch racing a Stop of the run that ended last is refused.
    let command = ServerCommand::decode_client(&watch).unwrap();
    let decide_state = |turn_items: Vec<Value>| {
        let mut ids = IdAllocator::seeded(["event-1"]);
        dispatch::decide(DecideInput {
            state: &ThreadState {
                thread: Some(base.clone()),
                runs: vec![
                    json!({"id": "run-1", "status": "completed", "ordinal": 1, "completedAt": "2026-01-03T00:00:00.000Z"}),
                    json!({"id": "run-2", "status": "queued", "ordinal": 2, "completedAt": null}),
                ],
                turn_items,
                ..ThreadState::default()
            },
            command: &command,
            now: Timestamp::new(NOW),
            ids: &mut ids,
            policy: &RuntimePolicy::default(),
        })
    };
    let stop_request = |status: &str| json!({"id": "i1", "runId": "run-1", "type": "run_interrupt_request", "status": status});
    assert!(matches!(
        decide_state(vec![stop_request("completed")]),
        Some(Err(Rejection::Dispatch { .. }))
    ));
    assert!(matches!(
        decide_state(vec![stop_request("cancelled")]),
        Some(Ok(_))
    ));
}

/// A provider selection command against `state`, with the registry `settings` configures.
fn select(command: Value, state: ThreadState, settings: &str) -> (Decided, usize) {
    let command = ServerCommand::decode_client(&command).unwrap();
    let mut ids = IdAllocator::seeded(["event-1", "event-2"]);
    let decided = dispatch::decide(DecideInput {
        state: &state,
        command: &command,
        now: Timestamp::new(NOW),
        ids: &mut ids,
        policy: &RuntimePolicy {
            provider_instances: registry(settings),
            ..RuntimePolicy::default()
        },
    })
    .expect("provider selection commands are claimed");
    (decided, ids.issued())
}

fn selection(kind: &str, instance: &str, model: &str) -> Value {
    json!({"type": kind, "commandId": "cmd-1", "threadId": "t1",
           "modelSelection": {"instanceId": instance, "model": model}})
}

fn on_thread(extra: ThreadState) -> ThreadState {
    ThreadState {
        thread: Some(cases()[0]["thread"].clone()),
        ..extra
    }
}

const CLAUDE_AND_CODEX: &str = r#"{"providerInstances":{"i1":{"driver":"claudeAgent"},"i2":{"driver":"codex"},"off":{"driver":"claudeAgent","enabled":false},"vaulted":{"driver":"acpRegistry","environment":[{"name":"KEY","value":"","secret":{"provider":"vault","reference":"op://k"}}]},"future":{"driver":"warpDrive"}}}"#;
const TWO_CODEX: &str =
    r#"{"providerInstances":{"i1":{"driver":"codex"},"i2":{"driver":"codex"}}}"#;

fn session(id: &str, instance: &str, status: &str) -> Value {
    json!({"id": id, "status": status, "driver": "codex", "providerInstanceId": instance,
           "updatedAt": "2026-01-02T00:00:00.000Z", "capabilities": {"sessions": {}}})
}

#[test]
fn an_unknown_or_unavailable_target_has_no_adapter() {
    for (target, detail) in [
        (
            "i9",
            "No orchestration provider adapter is registered for i9.",
        ),
        (
            "future",
            "No orchestration provider adapter is registered for future.",
        ),
        (
            "grok",
            "The legacy Grok Build ACP integration was retired. Choose another provider to continue.",
        ),
    ] {
        let (answer, allocations) = select(
            selection("thread.model-selection.set", target, "m"),
            on_thread(ThreadState::default()),
            CLAUDE_AND_CODEX,
        );
        let rejection = answer.unwrap_err();
        assert_eq!(
            rejection.to_wire(),
            json!({"_tag": "OrchestratorProviderAdapterError", "commandId": "cmd-1",
                   "providerInstanceId": target})
        );
        let error = rejection.to_dispatch_error(&"cmd-1".into(), "thread.model-selection.set");
        assert_eq!(error["detail"], detail);
        assert_eq!(allocations, 0);
    }
    // No settings were loaded: the registry is empty.
    let (answer, _) = select(
        selection("provider.switch", "i1", "m"),
        on_thread(ThreadState::default()),
        "",
    );
    assert!(matches!(answer, Err(Rejection::Caused { .. })));
}

#[test]
fn a_disabled_target_is_refused_with_its_reason() {
    let (answer, allocations) = select(
        selection("thread.model-selection.set", "off", "sonnet"),
        on_thread(ThreadState::default()),
        CLAUDE_AND_CODEX,
    );
    let rejection = answer.unwrap_err();
    assert_eq!(rejection.tag(), "OrchestratorDispatchError");
    let error = rejection.to_dispatch_error(&"cmd-1".into(), "thread.model-selection.set");
    assert_eq!(
        error["detail"],
        "The target provider instance is unavailable."
    );
    assert_eq!(
        error["message"],
        "The target provider instance is unavailable."
    );
    assert_eq!(allocations, 0);
    // A target waiting on its vault cannot be judged here.
    let (answer, _) = select(
        selection("thread.model-selection.set", "vaulted", "m"),
        on_thread(ThreadState::default()),
        CLAUDE_AND_CODEX,
    );
    assert!(matches!(answer, Err(Rejection::Unsupported { .. })));
}

#[test]
fn an_instance_change_waits_for_the_active_run() {
    let running = ThreadState {
        runs: vec![json!({"id": "run-1", "status": "waiting", "ordinal": 1})],
        ..ThreadState::default()
    };
    let (answer, allocations) = select(
        selection("provider.switch", "i2", "gpt-5"),
        on_thread(running.clone()),
        CLAUDE_AND_CODEX,
    );
    assert_eq!(
        answer.unwrap_err(),
        Rejection::ProviderSelectionBusy {
            command_id: "cmd-1".into(),
            thread_id: "t1".into(),
        }
    );
    assert_eq!(allocations, 0);
    // The same instance with no session to replace does not wait.
    let (answer, _) = select(
        selection("provider.switch", "i1", "opus"),
        on_thread(running),
        CLAUDE_AND_CODEX,
    );
    assert_eq!(
        answer.unwrap().events[0].to_wire()["type"],
        "thread.provider-switched"
    );
}

#[test]
fn work_that_needs_a_live_session_is_not_available_yet() {
    let unported = |command: Value, state: ThreadState, settings: &str| {
        let (answer, allocations) = select(command, on_thread(state), settings);
        assert!(
            matches!(answer, Err(Rejection::Unsupported { .. })),
            "{answer:?}"
        );
        assert_eq!(allocations, 0);
    };
    let live = |instance: &str| ThreadState {
        provider_sessions: vec![session("ps-1", instance, "ready")],
        ..ThreadState::default()
    };
    // The adapter classifies a model change inside a session it negotiated.
    unported(
        selection("thread.model-selection.set", "i1", "opus"),
        live("i1"),
        CLAUDE_AND_CODEX,
    );
    // Moving to another instance detaches the live session.
    unported(
        selection("thread.model-selection.set", "i2", "gpt-5"),
        live("i1"),
        CLAUDE_AND_CODEX,
    );
    // A shared Codex home resumes in place, replacing the current session.
    unported(
        selection("provider.switch", "i2", "gpt-5"),
        live("i1"),
        TWO_CODEX,
    );
    // A running turn takes the new selection through its session.
    let turning = ThreadState {
        runs: vec![json!({"id": "run-1", "status": "running", "ordinal": 1,
                          "providerThreadId": "pt-1", "activeAttemptId": "a-1",
                          "rootNodeId": "n-1"})],
        provider_threads: vec![json!({"id": "pt-1", "providerInstanceId": "i9",
                                      "providerSessionId": "ps-9", "nativeThreadRef": null})],
        provider_turns: vec![json!({"id": "turn-1", "providerThreadId": "pt-1",
                                    "runAttemptId": "a-1", "nodeId": "n-1",
                                    "status": "running"})],
        ..ThreadState::default()
    };
    unported(
        selection("thread.model-selection.set", "i1", "sonnet"),
        turning.clone(),
        CLAUDE_AND_CODEX,
    );
    // `provider.switch` applies nothing to a running turn.
    let (answer, _) = select(
        selection("provider.switch", "i1", "sonnet"),
        on_thread(turning),
        CLAUDE_AND_CODEX,
    );
    assert!(answer.is_ok());
}

#[test]
fn a_switch_with_no_live_session_commits_at_once() {
    // A stopped session on the old instance is not released.
    let stopped = ThreadState {
        provider_sessions: vec![session("ps-old", "i1", "stopped")],
        ..ThreadState::default()
    };
    let (answer, allocations) = select(
        selection("thread.model-selection.set", "i2", "gpt-5"),
        on_thread(stopped),
        CLAUDE_AND_CODEX,
    );
    let plan = answer.unwrap();
    assert_eq!(allocations, 1);
    assert!(plan.effects.is_empty());
    let event = plan.events[0].to_wire();
    assert_eq!(event["type"], "thread.provider-switched");
    assert_eq!(event["providerInstanceId"], "i2");
    assert_eq!(event["payload"]["providerInstanceId"], "i2");

    // Only a provider thread is left: the next turn applies the model.
    let resumable = ThreadState {
        thread: Some({
            let mut thread = cases()[0]["thread"].clone();
            thread["activeProviderThreadId"] = json!("pt-1");
            thread
        }),
        provider_threads: vec![json!({"id": "pt-1", "providerInstanceId": "i1",
                                      "nativeThreadRef": {"id": "native-1"}})],
        ..ThreadState::default()
    };
    let (answer, _) = select(
        selection("thread.model-selection.set", "i1", "opus"),
        resumable,
        CLAUDE_AND_CODEX,
    );
    let event = answer.unwrap().events[0].to_wire();
    assert_eq!(event["type"], "thread.model-selection-updated");
    assert_eq!(
        event["payload"]["modelSelection"],
        json!({"instanceId": "i1", "model": "opus"})
    );
}

#[test]
fn a_selection_decodes_as_the_original_schema_does() {
    let legacy = json!({"type": "thread.model-selection.set", "commandId": "cmd-1", "threadId": "t1",
        "modelSelection": {"provider": " i2 ", "model": " gpt-5 ",
                           "options": {"fastMode": true, "blank": "  ", "n": 1}}});
    let (answer, _) = select(legacy, on_thread(ThreadState::default()), CLAUDE_AND_CODEX);
    let event = answer.unwrap().events[0].to_wire();
    assert_eq!(
        event["payload"]["modelSelection"],
        json!({"instanceId": "i2", "model": "gpt-5", "options": [{"id": "fastMode", "value": true}]})
    );
    for bad in [
        json!({"instanceId": "i1", "model": "   "}),
        json!({"instanceId": "1abc", "model": "m"}),
        json!({"instanceId": "i1", "model": "m", "options": "fast"}),
    ] {
        let command = json!({"type": "provider.switch", "commandId": "cmd-1", "threadId": "t1",
                             "modelSelection": bad});
        let (answer, _) = select(command, on_thread(ThreadState::default()), CLAUDE_AND_CODEX);
        assert!(answer.as_ref().is_err_and(dispatch_refusal));
    }
    // A deleted thread refuses before any provider lookup.
    let mut deleted = cases()[0]["thread"].clone();
    deleted["deletedAt"] = json!(NOW);
    let (answer, _) = select(
        selection("thread.model-selection.set", "i9", "m"),
        ThreadState {
            thread: Some(deleted),
            ..ThreadState::default()
        },
        CLAUDE_AND_CODEX,
    );
    assert!(answer.as_ref().is_err_and(dispatch_refusal));
}

/// A dispatch refusal, with or without the message its cause chain ends in.
fn dispatch_refusal(rejection: &Rejection) -> bool {
    match rejection {
        Rejection::Dispatch { .. } => true,
        Rejection::Caused { rejection, .. } => dispatch_refusal(rejection),
        _ => false,
    }
}
