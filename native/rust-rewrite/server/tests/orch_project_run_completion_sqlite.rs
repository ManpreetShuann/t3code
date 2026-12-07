use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use services::orch_engine::{
    effect::EffectStatus,
    event::StoredEvent,
    ids::{
        CheckpointScopeId, IdAllocator, NodeId, ProviderInstanceId, ProviderThreadId,
        ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    outbox::Outbox,
    outbox_sqlite::SqliteOutbox,
    project_run_completion_sqlite::{project_completed_root_run, project_interrupted_root_run},
    provider::AdapterEvent,
    run_completion::{CompletedRootRunPlan, RootCompletionScope, plan_completed_root_run},
    run_completion_sqlite::persist_ordinary_root_completion,
    state::ThreadState,
};
use services::orchestration::{
    db::{DATABASE_FILE, Store},
    events::{EventStore, ReadQuery},
};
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

fn plan(snapshot: &ThreadState) -> CompletedRootRunPlan {
    let terminal = AdapterEvent::decode(&json!({
        "type":"turn.terminal","driver":"acp","providerThreadId":"provider-thread-1",
        "providerTurnId":"provider-turn-1","runOrdinal":1,"status":"completed",
        "threadDisposition":"reusable","failure":null
    }))
    .unwrap();
    with_scope(|scope| {
        plan_completed_root_run(
            snapshot,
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
    })
    .unwrap()
}

fn events(snapshot: &ThreadState) -> Vec<StoredEvent> {
    plan(snapshot)
        .events
        .into_iter()
        .enumerate()
        .map(|(index, event)| StoredEvent {
            sequence: (index + 1) as u64,
            command_id: None,
            event,
        })
        .collect()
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
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,
           ordinal,status,started_at,completed_at,payload_json)
         VALUES ('provider-turn-1','thread-1','provider-thread-1','node-1','attempt-1',
                 1,?1,?2,?3,?4)",
        params![
            state.provider_turns[0]["status"].as_str().unwrap(),
            START,
            END,
            state.provider_turns[0].to_string()
        ],
    )
    .unwrap();
}

fn read_payload(tx: &Transaction<'_>, table: &str) -> Value {
    let statement = format!("SELECT payload_json FROM {table}");
    let raw: String = tx.query_row(&statement, [], |row| row.get(0)).unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn exact_planned_batch_updates_four_existing_rows_and_only_touches_app_activity() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let state = snapshot();
    let batch = events(&state);
    seed(&tx, &state);
    with_scope(|scope| project_completed_root_run(&tx, scope, &batch)).unwrap();

    for (table, event) in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_provider_threads",
    ]
    .into_iter()
    .zip(&batch)
    {
        assert_eq!(read_payload(&tx, table), event.event.payload);
        let status: String = tx
            .query_row(&format!("SELECT status FROM {table}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(event.event.payload["status"], status);
    }
    let app: (String,String,String) = tx.query_row(
        "SELECT title, active_provider_thread_id, updated_at FROM orchestration_v2_projection_threads",
        [],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).unwrap();
    assert_eq!(
        app,
        ("Keep title".into(), "provider-thread-1".into(), END.into())
    );
    let mut app_payload = state.thread.unwrap();
    app_payload["updatedAt"] = json!(END);
    assert_eq!(
        read_payload(&tx, "orchestration_v2_projection_threads"),
        app_payload
    );
    let checkpoint_link: Option<String> = tx
        .query_row(
            "SELECT checkpoint_scope_id FROM orchestration_v2_projection_nodes",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(checkpoint_link, None);
    assert!(with_scope(|scope| project_completed_root_run(&tx, scope, &batch)).is_err());
}

#[test]
fn preserves_recorded_fields_with_original_field_specific_precedence() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let mut state = snapshot();
    state.runs[0]["output"] = json!({"body":"captured old output"});
    state.runs[0]["explicitQueue"] = json!(false);
    let batch = events(&state);
    let current = &mut state.runs[0];
    current["delegatedCompletion"] = json!({"status":"latest"});
    current["restartCancelledBackgroundWork"] = json!(["recorded"]);
    current["explicitQueue"] = json!(true);
    current["output"] = json!({"body":"latest output"});
    seed(&tx, &state);
    with_scope(|scope| project_completed_root_run(&tx, scope, &batch)).unwrap();
    let persisted = read_payload(&tx, "orchestration_v2_projection_runs");
    for key in [
        "delegatedCompletion",
        "restartCancelledBackgroundWork",
        "output",
    ] {
        assert_eq!(persisted[key], state.runs[0][key]);
    }
    // Unlike output, an explicitly supplied optional field wins in ProjectionStore.
    assert_eq!(persisted["explicitQueue"], false);
}

#[test]
fn wrong_scope_missing_row_or_concurrent_nonterminal_change_writes_nothing() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let state = snapshot();
    let batch = events(&state);
    seed(&tx, &state);
    let rejected = |batch: &[StoredEvent]| {
        assert!(with_scope(|scope| project_completed_root_run(&tx, scope, batch)).is_err());
        assert_eq!(
            read_payload(&tx, "orchestration_v2_projection_runs"),
            state.runs[0]
        );
        assert_eq!(
            read_payload(&tx, "orchestration_v2_projection_run_attempts"),
            state.attempts[0]
        );
        assert_eq!(
            read_payload(&tx, "orchestration_v2_projection_threads"),
            *state.thread.as_ref().unwrap()
        );
    };
    let mut altered = batch.clone();
    altered[2].event.payload["runId"] = json!("wrong");
    rejected(&altered);
    altered = batch.clone();
    altered.swap(0, 1);
    rejected(&altered);
    tx.execute(
        "UPDATE orchestration_v2_projection_provider_threads SET owner_node_id='competing-owner'",
        [],
    )
    .unwrap();
    rejected(&batch);
    tx.execute(
        "UPDATE orchestration_v2_projection_provider_threads
         SET owner_node_id='node-1', payload_json=json_set(payload_json,'$.nativeConversationHeadRef','changed')",
        [],
    ).unwrap();
    rejected(&batch);
    tx.execute(
        "DELETE FROM orchestration_v2_projection_provider_threads",
        [],
    )
    .unwrap();
    rejected(&batch);
}

#[tokio::test]
async fn fenced_writer_reopens_four_projections_events_and_only_pending_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let state = snapshot();
    let plan = plan(&state);
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &state);
    tx.commit().unwrap();

    let stored = with_scope(|scope| persist_ordinary_root_completion(&db, scope, &plan)).unwrap();
    assert_eq!(stored.len(), 4);
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    let duplicate = with_scope(|scope| persist_ordinary_root_completion(&db, scope, &plan));
    assert!(matches!(duplicate, Err(error) if error.0 == "run finalization fence conflict"));

    let rows = EventStore::new(&db)
        .read_agent_events(&ReadQuery::default())
        .unwrap();
    assert_eq!(rows.len(), 4);
    for (row, expected) in rows.iter().zip(&stored) {
        assert_eq!(u64::try_from(row.sequence).unwrap(), expected.sequence);
        assert!(row.command_id.is_none());
        assert_eq!(row.event, expected.event.to_wire());
    }
    let tx = db.connection().unchecked_transaction().unwrap();
    for (table, event) in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_provider_threads",
    ]
    .into_iter()
    .zip(&stored)
    {
        assert_eq!(read_payload(&tx, table), event.event.payload);
    }
    tx.rollback().unwrap();
    let outbox =
        SqliteOutbox::new(rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap());
    let pending = outbox
        .list_by_command_id(&plan.checkpoint.command_id)
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, plan.checkpoint.id);
    assert_eq!(pending[0].request.to_wire(), plan.checkpoint.request);
    assert_eq!(pending[0].status, EffectStatus::Pending);
    assert_eq!(pending[0].attempt_count, 0);
}

#[test]
fn exact_completed_turn_allows_independent_null_backreferences_without_rewriting_them() {
    let fixture = snapshot();
    for (attempt_null, node_null) in [(true, true), (true, false), (false, true)] {
        let mut batch = events(&fixture);
        let mut state = fixture.clone();
        if attempt_null {
            state.attempts[0]["providerTurnId"] = Value::Null;
            batch[0].event.payload["providerTurnId"] = Value::Null;
        }
        if node_null {
            state.nodes[0]["providerTurnId"] = Value::Null;
            batch[2].event.payload["providerTurnId"] = Value::Null;
        }
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx, &state);
        with_scope(|scope| project_completed_root_run(&tx, scope, &batch)).unwrap();
        for (table, is_null) in [
            ("orchestration_v2_projection_run_attempts", attempt_null),
            ("orchestration_v2_projection_nodes", node_null),
        ] {
            let link: Option<String> = tx
                .query_row(&format!("SELECT provider_turn_id FROM {table}"), [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(
                link.as_deref(),
                if is_null {
                    None
                } else {
                    Some("provider-turn-1")
                }
            );
            assert_eq!(
                read_payload(&tx, table)["providerTurnId"].is_null(),
                is_null
            );
        }
        assert_eq!(
            read_payload(&tx, "orchestration_v2_projection_provider_turns"),
            state.provider_turns[0]
        );
    }
}

#[test]
fn rejects_link_changes_missing_values_and_retargeted_completed_turn_rows() {
    let state = snapshot();
    let batch = events(&state);
    let changes = [
        "DELETE FROM orchestration_v2_projection_provider_turns",
        "UPDATE orchestration_v2_projection_provider_turns SET node_id='foreign'",
        "UPDATE orchestration_v2_projection_provider_turns SET payload_json=json_set(payload_json,'$.runAttemptId','other')",
        "UPDATE orchestration_v2_projection_run_attempts SET provider_turn_id=NULL",
        "UPDATE orchestration_v2_projection_nodes SET payload_json=json_remove(payload_json,'$.providerTurnId')",
        "UPDATE orchestration_v2_projection_nodes SET payload_json=json_set(payload_json,'$.providerTurnId',NULL)",
    ];
    for change in changes {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx, &state);
        tx.execute(change, []).unwrap();
        assert!(
            with_scope(|scope| project_completed_root_run(&tx, scope, &batch)).is_err(),
            "{change}"
        );
        assert_eq!(
            read_payload(&tx, "orchestration_v2_projection_runs")["status"],
            "running"
        );
    }
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &state);
    let mut altered = batch.clone();
    altered[0].event.payload["providerTurnId"] = Value::Null;
    assert!(with_scope(|scope| project_completed_root_run(&tx, scope, &altered)).is_err());
    altered[0].event.payload["providerTurnId"] = json!("other-turn");
    assert!(with_scope(|scope| project_completed_root_run(&tx, scope, &altered)).is_err());
    altered[0]
        .event
        .payload
        .as_object_mut()
        .unwrap()
        .remove("providerTurnId");
    assert!(with_scope(|scope| project_completed_root_run(&tx, scope, &altered)).is_err());
    assert_eq!(
        read_payload(&tx, "orchestration_v2_projection_runs")["status"],
        "running"
    );
}

fn interruption_events(fixture: &ThreadState) -> Vec<StoredEvent> {
    let mut batch = events(fixture);
    for event in &mut batch[..3] {
        event.event.payload["status"] = json!("interrupted");
    }
    batch
}

#[test]
fn exact_interrupted_turn_projects_four_rows_without_rewriting_optional_links_or_other_scopes() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let mut state = snapshot();
    state.attempts[0]["providerTurnId"] = Value::Null;
    let batch = interruption_events(&state);
    state.provider_turns[0]["status"] = json!("interrupted");
    seed(&tx, &state);
    assert!(with_scope(|scope| project_completed_root_run(&tx, scope, &batch)).is_err());
    let mut out_of_order = batch.clone();
    out_of_order.swap(0, 1);
    assert!(with_scope(|scope| project_interrupted_root_run(&tx, scope, &out_of_order)).is_err());
    with_scope(|scope| project_interrupted_root_run(&tx, scope, &batch)).unwrap();

    for (table, event) in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_provider_threads",
    ]
    .into_iter()
    .zip(&batch)
    {
        let status: String = tx
            .query_row(&format!("SELECT status FROM {table}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(status, event.event.payload["status"]);
        assert_eq!(read_payload(&tx, table), event.event.payload);
    }
    let link: Option<String> = tx
        .query_row(
            "SELECT provider_turn_id FROM orchestration_v2_projection_run_attempts",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(link, None);
    assert_eq!(
        read_payload(&tx, "orchestration_v2_projection_provider_turns"),
        state.provider_turns[0]
    );
    let empty: bool = tx
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox)
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoints)
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(empty);
    assert!(with_scope(|scope| project_interrupted_root_run(&tx, scope, &batch)).is_err());
}

#[test]
fn rejects_interruption_without_matching_indexed_terminal_turn_and_json() {
    let mut state = snapshot();
    let batch = interruption_events(&state);
    state.provider_turns[0]["status"] = json!("interrupted");
    for change in [
        "UPDATE orchestration_v2_projection_provider_turns SET status='completed'",
        "UPDATE orchestration_v2_projection_provider_turns SET payload_json=json_set(payload_json,'$.status','completed')",
        "UPDATE orchestration_v2_projection_provider_turns SET run_attempt_id='foreign'",
        "UPDATE orchestration_v2_projection_provider_turns SET completed_at='2026-12-06T19:00:02.000Z'",
        "UPDATE orchestration_v2_projection_run_attempts SET provider_turn_id=NULL",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx, &state);
        tx.execute(change, []).unwrap();
        let before = tx.total_changes();
        assert!(
            with_scope(|scope| project_interrupted_root_run(&tx, scope, &batch)).is_err(),
            "{change}"
        );
        assert_eq!(tx.total_changes(), before);
    }
}
