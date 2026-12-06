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

use t3_native_server::services::orch_engine::start_claim_delivery_sqlite::{
    StartDeliveryClaim, require_claimed_ordinary_start_delivery,
};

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

fn seed_claim(tx: &Transaction<'_>) {
    tx.execute(
        "INSERT INTO orchestration_v2_effect_outbox
         (effect_id,command_id,thread_id,effect_type,payload_json,status,attempt_count,
          available_at,lease_owner,created_at,updated_at)
         VALUES ('start-effect','start-command','thread-1','provider-turn.start',?1,
                 'running',2,?2,'worker-1',?2,?2)",
        params![r#"{"type":"provider-turn.start","runId":"run-1"}"#, START],
    )
    .unwrap();
}

fn check(tx: &Transaction<'_>) -> bool {
    let claim = StartDeliveryClaim {
        effect: &"start-effect".into(),
        worker_id: "worker-1",
        claim_attempt_count: 2,
    };
    with_target(|target| require_claimed_ordinary_start_delivery(tx, &claim, target)).is_ok()
}

#[test]
fn checks_persisted_claim_and_delivery_without_reserving() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    seed_claim(&tx);
    tx.commit().unwrap();
    drop(db);
    let db = Store::open(dir.path()).unwrap();
    let changes = db.connection().total_changes();
    let tx = db.connection().unchecked_transaction().unwrap();
    assert!(check(&tx));
    assert!(check(&tx));
    tx.rollback().unwrap();
    assert_eq!(db.connection().total_changes(), changes);
}

#[test]
fn refuses_missing_foreign_stale_and_settled_claims() {
    for mutation in [
        "DELETE FROM orchestration_v2_effect_outbox",
        "UPDATE orchestration_v2_effect_outbox SET effect_id='other'",
        "UPDATE orchestration_v2_effect_outbox SET thread_id='other'",
        "UPDATE orchestration_v2_effect_outbox SET effect_type='provider-turn.restart'",
        "UPDATE orchestration_v2_effect_outbox SET status='pending'",
        "UPDATE orchestration_v2_effect_outbox SET lease_owner=NULL",
        "UPDATE orchestration_v2_effect_outbox SET lease_owner='replacement-worker'",
        "UPDATE orchestration_v2_effect_outbox SET attempt_count=3",
        "UPDATE orchestration_v2_effect_outbox SET attempt_count=2.5",
        "UPDATE orchestration_v2_effect_outbox SET lease_expires_at=updated_at",
        "UPDATE orchestration_v2_effect_outbox SET completed_at=updated_at",
        "UPDATE orchestration_v2_effect_outbox SET last_error='error'",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        seed_claim(&tx);
        tx.execute(mutation, []).unwrap();
        assert!(!check(&tx), "{mutation}");
    }
}

#[test]
fn rejects_noncanonical_or_unbounded_typed_payloads() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    seed_claim(&tx);
    for payload in [
        r#"{"type":"provider-turn.start","runId":"other"}"#.to_owned(),
        r#"{"type":"provider-turn.restart","runId":"run-1"}"#.to_owned(),
        r#"{"type":"provider-turn.start","runId":"run-1","attemptId":"invented"}"#.to_owned(),
        r#"{"type":"provider-turn.start","runId":"other","runId":"run-1"}"#.to_owned(),
        r#"{"type":"provider-turn.start","runId":1}"#.to_owned(),
        r#"{"type":"provider-turn.start"}"#.to_owned(),
        r#"{"type":"provider-turn.start","runId":"run-1"}"#.to_owned() + &" ".repeat(32_768),
    ] {
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET payload_json=?1",
            [payload],
        )
        .unwrap();
        assert!(!check(&tx));
    }
}

#[test]
fn valid_claim_alone_cannot_authorize_changed_projection_or_begun_turn() {
    for mutation in [
        "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.activeAttemptId','other')",
        "UPDATE orchestration_v2_projection_nodes SET provider_turn_id='old-turn'",
        "UPDATE orchestration_v2_projection_provider_sessions SET status='stopped'",
        "INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
         VALUES ('old-turn','thread-1','provider-1','root-1','attempt-1',1,'complete','{}')",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        seed_claim(&tx);
        tx.execute(mutation, []).unwrap();
        assert!(!check(&tx), "{mutation}");
    }
}
