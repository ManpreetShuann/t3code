//! Guest share commands end to end: decided by the engine, committed to
//! `statev2.sqlite`, and read back through the original read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self, DISPATCH_COMMAND, command::ServerCommand, commit::DispatchResult, decider::RuntimePolicy,
    errors::Rejection, execute, sqlite_store,
};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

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
        "title": "Share the engine",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "createdBy": "user",
        "creationSource": "web",
    })
}

/// A command as the server's own guest service issues it.
async fn internal(
    state_dir: &std::path::Path,
    payload: Value,
) -> Result<DispatchResult, Rejection> {
    let store = sqlite_store::shared(state_dir).unwrap();
    let command = ServerCommand::decode_internal(&payload).unwrap();
    execute(store.as_ref(), &command, &RuntimePolicy::default()).await
}

/// A command as a client sends it over `orchestration.dispatchCommand`.
async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
    match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
        Some(Dispatch::Success(value)) => Ok(value),
        Some(Dispatch::Failure(error)) => Err(error),
        Some(Dispatch::Stream { .. }) => panic!("dispatchCommand does not stream"),
        None => panic!("dispatchCommand went unanswered"),
    }
}

async fn projection(ctx: &ServiceContext) -> Value {
    match services::route(
        ctx,
        "viewer",
        "orchestration.getThreadProjection",
        &json!({"threadId": THREAD}),
    )
    .await
    {
        Some(Dispatch::Success(value)) => value,
        Some(Dispatch::Failure(error)) => panic!("projection read failed: {error}"),
        _ => panic!("projection read went unanswered"),
    }
}

#[tokio::test]
async fn a_guest_share_is_opened_used_and_closed() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();

    // The server issues these; a client cannot.
    let open = json!({
        "type": "thread.guest-share.open", "commandId": "cmd-open", "threadId": THREAD,
        "shareId": "share-1", "host": "env.t3.test", "expiresAt": "2999-01-01T00:00:00.000Z",
    });
    let refused = dispatch(&ctx, &open).await.unwrap_err();
    assert_eq!(refused["_tag"], "OrchestrationV2CommandInvalidPayload");
    internal(dir.path(), open).await.unwrap();
    let redeem = json!({
        "type": "thread.guest-share.redeem", "commandId": "cmd-redeem", "threadId": THREAD,
        "shareId": "share-1", "guestName": "Sam",
    });
    internal(dir.path(), redeem).await.unwrap();
    internal(
        dir.path(),
        json!({
            "type": "thread.guest-message.submit", "commandId": "cmd-submit",
            "threadId": THREAD, "shareId": "share-1", "guestMessageId": "guest-1",
            "text": "Can you look at the cache?",
            "attachments": [{"type": "image", "id": "attachment-1", "name": "shot.png",
                             "mimeType": "image/png", "sizeBytes": 1200}],
        }),
    )
    .await
    .unwrap();

    let share = projection(&ctx).await["thread"]["guestShare"].clone();
    assert_eq!(share["id"], "share-1");
    assert_eq!(share["host"], "env.t3.test");
    assert_eq!(share["guestName"], "Sam");
    assert_eq!(share["messages"][0]["status"], "pending");
    assert_eq!(share["messages"][0]["attachments"][0]["id"], "attachment-1");

    // A second guest is refused, and the refusal is recorded.
    let second = json!({
        "type": "thread.guest-share.redeem", "commandId": "cmd-redeem-2", "threadId": THREAD,
        "shareId": "share-1", "guestName": "Alex",
    });
    let used = internal(dir.path(), second.clone()).await.unwrap_err();
    assert_eq!(
        used.user_facing_detail().as_deref(),
        Some("This guest link was already used.")
    );
    let replayed = internal(dir.path(), second).await.unwrap_err();
    assert_eq!(replayed.tag(), "OrchestratorCommandPreviouslyRejectedError");

    // Closing drops the share and queues the cleanup of its waiting files.
    let close =
        json!({"type": "thread.guest-share.close", "commandId": "cmd-close", "threadId": THREAD});
    dispatch(&ctx, &close).await.unwrap();
    assert!(projection(&ctx).await["thread"]["guestShare"].is_null());
    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let (effect_type, status, payload): (String, String, String) = store
        .connection()
        .query_row(
            "SELECT effect_type, status, payload_json FROM orchestration_v2_effect_outbox
             WHERE effect_id = 'effect:cmd-close:guest-attachment.cleanup'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(effect_type, "attachment.cleanup");
    // The worker the dispatch woke may already be running it.
    assert!(
        ["pending", "running", "succeeded"].contains(&status.as_str()),
        "{status}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap()["attachmentIds"],
        json!(["attachment-1"])
    );

    // Closing again is not an error; dismissing with no link is.
    let again =
        json!({"type": "thread.guest-share.close", "commandId": "cmd-close-2", "threadId": THREAD});
    dispatch(&ctx, &again).await.unwrap();
    let dismiss = json!({
        "type": "thread.guest-message.dismiss", "commandId": "cmd-dismiss",
        "threadId": THREAD, "guestMessageId": "guest-1",
    });
    let no_link = dispatch(&ctx, &dismiss).await.unwrap_err();
    assert_eq!(no_link["_tag"], "OrchestrationV2DispatchCommandError");
    assert_eq!(no_link["message"], "This thread has no guest link.");
    let events: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_events
             WHERE stream_id = ?1 AND event_type = 'thread.guest-share-updated'",
            [THREAD],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(events, 4, "open, redeem, submit and close");
}

#[tokio::test]
async fn a_dismissed_guest_message_releases_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create("cmd-create")).await.unwrap();
    for payload in [
        json!({
            "type": "thread.guest-share.open", "commandId": "cmd-open", "threadId": THREAD,
            "shareId": "share-1", "host": "env.t3.test", "expiresAt": "2999-01-01T00:00:00.000Z",
        }),
        json!({
            "type": "thread.guest-share.redeem", "commandId": "cmd-redeem", "threadId": THREAD,
            "shareId": "share-1", "guestName": "Sam",
        }),
        json!({
            "type": "thread.guest-message.submit", "commandId": "cmd-submit",
            "threadId": THREAD, "shareId": "share-1", "guestMessageId": "guest-1", "text": "",
            "attachments": [{"type": "file", "id": "attachment-1", "name": "notes.txt",
                             "mimeType": "text/plain", "sizeBytes": 40}],
        }),
    ] {
        internal(dir.path(), payload).await.unwrap();
    }
    let dismiss = json!({
        "type": "thread.guest-message.dismiss", "commandId": "cmd-dismiss",
        "threadId": THREAD, "guestMessageId": "guest-1",
    });
    dispatch(&ctx, &dismiss).await.unwrap();
    let share = projection(&ctx).await["thread"]["guestShare"].clone();
    assert_eq!(share["messages"][0]["status"], "dismissed");
    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let effects: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_effect_outbox
             WHERE effect_id = 'effect:cmd-dismiss:guest-attachment.cleanup'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(effects, 1);

    let twice = json!({
        "type": "thread.guest-message.dismiss", "commandId": "cmd-dismiss-2",
        "threadId": THREAD, "guestMessageId": "guest-1",
    });
    let refused = dispatch(&ctx, &twice).await.unwrap_err();
    assert_eq!(refused["message"], "Guest message guest-1 is not pending.");
}
