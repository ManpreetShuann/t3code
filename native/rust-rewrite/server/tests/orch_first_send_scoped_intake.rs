//! Scoped ordinary first-send intake with only an in-memory SQLite store.
//! The test observes the pending outbox row but never delivers it.

use rusqlite::params;
use serde_json::{Map, json};
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        first_send::FirstSendIds,
        first_send_sqlite::{FirstSendRequest, persist_scoped_first_send},
        ids::{
            CheckpointScopeId, IdAllocator, MessageId, NodeId, ProjectId, ProviderInstanceId,
            ProviderThreadId, RunAttemptId, RunId, ThreadId, Timestamp,
        },
        store_sqlite::SqliteCommitted,
    },
    orchestration::db::{Store, Stored},
};

const PROJECT: &str = "scoped-project";
const FOREIGN: &str = "sibling-project";
const THREAD: &str = "scoped-thread";
const INSTANCE: &str = "fixture-acp";
const COMMAND: &str = "wire-client-command";
const MESSAGE: &str = "wire-client-message";
const SESSION: &str = "scoped-ready-session";
const PROVIDER_THREAD: &str = "scoped-provider-thread";
const RUN: &str = "scoped-run";
const NOW: &str = "2026-12-06T19:00:00.000Z";
const PROMPT: &str = "  hello नमस्ते\n";

fn command(prompt: &str) -> ServerCommand {
    ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":COMMAND,"threadId":THREAD,
        "messageId":MESSAGE,"createdBy":"user","creationSource":"mobile",
        "text":prompt,"attachments":[],"dispatchMode":{"type":"start_immediately"}
    }))
    .unwrap()
}

fn fixture(sql_project: &str, payload_project: &str) -> Store {
    let store = Store::open_memory().unwrap();
    let thread = json!({
        "id":THREAD,"projectId":payload_project,"title":"Disposable root",
        "activeProviderThreadId":null,"providerInstanceId":INSTANCE,
        "archivedAt":null,"deletedAt":null,"worktreePath":null,"forkedFrom":null,
        "runtimeMode":"approval-required","interactionMode":"default",
        "createdAt":NOW,"updatedAt":NOW,
    });
    let session = json!({
        "id":SESSION,"driver":"acp","providerInstanceId":INSTANCE,"status":"ready","updatedAt":NOW,
    });
    let tx = store.connection().unchecked_transaction().unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
          created_at,updated_at,payload_json,provider_instance_id)
         VALUES (?1,?2,'Disposable root',?3,'approval-required','default',?4,?4,?5,?3)",
        params![THREAD, sql_project, INSTANCE, NOW, thread.to_string()],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
         (provider_session_id,thread_id,provider,provider_instance_id,driver,status,
          updated_at,payload_json)
         VALUES (?1,?2,?3,?3,'acp','ready',?4,?5)",
        params![SESSION, THREAD, INSTANCE, NOW, session.to_string()],
    )
    .unwrap();
    tx.commit().unwrap();
    store
}

fn intake(
    store: &Store,
    project: &str,
    command: &ServerCommand,
    ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    let template = json!({
        "id":PROVIDER_THREAD,"appThreadId":THREAD,"providerSessionId":SESSION,
        "providerInstanceId":INSTANCE,"driver":"acp","status":"idle",
        "nativeThreadRef":{"driver":"acp","nativeId":"fixture-only","strength":"strong"},
        "ownerNodeId":null,"forkedFrom":null,"nativeConversationHeadRef":null,
        "firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"pendingBackgroundTasks":[],
        "createdAt":NOW,"updatedAt":NOW,"contextUsage":null,
    });
    let model = Map::from_iter([
        ("instanceId".into(), json!(INSTANCE)),
        ("model".into(), json!("fixture-model")),
    ]);
    persist_scoped_first_send(
        store,
        &ProjectId::new(project),
        command,
        FirstSendRequest {
            thread: &ThreadId::new(THREAD),
            message: &MessageId::new(MESSAGE),
            target: FirstSendIds {
                run: &RunId::new(RUN),
                attempt: &RunAttemptId::new("scoped-attempt"),
                root: &NodeId::new("scoped-root"),
                provider_thread: &ProviderThreadId::new(PROVIDER_THREAD),
                checkpoint_scope: &CheckpointScopeId::new("scoped-checkpoint"),
                instance: &ProviderInstanceId::new(INSTANCE),
            },
            provider_template: &template,
            model: &model,
            accepted_at: &Timestamp::new(NOW),
        },
        ids,
    )
}

fn counts(store: &Store) -> (u64, u64, u64) {
    store
        .connection()
        .query_row(
            "SELECT (SELECT count(*) FROM orchestration_command_receipts),
                    (SELECT count(*) FROM orchestration_events),
                    (SELECT count(*) FROM orchestration_v2_effect_outbox)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

#[test]
fn a_foreign_or_divergent_project_does_not_allocate_or_write_anything() {
    for (sql_project, payload_project, caller_project) in [
        (PROJECT, PROJECT, FOREIGN),
        (PROJECT, FOREIGN, PROJECT),
        (FOREIGN, PROJECT, PROJECT),
        (PROJECT, FOREIGN, FOREIGN),
    ] {
        let store = fixture(sql_project, payload_project);
        let before = store.connection().total_changes();
        let mut ids = IdAllocator::seeded(["must-not-be-used"]);
        assert!(
            intake(&store, caller_project, &command(PROMPT), &mut ids).is_err(),
            "admitted {caller_project} against SQL {sql_project} / JSON {payload_project}"
        );
        assert_eq!(ids.issued(), 0);
        assert_eq!(counts(&store), (0, 0, 0));
        assert_eq!(store.connection().total_changes(), before);
    }
}

#[test]
fn exact_scope_commits_one_start_and_only_exact_same_project_replays() {
    let store = fixture(PROJECT, PROJECT);
    let command = command(PROMPT);
    let mut ids = IdAllocator::seeded((0..7).map(|i| format!("scoped-event-{i}")));
    let intake_result = intake(&store, PROJECT, &command, &mut ids).unwrap();
    assert!(intake_result.result.committed);
    assert_eq!(ids.issued(), 7);
    assert_eq!(intake_result.result.stored_events.len(), 7);
    assert_eq!(counts(&store), (1, 7, 1));
    let event = &intake_result.result.stored_events[5];
    assert_eq!(event.event.payload["id"], MESSAGE);
    assert_eq!(event.event.payload["creationSource"], "mobile");
    assert_eq!(event.event.payload["text"], PROMPT);
    assert_eq!(event.command_id.as_ref(), Some(command.command_id()));

    let pending: (String, String, String, String, u64) = store
        .connection()
        .query_row(
            "SELECT command_id,thread_id,effect_type,status,attempt_count
             FROM orchestration_v2_effect_outbox",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        pending,
        (
            COMMAND.into(),
            THREAD.into(),
            "provider-turn.start".into(),
            "pending".into(),
            0
        ),
    );

    let before = store.connection().total_changes();
    let mut retry_ids = IdAllocator::seeded(["must-not-be-used"]);
    let replay = intake(&store, PROJECT, &command, &mut retry_ids).unwrap();
    assert!(!replay.result.committed);
    assert!(replay.result.stored_events.is_empty());
    assert_eq!(replay.result.sequence, intake_result.result.sequence);
    assert!(intake(&store, FOREIGN, &command, &mut retry_ids).is_err());
    assert_eq!(retry_ids.issued(), 0);
    assert_eq!(counts(&store), (1, 7, 1));
    assert_eq!(store.connection().total_changes(), before);
}

#[test]
fn exact_existing_receipt_does_not_bypass_a_divergent_project_projection() {
    let store = fixture(PROJECT, PROJECT);
    let command = command(PROMPT);
    let mut ids = IdAllocator::random();
    assert!(
        intake(&store, PROJECT, &command, &mut ids)
            .unwrap()
            .result
            .committed
    );
    store
        .connection()
        .execute(
            "UPDATE orchestration_v2_projection_threads
         SET payload_json=json_set(payload_json,'$.projectId',?1) WHERE thread_id=?2",
            params![FOREIGN, THREAD],
        )
        .unwrap();

    let before = store.connection().total_changes();
    let mut retry_ids = IdAllocator::seeded(["must-not-be-used"]);
    assert!(intake(&store, PROJECT, &command, &mut retry_ids).is_err());
    assert!(intake(&store, FOREIGN, &command, &mut retry_ids).is_err());
    assert_eq!(retry_ids.issued(), 0);
    assert_eq!(counts(&store), (1, 7, 1));
    assert_eq!(store.connection().total_changes(), before);
}

#[test]
fn writer_rechecks_project_and_rolls_back_provisional_receipt_and_events() {
    let store = fixture(PROJECT, PROJECT);
    // Inject a coherent project move after the early read, at the exact SQL
    // statement that starts the write. Both columns agree, so the ordinary
    // pristine check alone would accept it. This runs inside the attempted
    // transaction; its simulated move must roll back along with the receipt.
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER move_at_intake
               AFTER INSERT ON orchestration_command_receipts
               WHEN NEW.command_id = 'wire-client-command'
             BEGIN
                 UPDATE orchestration_v2_projection_threads
                 SET project_id='sibling-project',
                     payload_json=json_set(payload_json,'$.projectId','sibling-project')
                 WHERE thread_id='scoped-thread';
             END;",
        )
        .unwrap();
    let cmd = command(PROMPT);
    let mut ids = IdAllocator::seeded((0..7).map(|i| format!("scoped-event-{i}")));
    assert!(intake(&store, PROJECT, &cmd, &mut ids).is_err());
    assert_eq!(counts(&store), (0, 0, 0));
    let project: (String, String) = store
        .connection()
        .query_row(
            "SELECT project_id,json_extract(payload_json,'$.projectId')
             FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [THREAD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(project, (PROJECT.into(), PROJECT.into()));
    let projected_runs: u64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM orchestration_v2_projection_runs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(projected_runs, 0);
}
