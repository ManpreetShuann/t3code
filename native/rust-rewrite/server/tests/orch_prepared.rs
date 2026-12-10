//! Prepared-run, runtime-request and provider-session decisions against plans
//! captured from the original by `tools/capture-orch-prepared.mjs`.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self,
    command::ServerCommand,
    decide_run::prepared_run,
    decider::{DecideInput, RuntimePolicy},
    errors::{Rejection, RuntimeMode},
    ids::{IdAllocator, Timestamp},
    plan::{Decided, Plan},
    state::ThreadState,
};

const WORKSPACE: &str = "/capture-workspace";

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

/// Event ids are random, and the store renumbers turn-item ordinals on commit.
fn comparable(mut event: Value) -> Value {
    let object = event.as_object_mut().unwrap();
    object.remove("id");
    if object["type"] == "turn-item.updated" {
        object["payload"].as_object_mut().unwrap().remove("ordinal");
    }
    event
}

fn policy() -> RuntimePolicy {
    RuntimePolicy {
        project_workspace_root: Some(WORKSPACE.to_owned()),
        ..RuntimePolicy::default()
    }
}

fn decode(command: &Value) -> ServerCommand {
    ServerCommand::decode_internal(command).unwrap()
}

fn decide_with(
    state: &ThreadState,
    command: &ServerCommand,
    now: &str,
    policy: &RuntimePolicy,
    decide: impl FnOnce(DecideInput<'_>) -> Decided,
) -> Decided {
    let mut ids = IdAllocator::seeded((1..=40).map(|n| format!("event-{n}")));
    decide(DecideInput {
        state,
        command,
        now: Timestamp::new(now),
        ids: &mut ids,
        policy,
    })
}

fn decide(state: &ThreadState, command: &ServerCommand, now: &str) -> Decided {
    decide_with(state, command, now, &policy(), |input| {
        orch_engine::dispatch::decide(input).expect("the command is decided")
    })
}

fn assert_plan(label: &str, plan: &Plan, case: &Value) {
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
        .map(|effect| json!({"id": effect.id.as_str(), "request": effect.request.to_wire()}))
        .collect();
    assert_eq!(effects, *case["effects"].as_array().unwrap(), "{label}");
}

fn cases() -> Vec<Value> {
    serde_json::from_str(include_str!("../fixtures/orch-prepared-capture.json")).unwrap()
}

#[test]
fn plans_and_refusals_match_the_original_capture() {
    let cases = cases();
    assert_eq!(cases.len(), 32);
    for case in cases {
        let label = case["label"].as_str().unwrap();
        let state = projected(&case["before"]);
        let command = decode(&case["command"]);
        let now = case["now"].as_str().unwrap();
        let retry = command.type_tag() == "prepared-run.retry";
        if case["accepted"] == true {
            // An accepted retry is followed by a preparation this server does
            // not run yet, so dispatch refuses it unrecorded; its plan is the
            // original's all the same.
            let plan = if retry {
                assert!(
                    matches!(
                        decide(&state, &command, now),
                        Err(Rejection::Unsupported { .. })
                    ),
                    "{label}"
                );
                decide_with(&state, &command, now, &policy(), prepared_run::plan_retry)
            } else {
                decide(&state, &command, now)
            };
            let plan = plan.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
            assert_plan(label, &plan, &case);
            continue;
        }
        let error = &case["error"];
        let decided = decide(&state, &command, now);
        if error["detail"] == "Command produced no domain events." {
            // The commit, not the decider, refuses a plan with no events.
            assert!(
                decided
                    .unwrap_or_else(|r| panic!("{label}: {r:?}"))
                    .is_receipt_only(),
                "{label}"
            );
            continue;
        }
        let rejection = decided.expect_err(label);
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
    }
}

fn case(label: &str) -> Value {
    cases()
        .into_iter()
        .find(|case| case["label"].as_str().unwrap().starts_with(label))
        .unwrap_or_else(|| panic!("no case {label}"))
}

fn unported(decided: Decided) -> bool {
    matches!(decided, Err(Rejection::Unsupported { .. }))
}

#[test]
fn release_resolves_the_worktree_and_the_runtime_ceiling() {
    let release = case("prepared-run.release opens");
    let command = decode(&release["command"]);
    let now = release["now"].as_str().unwrap();
    let mut state = projected(&release["before"]);

    // The project's root is loaded only on the dispatch path; without it the
    // release cannot pick a cwd yet.
    let bare = RuntimePolicy::default();
    assert!(unported(decide_with(
        &state,
        &command,
        now,
        &bare,
        |input| { orch_engine::dispatch::decide(input).unwrap() }
    )));

    state.thread.as_mut().unwrap()["worktreePath"] = json!("/worktrees/feature");
    let plan = decide_with(&state, &command, now, &bare, |input| {
        orch_engine::dispatch::decide(input).unwrap()
    })
    .unwrap();
    assert_eq!(plan.events[0].payload["cwd"], "/worktrees/feature");

    let ceiling = RuntimePolicy {
        max_runtime_mode: Some(RuntimeMode::Auto),
        organization: "Acme".into(),
        ..policy()
    };
    let rejection = decide_with(&state, &command, now, &ceiling, |input| {
        orch_engine::dispatch::decide(input).unwrap()
    })
    .unwrap_err();
    assert_eq!(rejection.tag(), "OrchestratorDispatchError");
    assert_eq!(
        rejection.user_facing_detail().as_deref(),
        Some("Acme limits threads to Auto. Switch this thread's mode to continue.")
    );
}

#[test]
fn retry_refuses_a_thread_that_moved_away() {
    let retry = case("prepared-run.retry restarts a failed");
    let command = decode(&retry["command"]);
    let mut state = projected(&retry["before"]);
    state.thread.as_mut().unwrap()["handoff"] = json!({"state": "departed", "label": "Laptop"});
    let rejection = decide(&state, &command, retry["now"].as_str().unwrap()).unwrap_err();
    assert_eq!(rejection.tag(), "OrchestratorThreadMovedError");
    assert_eq!(rejection.to_wire()["label"], "Laptop");
}

#[test]
fn answers_are_checked_as_the_original_schema_checks_them() {
    let question = case("runtime-request.respond answers a live question");
    let state = projected(&question["before"]);
    let now = question["now"].as_str().unwrap();
    for (value, detail) in [
        (
            json!(null),
            "Expected string | array | object\n  at [\"color\"]",
        ),
        (json!(["Blue", 4]), "Expected string\n  at [\"color\"][1]"),
        (
            json!({"choice": "Blue"}),
            "Missing key\n  at [\"color\"][\"answers\"]",
        ),
        (
            json!({"answers": "Blue"}),
            "Expected array\n  at [\"color\"][\"answers\"]",
        ),
        (
            json!({"answers": [1]}),
            "Expected string\n  at [\"color\"][\"answers\"][0]",
        ),
    ] {
        let mut command = question["command"].clone();
        command["answers"] = json!({"color": value});
        let rejection = decide(&state, &decode(&command), now).unwrap_err();
        assert_eq!(rejection.user_facing_detail().as_deref(), Some(detail));
    }
}

#[test]
fn a_question_answered_by_message_waits_for_the_message_seam() {
    let cancel = case("runtime-request.respond cancels a question answered by message");
    let state = projected(&cancel["before"]);
    let mut command = cancel["command"].clone();
    command.as_object_mut().unwrap().remove("decision");
    command["answers"] = json!({"color": "Blue"});
    assert!(unported(decide(
        &state,
        &decode(&command),
        cancel["now"].as_str().unwrap()
    )));
}

#[test]
fn a_caller_under_a_dispatch_mode_limit_is_not_answered_yet() {
    let limited = RuntimePolicy {
        dispatch_mode_limit: Some(RuntimeMode::Auto),
        ..policy()
    };
    for label in [
        "runtime-request.respond accepts a live approval",
        "prepared-run.release opens",
        "provider-session.detach detaches",
    ] {
        let case = case(label);
        let state = projected(&case["before"]);
        let command = decode(&case["command"]);
        assert!(
            unported(decide_with(
                &state,
                &command,
                case["now"].as_str().unwrap(),
                &limited,
                |input| orch_engine::dispatch::decide(input).unwrap()
            )),
            "{label}"
        );
    }
}
