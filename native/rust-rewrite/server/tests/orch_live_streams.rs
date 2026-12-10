//! `orchestration.subscribeShell` and `orchestration.subscribeThread` on the
//! services lane: a snapshot from the projection tables, then the events the
//! engine commits, with cursor resume from the event log.

use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{self, DISPATCH_COMMAND};
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};
use tokio::sync::mpsc;

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const OTHER: &str = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const WAIT: Duration = Duration::from_secs(5);

fn context(state_dir: &std::path::Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
}

fn create(thread: &str, command_id: &str) -> Value {
    json!({
        "type": "thread.create",
        "commandId": command_id,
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

async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
    match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
        Some(Dispatch::Success(value)) => Ok(value),
        Some(Dispatch::Failure(error)) => Err(error),
        _ => panic!("dispatchCommand did not answer"),
    }
}

async fn sequence(ctx: &ServiceContext, payload: Value) -> u64 {
    dispatch(ctx, &payload).await.unwrap()["sequence"]
        .as_u64()
        .unwrap()
}

struct Subscription {
    initial: Vec<Value>,
    updates: mpsc::Receiver<Vec<Value>>,
}

async fn subscribe(ctx: &ServiceContext, tag: &str, payload: Value) -> Subscription {
    match services::route(ctx, "viewer", tag, &payload).await {
        Some(Dispatch::Stream { initial, updates }) => Subscription { initial, updates },
        Some(Dispatch::Failure(error)) => panic!("{tag} failed: {error}"),
        _ => panic!("{tag} did not stream"),
    }
}

async fn failure(ctx: &ServiceContext, tag: &str, payload: Value) -> Value {
    match services::route(ctx, "viewer", tag, &payload).await {
        Some(Dispatch::Failure(error)) => error,
        _ => panic!("{tag} did not fail"),
    }
}

impl Subscription {
    async fn next(&mut self) -> Vec<Value> {
        tokio::time::timeout(WAIT, self.updates.recv())
            .await
            .expect("the stream delivers within the wait")
            .expect("the stream stays open")
    }

    /// Items until one satisfies `done`, in order.
    async fn until(&mut self, mut done: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            for item in self.next().await {
                let last = done(&item);
                seen.push(item);
                if last {
                    return seen;
                }
            }
        }
    }

    async fn quiet(&mut self) {
        let waited = tokio::time::timeout(Duration::from_millis(300), self.updates.recv()).await;
        assert!(
            waited.is_err(),
            "no further items were expected: {waited:?}"
        );
    }
}

fn kinds(items: &[Value]) -> Vec<&str> {
    items
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn the_shell_stream_sends_the_snapshot_then_live_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let created = sequence(&ctx, create(THREAD, "cmd-create")).await;

    let mut stream = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"requestCompletionMarker": true}),
    )
    .await;
    assert_eq!(kinds(&stream.initial), ["snapshot"]);
    let snapshot = &stream.initial[0]["snapshot"];
    assert_eq!(snapshot["snapshotSequence"], created);
    assert_eq!(snapshot["schemaVersion"], 1);
    assert_eq!(snapshot["archivedThreads"], json!([]));
    assert_eq!(snapshot["threads"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["threads"][0]["id"], THREAD);
    assert_eq!(snapshot["threads"][0]["title"], "Port the engine");
    assert_eq!(stream.next().await, [json!({"kind": "synchronized"})]);
    stream.quiet().await;

    let pinned = sequence(
        &ctx,
        json!({"type": "thread.pin", "commandId": "cmd-pin", "threadId": THREAD}),
    )
    .await;
    let live = stream
        .until(|item| item["kind"] == "thread.updated" && item["sequence"] == pinned)
        .await;
    let item = live.last().unwrap();
    assert_eq!(item["location"], "active");
    assert!(!item["thread"]["pinnedAt"].is_null());

    let deleted = sequence(
        &ctx,
        json!({"type": "thread.delete", "commandId": "cmd-delete", "threadId": THREAD}),
    )
    .await;
    let live = stream.until(|item| item["kind"] == "thread.removed").await;
    let removed = live.last().unwrap();
    assert_eq!(removed["threadId"], THREAD);
    assert_eq!(removed["sequence"], deleted);
}

#[tokio::test]
async fn a_second_subscriber_sees_what_the_first_does() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    sequence(&ctx, create(THREAD, "cmd-create")).await;
    let mut first = subscribe(&ctx, "orchestration.subscribeShell", json!({})).await;
    let mut second = subscribe(&ctx, "orchestration.subscribeShell", json!({})).await;
    assert_eq!(first.initial, second.initial);

    let other = sequence(&ctx, create(OTHER, "cmd-other")).await;
    for stream in [&mut first, &mut second] {
        let live = stream
            .until(|item| item["kind"] == "thread.updated" && item["sequence"] == other)
            .await;
        assert_eq!(live.last().unwrap()["thread"]["id"], OTHER);
    }
}

#[tokio::test]
async fn a_shell_cursor_replays_only_the_missing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let created = sequence(&ctx, create(THREAD, "cmd-create")).await;
    sequence(&ctx, create(OTHER, "cmd-other")).await;
    let pinned = sequence(
        &ctx,
        json!({"type": "thread.pin", "commandId": "cmd-pin", "threadId": THREAD}),
    )
    .await;

    let resumed = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": created, "requestCompletionMarker": true}),
    )
    .await;
    // The replay is one chunk: each aggregate's last change, then the marker.
    let kinds_sent = kinds(&resumed.initial);
    assert_eq!(
        kinds_sent,
        ["thread.updated", "thread.updated", "synchronized"]
    );
    assert_eq!(resumed.initial[0]["thread"]["id"], OTHER);
    assert_eq!(resumed.initial[1]["thread"]["id"], THREAD);
    assert_eq!(resumed.initial[1]["sequence"], pinned);
    assert_eq!(resumed.initial[2]["throughSequence"], pinned);

    // A cursor at the head replays nothing and still marks itself synchronized.
    let at_head = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": pinned, "requestCompletionMarker": true}),
    )
    .await;
    assert_eq!(at_head.initial, [json!({"kind": "synchronized"})]);

    // A cursor from the future cannot be replayed: snapshot, or the HTTP marker.
    let future = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": pinned + 100}),
    )
    .await;
    assert_eq!(kinds(&future.initial), ["snapshot"]);
    let mut required = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": pinned + 100, "httpSnapshotFallback": true}),
    )
    .await;
    assert_eq!(required.initial, [json!({"kind": "snapshot-required"})]);
    assert!(required.updates.recv().await.is_none(), "the stream ends");
}

#[tokio::test]
async fn shell_subscriptions_check_their_payload_and_scope() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let error = failure(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": -1}),
    )
    .await;
    assert!(error["_tag"].as_str().unwrap().ends_with("InvalidPayload"));
    let error = failure(
        &ctx,
        "orchestration.subscribeShell",
        json!({"httpSnapshotFallback": false}),
    )
    .await;
    assert!(error["_tag"].as_str().unwrap().ends_with("InvalidPayload"));

    let unscoped = Lane {
        state_dir: dir.path().to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate"]);
    let error = failure(&unscoped, "orchestration.subscribeShell", json!({})).await;
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
}
