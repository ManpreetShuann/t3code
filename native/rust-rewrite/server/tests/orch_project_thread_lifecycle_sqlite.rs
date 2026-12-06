use serde_json::{Value, json};
use services::orch_engine::{
    command::ServerCommand,
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{EventId, ThreadId, Timestamp},
    project_thread_lifecycle_sqlite::{
        project_existing_thread_lifecycle, project_existing_thread_lifecycle_if_current,
    },
    store::CommitInput,
    store_lifecycle_read_sqlite::load_lifecycle_snapshot,
    store_read_sqlite::read_command_events,
    store_sqlite::commit_single_thread,
};
use services::orchestration::{db::Store, events::EventStore, receipts::ReceiptStore};
use t3_native_server::services;

type ReadRow = (
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    String,
    String,
);

const FIRST: &str = "2026-12-01T12:00:00.000Z";
const SECOND: &str = "2026-12-02T12:00:00.000Z";

fn seed(store: &Store) {
    store
        .connection()
        .execute(
            "INSERT INTO orchestration_v2_projection_threads
            (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
             created_at, updated_at, archived_at, payload_json, fork_run_ids_json)
         VALUES ('thread-1', 'project-1', 'Before', 'acp-1', 'full-access', 'default',
                 ?1, ?1, NULL, ?2, '[\"prior-run\"]')",
            rusqlite::params![
                FIRST,
                json!({"id":"thread-1","title":"Before","archivedAt":null,"deletedAt":null})
                    .to_string()
            ],
        )
        .unwrap();
}

fn event(kind: &str, source: &str, payload_thread: &str, archived: Value) -> StoredEvent {
    StoredEvent {
        sequence: 2,
        command_id: None,
        event: DomainEvent::new(
            EventBase::server(
                EventId::new("event-2"),
                ThreadId::new(source),
                Timestamp::new(SECOND),
            ),
            EventKind::parse(kind).unwrap(),
            json!({
                "id": payload_thread,
                "projectId": "project-1",
                "title": "After",
                "providerInstanceId": "acp-1",
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "activeProviderThreadId": null,
                "createdAt": FIRST,
                "updatedAt": SECOND,
                "archivedAt": archived,
                "deletedAt": null,
                "guestShare": null,
                "titleRegeneration": null,
            }),
        ),
    }
}

#[test]
fn archives_then_unarchives_existing_row_and_preserves_fork_ids() {
    let store = Store::open_memory().unwrap();
    seed(&store);
    let thread = ThreadId::new("thread-1");
    for (kind, archived) in [
        ("thread.archived", json!(SECOND)),
        ("thread.unarchived", Value::Null),
    ] {
        let projected = event(kind, "thread-1", "thread-1", archived.clone());
        let tx = store.connection().unchecked_transaction().unwrap();
        project_existing_thread_lifecycle(&tx, &thread, std::slice::from_ref(&projected)).unwrap();
        tx.commit().unwrap();
        let result: ReadRow = store
            .connection()
            .query_row(
                "SELECT title, updated_at, archived_at, default_provider, provider_instance_id,
                        payload_json, fork_run_ids_json
                 FROM orchestration_v2_projection_threads WHERE thread_id = 'thread-1'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(result.0, "After");
        assert_eq!(result.1, SECOND);
        assert_eq!(result.2.as_deref(), archived.as_str());
        assert_eq!(result.3, "acp-1");
        assert_eq!(result.4.as_deref(), Some("acp-1"));
        assert_eq!(
            serde_json::from_str::<Value>(&result.5).unwrap(),
            projected.event.payload
        );
        assert_eq!(result.6, "[\"prior-run\"]");
    }
}

#[test]
fn refuses_bad_kinds_ids_and_shapes_before_writing_any_row() {
    let store = Store::open_memory().unwrap();
    seed(&store);
    let thread = ThreadId::new("thread-1");
    let tx = store.connection().unchecked_transaction().unwrap();
    let malformed = [
        event("thread.deleted", "thread-1", "thread-1", json!(SECOND)),
        event("thread.archived", "thread-2", "thread-1", json!(SECOND)),
        event("thread.archived", "thread-1", "thread-2", json!(SECOND)),
        event("thread.archived", "thread-1", "thread-1", Value::Null),
        event(
            "thread.archived",
            "thread-1",
            "thread-1",
            json!("yesterday"),
        ),
        event("thread.unarchived", "thread-1", "thread-1", json!(SECOND)),
    ];
    for bad in malformed {
        let prior = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
        assert!(project_existing_thread_lifecycle(&tx, &thread, &[prior, bad]).is_err());
    }
    let archive: Option<String> = tx
        .query_row(
            "SELECT archived_at FROM orchestration_v2_projection_threads",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(archive, None);
}

#[test]
fn never_inserts_missing_row_and_respects_caller_rollback() {
    let store = Store::open_memory().unwrap();
    let thread = ThreadId::new("thread-1");
    let projected = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
    let tx = store.connection().unchecked_transaction().unwrap();
    assert!(
        project_existing_thread_lifecycle(&tx, &thread, std::slice::from_ref(&projected)).is_err()
    );
    assert_eq!(
        tx.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_threads",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    tx.rollback().unwrap();

    seed(&store);
    let tx = store.connection().unchecked_transaction().unwrap();
    project_existing_thread_lifecycle(&tx, &thread, &[projected]).unwrap();
    tx.rollback().unwrap();
    let persisted: Option<String> = store.connection().query_row(
        "SELECT archived_at FROM orchestration_v2_projection_threads WHERE thread_id = 'thread-1'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(persisted, None);
}

#[test]
fn refuses_tombstoned_payloads_and_never_resurrects_existing_tombstones() {
    let store = Store::open_memory().unwrap();
    seed(&store);
    let thread = ThreadId::new("thread-1");
    let tx = store.connection().unchecked_transaction().unwrap();
    let mut projected = event("thread.unarchived", "thread-1", "thread-1", Value::Null);
    projected.event.payload["deletedAt"] = json!(SECOND);
    assert!(project_existing_thread_lifecycle(&tx, &thread, &[projected]).is_err());
    tx.execute(
        "UPDATE orchestration_v2_projection_threads SET deleted_at = ?1 WHERE thread_id = 'thread-1'",
        [SECOND],
    )
    .unwrap();
    let stale = event("thread.unarchived", "thread-1", "thread-1", Value::Null);
    assert!(project_existing_thread_lifecycle(&tx, &thread, &[stale]).is_err());
    let row: (Option<String>, String) = tx
        .query_row(
            "SELECT deleted_at, title FROM orchestration_v2_projection_threads WHERE thread_id = 'thread-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row.0.as_deref(), Some(SECOND));
    assert_eq!(row.1, "Before");
}

#[test]
fn production_projection_event_and_receipt_commit_together_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    seed(&store);
    let command = ServerCommand::decode_client(&json!({
        "type": "thread.archive", "commandId": "archive-1", "threadId": "thread-1",
    }))
    .unwrap();
    let archiving = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
    let commit_input = || CommitInput {
        command: &command,
        accepted_at: Timestamp::new(SECOND),
        events: std::slice::from_ref(&archiving.event),
        effects: &[],
        cancel_unsettled: None,
    };
    let previous = load_lifecycle_snapshot(store.connection(), command.thread_id())
        .unwrap()
        .unwrap();
    let committed = commit_single_thread(&store, commit_input(), |tx, events| {
        project_existing_thread_lifecycle_if_current(
            tx,
            command.thread_id(),
            previous.raw_payload(),
            events,
        )
    })
    .unwrap();
    assert!(committed.result.committed);
    drop(store);

    let store = Store::open(dir.path()).unwrap();
    let archived: String = store
        .connection()
        .query_row(
            "SELECT archived_at FROM orchestration_v2_projection_threads WHERE thread_id='thread-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(archived, SECOND);
    let receipt = ReceiptStore::new(&store)
        .get_thread("archive-1")
        .unwrap()
        .unwrap();
    assert_eq!(
        u64::try_from(receipt.result_sequence).unwrap(),
        committed.result.sequence
    );
    let persisted = read_command_events(&EventStore::new(&store), command.command_id()).unwrap();
    assert_eq!(persisted, committed.result.stored_events);
    assert!(
        !commit_single_thread(&store, commit_input(), |_, _| panic!(
            "replay never projects"
        ))
        .unwrap()
        .result
        .committed
    );
}

fn read_payload(store: &Store) -> String {
    store.connection().query_row(
        "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id = 'thread-1'",
        [],
        |row| row.get(0),
    ).unwrap()
}

#[test]
fn stale_archive_rolls_back_event_and_receipt_after_same_timestamp_edit() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    seed(&store);
    let command = ServerCommand::decode_client(&json!({
        "type": "thread.archive", "commandId": "stale-archive", "threadId": "thread-1",
    }))
    .unwrap();
    let previous = load_lifecycle_snapshot(store.connection(), command.thread_id())
        .unwrap()
        .unwrap();
    let competing_writer = Store::open(dir.path()).unwrap();
    let new_payload = json!({"id": "thread-1", "title": "Competing title", "archivedAt": null, "deletedAt": null}).to_string();
    competing_writer
        .connection()
        .execute(
            "UPDATE orchestration_v2_projection_threads SET title = 'Competing title',
            payload_json = ?1 WHERE thread_id = 'thread-1'",
            [&new_payload],
        )
        .unwrap();

    let archive = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
    let result = commit_single_thread(
        &store,
        CommitInput {
            command: &command,
            accepted_at: Timestamp::new(SECOND),
            events: std::slice::from_ref(&archive.event),
            effects: &[],
            cancel_unsettled: None,
        },
        |tx, events| {
            project_existing_thread_lifecycle_if_current(
                tx,
                command.thread_id(),
                previous.raw_payload(),
                events,
            )
        },
    );
    assert!(matches!(result, Err(err) if err.0 == "thread lifecycle projection conflict"));
    assert!(
        ReceiptStore::new(&store)
            .get("stale-archive")
            .unwrap()
            .is_none()
    );
    assert!(
        EventStore::new(&store)
            .read_by_command_id("stale-archive")
            .unwrap()
            .is_empty()
    );
    assert_eq!(read_payload(&store), new_payload);
    let row: (String, String, Option<String>) = store
        .connection()
        .query_row(
            "SELECT title, updated_at, archived_at FROM orchestration_v2_projection_threads
         WHERE thread_id = 'thread-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, ("Competing title".into(), FIRST.into(), None));
}

#[test]
fn snapshot_guard_requires_exact_bytes_and_one_event_and_conceals_missing_row() {
    let store = Store::open_memory().unwrap();
    let thread = ThreadId::new("thread-1");
    {
        let tx = store.connection().unchecked_transaction().unwrap();
        let archive = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
        assert_eq!(
            project_existing_thread_lifecycle_if_current(&tx, &thread, "{}", &[archive])
                .unwrap_err()
                .0,
            "thread lifecycle projection conflict",
        );
    }
    seed(&store);
    let previous_payload = read_payload(&store);
    let tx = store.connection().unchecked_transaction().unwrap();
    let archive = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
    assert_eq!(
        project_existing_thread_lifecycle_if_current(
            &tx,
            &thread,
            &format!(" {previous_payload}"),
            std::slice::from_ref(&archive),
        )
        .unwrap_err()
        .0,
        "thread lifecycle projection conflict",
    );
    for invalid_events in [vec![], vec![archive.clone(), archive]] {
        assert!(
            project_existing_thread_lifecycle_if_current(
                &tx,
                &thread,
                &previous_payload,
                &invalid_events
            )
            .is_err()
        );
    }
    assert_eq!(read_payload(&store), previous_payload);
    tx.execute(
        "UPDATE orchestration_v2_projection_threads SET payload_json = CAST(payload_json AS BLOB)",
        [],
    )
    .unwrap();
    let archive = event("thread.archived", "thread-1", "thread-1", json!(SECOND));
    assert_eq!(
        project_existing_thread_lifecycle_if_current(&tx, &thread, &previous_payload, &[archive])
            .unwrap_err()
            .0,
        "thread lifecycle projection conflict",
    );
}
