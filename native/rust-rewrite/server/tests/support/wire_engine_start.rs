//! Explicit first dispatch and claimed startup against an injected ACP session.

use std::sync::Arc;

use rusqlite::params;
use serde_json::{Map, Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    services::{
        orch_engine::{
            command::ServerCommand,
            effect::EffectStatus,
            event::StoredEvent,
            first_send::FirstSendIds,
            first_send_sqlite::{
                FirstSendOutcome, FirstSendRequest, persist_first_send, read_first_send_outcome,
            },
            ids::{
                CheckpointScopeId, EffectId, IdAllocator, MessageId, NodeId, ProviderInstanceId,
                ProviderSessionId, ProviderThreadId, ProviderTurnId, RunAttemptId, RunId, ThreadId,
                Timestamp,
            },
            ingest::TextBinding,
            outbox::{ClaimRequest, Outbox},
            outbox_sqlite::SqliteOutbox,
            provider::{
                AdapterEvent, EnsureThreadInput, OpenSessionInput, ProviderAdapter, ProviderSession,
            },
            run_completion::RootCompletionScope,
            run_start::{ResolvedRootStart, RootStartScope},
            run_start_sqlite::{RunStartTarget, prepare_and_persist_claimed_ordinary_root_start},
            start_claim_delivery_sqlite::{
                StartDeliveryClaim, require_claimed_ordinary_start_delivery,
            },
            store::Committed,
            turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
        },
        orchestration::db::{DATABASE_FILE, Store, Stored},
    },
};

use super::wire_engine_peer::{APP_SESSION, INSTANCE, MODEL, NATIVE_SESSION, PROMPT, THREAD};

const RUN: &str = "wire-engine-run";
const ATTEMPT: &str = "wire-engine-attempt";
const MESSAGE: &str = "wire-engine-prompt";
const WORKER: &str = "wire-engine-test-worker";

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
            native_thread_id: NATIVE_SESSION,
        }
    }

    pub fn start_target(&self) -> RunStartTarget<'_> {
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

pub struct StartedFixture {
    pub ids: FixtureIds,
    pub dir: tempfile::TempDir,
    pub db: Store,
    pub _session: Arc<dyn ProviderSession>,
    pub frames: tokio::sync::broadcast::Receiver<AdapterEvent>,
    pub send: ServerCommand,
    pub start_effect: EffectId,
    pub claim_attempt_count: u32,
    pub worker_id: &'static str,
    pub accepted_at: Timestamp,
    pub provider_template: Value,
    pub intake: Committed,
    pub startup: Vec<StoredEvent>,
}

fn model() -> Map<String, Value> {
    Map::from_iter([
        ("instanceId".into(), json!(INSTANCE)),
        ("model".into(), json!(MODEL)),
    ])
}

pub fn read_fixture_outcome(
    db: &Store,
    fixture: &StartedFixture,
) -> Stored<Option<FirstSendOutcome>> {
    read_first_send_outcome(
        db,
        &fixture.send,
        fixture.ids.first_send_request(
            &MessageId::new(MESSAGE),
            &fixture.provider_template,
            &model(),
            &fixture.accepted_at,
        ),
    )
}

pub async fn start_fixture(adapter: &AcpProviderAdapter) -> StartedFixture {
    let model = model();
    let session = adapter
        .open_session(OpenSessionInput {
            thread_id: THREAD.into(),
            provider_session_id: APP_SESSION.into(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    let ready = session.provider_session();
    let waiting = session
        .ensure_thread(EnsureThreadInput {
            thread_id: THREAD.into(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(ready["id"], APP_SESSION);
    assert_eq!(
        waiting["nativeThreadRef"],
        json!({"driver":"acp","nativeId":NATIVE_SESSION,"strength":"strong"})
    );
    let ids = FixtureIds {
        thread: THREAD.into(),
        provider: INSTANCE.into(),
        session: APP_SESSION.into(),
        provider_thread: waiting["id"].as_str().unwrap().into(),
        provider_turn: ProviderTurnId::new(format!("acp-text-turn:{ATTEMPT}:1")),
        run: RUN.into(),
        attempt: ATTEMPT.into(),
        root: "wire-engine-root".into(),
        checkpoint_scope: "wire-engine-scope".into(),
    };
    let time = ready["updatedAt"].as_str().unwrap();
    let accepted_at = Timestamp::new(time);
    let app = json!({"id":THREAD,"projectId":"fixture-project","title":"Wire root turn",
        "activeProviderThreadId":null,"providerInstanceId":INSTANCE,"archivedAt":null,"deletedAt":null,
        "worktreePath":null,"forkedFrom":null,"runtimeMode":"approval-required","interactionMode":"default",
        "createdAt":time,"updatedAt":time});
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json,provider_instance_id)
         VALUES (?1,'fixture-project','Wire root turn',?2,'approval-required','default',?3,?3,?4,?2)",
        params![THREAD, INSTANCE, time, app.to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
         (provider_session_id,thread_id,provider,provider_instance_id,driver,status,updated_at,payload_json)
         VALUES (?1,?2,?3,?3,'acp','ready',?4,?5)",
        params![APP_SESSION, THREAD, INSTANCE, time, ready.to_string()],
    ).unwrap();
    tx.commit().unwrap();

    let send = ServerCommand::decode_client(&json!({"type":"message.dispatch","commandId":"wire-engine-send",
        "threadId":THREAD,"messageId":MESSAGE,"text":PROMPT,"createdBy":"user","creationSource":"web","attachments":[],
        "dispatchMode":{"type":"start_immediately"}})).unwrap();
    let intake = persist_first_send(
        &db,
        &send,
        ids.first_send_request(&MessageId::new(MESSAGE), &waiting, &model, &accepted_at),
        &mut IdAllocator::seeded([
            "wire-intake-provider-thread",
            "wire-intake-run",
            "wire-intake-attempt",
            "wire-intake-root",
            "wire-intake-scope",
            "wire-intake-prompt",
            "wire-intake-user-item",
        ]),
    )
    .unwrap()
    .result;
    assert!(intake.committed);
    assert_eq!(intake.stored_events.len(), 7);
    let start_effect = EffectId::new(format!(
        "effect:{}:provider-turn.start:{RUN}",
        send.command_id()
    ));
    // The exact lease is private and uses the normal outbox ordering rules.
    let outbox =
        SqliteOutbox::new(rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap());
    let queued = outbox.list_by_command_id(send.command_id()).await.unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, start_effect);
    assert_eq!(queued[0].status, EffectStatus::Pending);
    let claimed = outbox
        .claim_scoped_start(
            &ClaimRequest {
                worker_id: WORKER.into(),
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
    assert_eq!(
        claimed.request.to_wire(),
        json!({"type":"provider-turn.start","runId":RUN})
    );
    assert_eq!(claimed.status, EffectStatus::Running);
    assert_eq!(claimed.attempt_count, 1);
    assert_eq!(claimed.lease_owner.as_deref(), Some(WORKER));
    let claim = StartDeliveryClaim {
        effect: &start_effect,
        worker_id: WORKER,
        claim_attempt_count: claimed.attempt_count,
    };
    // The ordinary projection stores observed provider times at millisecond
    // precision. Preserve the exact handshake timestamps, but choose a fresh
    // canonical start after the handshake before asking the adapter to run.
    let accepted_clock = time.parse::<jiff::Timestamp>().unwrap();
    let started_at = loop {
        let now = jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        if now.parse::<jiff::Timestamp>().unwrap() >= accepted_clock {
            break Timestamp::new(now);
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    };
    let startup = prepare_and_persist_claimed_ordinary_root_start(
        &db,
        &claim,
        ids.start_scope(),
        ResolvedRootStart {
            provider_session: ready,
            loaded_provider_thread: &waiting,
        },
        &started_at,
        &mut IdAllocator::seeded([
            "wire-session-ready",
            "wire-thread-active",
            "wire-run-running",
            "wire-attempt-running",
            "wire-root-running",
        ]),
    )
    .unwrap();
    assert_eq!(startup.len(), 5);
    assert_eq!(startup[0].event.payload, *ready);

    let turn =
        {
            let tx = db.connection().unchecked_transaction().unwrap();
            let active: String = tx.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [THREAD], |row| row.get(0),
        ).unwrap();
            let active: Value = serde_json::from_str(&active).unwrap();
            let turn = prepare_bound_text_turn(
                BoundTextTurn {
                    thread: &ids.thread,
                    session_id: &ids.session,
                    provider_thread: &ids.provider_thread,
                    instance: &ids.provider,
                    driver: "acp",
                },
                adapter,
                session.as_ref(),
                TextTurnRequest {
                    run: &ids.run,
                    attempt: &ids.attempt,
                    root_node: &ids.root,
                    run_ordinal: 1,
                    provider_turn_ordinal: 1,
                    app_thread: &active,
                    provider_thread: &waiting,
                    message: &intake.stored_events[5].event.payload,
                    model_selection: &model,
                },
            )
            .unwrap();
            let mut expected = turn.provider_thread.clone();
            expected["updatedAt"] = json!(started_at);
            assert_eq!(expected, startup[1].event.payload);
            require_claimed_ordinary_start_delivery(&tx, &claim, &ids.start_target()).unwrap();
            tx.rollback().unwrap();
            turn
        };
    let frames = session.subscribe();
    session.start_turn(turn).await.unwrap();
    StartedFixture {
        ids,
        dir,
        db,
        _session: session,
        frames,
        send,
        start_effect,
        claim_attempt_count: claimed.attempt_count,
        worker_id: WORKER,
        accepted_at,
        provider_template: waiting,
        intake,
        startup,
    }
}
