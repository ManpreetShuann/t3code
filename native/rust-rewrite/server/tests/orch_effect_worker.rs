//! The outbox worker runs the cleanups a delete queues and purges the
//! deleted thread's content, leaving the original's tombstone.

use serde_json::json;
use t3_native_server::services::orch_engine::{
    command::ServerCommand, decider::RuntimePolicy, effect_worker, execute, sqlite_store,
};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";

#[tokio::test]
async fn a_deleted_thread_is_cleaned_up_and_purged() {
    let dir = tempfile::tempdir().unwrap();
    let store = sqlite_store::shared(dir.path()).unwrap();
    let run = |payload: serde_json::Value| {
        let store = store.clone();
        async move {
            let command = ServerCommand::decode_client(&payload).unwrap();
            execute(store.as_ref(), &command, &RuntimePolicy::default())
                .await
                .unwrap();
        }
    };
    run(json!({
        "type": "thread.create", "commandId": "cmd-create", "threadId": THREAD,
        "projectId": "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d", "title": "Secret plans",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "runtimeMode": "full-access", "interactionMode": "default",
        "branch": null, "worktreePath": null, "createdBy": "user", "creationSource": "web",
    }))
    .await;
    run(json!({"type": "thread.pin", "commandId": "cmd-pin", "threadId": THREAD})).await;
    run(json!({"type": "thread.delete", "commandId": "cmd-delete", "threadId": THREAD})).await;

    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 4);

    let db = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let sql = db.connection();
    let one = |query: &str| -> String { sql.query_row(query, [THREAD], |row| row.get(0)).unwrap() };
    assert_eq!(
        one("SELECT title FROM orchestration_v2_projection_threads WHERE thread_id = ?1"),
        "Deleted thread"
    );
    // Only the creation and the deletion stay in the log, without the real title.
    assert_eq!(
        one(
            "SELECT group_concat(event_type, ',') FROM (SELECT event_type FROM orchestration_events
             WHERE stream_id = ?1 ORDER BY sequence)"
        ),
        "thread.created,thread.deleted"
    );
    assert_eq!(
        one("SELECT group_concat(DISTINCT json_extract(payload_json, '$.title')) FROM orchestration_events
             WHERE stream_id = ?1"),
        "Deleted thread"
    );
    // Settled effects go with the content; the purge itself is recorded as done.
    assert_eq!(
        one("SELECT group_concat(effect_type || ':' || status, ',') FROM orchestration_v2_effect_outbox
             WHERE thread_id = ?1"),
        "thread-content.purge:succeeded"
    );
    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 0);
}
