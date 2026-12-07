use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use services::orch_engine::{
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{
        CheckpointScopeId, CommandId, EventId, NodeId, ProviderInstanceId, ProviderThreadId,
        ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    ingest::TextBinding,
    project_provider_turn_sqlite::{
        project_completed_provider_turn, project_interrupted_provider_turn,
    },
    run_completion::RootCompletionScope,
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
            "nativeTurnRef":null,"ordinal":1,"status":"running","startedAt":START,"completedAt":null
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
                 'provider-thread-1','provider-turn-1','running',?1)",
        [state.attempts[0].to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
          (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,provider_turn_id,
           started_at,payload_json)
         VALUES ('node-1','thread-1','run-1','node-1','root_turn','running','provider-thread-1',
                 'provider-turn-1',?1,?2)",
        params![START, state.nodes[0].to_string()],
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
                 'running',?1,NULL,?2)",
        params![START, state.provider_turns[0].to_string()],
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

fn terminal(state: &ThreadState) -> StoredEvent {
    with_scope(|scope| {
        let mut payload = state.provider_turns[0].clone();
        payload["status"] = json!("completed");
        payload["completedAt"] = json!(END);
        StoredEvent {
            sequence: 1,
            command_id: None,
            event: DomainEvent::new(
                EventBase::server(
                    EventId::new("provider-terminal"),
                    scope.thread.clone(),
                    Timestamp::new(END),
                )
                .with_run(scope.run.clone())
                .with_node(scope.root_node.clone())
                .with_provider(scope.driver, scope.instance.clone()),
                EventKind::parse("provider-turn.updated").unwrap(),
                payload,
            ),
        }
    })
}

fn project(tx: &Transaction<'_>, batch: &[StoredEvent]) -> Result<(), String> {
    with_scope(|scope| {
        project_completed_provider_turn(
            tx,
            &TextBinding {
                thread: scope.thread,
                run: scope.run,
                node: scope.root_node,
                instance: scope.instance,
                driver: scope.driver,
                provider_thread: Some(scope.provider_thread),
                provider_turn: Some(scope.provider_turn),
            },
            scope.attempt,
            batch,
        )
    })
    .map_err(|err| err.0)
}

#[test]
fn finishes_exact_existing_turn_preserving_omitted_usage_and_untouched_scopes() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let mut state = snapshot();
    let planned = terminal(&state);
    let usage = json!({"inputTokens":7,"outputTokens":11});
    state.provider_turns[0]["tokenUsage"] = usage.clone();
    seed(&tx, &state);
    project(&tx, std::slice::from_ref(&planned)).unwrap();
    type Projected = (String, String, String, String, i64, String, String, String);
    let row:Projected=tx.query_row(
        "SELECT thread_id,provider_thread_id,node_id,run_attempt_id,
                ordinal,status,completed_at,payload_json FROM orchestration_v2_projection_provider_turns",
        [], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?)),
    ).unwrap();
    assert_eq!(
        (&row.0[..], &row.1[..], &row.2[..], &row.3[..], row.4),
        ("thread-1", "provider-thread-1", "node-1", "attempt-1", 1)
    );
    assert_eq!((row.5.as_str(), row.6.as_str()), ("completed", END));
    let mut expected = planned.event.payload.clone();
    expected["tokenUsage"] = usage;
    assert_eq!(serde_json::from_str::<Value>(&row.7).unwrap(), expected);
    let app: (String, String) = tx
        .query_row(
            "SELECT active_provider_thread_id,updated_at FROM orchestration_v2_projection_threads",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(app, ("provider-thread-1".into(), END.into()));
    for table in [
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        let status: String = tx
            .query_row(&format!("SELECT status FROM {table}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(status, "running");
    }
    assert!(project(&tx, &[planned]).is_err());
}

#[test]
fn refuses_missing_foreign_stale_or_unsupported_rows_without_an_upsert() {
    let changes=[
        "DELETE FROM orchestration_v2_projection_provider_turns",
        "UPDATE orchestration_v2_projection_provider_turns SET thread_id='other'",
        "UPDATE orchestration_v2_projection_provider_turns SET run_attempt_id='other'",
        "UPDATE orchestration_v2_projection_provider_turns SET status='interrupted'",
        "UPDATE orchestration_v2_projection_provider_threads SET owner_node_id='other'",
        "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.activeAttemptId','other')",
        "UPDATE orchestration_v2_projection_provider_turns SET payload_json=json_set(payload_json,'$.model','new-model')",
        "INSERT INTO orchestration_v2_projection_runtime_requests
          (runtime_request_id,thread_id,node_id,provider_turn_id,kind,status,created_at,payload_json)
         VALUES ('pending','thread-1','node-1','provider-turn-1','approval','pending','2026-12-06T19:00:00.000Z','{}')",
    ];
    for change in changes {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        let state = snapshot();
        seed(&tx, &state);
        tx.execute(change, []).unwrap();
        assert!(project(&tx, &[terminal(&state)]).is_err(), "{change}");
        let count:i64=tx.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_provider_turns WHERE status='completed'",
            [], |row|row.get(0),
        ).unwrap();
        assert_eq!(count, 0);
    }
}

#[test]
fn completes_exact_acp_turn_without_backfilling_null_backrefs() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let state = snapshot();
    seed(&tx, &state);
    for table in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        tx.execute(
            &format!(
                "UPDATE {table} SET provider_turn_id=NULL,
                payload_json=json_set(payload_json,'$.providerTurnId',NULL)"
            ),
            [],
        )
        .unwrap();
    }
    project(&tx, &[terminal(&state)]).unwrap();
    let state: String = tx
        .query_row(
            "SELECT status FROM orchestration_v2_projection_provider_turns",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "completed");
    for table in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        let result: (Option<String>, String) = tx.query_row(
            &format!("SELECT provider_turn_id,json_type(payload_json,'$.providerTurnId') FROM {table}"),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(result, (None, "null".into()));
    }
}

#[test]
fn refuses_missing_foreign_and_index_payload_mismatched_backrefs() {
    for table in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        for set in [
            "provider_turn_id=NULL",
            "payload_json=json_set(payload_json,'$.providerTurnId',NULL)",
            "provider_turn_id=NULL,payload_json=json_remove(payload_json,'$.providerTurnId')",
            "provider_turn_id=NULL,payload_json=json_set(payload_json,'$.providerTurnId',0)",
            "provider_turn_id='other',payload_json=json_set(payload_json,'$.providerTurnId','other')",
        ] {
            let db = Store::open_memory().unwrap();
            let tx = db.connection().unchecked_transaction().unwrap();
            let state = snapshot();
            seed(&tx, &state);
            tx.execute(&format!("UPDATE {table} SET {set}"), [])
                .unwrap();
            let before = tx.total_changes();
            assert!(project(&tx, &[terminal(&state)]).is_err(), "{table}: {set}");
            assert_eq!(tx.total_changes(), before);
        }
    }
}

#[test]
fn rejects_wrong_event_metadata_and_rolls_back_caller_transaction() {
    let db = Store::open_memory().unwrap();
    let state = snapshot();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &state);
    tx.commit().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let good = terminal(&state);
    let mut bad = good.clone();
    bad.event.base.run_id = Some(RunId::new("foreign-run"));
    assert!(project(&tx, &[bad]).is_err());
    let mut bad = good.clone();
    bad.event.payload["promptDropped"] = json!(true);
    assert!(project(&tx, &[bad]).is_err());
    assert!(project(&tx, &[good.clone(), good.clone()]).is_err());
    project(&tx, &[good]).unwrap();
    tx.rollback().unwrap();
    let row: (String, Option<String>) = db
        .connection()
        .query_row(
            "SELECT status,completed_at FROM orchestration_v2_projection_provider_turns",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, ("running".into(), None));
    let touched: String = db
        .connection()
        .query_row(
            "SELECT updated_at FROM orchestration_v2_projection_threads",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(touched, START);
}

fn project_interrupted(tx: &Transaction<'_>, batch: &[StoredEvent]) -> Result<(), String> {
    with_scope(|scope| {
        project_interrupted_provider_turn(
            tx,
            &TextBinding {
                thread: scope.thread,
                run: scope.run,
                node: scope.root_node,
                instance: scope.instance,
                driver: scope.driver,
                provider_thread: Some(scope.provider_thread),
                provider_turn: Some(scope.provider_turn),
            },
            scope.attempt,
            batch,
        )
    })
    .map_err(|err| err.0)
}

#[test]
fn projects_interrupted_turn_without_settling_root_or_backfilling_optional_links() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let mut state = snapshot();
    let mut fact = terminal(&state);
    fact.event.payload["status"] = json!("interrupted");
    let previous_usage = json!({"inputTokens":7,"outputTokens":11});
    state.provider_turns[0]["tokenUsage"] = previous_usage.clone();
    seed(&tx, &state);
    for table in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        tx.execute(
            &format!(
                "UPDATE {table} SET provider_turn_id=NULL,
                payload_json=json_set(payload_json,'$.providerTurnId',NULL)"
            ),
            [],
        )
        .unwrap();
    }
    assert!(project(&tx, std::slice::from_ref(&fact)).is_err());
    project_interrupted(&tx, std::slice::from_ref(&fact)).unwrap();

    let (status, at, raw): (String, String, String) = tx.query_row(
        "SELECT status,completed_at,payload_json FROM orchestration_v2_projection_provider_turns",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!((status.as_str(), at.as_str()), ("interrupted", END));
    let mut expected = fact.event.payload.clone();
    expected["tokenUsage"] = previous_usage;
    assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), expected);
    for table in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ] {
        let row: (String, Option<String>, String) = tx.query_row(
            &format!("SELECT status,provider_turn_id,json_type(payload_json,'$.providerTurnId') FROM {table}"),
            [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap();
        assert_eq!(row, ("running".into(), None, "null".into()));
    }
    let root: (String, Option<String>) = tx
        .query_row(
            "SELECT status,completed_at FROM orchestration_v2_projection_runs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(root, ("running".into(), None));
    assert!(project_interrupted(&tx, &[fact]).is_err());
}

#[test]
fn interrupted_projector_refuses_other_status_or_a_command_attributed_fact() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    let state = snapshot();
    seed(&tx, &state);
    let before = tx.total_changes();
    let mut fact = terminal(&state);
    assert!(project_interrupted(&tx, std::slice::from_ref(&fact)).is_err());
    fact.event.payload["status"] = json!("cancelled");
    assert!(project_interrupted(&tx, std::slice::from_ref(&fact)).is_err());
    fact.event.payload["status"] = json!("interrupted");
    fact.command_id = Some(CommandId::new("fixture-stop"));
    assert!(project_interrupted(&tx, std::slice::from_ref(&fact)).is_err());
    fact.command_id = None;
    fact.event.payload["nativeTurnRef"] =
        json!({"driver":"acp","strength":"strong","nativeId":"mismatch"});
    assert!(project_interrupted(&tx, &[fact]).is_err());
    assert_eq!(tx.total_changes(), before);
}
