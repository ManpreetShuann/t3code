//! Regression coverage for reusing the delivery fence after an inert adapter
//! observation, on the transaction that would ingest its first running fact.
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

fn check(tx: &Transaction<'_>, generation: u32) -> bool {
    let claim = StartDeliveryClaim {
        effect: &"start-effect".into(),
        worker_id: "worker-1",
        claim_attempt_count: generation,
    };
    with_target(|target| require_claimed_ordinary_start_delivery(tx, &claim, target)).is_ok()
}

#[test]
fn rechecks_the_generation_after_release_even_if_the_same_owner_reclaims() {
    let dir = tempfile::tempdir().unwrap();
    let app = Store::open(dir.path()).unwrap();
    let tx = app.connection().unchecked_transaction().unwrap();
    seed(&tx);
    seed_claim(&tx);
    tx.commit().unwrap();

    let original_generation = 2;
    let tx = app.connection().unchecked_transaction().unwrap();
    assert!(check(&tx, original_generation));
    tx.commit().unwrap();

    // An observation from generation 2 is now held outside the transaction.
    // A fixture transition simulates the same worker reclaiming the effect.
    let rival = Store::open(dir.path()).unwrap();
    let tx = rival.connection().unchecked_transaction().unwrap();
    tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='pending',lease_owner=NULL WHERE effect_id='start-effect'",
        [],
    )
    .unwrap();
    tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='running',lease_owner='worker-1',attempt_count=3 WHERE effect_id='start-effect'",
        [],
    ).unwrap();
    tx.commit().unwrap();

    let before = app.connection().total_changes();
    let tx = app.connection().unchecked_transaction().unwrap();
    assert!(!check(&tx, original_generation));
    assert!(check(&tx, 3));
    tx.commit().unwrap();
    assert_eq!(app.connection().total_changes(), before);
}

#[test]
fn refuses_observation_if_its_matching_first_turn_is_already_recorded() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    seed_claim(&tx);
    assert!(check(&tx, 2));
    tx.commit().unwrap();

    let tx = db.connection().unchecked_transaction().unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns
         (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,
          status,started_at,completed_at,payload_json)
         VALUES ('turn-1','thread-1','provider-1','root-1','attempt-1',1,'running',?1,NULL,?2)",
        params![
            START,
            json!({"id":"turn-1","providerThreadId":"provider-1","nodeId":"root-1",
            "runAttemptId":"attempt-1","ordinal":1,"status":"running","startedAt":START,
            "completedAt":null,"nativeTurnRef":null})
            .to_string()
        ],
    )
    .unwrap();
    tx.commit().unwrap();

    let before = db.connection().total_changes();
    let tx = db.connection().unchecked_transaction().unwrap();
    assert!(!check(&tx, 2));
    tx.rollback().unwrap();
    assert_eq!(db.connection().total_changes(), before);
}

#[test]
fn refuses_observation_if_the_same_generation_payload_loses_run_binding() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    seed_claim(&tx);
    assert!(check(&tx, 2));
    tx.commit().unwrap();

    let tx = db.connection().unchecked_transaction().unwrap();
    tx.execute(
        "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id='start-effect'",
        [r#"{"type":"provider-turn.start","runId":"other","runId":"run-1"}"#],
    )
    .unwrap();
    tx.commit().unwrap();

    let tx = db.connection().unchecked_transaction().unwrap();
    assert!(!check(&tx, 2));
}
