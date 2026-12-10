//! `thread.fork`, `thread.merge_back` and `checkpoint.rollback.fail` end to
//! end: decide against the source thread loaded from `statev2.sqlite`, commit
//! across both threads, and read back through the original read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self, DISPATCH_COMMAND, command::ServerCommand, decider::RuntimePolicy, event::DomainEvent,
    projection_sqlite, sqlite_store,
};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const PARENT: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const CHILD: &str = "0c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e4f";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const NOW: &str = "2026-12-01T10:00:00.000Z";

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create(thread: &str) -> Value {
    json!({
        "type": "thread.create",
        "commandId": format!("create-{thread}"),
        "threadId": thread,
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

fn fork(command_id: &str, source_point: Value, side_chat: bool) -> Value {
    let mut command = json!({
        "type": "thread.fork",
        "commandId": command_id,
        "sourceThreadId": PARENT,
        "targetThreadId": CHILD,
        "sourcePoint": source_point,
        "createdBy": "user",
        "creationSource": "web",
        "createdAt": NOW,
    });
    if side_chat {
        command["sideChat"] = json!(true);
    }
    command
}

async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
    match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
        Some(Dispatch::Success(value)) => Ok(value),
        Some(Dispatch::Failure(error)) => Err(error),
        Some(Dispatch::Stream { .. }) => panic!("dispatchCommand does not stream"),
        None => panic!("dispatchCommand went unanswered"),
    }
}

async fn projection(ctx: &ServiceContext, thread: &str) -> Value {
    match services::route(
        ctx,
        "viewer",
        "orchestration.getThreadProjection",
        &json!({"threadId": thread}),
    )
    .await
    {
        Some(Dispatch::Success(value)) => value,
        Some(Dispatch::Failure(error)) => panic!("projection read failed: {error}"),
        _ => panic!("projection read went unanswered"),
    }
}

/// A completed run on `thread`, folded straight into the projection: no
/// command this server carries out yet finishes a turn.
fn complete_run(dir: &std::path::Path, thread: &str, run: &str) {
    let store = sqlite_store::shared(dir).unwrap();
    let event = DomainEvent::decode(&json!({
        "id": format!("event-{run}"),
        "threadId": thread,
        "occurredAt": NOW,
        "type": "run.created",
        "payload": {
            "id": run, "threadId": thread, "ordinal": 1, "status": "completed",
            "providerInstanceId": "codex", "providerThreadId": null,
            "activeAttemptId": null, "checkpointId": null,
            "requestedAt": NOW, "startedAt": NOW, "completedAt": NOW,
        },
    }))
    .unwrap();
    store
        .read(|sql| {
            let tx = rusqlite::Transaction::new_unchecked(
                sql,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            projection_sqlite::apply(&tx, &event)?;
            tx.commit()?;
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn a_side_chat_fork_commits_the_new_thread_and_its_transfer() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create(PARENT)).await.unwrap();

    let command = fork("cmd-fork", json!({"type": "latest_stable"}), true);
    let first = dispatch(&ctx, &command).await.unwrap();
    assert_eq!(dispatch(&ctx, &command).await.unwrap(), first, "a replay");

    let child = projection(&ctx, CHILD).await;
    assert_eq!(child["thread"]["title"], "Port the engine fork");
    assert_eq!(child["thread"]["lineage"]["sideChat"], true);
    assert_eq!(child["thread"]["lineage"]["parentThreadId"], PARENT);
    assert_eq!(child["thread"]["forkedFrom"], Value::Null);
    assert_eq!(child["thread"]["createdAt"], NOW);
    let transfers = child["contextTransfers"].as_array().unwrap();
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0]["type"], "fork");
    assert_eq!(transfers[0]["status"], "pending");
    assert_eq!(transfers[0]["sourcePoint"], json!({"threadId": PARENT}));

    // A second fork onto the same thread id is refused, and stays refused.
    let again = fork("cmd-fork-again", json!({"type": "latest_stable"}), true);
    let refused = dispatch(&ctx, &again).await.unwrap_err();
    assert_eq!(
        refused["message"],
        format!("Thread {CHILD} already exists. Use a new thread id.")
    );
    let replayed = dispatch(&ctx, &again).await.unwrap_err();
    assert!(
        replayed["message"]
            .as_str()
            .unwrap()
            .contains("previously rejected")
    );
}

#[tokio::test]
async fn a_grouped_fork_writes_the_group_onto_its_source_too() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create(PARENT)).await.unwrap();
    complete_run(dir.path(), PARENT, "run-parent");

    let store = sqlite_store::shared(dir.path()).unwrap();
    let command = ServerCommand::decode_client(&fork(
        "cmd-grouped",
        json!({"type": "run", "runId": "run-parent"}),
        false,
    ))
    .unwrap();
    let policy = RuntimePolicy {
        thread_groups_enabled: true,
        ..RuntimePolicy::default()
    };
    let result = orch_engine::execute(store.as_ref(), &command, &policy)
        .await
        .unwrap();
    let kinds: Vec<_> = result
        .stored_events
        .iter()
        .map(|stored| {
            (
                stored.event.kind.as_str(),
                stored.event.thread_id().as_str(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("thread.created", CHILD),
            ("thread.tags-updated", PARENT),
            ("context-transfer.created", CHILD),
        ]
    );

    let parent = projection(&ctx, PARENT).await;
    let child = projection(&ctx, CHILD).await;
    assert_eq!(parent["thread"]["group"]["name"], "Port the engine");
    assert_eq!(child["thread"]["group"], parent["thread"]["group"]);
    assert_eq!(
        child["thread"]["forkedFrom"],
        json!({"type": "run", "threadId": PARENT, "runId": "run-parent"})
    );
    assert_eq!(
        child["contextTransfers"][0]["error"],
        "Source provider thread does not expose a strong native thread ref."
    );
}

#[tokio::test]
async fn a_merge_back_hands_the_fork_context_to_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    dispatch(&ctx, &create(PARENT)).await.unwrap();
    dispatch(
        &ctx,
        &fork("cmd-fork", json!({"type": "latest_stable"}), true),
    )
    .await
    .unwrap();
    complete_run(dir.path(), CHILD, "run-child");

    let merge = |command_id: &str| {
        json!({
            "type": "thread.merge_back",
            "commandId": command_id,
            "sourceThreadId": CHILD,
            "targetThreadId": PARENT,
            "sourcePoint": {"type": "run", "runId": "run-child"},
            "createdBy": "user",
            "creationSource": "web",
        })
    };
    dispatch(&ctx, &merge("cmd-merge-1")).await.unwrap();
    dispatch(&ctx, &merge("cmd-merge-2")).await.unwrap();

    let parent = projection(&ctx, PARENT).await;
    let merges: Vec<&Value> = parent["contextTransfers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|transfer| transfer["type"] == "merge_back")
        .collect();
    assert_eq!(merges.len(), 2);
    let statuses: Vec<&Value> = merges.iter().map(|transfer| &transfer["status"]).collect();
    assert_eq!(statuses, [&json!("superseded"), &json!("pending")]);
    assert_eq!(merges[1]["basePoint"], json!({"threadId": PARENT}));
    assert_eq!(merges[1]["targetProviderInstanceId"], "codex");

    // The parent is no fork of its side chat.
    let mut backwards = merge("cmd-backwards");
    backwards["sourceThreadId"] = json!(PARENT);
    backwards["targetThreadId"] = json!(CHILD);
    let refused = dispatch(&ctx, &backwards).await.unwrap_err();
    assert_eq!(
        refused["message"],
        format!("Thread {PARENT} is not a fork of {CHILD}.")
    );
}

#[tokio::test]
async fn a_stale_rollback_failure_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    dispatch(&context(dir.path()), &create(PARENT))
        .await
        .unwrap();
    let store = sqlite_store::shared(dir.path()).unwrap();
    let command = ServerCommand::decode_internal(&json!({
        "type": "checkpoint.rollback.fail",
        "commandId": "cmd-fail",
        "threadId": PARENT,
        "requestId": "cmd-rollback",
        "message": "No.",
    }))
    .unwrap();
    let refused = orch_engine::execute(store.as_ref(), &command, &RuntimePolicy::default())
        .await
        .unwrap_err();
    assert_eq!(
        refused.user_facing_detail().unwrap(),
        "Rollback cmd-rollback is no longer the thread's current rollback."
    );
}
