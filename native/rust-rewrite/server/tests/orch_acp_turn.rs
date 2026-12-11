//! `provider-turn.start` for an ACP provider instance, end to end over an
//! injected fixture peer: dispatch, the worker's start, the adapter's events
//! and the run's settlement, read back through the original read methods.

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::{Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
    services::{
        self, Dispatch, Lane, ServiceContext,
        orch_engine::{
            self, DISPATCH_COMMAND, acp_turn,
            effect::EffectStatus,
            effect_worker,
            ids::{EffectId, ProviderInstanceId},
            outbox::Outbox,
            outbox_sqlite::SqliteOutbox,
            provider::AdapterError,
        },
        orchestration::db::{DATABASE_FILE, Store},
    },
};
use tokio::{
    io::{BufReader, DuplexStream, duplex, split},
    time::{Duration, timeout},
};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const WORKSPACE: &str = "/work/engine";
const INSTANCE: &str = "acp-fixture";
const MODEL: &str = "fixture-model";
const NATIVE: &str = "fixture-native-session";
const LIMIT: Duration = Duration::from_secs(20);

fn context(state_dir: &Path) -> ServiceContext {
    Lane {
        state_dir: state_dir.to_owned(),
        workspace_root: std::env::temp_dir(),
    }
    .context(&["orchestration:operate", "orchestration:read"])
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

/// A thread on `instance` in a project whose workspace root is [`WORKSPACE`].
async fn thread(dir: &Path, instance: &str, model: &str, mode: &str) -> ServiceContext {
    std::fs::write(
        dir.join("settings.json"),
        json!({"providerInstances": {INSTANCE: {"driver": "acpRegistry", "enabled": true}}})
            .to_string(),
    )
    .unwrap();
    let ctx = context(dir);
    dispatch(
        &ctx,
        &json!({
            "type": "thread.create", "commandId": "cmd-create", "threadId": THREAD,
            "projectId": PROJECT, "title": "ACP turn",
            "modelSelection": {"instanceId": instance, "model": model},
            "runtimeMode": mode, "interactionMode": "default",
            "branch": null, "worktreePath": null,
            "createdBy": "user", "creationSource": "web",
        }),
    )
    .await
    .unwrap();
    Store::open(dir)
        .unwrap()
        .connection()
        .execute(
            "INSERT INTO projection_projects
                 (project_id, title, workspace_root, scripts_json, created_at, updated_at)
             VALUES (?1, 'Engine', ?2, '[]', '2026-12-01T00:00:00.000Z',
                     '2026-12-01T00:00:00.000Z')",
            [PROJECT, WORKSPACE],
        )
        .unwrap();
    ctx
}

fn send(command_id: &str, message_id: &str, text: &str) -> Value {
    json!({
        "type": "message.dispatch", "commandId": command_id, "threadId": THREAD,
        "messageId": message_id, "text": text, "attachments": [],
        "dispatchMode": {"type": "start_immediately"},
        "createdBy": "user", "creationSource": "web",
    })
}

fn run_id(ordinal: u32) -> String {
    format!("run:thread:{THREAD}:ordinal:{ordinal}")
}

fn start_effect(command: &str, ordinal: u32) -> EffectId {
    EffectId::new(format!(
        "effect:{command}:provider-turn.start:{}",
        run_id(ordinal)
    ))
}

fn capture_effect(ordinal: u32) -> EffectId {
    EffectId::new(format!("effect:checkpoint.capture:{}", run_id(ordinal)))
}

fn outbox(dir: &Path) -> SqliteOutbox {
    SqliteOutbox::new(rusqlite::Connection::open(dir.join(DATABASE_FILE)).unwrap())
}

async fn effect(dir: &Path, id: &EffectId) -> Option<(EffectStatus, u32, Option<String>)> {
    outbox(dir)
        .get(id)
        .await
        .unwrap()
        .map(|row| (row.status, row.attempt_count, row.last_error))
}

async fn settled(dir: &Path, id: &EffectId) {
    timeout(LIMIT, outbox(dir).await_settled(id))
        .await
        .expect("the effect did not settle")
        .unwrap();
}

/// Runs the worker until the start has settled and the started turn has
/// settled its run, then until the capture the run left is settled too.
async fn settle_run(dir: &Path, start: &EffectId, ordinal: u32) {
    timeout(LIMIT, async {
        effect_worker::drain(dir).await.unwrap();
        settled(dir, start).await;
        acp_turn::wait_idle(dir).await;
        effect_worker::drain(dir).await.unwrap();
        settled(dir, &capture_effect(ordinal)).await;
    })
    .await
    .expect("the run did not settle");
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Peer {
    Replies,
    BadTerminal,
    WaitForStop,
}

#[derive(Default)]
struct Seen {
    sessions: AtomicUsize,
    cancelled: tokio::sync::Notify,
    confirm: tokio::sync::Notify,
    prompts: Mutex<Vec<String>>,
}

async fn request(
    peer: &mut AcpTransport<
        BufReader<tokio::io::ReadHalf<DuplexStream>>,
        tokio::io::WriteHalf<DuplexStream>,
    >,
    expected: &str,
) -> Option<(RequestId, Value)> {
    match peer.read_frame().await.ok()?? {
        Frame::Request {
            id,
            method,
            params: Some(params),
        } if method == expected => Some((id, params)),
        _ => panic!("unexpected ACP frame while waiting for {expected}"),
    }
}

/// One V2 session: handshake, then one reply per prompt until the client goes.
async fn serve(stream: DuplexStream, behavior: Peer, seen: Arc<Seen>) {
    let (read, write) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(read), write);
    let (initialize, params) = request(&mut peer, "initialize").await.unwrap();
    assert_eq!(params["protocolVersion"], 2);
    peer.write_frame(&Frame::Success {
        id: initialize,
        result: json!({"protocolVersion": 2, "info": {"name": "fixture-peer", "version": "1"}}),
    })
    .await
    .unwrap();
    let (new_session, params) = request(&mut peer, "session/new").await.unwrap();
    assert_eq!(
        params,
        json!({"cwd": "/fixture-not-executed", "mcpServers": []})
    );
    peer.write_frame(&Frame::Success {
        id: new_session,
        result: json!({"sessionId": NATIVE}),
    })
    .await
    .unwrap();
    let mut replies = 0;
    while let Some((prompt, params)) = request(&mut peer, "session/prompt").await {
        replies += 1;
        let text = params["prompt"][0]["text"].as_str().unwrap().to_owned();
        seen.prompts.lock().unwrap().push(text.clone());
        peer.write_frame(&Frame::Success {
            id: prompt,
            result: json!({}),
        })
        .await
        .unwrap();
        if behavior == Peer::WaitForStop && replies == 1 {
            assert!(matches!(peer.read_frame().await.unwrap(),
                Some(Frame::Notification {method, params: Some(params)})
                    if method == "session/cancel" && params == json!({"sessionId":NATIVE})
            ));
            seen.cancelled.notify_one();
            seen.confirm.notified().await;
            peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId": NATIVE, "update": {
                    "sessionUpdate":"state_update", "state":"idle", "stopReason":"cancelled"
                }})),
            })
            .await
            .unwrap();
            continue;
        }
        for update in [
            json!({
                "sessionUpdate": "agent_message_chunk", "messageId": format!("peer-reply-{replies}"),
                "content": {"type": "text", "text": format!("Reply {replies} to {text}")},
            }),
            json!({
                "sessionUpdate": "state_update", "state": "idle",
                "stopReason": if behavior != Peer::BadTerminal { "end_turn" } else { "fixture_invalid_stop_reason" },
            }),
        ] {
            peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId": NATIVE, "update": update})),
            })
            .await
            .unwrap();
        }
    }
}

fn adapter(behavior: Peer, seen: &Arc<Seen>) -> Arc<AcpProviderAdapter> {
    let seen = Arc::clone(seen);
    Arc::new(
        AcpProviderAdapter::new(
            ProviderInstanceId::new(INSTANCE),
            MODEL,
            ProtocolGeneration::V2,
            move || {
                let (client, peer) = duplex(8192);
                seen.sessions.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(peer, behavior, Arc::clone(&seen)));
                Ok::<_, AdapterError>(client)
            },
        )
        .unwrap(),
    )
}

fn rows<'a>(read: &'a Value, key: &str) -> &'a Vec<Value> {
    read[key].as_array().unwrap_or_else(|| panic!("no {key}"))
}

#[tokio::test]
async fn an_acp_instance_answers_a_message_and_completes_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path(), INSTANCE, MODEL, "approval-required").await;
    let seen = Arc::new(Seen::default());
    acp_turn::register_adapter(dir.path(), adapter(Peer::Replies, &seen));

    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    settle_run(dir.path(), &start_effect("cmd-send", 1), 1).await;

    assert_eq!(*seen.prompts.lock().unwrap(), vec!["hello".to_owned()]);
    let read = projection(&ctx).await;
    let run = &rows(&read, "runs")[0];
    assert_eq!(run["status"], "completed", "{run}");
    assert!(run["startedAt"].is_string() && run["completedAt"].is_string());
    let placeholder = format!(
        "provider-thread:provider:acpRegistry:native-thread:pending%3A{}",
        run_id(1).replace(':', "%3A")
    );
    assert_eq!(run["providerThreadId"], placeholder.as_str());

    let provider_thread = &rows(&read, "providerThreads")[0];
    assert_eq!(provider_thread["id"], placeholder.as_str());
    assert_eq!(provider_thread["driver"], "acpRegistry");
    assert_eq!(provider_thread["status"], "idle");
    assert_eq!(provider_thread["nativeThreadRef"]["driver"], "acpRegistry");
    assert_eq!(provider_thread["nativeThreadRef"]["nativeId"], NATIVE);
    assert_eq!(provider_thread["firstRunOrdinal"], 1);
    assert_eq!(provider_thread["lastRunOrdinal"], 1);

    let session = &rows(&read, "providerSessions")[0];
    assert_eq!(session["driver"], "acpRegistry");
    assert_eq!(session["status"], "ready");
    assert_eq!(session["id"], provider_thread["providerSessionId"]);

    let attempt = &rows(&read, "attempts")[0];
    assert_eq!(attempt["status"], "completed");
    assert_eq!(attempt["nativeThreadId"], NATIVE);
    assert_eq!(
        attempt["startedModes"],
        json!({"runtimeMode": "approval-required", "interactionMode": "default"})
    );
    let node = rows(&read, "nodes")
        .iter()
        .find(|node| node["id"] == run["rootNodeId"])
        .unwrap();
    assert_eq!(node["status"], "completed");
    assert!(node["completedAt"].is_string());

    let turn = &rows(&read, "providerTurns")[0];
    assert_eq!(turn["status"], "completed");
    assert_eq!(turn["providerThreadId"], placeholder.as_str());
    assert_eq!(
        turn["id"],
        format!("acp-text-turn:{}:1", attempt["id"].as_str().unwrap()).as_str()
    );
    assert_eq!(turn["nativeThreadRef"]["driver"], "acpRegistry");

    let reply = rows(&read, "messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("the assistant message is projected");
    assert_eq!(reply["text"], "Reply 1 to hello");
    assert_eq!(reply["createdBy"], "agent");
    assert_eq!(reply["creationSource"], "provider");
    let item = rows(&read, "turnItems")
        .iter()
        .find(|item| item["type"] == "assistant_message")
        .expect("the assistant item is projected");
    assert_eq!(item["text"], "Reply 1 to hello");
    assert_eq!(item["messageId"], reply["id"]);
    assert_eq!(item["providerThreadId"], placeholder.as_str());
    assert_eq!(item["providerTurnId"], turn["id"]);
    assert_eq!(item["status"], "completed");

    let (status, attempts, error) = effect(dir.path(), &start_effect("cmd-send", 1))
        .await
        .unwrap();
    assert_eq!(
        (status, attempts, error),
        (EffectStatus::Succeeded, 1, None)
    );
    let (status, _, error) = effect(dir.path(), &capture_effect(1)).await.unwrap();
    assert_eq!(status, EffectStatus::Failed);
    assert!(error.unwrap().contains("workspace runtime"));
}

#[tokio::test]
async fn a_second_message_reuses_the_session_and_runs_after_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path(), INSTANCE, MODEL, "approval-required").await;
    let seen = Arc::new(Seen::default());
    acp_turn::register_adapter(dir.path(), adapter(Peer::Replies, &seen));

    dispatch(&ctx, &send("cmd-one", "message-1", "first"))
        .await
        .unwrap();
    settle_run(dir.path(), &start_effect("cmd-one", 1), 1).await;
    dispatch(&ctx, &send("cmd-two", "message-2", "second"))
        .await
        .unwrap();
    settle_run(dir.path(), &start_effect("cmd-two", 2), 2).await;

    assert_eq!(seen.sessions.load(Ordering::SeqCst), 1);
    assert_eq!(
        *seen.prompts.lock().unwrap(),
        vec!["first".to_owned(), "second".to_owned()]
    );
    let read = projection(&ctx).await;
    let runs = rows(&read, "runs");
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run["status"] == "completed"));
    assert_eq!(runs[0]["providerThreadId"], runs[1]["providerThreadId"]);
    let ordinals: Vec<_> = rows(&read, "providerTurns")
        .iter()
        .map(|turn| turn["ordinal"].clone())
        .collect();
    assert_eq!(ordinals, vec![json!(1), json!(2)]);
    let replies: Vec<_> = rows(&read, "messages")
        .iter()
        .filter(|message| message["role"] == "assistant")
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(replies, vec!["Reply 1 to first", "Reply 2 to second"]);
    assert_eq!(rows(&read, "providerSessions").len(), 1);
    assert_eq!(rows(&read, "providerThreads")[0]["lastRunOrdinal"], 2);
}

#[tokio::test]
async fn a_peer_that_ends_the_turn_badly_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path(), INSTANCE, MODEL, "approval-required").await;
    let seen = Arc::new(Seen::default());
    acp_turn::register_adapter(dir.path(), adapter(Peer::BadTerminal, &seen));

    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    let start = start_effect("cmd-send", 1);
    timeout(LIMIT, async {
        effect_worker::drain(dir.path()).await.unwrap();
        settled(dir.path(), &start).await;
        acp_turn::wait_idle(dir.path()).await;
    })
    .await
    .unwrap();

    let read = projection(&ctx).await;
    let run = &rows(&read, "runs")[0];
    assert_eq!(run["status"], "failed", "{run}");
    assert!(run["completedAt"].is_string());
    assert_eq!(rows(&read, "attempts")[0]["status"], "failed");
    let provider_thread = &rows(&read, "providerThreads")[0];
    assert_eq!(provider_thread["status"], "error");
    let failure = rows(&read, "turnItems")
        .iter()
        .find(|item| item["type"] == "error")
        .expect("the failure item is projected");
    assert_eq!(failure["title"], "Provider error");
    assert_eq!(failure["status"], "failed");
    assert_eq!(failure["failure"]["class"], "provider_error");
    assert_eq!(failure["failure"]["code"], "acp_unsupported_terminal");
    assert!(failure["id"].as_str().unwrap().starts_with(
        "turn-item:provider:acpRegistry:native-item:terminal-failure%3Aacp-text-turn%3A"
    ));
    assert!(
        rows(&read, "messages")
            .iter()
            .all(|message| message["role"] != "assistant"),
        "a failed turn commits no provisional reply"
    );
    assert!(
        rows(&read, "turnItems")
            .iter()
            .all(|item| item["type"] != "assistant_message")
    );
    let (status, ..) = effect(dir.path(), &start).await.unwrap();
    assert_eq!(status, EffectStatus::Succeeded);
    assert!(
        effect(dir.path(), &capture_effect(1)).await.is_none(),
        "a failed run captures no checkpoint"
    );
}

#[tokio::test]
async fn an_adapter_that_refuses_the_session_is_retried_and_the_last_attempt_fails_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path(), INSTANCE, MODEL, "approval-required").await;
    let opened = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&opened);
    let refusing = AcpProviderAdapter::new(
        ProviderInstanceId::new(INSTANCE),
        MODEL,
        ProtocolGeneration::V2,
        move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Err::<DuplexStream, _>(AdapterError::new("FixtureRefused", "no stream"))
        },
    )
    .unwrap();
    acp_turn::register_adapter(dir.path(), Arc::new(refusing));

    // The automatic worker may already own the row when a manual drain
    // returns. Capture each committed retry in the disposable database
    // instead of racing the worker to observe a transient pending state.
    let db = Store::open(dir.path()).unwrap();
    db.connection().execute_batch(
        "CREATE TABLE retry_log(attempt INTEGER, state TEXT, error TEXT, run_state TEXT);
         CREATE TRIGGER capture_retry AFTER UPDATE OF status ON orchestration_v2_effect_outbox
         WHEN NEW.effect_type='provider-turn.start' AND NEW.status='pending' AND OLD.status='running'
         BEGIN
           INSERT INTO retry_log SELECT NEW.attempt_count, NEW.status, NEW.last_error, status
             FROM orchestration_v2_projection_runs WHERE run_id=json_extract(NEW.payload_json, '$.runId');
           UPDATE orchestration_v2_effect_outbox SET available_at='2000-01-01T00:00:00.000Z'
             WHERE effect_id=NEW.effect_id;
         END;"
    ).unwrap();
    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    let start = start_effect("cmd-send", 1);
    settled(dir.path(), &start).await;
    assert_eq!(opened.load(Ordering::SeqCst), 5);
    let mut query = db
        .connection()
        .prepare("SELECT attempt, state, error, run_state FROM retry_log ORDER BY attempt")
        .unwrap();
    let retries = query
        .query_map([], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(retries.len(), 4);
    for (index, (attempt, status, error, run)) in retries.iter().enumerate() {
        assert_eq!(*attempt, index as u32 + 1);
        assert_eq!(status, "pending");
        assert!(error.contains("ACP input is unavailable"));
        assert_eq!(run, "starting");
    }
    let (status, attempts, _) = effect(dir.path(), &start).await.unwrap();
    assert_eq!((status, attempts), (EffectStatus::Succeeded, 5));
    let read = projection(&ctx).await;
    assert_eq!(rows(&read, "runs")[0]["status"], "failed");
    assert_eq!(rows(&read, "attempts")[0]["status"], "failed");
    let failure = rows(&read, "turnItems")
        .iter()
        .find(|item| item["type"] == "error")
        .expect("the start failure is projected");
    assert_eq!(failure["title"], "Turn failed to start");
    assert_eq!(
        failure["id"],
        format!(
            "turn-item:run:{}:signal:provider-turn-start-failure",
            run_id(1).replace(':', "%3A")
        )
        .as_str()
    );
    assert_eq!(
        failure["failure"]["message"],
        "T3 Code could not start this turn. Send the message again; if it keeps failing, check the server logs."
    );
}

#[tokio::test]
async fn an_adapter_that_cannot_run_the_turn_fails_the_run_without_a_provider_turn() {
    let dir = tempfile::tempdir().unwrap();
    // The text-only adapter serves approval-required threads alone.
    let ctx = thread(dir.path(), INSTANCE, MODEL, "full-access").await;
    let seen = Arc::new(Seen::default());
    acp_turn::register_adapter(dir.path(), adapter(Peer::Replies, &seen));

    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    let start = start_effect("cmd-send", 1);
    timeout(LIMIT, async {
        effect_worker::drain(dir.path()).await.unwrap();
        settled(dir.path(), &start).await;
        acp_turn::wait_idle(dir.path()).await;
    })
    .await
    .unwrap();

    let read = projection(&ctx).await;
    assert_eq!(rows(&read, "runs")[0]["status"], "failed");
    assert!(rows(&read, "providerTurns").is_empty());
    assert!(seen.prompts.lock().unwrap().is_empty());
    let failure = rows(&read, "turnItems")
        .iter()
        .find(|item| item["type"] == "error")
        .expect("the failure item is projected");
    assert_eq!(failure["failure"]["class"], "provider_error");
    assert_eq!(rows(&read, "providerThreads")[0]["status"], "idle");
    let (status, ..) = effect(dir.path(), &start).await.unwrap();
    assert_eq!(status, EffectStatus::Succeeded);
}

#[tokio::test]
async fn effects_nobody_can_run_stay_pending() {
    // An ACP instance with no adapter registered.
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path(), INSTANCE, MODEL, "approval-required").await;
    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    effect_worker::drain(dir.path()).await.unwrap();
    let start = start_effect("cmd-send", 1);
    assert_eq!(
        effect(dir.path(), &start).await.unwrap(),
        (EffectStatus::Pending, 0, None)
    );
    assert_eq!(projection(&ctx).await["runs"][0]["status"], "starting");

    // A provider this port has no runtime for, beside a registered ACP one.
    let other = tempfile::tempdir().unwrap();
    let ctx = thread(other.path(), "codex", "gpt-5-codex", "full-access").await;
    let seen = Arc::new(Seen::default());
    acp_turn::register_adapter(other.path(), adapter(Peer::Replies, &seen));
    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    effect_worker::drain(other.path()).await.unwrap();
    assert_eq!(
        effect(other.path(), &start).await.unwrap(),
        (EffectStatus::Pending, 0, None)
    );
    assert_eq!(projection(&ctx).await["runs"][0]["status"], "starting");
    assert_eq!(seen.sessions.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stop_waits_for_confirmation_and_the_session_can_run_again() {
    use orch_engine::store::Store as _;
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path(), INSTANCE, MODEL, "approval-required").await;
    let seen = Arc::new(Seen::default());
    acp_turn::register_adapter(dir.path(), adapter(Peer::WaitForStop, &seen));
    let store = orch_engine::sqlite_store::shared(dir.path()).unwrap();
    let mut log = store.subscribe_committed();
    dispatch(&ctx, &send("cmd-send", "message-1", "hello"))
        .await
        .unwrap();
    let turn = timeout(LIMIT, async {
        loop {
            let entry = log.recv().await.unwrap();
            if entry.event.kind.as_str() == "provider-turn.updated"
                && entry.event.payload["status"] == "running"
            {
                break entry.event.payload["id"].as_str().unwrap().to_owned();
            }
        }
    })
    .await
    .expect("running provider turn");
    let stop = json!({"type":"thread.stop","commandId":"cmd-stop","threadId":THREAD});
    dispatch(&ctx, &stop).await.expect("stop dispatched");
    timeout(LIMIT, seen.cancelled.notified())
        .await
        .expect("cancel received");
    assert_eq!(
        rows(&projection(&ctx).await, "runs")[0]["status"],
        "running"
    );
    seen.confirm.notify_one();
    timeout(LIMIT, acp_turn::wait_idle(dir.path()))
        .await
        .expect("confirmed");
    let read = projection(&ctx).await;
    for key in ["runs", "attempts", "providerTurns"] {
        assert_eq!(rows(&read, key)[0]["status"], "interrupted", "{key}");
    }
    assert_eq!(rows(&read, "providerThreads")[0]["status"], "idle");
    let result = rows(&read, "turnItems")
        .iter()
        .find(|item| item["type"] == "run_interrupt_result")
        .unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["ordinal"], 1_000_003); // Projected after user message and Stop request.
    assert_eq!(result["message"], "Stopped by user");
    settled(dir.path(), &capture_effect(1)).await;
    let effect_id = EffectId::new(format!("effect:cmd-stop:provider-turn.interrupt:{turn}"));
    settled(dir.path(), &effect_id).await;
    assert_eq!(effect(dir.path(), &effect_id).await.unwrap().1, 1);
    dispatch(&ctx, &stop).await.expect("replay");
    dispatch(&ctx, &send("cmd-next", "message-2", "continue"))
        .await
        .unwrap();
    settle_run(dir.path(), &start_effect("cmd-next", 2), 2).await;
    assert_eq!(
        rows(&projection(&ctx).await, "runs")[1]["status"],
        "completed"
    );
    assert_eq!(seen.sessions.load(Ordering::SeqCst), 1);
}
