//! The `delegated_task.*` commands end to end: decide against the parent
//! loaded from `statev2.sqlite`, commit, and read back through the original
//! read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self, DISPATCH_COMMAND, command::ServerCommand, decider::RuntimePolicy, errors::Rejection,
    event::DomainEvent, projection_sqlite, sqlite_store,
};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const PARENT: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const NOW: &str = "2026-12-01T10:00:00.000Z";
const RUN: &str = "run-1";
const ROOT: &str = "root-1";
const TASK: &str = "task-1";

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create() -> Value {
    json!({
        "type": "thread.create",
        "commandId": "create-parent",
        "threadId": PARENT,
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

async fn internal(ctx: &ServiceContext, payload: Value) -> Result<u64, Rejection> {
    let store = sqlite_store::shared(&ctx.state_dir).unwrap();
    let command = ServerCommand::decode_internal(&payload).unwrap();
    orch_engine::execute(store.as_ref(), &command, &RuntimePolicy::default())
        .await
        .map(|result| result.sequence)
}

async fn projection(ctx: &ServiceContext) -> Value {
    match services::route(
        ctx,
        "viewer",
        "orchestration.getThreadProjection",
        &json!({"threadId": PARENT}),
    )
    .await
    {
        Some(Dispatch::Success(value)) => value,
        Some(Dispatch::Failure(error)) => panic!("projection read failed: {error}"),
        _ => panic!("projection read went unanswered"),
    }
}

/// Folds a record straight into the projection: no command this server
/// carries out yet starts a turn or a local task.
fn fold(dir: &std::path::Path, kind: &str, payload: Value) {
    let store = sqlite_store::shared(dir).unwrap();
    let id = format!("event-{kind}-{}", payload["id"].as_str().unwrap());
    let event = DomainEvent::decode(&json!({
        "id": id, "threadId": PARENT, "occurredAt": NOW, "type": kind, "payload": payload,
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

/// A parent whose first run is still running, with one local task on it.
async fn parent_with_task(dir: &std::path::Path, ctx: &ServiceContext) {
    dispatch(ctx, &create()).await.unwrap();
    fold(
        dir,
        "run.created",
        json!({
            "id": RUN, "threadId": PARENT, "ordinal": 1, "status": "running",
            "providerInstanceId": "codex",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
            "providerThreadId": null, "userMessageId": "message-1", "rootNodeId": ROOT,
            "activeAttemptId": null, "queuePosition": null, "checkpointId": null,
            "contextHandoffId": null, "requestedAt": NOW, "startedAt": NOW, "completedAt": null,
        }),
    );
    fold(
        dir,
        "node.updated",
        json!({
            "id": ROOT, "threadId": PARENT, "runId": RUN, "parentNodeId": null,
            "rootNodeId": ROOT, "kind": "root_turn", "status": "running", "countsForRun": true,
            "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
            "runtimeRequestId": null, "checkpointScopeId": null, "startedAt": NOW,
            "completedAt": null,
        }),
    );
    fold(
        dir,
        "subagent.updated",
        json!({
            "id": TASK, "threadId": PARENT, "runId": RUN, "parentNodeId": ROOT,
            "origin": "app_owned", "createdBy": "agent", "driver": "codex",
            "providerInstanceId": "codex", "providerThreadId": null,
            "childThreadId": "child-1", "nativeTaskRef": null, "prompt": "Survey it",
            "title": null, "model": "gpt-5-codex", "completionWake": "always",
            "status": "running", "result": null, "startedAt": NOW, "completedAt": null,
            "updatedAt": NOW,
        }),
    );
}

fn subagent<'a>(projection: &'a Value, id: &str) -> &'a Value {
    projection["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == id)
        .unwrap_or_else(|| panic!("no task {id}"))
}

#[tokio::test]
async fn wake_policy_and_delivery_resolution_commit_on_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    parent_with_task(dir.path(), &ctx).await;

    let wake = json!({
        "type": "delegated_task.wake-policy", "commandId": "wake-1",
        "parentThreadId": PARENT, "taskId": TASK, "completionWake": "settled_only",
    });
    let first = dispatch(&ctx, &wake).await.unwrap();
    assert_eq!(dispatch(&ctx, &wake).await.unwrap(), first, "a replay");
    let parent = projection(&ctx).await;
    assert_eq!(subagent(&parent, TASK)["completionWake"], "settled_only");

    let mut same = wake.clone();
    same["commandId"] = json!("wake-2");
    let refused = dispatch(&ctx, &same).await.unwrap_err();
    assert_eq!(
        refused["detail"],
        format!("Delegated task {TASK} already wakes the parent with completionWake settled_only.")
    );

    // An unobserved wait on a running task records only its receipt.
    let unobserved = json!({
        "type": "delegated_task.completion-delivery.acknowledge", "commandId": "ack-0",
        "parentThreadId": PARENT, "taskId": TASK, "observedByRunId": null,
    });
    dispatch(&ctx, &unobserved).await.unwrap();

    let ack = json!({
        "type": "delegated_task.completion-delivery.acknowledge", "commandId": "ack-1",
        "parentThreadId": PARENT, "taskId": TASK, "observedByRunId": RUN,
    });
    dispatch(&ctx, &ack).await.unwrap();
    let parent = projection(&ctx).await;
    assert_eq!(
        subagent(&parent, TASK)["completionDelivery"],
        json!({"state": "acknowledged", "observedByRunId": RUN})
    );

    // Disposing an acknowledged result still disposes it.
    let dispose = json!({
        "type": "delegated_task.completion-delivery.dispose", "commandId": "dispose-1",
        "parentThreadId": PARENT, "taskId": TASK,
    });
    dispatch(&ctx, &dispose).await.unwrap();
    let parent = projection(&ctx).await;
    assert_eq!(
        subagent(&parent, TASK)["completionDelivery"]["state"],
        "disposed"
    );
}

#[tokio::test]
async fn a_local_request_is_unported_and_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    parent_with_task(dir.path(), &ctx).await;
    let request = json!({
        "type": "delegated_task.request", "commandId": "request-1", "parentThreadId": PARENT,
        "parentRunId": RUN, "parentNodeId": ROOT, "task": "Survey the repository",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "runtimeMode": "full-access", "interactionMode": "default",
        "createdBy": "agent", "creationSource": "mcp",
    });
    let first = dispatch(&ctx, &request).await.unwrap_err();
    assert_eq!(first["_tag"], "OrchestrationV2DispatchCommandError");
    // Not recorded, so a retry is decided again rather than replayed as refused.
    assert_eq!(dispatch(&ctx, &request).await.unwrap_err(), first);

    let mut elsewhere = request.clone();
    elsewhere["commandId"] = json!("request-2");
    elsewhere["parentNodeId"] = json!("node-elsewhere");
    let refused = dispatch(&ctx, &elsewhere).await.unwrap_err();
    assert_eq!(
        refused["detail"],
        format!("Parent node node-elsewhere is not part of active run {RUN}.")
    );
    assert_eq!(
        projection(&ctx).await["subagents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_remote_task_runs_completes_and_owes_a_stop() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    parent_with_task(dir.path(), &ctx).await;
    let request = json!({
        "type": "delegated_task.remote.request", "commandId": "remote/1",
        "parentThreadId": PARENT, "parentRunId": RUN, "parentNodeId": ROOT,
        "task": "Run the remote checks", "driver": "codex",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
        "remoteChild": {"environmentId": "env-1", "threadId": "remote-thread", "label": "Laptop"},
        "queued": true,
    });
    let sequence = internal(&ctx, request.clone()).await.unwrap();
    assert_eq!(internal(&ctx, request).await.unwrap(), sequence, "a replay");
    let task_id = "node:delegated-task:remote%2F1";
    let parent = projection(&ctx).await;
    let task = subagent(&parent, task_id);
    assert_eq!(task["status"], "pending");
    assert_eq!(task["remoteChild"]["label"], "Laptop");
    let item = parent["turnItems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["subagentId"] == task_id)
        .expect("the task's turn item");
    assert_eq!(item["id"], "turn-item:delegated-task:remote%2F1");
    assert_eq!(item["title"], "Run the remote checks");

    let command = |kind: &str, id: &str| json!({"type": kind, "commandId": id, "parentThreadId": PARENT, "taskId": task_id});
    internal(&ctx, command("delegated_task.remote.start", "start-1"))
        .await
        .unwrap();
    let refused = internal(&ctx, command("delegated_task.remote.start", "start-2"))
        .await
        .unwrap_err();
    assert_eq!(
        refused.user_facing_detail().unwrap(),
        format!("Delegated task {task_id} is not a pending remote task of thread {PARENT}.")
    );

    let mut complete = command("delegated_task.remote.complete", "complete-1");
    complete["status"] = json!("completed");
    complete["result"] = json!("All checks pass.");
    internal(&ctx, complete).await.unwrap();
    let parent = projection(&ctx).await;
    let task = subagent(&parent, task_id);
    assert_eq!(task["status"], "completed");
    assert_eq!(task["result"], "All checks pass.");
    // The parent run is still live and the task waits on it, so nothing is claimed.
    assert!(task.get("completionDelivery").is_none());

    internal(&ctx, command("delegated_task.remote.stop", "stop-1"))
        .await
        .unwrap();
    let parent = projection(&ctx).await;
    assert_eq!(
        subagent(&parent, task_id)["remoteChild"],
        json!({"environmentId": "env-1", "threadId": "remote-thread", "label": "Laptop",
               "stoppedThere": false, "stopCount": 1})
    );

    // A report for an earlier stop records nothing, which dispatch refuses.
    let mut stale = command("delegated_task.remote.complete", "complete-stale");
    stale["status"] = json!("cancelled");
    stale["result"] = json!("Stopped.");
    stale["stoppedThere"] = json!("stopped");
    let refused = internal(&ctx, stale).await.unwrap_err();
    assert_eq!(refused.tag(), "OrchestratorDispatchError");
}
