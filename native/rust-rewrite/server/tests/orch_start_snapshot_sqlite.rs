use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use services::orch_engine::{
    event::DomainEvent,
    ids::{
        CheckpointScopeId, IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId,
        ProviderThreadId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    run_start_sqlite::RunStartTarget,
    state::ThreadState,
};
use services::orchestration::db::{Store, Stored};
use t3_native_server::services;
use t3_native_server::services::orch_engine::run_start::{
    ResolvedRootStart, RootStartScope, plan_started_root_run,
};
use t3_native_server::services::orch_engine::start_snapshot_sqlite::load_ordinary_start_snapshot;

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
            "updatedAt":BEFORE,"forkedFrom":null,"updatedAt":BEFORE,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"thread-1"}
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
    tx.execute(
        "INSERT INTO orchestration_v2_projection_messages
           (message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json)
         VALUES ('user-1','thread-1','run-1','root-1','user',0,?1,?1,?2)",
        params![BEFORE, state.messages[0].to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
           (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
         VALUES ('turn-item:message:user-1','thread-1','run-1','root-1','provider-thread-1',100,'user_message','completed',?1,?2)",
        params![BEFORE,state.turn_items[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_checkpoint_scopes
           (scope_id,thread_id,run_id,node_id,provider_thread_id,kind,ordinal_within_parent,advances_app_run_count,created_at,payload_json)
         VALUES ('scope-1','thread-1','run-1','root-1','provider-thread-1','root_run',0,1,?1,?2)",
        params![BEFORE,state.checkpoint_scopes[0].to_string()],
    ).unwrap();
}

fn read(tx: &Transaction<'_>) -> Stored<ThreadState> {
    load_ordinary_start_snapshot(
        tx,
        &RunStartTarget {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            attempt: &RunAttemptId::new("attempt-1"),
            root_node: &NodeId::new("root-1"),
            provider_thread: &ProviderThreadId::new("provider-thread-1"),
            provider_session: &ProviderSessionId::new("session-1"),
            instance: &ProviderInstanceId::new("acp-fixture"),
            driver: "acp",
        },
        &CheckpointScopeId::new("scope-1"),
    )
}

#[test]
fn reads_exact_fixture_and_matches_pure_planner_output() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    let mut expected = fixture();
    expected.snapshot.updated_at = Timestamp::new(BEFORE);
    seed(&tx, &expected);
    let snapshot = read(&tx).unwrap();
    assert_eq!(snapshot, expected.snapshot);
    let actual = Fixture {
        snapshot,
        session: expected.session.clone(),
        loaded: expected.loaded.clone(),
    };
    let ids = || IdAllocator::seeded(["session", "provider", "run", "attempt", "node"]);
    assert_eq!(
        plan(&actual, &mut ids()).unwrap(),
        plan(&expected, &mut ids()).unwrap()
    );
    assert_eq!(
        tx.query_row("SELECT COUNT(*) FROM orchestration_events", [], |row| row
            .get::<_, u64>(
            0
        ))
        .unwrap(),
        0
    );
}

#[test]
fn missing_conflicting_or_oversized_rows_never_form_partial_fixture() {
    for statement in [
        "DELETE FROM orchestration_v2_projection_messages",
        "DELETE FROM orchestration_v2_projection_checkpoint_scopes",
        "DELETE FROM orchestration_v2_projection_turn_items",
        "UPDATE orchestration_v2_projection_runs SET status = 'interrupted'",
        "UPDATE orchestration_v2_projection_runs SET payload_json = json_set(payload_json, '$.activeAttemptId', 'other-attempt')",
        "UPDATE orchestration_v2_projection_nodes SET status = 'interrupted'",
        "UPDATE orchestration_v2_projection_provider_threads SET first_run_ordinal = 3",
        "UPDATE orchestration_v2_projection_messages SET payload_json = json_set(payload_json, '$.text', 'different text')",
        "UPDATE orchestration_v2_projection_messages SET payload_json = json_set(payload_json, '$.text', printf('%0132000d', 0))",
    ] {
        let store = Store::open_memory().unwrap();
        let tx = store.connection().unchecked_transaction().unwrap();
        seed(&tx, &fixture());
        tx.execute(statement, []).unwrap();
        assert!(read(&tx).is_err(), "{statement}");
    }
}

#[test]
fn foreign_related_rows_and_linked_work_cannot_disappear_through_filters() {
    for statement in [
        "INSERT INTO orchestration_v2_projection_runs
            (run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,payload_json)
            VALUES ('foreign-run','foreign-thread',1,'acp-fixture','provider-thread-1','queued','bad','{}')",
        "INSERT INTO orchestration_v2_projection_provider_turns
            (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
            VALUES ('foreign-turn','foreign-thread','foreign-provider','foreign-node','attempt-1',1,'pending','{}')",
        "INSERT INTO orchestration_v2_projection_provider_session_bindings (provider_session_id,thread_id)
            VALUES ('session-1','foreign-thread')",
        "INSERT INTO orchestration_v2_projection_context_transfers
            (context_transfer_id,source_thread_id,target_thread_id,target_run_id,type,status,updated_at,payload_json)
            VALUES ('transfer','foreign-thread','also-foreign','run-1','fork','pending','bad','{}')",
        "INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('extra','foreign-thread','foreign-run','foreign-node','provider-thread-1',101,'command_execution','pending','bad','{}')",
        "INSERT INTO orchestration_v2_turn_item_positions (thread_id,turn_item_id,ordinal)
            VALUES ('thread-1','hidden-item',101)",
    ] {
        let store = Store::open_memory().unwrap();
        let tx = store.connection().unchecked_transaction().unwrap();
        seed(&tx, &fixture());
        tx.execute(statement, []).unwrap();
        assert!(read(&tx).is_err(), "{statement}");
    }
}

#[test]
fn message_identity_uses_the_pinned_percent_encoded_prompt_item_key() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    seed(&tx, &fixture());
    let message = "user /é";
    let item = "turn-item:message:user%20%2F%C3%A9";
    tx.execute("UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,'$.userMessageId',?1)", [message]).unwrap();
    tx.execute("UPDATE orchestration_v2_projection_messages SET message_id=?1,payload_json=json_set(payload_json,'$.id',?1)", [message]).unwrap();
    tx.execute("UPDATE orchestration_v2_projection_turn_items
                  SET turn_item_id=?1,payload_json=json_set(payload_json,'$.id',?1,'$.messageId',?2)",
               params![item,message]).unwrap();
    assert_eq!(read(&tx).unwrap().turn_items[0]["id"], json!(item));
    let wrong = format!("turn-item:message:{message}");
    tx.execute("UPDATE orchestration_v2_projection_turn_items SET turn_item_id=?1,payload_json=json_set(payload_json,'$.id',?1)", [wrong]).unwrap();
    assert!(read(&tx).is_err());
}

#[test]
fn derives_and_persists_start_from_sqlite_then_rechecks_delivery_after_reopen() {
    use services::orch_engine::{
        run_start_sqlite::prepare_and_persist_ordinary_root_start,
        start_delivery_sqlite::require_ordinary_start_delivery,
    };

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let fixture = fixture();
    let tx = store.connection().unchecked_transaction().unwrap();
    seed(&tx, &fixture);
    tx.commit().unwrap();

    let thread = ThreadId::new("thread-1");
    let run = RunId::new("run-1");
    let attempt = RunAttemptId::new("attempt-1");
    let root_node = NodeId::new("root-1");
    let provider_thread = ProviderThreadId::new("provider-thread-1");
    let provider_session = ProviderSessionId::new("session-1");
    let checkpoint_scope = CheckpointScopeId::new("scope-1");
    let instance = ProviderInstanceId::new("acp-fixture");
    let events = prepare_and_persist_ordinary_root_start(
        &store,
        RootStartScope {
            thread: &thread,
            run: &run,
            attempt: &attempt,
            root_node: &root_node,
            provider_thread: &provider_thread,
            provider_session: &provider_session,
            checkpoint_scope: &checkpoint_scope,
            instance: &instance,
            driver: "acp",
            native_thread_id: "fresh-native-thread",
        },
        ResolvedRootStart {
            provider_session: &fixture.session,
            loaded_provider_thread: &fixture.loaded,
        },
        &Timestamp::new(NOW),
        &mut IdAllocator::seeded(["session", "provider", "run", "attempt", "node"]),
    )
    .unwrap();
    assert_eq!(events.len(), 5);
    drop(store);

    let store = Store::open(dir.path()).unwrap();
    let target = RunStartTarget {
        thread: &thread,
        run: &run,
        attempt: &attempt,
        root_node: &root_node,
        provider_thread: &provider_thread,
        provider_session: &provider_session,
        instance: &instance,
        driver: "acp",
    };
    let tx = store.connection().unchecked_transaction().unwrap();
    require_ordinary_start_delivery(&tx, &target).unwrap();
    assert_eq!(
        tx.query_row("SELECT COUNT(*) FROM orchestration_events", [], |row| row
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        5,
    );
    tx.execute(
        "UPDATE orchestration_v2_projection_runs
         SET status='interrupted', payload_json=json_set(payload_json, '$.status','interrupted')
         WHERE run_id='run-1'",
        [],
    )
    .unwrap();
    assert!(require_ordinary_start_delivery(&tx, &target).is_err());
}
