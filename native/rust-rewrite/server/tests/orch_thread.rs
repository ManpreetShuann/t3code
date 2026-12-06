use std::collections::BTreeSet;

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    decide_thread::OWNED_COMMANDS,
    decider::{DecideInput, RuntimePolicy},
    dispatch,
    errors::Rejection,
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};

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

fn decide(command: &Value, thread: Option<Value>, event_id: &str) -> (Option<Decided>, usize) {
    let command = ServerCommand::decode_client(command).unwrap();
    let mut ids = IdAllocator::seeded([event_id]);
    let decision = dispatch::decide(DecideInput {
        state: &ThreadState {
            thread,
            ..ThreadState::default()
        },
        command: &command,
        now: Timestamp::new(NOW),
        ids: &mut ids,
        policy: &RuntimePolicy::default(),
    });
    (decision, ids.issued())
}

#[test]
fn thread_matrix_matches_full_wire_events_for_each_claimed_command() {
    let mut covered = BTreeSet::new();
    for case in cases() {
        let command = &case["command"];
        covered.insert(command["type"].as_str().unwrap().to_owned());
        let (decision, identifiers) = decide(
            command,
            Some(case["thread"].clone()),
            case["event"]["id"].as_str().unwrap(),
        );
        let label = case["label"].as_str().unwrap();
        let plan = decision
            .unwrap_or_else(|| panic!("missing thread dispatch route: {label}"))
            .expect(label);
        assert_eq!(identifiers, 1, "{label}");
        assert!(plan.effects.is_empty(), "{label}");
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
    assert_eq!(
        covered,
        OWNED_COMMANDS.iter().map(|s| s.to_string()).collect()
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
            matches!(answer, Some(Err(Rejection::Dispatch { .. }))),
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
            matches!(answer, Some(Err(Rejection::Dispatch { .. }))),
            "{field}"
        );
        assert_eq!(allocations, 0);
    }

    let mut deleted = row["thread"].clone();
    deleted["deletedAt"] = json!(NOW);
    let (answer, allocations) = decide(&row["command"], Some(deleted), "unused");
    assert!(matches!(answer, Some(Err(Rejection::Dispatch { .. }))));
    assert_eq!(allocations, 0);
}

#[test]
fn unimplemented_commands_remain_unclaimed() {
    let (answer, allocations) = decide(
        &json!({"type":"thread.archive","commandId":"later","threadId":"t1"}),
        Some(cases()[0]["thread"].clone()),
        "unused",
    );
    assert!(answer.is_none());
    assert!(!dispatch::command_path_ready());
    assert_eq!(allocations, 0);
}
