use rusqlite::{Transaction, params};
use serde_json::json;
use services::orch_engine::{
    completion_snapshot_sqlite::{
        load_ordinary_completion_snapshot, load_ordinary_interrupted_snapshot,
    },
    ids::{
        CheckpointScopeId, IdAllocator, NodeId, ProviderInstanceId, ProviderThreadId,
        ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    provider::AdapterEvent,
    run_completion::{RootCompletionScope, plan_completed_root_run},
    state::ThreadState,
};
use services::orchestration::db::Store;
use t3_native_server::services;

const START: &str = "2026-12-06T19:00:00.000Z";
const END: &str = "2026-12-06T19:00:01.000Z";

fn snapshot() -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id":"thread-1","providerInstanceId":"acp-fixture","activeProviderThreadId":"provider-thread-1",
            "archivedAt":null,"deletedAt":null,"updatedAt":START,"title":"Keep title"
        })),
        runs: vec![json!({
            "id":"run-1","threadId":"thread-1","ordinal":1,"providerInstanceId":"acp-fixture",
            "modelSelection":{"instanceId":"acp-fixture","model":"fixture-model"},
            "providerThreadId":"provider-thread-1","userMessageId":"message-1","rootNodeId":"node-1",
            "activeAttemptId":"attempt-1","status":"running","requestedAt":START,"startedAt":START,
            "completedAt":null,"checkpointId":null,"contextHandoffId":null
        })],
        attempts: vec![json!({
            "id":"attempt-1","runId":"run-1","attemptOrdinal":1,"rootNodeId":"node-1",
            "providerInstanceId":"acp-fixture","providerThreadId":"provider-thread-1","providerTurnId":"provider-turn-1",
            "reason":"initial","status":"running","startedAt":START,"completedAt":null
        })],
        nodes: vec![json!({
            "id":"node-1","threadId":"thread-1","runId":"run-1","parentNodeId":null,"rootNodeId":"node-1",
            "kind":"root_turn","status":"running","countsForRun":true,"providerThreadId":"provider-thread-1",
            "providerTurnId":"provider-turn-1","nativeItemRef":null,"runtimeRequestId":null,
            "checkpointScopeId":null,"startedAt":START,"completedAt":null
        })],
        provider_threads: vec![json!({
            "id":"provider-thread-1","driver":"acp","providerInstanceId":"acp-fixture","providerSessionId":"session-1",
            "appThreadId":"thread-1","ownerNodeId":"node-1","nativeThreadRef":null,"nativeConversationHeadRef":null,
            "status":"active","firstRunOrdinal":1,"lastRunOrdinal":1,"handoffIds":[],"forkedFrom":null,
            "pendingBackgroundTasks":[],"createdAt":START,"updatedAt":START
        })],
        provider_turns: vec![json!({
            "id":"provider-turn-1","providerThreadId":"provider-thread-1","nodeId":"node-1","runAttemptId":"attempt-1",
            "nativeTurnRef":null,"ordinal":1,"status":"completed","startedAt":START,"completedAt":END
        })],
        checkpoint_scopes: vec![json!({
            "id":"scope-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1","parentScopeId":null,
            "providerThreadId":"provider-thread-1","kind":"root_run","ordinalWithinParent":0,
            "advancesAppRunCount":true,"cwd":"/fixture-only","createdAt":START
        })],
        ..ThreadState::default()
    }
}

fn with_scope<T>(run: impl FnOnce(&RootCompletionScope<'_>) -> T) -> T {
    run(&RootCompletionScope {
        thread: &ThreadId::new("thread-1"),
        run: &RunId::new("run-1"),
        attempt: &RunAttemptId::new("attempt-1"),
        root_node: &NodeId::new("node-1"),
        provider_thread: &ProviderThreadId::new("provider-thread-1"),
        provider_turn: &ProviderTurnId::new("provider-turn-1"),
        checkpoint_scope: &CheckpointScopeId::new("scope-1"),
        instance: &ProviderInstanceId::new("acp-fixture"),
        driver: "acp",
    })
}

fn seed(tx: &Transaction<'_>, state: &ThreadState) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
          (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
           active_provider_thread_id, created_at, updated_at, payload_json, provider_instance_id)
         VALUES ('thread-1','project-1','Keep title','acp-fixture','approval-required','default',
                 'provider-thread-1',?1,?1,?2,'acp-fixture')",
        params![START, state.thread.as_ref().unwrap().to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
          (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,
           status,requested_at,payload_json)
         VALUES ('run-1','thread-1',1,'acp-fixture','acp-fixture','provider-thread-1','running',?1,?2)",
        params![START, state.runs[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
          (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
           provider_thread_id,provider_turn_id,status,payload_json)
         VALUES ('attempt-1','thread-1','run-1',1,'node-1','acp-fixture','acp-fixture',
                 'provider-thread-1',?1,'running',?2)",
        params![
            state.attempts[0]["providerTurnId"].as_str(),
            state.attempts[0].to_string()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
          (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,provider_turn_id,
           started_at,payload_json)
         VALUES ('node-1','thread-1','run-1','node-1','root_turn','running','provider-thread-1',
                 ?1,?2,?3)",
        params![
            state.nodes[0]["providerTurnId"].as_str(),
            START,
            state.nodes[0].to_string()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
          (provider_thread_id,thread_id,owner_node_id,provider,driver,provider_instance_id,
           provider_session_id,status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
         VALUES ('provider-thread-1','thread-1','node-1','acp-fixture','acp','acp-fixture',
                 'session-1','active',1,1,?1,?2)",
        params![START, state.provider_threads[0].to_string()],
    )
    .unwrap();

    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,
           status,started_at,completed_at,payload_json)
         VALUES ('provider-turn-1','thread-1','provider-thread-1','node-1','attempt-1',1,
                 'completed',?1,?2,?3)",
        params![START, END, state.provider_turns[0].to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_checkpoint_scopes
          (scope_id,thread_id,run_id,node_id,provider_thread_id,kind,
           ordinal_within_parent,advances_app_run_count,created_at,payload_json)
         VALUES ('scope-1','thread-1','run-1','node-1','provider-thread-1',
                 'root_run',0,1,?1,?2)",
        params![START, state.checkpoint_scopes[0].to_string()],
    )
    .unwrap();
}

#[test]
fn reads_complete_exact_fixture_from_one_transaction_and_plans_ordinary_completion() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let mut expected = snapshot();
    expected.updated_at = Timestamp::new(START);
    seed(&tx, &expected);
    with_scope(|scope| {
        let actual = load_ordinary_completion_snapshot(&tx, scope).unwrap();
        assert_eq!(expected, actual);
        let terminal = AdapterEvent::decode(&json!({
            "type":"turn.terminal","driver":"acp","providerThreadId":"provider-thread-1",
            "providerTurnId":"provider-turn-1","runOrdinal":1,"status":"completed",
            "threadDisposition":"reusable","failure":null
        }))
        .unwrap();
        let plan = plan_completed_root_run(
            &actual,
            RootCompletionScope {
                thread: scope.thread,
                run: scope.run,
                attempt: scope.attempt,
                root_node: scope.root_node,
                provider_thread: scope.provider_thread,
                provider_turn: scope.provider_turn,
                checkpoint_scope: scope.checkpoint_scope,
                instance: scope.instance,
                driver: scope.driver,
            },
            scope.instance,
            &terminal,
            &Timestamp::new(END),
            &mut IdAllocator::seeded(["run", "node", "provider", "attempt"]),
        )
        .unwrap();
        assert_eq!(plan.events.len(), 4);
    });
}

#[test]
fn completed_provider_turn_owns_the_scope_even_with_nullable_back_references() {
    for (attempt, node) in [(true, true), (true, false), (false, true)] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        let mut expected = snapshot();
        expected.updated_at = Timestamp::new(START);
        if attempt {
            expected.attempts[0]["providerTurnId"] = serde_json::Value::Null;
        }
        if node {
            expected.nodes[0]["providerTurnId"] = serde_json::Value::Null;
        }
        seed(&tx, &expected);
        let actual = with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(actual.provider_turns[0]["nodeId"], "node-1");
        assert_eq!(actual.provider_turns[0]["runAttemptId"], "attempt-1");

        // Nullable back-references do not permit a missing or foreign turn.
        tx.execute(
            "UPDATE orchestration_v2_projection_provider_turns SET run_attempt_id='other-attempt'",
            [],
        )
        .unwrap();
        assert!(with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err());
    }
}

#[test]
fn rejects_back_reference_index_mismatches_foreign_links_and_missing_json_keys() {
    for table in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        for change in [
            "provider_turn_id=NULL",
            "payload_json=json_set(payload_json,'$.providerTurnId',NULL)",
            "provider_turn_id='other-turn',payload_json=json_set(payload_json,'$.providerTurnId','other-turn')",
            "provider_turn_id=NULL,payload_json=json_remove(payload_json,'$.providerTurnId')",
        ] {
            let db = Store::open_memory().unwrap();
            let tx = db.connection().unchecked_transaction().unwrap();
            seed(&tx, &snapshot());
            tx.execute(&format!("UPDATE {table} SET {change}"), [])
                .unwrap();
            assert!(
                with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err(),
                "{table}: {change}"
            );
        }
    }
}

#[test]
fn fails_on_every_missing_root_record_or_corrupt_ownership_projection() {
    let setups = [
        "DELETE FROM orchestration_v2_projection_threads",
        "DELETE FROM orchestration_v2_projection_runs",
        "DELETE FROM orchestration_v2_projection_run_attempts",
        "DELETE FROM orchestration_v2_projection_nodes",
        "DELETE FROM orchestration_v2_projection_provider_threads",
        "DELETE FROM orchestration_v2_projection_provider_turns",
        "DELETE FROM orchestration_v2_projection_checkpoint_scopes",
        "UPDATE orchestration_v2_projection_nodes SET payload_json=json_set(payload_json,'$.threadId','foreign')",
        "UPDATE orchestration_v2_projection_provider_threads SET provider_session_id='unrelated'",
        "UPDATE orchestration_v2_projection_provider_turns SET payload_json=CAST(payload_json AS BLOB)",
        "UPDATE orchestration_v2_projection_run_attempts SET payload_json='{invalid'",
    ];
    for change in setups {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx, &snapshot());
        tx.execute(change, []).unwrap();
        assert!(
            with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err(),
            "{change}"
        );
    }
}

#[test]
fn refuses_linked_side_work_instead_of_filtering_it_away() {
    let setups = [
        "INSERT INTO orchestration_v2_projection_runtime_requests
            (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
          VALUES ('request-1','other','node-1','approval','pending','2026-12-06T19:00:00Z','{}')",
        "INSERT INTO orchestration_v2_projection_context_transfers
            (context_transfer_id,source_thread_id,target_thread_id,type,status,updated_at,payload_json)
          VALUES ('transfer-1','thread-1','other','fork','pending','2026-12-06T19:00:00Z','{}')",
        "INSERT INTO orchestration_v2_projection_nodes
            (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
          VALUES ('child','other','run-1','node-1','tool','running','{}')",
        "INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
          VALUES ('stop','thread-1','run-1',1,'run_interrupt_request','completed','2026-12-06T19:00:00Z','{}')",
    ];
    for change in setups {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx, &snapshot());
        tx.execute(change, []).unwrap();
        assert!(
            with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err(),
            "{change}"
        );
    }
}

#[test]
fn bounded_history_refs_decline_overflow_or_large_payload_instead_of_truncating() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &snapshot());
    for ordinal in 1..=9 {
        let id = format!("item-{ordinal}");
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,node_id,ordinal,type,status,updated_at,payload_json)
             VALUES (?1,'thread-1','run-1','node-1',?2,'assistant_message','completed',?3,?4)",
            params![
                id,
                ordinal,
                START,
                json!({
                    "id":id,"threadId":"thread-1","runId":"run-1","nodeId":"node-1",
                    "ordinal":ordinal,"type":"assistant_message","status":"completed"
                })
                .to_string()
            ],
        )
        .unwrap();
    }
    assert!(with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err());
    tx.execute(
        "DELETE FROM orchestration_v2_projection_turn_items WHERE ordinal=9",
        [],
    )
    .unwrap();
    assert_eq!(
        with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope))
            .unwrap()
            .turn_items
            .len(),
        8
    );
    tx.execute(
        "UPDATE orchestration_v2_projection_turn_items
         SET payload_json=json_set(payload_json,'$.text',?1) WHERE ordinal=1",
        ["x".repeat(128 * 1024)],
    )
    .unwrap();
    assert!(with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err());
}

#[tokio::test]
async fn persisted_root_snapshot_settles_without_reconstructed_state_when_side_work_is_absent() {
    use services::orch_engine::{
        effect::EffectStatus, outbox::Outbox, outbox_sqlite::SqliteOutbox,
        run_completion_sqlite::settle_ordinary_root_completion,
    };
    use services::orchestration::{
        db::DATABASE_FILE,
        events::{EventStore, ReadQuery},
    };

    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &snapshot());
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runtime_requests
         (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
         VALUES ('pending','thread-1','node-1','approval','pending',?1,'{}')",
        [START],
    )
    .unwrap();
    tx.commit().unwrap();

    let terminal = AdapterEvent::decode(&json!({
        "type":"turn.terminal","driver":"acp","providerThreadId":"provider-thread-1",
        "providerTurnId":"provider-turn-1","runOrdinal":1,"status":"completed",
        "threadDisposition":"reusable","failure":null
    }))
    .unwrap();
    let mut ids = IdAllocator::seeded(["run", "node", "provider", "attempt"]);
    let complete = |store: &Store, ids: &mut IdAllocator| {
        with_scope(|scope| {
            settle_ordinary_root_completion(
                store,
                scope,
                scope.instance,
                &terminal,
                &Timestamp::new(END),
                ids,
            )
        })
    };
    assert!(complete(&db, &mut ids).is_err());
    assert_eq!(ids.issued(), 0);
    let log_size = |db: &Store| {
        EventStore::new(db)
            .read_agent_events(&ReadQuery::default())
            .unwrap()
            .len()
    };
    assert_eq!(log_size(&db), 0);

    db.connection().execute(
        "DELETE FROM orchestration_v2_projection_runtime_requests WHERE runtime_request_id='pending'",[],
    ).unwrap();
    let stored = complete(&db, &mut ids).unwrap();
    assert_eq!(stored.len(), 4);
    assert_eq!(ids.issued(), 4);
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    assert!(complete(&db, &mut ids).is_err());
    assert_eq!(ids.issued(), 4);
    assert_eq!(log_size(&db), 4);
    let current: String = db
        .connection()
        .query_row(
            "SELECT status FROM orchestration_v2_projection_runs WHERE run_id='run-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(current, "completed");
    let outbox =
        SqliteOutbox::new(rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap());
    let pending = outbox
        .get(&"effect:checkpoint.capture:run-1".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.status, EffectStatus::Pending);
    assert_eq!(pending.attempt_count, 0);
}

fn seed_interrupted(tx: &Transaction<'_>) -> serde_json::Value {
    seed(tx, &snapshot());
    tx.execute(
        "UPDATE orchestration_v2_projection_provider_turns
         SET status='interrupted', payload_json=json_set(payload_json,'$.status','interrupted')",
        [],
    )
    .unwrap();
    let request = json!({
        "id":"turn-item:run:run-1:signal:interrupt-request",
        "threadId":"thread-1","runId":"run-1","nodeId":"node-1",
        "providerThreadId":"provider-thread-1","providerTurnId":"provider-turn-1",
        "nativeItemRef":null,"parentItemId":null,"ordinal":2,"status":"completed",
        "title":"Interrupt requested","startedAt":START,"completedAt":START,"updatedAt":START,
        "type":"run_interrupt_request","message":"Stopped by user"
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
           (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,ordinal,type,
            status,updated_at,payload_json)
         VALUES (?1,'thread-1','run-1','node-1','provider-thread-1','provider-turn-1',2,
                 'run_interrupt_request','completed',?2,?3)",
        params![request["id"].as_str(), START, request.to_string()],
    )
    .unwrap();
    request
}

#[test]
fn interruption_snapshot_admits_the_observed_turn_and_its_only_projected_stop() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let request = seed_interrupted(&tx);
    let loaded = with_scope(|scope| load_ordinary_interrupted_snapshot(&tx, scope)).unwrap();
    assert_eq!(loaded.runs[0]["status"], "running");
    assert_eq!(loaded.nodes[0]["status"], "running");
    assert_eq!(loaded.provider_turns[0]["status"], "interrupted");
    assert_eq!(loaded.turn_items, vec![request]);
    assert!(with_scope(|scope| load_ordinary_completion_snapshot(&tx, scope)).is_err());
}

#[test]
fn interrupted_snapshot_requires_exact_terminal_and_unpaired_stop_scope() {
    for update in [
        "DELETE FROM orchestration_v2_projection_turn_items",
        "UPDATE orchestration_v2_projection_provider_turns SET status='running'",
        "UPDATE orchestration_v2_projection_provider_turns SET completed_at='2026-12-06T19:00:02.000Z'",
        "UPDATE orchestration_v2_projection_turn_items SET provider_turn_id='foreign'",
        "UPDATE orchestration_v2_projection_turn_items SET payload_json=json_set(payload_json,'$.providerTurnId','foreign')",
        "UPDATE orchestration_v2_projection_turn_items SET status='pending'",
        "UPDATE orchestration_v2_projection_turn_items SET ordinal=3",
        r#"UPDATE orchestration_v2_projection_provider_turns
           SET payload_json='{"status":"interrupted",' || substr(payload_json,2)"#,
        r#"UPDATE orchestration_v2_projection_turn_items
           SET payload_json='{"message":"Stopped by user",' || substr(payload_json,2)"#,
        "UPDATE orchestration_v2_projection_turn_items
         SET type='run_interrupt_result', payload_json=json_set(payload_json,'$.type','run_interrupt_result')",
        "INSERT INTO orchestration_v2_projection_turn_items
           (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,ordinal,type,
            status,updated_at,payload_json)
         SELECT 'foreign',thread_id,run_id,node_id,provider_thread_id,provider_turn_id,3,type,
                status,updated_at,json_set(payload_json,'$.id','foreign','$.ordinal',3)
         FROM orchestration_v2_projection_turn_items",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed_interrupted(&tx);
        tx.execute(update, []).unwrap();
        assert!(
            with_scope(|scope| load_ordinary_interrupted_snapshot(&tx, scope)).is_err(),
            "unexpectedly accepted snapshot after {update}"
        );
    }
}
