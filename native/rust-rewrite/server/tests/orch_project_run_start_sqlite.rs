use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use services::orch_engine::{
    event::DomainEvent,
    ids::{
        CheckpointScopeId, IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId,
        ProviderThreadId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    run_start::{ResolvedRootStart, RootStartScope, plan_started_root_run},
    run_start_sqlite::{RunStartTarget, persist_ordinary_root_start},
    state::ThreadState,
};
use services::orchestration::{
    db::Store,
    events::{EventStore, ReadQuery},
};
use t3_native_server::services;

const BEFORE: &str = "2026-12-06T19:00:00.000Z";
const NOW: &str = "2026-12-06T19:00:01.000Z";

struct Fixture {
    snapshot: ThreadState,
    session: Value,
    loaded: Value,
}

fn flags(names: &[&str]) -> Value {
    Value::Object(Map::from_iter(
        names.iter().map(|key| ((*key).into(), json!(false))),
    ))
}

fn capabilities() -> Value {
    let mut turns = flags(&[
        "exposesNativeTurnId",
        "emitsTurnStarted",
        "emitsTurnCompleted",
        "supportsInterrupt",
        "supportsActiveSteering",
        "supportsSteeringByInterruptRestart",
        "supportsQueuedMessages",
    ]);
    turns["terminalStatusQuality"] = json!("strong");
    let mut context = flags(&[
        "acceptsSystemContext",
        "acceptsDeveloperContext",
        "acceptsSyntheticUserContext",
        "canGenerateSummaries",
        "canConsumeHandoffSummaries",
        "supportsDeltaHandoff",
        "supportsFullThreadHandoff",
    ]);
    context["maxRecommendedHandoffChars"] = Value::Null;
    json!({
        "sessions":flags(&["supportsMultipleProviderThreadsPerSession","supportsModelSwitchInSession",
            "supportsProviderSwitchingViaHandoff","supportsRuntimeModeSwitchInSession","pendingRequestsSurviveRestart"]),
        "threads":flags(&["canCreateEmptyThread","canReadThreadSnapshot","canRollbackThread","canForkThread",
            "canForkFromTurn","canForkFromSubagentThread","exposesNativeThreadId"]),
        "turns":turns,
        "streaming":flags(&["streamsAssistantText","streamsReasoning","streamsToolOutput","streamsPlanText","emitsMessageCompleted"]),
        "tools":flags(&["exposesToolItemIds","emitsToolStarted","emitsToolCompleted","emitsToolOutput",
            "supportsMcpTools","supportsDynamicToolCallbacks"]),
        "approvals":flags(&["supportsCommandApproval","supportsFileReadApproval","supportsFileChangeApproval",
            "supportsApplyPatchApproval","approvalsHaveNativeRequestIds","approvalCallbacksAreLiveOnly","approvalsCanOriginateFromSubagents"]),
        "planning":flags(&["emitsPlanUpdated","emitsTodoList","emitsProposedPlan","supportsStructuredQuestions","planDeltasHaveItemIds"]),
        "subagents":flags(&["supportsSubagents","exposesSubagentThreadIds","emitsSubagentLifecycle",
            "canWaitForSubagents","canCloseSubagents","canForkSubagentThread"]),
        "context":context,
        "checkpointing":flags(&["appCanCheckpointFilesystem","supportsNestedCheckpointScopes",
            "providerCanRollbackConversation","providerRollbackReturnsSnapshot","providerCanReadConversationSnapshot"]),
        "identity":{"nativeThreadIds":"strong","nativeTurnIds":"none","nativeItemIds":"none","nativeRequestIds":"none"},
        "runtimePolicy":{"enforcement":"client-boundary"}
    })
}

fn fixture() -> Fixture {
    let placeholder = json!({
        "id":"provider-thread-1","appThreadId":"thread-1","driver":"acp","providerInstanceId":"acp-fixture",
        "providerSessionId":null,"ownerNodeId":null,"status":"not_loaded","nativeThreadRef":null,
        "nativeConversationHeadRef":null,"firstRunOrdinal":1,"lastRunOrdinal":1,
        "handoffIds":[],"forkedFrom":null,"pendingBackgroundTasks":[],"createdAt":BEFORE,"updatedAt":BEFORE
    });
    let mut loaded = placeholder.clone();
    loaded["nativeThreadRef"] =
        json!({"driver":"acp","nativeId":"fresh-native-thread","strength":"strong"});
    loaded["providerSessionId"] = json!("session-1");
    loaded["status"] = json!("idle");
    loaded["createdAt"] = json!(NOW);
    let snapshot = ThreadState {
        thread: Some(json!({
            "id":"thread-1","activeProviderThreadId":null,"providerInstanceId":"acp-fixture",
            "runtimeMode":"approval-required","interactionMode":"plan","archivedAt":null,"deletedAt":null,
            "updatedAt":BEFORE,"forkedFrom":null,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"thread-1"}
        })),
        runs: vec![json!({
            "id":"run-1","threadId":"thread-1","ordinal":1,"providerInstanceId":"acp-fixture",
            "modelSelection":{"instanceId":"acp-fixture","model":"fixture-model"},"providerThreadId":"provider-thread-1",
            "userMessageId":"user-1","rootNodeId":"root-1","activeAttemptId":"attempt-1","status":"starting",
            "requestedAt":BEFORE,"startedAt":null,"completedAt":null,"checkpointId":null,"contextHandoffId":null,
            "queuePosition":null
        })],
        attempts: vec![json!({
            "id":"attempt-1","runId":"run-1","attemptOrdinal":1,"rootNodeId":"root-1",
            "providerInstanceId":"acp-fixture","providerThreadId":"provider-thread-1","providerTurnId":null,
            "reason":"initial","status":"pending","startedAt":null,"completedAt":null
        })],
        nodes: vec![json!({
            "id":"root-1","threadId":"thread-1","runId":"run-1","parentNodeId":null,"rootNodeId":"root-1",
            "kind":"root_turn","status":"pending","countsForRun":true,"providerThreadId":"provider-thread-1",
            "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":"scope-1",
            "startedAt":null,"completedAt":null
        })],
        messages: vec![json!({
            "id":"user-1","threadId":"thread-1","runId":"run-1","nodeId":"root-1","role":"user",
            "text":"A fixture prompt.","createdBy":"user","creationSource":"web",
            "attachments":[],"streaming":false,"createdAt":BEFORE,"updatedAt":BEFORE
        })],
        checkpoint_scopes: vec![json!({
            "id":"scope-1","threadId":"thread-1","runId":"run-1","nodeId":"root-1","parentScopeId":null,
            "providerThreadId":"provider-thread-1","kind":"root_run","ordinalWithinParent":0,"advancesAppRunCount":true,
            "cwd":"/not-executed","createdAt":BEFORE
        })],
        turn_items: vec![json!({
            "id":"turn-item:message:user-1","threadId":"thread-1","runId":"run-1","nodeId":"root-1",
            "providerThreadId":"provider-thread-1","providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
            "ordinal":100,"status":"completed","title":null,"startedAt":BEFORE,"completedAt":BEFORE,"updatedAt":BEFORE,
            "type":"user_message","messageId":"user-1","inputIntent":"turn_start","text":"A fixture prompt.",
            "attachments":[],"createdBy":"user","creationSource":"web",
        })],
        provider_threads: vec![placeholder],
        ..ThreadState::default()
    };
    let session = json!({
        "id":"session-1","driver":"acp","providerInstanceId":"acp-fixture","status":"ready",
        "cwd":"/not-executed","model":null,"capabilities":capabilities(),"extensionStatuses":[],
        "createdAt":BEFORE,"updatedAt":NOW,"lastError":null
    });
    Fixture {
        snapshot,
        session,
        loaded,
    }
}

fn plan(fixture: &Fixture, ids: &mut IdAllocator) -> Result<[DomainEvent; 5], String> {
    plan_started_root_run(
        &fixture.snapshot,
        RootStartScope {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            attempt: &RunAttemptId::new("attempt-1"),
            root_node: &NodeId::new("root-1"),
            provider_thread: &ProviderThreadId::new("provider-thread-1"),
            provider_session: &ProviderSessionId::new("session-1"),
            checkpoint_scope: &CheckpointScopeId::new("scope-1"),
            instance: &ProviderInstanceId::new("acp-fixture"),
            driver: "acp",
            native_thread_id: "fresh-native-thread",
        },
        ResolvedRootStart {
            provider_session: &fixture.session,
            loaded_provider_thread: &fixture.loaded,
        },
        &Timestamp::new(NOW),
        ids,
    )
    .map_err(|err| err.0)
}

fn seed(tx: &Transaction<'_>, f: &Fixture) {
    let state = &f.snapshot;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
           (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json,provider_instance_id)
         VALUES ('thread-1','project-1','Keep title','acp-fixture','approval-required','plan',?1,?1,?2,'acp-fixture')",
        params![BEFORE,state.thread.as_ref().unwrap().to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
           (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES ('run-1','thread-1',1,'acp-fixture','acp-fixture','provider-thread-1','starting',?1,?2)",
        params![BEFORE,state.runs[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
           (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,provider_thread_id,status,payload_json)
         VALUES ('attempt-1','thread-1','run-1',1,'root-1','acp-fixture','acp-fixture','provider-thread-1','pending',?1)",
        [state.attempts[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
           (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,payload_json,checkpoint_scope_id)
         VALUES ('root-1','thread-1','run-1','root-1','root_turn','pending','provider-thread-1',?1,'scope-1')",
        [state.nodes[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
           (provider_thread_id,thread_id,provider,provider_instance_id,driver,status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
         VALUES ('provider-thread-1','thread-1','acp-fixture','acp-fixture','acp','not_loaded',1,1,?1,?2)",
        params![BEFORE,state.provider_threads[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
          (provider_session_id,thread_id,provider,provider_instance_id,driver,status,updated_at,payload_json)
         VALUES ('session-1','thread-1','acp-fixture','acp-fixture','acp','ready',?1,?2)",
        params![NOW,f.session.to_string()],
    ).unwrap();
}

fn run(
    db: &Store,
    events: &[DomainEvent; 5],
) -> Result<Vec<services::orch_engine::event::StoredEvent>, String> {
    let thread = ThreadId::new("thread-1");
    let run = RunId::new("run-1");
    let attempt = RunAttemptId::new("attempt-1");
    let root_node = NodeId::new("root-1");
    let provider_thread = ProviderThreadId::new("provider-thread-1");
    let provider_session = ProviderSessionId::new("session-1");
    let instance = ProviderInstanceId::new("acp-fixture");
    let target = || RunStartTarget {
        thread: &thread,
        run: &run,
        attempt: &attempt,
        root_node: &root_node,
        provider_thread: &provider_thread,
        provider_session: &provider_session,
        instance: &instance,
        driver: "acp",
    };
    persist_ordinary_root_start(db, &target(), events).map_err(|error| error.0)
}

fn planned(f: &Fixture) -> [DomainEvent; 5] {
    plan(
        f,
        &mut IdAllocator::seeded(["session", "provider", "run", "attempt", "node"]),
    )
    .unwrap()
}

fn count_events(db: &Store) -> usize {
    EventStore::new(db)
        .read_agent_events(&ReadQuery::default())
        .unwrap()
        .len()
}

fn status(db: &Store, table: &str) -> String {
    db.connection()
        .query_row(&format!("SELECT status FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[test]
fn planned_start_updates_existing_rows_atomically_without_creating_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let f = fixture();
    let events = planned(&f);
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &f);
    tx.commit().unwrap();
    let stored = run(&db, &events).unwrap();
    assert_eq!(stored.len(), 5);
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    assert_eq!(count_events(&db), 5);
    let names = [
        "orchestration_v2_projection_provider_sessions",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_nodes",
    ];
    for (table, event) in names.into_iter().zip(&events) {
        let raw: String = db
            .connection()
            .query_row(&format!("SELECT payload_json FROM {table}"), [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), event.payload);
        assert_eq!(status(&db, table), event.payload["status"]);
    }
    let node:(Option<String>,Option<String>,Option<String>)=db.connection().query_row(
        "SELECT started_at,checkpoint_scope_id,runtime_request_id FROM orchestration_v2_projection_nodes",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(node, (Some(NOW.into()), Some("scope-1".into()), None));
    let app:(Option<String>,String,String)=db.connection().query_row(
        "SELECT active_provider_thread_id,updated_at,title FROM orchestration_v2_projection_threads",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).unwrap();
    assert_eq!(
        app,
        (
            Some("provider-thread-1".into()),
            NOW.into(),
            "Keep title".into()
        )
    );
    let turn_count: i64 = db
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_provider_turns",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(turn_count, 0);
    assert_eq!(run(&db, &events), Err("run startup fence conflict".into()));
    assert_eq!(count_events(&db), 5);
}

#[test]
fn stale_or_foreign_existing_record_refuses_all_events_and_projection_changes() {
    let cases = [
        "DELETE FROM orchestration_v2_projection_provider_sessions",
        "UPDATE orchestration_v2_projection_provider_sessions SET payload_json=json_set(payload_json,'$.model','changed')",
        "UPDATE orchestration_v2_projection_provider_threads SET owner_node_id='outer-node'",
        "UPDATE orchestration_v2_projection_nodes SET payload_json=json_set(payload_json,'$.checkpointScopeId','changed')",
        "UPDATE orchestration_v2_projection_threads SET active_provider_thread_id='other'",
        "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.activeAttemptId','other')",
        "INSERT INTO orchestration_v2_projection_provider_turns
            (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
          VALUES ('already-there','thread-1','provider-thread-1','root-1','attempt-1',1,'running','{}')",
    ];
    for change in cases {
        let db = Store::open_memory().unwrap();
        let f = fixture();
        let events = planned(&f);
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx, &f);
        tx.execute(change, []).unwrap();
        tx.commit().unwrap();
        assert!(run(&db, &events).is_err(), "{change}");
        assert_eq!(count_events(&db), 0);
        assert_eq!(status(&db, "orchestration_v2_projection_runs"), "starting");
        assert_eq!(
            status(&db, "orchestration_v2_projection_run_attempts"),
            "pending"
        );
        assert_eq!(
            status(&db, "orchestration_v2_projection_provider_threads"),
            "not_loaded"
        );
    }
}

#[test]
fn copied_start_event_cannot_drop_run_output_recorded_after_its_snapshot() {
    let db = Store::open_memory().unwrap();
    let mut f = fixture();
    let events = planned(&f);
    f.snapshot.runs[0]["output"] = json!({"body":"recorded held output"});
    f.snapshot.runs[0]["explicitQueue"] = json!(true);
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &f);
    tx.commit().unwrap();
    run(&db, &events).unwrap();
    let raw: String = db
        .connection()
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_runs",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let row: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(row["output"], f.snapshot.runs[0]["output"]);
    assert_eq!(row["explicitQueue"], true);
}
