use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    event::DomainEvent,
    ids::{
        NodeId, ProviderInstanceId, ProviderThreadId, ProviderTurnId, RunAttemptId, RunId,
        ThreadId, Timestamp,
    },
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_provider_turn,
        normalize_completed_root_terminal, normalize_interrupted_provider_turn,
        normalize_interrupted_root_terminal, normalize_running_provider_turn,
    },
    provider::AdapterEvent,
    store::CommitInput,
    store_read_sqlite::read_command_events,
    store_sqlite::commit_single_thread,
};
use t3_native_server::services::orchestration::{db::Store, events::EventStore};

const T: &str = "2026-12-06T19:00:00.000Z";

fn message() -> Value {
    json!({
        "type": "message.updated", "driver":"acp",
        "message": {"id":"msg-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1",
                    "role":"assistant","text":"Test text","attachments":[],
                    "createdAt":T,"updatedAt":T,"streaming":true}
    })
}

fn item() -> Value {
    json!({
        "type": "turn_item.updated", "driver":"acp",
        "turnItem": {
            "id":"item-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1",
            "providerThreadId":"native-thread","providerTurnId":"native-turn","nativeItemRef":null,
            "parentItemId":null,"ordinal":3,"status":"completed","title":null,
            "startedAt":T,"completedAt":T,"updatedAt":T,"type":"assistant_message","phase":"final_answer",
            "messageId":"msg-1","text":"Test text","streaming":false
        }
    })
}

fn normalize(wire: &Value, source: &str, raw: bool) -> Result<DomainEvent, String> {
    let event = AdapterEvent::decode(wire).map_err(|err| err.0)?;
    normalize_assistant_text(
        TextBinding {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            node: &NodeId::new("node-1"),
            driver: "acp",
            instance: &ProviderInstanceId::new("acp-fixture"),
            provider_thread: Some(&ProviderThreadId::new("native-thread")),
            provider_turn: Some(&ProviderTurnId::new("native-turn")),
        },
        &source.into(),
        &event,
        "event-1".into(),
        raw.then(|| "raw-1".into()),
        Timestamp::new(T),
    )
    .map_err(|err| err.0)
}

#[test]
fn plain_message_and_item_normalize_to_pinned_event_envelopes() {
    for (adapter, key, kind, raw) in [
        (message(), "message", "message.updated", true),
        (item(), "turnItem", "turn-item.updated", false),
    ] {
        let output = normalize(&adapter, "acp-fixture", raw).unwrap();
        let mut expected = json!({
            "id":"event-1","type":kind,"threadId":"thread-1","runId":"run-1","nodeId":"node-1",
            "driver":"acp","providerInstanceId":"acp-fixture","occurredAt":T,"payload":adapter[key]
        });
        if raw {
            expected["rawEventId"] = json!("raw-1");
        }
        assert_eq!(output.to_wire(), expected);
        assert_eq!(DomainEvent::decode(&expected).unwrap(), output);
    }
}

#[test]
fn wrong_bindings_and_extended_adapter_body_are_refused() {
    assert!(normalize(&message(), "different-instance", true).is_err());
    let mut wrong_driver = message();
    wrong_driver["driver"] = json!("different-driver");
    assert!(normalize(&wrong_driver, "acp-fixture", true).is_err());
    for (field, wrong) in [
        ("threadId", json!("other-thread")),
        ("runId", json!("other-run")),
        ("nodeId", json!("other-node")),
        ("providerThreadId", json!("other-provider-thread")),
        ("providerTurnId", json!("other-provider-turn")),
        ("runId", Value::Null),
    ] {
        let mut wrong_item = item();
        wrong_item["turnItem"][field] = wrong;
        assert!(
            normalize(&wrong_item, "acp-fixture", true).is_err(),
            "{field}"
        );
    }
    let mut extra = message();
    extra["providerInstanceId"] = json!("spoofed");
    assert!(normalize(&extra, "acp-fixture", true).is_err());
}

#[test]
fn rejects_non_text_special_cases_and_malformed_contract_fields() {
    for (field, wrong) in [
        ("role", json!("user")),
        ("streaming", json!("yes")),
        ("attachments", json!([{"type":"image"}])),
        ("updatedAt", json!("yesterday")),
        ("workflowScript", json!(true)),
    ] {
        let mut wrong_message = message();
        wrong_message["message"][field] = wrong;
        assert!(
            normalize(&wrong_message, "acp-fixture", false).is_err(),
            "{field}"
        );
    }
    for (field, wrong) in [
        ("type", json!("file_change")),
        ("nativeItemRef", json!({"kind":"fake"})),
        ("textOmitted", json!(true)),
        ("phase", json!("other")),
        ("ordinal", json!(9_007_199_254_740_992u64)),
        ("status", json!("other")),
    ] {
        let mut wrong_item = item();
        wrong_item["turnItem"][field] = wrong;
        assert!(
            normalize(&wrong_item, "acp-fixture", false).is_err(),
            "{field}"
        );
    }
    let unsupported = json!({"type":"command_output.delta","driver":"acp","threadId":"thread-1","itemId":"item-1","chunk":"output"});
    assert!(normalize(&unsupported, "acp-fixture", true).is_err());
}

#[test]
fn normalized_text_and_provider_binding_survive_append_and_bounded_replay() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let output = normalize(&message(), "acp-fixture", true).unwrap();
    // This supplies a valid command envelope for the commit seam, not a
    // dispatched command or an assertion about a real provider session.
    let command = ServerCommand::decode_client(&json!({
        "type": "message.dispatch", "commandId": "fixture-command", "threadId": "thread-1",
        "messageId": "user-msg-1", "text": "Test prompt", "createdBy": "user",
        "creationSource": "web", "attachments": [], "dispatchMode": {"type":"start_immediately"}
    }))
    .unwrap();
    let result = commit_single_thread(
        &db,
        CommitInput {
            command: &command,
            accepted_at: Timestamp::new(T),
            events: std::slice::from_ref(&output),
            effects: &[],
            cancel_unsettled: None,
        },
        |_, _| Ok(()),
    )
    .unwrap();
    assert!(result.result.committed);
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    let replay = read_command_events(&EventStore::new(&db), command.command_id()).unwrap();
    assert_eq!(replay, result.result.stored_events);
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].event, output);
}

fn terminal() -> Value {
    // Pinned RunExecutionService.test.ts rootTerminalEvent("completed").
    json!({
        "type":"turn.terminal", "driver":"acp", "providerThreadId":"native-thread",
        "providerTurnId":"native-turn", "runOrdinal":1, "status":"completed",
        "threadDisposition":"reusable", "failure":null
    })
}

fn terminal_events(
    wire: &Value,
    source: &str,
    pending: (usize, usize, usize),
) -> Result<Vec<DomainEvent>, String> {
    terminal_events_with_status(wire, source, pending, false)
}

fn terminal_events_with_status(
    wire: &Value,
    source: &str,
    pending: (usize, usize, usize),
    interrupted: bool,
) -> Result<Vec<DomainEvent>, String> {
    let event = AdapterEvent::decode(wire).map_err(|err| err.0)?;
    let normalize = if interrupted {
        normalize_interrupted_root_terminal
    } else {
        normalize_completed_root_terminal
    };
    normalize(
        TextBinding {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            node: &NodeId::new("node-1"),
            driver: "acp",
            instance: &ProviderInstanceId::new("acp-fixture"),
            provider_thread: Some(&ProviderThreadId::new("native-thread")),
            provider_turn: Some(&ProviderTurnId::new("native-turn")),
        },
        &source.into(),
        &event,
        1,
        PendingNativeInputCounts {
            requests: pending.0,
            nodes: pending.1,
            turn_items: pending.2,
        },
    )
    .map_err(|err| err.0)
}

#[test]
fn normal_completed_terminal_without_native_inputs_does_not_emit_events() {
    assert!(
        terminal_events(&terminal(), "acp-fixture", (0, 0, 0))
            .unwrap()
            .is_empty()
    );
    let mut event = terminal();
    event["reason"] = json!("ordinary completion");
    event["retainedRuntimeRequestIds"] = json!([]);
    assert!(
        terminal_events(&event, "acp-fixture", (0, 0, 0))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rejects_wrong_root_terminals_and_terminal_paths_needing_other_processing() {
    assert!(terminal_events(&terminal(), "other-acp-fixture", (0, 0, 0)).is_err());
    for (field, value) in [
        ("driver", json!("other-driver")),
        ("providerThreadId", json!("other-provider-thread")),
        ("providerTurnId", json!("child-turn")),
        ("runOrdinal", json!(2)),
        ("status", json!("failed")),
        ("status", json!("interrupted")),
        ("failure", json!({})),
        ("threadDisposition", json!("broken")),
        ("reason", Value::Null),
        ("promptDropped", json!(true)),
        ("retainedRuntimeRequestIds", json!(["request-1"])),
    ] {
        let mut event = terminal();
        event[field] = value;
        assert!(
            terminal_events(&event, "acp-fixture", (0, 0, 0)).is_err(),
            "{field}"
        );
    }
    for pending in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
        assert!(
            terminal_events(&terminal(), "acp-fixture", pending).is_err(),
            "{pending:?}"
        );
    }
}

const COMPLETED: &str = "2026-12-06T19:00:01.000Z";

fn provider_turn_update() -> Value {
    json!({
        "type":"provider_turn.updated","driver":"acp","threadId":"thread-1",
        "providerTurn":{
            "id":"native-turn","providerThreadId":"native-thread","nodeId":"node-1",
            "runAttemptId":"attempt-1","nativeTurnRef":null,"ordinal":1,
            "status":"completed","startedAt":T,"completedAt":COMPLETED
        }
    })
}

fn provider_turn_event(
    wire: &Value,
    source: &str,
    native: (Option<&str>, Option<&str>),
    pending: (usize, usize, usize),
    observed_at: &str,
) -> Result<DomainEvent, String> {
    provider_turn_event_with_status(wire, source, native, pending, observed_at, false)
}

fn provider_turn_event_with_status(
    wire: &Value,
    source: &str,
    native: (Option<&str>, Option<&str>),
    pending: (usize, usize, usize),
    observed_at: &str,
    interrupted: bool,
) -> Result<DomainEvent, String> {
    let adapter = AdapterEvent::decode(wire).map_err(|err| err.0)?;
    let normalize = if interrupted {
        normalize_interrupted_provider_turn
    } else {
        normalize_completed_provider_turn
    };
    normalize(
        TextBinding {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            node: &NodeId::new("node-1"),
            driver: "acp",
            instance: &ProviderInstanceId::new("acp-fixture"),
            provider_thread: Some(&ProviderThreadId::new("native-thread")),
            provider_turn: Some(&ProviderTurnId::new("native-turn")),
        },
        &source.into(),
        &adapter,
        ProviderTurnUpdateScope {
            attempt: &RunAttemptId::new("attempt-1"),
            ordinal: 1,
            native_turn_id: native.0,
            native_thread_id: native.1,
            pending: PendingNativeInputCounts {
                requests: pending.0,
                nodes: pending.1,
                turn_items: pending.2,
            },
        },
        ProviderTurnEventStamp {
            event_id: "provider-turn-event-1".into(),
            raw_event_id: Some("provider-turn-raw-1".into()),
            occurred_at: Timestamp::new(observed_at),
        },
    )
    .map_err(|err| err.0)
}

#[test]
fn completed_provider_turn_preserves_the_pinned_envelope_and_explicit_native_binding() {
    let mut legacy = provider_turn_update();
    legacy.as_object_mut().unwrap().remove("threadId");
    for (adapter, native) in [
        (legacy, (None, None)),
        (
            {
                let mut turn = provider_turn_update();
                turn["retainedRuntimeRequestIds"] = json!([]);
                turn["providerTurn"]["nativeTurnRef"] =
                    json!({"driver":"acp","nativeId":"provider-turn-ref","strength":"strong"});
                turn["providerTurn"]["nativeThreadRef"] =
                    json!({"driver":"acp","nativeId":"provider-thread-ref","strength":"strong"});
                turn
            },
            (Some("provider-turn-ref"), Some("provider-thread-ref")),
        ),
    ] {
        let event =
            provider_turn_event(&adapter, "acp-fixture", native, (0, 0, 0), COMPLETED).unwrap();
        let expected = json!({
            "id":"provider-turn-event-1","type":"provider-turn.updated","threadId":"thread-1",
            "runId":"run-1","nodeId":"node-1","driver":"acp","providerInstanceId":"acp-fixture",
            "rawEventId":"provider-turn-raw-1","occurredAt":COMPLETED,"payload":adapter["providerTurn"]
        });
        assert_eq!(event.to_wire(), expected);
        assert_eq!(DomainEvent::decode(&expected).unwrap(), event);
    }
}

#[test]
fn provider_turn_update_rejects_other_attempts_scope_and_terminal_shapes() {
    let event = provider_turn_update();
    assert!(
        provider_turn_event(&event, "other-instance", (None, None), (0, 0, 0), COMPLETED).is_err()
    );
    assert!(
        provider_turn_event(
            &terminal(),
            "acp-fixture",
            (None, None),
            (0, 0, 0),
            COMPLETED
        )
        .is_err()
    );
    for (key, bad) in [
        ("driver", json!("other-driver")),
        ("threadId", json!("other-thread")),
        ("threadId", Value::Null),
        ("retainedRuntimeRequestIds", json!(["child-request"])),
    ] {
        let mut wire = event.clone();
        wire[key] = bad;
        assert!(
            provider_turn_event(&wire, "acp-fixture", (None, None), (0, 0, 0), COMPLETED).is_err(),
            "{key}"
        );
    }
    for (key, bad) in [
        ("id", json!("child-turn")),
        ("providerThreadId", json!("other-provider-thread")),
        ("nodeId", json!("child-node")),
        ("runAttemptId", json!("stale-attempt")),
        ("runAttemptId", Value::Null),
        ("ordinal", json!(2)),
        ("status", json!("running")),
        (
            "nativeTurnRef",
            json!({"driver":"acp","nativeId":"unbound","strength":"strong"}),
        ),
        ("nativeThreadRef", Value::Null),
        ("startedAt", Value::Null),
        ("completedAt", json!("2026-12-06T18:00:00Z")),
        ("promptDropped", json!(true)),
    ] {
        let mut wire = event.clone();
        wire["providerTurn"][key] = bad;
        assert!(
            provider_turn_event(&wire, "acp-fixture", (None, None), (0, 0, 0), COMPLETED).is_err(),
            "{key}"
        );
    }

    for pending in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
        assert!(
            provider_turn_event(&event, "acp-fixture", (None, None), pending, COMPLETED).is_err()
        );
    }
    assert!(provider_turn_event(&event, "acp-fixture", (None, None), (0, 0, 0), T).is_err());
    assert!(
        provider_turn_event(
            &event,
            "acp-fixture",
            (Some("expected-native-turn"), None),
            (0, 0, 0),
            COMPLETED
        )
        .is_err()
    );
}

#[test]
fn running_provider_turn_requires_first_ordinal_and_null_completion() {
    let mut running = provider_turn_update();
    running["providerTurn"]["status"] = json!("running");
    running["providerTurn"]["completedAt"] = Value::Null;
    let normalize = |wire: &Value, ordinal| {
        normalize_running_provider_turn(
            TextBinding {
                thread: &ThreadId::new("thread-1"),
                run: &RunId::new("run-1"),
                node: &NodeId::new("node-1"),
                driver: "acp",
                instance: &ProviderInstanceId::new("acp-fixture"),
                provider_thread: Some(&ProviderThreadId::new("native-thread")),
                provider_turn: Some(&ProviderTurnId::new("native-turn")),
            },
            &ProviderInstanceId::new("acp-fixture"),
            &AdapterEvent::decode(wire).unwrap(),
            ProviderTurnUpdateScope {
                attempt: &RunAttemptId::new("attempt-1"),
                ordinal,
                native_turn_id: None,
                native_thread_id: None,
                pending: PendingNativeInputCounts {
                    requests: 0,
                    nodes: 0,
                    turn_items: 0,
                },
            },
            ProviderTurnEventStamp {
                event_id: "running-provider-turn".into(),
                raw_event_id: None,
                occurred_at: Timestamp::new(T),
            },
        )
    };
    let event = normalize(&running, 1).unwrap();
    assert_eq!(event.kind.as_str(), "provider-turn.updated");
    assert_eq!(event.payload, running["providerTurn"]);
    let mut rejected = running.clone();
    rejected["providerTurn"]["ordinal"] = json!(2);
    assert!(normalize(&rejected, 2).is_err());
    rejected = running.clone();
    rejected["providerTurn"]["completedAt"] = json!(T);
    assert!(normalize(&rejected, 1).is_err());
    assert!(normalize(&provider_turn_update(), 1).is_err());
}

#[test]
fn interrupted_root_terminal_is_distinct_from_completion_or_cancel() {
    let mut wire = terminal();
    wire["status"] = json!("interrupted");
    let interrupted =
        |wire: &Value, source, pending| terminal_events_with_status(wire, source, pending, true);
    assert!(
        interrupted(&wire, "acp-fixture", (0, 0, 0))
            .unwrap()
            .is_empty()
    );
    assert!(terminal_events(&wire, "acp-fixture", (0, 0, 0)).is_err());

    wire["reason"] = json!("Stopped by user");
    wire["threadDisposition"] = json!("broken");
    assert!(
        interrupted(&wire, "acp-fixture", (0, 0, 0))
            .unwrap()
            .is_empty()
    );
    assert!(interrupted(&wire, "other-source", (0, 0, 0)).is_err());
    assert!(interrupted(&wire, "acp-fixture", (0, 1, 0)).is_err());
    for (key, replacement) in [
        ("status", json!("cancelled")),
        ("status", json!("completed")),
        (
            "failure",
            json!({"message":"not a successful interruption"}),
        ),
        ("reason", Value::Null),
        ("reason", json!("\u{0}")),
        ("reason", json!("é".repeat(32 * 1024 + 1))),
        ("threadDisposition", json!("idle")),
        ("retainedRuntimeRequestIds", json!(["still-pending"])),
        ("providerTurnId", json!("foreign")),
        ("runOrdinal", json!(2)),
    ] {
        let mut invalid = wire.clone();
        invalid[key] = replacement;
        assert!(
            interrupted(&invalid, "acp-fixture", (0, 0, 0)).is_err(),
            "{key}"
        );
    }
    wire.as_object_mut().unwrap().remove("failure");
    assert!(interrupted(&wire, "acp-fixture", (0, 0, 0)).is_err());
}

#[test]
fn interrupted_provider_turn_requires_explicit_scoped_timestamped_fact() {
    let mut wire = provider_turn_update();
    wire["providerTurn"]["status"] = json!("interrupted");
    let interrupted = |wire: &Value, observed_at, pending| {
        provider_turn_event_with_status(
            wire,
            "acp-fixture",
            (None, None),
            pending,
            observed_at,
            true,
        )
    };
    let event = interrupted(&wire, COMPLETED, (0, 0, 0)).unwrap();
    assert_eq!(event.kind.as_str(), "provider-turn.updated");
    assert_eq!(event.payload, wire["providerTurn"]);
    assert!(provider_turn_event(&wire, "acp-fixture", (None, None), (0, 0, 0), COMPLETED).is_err());
    assert!(interrupted(&wire, COMPLETED, (1, 0, 0)).is_err());
    assert!(interrupted(&wire, T, (0, 0, 0)).is_err());

    for (key, replacement) in [
        ("status", json!("cancelled")),
        ("status", json!("running")),
        ("runAttemptId", json!("foreign-attempt")),
        ("completedAt", Value::Null),
        ("completedAt", json!("2026-12-06T18:59:59.000Z")),
    ] {
        let mut invalid = wire.clone();
        invalid["providerTurn"][key] = replacement;
        assert!(
            interrupted(&invalid, COMPLETED, (0, 0, 0)).is_err(),
            "{key}"
        );
    }
    wire["providerTurn"]
        .as_object_mut()
        .unwrap()
        .remove("completedAt");
    assert!(interrupted(&wire, COMPLETED, (0, 0, 0)).is_err());
}
