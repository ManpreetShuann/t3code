//! Disposable scripted root-turn completion across existing Rust seams.
//!
//! This test drives the steps explicitly. It does not start an RPC handler,
//! effect worker, real provider process, checkpoint capture, or Git command.
//! The running projection is seeded; the completed provider fact is ingested.
//! message visibility is checked by SQLite projection and event-log replay,
//! not a live UI.

use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        command_replay_sqlite::read_early_thread_replay,
        effect::EffectStatus,
        fake::FakeAdapter,
        ids::{
            CheckpointScopeId, CommandId, EffectId, EventId, IdAllocator, NodeId,
            ProviderInstanceId, ProviderSessionId, ProviderThreadId, ProviderTurnId, RawEventId,
            RunAttemptId, RunId, ThreadId, Timestamp,
        },
        ingest::{
            PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
            normalize_assistant_text, normalize_completed_provider_turn,
            normalize_completed_root_terminal,
        },
        outbox::Outbox,
        outbox_sqlite::SqliteOutbox,
        project_text_sqlite::project_plain_assistant_messages,
        projector,
        provider::{AdapterEvent, OpenSessionInput, ProviderAdapter},
        provider_turn_sqlite::persist_completed_provider_turn,
        run_completion::RootCompletionScope,
        run_completion_sqlite::settle_ordinary_root_completion,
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
        "activeProviderThreadId":PROVIDER_THREAD,"providerInstanceId":PROVIDER,"archivedAt":null,
        "deletedAt":null,"worktreePath":null,"forkedFrom":null,"runtimeMode":"approval-required",
        "interactionMode":"default","createdAt":START,"updatedAt":START
    })
}
fn pre_start_provider_thread() -> Value {
    json!({
        "id":PROVIDER_THREAD,"appThreadId":THREAD,"providerSessionId":SESSION,"providerInstanceId":PROVIDER,
        "driver":"acp","status":"idle","nativeThreadRef":{"driver":"acp","nativeId":"fixture-only","strength":"strong"},
        "ownerNodeId":null,"forkedFrom":null,"nativeConversationHeadRef":null,"firstRunOrdinal":null,
        "lastRunOrdinal":null,"handoffIds":[],"pendingBackgroundTasks":[],"createdAt":START,"updatedAt":START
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

fn completed_provider_update() -> AdapterEvent {
    AdapterEvent::decode(&json!({
        "type":"provider_turn.updated","driver":"acp","threadId":THREAD,
        "providerTurn":provider_turn_record(true),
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
fn running_snapshot(app: Value, provider: Value, model: &Map<String, Value>) -> ThreadState {
    ThreadState {
        thread: Some(app),
        runs: vec![json!({
            "id":RUN,"threadId":THREAD,"ordinal":1,"providerInstanceId":PROVIDER,"modelSelection":model,
            "providerThreadId":PROVIDER_THREAD,"userMessageId":"fixture-prompt","rootNodeId":ROOT,
            "activeAttemptId":ATTEMPT,"status":"running","requestedAt":START,"startedAt":START,
            "completedAt":null,"checkpointId":null,"contextHandoffId":null
        })],
        attempts: vec![json!({
            "id":ATTEMPT,"runId":RUN,"attemptOrdinal":1,"rootNodeId":ROOT,"providerInstanceId":PROVIDER,
            "providerThreadId":PROVIDER_THREAD,"providerTurnId":PROVIDER_TURN,"reason":"initial","status":"running",
            "startedAt":START,"completedAt":null
        })],
        nodes: vec![json!({
            "id":ROOT,"threadId":THREAD,"runId":RUN,"parentNodeId":null,"rootNodeId":ROOT,"kind":"root_turn",
            "status":"running","countsForRun":true,"providerThreadId":PROVIDER_THREAD,"providerTurnId":PROVIDER_TURN,
            "nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":null,"startedAt":START,"completedAt":null
        })],
        provider_threads: vec![provider],
        provider_turns: vec![provider_turn_record(false)],
        checkpoint_scopes: vec![json!({
            "id":CHECKPOINT_SCOPE,"threadId":THREAD,"runId":RUN,"nodeId":ROOT,"parentScopeId":null,
            "providerThreadId":PROVIDER_THREAD,"kind":"root_run","ordinalWithinParent":0,
            "advancesAppRunCount":true,"cwd":"/fixture-not-executed","createdAt":START
        })],
        ..ThreadState::default()
    }
}
fn seed(tx: &Transaction<'_>, snapshot: &ThreadState) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,active_provider_thread_id,
          created_at,updated_at,payload_json,provider_instance_id)
         VALUES (?1,'fixture-project','Fixture root turn',?2,'approval-required','default',?3,?4,?4,?5,?2)",
        params![THREAD, PROVIDER, PROVIDER_THREAD, START, snapshot.thread.as_ref().unwrap().to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
         (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES (?1,?2,1,?3,?3,?4,'running',?5,?6)",
        params![RUN, THREAD, PROVIDER, PROVIDER_THREAD, START, snapshot.runs[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
         (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
          provider_thread_id,provider_turn_id,status,payload_json)
         VALUES (?1,?2,?3,1,?4,?5,?5,?6,?7,'running',?8)",
        params![
            ATTEMPT,
            THREAD,
            RUN,
            ROOT,
            PROVIDER,
            PROVIDER_THREAD,
            PROVIDER_TURN,
            snapshot.attempts[0].to_string()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
         (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,provider_turn_id,started_at,payload_json)
         VALUES (?1,?2,?3,?1,'root_turn','running',?4,?5,?6,?7)",
        params![ROOT, THREAD, RUN, PROVIDER_THREAD, PROVIDER_TURN, START, snapshot.nodes[0].to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
         (provider_thread_id,thread_id,owner_node_id,provider,driver,provider_instance_id,
          provider_session_id,status,first_run_ordinal,last_run_ordinal,updated_at,payload_json)
         VALUES (?1,?2,NULL,?3,'acp',?3,?4,'active',1,1,?5,?6)",
        params![
            PROVIDER_THREAD,
            THREAD,
            PROVIDER,
            SESSION,
            START,
            snapshot.provider_threads[0].to_string()
        ],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns
         (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,started_at,completed_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,1,'running',?6,NULL,?7)",
        params![PROVIDER_TURN, THREAD, PROVIDER_THREAD, ROOT, ATTEMPT, START, snapshot.provider_turns[0].to_string()],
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
            snapshot.checkpoint_scopes[0].to_string()
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn scripted_root_turn_text_and_completion_survive_reopen_without_executing_checkpoint() {
    let ids = FixtureIds::new();
    let app = app_thread();
    let waiting = pre_start_provider_thread();
    let model = Map::from_iter([
        ("instanceId".into(), json!(PROVIDER)),
        ("model".into(), json!("fixture-model")),
    ]);
    let prompt = json!({
        "id":"fixture-prompt","threadId":THREAD,"runId":RUN,"nodeId":ROOT,"role":"user",
        "text":"Say hello","attachments":[],"streaming":false,"createdBy":"user","creationSource":"web"
    });
    let adapter = FakeAdapter::new(PROVIDER, "acp").with_script(vec![
        assistant("Hello", true),
        assistant("Hello, fixture.", false),
        completed_provider_update(),
        completed_terminal(),
    ]);
    let calls = adapter.calls();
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
            app_thread: &app,
            provider_thread: &waiting,
            message: &prompt,
            model_selection: &model,
        },
    )
    .unwrap();
    let active = turn.provider_thread.clone();
    let mut frames = session.subscribe();
    session.start_turn(turn).await.unwrap();
    assert_eq!(calls.names(), ["open_session", "start_turn"]);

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
    let provider_update = frames.try_recv().unwrap();
    assert_eq!(provider_update, completed_provider_update());
    let provider_fact = normalize_completed_provider_turn(
        ids.text_binding(),
        &ids.provider,
        &provider_update,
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

    let send = ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":"fixture-send","threadId":THREAD,"messageId":"fixture-prompt",
        "text":"Say hello","createdBy":"user","creationSource":"web","attachments":[],
        "dispatchMode":{"type":"start_immediately"}
    })).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let snapshot = running_snapshot(app, active, &model);
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx, &snapshot);
    tx.commit().unwrap();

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
    drop(db);

    let db = Store::open(dir.path()).unwrap();
    assert_eq!(
        read_command_events(&EventStore::new(&db), send.command_id()).unwrap(),
        text_commit.result.stored_events,
    );
    let early = read_early_thread_replay(&db, &send).unwrap().unwrap();
    assert!(early.replayed);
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
            limit: Some(8),
            ..ReadQuery::default()
        })
        .unwrap()
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(replay.len(), 7);
    assert_eq!(&replay[..2], text_commit.result.stored_events.as_slice());
    assert_eq!(replay[2], provider_stored);
    assert_eq!(&replay[3..], persisted.as_slice());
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
    assert!(replay[2..].iter().all(|event| event.command_id.is_none()));
    let expected_text = [("Hello", true), ("Hello, fixture.", false)];
    for (event, (text, streaming)) in replay[..2].iter().zip(expected_text) {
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
}
