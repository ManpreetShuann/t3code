//! Outbox effects the worker runs with no provider runtime: attachment
//! cleanup, delegated task stops and the runtimeless session effects, each
//! queued by a real commit (or inserted, where the original's tests do) and
//! settled by `effect_worker::drain`.

use std::path::Path;

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    commit::DispatchResult,
    decider::RuntimePolicy,
    effect::{EffectRequest, PendingEffect},
    effect_worker,
    errors::Rejection,
    event::DomainEvent,
    execute,
    ids::{CommandId, EffectId, ThreadId},
    outbox::Outbox,
    outbox_sqlite::SqliteOutbox,
    projection_sqlite, sqlite_store,
};
use t3_native_server::services::server_misc::attachments;
use t3_native_server::services::{self, Dispatch, Lane};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const CHILD: &str = "0d6c1f2e-3a4b-4c5d-8e6f-7a8b9c0d1e2f";
const IDLE_CHILD: &str = "9a8b7c6d-5e4f-4a3b-9c2d-1e0f2a3b4c5d";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const NOW: &str = "2026-12-01T10:00:00.000Z";

async fn internal(dir: &Path, payload: Value) -> Result<DispatchResult, Rejection> {
    let store = sqlite_store::shared(dir).unwrap();
    let command = ServerCommand::decode_internal(&payload).unwrap();
    execute(store.as_ref(), &command, &RuntimePolicy::default()).await
}

async fn create(dir: &Path, thread: &str) {
    internal(
        dir,
        json!({
            "type": "thread.create", "commandId": format!("create-{thread}"), "threadId": thread,
            "projectId": PROJECT, "title": "Port the engine",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
            "branch": null, "worktreePath": null, "createdBy": "user", "creationSource": "web",
        }),
    )
    .await
    .unwrap();
}

/// Folds a record straight into the projection, for state no ported command
/// builds yet.
fn fold(dir: &Path, thread: &str, kind: &str, payload: Value) {
    let store = sqlite_store::shared(dir).unwrap();
    let id = format!("event-{kind}-{}", payload["id"].as_str().unwrap());
    let event = DomainEvent::decode(&json!({
        "id": id, "threadId": thread, "occurredAt": NOW, "type": kind, "payload": payload,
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

fn query<T: rusqlite::types::FromSql>(dir: &Path, sql: &str, param: &str) -> Option<T> {
    let store = t3_native_server::services::orchestration::db::Store::open(dir).unwrap();
    store
        .connection()
        .query_row(sql, [param], |row| row.get(0))
        .ok()
}

/// `status:attempt_count` of one outbox row.
fn effect(dir: &Path, id: &str) -> String {
    query(
        dir,
        "SELECT status || ':' || attempt_count FROM orchestration_v2_effect_outbox
         WHERE effect_id = ?1",
        id,
    )
    .unwrap_or_else(|| panic!("no outbox row {id}"))
}

fn receipt(dir: &Path, command_id: &str) -> Option<String> {
    query(
        dir,
        "SELECT status FROM orchestration_command_receipts WHERE command_id = ?1",
        command_id,
    )
}

async fn projection(dir: &Path, thread: &str) -> Value {
    let ctx = Lane {
        state_dir: dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:read"]);
    match services::route(
        &ctx,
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

/// An id the attachment store would mint for this thread.
fn attachment_id(n: u8) -> String {
    let segment = attachments::to_safe_thread_segment(THREAD).unwrap();
    format!("{segment}-{n}{n}{n}{n}{n}{n}{n}{n}-1111-4111-8111-111111111111")
}

fn stored(dir: &Path, name: &str) -> std::path::PathBuf {
    let path = attachments::attachments_dir(dir).join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"bytes").unwrap();
    path
}

async fn guest_share_with_waiting_file(dir: &Path, file: &str) {
    create(dir, THREAD).await;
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
            "threadId": THREAD, "shareId": "share-1", "guestMessageId": "guest-1",
            "text": "Can you look at the cache?",
            "attachments": [{"type": "image", "id": file, "name": "shot.png",
                             "mimeType": "image/png", "sizeBytes": 5}],
        }),
    ] {
        internal(dir, payload).await.unwrap();
    }
}

async fn enqueue(dir: &Path, id: &str, thread: &str, request: Value) {
    let connection = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
    let outbox = SqliteOutbox::new(connection);
    let effect = PendingEffect {
        id: EffectId::new(id),
        command_id: CommandId::new(format!("command-{id}")),
        thread_id: ThreadId::new(thread),
        request: EffectRequest::decode(&request).unwrap(),
        available_at: None,
    };
    outbox.enqueue(&[effect]).await.unwrap();
}

#[tokio::test]
async fn closing_a_share_deletes_its_waiting_files_and_their_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let file = attachment_id(1);
    guest_share_with_waiting_file(dir.path(), &file).await;
    let image = stored(dir.path(), &format!("{file}.png"));
    let sidecar = stored(dir.path(), &format!("{file}.png.txt"));
    let other = stored(dir.path(), &format!("{}.png", attachment_id(2)));
    let outside = dir.path().join("keep.png");
    std::fs::write(&outside, b"bytes").unwrap();

    internal(
        dir.path(),
        json!({"type": "thread.guest-share.close", "commandId": "cmd-close", "threadId": THREAD}),
    )
    .await
    .unwrap();
    assert_eq!(
        effect(dir.path(), "effect:cmd-close:guest-attachment.cleanup"),
        "pending:0"
    );

    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 1);
    assert_eq!(
        effect(dir.path(), "effect:cmd-close:guest-attachment.cleanup"),
        "succeeded:1"
    );
    assert!(!image.exists());
    assert!(!sidecar.exists());
    assert!(other.exists(), "a file the effect does not name stays");
    assert!(outside.exists());
}

#[tokio::test]
async fn a_cleanup_that_skips_referenced_files_keeps_what_the_thread_still_shows() {
    let dir = tempfile::tempdir().unwrap();
    let waiting = attachment_id(1);
    guest_share_with_waiting_file(dir.path(), &waiting).await;
    let rendered = attachment_id(3);
    fold(
        dir.path(),
        THREAD,
        "turn-item.updated",
        json!({
            "id": "item-render", "threadId": THREAD, "runId": null, "nodeId": null,
            "ordinal": 0, "type": "dynamic_tool", "status": "completed",
            "toolName": "html_render",
            "input": {}, "output": {"htmlRender": {"attachmentId": rendered}},
            "title": null, "createdAt": NOW, "updatedAt": NOW, "completedAt": NOW,
        }),
    );
    let dropped = attachment_id(2);
    let paths = [&waiting, &dropped, &rendered].map(|id| stored(dir.path(), &format!("{id}.png")));
    let request = |skip: bool| {
        json!({"type": "attachment.cleanup", "attachmentIds": [waiting, dropped, rendered],
               "skipReferenced": skip})
    };
    enqueue(dir.path(), "effect:skip", THREAD, request(true)).await;

    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 1);
    assert_eq!(effect(dir.path(), "effect:skip"), "succeeded:1");
    assert!(paths[0].exists(), "a waiting guest message still holds it");
    assert!(!paths[1].exists());
    assert!(paths[2].exists(), "a rendered page still shows it");

    // Without the flag every named file goes.
    enqueue(dir.path(), "effect:all", THREAD, request(false)).await;
    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 1);
    assert!(paths.iter().all(|path| !path.exists()));
}

#[tokio::test]
async fn a_failed_cleanup_is_retried_with_its_error_recorded() {
    let dir = tempfile::tempdir().unwrap();
    create(dir.path(), THREAD).await;
    let id = attachment_id(4);
    // `rm` without `recursive` refuses a directory, as the original's remove does.
    std::fs::create_dir_all(attachments::attachments_dir(dir.path()).join(format!("{id}.png")))
        .unwrap();
    enqueue(
        dir.path(),
        "effect:stuck",
        THREAD,
        json!({"type": "attachment.cleanup", "attachmentIds": [id]}),
    )
    .await;

    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 1);
    assert_eq!(effect(dir.path(), "effect:stuck"), "pending:1");
    let error: String = query(
        dir.path(),
        "SELECT last_error FROM orchestration_v2_effect_outbox WHERE effect_id = ?1",
        "effect:stuck",
    )
    .unwrap();
    assert!(error.contains(&id), "{error}");
    // The retry waits out its backoff rather than running again at once.
    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 0);
}

#[tokio::test]
async fn stopping_a_parent_stops_its_delegated_tasks() {
    let dir = tempfile::tempdir().unwrap();
    create(dir.path(), THREAD).await;
    create(dir.path(), CHILD).await;
    create(dir.path(), IDLE_CHILD).await;
    // The child is watching a pull request, which a stop ends.
    internal(
        dir.path(),
        json!({
            "type": "thread.pull-request.watch", "commandId": "cmd-watch", "threadId": CHILD,
            "host": "github.com", "repository": "o/r", "number": 1, "watching": true,
            "link": {"url": "https://github.com/o/r/pull/1", "source": "agent"},
        }),
    )
    .await
    .unwrap();
    assert!(projection(dir.path(), CHILD).await["thread"]["pullRequests"][0]["watch"].is_object());

    let task = |id: &str, child: Value, extra: Value| {
        let mut task = json!({
            "id": id, "threadId": THREAD, "runId": null, "parentNodeId": "root-1",
            "origin": "app_owned", "createdBy": "agent", "driver": "codex",
            "providerInstanceId": "codex", "providerThreadId": null,
            "childThreadId": child, "nativeTaskRef": null, "prompt": "Survey it",
            "title": null, "model": "gpt-5-codex", "status": "completed", "result": "Done.",
            "startedAt": NOW, "completedAt": NOW, "updatedAt": NOW,
        });
        task.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        task
    };
    fold(
        dir.path(),
        THREAD,
        "subagent.updated",
        task(
            "task-remote",
            Value::Null,
            json!({
                "status": "running", "result": null, "completedAt": null,
                "remoteChild": {"environmentId": "env-1", "threadId": "remote-thread",
                                "label": "Laptop"},
            }),
        ),
    );
    fold(
        dir.path(),
        THREAD,
        "subagent.updated",
        task("task-child", json!(CHILD), json!({})),
    );
    fold(
        dir.path(),
        THREAD,
        "subagent.updated",
        task("task-idle", json!(IDLE_CHILD), json!({})),
    );
    // A task with no child thread or remote child has nothing to stop.
    fold(
        dir.path(),
        THREAD,
        "subagent.updated",
        task("task-local", Value::Null, json!({})),
    );

    internal(
        dir.path(),
        json!({"type": "thread.stop", "commandId": "cmd-stop", "threadId": THREAD,
               "reason": "Done for today"}),
    )
    .await
    .unwrap();
    assert_eq!(
        effect(dir.path(), "effect:cmd-stop:delegated-tasks.stop"),
        "pending:0"
    );

    assert!(effect_worker::drain(dir.path()).await.unwrap() >= 1);
    assert_eq!(
        effect(dir.path(), "effect:cmd-stop:delegated-tasks.stop"),
        "succeeded:1"
    );

    // The remote task ends here, with the reason.
    assert_eq!(
        receipt(dir.path(), "cmd-stop:stop:task-remote").as_deref(),
        Some("accepted")
    );
    let parent = projection(dir.path(), THREAD).await;
    let remote = parent["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "task-remote")
        .unwrap();
    assert_eq!(remote["status"], "interrupted");
    assert_eq!(remote["result"], "Stopped with its parent: Done for today");

    // The child with work is stopped and its watch ended; the idle one is left.
    assert_eq!(
        receipt(dir.path(), &format!("cmd-stop:stop:{CHILD}")).as_deref(),
        Some("accepted")
    );
    let link = projection(dir.path(), CHILD).await["thread"]["pullRequests"][0].clone();
    assert!(link.get("watch").is_none(), "{link}");
    assert!(link["endedWatch"].is_object(), "{link}");
    assert_eq!(
        receipt(dir.path(), &format!("cmd-stop:stop:{IDLE_CHILD}")),
        None
    );
    assert_eq!(receipt(dir.path(), "cmd-stop:stop:task-local"), None);
}

#[tokio::test]
async fn a_stop_that_fails_is_retried_after_trying_every_task() {
    let dir = tempfile::tempdir().unwrap();
    create(dir.path(), THREAD).await;
    create(dir.path(), CHILD).await;
    internal(
        dir.path(),
        json!({
            "type": "thread.pull-request.watch", "commandId": "cmd-watch", "threadId": CHILD,
            "host": "github.com", "repository": "o/r", "number": 1, "watching": true,
            "link": {"url": "https://github.com/o/r/pull/1", "source": "agent"},
        }),
    )
    .await
    .unwrap();
    // The first task's child thread does not exist, so reading it fails.
    for (id, child) in [("task-missing", "missing-thread"), ("task-child", CHILD)] {
        fold(
            dir.path(),
            THREAD,
            "subagent.updated",
            json!({
                "id": id, "threadId": THREAD, "runId": null, "parentNodeId": "root-1",
                "origin": "app_owned", "createdBy": "agent", "driver": "codex",
                "providerInstanceId": "codex", "providerThreadId": null,
                "childThreadId": child, "nativeTaskRef": null, "prompt": "Survey it",
                "title": null, "model": "gpt-5-codex", "status": "completed", "result": "Done.",
                "startedAt": NOW, "completedAt": NOW, "updatedAt": NOW,
            }),
        );
    }
    enqueue(
        dir.path(),
        "effect:stop",
        THREAD,
        json!({"type": "delegated-tasks.stop"}),
    )
    .await;

    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 1);
    assert_eq!(effect(dir.path(), "effect:stop"), "pending:1");
    let error: String = query(
        dir.path(),
        "SELECT last_error FROM orchestration_v2_effect_outbox WHERE effect_id = ?1",
        "effect:stop",
    )
    .unwrap();
    assert!(error.contains("missing-thread"), "{error}");
    // The failure did not keep the other child from stopping.
    assert_eq!(
        receipt(dir.path(), &format!("command-effect:stop:stop:{CHILD}")).as_deref(),
        Some("accepted")
    );
}

#[tokio::test]
async fn a_model_selection_with_no_runtime_here_settles_at_once() {
    let dir = tempfile::tempdir().unwrap();
    create(dir.path(), THREAD).await;
    enqueue(
        dir.path(),
        "effect:model",
        THREAD,
        json!({"type": "provider-session.apply-model-selection",
               "providerSessionId": "session-1", "providerThreadId": "provider-thread-1",
               "modelSelection": {"instanceId": "codex", "model": "gpt-5"}}),
    )
    .await;
    assert_eq!(effect_worker::drain(dir.path()).await.unwrap(), 1);
    assert_eq!(effect(dir.path(), "effect:model"), "succeeded:1");
}
