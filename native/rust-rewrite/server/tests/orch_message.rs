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
    let mut ids = IdAllocator::seeded(["event-msg", "event-item"]);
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
        (json!("new"), json!({"attachments":[]})),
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
