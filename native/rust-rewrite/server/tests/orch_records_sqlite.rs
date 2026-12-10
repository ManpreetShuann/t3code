//! The card records, `thread.created.record` and `thread.handoff.update` end
//! to end: decide against threads loaded from `statev2.sqlite`, commit, and
//! read back through the original read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self, DISPATCH_COMMAND, command::ServerCommand, decider::RuntimePolicy, errors::Rejection,
    event::DomainEvent, projection_sqlite, sqlite_store,
};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const TARGET: &str = "0c6d3e7a-1f2b-4c5d-8e9f-0a1b2c3d4e5f";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const NOW: &str = "2026-12-01T10:00:00.000Z";
const RUN: &str = "run-1";
const ROOT: &str = "root-1";

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create(thread_id: &str, project_id: &str, title: &str) -> Value {
    json!({
        "type": "thread.create",
        "commandId": format!("create-{thread_id}"),
        "threadId": thread_id,
        "projectId": project_id,
        "title": title,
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

async fn projection(ctx: &ServiceContext, thread_id: &str) -> Value {
    match services::route(
        ctx,
        "viewer",
        "orchestration.getThreadProjection",
        &json!({"threadId": thread_id}),
    )
    .await
    {
        Some(Dispatch::Success(value)) => value,
        Some(Dispatch::Failure(error)) => panic!("projection read failed: {error}"),
        _ => panic!("projection read went unanswered"),
    }
}

fn turn_item<'a>(projection: &'a Value, id: &str) -> &'a Value {
    projection["turnItems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("no turn item {id}"))
}

/// Folds a record straight into the projection: no command this server
/// carries out yet starts a turn.
fn fold(dir: &std::path::Path, kind: &str, payload: Value) {
    let store = sqlite_store::shared(dir).unwrap();
    let id = format!("event-{kind}-{}", payload["id"].as_str().unwrap());
    let event = DomainEvent::decode(&json!({
        "id": id, "threadId": THREAD, "occurredAt": NOW, "type": kind, "payload": payload,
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

/// A thread whose first run is still running.
async fn running(dir: &std::path::Path, ctx: &ServiceContext) {
    dispatch(ctx, &create(THREAD, PROJECT, "Port the engine"))
        .await
        .unwrap();
    fold(
        dir,
        "run.created",
        json!({
            "id": RUN, "threadId": THREAD, "ordinal": 1, "status": "running",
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
            "id": ROOT, "threadId": THREAD, "runId": RUN, "parentNodeId": null,
            "rootNodeId": ROOT, "kind": "root_turn", "status": "running", "countsForRun": true,
            "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
            "runtimeRequestId": null, "checkpointScopeId": null, "startedAt": NOW,
            "completedAt": null,
        }),
    );
}

fn card(kind: &str, command_id: &str, turn_item_id: &str, extra: Value) -> Value {
    let mut command = json!({
        "type": kind, "commandId": command_id, "threadId": THREAD, "runId": RUN,
        "nodeId": ROOT, "turnItemId": turn_item_id,
    });
    command
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    command
}

#[tokio::test]
async fn a_secret_card_is_asked_answered_and_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    running(dir.path(), &ctx).await;
    let fields = json!({"label": "API key", "reason": "To call the service"});
    let ask = card("secret_request.record", "ask-1", "secret-1", {
        let mut ask = fields.clone();
        ask["secretStatus"] = json!("pending");
        ask
    });
    let sequence = internal(&ctx, ask.clone()).await.unwrap();
    assert_eq!(internal(&ctx, ask).await.unwrap(), sequence, "a replay");
    let thread = projection(&ctx, THREAD).await;
    let asked = turn_item(&thread, "secret-1");
    assert_eq!(asked["status"], "waiting");
    assert_eq!(asked["title"], "API key");

    let mut saved = fields.clone();
    saved["secretStatus"] = json!("saved");
    internal(
        &ctx,
        card("secret_request.record", "save-1", "secret-1", saved),
    )
    .await
    .unwrap();
    let thread = projection(&ctx, THREAD).await;
    let answered = turn_item(&thread, "secret-1");
    assert_eq!(answered["status"], "completed");
    assert_eq!(answered["secretStatus"], "saved");
    assert_eq!(answered["startedAt"], asked["startedAt"]);

    // A feedback ask repeated while pending records nothing, which dispatch refuses.
    let preview = json!({"kind": "bug", "subject": "s", "expected": "e", "actual": "a",
                         "workaround": "w", "trace": null});
    let feedback = |id: &str| {
        card(
            "feedback_request.record",
            id,
            "feedback-1",
            json!({"preview": preview, "feedbackStatus": "pending"}),
        )
    };
    internal(&ctx, feedback("feedback-1")).await.unwrap();
    let refused = internal(&ctx, feedback("feedback-2")).await.unwrap_err();
    assert_eq!(refused.tag(), "OrchestratorDispatchError");
}

#[tokio::test]
async fn a_created_thread_is_recorded_on_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    running(dir.path(), &ctx).await;
    dispatch(&ctx, &create(TARGET, PROJECT, "Side work"))
        .await
        .unwrap();
    let record = json!({
        "type": "thread.created.record", "commandId": "created/1", "parentThreadId": THREAD,
        "parentRunId": RUN, "parentNodeId": ROOT, "targetThreadId": TARGET,
        "targetRunId": null,
    });
    dispatch(&ctx, &record).await.unwrap();
    let thread = projection(&ctx, THREAD).await;
    let item = turn_item(&thread, "turn-item:created-thread:created%2F1");
    assert_eq!(item["type"], "thread_created");
    assert_eq!(item["title"], "Side work");
    assert_eq!(item["targetThreadId"], TARGET);
    assert_eq!(item["targetModel"], "gpt-5-codex");

    let elsewhere = "2a3b4c5d-6e7f-4a8b-9c0d-1e2f3a4b5c6d";
    let other_project = "9f8e7d6c-5b4a-4c3d-8e2f-1a0b9c8d7e6f";
    dispatch(&ctx, &create(elsewhere, other_project, "Elsewhere"))
        .await
        .unwrap();
    let mut foreign = record.clone();
    foreign["commandId"] = json!("created-2");
    foreign["targetThreadId"] = json!(elsewhere);
    let refused = dispatch(&ctx, &foreign).await.unwrap_err();
    assert_eq!(
        refused["detail"],
        format!("Target thread {elsewhere} belongs to another project.")
    );
}

#[tokio::test]
async fn accepting_a_move_request_starts_the_move_and_answers_the_card() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    running(dir.path(), &ctx).await;
    internal(
        &ctx,
        card(
            "handoff_request.record",
            "move-ask",
            "move-1",
            json!({"environmentId": "env-1", "handoffStatus": "pending"}),
        ),
    )
    .await
    .unwrap();
    let handoff = json!({"state": "pending", "handoffId": "handoff-1",
                         "environmentId": "env-2", "label": "Laptop"});
    let update = json!({
        "type": "thread.handoff.update", "commandId": "move-start", "threadId": THREAD,
        "expected": null, "handoff": handoff, "acceptRequestId": "move-1",
    });
    internal(&ctx, update).await.unwrap();
    let thread = projection(&ctx, THREAD).await;
    assert_eq!(thread["thread"]["handoff"], handoff);
    let answered = turn_item(&thread, "move-1");
    assert_eq!(answered["handoffStatus"], "accepted");
    assert_eq!(answered["acceptedEnvironmentId"], "env-2");
    assert_eq!(answered["acceptedLabel"], "Laptop");

    // Clearing the move while the turn still runs leaves the queue alone.
    let clear = json!({
        "type": "thread.handoff.update", "commandId": "move-clear", "threadId": THREAD,
        "expected": "pending", "handoff": null,
    });
    internal(&ctx, clear).await.unwrap();
    let thread = projection(&ctx, THREAD).await;
    assert!(thread["thread"].get("handoff").is_none());
    let refused = internal(
        &ctx,
        json!({"type": "thread.handoff.update", "commandId": "move-clear-2",
               "threadId": THREAD, "expected": "pending", "handoff": null}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused.user_facing_detail().unwrap(),
        "This thread is not being moved."
    );
}

#[tokio::test]
async fn a_link_answer_that_wakes_the_agent_is_unported_and_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    running(dir.path(), &ctx).await;
    let fields = json!({"reason": "To run the tests there"});
    let mut ask = fields.clone();
    ask["linkStatus"] = json!("pending");
    internal(&ctx, card("link_request.record", "link-ask", "link-1", ask))
        .await
        .unwrap();
    let mut answer = fields.clone();
    answer["linkStatus"] = json!("declined");
    answer["wake"] = json!({
        "messageId": "message-wake", "text": "The user declined.",
        "notification": {"source": {"kind": "system"}, "outcome": "cancelled",
                         "summary": "Declined"},
    });
    let answer = card("link_request.record", "link-answer", "link-1", answer);
    let first = internal(&ctx, answer.clone()).await.unwrap_err();
    assert!(matches!(first, Rejection::Unsupported { .. }), "{first:?}");
    // Not recorded, so a retry is decided again rather than replayed as refused.
    assert!(matches!(
        internal(&ctx, answer).await.unwrap_err(),
        Rejection::Unsupported { .. }
    ));
    let thread = projection(&ctx, THREAD).await;
    assert_eq!(turn_item(&thread, "link-1")["linkStatus"], "pending");
}
