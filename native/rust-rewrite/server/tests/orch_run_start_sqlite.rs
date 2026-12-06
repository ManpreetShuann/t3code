use serde_json::json;
use t3_native_server::services::{
    orch_engine::{
        event::{DomainEvent, EventBase, EventKind},
        ids::{
            EventId, NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId,
            RunId, ThreadId, Timestamp,
        },
        run_start_sqlite::{RunStartTarget, write_ordinary_root_start},
    },
    orchestration::db::{Store, StoreError},
};

const NOW: &str = "2026-12-06T20:00:00Z";

struct Fixture {
    thread: ThreadId,
    run: RunId,
    attempt: RunAttemptId,
    node: NodeId,
    provider_thread: ProviderThreadId,
    provider_session: ProviderSessionId,
    instance: ProviderInstanceId,
}

impl Fixture {
    fn new() -> Self {
        Self {
            thread: ThreadId::new("thread-1"),
            run: RunId::new("run-1"),
            attempt: RunAttemptId::new("attempt-1"),
            node: NodeId::new("node-1"),
            provider_thread: ProviderThreadId::new("provider-thread-1"),
            provider_session: ProviderSessionId::new("provider-session-1"),
            instance: ProviderInstanceId::new("fixture-acp"),
        }
    }

    fn target(&self) -> RunStartTarget<'_> {
        RunStartTarget {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            root_node: &self.node,
            provider_thread: &self.provider_thread,
            provider_session: &self.provider_session,
            instance: &self.instance,
            driver: "acp",
        }
    }

    fn events(&self) -> [DomainEvent; 5] {
        [
            ("provider-session.updated", json!({"id":self.provider_session,"status":"ready"})),
            ("provider-thread.updated", json!({"id":self.provider_thread,"status":"active",
                "appThreadId":self.thread,"providerSessionId":self.provider_session})),
            ("run.updated", json!({"id":self.run,"threadId":self.thread,"activeAttemptId":self.attempt,"status":"running"})),
            ("run-attempt.updated", json!({"id":self.attempt,"runId":self.run,"status":"running"})),
            ("node.updated", json!({"id":self.node,"runId":self.run,"status":"running"})),
        ].into_iter().enumerate().map(|(index, (tag, payload))| {
            let mut base = EventBase::server(EventId::new(format!("start-{index}")), self.thread.clone(), Timestamp::new(NOW));
            base.provider_instance_id = Some(self.instance.clone());
            if index < 2 { base.driver = Some("acp".into()); }
            else { base.run_id = Some(self.run.clone()); base.node_id = Some(self.node.clone()); }
            DomainEvent::new(base, EventKind::parse(tag).unwrap(), payload)
        }).collect::<Vec<_>>().try_into().unwrap()
    }

    fn seed(&self, store: &Store, attempt: &str) {
        let payload = json!({"id":self.run,"threadId":self.thread,"status":"starting","activeAttemptId":attempt});
        store
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_projection_runs
             (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
             VALUES (?1,?2,1,'fixture','starting',?3,?4)",
                (
                    self.run.as_str(),
                    self.thread.as_str(),
                    NOW,
                    payload.to_string(),
                ),
            )
            .unwrap();
    }
}

fn update_fixture_run(tx: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE orchestration_v2_projection_runs
        SET status='running',payload_json=json_set(payload_json,'$.status','running')
        WHERE run_id='run-1' AND thread_id='thread-1'",
        [],
    )?;
    Ok(())
}

fn count(store: &Store, table: &str) -> i64 {
    store
        .connection()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn records_five_ordered_start_events_once_with_no_receipt_or_effect() {
    let fixture = Fixture::new();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    fixture.seed(&store, fixture.attempt.as_str());
    let events = fixture.events();
    let stored = write_ordinary_root_start(&store, fixture.target(), &events, |tx, batch| {
        assert_eq!(batch.len(), 5);
        update_fixture_run(tx)
    })
    .unwrap();
    assert!(stored.iter().all(|row| row.command_id.is_none()));
    assert!(
        stored
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence)
    );
    drop(store);

    let reopened = Store::open(dir.path()).unwrap();
    assert!(
        write_ordinary_root_start(&reopened, fixture.target(), &events, |_, _| {
            panic!("already running may not be started again")
        })
        .is_err()
    );
    assert_eq!(count(&reopened, "orchestration_events"), 5);
    assert_eq!(count(&reopened, "orchestration_command_receipts"), 0);
    assert_eq!(count(&reopened, "orchestration_v2_effect_outbox"), 0);
}

#[test]
fn stale_targets_and_projection_fault_roll_back_the_event_append() {
    let fixture = Fixture::new();
    let store = Store::open_memory().unwrap();
    fixture.seed(&store, "replacement");
    let events = fixture.events();
    assert!(
        write_ordinary_root_start(&store, fixture.target(), &events, |_, _| {
            panic!("replacement attempt may not project")
        })
        .is_err()
    );
    store
        .connection()
        .execute(
            "UPDATE orchestration_v2_projection_runs SET
        payload_json=json_set(payload_json,'$.activeAttemptId','attempt-1')",
            [],
        )
        .unwrap();

    let mut bad = fixture.events();
    bad[3].payload["runId"] = json!("foreign-run");
    assert!(
        write_ordinary_root_start(&store, fixture.target(), &bad, |_, _| {
            panic!("foreign payload may not project")
        })
        .is_err()
    );
    assert!(write_ordinary_root_start(&store, fixture.target(), &events, |_, _| Ok(())).is_err());
    assert!(
        write_ordinary_root_start(&store, fixture.target(), &events, |tx, _| {
            update_fixture_run(tx)?;
            Err(StoreError("fixture projection failure".into()))
        })
        .is_err()
    );
    let status: String = store
        .connection()
        .query_row(
            "SELECT status FROM orchestration_v2_projection_runs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "starting");
    assert_eq!(count(&store, "orchestration_events"), 0);
}
