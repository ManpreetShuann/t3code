//! Disposable scripted root-turn completion across existing Rust seams.
//!
//! This test drives the steps explicitly. It does not start an RPC handler,
//! effect worker, real provider process, checkpoint capture, or Git command.
//! The starting projection and resolved ready session are fixture input.
//! Startup commits and the durable delivery claim passes before FakeSession start.
//! Running and completed provider observations and root settlement use
//! registered Rust writers. Assistant text is checked
//! by SQLite projection and event-log replay, not a live UI.

use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        command_replay_sqlite::read_early_thread_replay,
        effect::{EffectRequest, EffectStatus, PendingEffect},
        fake::FakeAdapter,
        ids::{
            CheckpointScopeId, CommandId, EffectId, EventId, IdAllocator, MessageId, NodeId,
            ProviderInstanceId, ProviderSessionId, ProviderThreadId, ProviderTurnId, RawEventId,
            RunAttemptId, RunId, ThreadId, Timestamp,
        },
        ingest::{
            PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
            normalize_assistant_text, normalize_completed_provider_turn,
            normalize_completed_root_terminal, normalize_running_provider_turn,
        },
        ordinary_text_dispatch::bind_ordinary_text_dispatch,
        outbox::{ClaimRequest, Outbox},
        outbox_sqlite::SqliteOutbox,
        project_text_sqlite::project_plain_assistant_messages,
        projector,
        provider::{AdapterEvent, OpenSessionInput, ProviderAdapter},
        provider_turn_sqlite::{
            persist_claimed_running_provider_turn, persist_completed_provider_turn,
        },
        run_completion::RootCompletionScope,
        run_completion_sqlite::settle_ordinary_root_completion,
        run_start::{ResolvedRootStart, RootStartScope},
        run_start_sqlite::{RunStartTarget, prepare_and_persist_claimed_ordinary_root_start},
        start_claim_delivery_sqlite::{
            StartDeliveryClaim, require_claimed_ordinary_start_delivery,
        },
        state::ThreadState,
        store::CommitInput,
        store_read_sqlite::{decode_stored_event, read_command_events},
        store_sqlite::commit_single_thread,
        turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
    },
    orchestration::{
        db::{DATABASE_FILE, Store},
        events::{EventStore, ReadQuery},
    },
};

const START: &str = "2026-12-06T19:00:00.000Z";
const END: &str = "2026-12-06T19:00:01.000Z";
const THREAD: &str = "fixture-thread";
const PROVIDER: &str = "fixture-acp";
const SESSION: &str = "fixture-session";
const PROVIDER_THREAD: &str = "fixture-provider-thread";
const PROVIDER_TURN: &str = "fixture-provider-turn";
const RUN: &str = "fixture-run";
const ATTEMPT: &str = "fixture-attempt";
const ROOT: &str = "fixture-root";
const CHECKPOINT_SCOPE: &str = "fixture-checkpoint-scope";

struct FixtureIds {
    thread: ThreadId,
    provider: ProviderInstanceId,
    session: ProviderSessionId,
    provider_thread: ProviderThreadId,
    provider_turn: ProviderTurnId,
    run: RunId,
    attempt: RunAttemptId,
    root: NodeId,
    checkpoint_scope: CheckpointScopeId,
}
impl FixtureIds {
    fn new() -> Self {
        Self {
            thread: THREAD.into(),
            provider: PROVIDER.into(),
            session: SESSION.into(),
            provider_thread: PROVIDER_THREAD.into(),
            provider_turn: PROVIDER_TURN.into(),
            run: RUN.into(),
            attempt: ATTEMPT.into(),
            root: ROOT.into(),
            checkpoint_scope: CHECKPOINT_SCOPE.into(),
        }
    }
    fn start_scope(&self) -> RootStartScope<'_> {
        RootStartScope {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            root_node: &self.root,
            provider_thread: &self.provider_thread,
            provider_session: &self.session,
            checkpoint_scope: &self.checkpoint_scope,
            instance: &self.provider,
            driver: "acp",
            native_thread_id: "fixture-only",
        }
    }
    fn start_target(&self) -> RunStartTarget<'_> {
        RunStartTarget {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            root_node: &self.root,
            provider_thread: &self.provider_thread,
            provider_session: &self.session,
            instance: &self.provider,
            driver: "acp",
        }
    }
    fn completion_scope(&self) -> RootCompletionScope<'_> {
        RootCompletionScope {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            root_node: &self.root,
            provider_thread: &self.provider_thread,
            provider_turn: &self.provider_turn,
            checkpoint_scope: &self.checkpoint_scope,
            instance: &self.provider,
            driver: "acp",
        }
    }
    fn text_binding(&self) -> TextBinding<'_> {
        TextBinding {
            thread: &self.thread,
            run: &self.run,
            node: &self.root,
            driver: "acp",
            instance: &self.provider,
            provider_thread: Some(&self.provider_thread),
            provider_turn: Some(&self.provider_turn),
        }
    }
}

fn app_thread() -> Value {
    json!({
        "id":THREAD,"projectId":"fixture-project","title":"Fixture root turn",
        "activeProviderThreadId":null,"providerInstanceId":PROVIDER,"archivedAt":null,
        "deletedAt":null,"worktreePath":null,"forkedFrom":null,"runtimeMode":"approval-required",
        "interactionMode":"default","createdAt":START,"updatedAt":START
    })
}
fn pre_start_provider_thread() -> Value {
    json!({
        "id":PROVIDER_THREAD,"appThreadId":THREAD,"providerSessionId":SESSION,"providerInstanceId":PROVIDER,
        "driver":"acp","status":"idle","nativeThreadRef":{"driver":"acp","nativeId":"fixture-only","strength":"strong"},
        "ownerNodeId":null,"forkedFrom":null,"nativeConversationHeadRef":null,"firstRunOrdinal":null,
        "lastRunOrdinal":null,"handoffIds":[],"pendingBackgroundTasks":[],"createdAt":START,"updatedAt":START,"contextUsage":null
    })
}
fn assistant(text: &str, streaming: bool) -> AdapterEvent {
    AdapterEvent::decode(&json!({
        "type":"message.updated","driver":"acp","message":{
            "id":"fixture-reply","threadId":THREAD,"runId":RUN,"nodeId":ROOT,
            "role":"assistant","text":text,"attachments":[],"streaming":streaming,
            "createdAt":START,"updatedAt": if streaming { START } else { END }
        }
    }))
    .unwrap()
}
fn provider_turn_record(completed: bool) -> Value {
    json!({
        "id":PROVIDER_TURN,"providerThreadId":PROVIDER_THREAD,"nodeId":ROOT,
        "runAttemptId":ATTEMPT,"ordinal":1,"startedAt":START,
        "nativeTurnRef":{"driver":"acp","nativeId":"fixture-native-turn","strength":"strong"},
        "nativeThreadRef":{"driver":"acp","nativeId":"fixture-only","strength":"strong"},
        "status":if completed {"completed"} else {"running"},
        "completedAt":if completed {json!(END)} else {Value::Null},
    })
}

fn provider_update(completed: bool) -> AdapterEvent {
    AdapterEvent::decode(&json!({
        "type":"provider_turn.updated","driver":"acp","threadId":THREAD,
        "providerTurn":provider_turn_record(completed),
    }))
    .unwrap()
}

fn completed_terminal() -> AdapterEvent {
    AdapterEvent::decode(&json!({
        "type":"turn.terminal","driver":"acp","providerThreadId":PROVIDER_THREAD,
        "providerTurnId":PROVIDER_TURN,"runOrdinal":1,"status":"completed",
        "threadDisposition":"reusable","failure":null
    }))
    .unwrap()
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

fn ready_session() -> Value {
    json!({
        "id":SESSION,"driver":"acp","providerInstanceId":PROVIDER,"status":"ready",
        "cwd":"/fixture-not-executed","model":null,"capabilities":capabilities(),
        "extensionStatuses":[],"createdAt":START,"updatedAt":START,"lastError":null
    })
}

fn starting_snapshot(
    app: Value,
    mut reserved: Value,
    prompt: Value,
    model: &Map<String, Value>,
) -> ThreadState {
    reserved["status"] = json!("not_loaded");
    reserved["providerSessionId"] = Value::Null;
    reserved["nativeThreadRef"] = Value::Null;
    reserved["firstRunOrdinal"] = json!(1);
    reserved["lastRunOrdinal"] = json!(1);
    ThreadState {
        thread: Some(app),
        runs: vec![json!({
            "id":RUN,"threadId":THREAD,"ordinal":1,"providerInstanceId":PROVIDER,"modelSelection":model,
            "providerThreadId":PROVIDER_THREAD,"userMessageId":"fixture-prompt","rootNodeId":ROOT,
            "activeAttemptId":ATTEMPT,"status":"starting","requestedAt":START,"startedAt":null,
            "completedAt":null,"checkpointId":null,"contextHandoffId":null,"queuePosition":null
        })],
        attempts: vec![json!({
            "id":ATTEMPT,"runId":RUN,"attemptOrdinal":1,"rootNodeId":ROOT,"providerInstanceId":PROVIDER,
            "providerThreadId":PROVIDER_THREAD,"providerTurnId":null,"reason":"initial","status":"pending",
            "startedAt":null,"completedAt":null
        })],
        nodes: vec![json!({
            "id":ROOT,"threadId":THREAD,"runId":RUN,"parentNodeId":null,"rootNodeId":ROOT,"kind":"root_turn",
            "status":"pending","countsForRun":true,"providerThreadId":PROVIDER_THREAD,"providerTurnId":null,
            "nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":CHECKPOINT_SCOPE,
            "startedAt":null,"completedAt":null
        })],
        messages: vec![prompt],
        turn_items: vec![json!({
            "id":"turn-item:message:fixture-prompt","threadId":THREAD,"runId":RUN,"nodeId":ROOT,
            "providerThreadId":PROVIDER_THREAD,"providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
            "ordinal":100,"status":"completed","title":null,"startedAt":START,"completedAt":START,"updatedAt":START,
            "type":"user_message","messageId":"fixture-prompt","inputIntent":"turn_start","text":"Say hello",
            "attachments":[],"createdBy":"user","creationSource":"web"
        })],
        provider_threads: vec![reserved],
        checkpoint_scopes: vec![json!({
            "id":CHECKPOINT_SCOPE,"threadId":THREAD,"runId":RUN,"nodeId":ROOT,"parentScopeId":null,
            "providerThreadId":PROVIDER_THREAD,"kind":"root_run","ordinalWithinParent":0,
            "advancesAppRunCount":true,"cwd":"/fixture-not-executed","createdAt":START
        })],
        ..ThreadState::default()
    }
}

fn seed_starting(tx: &Transaction<'_>, state: &ThreadState, session: &Value) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,
          updated_at,payload_json,provider_instance_id)
         VALUES (?1,'fixture-project','Fixture root turn',?2,'approval-required','default',?3,?3,?4,?2)",
        params![THREAD, PROVIDER, START, state.thread.as_ref().unwrap().to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
         (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES (?1,?2,1,?3,?3,?4,'starting',?5,?6)",
        params![RUN, THREAD, PROVIDER, PROVIDER_THREAD, START, state.runs[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
         (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
          provider_thread_id,status,payload_json)
         VALUES (?1,?2,?3,1,?4,?5,?5,?6,'pending',?7)",
        params![
            ATTEMPT,
            THREAD,
            RUN,
            ROOT,
            PROVIDER,
            PROVIDER_THREAD,
            state.attempts[0].to_string()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
         (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,checkpoint_scope_id,payload_json)
         VALUES (?1,?2,?3,?1,'root_turn','pending',?4,?5,?6)",
        params![ROOT, THREAD, RUN, PROVIDER_THREAD, CHECKPOINT_SCOPE, state.nodes[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
         (provider_thread_id,thread_id,owner_node_id,provider,driver,provider_instance_id,
          status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
         VALUES (?1,?2,NULL,?3,'acp',?3,'not_loaded',1,1,?4,?5)",
        params![
            PROVIDER_THREAD,
            THREAD,
            PROVIDER,
            START,
            state.provider_threads[0].to_string()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
         (provider_session_id,thread_id,provider,provider_instance_id,driver,status,updated_at,payload_json)
         VALUES (?1,?2,?3,?3,'acp','ready',?4,?5)",
        params![SESSION, THREAD, PROVIDER, START, session.to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_messages
         (message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json)
         VALUES ('fixture-prompt',?1,?2,?3,'user',0,?4,?4,?5)",
        params![THREAD, RUN, ROOT, START, state.messages[0].to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
         (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
         VALUES ('turn-item:message:fixture-prompt',?1,?2,?3,?4,100,'user_message','completed',?5,?6)",
        params![THREAD, RUN, ROOT, PROVIDER_THREAD, START, state.turn_items[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_checkpoint_scopes
         (scope_id,thread_id,run_id,node_id,provider_thread_id,kind,ordinal_within_parent,
          advances_app_run_count,created_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,'root_run',0,1,?6,?7)",
        params![
            CHECKPOINT_SCOPE,
            THREAD,
            RUN,
            ROOT,
            PROVIDER_THREAD,
            START,
            state.checkpoint_scopes[0].to_string()
        ],
    )
    .unwrap();
}

pub struct CompletionReport {
    pub replayed_events: usize,
    pub reply: String,
}

pub async fn run() -> CompletionReport {
    let ids = FixtureIds::new();
    let app = app_thread();
    let waiting = pre_start_provider_thread();
    let model = Map::from_iter([
        ("instanceId".into(), json!(PROVIDER)),
        ("model".into(), json!("fixture-model")),
    ]);
    let send = ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":"fixture-send","threadId":THREAD,"messageId":"fixture-prompt",
        "text":"Say hello","createdBy":"user","creationSource":"web","attachments":[],
        "dispatchMode":{"type":"start_immediately"}
    })).unwrap();
    let admitted =
        bind_ordinary_text_dispatch(&send, &ids.thread, &MessageId::new("fixture-prompt")).unwrap();
    let prompt = json!({
        "id":admitted.message_id().as_str(),"threadId":admitted.thread_id().as_str(),"runId":RUN,
        "nodeId":ROOT,"role":"user","text":admitted.text(),"attachments":[],"streaming":false,
        "createdBy":"user","creationSource":admitted.source().as_str(),
        "createdAt":START,"updatedAt":START
    });
    let adapter = FakeAdapter::new(PROVIDER, "acp").with_script(vec![
        provider_update(false),
        assistant("Hello", true),
        assistant("Hello, fixture.", false),
        provider_update(true),
        completed_terminal(),
    ]);
    let calls = adapter.calls();
    let session_record = ready_session();
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    assert!(read_early_thread_replay(&db, &send).unwrap().is_none());
    let starting = starting_snapshot(app.clone(), waiting.clone(), prompt.clone(), &model);
    let tx = db.connection().unchecked_transaction().unwrap();
    seed_starting(&tx, &starting, &session_record);
    tx.commit().unwrap();

    let worker = "fixture-worker";
    let start_command = admitted.command_id().clone();
    let start_effect = PendingEffect {
        id: EffectId::new(format!("effect:{start_command}:provider-turn.start:{RUN}")),
        command_id: start_command,
        thread_id: ids.thread.clone(),
        request: EffectRequest::decode(&json!({"type":"provider-turn.start","runId":RUN})).unwrap(),
        available_at: Some(Timestamp::new(START)),
    };
    let start_outbox = SqliteOutbox::with_clock(
        rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap(),
        || START.parse().unwrap(),
    );
    start_outbox
        .enqueue(std::slice::from_ref(&start_effect))
        .await
        .unwrap();
    let claimed = start_outbox
        .claim_next(&ClaimRequest {
            worker_id: worker.into(),
            exclude_restart_continuations: true,
            ..Default::default()
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, start_effect.id);
    assert_eq!(claimed.command_id, start_effect.command_id);
    assert_eq!(claimed.thread_id, ids.thread);
    assert_eq!(claimed.request.to_wire(), start_effect.request.to_wire());
    assert_eq!(claimed.status, EffectStatus::Running);
    assert_eq!(claimed.attempt_count, 1);
    assert_eq!(claimed.lease_owner.as_deref(), Some(worker));
    let claim = StartDeliveryClaim {
        effect: &start_effect.id,
        worker_id: worker,
        claim_attempt_count: claimed.attempt_count,
    };

    let resolved = || ResolvedRootStart {
        provider_session: &session_record,
        loaded_provider_thread: &waiting,
    };
    let wrong_generation = StartDeliveryClaim {
        effect: claim.effect,
        worker_id: claim.worker_id,
        claim_attempt_count: claim.claim_attempt_count + 1,
    };
    let mut wrong_start_ids = IdAllocator::seeded(["never-appended"]);
    let attempted_start = prepare_and_persist_claimed_ordinary_root_start(
        &db,
        &wrong_generation,
        ids.start_scope(),
        resolved(),
        &Timestamp::new(START),
        &mut wrong_start_ids,
    );
    assert!(
        matches!(attempted_start, Err(error) if error.0 == "ordinary root start claim delivery fence conflict")
    );
    assert_eq!(wrong_start_ids.issued(), 0);
    assert_eq!(
        EventStore::new(&db)
            .latest_agent_sequence(Some(THREAD))
            .unwrap(),
        0
    );
    assert!(calls.names().is_empty());

    let mut start_ids = IdAllocator::seeded([
        "fixture-session-ready",
        "fixture-thread-active",
        "fixture-run-running",
        "fixture-attempt-running",
        "fixture-root-running",
    ]);
    assert!(calls.names().is_empty());
    let startup = prepare_and_persist_claimed_ordinary_root_start(
        &db,
        &claim,
        ids.start_scope(),
        resolved(),
        &Timestamp::new(START),
        &mut start_ids,
    )
    .unwrap();
    assert_eq!(startup.len(), 5);
    assert_eq!(start_ids.issued(), 5);
    assert!(startup.iter().all(|event| event.command_id.is_none()));
    let mut stale_start_ids = IdAllocator::seeded(["never-appended"]);
    let stale_start = prepare_and_persist_claimed_ordinary_root_start(
        &db,
        &claim,
        ids.start_scope(),
        resolved(),
        &Timestamp::new(START),
        &mut stale_start_ids,
    );
    assert!(matches!(stale_start, Err(error) if error.0 == "run startup fence conflict"));
    assert_eq!(stale_start_ids.issued(), 0);
    assert_eq!(
        u64::try_from(
            EventStore::new(&db)
                .latest_agent_sequence(Some(THREAD))
                .unwrap()
        )
        .unwrap(),
        startup.last().unwrap().sequence,
    );
    let tx = db.connection().unchecked_transaction().unwrap();
    require_claimed_ordinary_start_delivery(&tx, &claim, &ids.start_target()).unwrap();
    let active_app: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [THREAD],
            |row| row.get(0),
        )
        .unwrap();
    let active_app: Value = serde_json::from_str(&active_app).unwrap();
    assert_eq!(active_app["activeProviderThreadId"], PROVIDER_THREAD);
    tx.rollback().unwrap();
    assert!(calls.names().is_empty());

    let session = adapter
        .open_session(OpenSessionInput {
            thread_id: ids.thread.clone(),
            provider_session_id: ids.session.clone(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    let turn = prepare_bound_text_turn(
        BoundTextTurn {
            thread: &ids.thread,
            session_id: &ids.session,
            provider_thread: &ids.provider_thread,
            instance: &ids.provider,
            driver: "acp",
        },
        &adapter,
        session.as_ref(),
        TextTurnRequest {
            run: &ids.run,
            attempt: &ids.attempt,
            root_node: &ids.root,
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            app_thread: &active_app,
            provider_thread: &waiting,
            message: &prompt,
            model_selection: &model,
        },
    )
    .unwrap();
    assert_eq!(turn.provider_thread, startup[1].event.payload);
    let tx = db.connection().unchecked_transaction().unwrap();
    require_claimed_ordinary_start_delivery(&tx, &claim, &ids.start_target()).unwrap();
    tx.rollback().unwrap();
    assert_eq!(calls.names(), ["open_session"]);
    let mut frames = session.subscribe();
    session.start_turn(turn).await.unwrap();
    assert_eq!(calls.names(), ["open_session", "start_turn"]);
    let running_frame = frames.try_recv().unwrap();
    assert_eq!(running_frame, provider_update(false));
    let running_fact = normalize_running_provider_turn(
        ids.text_binding(),
        &ids.provider,
        &running_frame,
        ProviderTurnUpdateScope {
            attempt: &ids.attempt,
            ordinal: 1,
            native_turn_id: Some("fixture-native-turn"),
            native_thread_id: Some("fixture-only"),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: EventId::new("fixture-provider-turn-running"),
            raw_event_id: Some(RawEventId::new("fixture-raw-provider-running")),
            occurred_at: Timestamp::new(START),
        },
    )
    .unwrap();
    let rejected = persist_claimed_running_provider_turn(
        &db,
        &wrong_generation,
        &ids.start_target(),
        &ids.provider_turn,
        "fixture-only",
        &running_fact,
    );
    assert!(
        matches!(rejected, Err(error) if error.0 == "ordinary root start claim delivery fence conflict")
    );
    assert_eq!(
        u64::try_from(
            EventStore::new(&db)
                .latest_agent_sequence(Some(THREAD))
                .unwrap()
        )
        .unwrap(),
        startup.last().unwrap().sequence,
    );
    let running_count: i64 = db
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1",
            [THREAD],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(running_count, 0);

    let running_stored = persist_claimed_running_provider_turn(
        &db,
        &claim,
        &ids.start_target(),
        &ids.provider_turn,
        "fixture-only",
        &running_fact,
    )
    .unwrap();

    assert!(
        start_outbox
            .succeed(claim.effect, claim.worker_id)
            .await
            .unwrap()
    );

    let text_events = ["part", "final"]
        .into_iter()
        .zip([START, END])
        .map(|(name, time)| {
            normalize_assistant_text(
                ids.text_binding(),
                &ids.provider,
                &frames.try_recv().unwrap(),
                EventId::new(format!("fixture-text-{name}")),
                Some(RawEventId::new(format!("fixture-raw-{name}"))),
                Timestamp::new(time),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let provider_frame = frames.try_recv().unwrap();
    assert_eq!(provider_frame, provider_update(true));
    let provider_fact = normalize_completed_provider_turn(
        ids.text_binding(),
        &ids.provider,
        &provider_frame,
        ProviderTurnUpdateScope {
            attempt: &ids.attempt,
            ordinal: 1,
            native_turn_id: Some("fixture-native-turn"),
            native_thread_id: Some("fixture-only"),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: EventId::new("fixture-provider-turn-completed"),
            raw_event_id: Some(RawEventId::new("fixture-raw-provider-turn")),
            occurred_at: Timestamp::new(END),
        },
    )
    .unwrap();
    let terminal = frames.try_recv().unwrap();
    assert_eq!(terminal, completed_terminal());
    assert!(matches!(
        frames.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    assert!(
        normalize_completed_root_terminal(
            ids.text_binding(),
            &ids.provider,
            &terminal,
            1,
            PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0
            },
        )
        .unwrap()
        .is_empty()
    );

    let text_commit = commit_single_thread(
        &db,
        CommitInput {
            command: &send,
            accepted_at: Timestamp::new(START),
            events: &text_events,
            effects: &[],
            cancel_unsettled: None,
        },
        |tx, events| project_plain_assistant_messages(tx, &ids.text_binding(), events),
    )
    .unwrap();
    assert!(text_commit.result.committed);
    let provider_stored =
        persist_completed_provider_turn(&db, &ids.text_binding(), &ids.attempt, &provider_fact)
            .unwrap();
    let mut late_provider_fact = provider_fact.clone();
    late_provider_fact.base.id = EventId::new("fixture-late-provider-turn-completed");
    assert!(
        persist_completed_provider_turn(
            &db,
            &ids.text_binding(),
            &ids.attempt,
            &late_provider_fact,
        )
        .is_err()
    );
    assert_eq!(
        EventStore::new(&db)
            .latest_agent_sequence(Some(THREAD))
            .unwrap() as u64,
        provider_stored.sequence,
        "a second completion with a distinct event ID must roll back its append",
    );

    let persisted = settle_ordinary_root_completion(
        &db,
        &ids.completion_scope(),
        &ids.provider,
        &terminal,
        &Timestamp::new(END),
        &mut IdAllocator::seeded([
            "fixture-run-completed",
            "fixture-node-completed",
            "fixture-thread-idle",
            "fixture-attempt-completed",
        ]),
    )
    .unwrap();
    assert_eq!(persisted.len(), 4);
    drop(start_outbox);
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    assert_eq!(
        read_command_events(&EventStore::new(&db), send.command_id()).unwrap(),
        text_commit.result.stored_events,
    );
    let calls_before_retry = calls.names();
    let early = read_early_thread_replay(&db, &send).unwrap().unwrap();
    assert!(early.replayed);
    assert_eq!(calls.names(), calls_before_retry);
    assert_eq!(early.stored_events, text_commit.result.stored_events);
    let message: String = db
        .connection()
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_messages
         WHERE thread_id=?1 AND message_id='fixture-reply'",
            [THREAD],
            |row| row.get(0),
        )
        .unwrap();
    let message: Value = serde_json::from_str(&message).unwrap();
    assert_eq!(message, text_events[1].payload);

    let replay = EventStore::new(&db)
        .read_agent_events(&ReadQuery {
            thread_id: Some(THREAD.into()),
            limit: Some(14),
            ..ReadQuery::default()
        })
        .unwrap()
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let replayed_count = replay.len();
    assert_eq!(replayed_count, 13);
    assert_eq!(&replay[..5], startup.as_slice());
    assert_eq!(replay[5], running_stored);
    assert_eq!(&replay[6..8], text_commit.result.stored_events.as_slice());
    assert_eq!(replay[8], provider_stored);
    assert_eq!(&replay[9..], persisted.as_slice());
    let provider_row: (String, String) = db
        .connection()
        .query_row(
            "SELECT status,payload_json FROM orchestration_v2_projection_provider_turns
         WHERE provider_turn_id=?1 AND thread_id=?2",
            (PROVIDER_TURN, THREAD),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(provider_row.0, "completed");
    assert_eq!(
        serde_json::from_str::<Value>(&provider_row.1).unwrap(),
        provider_turn_record(true)
    );
    assert!(
        replay
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence)
    );
    assert!(
        replay[..6]
            .iter()
            .chain(&replay[8..])
            .all(|event| event.command_id.is_none())
    );
    let expected_text = [("Hello", true), ("Hello, fixture.", false)];
    for (event, (text, streaming)) in replay[6..8].iter().zip(expected_text) {
        assert_eq!(event.event.payload["text"], text);
        assert_eq!(event.event.payload["streaming"], streaming);
    }
    let folded = projector::fold(replay);
    assert_eq!(folded.messages.len(), 1);
    assert_eq!(folded.messages[0]["text"], expected_text[1].0);
    assert_eq!(folded.messages[0]["streaming"], false);

    for (table, stored) in [
        "orchestration_v2_projection_run_attempts",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_provider_threads",
    ]
    .into_iter()
    .zip(&persisted)
    {
        let (status, payload): (String, String) = db
            .connection()
            .query_row(
                &format!("SELECT status,payload_json FROM {table}"),
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, stored.event.payload["status"]);
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap(),
            stored.event.payload
        );
    }
    for (table, index) in [
        ("orchestration_v2_projection_run_attempts", 0),
        ("orchestration_v2_projection_nodes", 2),
    ] {
        assert_eq!(
            persisted[index].event.payload.get("providerTurnId"),
            Some(&Value::Null)
        );
        let link: Option<String> = db
            .connection()
            .query_row(
                &format!("SELECT provider_turn_id FROM {table}"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(link.is_none());
    }
    assert_eq!(persisted[1].event.payload["checkpointId"], Value::Null);
    let mut retry_ids = IdAllocator::seeded(["never-allocated"]);
    let duplicate = settle_ordinary_root_completion(
        &db,
        &ids.completion_scope(),
        &ids.provider,
        &terminal,
        &Timestamp::new(END),
        &mut retry_ids,
    );
    assert_eq!(retry_ids.issued(), 0);
    assert!(matches!(duplicate, Err(error) if error.0 == "run finalization fence conflict"));
    assert_eq!(
        EventStore::new(&db)
            .latest_agent_sequence(Some(THREAD))
            .unwrap() as u64,
        persisted.last().unwrap().sequence,
    );

    let captured: i64 = db
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_checkpoints",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(captured, 0);
    let outbox =
        SqliteOutbox::new(rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap());
    let settled_start = outbox.get(&start_effect.id).await.unwrap().unwrap();
    assert_eq!(settled_start.status, EffectStatus::Succeeded);
    assert_eq!(settled_start.attempt_count, 1);
    let pending = outbox
        .list_by_command_id(&CommandId::new(format!(
            "command:effect:checkpoint.capture:{RUN}"
        )))
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].id,
        EffectId::new(format!("effect:checkpoint.capture:{RUN}"))
    );
    assert_eq!(pending[0].status, EffectStatus::Pending);
    assert_eq!(pending[0].attempt_count, 0);
    assert_eq!(
        pending[0].request.to_wire(),
        json!({
            "type":"checkpoint.capture","runId":RUN,"scopeId":CHECKPOINT_SCOPE
        })
    );
    assert_eq!(calls.names(), ["open_session", "start_turn"]);
    CompletionReport {
        replayed_events: replayed_count,
        reply: message["text"].as_str().unwrap().to_owned(),
    }
}
