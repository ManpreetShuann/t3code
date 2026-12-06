use orchestration::{
    db::Store,
    events::{AgentEvent, EventStore},
    receipts::{Aggregate, Receipt, ReceiptStore},
};
use serde_json::json;
use t3_native_server::services::orch_engine::{
    command::ServerCommand, command_replay_sqlite::read_early_thread_replay, errors::Rejection,
};
use t3_native_server::services::orchestration;

const NOW: &str = "2026-12-06T20:00:00Z";
const ID: &str = "command-1";

fn command() -> ServerCommand {
    ServerCommand::decode_client(&json!({
        "type":"queued-run.cancel", "commandId":ID, "threadId":"thread-1", "runId":"run-1",
    }))
    .unwrap()
}

fn receipt(sequence: i64) -> Receipt {
    Receipt {
        command_id: ID.into(),
        aggregate_kind: Aggregate::Thread,
        aggregate_id: "thread-1".into(),
        command_type: "queued-run.cancel".into(),
        accepted_at: NOW.into(),
        result_sequence: sequence,
        status: "accepted".into(),
        error: None,
    }
}

fn event(id: &str, thread: &str) -> AgentEvent {
    AgentEvent {
        id: id.into(),
        thread_id: thread.into(),
        event_type: "run.updated".into(),
        occurred_at: NOW.into(),
        payload: json!({"id":"run-1","status":"cancelled"}),
        run_id: Some("run-1".into()),
        node_id: None,
        driver: None,
        provider_instance_id: Some("acp-fixture".into()),
        raw_event_id: None,
    }
}

fn assert_refused(store: &Store) {
    assert!(matches!(
        read_early_thread_replay(store, &command()),
        Err(Rejection::Dispatch { .. })
    ));
}

#[test]
fn genuine_miss_and_receipt_only_at_zero_or_prior_thread_sequence() {
    let store = Store::open_memory().unwrap();
    let cmd = command();
    let receipts = ReceiptStore::new(&store);
    assert!(read_early_thread_replay(&store, &cmd).unwrap().is_none());
    receipts.upsert(&receipt(0)).unwrap();
    assert_eq!(
        read_early_thread_replay(&store, &cmd)
            .unwrap()
            .unwrap()
            .sequence,
        0
    );

    let events = EventStore::new(&store);
    let expected = events
        .append(Some("earlier-command"), &[event("marker", "thread-1")])
        .unwrap()[0]
        .sequence;
    let later = events
        .append(Some("later-command"), &[event("later", "thread-1")])
        .unwrap()[0]
        .sequence;
    receipts.upsert(&receipt(expected)).unwrap();
    let replay = read_early_thread_replay(&store, &cmd).unwrap().unwrap();
    assert_eq!(replay.sequence, u64::try_from(expected).unwrap());
    assert!(replay.stored_events.is_empty());
    assert!(replay.replayed);
    assert!(later > expected);
}

#[test]
fn accepts_only_complete_ordered_history_through_receipt_sequence() {
    let store = Store::open_memory().unwrap();
    let events = EventStore::new(&store);
    let first = events
        .append(Some(ID), &[event("first", "thread-1")])
        .unwrap()[0]
        .sequence;
    events
        .append(Some("other-command"), &[event("gap", "thread-1")])
        .unwrap();
    let last = events
        .append(Some(ID), &[event("last", "thread-1")])
        .unwrap()[0]
        .sequence;
    let receipts = ReceiptStore::new(&store);
    receipts.upsert(&receipt(last)).unwrap();
    let replay = read_early_thread_replay(&store, &command())
        .unwrap()
        .unwrap();
    assert_eq!(
        replay
            .stored_events
            .iter()
            .map(|row| row.sequence)
            .collect::<Vec<_>>(),
        [first as u64, last as u64]
    );
    assert_eq!(replay.sequence, last as u64);

    for wrong_sequence in [first, last + 1] {
        receipts.upsert(&receipt(wrong_sequence)).unwrap();
        assert_refused(&store);
    }
    receipts.upsert(&receipt(last)).unwrap();
    store
        .connection()
        .execute(
            "DELETE FROM orchestration_events WHERE event_id = 'last'",
            [],
        )
        .unwrap();
    assert_refused(&store);
}

#[test]
fn invalid_or_dangling_marker_and_cross_scope_rows_are_sticky() {
    let store = Store::open_memory().unwrap();
    let events = EventStore::new(&store);
    let receipts = ReceiptStore::new(&store);
    let foreign = events
        .append(Some("system"), &[event("foreign-marker", "other-thread")])
        .unwrap()[0]
        .sequence;
    for sequence in [foreign, foreign + 1] {
        receipts.upsert(&receipt(sequence)).unwrap();
        assert_refused(&store);
    }
    let own = events
        .append(Some(ID), &[event("own", "thread-1")])
        .unwrap()[0]
        .sequence;
    let cross = events
        .append(Some(ID), &[event("cross", "other-thread")])
        .unwrap()[0]
        .sequence;
    assert!(cross > own);
    receipts.upsert(&receipt(cross)).unwrap();
    assert_refused(&store);
    store
        .connection()
        .execute(
            "DELETE FROM orchestration_events WHERE event_id = 'cross'",
            [],
        )
        .unwrap();
    receipts.upsert(&receipt(own)).unwrap();
    store
        .connection()
        .execute(
            "UPDATE orchestration_events SET event_type='unrecognized' WHERE event_id='own'",
            [],
        )
        .unwrap();
    assert_refused(&store);
}

#[test]
fn preserves_same_scope_rejection_and_never_reveals_other_scope() {
    let store = Store::open_memory().unwrap();
    let receipts = ReceiptStore::new(&store);
    let mut rejected = receipt(0);
    rejected.status = "rejected".into();
    for (detail, expected) in [
        (None, "Previously rejected."),
        (Some("fixture detail".to_owned()), "fixture detail"),
    ] {
        rejected.error = detail;
        receipts.upsert(&rejected).unwrap();
        assert!(matches!(read_early_thread_replay(&store, &command()),
            Err(Rejection::CommandPreviouslyRejected { detail, .. }) if detail == expected));
    }
    rejected.aggregate_id = "other-thread".into();
    receipts.upsert(&rejected).unwrap();
    assert_refused(&store);
    rejected.aggregate_id = "thread-1".into();
    rejected.aggregate_kind = Aggregate::Project;
    receipts.upsert(&rejected).unwrap();
    assert_refused(&store);
    rejected.aggregate_kind = Aggregate::Thread;
    rejected.command_type = "queued-run.edit".into();
    receipts.upsert(&rejected).unwrap();
    assert_refused(&store);
}

#[test]
fn malformed_receipts_and_unsupported_cascade_are_never_misses() {
    let store = Store::open_memory().unwrap();
    let receipts = ReceiptStore::new(&store);
    let mut marker = receipt(0);
    marker.status = "unknown".into();
    receipts.upsert(&marker).unwrap();
    assert_refused(&store);

    let cascade = ServerCommand::decode_client(&json!({
        "type":"thread.delete", "commandId":"cascade-command", "threadId":"thread-1",
    }))
    .unwrap();
    assert!(matches!(
        read_early_thread_replay(&store, &cascade),
        Err(Rejection::Dispatch { .. })
    ));
}

#[test]
fn orphaned_events_and_over_limit_receipts_are_never_replayed_or_missed() {
    use t3_native_server::services::orch_engine::store_read_sqlite::MAX_COMMAND_REPLAY_EVENTS;

    let store = Store::open_memory().unwrap();
    let events = EventStore::new(&store);
    let entries = (0..=MAX_COMMAND_REPLAY_EVENTS)
        .map(|i| event(&format!("event-{i}"), "thread-1"))
        .collect::<Vec<_>>();
    let rows = events.append(Some(ID), &entries).unwrap();
    assert_refused(&store);
    ReceiptStore::new(&store)
        .upsert(&receipt(rows.last().unwrap().sequence))
        .unwrap();
    assert_refused(&store);
}

#[test]
fn event_store_hidden_legacy_or_project_rows_do_not_permit_partial_replay() {
    let store = Store::open_memory().unwrap();
    let events = EventStore::new(&store);
    let rows = events
        .append(
            Some(ID),
            &[event("old", "thread-1"), event("visible", "thread-1")],
        )
        .unwrap();
    ReceiptStore::new(&store)
        .upsert(&receipt(rows[1].sequence))
        .unwrap();
    assert!(
        read_early_thread_replay(&store, &command())
            .unwrap()
            .is_some()
    );
    for update in [
        "application_event_version = 1",
        "aggregate_kind = 'project'",
    ] {
        store.connection().execute(
            "UPDATE orchestration_events SET aggregate_kind='thread', application_event_version=2 WHERE event_id='old'",
            [],
        ).unwrap();
        store
            .connection()
            .execute(
                &format!("UPDATE orchestration_events SET {update} WHERE event_id='old'"),
                [],
            )
            .unwrap();
        assert_refused(&store);
    }
}
