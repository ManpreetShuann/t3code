//! The event log and the command receipts, on a database the store creates.

use serde_json::{Value, json};
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::orchestration::events::{
    AgentEvent, EventStore, ProjectEvent, ReadQuery,
};
use t3_native_server::services::orchestration::receipts::{Aggregate, Receipt, ReceiptStore};
use tempfile::TempDir;

fn event(id: &str, thread_id: &str, event_type: &str, payload: Value) -> AgentEvent {
    AgentEvent {
        id: id.to_owned(),
        thread_id: thread_id.to_owned(),
        event_type: event_type.to_owned(),
        occurred_at: "2026-01-02T00:00:00.000Z".to_owned(),
        payload,
        run_id: Some("r1".to_owned()),
        node_id: None,
        driver: Some("claude".to_owned()),
        provider_instance_id: Some("i1".to_owned()),
        raw_event_id: None,
    }
}

#[test]
fn appended_events_number_each_thread_s_stream_from_zero() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let log = EventStore::new(&store);

    let first = log
        .append(
            Some("c1"),
            &[
                event("e1", "t1", "run.requested", json!({"runId": "r1"})),
                event("e2", "t1", "run.completed", json!({"runId": "r1"})),
            ],
        )
        .unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].sequence, 1);
    assert_eq!(first[1].sequence, 2);
    assert_eq!(first[0].command_id.as_deref(), Some("c1"));
    assert_eq!(first[0].event["type"], "run.requested");

    // Another thread starts its own stream, and the sequence keeps rising.
    let other = log
        .append(Some("c2"), &[event("e3", "t2", "run.requested", json!({}))])
        .unwrap();
    assert_eq!(other[0].sequence, 3);

    let versions: Vec<i64> = store
        .connection()
        .prepare("SELECT stream_version FROM orchestration_events ORDER BY sequence")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(versions, vec![0, 1, 0]);

    assert_eq!(log.latest_agent_sequence(Some("t1")).unwrap(), 2);
    assert_eq!(log.latest_agent_sequence(Some("t2")).unwrap(), 3);
    assert_eq!(log.latest_agent_sequence(None).unwrap(), 3);
    assert_eq!(log.latest_application_sequence().unwrap(), 3);
    assert_eq!(log.pruned_through_sequence().unwrap(), None);
}

#[test]
fn a_read_filters_by_thread_type_and_sequence_and_a_command_reads_its_own() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let log = EventStore::new(&store);
    log.append(
        Some("c1"),
        &[
            event("e1", "t1", "run.requested", json!({"a": 1})),
            event("e2", "t1", "run.completed", json!({"a": 2})),
        ],
    )
    .unwrap();
    log.append(Some("c2"), &[event("e3", "t2", "run.requested", json!({}))])
        .unwrap();

    let whole = log.read_agent_events(&ReadQuery::default()).unwrap();
    assert_eq!(whole.len(), 3);

    let one_thread = log
        .read_agent_events(&ReadQuery {
            thread_id: Some("t1".to_owned()),
            ..ReadQuery::default()
        })
        .unwrap();
    assert_eq!(one_thread.len(), 2);

    let after = log
        .read_agent_events(&ReadQuery {
            after_sequence: 1,
            ..ReadQuery::default()
        })
        .unwrap();
    assert_eq!(
        after.iter().map(|row| row.sequence).collect::<Vec<_>>(),
        [2, 3]
    );

    let through = log
        .read_agent_events(&ReadQuery {
            through_sequence: Some(1),
            ..ReadQuery::default()
        })
        .unwrap();
    assert_eq!(through.len(), 1);

    let by_type = log
        .read_agent_events(&ReadQuery {
            event_type: Some("run.completed".to_owned()),
            ..ReadQuery::default()
        })
        .unwrap();
    assert_eq!(by_type.len(), 1);
    assert_eq!(by_type[0].event["type"], "run.completed");

    let limited = log
        .read_agent_events(&ReadQuery {
            limit: Some(1),
            ..ReadQuery::default()
        })
        .unwrap();
    assert_eq!(limited.len(), 1);

    let of_command = log.read_by_command_id("c1").unwrap();
    assert_eq!(of_command.len(), 2);
    assert!(log.read_by_command_id("nope").unwrap().is_empty());
}

#[test]
fn a_provider_raised_event_is_recorded_as_the_provider_s() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let log = EventStore::new(&store);
    let mut raised = event("e1", "t1", "turn-item.updated", json!({}));
    raised.raw_event_id = Some("provider-1".to_owned());
    log.append(None, &[raised]).unwrap();

    let (actor, command): (String, Option<String>) = store
        .connection()
        .query_row(
            "SELECT actor_kind, command_id FROM orchestration_events",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(actor, "provider");
    assert_eq!(command, None);
}

#[test]
fn a_project_event_keeps_its_own_stream_beside_the_threads() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let log = EventStore::new(&store);
    log.append(Some("c1"), &[event("e1", "t1", "run.requested", json!({}))])
        .unwrap();
    let payload = json!({"projectId": "p1"});
    let metadata = json!({});
    let sequence = log
        .append_project_event(&ProjectEvent {
            event_id: "pe1",
            aggregate_id: "p1",
            event_type: "project.created",
            occurred_at: "2026-01-01T00:00:00.000Z",
            command_id: Some("c2"),
            causation_event_id: None,
            correlation_id: Some("c2"),
            payload: &payload,
            metadata: &metadata,
        })
        .unwrap();
    assert_eq!(sequence, 2);

    let kinds: Vec<(String, i64)> = store
        .connection()
        .prepare(
            "SELECT aggregate_kind, stream_version FROM orchestration_events ORDER BY sequence",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        kinds,
        vec![("thread".to_owned(), 0), ("project".to_owned(), 0)]
    );
    // A thread read sees only the thread rows.
    assert_eq!(
        log.read_agent_events(&ReadQuery::default()).unwrap().len(),
        1
    );
    assert_eq!(log.latest_application_sequence().unwrap(), 2);
}

fn receipt(command_id: &str, kind: Aggregate, status: &str) -> Receipt {
    Receipt {
        command_id: command_id.to_owned(),
        aggregate_kind: kind,
        aggregate_id: "t1".to_owned(),
        command_type: "run.request".to_owned(),
        accepted_at: "2026-01-02T00:00:00.000Z".to_owned(),
        result_sequence: 7,
        status: status.to_owned(),
        error: None,
    }
}

#[test]
fn a_receipt_is_written_once_so_a_retried_command_is_caught() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let receipts = ReceiptStore::new(&store);

    assert!(
        receipts
            .insert_if_absent(&receipt("c1", Aggregate::Thread, "accepted"))
            .unwrap()
    );
    // The same command id again writes nothing and says so.
    assert!(
        !receipts
            .insert_if_absent(&receipt("c1", Aggregate::Thread, "rejected"))
            .unwrap()
    );
    let held = receipts.get("c1").unwrap().unwrap();
    assert_eq!(held.status, "accepted");
    assert_eq!(held.result_sequence, 7);
    assert_eq!(held.aggregate_kind, Aggregate::Thread);

    // An upsert replaces it.
    let mut later = receipt("c1", Aggregate::Thread, "rejected");
    later.error = Some("no such thread".to_owned());
    receipts.upsert(&later).unwrap();
    let replaced = receipts.get("c1").unwrap().unwrap();
    assert_eq!(replaced.status, "rejected");
    assert_eq!(replaced.error.as_deref(), Some("no such thread"));

    assert_eq!(
        receipts.get("nope").unwrap().map(|row| row.command_id),
        None
    );
}

#[test]
fn a_receipt_reads_only_as_the_aggregate_it_was_written_for() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let receipts = ReceiptStore::new(&store);
    receipts
        .insert_if_absent(&receipt("c1", Aggregate::Thread, "accepted"))
        .unwrap();
    receipts
        .insert_if_absent(&receipt("c2", Aggregate::Project, "accepted"))
        .unwrap();

    assert_eq!(
        receipts.get_thread("c1").unwrap().map(|row| row.command_id),
        Some("c1".to_owned())
    );
    assert_eq!(
        receipts
            .get_project("c1")
            .unwrap()
            .map(|row| row.command_id),
        None
    );
    assert_eq!(
        receipts
            .get_project("c2")
            .unwrap()
            .map(|row| row.command_id),
        Some("c2".to_owned())
    );
    assert_eq!(
        receipts.get_thread("c2").unwrap().map(|row| row.command_id),
        None
    );
}
