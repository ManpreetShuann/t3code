use orchestration::{
    db::Store,
    events::{AgentEvent, EventStore, StoredEvent as SqliteEvent},
};
use serde_json::{Value, json};
use t3_native_server::services::{
    orch_engine::{ids::CommandId, store_read_sqlite::*},
    orchestration,
};

const NOW: &str = "2026-12-06T18:00:00Z";

fn event(id: impl Into<String>) -> AgentEvent {
    AgentEvent {
        id: id.into(),
        thread_id: "thread-1".into(),
        event_type: "run.updated".into(),
        occurred_at: NOW.into(),
        payload: json!({"id":"run-1", "status":"queued"}),
        run_id: Some("run-1".into()),
        node_id: Some("node-1".into()),
        driver: Some("acp".into()),
        provider_instance_id: Some("acp-fixture".into()),
        raw_event_id: Some("raw-1".into()),
    }
}

fn row() -> SqliteEvent {
    SqliteEvent {
        sequence: 1,
        command_id: Some("test-command".into()),
        event: json!({
            "id":"event-1","threadId":"thread-1","occurredAt":NOW,
            "type":"run.updated","payload":{"id":"run-1"},
        }),
    }
}

#[test]
fn replay_preserves_metadata_and_sequence_gaps() {
    let store = Store::open_memory().unwrap();
    let events = EventStore::new(&store);
    let first = events
        .append(Some("test-command"), &[event("first")])
        .unwrap();
    events
        .append(Some("other-command"), &[event("other")])
        .unwrap();
    let last = events
        .append(Some("test-command"), &[event("last")])
        .unwrap();

    let replay = read_command_events(&events, &CommandId::new("test-command")).unwrap();
    assert_eq!(replay.len(), 2);
    for (actual, source) in replay.iter().zip([&first[0], &last[0]]) {
        assert_eq!(actual.sequence, u64::try_from(source.sequence).unwrap());
        assert_eq!(actual.command_id.as_ref().unwrap().as_str(), "test-command");
        assert_eq!(actual.event.to_wire(), source.event);
    }
    assert_eq!(replay[0].sequence + 2, replay[1].sequence);
    assert!(
        read_command_events(&events, &CommandId::new("unknown"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn replay_checks_across_pages_and_rejects_overflow_without_a_partial_result() {
    let store = Store::open_memory().unwrap();
    let events = EventStore::new(&store);
    let command = CommandId::new("test-command");
    let initial = (0..MAX_COMMAND_REPLAY_EVENTS)
        .map(|i| event(format!("event-{i}")))
        .collect::<Vec<_>>();
    events.append(Some(command.as_str()), &initial).unwrap();

    let replay = read_command_events(&events, &command).unwrap();
    assert_eq!(replay.len(), MAX_COMMAND_REPLAY_EVENTS);
    assert_eq!(
        replay[MAX_COMMAND_REPLAY_EVENTS - 1].event.base.id.as_str(),
        "event-511"
    );

    events
        .append(Some(command.as_str()), &[event("overflow")])
        .unwrap();
    assert!(
        read_command_events(&events, &command)
            .unwrap_err()
            .0
            .contains("exceeds event limit")
    );
}

#[test]
fn replay_checks_malformed_storage_on_either_side_of_the_wire_sequence_range() {
    for sequence in [-1_i64, 0, 9_007_199_254_740_992] {
        let store = Store::open_memory().unwrap();
        let events = EventStore::new(&store);
        events
            .append(Some("test-command"), &[event("damaged")])
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE orchestration_events SET sequence = ?1 WHERE event_id = 'damaged'",
                [sequence],
            )
            .unwrap();
        assert!(read_command_events(&events, &CommandId::new("test-command")).is_err());
    }
}

#[test]
fn typed_decode_refuses_unknown_events_and_malformed_ids_metadata_and_payloads() {
    for (field, value) in [
        ("type", json!("unknown")),
        ("id", json!(" ")),
        ("threadId", json!("thread-1\0")),
        ("runId", json!(null)),
        ("nodeId", json!(15)),
        ("providerInstanceId", json!("fixture@bad")),
        ("driver", json!("9-acp")),
        ("rawEventId", json!(" raw-1")),
        ("occurredAt", json!("not a timestamp")),
        ("payload", Value::Null),
    ] {
        let mut source = row();
        source.event[field] = value;
        assert!(decode_stored_event(source).is_err(), "{field}");
    }
    let mut source = row();
    source.command_id = Some(" \u{feff}".into());
    assert!(decode_stored_event(source).is_err());

    let mut source = row();
    source.command_id = None;
    assert!(decode_stored_event(source).unwrap().command_id.is_none());
}
