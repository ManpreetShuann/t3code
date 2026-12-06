use rusqlite::{Transaction, params};
use serde_json::json;
use services::orch_engine::{
    ids::{
        NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId,
        ThreadId,
    },
    run_start_sqlite::RunStartTarget,
};
use services::orchestration::db::Store;
use t3_native_server::services;

use t3_native_server::services::orch_engine::start_delivery_sqlite::require_ordinary_start_delivery;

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

#[test]
fn reads_exact_committed_start_without_writing_or_claiming_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    tx.commit().unwrap();
    drop(db);
    let db = Store::open(dir.path()).unwrap();
    let changes = db.connection().total_changes();
    let tx = db.connection().unchecked_transaction().unwrap();
    with_target(|target| require_ordinary_start_delivery(&tx, target)).unwrap();
    with_target(|target| require_ordinary_start_delivery(&tx, target)).unwrap();
    tx.rollback().unwrap();
    assert_eq!(db.connection().total_changes(), changes);
}

#[test]
fn refuses_stale_attempt_foreign_provider_bindings_and_already_recorded_turns() {
    let cases=[
        "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.activeAttemptId','next-attempt')",
        "UPDATE orchestration_v2_projection_runs SET status='starting',payload_json=json_set(payload_json,'$.status','starting')",
        "UPDATE orchestration_v2_projection_provider_threads SET provider_session_id='other'",
        "UPDATE orchestration_v2_projection_provider_threads SET owner_node_id='other'",
        "UPDATE orchestration_v2_projection_provider_threads SET payload_json=json_set(payload_json,'$.ownerNodeId','root-1')",
        "UPDATE orchestration_v2_projection_provider_threads SET payload_json=json_set(payload_json,'$.nativeThreadRef.nativeId','other')",
        "UPDATE orchestration_v2_projection_provider_sessions SET status='stopped'",
        "UPDATE orchestration_v2_projection_provider_sessions SET payload_json=json_set(payload_json,'$.status','stopped')",
        "UPDATE orchestration_v2_projection_nodes SET provider_turn_id='old-turn'",
        "UPDATE orchestration_v2_projection_nodes SET payload_json=json_set(payload_json,'$.providerTurnId','old-turn')",
        "UPDATE orchestration_v2_projection_threads SET runtime_mode='auto'",
        "INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
         VALUES ('old-turn','foreign-thread','provider-1','root-1','attempt-1',1,'complete','{}')",
    ];
    for change in cases {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        tx.execute(change, []).unwrap();
        assert!(
            with_target(|target| require_ordinary_start_delivery(&tx, target)).is_err(),
            "{change}"
        );
    }
}

#[test]
fn fails_closed_on_missing_corrupt_or_overlarge_session() {
    for change in [
        "DELETE FROM orchestration_v2_projection_provider_sessions",
        "UPDATE orchestration_v2_projection_provider_sessions SET payload_json=CAST(payload_json AS BLOB)",
        "UPDATE orchestration_v2_projection_provider_sessions SET payload_json='malformed'",
        "UPDATE orchestration_v2_projection_provider_sessions SET payload_json=json_set(payload_json,'$.large',printf('%200000s',''))",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        tx.execute(change, []).unwrap();
        assert!(
            with_target(|target| require_ordinary_start_delivery(&tx, target)).is_err(),
            "{change}"
        );
    }
}
