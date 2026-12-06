use serde_json::{Map, Value, json};
use t3_native_server::services::orch_engine::{
    errors::Decoded,
    fake::FakeAdapter,
    ids::{
        NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId,
        ThreadId,
    },
    provider::{AdapterEvent, OpenSessionInput, ProviderAdapter, ProviderSession, TurnInput},
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
};

struct Fixture {
    app: Value,
    target: Value,
    message: Value,
    model: Map<String, Value>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            app: json!({
                "id": "thread-1", "activeProviderThreadId": "provider-thread-1",
                "providerInstanceId":"acp-fixture", "runtimeMode":"approval-required",
                "interactionMode":"default", "worktreePath":null, "archivedAt":null,
                "deletedAt":null, "forkedFrom":null,
            }),
            target: json!({
                "id":"provider-thread-1", "appThreadId":"thread-1", "driver":"acp",
                "providerInstanceId":"acp-fixture", "providerSessionId":"session-1",
                "status":"idle", "ownerNodeId":"node-1", "forkedFrom":null,
                "nativeConversationHeadRef":null, "firstRunOrdinal":null, "lastRunOrdinal":null, "handoffIds":[],
                "nativeThreadRef":{"driver":"acp", "nativeId":"synthetic-native-ref", "strength":"strong"},
            }),
            message: json!({
                "id":"user-message-1", "threadId":"thread-1", "runId":"run-1",
                "nodeId":"node-1", "role":"user", "createdBy":"user", "creationSource":"web",
                "streaming":false, "text":"A synthetic prompt.", "attachments":[],
            }),
            model: Map::from_iter([
                ("instanceId".into(), json!("acp-fixture")),
                ("model".into(), json!("fixture-model")),
            ]),
        }
    }

    fn prepare(
        &self,
        adapter: &dyn ProviderAdapter,
        session: &dyn ProviderSession,
        provider_turn_ordinal: i64,
    ) -> Decoded<TurnInput> {
        prepare_bound_text_turn(
            BoundTextTurn {
                thread: &ThreadId::new("thread-1"),
                session_id: &ProviderSessionId::new("session-1"),
                provider_thread: &ProviderThreadId::new("provider-thread-1"),
                instance: &ProviderInstanceId::new("acp-fixture"),
                driver: "acp",
            },
            adapter,
            session,
            TextTurnRequest {
                run: &RunId::new("run-1"),
                attempt: &RunAttemptId::new("attempt-1"),
                root_node: &NodeId::new("node-1"),
                run_ordinal: 2,
                provider_turn_ordinal,
                app_thread: &self.app,
                provider_thread: &self.target,
                message: &self.message,
                model_selection: &self.model,
            },
        )
    }
}

async fn fake_session(adapter: &FakeAdapter, id: &str) -> std::sync::Arc<dyn ProviderSession> {
    adapter
        .open_session(OpenSessionInput {
            thread_id: "thread-1".into(),
            provider_session_id: id.into(),
            model_selection: Map::new(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn builds_the_pinned_adapter_envelope_then_only_explicit_fake_start_delivers() {
    let fixture = Fixture::new();
    let event = AdapterEvent::decode(&json!({
        "type":"message.updated", "driver":"acp", "message":{"text":"A fixture reply."}
    }))
    .unwrap();
    let adapter = FakeAdapter::new("acp-fixture", "acp").with_script(vec![event.clone()]);
    let calls = adapter.calls();
    let session = fake_session(&adapter, "session-1").await;
    let mut output = session.subscribe();
    let input = fixture.prepare(&adapter, session.as_ref(), 1).unwrap();
    assert_eq!(calls.names(), ["open_session"]);
    assert_eq!(input.thread_id.as_str(), "thread-1");
    assert_eq!(input.run_id.as_str(), "run-1");
    assert_eq!(input.attempt_id.as_str(), "attempt-1");
    assert_eq!(input.root_node_id.as_str(), "node-1");
    assert_eq!((input.run_ordinal, input.provider_turn_ordinal), (2, 1));
    assert_eq!(input.app_thread, fixture.app);
    let mut expected_target = fixture.target.clone();
    expected_target["status"] = json!("active");
    expected_target["firstRunOrdinal"] = json!(2);
    expected_target["lastRunOrdinal"] = json!(2);
    assert_eq!(input.provider_thread, expected_target);
    assert_eq!(fixture.target["status"], "idle");
    assert!(fixture.target["firstRunOrdinal"].is_null());
    assert!(fixture.target["lastRunOrdinal"].is_null());
    assert_eq!(input.model_selection, fixture.model);
    assert_eq!(
        input.message,
        json!({
            "messageId":"user-message-1","text":"A synthetic prompt.","attachments":[],
            "createdBy":"user","creationSource":"web"
        })
    );
    assert_eq!(
        json!(input.runtime_policy),
        json!({
            "runtimeMode":"approval-required","interactionMode":"default","cwd":null
        })
    );
    assert_eq!(json!(input.rest), json!({"nativeThreadHasTurns":false}));
    session.start_turn(input).await.unwrap();
    assert_eq!(calls.names(), ["open_session", "start_turn"]);
    assert_eq!(
        calls.calls()[1].arguments,
        json!({"threadId":"thread-1","runId":"run-1"})
    );
    assert_eq!(output.try_recv().unwrap(), event);
    assert!(output.try_recv().is_err());
}

#[tokio::test]
async fn rejects_spoofed_or_malformed_routing_without_starting_any_turn() {
    let adapter = FakeAdapter::new("acp-fixture", "acp");
    let wrong = fake_session(&adapter, "session-2").await;
    assert!(Fixture::new().prepare(&adapter, wrong.as_ref(), 1).is_err());
    let wrong_driver = FakeAdapter::new("acp-fixture", "other");
    let wrong = fake_session(&wrong_driver, "session-1").await;
    assert!(Fixture::new().prepare(&adapter, wrong.as_ref(), 1).is_err());
    assert_eq!(wrong_driver.calls().names(), ["open_session"]);
    let wrong_instance = FakeAdapter::new("other-instance", "acp");
    let wrong = fake_session(&wrong_instance, "session-1").await;
    assert!(
        Fixture::new()
            .prepare(&wrong_instance, wrong.as_ref(), 1)
            .is_err()
    );
    assert_eq!(wrong_instance.calls().names(), ["open_session"]);

    let session = fake_session(&adapter, "session-1").await;

    for (section, field, value) in [
        ("app", "id", json!("other-thread")),
        (
            "app",
            "activeProviderThreadId",
            json!("other-provider-thread"),
        ),
        ("app", "runtimeMode", json!("full-access")),
        ("app", "deletedAt", json!("2026-12-01T00:00:00.000Z")),
        ("target", "providerSessionId", json!("other-session")),
        ("target", "providerInstanceId", json!("other-instance")),
        (
            "target",
            "nativeThreadRef",
            json!({"driver":"other","nativeId":"synthetic","strength":"strong"}),
        ),
        ("target", "firstRunOrdinal", json!(1)),
        ("target", "lastRunOrdinal", json!(1)),
        ("target", "ownerNodeId", json!("other-node")),
        ("prompt", "runId", json!("other-run")),
        ("prompt", "nodeId", json!("other-node")),
        ("prompt", "attachments", json!([{"type":"image"}])),
        ("prompt", "text", json!("  ")),
        ("prompt", "notification", json!(true)),
        ("prompt", "creationSource", json!("mcp")),
    ] {
        let mut fixture = Fixture::new();
        let record = match section {
            "app" => &mut fixture.app,
            "target" => &mut fixture.target,
            _ => &mut fixture.message,
        };
        record[field] = value;
        assert!(
            fixture.prepare(&adapter, session.as_ref(), 1).is_err(),
            "{section}/{field}"
        );
    }
    let mut fixture = Fixture::new();
    fixture
        .model
        .insert("instanceId".into(), json!("other-instance"));
    assert!(fixture.prepare(&adapter, session.as_ref(), 1).is_err());
    assert!(
        Fixture::new()
            .prepare(&adapter, session.as_ref(), 2)
            .is_err()
    );
    assert_eq!(adapter.calls().names(), ["open_session", "open_session"]);
}
