//! Disposable scripted root-turn completion across existing Rust seams.
//!
//! This test drives the steps explicitly. It does not start an RPC handler,
//! effect worker, real provider process, checkpoint capture, or Git command.
//! Only the dormant thread and resolved ready session are fixture input.
//! Startup commits and the durable delivery claim passes before FakeSession start.
//! Running and completed provider observations and root settlement use
//! registered Rust writers. Assistant text is checked
//! by SQLite projection and event-log replay, not a live UI.

use std::sync::Arc;

use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
#[cfg(test)]
use t3_native_server::services::{
    orch_engine::first_send_sqlite::{FirstSendOutcome, read_first_send_outcome},
    orchestration::db::Stored as DbStored,
};
use t3_native_server::services::{
    orch_engine::{
        assistant_text_sqlite::persist_plain_assistant_text,
        command::ServerCommand,
        command_replay_sqlite::read_early_thread_replay,
        effect::EffectStatus,
        event::StoredEvent,
        fake::{CallLog, FakeAdapter},
        first_send::FirstSendIds,
        first_send_sqlite::{FirstSendRequest, persist_first_send},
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
        outbox::{ClaimRequest, Outbox},
        outbox_sqlite::SqliteOutbox,
        projector,
        provider::{AdapterEvent, OpenSessionInput, ProviderAdapter, ProviderSession},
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
        store::Committed,
        store_read_sqlite::{decode_stored_event, read_command_events},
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

pub struct FixtureIds {
    pub thread: ThreadId,
    pub provider: ProviderInstanceId,
    pub session: ProviderSessionId,
    pub provider_thread: ProviderThreadId,
    pub provider_turn: ProviderTurnId,
    pub run: RunId,
    pub attempt: RunAttemptId,
    pub root: NodeId,
    pub checkpoint_scope: CheckpointScopeId,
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
    fn first_send_request<'a>(
        &'a self,
        message: &'a MessageId,
        provider_template: &'a Value,
        model: &'a Map<String, Value>,
        accepted_at: &'a Timestamp,
    ) -> FirstSendRequest<'a> {
        FirstSendRequest {
            thread: &self.thread,
            message,
            target: FirstSendIds {
                run: &self.run,
                attempt: &self.attempt,
                root: &self.root,
                provider_thread: &self.provider_thread,
                checkpoint_scope: &self.checkpoint_scope,
                instance: &self.provider,
            },
            provider_template,
            model,
            accepted_at,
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
    pub fn completion_scope(&self) -> RootCompletionScope<'_> {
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
    pub fn text_binding(&self) -> TextBinding<'_> {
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
    turns["supportsInterrupt"] = json!(true);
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

fn seed_dormant(tx: &Transaction<'_>, app: &Value, session: &Value) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,
          updated_at,payload_json,provider_instance_id)
         VALUES (?1,'fixture-project','Fixture root turn',?2,'approval-required','default',?3,?3,?4,?2)",
        params![THREAD, PROVIDER, START, app.to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
         (provider_session_id,thread_id,provider,provider_instance_id,driver,status,updated_at,payload_json)
         VALUES (?1,?2,?3,?3,'acp','ready',?4,?5)",
        params![SESSION, THREAD, PROVIDER, START, session.to_string()],
    ).unwrap();
}

pub struct CompletionReport {
    pub dispatch_events: usize,
    pub replayed_events: usize,
    pub reply: String,
}

pub struct StartedFixture {
    pub ids: FixtureIds,
    pub dir: tempfile::TempDir,
    pub db: Store,
    pub adapter: FakeAdapter,
    pub calls: CallLog,
    pub session: Arc<dyn ProviderSession>,
    pub frames: tokio::sync::broadcast::Receiver<AdapterEvent>,
    active_app: Value,
    send: ServerCommand,
    start_effect: EffectId,
    intake: Committed,
    startup: Vec<StoredEvent>,
    running_stored: StoredEvent,
}

impl StartedFixture {
    // Only used by consumers within the generated test fixture. The app row
    // is read after startup because it predates the first synthetic command.
    #[allow(dead_code)] // Completion example does not request a Stop.
    pub fn active_state(&self) -> ThreadState {
        let mut state = projector::fold(
            self.intake
                .stored_events
                .iter()
                .chain(&self.startup)
                .chain(std::iter::once(&self.running_stored))
                .cloned(),
        );
        state.thread = Some(self.active_app.clone());
        state
    }
}

fn fixture_send(id: &str, text: &str) -> ServerCommand {
    ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":id,"threadId":THREAD,"messageId":"fixture-prompt",
        "text":text,"createdBy":"user","creationSource":"web","attachments":[],
        "dispatchMode":{"type":"start_immediately"}
    }))
    .unwrap()
}

fn fixture_model() -> Map<String, Value> {
    Map::from_iter([
        ("instanceId".into(), json!(PROVIDER)),
        ("model".into(), json!("fixture-model")),
    ])
}

/// Start the generated run through ordinary intake and leased provider start.
/// Optional adapter frames follow the first running observation.
pub async fn start_fixture(extra_frames: Vec<AdapterEvent>) -> StartedFixture {
    let ids = FixtureIds::new();
    let app = app_thread();
    let waiting = pre_start_provider_thread();
    let model = fixture_model();
    let send = fixture_send("fixture-send", "Say hello");
    let mut script = vec![provider_update(false)];
    script.extend(extra_frames);
    let adapter = FakeAdapter::new(PROVIDER, "acp")
        .with_capabilities(capabilities().as_object().unwrap().clone())
        .with_script(script);
    let calls = adapter.calls();
    let session_record = ready_session();
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    assert!(read_early_thread_replay(&db, &send).unwrap().is_none());
    let tx = db.connection().unchecked_transaction().unwrap();
    seed_dormant(&tx, &app, &session_record);
    tx.commit().unwrap();
    let message_id = MessageId::new("fixture-prompt");
    let now = Timestamp::new(START);
    let request = || ids.first_send_request(&message_id, &waiting, &model, &now);
    let intake = persist_first_send(
        &db,
        &send,
        request(),
        &mut IdAllocator::seeded([
            "fixture-intake-provider-thread",
            "fixture-intake-run",
            "fixture-intake-attempt",
            "fixture-intake-root",
            "fixture-intake-scope",
            "fixture-intake-prompt",
            "fixture-intake-user-item",
        ]),
    )
    .unwrap()
    .result;
    assert!(intake.committed);
    assert_eq!(intake.stored_events.len(), 7);
    assert!(
        intake
            .stored_events
            .iter()
            .all(|row| row.command_id.as_ref() == Some(send.command_id()))
    );
    let prompt = intake.stored_events[5].event.payload.clone();
    let mut retry_ids = IdAllocator::seeded(["not-used-on-replay"]);
    let first_replay = persist_first_send(&db, &send, request(), &mut retry_ids)
        .unwrap()
        .result;
    assert!(!first_replay.committed);
    assert_eq!(first_replay.sequence, intake.sequence);
    assert_eq!(retry_ids.issued(), 0);
    let changed = fixture_send("fixture-send", "Not the same message");
    assert!(persist_first_send(&db, &changed, request(), &mut IdAllocator::random()).is_err());
    let occupied = fixture_send("fixture-other-send", "Say hello");
    assert!(persist_first_send(&db, &occupied, request(), &mut IdAllocator::random()).is_err());
    assert!(read_early_thread_replay(&db, &occupied).unwrap().is_none());
    assert_eq!(
        EventStore::new(&db)
            .latest_agent_sequence(Some(THREAD))
            .unwrap() as u64,
        intake.sequence,
    );
    assert!(calls.names().is_empty());

    let worker = "fixture-worker";
    let start_effect = EffectId::new(format!(
        "effect:{}:provider-turn.start:{RUN}",
        send.command_id()
    ));
    let start_outbox = SqliteOutbox::with_clock(
        rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap(),
        || START.parse().unwrap(),
    );
    let pending_start = start_outbox
        .list_by_command_id(send.command_id())
        .await
        .unwrap();
    assert_eq!(pending_start.len(), 1);
    assert_eq!(pending_start[0].id, start_effect);
    assert_eq!(pending_start[0].status, EffectStatus::Pending);
    assert!(
        start_outbox
            .list_by_command_id(occupied.command_id())
            .await
            .unwrap()
            .is_empty()
    );
    let claimed = start_outbox
        .claim_scoped_start(
            &ClaimRequest {
                worker_id: worker.into(),
                exclude_restart_continuations: true,
                ..Default::default()
            },
            &start_effect,
            send.command_id(),
            &ids.thread,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, start_effect);
    assert_eq!(&claimed.command_id, send.command_id());
    assert_eq!(claimed.thread_id, ids.thread);
    assert_eq!(
        claimed.request.to_wire(),
        json!({"type":"provider-turn.start","runId":RUN})
    );
    assert_eq!(claimed.status, EffectStatus::Running);
    assert_eq!(claimed.attempt_count, 1);
    assert_eq!(claimed.lease_owner.as_deref(), Some(worker));
    let claim = StartDeliveryClaim {
        effect: &start_effect,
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
            .unwrap() as u64,
        intake.sequence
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

    drop(start_outbox);
    StartedFixture {
        ids,
        dir,
        db,
        adapter,
        calls,
        session,
        frames,
        active_app,
        send,
        start_effect,
        intake,
        startup,
        running_stored,
    }
}

#[cfg(test)]
fn read_fixture_outcome_for(
    db: &Store,
    ids: &FixtureIds,
    send: &ServerCommand,
) -> DbStored<Option<FirstSendOutcome>> {
    let message = MessageId::new("fixture-prompt");
    let provider_template = pre_start_provider_thread();
    let model = fixture_model();
    let accepted_at = Timestamp::new(START);
    read_first_send_outcome(
        db,
        send,
        ids.first_send_request(&message, &provider_template, &model, &accepted_at),
    )
}

#[cfg(test)]
pub(crate) fn read_fixture_outcome(
    db: &Store,
    ids: &FixtureIds,
) -> DbStored<Option<FirstSendOutcome>> {
    read_fixture_outcome_for(db, ids, &fixture_send("fixture-send", "Say hello"))
}

#[cfg(test)]
fn check_completed_outcome(db: &Store, ids: &FixtureIds) {
    let check_completed = || match read_fixture_outcome(db, ids).unwrap() {
        Some(FirstSendOutcome::Completed {
            reply,
            completed_at,
        }) => {
            assert_eq!(reply, "Hello, fixture.");
            assert_eq!(completed_at, END);
        }
        _ => panic!("exact replay after reopening must report durable completion"),
    };
    check_completed();

    let changed = fixture_send("fixture-send", "A different prompt");
    assert!(read_fixture_outcome_for(db, ids, &changed).is_err());
    let unknown = fixture_send("fixture-unknown-send", "Say hello");
    assert!(
        read_fixture_outcome_for(db, ids, &unknown)
            .unwrap()
            .is_none()
    );

    // A completed run alone must not expose partially streamed assistant text.
    let tx = db.connection().unchecked_transaction().unwrap();
    assert_eq!(
        tx.execute(
            "UPDATE orchestration_v2_projection_messages
                SET payload_json=json_set(payload_json,'$.streaming',json('true'))
              WHERE thread_id=?1 AND message_id='fixture-reply'",
            [THREAD],
        )
        .unwrap(),
        1
    );
    assert!(read_fixture_outcome(db, ids).is_err());
    tx.rollback().unwrap();
    check_completed();

    let tx = db.connection().unchecked_transaction().unwrap();
    assert_eq!(
        tx.execute(
            "UPDATE orchestration_v2_projection_run_attempts
                SET status='running' WHERE attempt_id=?1",
            [ids.attempt.as_str()],
        )
        .unwrap(),
        1
    );
    assert!(read_fixture_outcome(db, ids).is_err());
    tx.rollback().unwrap();
    check_completed();
}

pub async fn run() -> CompletionReport {
    let StartedFixture {
        ids,
        dir,
        db,
        adapter,
        calls,
        session: _session,
        mut frames,
        send,
        start_effect,
        intake,
        startup,
        running_stored,
        ..
    } = start_fixture(vec![
        assistant("Hello", true),
        assistant("Hello, fixture.", false),
        provider_update(true),
        completed_terminal(),
    ])
    .await;
    assert_eq!(adapter.instance_id(), &ids.provider);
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

    let text_stored =
        persist_plain_assistant_text(&db, &ids.text_binding(), &ids.attempt, &text_events).unwrap();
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
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    #[cfg(test)]
    check_completed_outcome(&db, &ids);
    assert_eq!(
        read_command_events(&EventStore::new(&db), send.command_id()).unwrap(),
        intake.stored_events,
    );
    let calls_before_retry = calls.names();
    let early = read_early_thread_replay(&db, &send).unwrap().unwrap();
    assert!(early.replayed);
    assert_eq!(calls.names(), calls_before_retry);
    assert_eq!(early.stored_events, intake.stored_events);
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
            limit: Some(21),
            ..ReadQuery::default()
        })
        .unwrap()
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(replay.len(), 20);
    assert_eq!(&replay[..7], intake.stored_events.as_slice());
    let post_dispatch = &replay[7..];
    let replayed_count = post_dispatch.len();
    assert_eq!(replayed_count, 13);
    assert_eq!(&post_dispatch[..5], startup.as_slice());
    assert_eq!(post_dispatch[5], running_stored);
    assert_eq!(&post_dispatch[6..8], text_stored.as_slice());
    assert_eq!(post_dispatch[8], provider_stored);
    assert_eq!(&post_dispatch[9..], persisted.as_slice());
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
    assert!(post_dispatch.iter().all(|event| event.command_id.is_none()));
    let expected_text = [("Hello", true), ("Hello, fixture.", false)];
    for (event, (text, streaming)) in post_dispatch[6..8].iter().zip(expected_text) {
        assert_eq!(event.event.payload["text"], text);
        assert_eq!(event.event.payload["streaming"], streaming);
    }
    let folded = projector::fold(replay);
    assert_eq!(folded.messages.len(), 2);
    let assistant = folded
        .messages
        .iter()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["text"], expected_text[1].0);
    assert_eq!(assistant["streaming"], false);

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
    let settled_start = outbox.get(&start_effect).await.unwrap().unwrap();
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
        dispatch_events: intake.stored_events.len(),
        replayed_events: replayed_count,
        reply: message["text"].as_str().unwrap().to_owned(),
    }
}
