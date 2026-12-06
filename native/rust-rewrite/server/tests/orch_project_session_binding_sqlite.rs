use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use services::orch_engine::{
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{EventId, ProviderInstanceId, ProviderSessionId, ThreadId, Timestamp},
};
use services::orchestration::db::Store;
use t3_native_server::services;

use t3_native_server::services::orch_engine::project_session_binding_sqlite::{
    SessionBindingTarget, project_ready_session_binding,
};

const BEFORE: &str = "2026-12-06T19:00:00.000Z";
const NOW: &str = "2026-12-06T19:00:01.000Z";

fn session() -> Value {
    json!({"id":"session-1","providerInstanceId":"acp-fixture","driver":"acp","status":"ready",
           "createdAt":BEFORE,"updatedAt":BEFORE,"lastError":null,"cwd":"/fixture-only",
           "model":"fixture-model","capabilities":{},"extensionStatuses":[]})
}
fn seed(tx: &Transaction<'_>) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
           (thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,
            interaction_mode,created_at,updated_at,payload_json)
         VALUES ('thread-1','project-1','Keep title','acp-fixture','acp-fixture','approval-required',
                 'default',?1,?1,?2)",
        params![BEFORE,json!({"id":"thread-1","providerInstanceId":"acp-fixture","updatedAt":BEFORE,
            "archivedAt":null,"deletedAt":null,"activeProviderThreadId":null,"title":"Keep title"
        }).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
           (provider_session_id,thread_id,provider,provider_instance_id,driver,status,model,updated_at,payload_json)
         VALUES ('session-1','thread-1','acp-fixture','acp-fixture','acp','ready','preserve-denorm-model',?1,?2)",
        params![BEFORE,session().to_string()],
    ).unwrap();
}
fn with_target<T>(apply: impl FnOnce(&SessionBindingTarget<'_>) -> T) -> T {
    apply(&SessionBindingTarget {
        thread: &ThreadId::new("thread-1"),
        session: &ProviderSessionId::new("session-1"),
        instance: &ProviderInstanceId::new("acp-fixture"),
        driver: "acp",
    })
}
fn event() -> StoredEvent {
    with_target(|target| StoredEvent {
        sequence: 1,
        command_id: None,
        event: DomainEvent::new(
            EventBase::server(
                EventId::new("evt"),
                target.thread.clone(),
                Timestamp::new(NOW),
            )
            .with_provider(target.driver, target.instance.clone()),
            EventKind::parse("provider-session.attached").unwrap(),
            session(),
        ),
    })
}
fn apply(tx: &Transaction<'_>, batch: &[StoredEvent]) -> Result<(), String> {
    with_target(|target| project_ready_session_binding(tx, target, batch)).map_err(|err| err.0)
}
fn count(tx: &Transaction<'_>) -> i64 {
    tx.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_projection_provider_session_bindings",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn exact_existing_session_attachment_is_idempotent_and_does_not_replace_actor() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    let ready = event();
    apply(&tx, std::slice::from_ref(&ready)).unwrap();
    apply(&tx, &[ready]).unwrap();
    assert_eq!(count(&tx), 1);
    tx.commit().unwrap();
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let pair:(String,String)=tx.query_row(
        "SELECT provider_session_id,thread_id FROM orchestration_v2_projection_provider_session_bindings",
        [],|r|Ok((r.get(0)?,r.get(1)?)),
    ).unwrap();
    assert_eq!(pair, ("session-1".into(), "thread-1".into()));
    let actor:(String,String,String)=tx.query_row(
        "SELECT model,updated_at,payload_json FROM orchestration_v2_projection_provider_sessions",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(actor.0, "preserve-denorm-model");
    assert_eq!(actor.1, BEFORE);
    assert_eq!(serde_json::from_str::<Value>(&actor.2).unwrap(), session());
    let app:(String,Option<String>,String)=tx.query_row(
        "SELECT title,active_provider_thread_id,updated_at FROM orchestration_v2_projection_threads",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(app, ("Keep title".into(), None, NOW.into()));
}

#[test]
fn refuses_missing_stale_and_foreign_actor_or_any_other_pair() {
    let changes = [
        "DELETE FROM orchestration_v2_projection_provider_sessions",
        "UPDATE orchestration_v2_projection_provider_sessions SET thread_id=NULL",
        "UPDATE orchestration_v2_projection_provider_sessions SET thread_id='foreign'",
        "UPDATE orchestration_v2_projection_provider_sessions SET driver='other'",
        "UPDATE orchestration_v2_projection_provider_sessions SET status='stopped'",
        "UPDATE orchestration_v2_projection_provider_sessions SET payload_json=json_set(payload_json,'$.model','other')",
        "UPDATE orchestration_v2_projection_threads SET deleted_at='2026-12-06T19:00:00Z'",
        "UPDATE orchestration_v2_projection_threads SET active_provider_thread_id='elsewhere',
            payload_json=json_set(payload_json,'$.activeProviderThreadId','elsewhere')",
        "INSERT INTO orchestration_v2_projection_provider_session_bindings VALUES ('session-1','other-thread')",
        "INSERT INTO orchestration_v2_projection_provider_session_bindings VALUES ('other-session','thread-1')",
    ];
    for change in changes {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        tx.execute(change, []).unwrap();
        let before = count(&tx);
        assert!(apply(&tx, &[event()]).is_err(), "{change}");
        assert_eq!(count(&tx), before);
        let clock: String = tx
            .query_row(
                "SELECT updated_at FROM orchestration_v2_projection_threads",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(clock, BEFORE);
    }
}

#[test]
fn refuses_unsupported_event_and_rolls_back_binding_and_activity_together() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    tx.commit().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let ready = event();
    let mut bad = ready.clone();
    bad.event.kind = EventKind::parse("provider-session.updated").unwrap();
    assert!(apply(&tx, &[bad]).is_err());
    let mut bad = ready.clone();
    bad.event.payload["id"] = json!("wrong-session");
    assert!(apply(&tx, &[bad]).is_err());
    assert!(apply(&tx, &[ready.clone(), ready.clone()]).is_err());
    apply(&tx, &[ready]).unwrap();
    assert_eq!(count(&tx), 1);
    tx.rollback().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    assert_eq!(count(&tx), 0);
    let clock: String = tx
        .query_row(
            "SELECT updated_at FROM orchestration_v2_projection_threads",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(clock, BEFORE);
}
