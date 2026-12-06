//! Composes the new pure turn seam and durable event helpers in a fixture.
//! There is no RPC handler, outbox worker, real binary, or provider credential.

use serde_json::{Map, json};
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        fake::FakeAdapter,
        ids::{
            EventId, NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RawEventId,
            RunAttemptId, RunId, ThreadId, Timestamp,
        },
        ingest::{TextBinding, normalize_assistant_text},
        projector,
        provider::{AdapterEvent, OpenSessionInput, ProviderAdapter},
        store::CommitInput,
        store_read_sqlite::read_command_events,
        store_sqlite::commit_single_thread,
        turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
    },
    orchestration::{db::Store, events::EventStore},
};

const NOW: &str = "2026-12-06T18:00:00Z";

#[tokio::test]
async fn scripted_provider_text_roundtrip_keeps_order_and_reopens() {
    let thread = ThreadId::new("fixture-thread");
    let provider = ProviderInstanceId::new("fixture-acp");
    let session_id = ProviderSessionId::new("fixture-session");
    let provider_thread_id = ProviderThreadId::new("fixture-provider-thread");
    let run = RunId::new("fixture-run");
    let attempt = RunAttemptId::new("fixture-attempt");
    let root = NodeId::new("fixture-node");
    let model: Map<String, _> = json!({"instanceId": provider, "model": "fixture-model"})
        .as_object()
        .unwrap()
        .clone();
    let content = [("Hello", true), ("Hello from the fixture.", false)];
    let adapter = FakeAdapter::new(provider.as_str(), "acp").with_script(
        content
            .iter()
            .map(|(text, streaming)| {
                AdapterEvent::decode(&json!({
                    "type":"message.updated", "driver":"acp",
                    "message":{
                        "id":"fixture-reply","threadId":thread,"runId":run,"nodeId":root,
                        "role":"assistant","text":text,"attachments":[],"streaming":streaming,
                        "createdAt":NOW,"updatedAt":NOW
                    }
                }))
                .unwrap()
            })
            .collect(),
    );
    let calls = adapter.calls();
    let session = adapter
        .open_session(OpenSessionInput {
            thread_id: thread.clone(),
            provider_session_id: session_id.clone(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    let command = ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":"fixture-send","threadId":thread,
        "messageId":"fixture-prompt","text":"Say hello","createdBy":"user","creationSource":"web",
        "attachments":[],"dispatchMode":{"type":"start_immediately"}
    }))
    .unwrap();
    let app_thread = json!({"id":thread,"archivedAt":null,"deletedAt":null,
        "activeProviderThreadId":provider_thread_id,"providerInstanceId":provider,
        "runtimeMode":"approval-required","interactionMode":"default","worktreePath":null,"forkedFrom":null});
    let provider_thread = json!({
        "id":provider_thread_id,"appThreadId":thread,"providerSessionId":session_id,
        "providerInstanceId":provider,"driver":"acp","status":"idle",
        "nativeThreadRef":{"driver":"acp","nativeId":"fixture-native","strength":"strong"},
        "ownerNodeId":null,"forkedFrom":null,"nativeConversationHeadRef":null,
        "firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[]
    });
    let prompt = json!({"id":"fixture-prompt","threadId":thread,"runId":run,"nodeId":root,
        "role":"user","text":"Say hello","attachments":[],"streaming":false,
        "createdBy":"user","creationSource":"web","createdAt":NOW,"updatedAt":NOW});
    let turn = prepare_bound_text_turn(
        BoundTextTurn {
            thread: &thread,
            session_id: &session_id,
            provider_thread: &provider_thread_id,
            instance: &provider,
            driver: "acp",
        },
        &adapter,
        session.as_ref(),
        TextTurnRequest {
            run: &run,
            attempt: &attempt,
            root_node: &root,
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            app_thread: &app_thread,
            provider_thread: &provider_thread,
            message: &prompt,
            model_selection: &model,
        },
    )
    .unwrap();
    let mut receiver = session.subscribe();
    session.start_turn(turn).await.unwrap();
    assert_eq!(calls.names(), ["open_session", "start_turn"]);

    let events: Vec<_> = content
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let event = receiver.try_recv().expect("fixture emitted both frames");
            normalize_assistant_text(
                TextBinding {
                    thread: &thread,
                    run: &run,
                    node: &root,
                    driver: "acp",
                    instance: &provider,
                    provider_thread: None,
                    provider_turn: None,
                },
                &provider,
                &event,
                EventId::new(format!("fixture-event-{index}")),
                Some(RawEventId::new(format!("fixture-raw-{index}"))),
                Timestamp::new(NOW),
            )
            .unwrap()
        })
        .collect();
    assert!(receiver.try_recv().is_err());
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let committed = commit_single_thread(
        &db,
        CommitInput {
            command: &command,
            accepted_at: Timestamp::new(NOW),
            events: &events,
            effects: &[],
            cancel_unsettled: None,
        },
        |_, _| Ok(()),
    )
    .unwrap();
    assert!(committed.result.committed);
    drop(db);
    let db = Store::open(dir.path()).unwrap();
    let replay = read_command_events(&EventStore::new(&db), command.command_id()).unwrap();
    assert_eq!(replay, committed.result.stored_events);
    assert_eq!(replay.len(), 2);
    assert!(replay[0].sequence < replay[1].sequence);
    assert_eq!(replay[0].event.payload["streaming"], true);
    assert_eq!(replay[1].event.payload["text"], content[1].0);
    assert_eq!(replay[1].event.payload["streaming"], false);
    let visible = projector::fold(replay);
    assert_eq!(visible.messages.len(), 1);
    assert_eq!(visible.messages[0]["text"], content[1].0);
    assert_eq!(visible.messages[0]["streaming"], false);
}
