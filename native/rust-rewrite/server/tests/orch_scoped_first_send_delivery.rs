//! Durable first-send delivery evidence, without asking an adapter to start a turn.

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        first_send::FirstSendIds,
        first_send_scoped_delivery::require_scoped_first_send_delivery,
        first_send_sqlite::{FirstSendRequest, persist_scoped_first_send},
        ids::{
            CheckpointScopeId, EffectId, IdAllocator, MessageId, NodeId, ProjectId,
            ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId, ThreadId,
            Timestamp,
        },
        outbox::ClaimRequest,
        outbox_sqlite::SqliteOutbox,
        run_start::{ResolvedRootStart, RootStartScope},
        run_start_sqlite::{RunStartTarget, prepare_and_persist_claimed_ordinary_root_start},
        start_claim_delivery_sqlite::{
            StartDeliveryClaim, require_claimed_ordinary_start_delivery,
        },
    },
    orchestration::db::{DATABASE_FILE, Store, Stored},
};

const BEFORE: &str = "2026-12-06T19:00:00.000Z";
const STARTED: &str = "2026-12-06T19:00:01.000Z";
const PROJECT: &str = "scope-project";
const THREAD: &str = "scope-thread";
const INSTANCE: &str = "fixture-acp";
const SESSION: &str = "scope-session";
const NATIVE: &str = "scope-native";
const PROVIDER_THREAD: &str = "scope-provider-thread";
const RUN: &str = "scope-run";
const ROOT: &str = "scope-root";
const ATTEMPT: &str = "scope-attempt";
const COMMAND: &str = "scope-command";
const MESSAGE: &str = "scope-message";
const WORKER: &str = "scope-worker";

fn command(id: &str, prompt: &str) -> ServerCommand {
    ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":id,"threadId":THREAD,"messageId":MESSAGE,
        "text":prompt,"createdBy":"user","creationSource":"mobile","attachments":[],
        "dispatchMode":{"type":"start_immediately"}
    }))
    .unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    command: ServerCommand,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    session: ProviderSessionId,
    provider_thread: ProviderThreadId,
    message: MessageId,
    run: RunId,
    root: NodeId,
    attempt: RunAttemptId,
    checkpoint: CheckpointScopeId,
    template: Value,
    model: Map<String, Value>,
    accepted: Timestamp,
    effect: EffectId,
    claim_generation: u32,
}

impl Fixture {
    async fn seeded() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut fixture = Self {
            _dir: dir,
            store,
            command: command(COMMAND, "  exact text\n"),
            project: PROJECT.into(),
            thread: THREAD.into(),
            instance: INSTANCE.into(),
            session: SESSION.into(),
            provider_thread: PROVIDER_THREAD.into(),
            message: MESSAGE.into(),
            run: RUN.into(),
            root: ROOT.into(),
            attempt: ATTEMPT.into(),
            checkpoint: "scope-checkpoint".into(),
            template: json!({
                "id":PROVIDER_THREAD,"appThreadId":THREAD,"providerSessionId":SESSION,
                "providerInstanceId":INSTANCE,"driver":"acp","status":"idle",
                "nativeThreadRef":{"driver":"acp","nativeId":NATIVE,"strength":"strong"},
                "ownerNodeId":null,"forkedFrom":null,"nativeConversationHeadRef":null,
                "firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"pendingBackgroundTasks":[],
                "createdAt":BEFORE,"updatedAt":BEFORE,"contextUsage":null,
            }),
            model: Map::from_iter([
                ("instanceId".into(), json!(INSTANCE)),
                ("model".into(), json!("fixture-model")),
            ]),
            accepted: Timestamp::new(BEFORE),
            effect: EffectId::new(format!("effect:{COMMAND}:provider-turn.start:{RUN}")),
            claim_generation: 0,
        };
        let app = json!({
            "id":THREAD,"projectId":PROJECT,"title":"Disposable root",
            "activeProviderThreadId":null,"providerInstanceId":INSTANCE,"archivedAt":null,
            "deletedAt":null,"worktreePath":null,"forkedFrom":null,"runtimeMode":"approval-required",
            "interactionMode":"default","createdAt":BEFORE,"updatedAt":BEFORE,
        });
        let session = json!({
            "id":SESSION,"driver":"acp","providerInstanceId":INSTANCE,"status":"ready",
            "cwd":"/fixture-not-executed","model":null,"capabilities":{},
            "extensionStatuses":[],"createdAt":BEFORE,"updatedAt":BEFORE,"lastError":null,
        });
        let conn = fixture.store.connection();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                 created_at,updated_at,payload_json,provider_instance_id)
             VALUES (?1,?2,'Disposable root',?3,'approval-required','default',?4,?4,?5,?3)",
            params![THREAD, PROJECT, INSTANCE, BEFORE, app.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_sessions
                (provider_session_id,thread_id,provider,provider_instance_id,driver,status,
                 updated_at,payload_json)
             VALUES (?1,?2,?3,?3,'acp','ready',?4,?5)",
            params![SESSION, THREAD, INSTANCE, BEFORE, session.to_string()],
        )
        .unwrap();
        let intake = persist_scoped_first_send(
            &fixture.store,
            &fixture.project,
            &fixture.command,
            fixture.request(),
            &mut IdAllocator::seeded((0..7).map(|i| format!("intake-event-{i}"))),
        )
        .unwrap();
        assert!(intake.result.committed);
        let outbox =
            SqliteOutbox::new(Connection::open(fixture._dir.path().join(DATABASE_FILE)).unwrap());
        let claim = outbox
            .claim_scoped_start(
                &ClaimRequest {
                    worker_id: WORKER.into(),
                    exclude_restart_continuations: true,
                    ..Default::default()
                },
                &fixture.effect,
                fixture.command.command_id(),
                &fixture.thread,
            )
            .await
            .unwrap()
            .unwrap();
        fixture.claim_generation = claim.attempt_count;
        let mut loaded = fixture.template.clone();
        loaded["updatedAt"] = json!(STARTED);
        let startup = prepare_and_persist_claimed_ordinary_root_start(
            &fixture.store,
            &fixture.claim(),
            RootStartScope {
                thread: &fixture.thread,
                run: &fixture.run,
                attempt: &fixture.attempt,
                root_node: &fixture.root,
                provider_thread: &fixture.provider_thread,
                provider_session: &fixture.session,
                checkpoint_scope: &fixture.checkpoint,
                instance: &fixture.instance,
                driver: "acp",
                native_thread_id: NATIVE,
            },
            ResolvedRootStart {
                provider_session: &session,
                loaded_provider_thread: &loaded,
            },
            &Timestamp::new(STARTED),
            &mut IdAllocator::seeded((0..5).map(|i| format!("startup-event-{i}"))),
        )
        .unwrap();
        assert_eq!(startup.len(), 5);
        fixture
    }

    fn request(&self) -> FirstSendRequest<'_> {
        FirstSendRequest {
            thread: &self.thread,
            message: &self.message,
            target: FirstSendIds {
                run: &self.run,
                attempt: &self.attempt,
                root: &self.root,
                provider_thread: &self.provider_thread,
                checkpoint_scope: &self.checkpoint,
                instance: &self.instance,
            },
            provider_template: &self.template,
            model: &self.model,
            accepted_at: &self.accepted,
        }
    }

    fn claim(&self) -> StartDeliveryClaim<'_> {
        StartDeliveryClaim {
            effect: &self.effect,
            worker_id: WORKER,
            claim_attempt_count: self.claim_generation,
        }
    }

    fn target(&self) -> RunStartTarget<'_> {
        RunStartTarget {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            root_node: &self.root,
            provider_thread: &self.provider_thread,
            provider_session: &self.session,
            instance: &self.instance,
            driver: "acp",
        }
    }

    fn check(
        &self,
        project: &ProjectId,
        command: &ServerCommand,
        claim: &StartDeliveryClaim<'_>,
        target: &RunStartTarget<'_>,
    ) -> Stored<()> {
        require_scoped_first_send_delivery(
            &self.store,
            project,
            command,
            self.request(),
            claim,
            target,
        )
    }
}

#[tokio::test]
async fn current_claim_for_the_exact_pending_send_is_read_only() {
    let fixture = Fixture::seeded().await;
    let conn = fixture.store.connection();
    let changes = conn.total_changes();
    fixture
        .check(
            &fixture.project,
            &fixture.command,
            &fixture.claim(),
            &fixture.target(),
        )
        .unwrap();
    assert!(conn.is_autocommit());

    fixture
        .check(
            &fixture.project,
            &fixture.command,
            &fixture.claim(),
            &fixture.target(),
        )
        .unwrap();
    assert!(conn.is_autocommit());
    assert_eq!(conn.total_changes(), changes);
}

#[tokio::test]
async fn foreign_scope_and_stale_lease_cannot_use_the_valid_projection() {
    let fixture = Fixture::seeded().await;
    let conn = fixture.store.connection();
    let changes = conn.total_changes();
    let target = fixture.target();
    let claim = fixture.claim();
    let foreign = ProjectId::new("foreign-project");
    assert!(
        fixture
            .check(&foreign, &fixture.command, &claim, &target)
            .is_err()
    );
    assert!(
        fixture
            .check(
                &fixture.project,
                &command("foreign-command", "  exact text\n"),
                &claim,
                &target,
            )
            .is_err()
    );
    assert!(
        fixture
            .check(
                &fixture.project,
                &command(COMMAND, "changed text"),
                &claim,
                &target,
            )
            .is_err()
    );
    let stale = StartDeliveryClaim {
        claim_attempt_count: fixture.claim_generation + 1,
        ..fixture.claim()
    };
    assert!(
        fixture
            .check(&fixture.project, &fixture.command, &stale, &target)
            .is_err()
    );
    let foreign_worker = StartDeliveryClaim {
        worker_id: "other-worker",
        ..fixture.claim()
    };
    assert!(
        fixture
            .check(&fixture.project, &fixture.command, &foreign_worker, &target)
            .is_err()
    );
    let wrong_session = ProviderSessionId::new("other-session");
    assert!(
        fixture
            .check(
                &fixture.project,
                &fixture.command,
                &claim,
                &RunStartTarget {
                    provider_session: &wrong_session,
                    ..target
                },
            )
            .is_err()
    );
    assert!(conn.is_autocommit());
    assert_eq!(conn.total_changes(), changes);
}

#[tokio::test]
async fn same_lease_cannot_cover_an_outbox_row_indexed_to_a_different_command() {
    let fixture = Fixture::seeded().await;
    let conn = fixture.store.connection();
    assert_eq!(
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET command_id='foreign-command'
             WHERE effect_id=?1",
            [fixture.effect.as_str()],
        )
        .unwrap(),
        1,
    );
    let changes = conn.total_changes();
    let claim = fixture.claim();
    let target = fixture.target();
    let tx = conn.unchecked_transaction().unwrap();
    // The underlying lease/projection gate is not a command association check.
    require_claimed_ordinary_start_delivery(&tx, &claim, &target).unwrap();
    tx.rollback().unwrap();
    assert!(
        fixture
            .check(&fixture.project, &fixture.command, &claim, &target)
            .is_err()
    );
    assert!(conn.is_autocommit());
    assert_eq!(conn.total_changes(), changes);
}
