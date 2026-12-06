use orchestration::{
    db::Store,
    events::{AgentEvent, EventStore, StoredEvent as SqliteEvent},
    receipts::{Aggregate, Receipt, ReceiptStore},
};
use serde_json::{Value, json};
use t3_native_server::services::{
    orch_engine::{
        ids::{CommandId, ThreadId},
        store::{CommandReceipt, ReceiptStatus, Stored},
        store_read_sqlite::*,
    },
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

fn sample_receipt() -> Receipt {
    Receipt {
        command_id: "test-command".into(),
        aggregate_kind: Aggregate::Thread,
        aggregate_id: "thread-1".into(),
        command_type: "queued-run.cancel".into(),
        accepted_at: NOW.into(),
        result_sequence: 0,
        status: "accepted".into(),
        error: None,
    }
}

fn read_sample(store: &Store) -> Stored<Option<CommandReceipt>> {
    read_thread_receipt(
        store,
        &ThreadId::new("thread-1"),
        &CommandId::new("test-command"),
    )
}

#[test]
fn receipt_preserves_sequence_zero_and_rejected_detail_or_fallback() {
    let store = Store::open_memory().unwrap();
    let writer = ReceiptStore::new(&store);
    assert!(read_sample(&store).unwrap().is_none());
    let mut sample = sample_receipt();
    writer.upsert(&sample).unwrap();
    let accepted = read_sample(&store).unwrap().unwrap();
    assert_eq!(accepted.command_id.as_str(), sample.command_id);
    assert_eq!(accepted.thread_id.as_str(), sample.aggregate_id);
    assert_eq!(accepted.command_type, sample.command_type);
    assert_eq!(accepted.accepted_at.as_str(), NOW);
    assert_eq!(accepted.result_sequence, 0);
    assert_eq!(accepted.status, ReceiptStatus::Accepted);
    assert!(accepted.error.is_none());

    sample.status = "rejected".into();
    sample.result_sequence = 17;
    for detail in [None, Some("fixture rejection".to_owned())] {
        sample.error = detail.clone();
        writer.upsert(&sample).unwrap();
        let rejected = read_sample(&store).unwrap().unwrap();
        assert_eq!(rejected.result_sequence, 17);
        assert_eq!(rejected.status, ReceiptStatus::Rejected);
        assert_eq!(rejected.error, detail);
    }
}

#[test]
fn receipt_scope_conflicts_are_indistinguishable_and_never_return_rejection_detail() {
    let store = Store::open_memory().unwrap();
    let writer = ReceiptStore::new(&store);
    let mut sample = sample_receipt();
    sample.status = "rejected".into();
    sample.error = Some("private rejection".into());
    sample.aggregate_id = "secret-other-thread".into();
    writer.upsert(&sample).unwrap();
    let cross_thread = read_sample(&store).unwrap_err();
    store
        .connection()
        .execute(
            "UPDATE orchestration_command_receipts SET error = x'FF' WHERE command_id = 'test-command'",
            [],
        )
        .unwrap();
    assert_eq!(read_sample(&store).unwrap_err(), cross_thread);

    sample.aggregate_kind = Aggregate::Project;
    sample.aggregate_id = "thread-1".into();
    writer.upsert(&sample).unwrap();
    let cross_kind = read_sample(&store).unwrap_err();
    assert_eq!(cross_kind, cross_thread);
    assert_eq!(
        cross_thread.0,
        "orchestration command receipt scope conflict"
    );
}

#[test]
fn receipt_refuses_unknown_kind_status_command_and_invalid_rows() {
    let store = Store::open_memory().unwrap();
    let writer = ReceiptStore::new(&store);
    for update in [
        "aggregate_kind = 'unexpected'",
        "aggregate_id = ' '",
        "status = 'unknown'",
        "command_type = 'legacy'",
        "result_sequence = -1",
        "result_sequence = 9007199254740992",
        "accepted_at = 'not a timestamp'",
        "error = 'an accepted receipt cannot record a rejection'",
    ] {
        writer.upsert(&sample_receipt()).unwrap();
        store.connection().execute(
            &format!("UPDATE orchestration_command_receipts SET {update} WHERE command_id = 'test-command'"),
            [],
        ).unwrap();
        assert_eq!(
            read_sample(&store).unwrap_err().0,
            "malformed orchestration command receipt",
            "{update}"
        );
    }
    assert!(
        read_thread_receipt(&store, &ThreadId::new(" "), &CommandId::new("test-command")).is_err()
    );
    assert!(read_thread_receipt(&store, &ThreadId::new("thread-1"), &CommandId::new("")).is_err());
}
