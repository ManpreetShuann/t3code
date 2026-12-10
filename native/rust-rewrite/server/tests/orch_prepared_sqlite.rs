//! Prepared-run, runtime-request and provider-session commands end to end:
//! decode, decide against the rows `load_state` reads, commit to
//! `statev2.sqlite`, and read back. Each thread is seeded with the records the
//! original held before the matching case of `orch-prepared-capture.json`.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    self, DISPATCH_COMMAND,
    command::ServerCommand,
    commit,
    decider::RuntimePolicy,
    event::{DomainEvent, EventBase, EventKind},
    ids::{EventId, NodeId, RunId, ThreadId, Timestamp},
    plan::Plan,
    sqlite_store,
};
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

const WORKSPACE: &str = "/srv/capture-project";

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

fn case(label: &str) -> Value {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../fixtures/orch-prepared-capture.json")).unwrap();
    cases
        .into_iter()
        .find(|case| case["label"].as_str().unwrap().starts_with(label))
        .unwrap_or_else(|| panic!("no case {label}"))
}

/// Creates the case's thread under a project whose root is [`WORKSPACE`], then
/// writes the records it held before the captured command.
async fn seed(ctx: &ServiceContext, case: &Value) -> String {
    let before = &case["before"];
    let thread = &before["thread"];
    let thread_id = thread["id"].as_str().unwrap().to_owned();
    let store = Store::open(&ctx.state_dir).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO projection_projects
             (project_id,title,workspace_root,scripts_json,created_at,updated_at)
             VALUES (?1,'Capture',?2,'[]','2026-12-01T10:00:00.000Z','2026-12-01T10:00:00.000Z')",
            rusqlite::params![thread["projectId"].as_str().unwrap(), WORKSPACE],
        )
        .unwrap();
    drop(store);
    dispatch(
        ctx,
        &json!({
            "type": "thread.create", "commandId": format!("create:{thread_id}"),
            "threadId": thread_id, "projectId": thread["projectId"],
            "title": "New thread", "modelSelection": thread["modelSelection"],
            "runtimeMode": "full-access", "interactionMode": "default",
            "branch": null, "worktreePath": null, "createdBy": "user", "creationSource": "web",
        }),
    )
    .await
    .unwrap();

    let mut plan = Plan::accepted();
    for (key, kind) in [
        ("providerSessions", "provider-session.attached"),
        ("providerThreads", "provider-thread.updated"),
        ("runs", "run.updated"),
        ("attempts", "run-attempt.updated"),
        ("nodes", "node.updated"),
        ("messages", "message.updated"),
        ("runtimeRequests", "runtime-request.updated"),
        ("turnItems", "turn-item.updated"),
    ] {
        for record in before[key].as_array().unwrap() {
            let mut base = EventBase::server(
                EventId::new(format!("seed-event-{}", plan.events.len())),
                ThreadId::new(&thread_id),
                Timestamp::new("2026-12-01T10:00:00.000Z"),
            );
            let run = if key == "runs" {
                &record["id"]
            } else {
                &record["runId"]
            };
            base.run_id = run.as_str().map(RunId::new);
            base.node_id = record["nodeId"].as_str().map(NodeId::new);
            plan.events.push(DomainEvent::new(
                base,
                EventKind::parse(kind).unwrap(),
                record.clone(),
            ));
        }
    }
    let seed = ServerCommand::decode_client(
        &json!({"type": "thread.pin", "commandId": format!("seed:{thread_id}"), "threadId": thread_id}),
    )
    .unwrap();
    let store = sqlite_store::shared(&ctx.state_dir).unwrap();
    commit::commit_command(store.as_ref(), &seed, plan)
        .await
        .unwrap();
    thread_id
}

fn effects(ctx: &ServiceContext, command_id: &str) -> Vec<(String, Value)> {
    let store = Store::open(&ctx.state_dir).unwrap();
    let mut statement = store
        .connection()
        .prepare(
            "SELECT effect_id, payload_json FROM orchestration_v2_effect_outbox
             WHERE command_id = ?1 ORDER BY rowid",
        )
        .unwrap();
    statement
        .query_map([command_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .map(|row| {
            let (id, payload) = row.unwrap();
            (id, serde_json::from_str(&payload).unwrap())
        })
        .collect()
}

fn find<'a>(records: &'a Value, id: &str) -> &'a Value {
    records
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["id"] == id)
        .unwrap_or_else(|| panic!("no record {id}"))
}

#[tokio::test]
async fn release_starts_the_turn_in_the_projects_root_and_replays() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let case = case("prepared-run.release opens");
    seed(&ctx, &case).await;
    let command = &case["command"];
    let run_id = command["runId"].as_str().unwrap();
    let thread_id = command["threadId"].as_str().unwrap();

    let first = dispatch(&ctx, command).await.unwrap();
    assert_eq!(dispatch(&ctx, command).await.unwrap(), first);

    let read = projection(&ctx, thread_id).await;
    assert_eq!(find(&read["runs"], run_id)["status"], "starting");
    let scope = &read["checkpointScopes"][0];
    assert_eq!(scope["cwd"], WORKSPACE);
    let root = find(
        &read["nodes"],
        &format!(
            "{}",
            case["before"]["runs"][0]["rootNodeId"].as_str().unwrap()
        ),
    );
    assert_eq!(root["checkpointScopeId"], scope["id"]);
    let effects = effects(&ctx, command["commandId"].as_str().unwrap());
    assert_eq!(effects.len(), 1);
    assert_eq!(
        effects[0].1,
        json!({"type": "provider-turn.start", "runId": run_id})
    );

    // The run has started, so progress is refused, and stays refused.
    let progress = json!({
        "type": "prepared-run.progress", "commandId": "late-progress",
        "threadId": thread_id, "runId": run_id, "phase": "setup",
    });
    let refused = dispatch(&ctx, &progress).await.unwrap_err();
    assert_eq!(
        refused["detail"],
        format!("Run {run_id} is not awaiting workspace preparation.")
    );
    let again = dispatch(&ctx, &progress).await.unwrap_err();
    assert!(
        again["message"]
            .as_str()
            .unwrap()
            .contains("previously rejected")
    );
}

#[tokio::test]
async fn a_failed_preparation_records_the_error_and_a_retry_waits_unrecorded() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let case = case("prepared-run.fail fails");
    let thread_id = seed(&ctx, &case).await;
    let command = &case["command"];
    let run_id = command["runId"].as_str().unwrap();
    let failed = dispatch(&ctx, command).await.unwrap();

    let read = projection(&ctx, &thread_id).await;
    assert_eq!(find(&read["runs"], run_id)["status"], "failed");
    let errors: Vec<&Value> = read["turnItems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "error")
        .collect();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["failure"]["code"], "workspace_preparation_failed");

    // The retry passes its checks, but the preparation that follows it is not
    // ported: it is refused without a receipt and writes nothing.
    let retry = json!({
        "type": "prepared-run.retry", "commandId": "retry-1",
        "threadId": thread_id, "runId": run_id,
    });
    for _ in 0..2 {
        let refused = dispatch(&ctx, &retry).await.unwrap_err();
        assert!(
            refused["message"]
                .as_str()
                .unwrap()
                .contains("not available on this server yet")
        );
    }
    let pin = dispatch(
        &ctx,
        &json!({"type": "thread.pin", "commandId": "pin-after", "threadId": thread_id}),
    )
    .await
    .unwrap();
    assert_eq!(
        pin["sequence"].as_u64().unwrap(),
        failed["sequence"].as_u64().unwrap() + 1
    );
}

#[tokio::test]
async fn a_live_approval_is_resolved_and_its_delivery_queued() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let case = case("runtime-request.respond declines a live approval with feedback");
    let thread_id = seed(&ctx, &case).await;
    let command = &case["command"];
    dispatch(&ctx, command).await.unwrap();

    let read = projection(&ctx, &thread_id).await;
    let request = find(&read["runtimeRequests"], "feedback");
    assert_eq!(request["status"], "resolved");
    assert_eq!(request["decision"], "decline");
    let feedback = find(&read["messages"], "approval-feedback:feedback");
    assert_eq!(feedback["text"], "  Run it in a safer way.  ");
    assert_eq!(find(&read["nodes"], "node:feedback")["status"], "cancelled");
    assert_eq!(
        find(&read["turnItems"], "item:feedback")["status"],
        "cancelled"
    );
    let effects = effects(&ctx, command["commandId"].as_str().unwrap());
    assert_eq!(
        effects,
        vec![(
            "effect:respond:thread:feedback:runtime-request.respond:feedback".to_owned(),
            json!({
                "type": "runtime-request.respond", "providerSessionId": "session:capture",
                "requestId": "feedback", "decision": "decline",
                "feedback": "  Run it in a safer way.  ",
            }),
        )]
    );

    // Answered once, the request refuses a second answer.
    let mut again = command.clone();
    again["commandId"] = json!("respond-again");
    let refused = dispatch(&ctx, &again).await.unwrap_err();
    assert_eq!(refused["detail"], "Runtime request feedback is resolved.");
}

#[tokio::test]
async fn an_answer_with_files_waits_for_the_attachment_seam() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let case = case("runtime-request.respond answers a live question");
    let thread_id = seed(&ctx, &case).await;
    let mut command = case["command"].clone();
    command["attachmentsByQuestionId"] = json!({"color": [{
        "type": "file", "id": "file-1", "name": "notes.txt",
        "mimeType": "text/plain", "sizeBytes": 10,
    }]});
    let refused = dispatch(&ctx, &command).await.unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("not available on this server yet")
    );
    let read = projection(&ctx, &thread_id).await;
    assert_eq!(
        find(&read["runtimeRequests"], "question")["status"],
        "pending"
    );

    // With no files, the original's intake leaves the answers as they were.
    command["attachmentsByQuestionId"] = json!({"color": []});
    dispatch(&ctx, &command).await.unwrap();
    let read = projection(&ctx, &thread_id).await;
    let request = find(&read["runtimeRequests"], "question");
    assert_eq!(
        request["answers"],
        json!({"color": "Blue", "size": ["Large"]})
    );
}

#[tokio::test]
async fn an_unconfirmed_delivery_is_shown_on_the_timeline() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let case = case("runtime-request.delivery.fail records");
    let thread_id = seed(&ctx, &case).await;
    let command = ServerCommand::decode_internal(&case["command"]).unwrap();
    let store = sqlite_store::shared(&ctx.state_dir).unwrap();
    orch_engine::execute(store.as_ref(), &command, &RuntimePolicy::default())
        .await
        .unwrap();
    let read = projection(&ctx, &thread_id).await;
    let item = find(
        &read["turnItems"],
        "turn-item:runtime-request-delivery-failure:delivered",
    );
    assert_eq!(item["title"], "Answer delivery not confirmed");
    assert_eq!(item["failure"]["class"], "transport_error");
}

#[tokio::test]
async fn a_detached_session_leaves_the_thread_and_queues_its_release() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path());
    let case = case("provider-session.detach detaches");
    let thread_id = seed(&ctx, &case).await;
    assert_eq!(
        projection(&ctx, &thread_id).await["providerSessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let command = &case["command"];
    dispatch(&ctx, command).await.unwrap();
    assert_eq!(
        projection(&ctx, &thread_id).await["providerSessions"],
        json!([])
    );
    assert_eq!(
        effects(&ctx, command["commandId"].as_str().unwrap()),
        vec![(
            "effect:detach:thread:detach:provider-session.detach:session:capture".to_owned(),
            json!({
                "type": "provider-session.detach", "providerSessionId": "session:capture",
                "detail": "Switching providers.",
            }),
        )]
    );
    // The session is no longer the thread's to detach.
    let mut again = command.clone();
    again["commandId"] = json!("detach-again");
    let refused = dispatch(&ctx, &again).await.unwrap_err();
    assert_eq!(
        refused["detail"],
        format!("Provider session session:capture does not belong to thread {thread_id}.")
    );
}
