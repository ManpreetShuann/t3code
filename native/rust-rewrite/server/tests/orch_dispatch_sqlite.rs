//! `orchestration.dispatchCommand` end to end on the services lane: decode,
//! decide, commit to `statev2.sqlite`, and read back through the original
//! read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{self, DISPATCH_COMMAND};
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
        "title": "Port the engine",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "createdBy": "user",
        "creationSource": "web",
        "group": "ignored-while-groups-are-off",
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
async fn a_created_thread_is_committed_replayed_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());

    let first = dispatch(&ctx, &create("cmd-create")).await.unwrap();
    let sequence = first["sequence"].as_u64().unwrap();
    assert!(sequence > 0);

    // A retried command id answers the same sequence and appends nothing.
    assert_eq!(dispatch(&ctx, &create("cmd-create")).await.unwrap(), first);

    // A second create for the same thread is refused, and stays refused.
    let duplicate = dispatch(&ctx, &create("cmd-again")).await.unwrap_err();
    assert_eq!(duplicate["_tag"], "OrchestrationV2DispatchCommandError");
    assert!(
        duplicate["message"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    let again = dispatch(&ctx, &create("cmd-again")).await.unwrap_err();
    assert!(again["message"].as_str().unwrap().contains("previously rejected"));

    let read = projection(&ctx).await;
    let thread = &read["thread"];
    assert_eq!(thread["id"], THREAD);
    assert_eq!(thread["projectId"], PROJECT);
    assert_eq!(thread["title"], "Port the engine");
    assert_eq!(thread["providerInstanceId"], "codex");
    assert_eq!(thread["lineage"]["rootThreadId"], THREAD);
    assert!(thread.get("group").is_none(), "groups are off by default");

    // A follow-up command decides against the committed aggregate.
    let pinned = dispatch(
        &ctx,
        &json!({"type": "thread.pin", "commandId": "cmd-pin", "threadId": THREAD}),
    )
    .await
    .unwrap();
    assert!(pinned["sequence"].as_u64().unwrap() > sequence);
    assert!(!projection(&ctx).await["thread"]["pinnedAt"].is_null());
}

#[tokio::test]
async fn the_committed_thread_survives_a_fresh_connection() {
    let dir = tempfile::tempdir().unwrap();
    dispatch(&context(dir.path()), &create("cmd-create"))
        .await
        .unwrap();
    let store = t3_native_server::services::orchestration::db::Store::open(dir.path()).unwrap();
    let (title, events): (String, i64) = store
        .connection()
        .query_row(
            "SELECT t.title, (SELECT COUNT(*) FROM orchestration_events
                              WHERE stream_id = t.thread_id AND aggregate_kind = 'thread')
             FROM orchestration_v2_projection_threads AS t WHERE t.thread_id = ?1",
            [THREAD],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "Port the engine");
    assert_eq!(events, 1);
}

#[tokio::test]
async fn an_unported_command_is_refused_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let mut with_message = create("cmd-first-send");
    with_message["initialMessage"] = json!({
        "messageId": "message-1", "text": "hello", "attachments": [],
    });
    let refused = dispatch(&ctx, &with_message).await.unwrap_err();
    assert_eq!(refused["commandType"], "thread.create");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not available")
    );
    // Nothing was recorded, so the client can retry once the slice lands.
    dispatch(&ctx, &create("cmd-first-send")).await.unwrap();
}

#[tokio::test]
async fn dispatch_requires_the_operate_scope() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Lane {
        state_dir: dir.path().to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:read"]);
    let error = dispatch(&ctx, &create("cmd")).await.unwrap_err();
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
}
