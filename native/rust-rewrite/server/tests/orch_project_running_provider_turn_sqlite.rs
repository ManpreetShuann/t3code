use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use services::orch_engine::{
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{
        NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId,
        ThreadId, Timestamp,
    },
    run_start_sqlite::RunStartTarget,
};
use services::orchestration::db::Store;
use t3_native_server::services;

use t3_native_server::services::orch_engine::project_running_provider_turn_sqlite::project_running_provider_turn;

const START: &str = "2026-12-06T19:00:00.000Z";

fn with_target<T>(run: impl FnOnce(&RunStartTarget<'_>) -> T) -> T {
    run(&RunStartTarget {
        thread: &ThreadId::new("thread-1"),
        run: &RunId::new("run-1"),
        attempt: &RunAttemptId::new("attempt-1"),
        root_node: &NodeId::new("root-1"),
        provider_thread: &ProviderThreadId::new("provider-1"),
        provider_session: &ProviderSessionId::new("session-1"),
        instance: &ProviderInstanceId::new("acp-fixture"),
        driver: "acp",
    })
}

fn seed(tx: &Transaction<'_>) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,provider_instance_id,runtime_mode,interaction_mode,
          active_provider_thread_id,created_at,updated_at,payload_json)
         VALUES ('thread-1','project-1','Fixture','acp-fixture','acp-fixture','approval-required','default',
                 'provider-1',?1,?1,?2)",
        params![START,json!({"id":"thread-1","activeProviderThreadId":"provider-1","providerInstanceId":"acp-fixture",
            "runtimeMode":"approval-required","interactionMode":"default","archivedAt":null,"deletedAt":null}).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
         (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES ('run-1','thread-1',1,'acp-fixture','acp-fixture','provider-1','running',?1,?2)",
        params![START,json!({"id":"run-1","threadId":"thread-1","ordinal":1,"rootNodeId":"root-1",
            "activeAttemptId":"attempt-1","providerThreadId":"provider-1","providerInstanceId":"acp-fixture",
            "status":"running","completedAt":null}).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
         (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
          provider_thread_id,status,payload_json)
         VALUES ('attempt-1','thread-1','run-1',1,'root-1','acp-fixture','acp-fixture','provider-1','running',?1)",
        [json!({"id":"attempt-1","runId":"run-1","rootNodeId":"root-1","attemptOrdinal":1,"status":"running",
            "providerThreadId":"provider-1","providerInstanceId":"acp-fixture","reason":"initial",
            "nativeThreadId":"native-1","providerTurnId":null,"completedAt":null,
            "startedModes":{"runtimeMode":"approval-required","interactionMode":"default"}}).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
         (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,started_at,payload_json)
         VALUES ('root-1','thread-1','run-1','root-1','root_turn','running','provider-1',?1,?2)",
        params![START,json!({"id":"root-1","threadId":"thread-1","runId":"run-1","rootNodeId":"root-1",
            "kind":"root_turn","status":"running","countsForRun":true,"providerThreadId":"provider-1",
            "providerTurnId":null,"parentNodeId":null,"runtimeRequestId":null,"completedAt":null}).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
         (provider_thread_id,thread_id,provider,provider_instance_id,driver,provider_session_id,status,
          first_run_ordinal,last_run_ordinal,updated_at,payload_json)
         VALUES ('provider-1','thread-1','acp-fixture','acp-fixture','acp','session-1','active',1,1,?1,?2)",
        params![START,json!({"id":"provider-1","appThreadId":"thread-1","providerSessionId":"session-1",
            "providerInstanceId":"acp-fixture","driver":"acp","status":"active","ownerNodeId":null,
            "firstRunOrdinal":1,"lastRunOrdinal":1,"nativeThreadRef":{"driver":"acp","nativeId":"native-1","strength":"strong"}}).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
         (provider_session_id,thread_id,provider,provider_instance_id,driver,status,updated_at,payload_json)
         VALUES ('session-1','thread-1','acp-fixture','acp-fixture','acp','ready',?1,?2)",
        params![START,json!({"id":"session-1","driver":"acp","providerInstanceId":"acp-fixture","status":"ready",
            "lastError":null}).to_string()],
    ).unwrap();
}

const TURN_STARTED: &str = "2026-12-06T19:00:01.000Z";

fn event() -> StoredEvent {
    let mut base = EventBase::server(
        "event-1".into(),
        "thread-1".into(),
        Timestamp::new(TURN_STARTED),
    );
    base.run_id = Some("run-1".into());
    base.node_id = Some("root-1".into());
    base.driver = Some("acp".into());
    base.provider_instance_id = Some("acp-fixture".into());
    base.raw_event_id = Some("raw-1".into());
    StoredEvent {
        sequence: 1,
        command_id: None,
        event: DomainEvent::new(
            base,
            EventKind::parse("provider-turn.updated").unwrap(),
            json!({
                "id":"turn-1","providerThreadId":"provider-1","nodeId":"root-1",
                "runAttemptId":"attempt-1","ordinal":1,"status":"running",
                "startedAt":TURN_STARTED,"completedAt":null,
                "nativeTurnRef":{"driver":"acp","nativeId":"native-turn-1","strength":"strong"},
                "nativeThreadRef":{"driver":"acp","nativeId":"native-1","strength":"strong"},
            }),
        ),
    }
}

fn project(tx: &Transaction<'_>, native: &str, events: &[StoredEvent]) -> bool {
    with_target(|target| {
        project_running_provider_turn(tx, target, &"turn-1".into(), native, events)
    })
    .is_ok()
}

#[test]
fn inserts_only_turn_row_with_original_columns_and_no_linkage() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    let before = tx.total_changes();
    let event = event();
    assert!(project(&tx, "native-1", std::slice::from_ref(&event)));
    let (ids, ordinal, times, complete, payload) = tx.query_row(
        "SELECT provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,
                ordinal,status,started_at,completed_at,payload_json FROM orchestration_v2_projection_provider_turns",
        [],
        |r| {
            Ok((
                [r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?],
                r.get::<_, i64>(5)?,
                [r.get::<_, String>(6)?, r.get(7)?],
                r.get::<_, Option<String>>(8)?,
                r.get::<_, String>(9)?,
            ))
        },
    ).unwrap();
    assert_eq!(
        ids,
        ["turn-1", "thread-1", "provider-1", "root-1", "attempt-1"]
    );
    assert_eq!(ordinal, 1);
    assert_eq!(times, ["running", TURN_STARTED]);
    assert_eq!(complete, None);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap(),
        event.event.payload
    );
    assert!(!project(&tx, "native-1", &[event]));
    assert_eq!(tx.total_changes() - before, 1);
}

#[test]
fn accepts_null_native_turn_ref_and_no_optional_thread_ref() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    let mut event = event();
    event.event.payload["nativeTurnRef"] = Value::Null;
    event
        .event
        .payload
        .as_object_mut()
        .unwrap()
        .remove("nativeThreadRef");
    assert!(project(&tx, "native-1", &[event]));
}

#[test]
fn refuses_malformed_or_foreign_event_facts_and_stale_time() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    let before = tx.total_changes();
    for (key, value) in [
        ("id", json!("other")),
        ("providerThreadId", json!("other")),
        ("nodeId", json!("other")),
        ("runAttemptId", json!("other")),
        ("status", json!("completed")),
        ("ordinal", json!(2)),
        ("completedAt", json!(TURN_STARTED)),
        ("startedAt", json!("2026-12-06T18:59:59.000Z")),
        ("startedAt", json!("2026-12-06T19:00:03.000Z")),
        ("startedAt", json!("bad-time")),
        (
            "nativeThreadRef",
            json!({"driver":"acp","nativeId":"foreign","strength":"strong"}),
        ),
        (
            "nativeTurnRef",
            json!({"driver":"other","nativeId":"native-turn-1","strength":"strong"}),
        ),
        ("tokenUsage", json!({})),
    ] {
        let mut event = event();
        event.event.payload[key] = value;
        assert!(!project(&tx, "native-1", &[event]), "{key}");
    }
    assert!(!project(&tx, "foreign", &[event()]));
    let mut foreign = event();
    foreign.event.base.node_id = Some("other".into());
    assert!(!project(&tx, "native-1", &[foreign]));
    assert_eq!(tx.total_changes(), before);
}

#[test]
fn refuses_changed_projection_and_colliding_turns_without_upsert() {
    for mutation in [
        "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.activeAttemptId','other')",
        "UPDATE orchestration_v2_projection_provider_sessions SET status='stopped'",
        "UPDATE orchestration_v2_projection_provider_threads SET payload_json=json_set(payload_json,'$.nativeThreadRef.nativeId','other')",
        "UPDATE orchestration_v2_projection_nodes SET provider_turn_id='other'",
        "INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
         VALUES ('turn-1','foreign','foreign','foreign','foreign',1,'complete','{}')",
        "INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
         VALUES ('old-turn','thread-1','provider-1','root-1','attempt-1',1,'complete','{}')",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        tx.execute(mutation, []).unwrap();
        let before = tx.total_changes();
        assert!(!project(&tx, "native-1", &[event()]), "{mutation}");
        assert_eq!(tx.total_changes(), before);
    }
}
