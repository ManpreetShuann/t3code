//! Run-control and queue commands end to end on the services lane: decode,
//! decide against the rows `load_state` reads, commit to `statev2.sqlite`.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{self, DISPATCH_COMMAND};
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::{Dispatch, Lane, ServiceContext};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create(command_id: &str) -> Value {
    json!({
        "type": "thread.create",
        "commandId": command_id,
        "threadId": THREAD,
        "projectId": PROJECT,
        "title": "Port the engine",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "createdBy": "user",
        "creationSource": "web",
    })
}

async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
    match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
        Some(Dispatch::Success(value)) => Ok(value),
        Some(Dispatch::Failure(error)) => Err(error),
        Some(Dispatch::Stream { .. }) => panic!("dispatchCommand does not stream"),
        None => panic!("dispatchCommand went unanswered"),
    }
}

fn command(kind: &str, id: &str) -> Value {
    json!({"type": kind, "commandId": id, "threadId": THREAD})
}

fn insert_run(store: &Store, run: &str, ordinal: u64, status: &str, payload: Value) {
    let mut row = json!({
        "id": run, "threadId": THREAD, "ordinal": ordinal, "status": status,
        "providerInstanceId": "codex", "providerThreadId": "provider-thread-1",
        "rootNodeId": format!("root:{run}"), "userMessageId": format!("message:{run}"),
        "activeAttemptId": null, "startedAt": null, "completedAt": null,
    });
    row.as_object_mut()
        .unwrap()
        .extend(payload.as_object().unwrap().clone());
    store
        .connection()
        .execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id, thread_id, ordinal, provider, status, requested_at, completed_at, payload_json)
             VALUES (?1, ?2, ?3, 'codex', ?4, '2026-06-01T09:00:00.000Z', ?5, ?6)",
            rusqlite::params![
                run,
                THREAD,
                ordinal,
                status,
                row["completedAt"].as_str(),
                row.to_string()
            ],
        )
        .unwrap();
}

fn interrupt_requests(store: &Store) -> Vec<(String, String)> {
    let mut statement = store
        .connection()
        .prepare(
            "SELECT run_id, json_extract(payload_json, '$.message')
             FROM orchestration_v2_projection_turn_items
             WHERE thread_id = ?1 AND type = 'run_interrupt_request' ORDER BY ordinal",
        )
        .unwrap();
    statement
        .query_map([THREAD], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[tokio::test]
async fn stop_marks_the_settled_run_and_a_pending_restart_continuation() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();

    let store = Store::open(dir.path()).unwrap();
    insert_run(
        &store,
        "run-1",
        1,
        "cancelled",
        json!({"startedAt": "2026-06-01T09:00:00.000Z", "completedAt": "2026-06-01T09:30:00.000Z"}),
    );
    insert_run(
        &store,
        "run-2",
        2,
        "completed",
        json!({"startedAt": "2026-06-01T09:40:00.000Z", "completedAt": "2026-06-01T10:00:00.000Z"}),
    );
    // A crash restart of run-1 still waits in the outbox, so Stop must reach it too.
    store
        .connection()
        .execute(
            "INSERT INTO orchestration_v2_effect_outbox
             (effect_id, command_id, thread_id, effect_type, payload_json, status,
              available_at, created_at, updated_at)
             VALUES ('effect:restart-continuation:run-1', 'cmd-restart', ?1,
                     'provider-runtime.continue', ?2, 'pending',
                     '2026-06-01T10:00:00.000Z', '2026-06-01T10:00:00.000Z',
                     '2026-06-01T10:00:00.000Z')",
            rusqlite::params![
                THREAD,
                json!({"type": "provider-runtime.continue", "sourceRunId": "run-1"}).to_string()
            ],
        )
        .unwrap();

    let mut stop = command("thread.stop", "cmd-stop");
    stop["reason"] = json!("Enough for today");
    let first = dispatch(&ctx, &stop).await.unwrap();
    // Stored positions sit inside each run's ordinal range, so run-1's item sorts first.
    assert_eq!(
        interrupt_requests(&store),
        [
            ("run-1".to_owned(), "Enough for today".to_owned()),
            ("run-2".to_owned(), "Enough for today".to_owned()),
        ]
    );
    // A retried Stop answers from its receipt, and a second Stop finds both reached.
    assert_eq!(dispatch(&ctx, &stop).await.unwrap(), first);
    dispatch(&ctx, &command("thread.stop", "cmd-stop-again"))
        .await
        .unwrap();
    assert_eq!(interrupt_requests(&store).len(), 2);
}

#[tokio::test]
async fn resume_rewrites_an_empty_queue_and_refuses_the_drain_unrecorded() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let resumed = dispatch(&ctx, &command("queue.resume", "cmd-resume"))
        .await
        .unwrap();
    assert!(resumed["sequence"].as_u64().unwrap() > 0);

    let store = Store::open(dir.path()).unwrap();
    insert_run(&store, "run-1", 1, "queued", json!({"queueHeld": true}));
    let refused = dispatch(&ctx, &command("queue.resume", "cmd-drain"))
        .await
        .unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not available")
    );
    let receipts: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_command_receipts WHERE command_id = 'cmd-drain'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(receipts, 0, "an unported refusal leaves no receipt");

    let missing = dispatch(
        &ctx,
        &json!({"type": "run.interrupt", "commandId": "cmd-interrupt",
                "threadId": THREAD, "runId": "missing"}),
    )
    .await
    .unwrap_err();
    assert_eq!(missing["_tag"], "OrchestrationV2DispatchCommandError");
}
