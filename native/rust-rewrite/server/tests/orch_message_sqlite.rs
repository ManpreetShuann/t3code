//! `message.dispatch` end to end: intake, decide, commit to
//! `statev2.sqlite`, and read back through the original read methods.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{self, DISPATCH_COMMAND};
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const WORKSPACE: &str = "/work/engine";

fn context(state_dir: &std::path::Path) -> ServiceContext {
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

/// A thread in a project whose workspace root is [`WORKSPACE`].
async fn thread(dir: &std::path::Path) -> ServiceContext {
    let ctx = context(dir);
    dispatch(
        &ctx,
        &json!({
            "type": "thread.create", "commandId": "cmd-create", "threadId": THREAD,
            "projectId": PROJECT, "title": "Port the engine",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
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

fn send(command_id: &str, message_id: &str, attachments: Value) -> Value {
    json!({
        "type": "message.dispatch", "commandId": command_id, "threadId": THREAD,
        "messageId": message_id, "text": "hello", "attachments": attachments,
        "dispatchMode": {"type": "start_immediately"},
        "createdBy": "agent", "creationSource": "web",
    })
}

fn effects(dir: &std::path::Path) -> Vec<(String, Value)> {
    let store = Store::open(dir).unwrap();
    let mut statement = store
        .connection()
        .prepare(
            "SELECT effect_id, payload_json FROM orchestration_v2_effect_outbox ORDER BY rowid",
        )
        .unwrap();
    statement
        .query_map([], |row| {
            let payload: String = row.get(1)?;
            Ok((row.get(0)?, serde_json::from_str(&payload).unwrap()))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[tokio::test]
async fn a_send_starts_a_run_and_the_next_one_queues_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path()).await;

    let first = dispatch(&ctx, &send("cmd-send", "message-1", json!([])))
        .await
        .unwrap();
    // A retried command id answers the same sequence and appends nothing.
    assert_eq!(
        dispatch(&ctx, &send("cmd-send", "message-1", json!([])))
            .await
            .unwrap(),
        first
    );

    let read = projection(&ctx).await;
    let run_id = format!("run:thread:{THREAD}:ordinal:1");
    let runs = read["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["id"], run_id.as_str());
    assert_eq!(runs[0]["status"], "starting");
    assert_eq!(runs[0]["userMessageId"], "message-1");
    let message = read["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == "message-1")
        .expect("the user message is projected");
    // Intake forces user provenance whatever the client claims.
    assert_eq!(message["createdBy"], "user");
    assert!(!read["thread"]["lastVisitedAt"].is_null());

    let start = format!("effect:cmd-send:provider-turn.start:{run_id}");
    let effects = effects(dir.path());
    let (_, payload) = effects
        .iter()
        .find(|(id, _)| *id == start)
        .expect("the run's start is queued");
    assert_eq!(
        *payload,
        json!({"type": "provider-turn.start", "runId": run_id})
    );
    // The run's checkout is the project's workspace root.
    let scope = read["checkpointScopes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["id"] == format!("checkpoint-scope:thread:{THREAD}:name:root").as_str())
        .expect("the root checkpoint scope is projected");
    assert_eq!(scope["cwd"], WORKSPACE, "{scope}");

    dispatch(&ctx, &send("cmd-second", "message-2", json!([])))
        .await
        .unwrap();
    let runs = projection(&ctx).await["runs"].as_array().unwrap().clone();
    let queued = runs
        .iter()
        .find(|run| run["userMessageId"] == "message-2")
        .unwrap();
    assert_eq!(queued["status"], "queued");
    assert_eq!(
        queued["id"],
        format!("run:thread:{THREAD}:ordinal:2").as_str()
    );
}

#[tokio::test]
async fn intake_refusals_are_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path()).await;
    let attachment = json!({
        "type": "file", "id": format!("{THREAD}/a.txt"), "name": "a.txt",
        "mimeType": "text/plain", "sizeBytes": 3,
    });
    let refused = dispatch(
        &ctx,
        &send("cmd-send", "message-1", json!([attachment, attachment])),
    )
    .await
    .unwrap_err();
    assert_eq!(refused["_tag"], "OrchestrationV2DispatchCommandError");
    assert_eq!(
        refused["detail"],
        "Duplicate attachment ids are not allowed."
    );
    // The same command id is decided afresh once the payload is fixed.
    dispatch(&ctx, &send("cmd-send", "message-1", json!([])))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_provider_disabled_for_the_project_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path()).await;
    std::fs::write(
        dir.path().join("settings.json"),
        json!({"projectSettingsOverrides": {
            PROJECT: {"providerInstances": {"codex": {"enabled": false}}}
        }})
        .to_string(),
    )
    .unwrap();
    let refused = dispatch(&ctx, &send("cmd-send", "message-1", json!([])))
        .await
        .unwrap_err();
    assert_eq!(
        refused["detail"],
        format!("Provider instance \"codex\" is disabled for project {PROJECT}.").as_str()
    );
    assert!(
        projection(&ctx).await["runs"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_guest_send_carries_the_guests_words_and_files() {
    use orch_engine::{command::ServerCommand, decider::RuntimePolicy, execute, sqlite_store};
    let dir = tempfile::tempdir().unwrap();
    let ctx = thread(dir.path()).await;
    let store = sqlite_store::shared(dir.path()).unwrap();
    let file = json!({"type": "file", "id": "attachment-1", "name": "notes.txt",
                      "mimeType": "text/plain", "sizeBytes": 40});
    // Guest links are opened by the server, not over `dispatchCommand`.
    for payload in [
        json!({"type": "thread.guest-share.open", "commandId": "cmd-open", "threadId": THREAD,
               "shareId": "share-1", "host": "env.t3.test",
               "expiresAt": "2999-01-01T00:00:00.000Z"}),
        json!({"type": "thread.guest-share.redeem", "commandId": "cmd-redeem",
               "threadId": THREAD, "shareId": "share-1", "guestName": "Sam"}),
        json!({"type": "thread.guest-message.submit", "commandId": "cmd-submit",
               "threadId": THREAD, "shareId": "share-1", "guestMessageId": "guest-1",
               "text": "Look at the cache", "attachments": [file]}),
    ] {
        let command = ServerCommand::decode_internal(&payload).unwrap();
        execute(store.as_ref(), &command, &RuntimePolicy::default())
            .await
            .unwrap();
    }

    let mut guest_send = send("cmd-send", "message-1", json!([]));
    guest_send["guestMessageId"] = json!("guest-1");
    dispatch(&ctx, &guest_send).await.unwrap();
    let read = projection(&ctx).await;
    let message = read["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["id"] == "message-1")
        .unwrap();
    assert_eq!(
        message["text"],
        "Message from guest Sam, sent by the owner:\n\nLook at the cache"
    );
    assert_eq!(message["attachments"], json!([file]));
    assert_eq!(message["context"]["guest"]["guestMessageId"], "guest-1");
    assert_eq!(
        read["thread"]["guestShare"]["messages"][0]["status"],
        "sent"
    );

    // Sent once, the message is no longer waiting.
    guest_send["commandId"] = json!("cmd-again");
    guest_send["messageId"] = json!("message-2");
    let refused = dispatch(&ctx, &guest_send).await.unwrap_err();
    assert_eq!(refused["detail"], "Guest message guest-1 is not pending.");
}
