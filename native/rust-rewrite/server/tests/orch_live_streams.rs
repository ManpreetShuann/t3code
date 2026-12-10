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

fn seed_project(ctx: &ServiceContext, root: &std::path::Path) {
    orch_engine::sqlite_store::shared(&ctx.state_dir)
        .unwrap()
        .read(|sql| {
            sql.execute(
                "INSERT INTO projection_projects
                 (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                 VALUES (?1,'Engine',?2,'[]','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z')",
                rusqlite::params![PROJECT, root.to_str().unwrap()],
            )?;
            Ok(())
        })
        .unwrap();
}

fn pin(command_id: &str, thread: &str) -> Value {
    json!({"type": "thread.pin", "commandId": command_id, "threadId": thread})
}

fn rename(command_id: &str, title: &str) -> Value {
    json!({
        "type": "thread.metadata.update", "commandId": command_id, "threadId": THREAD,
        "title": title, "expectedBranch": null,
    })
}

fn send(command_id: &str, message_id: &str, text: &str) -> Value {
    json!({
        "type": "message.dispatch", "commandId": command_id, "threadId": THREAD,
        "messageId": message_id, "createdBy": "user", "creationSource": "web", "text": text,
        "attachments": [], "dispatchMode": {"type": "start_immediately"},
    })
}

#[tokio::test]
async fn the_thread_stream_sends_the_snapshot_then_live_events() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let created = sequence(&ctx, create(THREAD, "cmd-create")).await;
    sequence(&ctx, create(OTHER, "cmd-other")).await;

    let mut stream = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "requestCompletionMarker": true, "acceptBoundedSnapshot": true}),
    )
    .await;
    assert_eq!(kinds(&stream.initial), ["snapshot", "synchronized"]);
    let snapshot = &stream.initial[0];
    assert_eq!(snapshot["snapshotSequence"], created);
    assert_eq!(snapshot["projection"]["thread"]["id"], THREAD);
    assert_eq!(snapshot["historyCursor"], Value::Null);
    assert_eq!(snapshot["hasMoreHistory"], false);
    stream.quiet().await;

    // Another thread's events are not this thread's.
    sequence(&ctx, pin("cmd-pin-other", OTHER)).await;
    stream.quiet().await;

    let pinned = sequence(&ctx, pin("cmd-pin", THREAD)).await;
    let live = stream
        .until(|item| item["kind"] == "event" && item["sequence"] == pinned)
        .await;
    let item = live.last().unwrap();
    assert_eq!(item["event"]["type"], "thread.pinned");
    assert_eq!(item["event"]["threadId"], THREAD);

    let renamed = sequence(&ctx, rename("cmd-rename", "Renamed")).await;
    let live = stream
        .until(|item| item["kind"] == "event" && item["sequence"] == renamed)
        .await;
    assert_eq!(live.last().unwrap()["event"]["payload"]["title"], "Renamed");
}

#[tokio::test]
async fn the_thread_stream_carries_a_dispatched_message() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    seed_project(&ctx, dir.path());
    sequence(&ctx, create(THREAD, "cmd-create")).await;
    let mut stream = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD}),
    )
    .await;
    assert_eq!(kinds(&stream.initial), ["snapshot"]);

    let sent = sequence(&ctx, send("cmd-send", "msg-1", "hello")).await;
    let live = stream
        .until(|item| item["kind"] == "event" && item["sequence"] == sent)
        .await;
    assert!(
        live.iter()
            .any(|item| item["event"]["type"] == "message.updated"),
        "the dispatched message reached the stream"
    );
}

#[tokio::test]
async fn a_thread_cursor_replays_only_the_missing_events() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let created = sequence(&ctx, create(THREAD, "cmd-create")).await;
    let pinned = sequence(&ctx, pin("cmd-pin", THREAD)).await;
    sequence(&ctx, create(OTHER, "cmd-other")).await;
    let renamed = sequence(&ctx, rename("cmd-rename", "Renamed")).await;

    let mut resumed = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": created, "requestCompletionMarker": true}),
    )
    .await;
    assert_eq!(kinds(&resumed.initial), ["event", "event", "synchronized"]);
    assert_eq!(resumed.initial[0]["sequence"], pinned);
    assert_eq!(resumed.initial[1]["sequence"], renamed);
    resumed.quiet().await;

    let after_pin = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": pinned}),
    )
    .await;
    assert_eq!(kinds(&after_pin.initial), ["event"]);
    assert_eq!(after_pin.initial[0]["sequence"], renamed);

    // At the head nothing replays; the marker alone arrives, then live events.
    let mut at_head = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": renamed, "requestCompletionMarker": true}),
    )
    .await;
    assert_eq!(at_head.initial, [json!({"kind": "synchronized"})]);
    let unpinned = sequence(
        &ctx,
        json!({"type": "thread.unpin", "commandId": "cmd-unpin", "threadId": THREAD}),
    )
    .await;
    let live = at_head
        .until(|item| item["kind"] == "event" && item["sequence"] == unpinned)
        .await;
    assert_eq!(live.last().unwrap()["event"]["type"], "thread.unpinned");

    // A cursor from the future cannot be replayed: a snapshot instead.
    let future = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": unpinned + 100}),
    )
    .await;
    assert_eq!(kinds(&future.initial), ["snapshot"]);
    assert_eq!(future.initial[0]["snapshotSequence"], unpinned);
}

#[tokio::test]
async fn a_second_thread_subscriber_sees_what_the_first_does() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    sequence(&ctx, create(THREAD, "cmd-create")).await;
    let mut first = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD}),
    )
    .await;
    let mut second = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD}),
    )
    .await;
    assert_eq!(first.initial, second.initial);

    let pinned = sequence(&ctx, pin("cmd-pin", THREAD)).await;
    let seen_first = first.until(|item| item["sequence"] == pinned).await;
    let seen_second = second.until(|item| item["sequence"] == pinned).await;
    assert_eq!(seen_first, seen_second);
}

#[tokio::test]
async fn thread_subscriptions_fail_like_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());

    let missing = failure(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD}),
    )
    .await;
    assert_eq!(missing["_tag"], "OrchestrationV2GetThreadProjectionError");
    assert_eq!(missing["threadId"], THREAD);
    assert_eq!(
        missing["message"],
        format!("Failed to load orchestration V2 thread {THREAD}")
    );

    for payload in [
        json!({}),
        json!({"threadId": "  "}),
        json!({"threadId": THREAD, "afterSequence": -1}),
        json!({"threadId": THREAD, "acceptTextDeltas": "yes"}),
    ] {
        let error = failure(&ctx, "orchestration.subscribeThread", payload).await;
        assert!(error["_tag"].as_str().unwrap().ends_with("InvalidPayload"));
    }

    let unscoped = Lane {
        state_dir: dir.path().to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate"]);
    let error = failure(
        &unscoped,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD}),
    )
    .await;
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
}

#[tokio::test]
async fn a_deleted_thread_replays_from_its_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let created = sequence(&ctx, create(THREAD, "cmd-create")).await;
    sequence(&ctx, pin("cmd-pin", THREAD)).await;
    let deleted = sequence(
        &ctx,
        json!({"type": "thread.delete", "commandId": "cmd-delete", "threadId": THREAD}),
    )
    .await;

    let resumed = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": created}),
    )
    .await;
    assert_eq!(kinds(&resumed.initial), ["event"]);
    assert_eq!(resumed.initial[0]["sequence"], deleted);
    assert_eq!(resumed.initial[0]["event"]["type"], "thread.deleted");
}

/// Every item shape the two streams emit, written to `$T3_LIVE_STREAM_CAPTURE`
/// for `tools/verify-orch-live-streams.mjs` to decode with the original codecs.
#[tokio::test]
async fn captured_stream_items_for_the_original_codecs() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    seed_project(&ctx, dir.path());
    let created = sequence(&ctx, create(THREAD, "cmd-create")).await;

    let marker = json!({"requestCompletionMarker": true});
    let mut shell = subscribe(&ctx, "orchestration.subscribeShell", marker.clone()).await;
    let mut thread = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "requestCompletionMarker": true}),
    )
    .await;
    let mut shell_items = shell.initial.clone();
    let mut thread_items = thread.initial.clone();
    shell_items.extend(shell.next().await);

    sequence(&ctx, pin("cmd-pin", THREAD)).await;
    sequence(&ctx, rename("cmd-rename", "Renamed")).await;
    let sent = sequence(&ctx, send("cmd-send", "msg-1", "hello")).await;
    thread_items.extend(
        thread
            .until(|item| item["kind"] == "event" && item["sequence"] == sent)
            .await,
    );
    shell_items.extend(
        shell
            .until(|item| item["kind"] == "thread.updated" && item["sequence"] == sent)
            .await,
    );
    let deleted = sequence(
        &ctx,
        json!({"type": "thread.delete", "commandId": "cmd-delete", "threadId": THREAD}),
    )
    .await;
    shell_items.extend(shell.until(|item| item["kind"] == "thread.removed").await);

    let resumed = subscribe(
        &ctx,
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": created, "requestCompletionMarker": true}),
    )
    .await;
    thread_items.extend(resumed.initial);
    let replayed = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": created, "requestCompletionMarker": true}),
    )
    .await;
    shell_items.extend(replayed.initial);
    let required = subscribe(
        &ctx,
        "orchestration.subscribeShell",
        json!({"afterSequence": deleted + 100, "httpSnapshotFallback": true}),
    )
    .await;
    shell_items.extend(required.initial);

    if let Ok(path) = std::env::var("T3_LIVE_STREAM_CAPTURE") {
        let capture = json!({"shell": shell_items, "thread": thread_items});
        std::fs::write(path, serde_json::to_string_pretty(&capture).unwrap()).unwrap();
    }
}
