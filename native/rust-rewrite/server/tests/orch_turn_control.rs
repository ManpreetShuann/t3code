use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    errors::Decoded,
    fake::FakeAdapter,
    ids::{
        NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, ProviderTurnId,
        RunAttemptId, ThreadId,
    },
    provider::InterruptInput,
    turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_interrupt},
};

struct Fixture {
    app: Value,
    thread: Value,
    turn: Value,
    session: Value,
}

impl Fixture {
    fn new() -> Self {
        let native_thread =
            json!({"driver":"acp","nativeId":"native-thread-1","strength":"strong"});
        Self {
            app: json!({
                "id":"thread-1","activeProviderThreadId":"provider-thread-1",
                "providerInstanceId":"acp-fixture","archivedAt":null,"deletedAt":null,
            }),
            thread: json!({
                "id":"provider-thread-1","appThreadId":"thread-1","driver":"acp",
                "providerInstanceId":"acp-fixture","providerSessionId":"session-1",
                "status":"active","ownerNodeId":"node-1","nativeThreadRef":native_thread,
                "pendingBackgroundTasks":[],
            }),
            turn: json!({
                "id":"turn-1","providerThreadId":"provider-thread-1",
                "runAttemptId":"attempt-1","nodeId":"node-1","status":"running",
                "startedAt":"2026-12-06T19:00:00Z","completedAt":null,
                "nativeThreadRef":native_thread,
                "nativeTurnRef":{"driver":"acp","nativeId":"native-turn-1","strength":"strong"},
            }),
            session: json!({
                "id":"session-1","driver":"acp",
                "providerInstanceId":"acp-fixture","status":"ready",
            }),
        }
    }

    fn prepare(&self, adapter: &FakeAdapter) -> Decoded<InterruptInput> {
        prepare_bound_interrupt(
            BoundInterrupt {
                thread: &ThreadId::new("thread-1"),
                provider_thread: &ProviderThreadId::new("provider-thread-1"),
                provider_turn: &ProviderTurnId::new("turn-1"),
                session_id: &ProviderSessionId::new("session-1"),
                instance: &ProviderInstanceId::new("acp-fixture"),
                driver: "acp",
                attempt: &RunAttemptId::new("attempt-1"),
                root_node: &NodeId::new("node-1"),
            },
            adapter,
            InterruptRecords {
                app_thread: &self.app,
                provider_thread: &self.thread,
                provider_turn: &self.turn,
                live_session: &self.session,
            },
        )
    }
}

#[test]
fn creates_only_the_original_interrupt_envelope_without_calling_fake() {
    let fixture = Fixture::new();
    let adapter = FakeAdapter::new("acp-fixture", "acp");
    let prepared = fixture.prepare(&adapter).unwrap();
    assert_eq!(prepared.provider_thread, fixture.thread);
    assert_eq!(prepared.provider_turn_id.as_str(), "turn-1");
    assert_eq!(json!(prepared.rest), json!({"requestRuntimeRestart":true}));
    assert!(adapter.calls().names().is_empty());
}

#[test]
fn rejects_every_provenance_link_remap() {
    let adapter = FakeAdapter::new("acp-fixture", "acp");
    assert!(
        Fixture::new()
            .prepare(&FakeAdapter::new("other", "acp"))
            .is_err()
    );
    assert!(
        Fixture::new()
            .prepare(&FakeAdapter::new("acp-fixture", "other"))
            .is_err()
    );
    for (record, key) in [
        ("app", "id"),
        ("app", "activeProviderThreadId"),
        ("app", "providerInstanceId"),
        ("thread", "id"),
        ("thread", "appThreadId"),
        ("thread", "providerInstanceId"),
        ("thread", "driver"),
        ("thread", "providerSessionId"),
        ("thread", "ownerNodeId"),
        ("turn", "id"),
        ("turn", "providerThreadId"),
        ("turn", "nodeId"),
        ("turn", "runAttemptId"),
        ("session", "id"),
        ("session", "driver"),
        ("session", "providerInstanceId"),
    ] {
        let mut fixture = Fixture::new();
        let target = match record {
            "app" => &mut fixture.app,
            "thread" => &mut fixture.thread,
            "turn" => &mut fixture.turn,
            "session" => &mut fixture.session,
            _ => unreachable!(),
        };
        target[key] = json!("wrong");
        assert!(fixture.prepare(&adapter).is_err(), "{record}.{key}");
    }
    assert!(adapter.calls().names().is_empty());
}

#[test]
fn refuses_settled_inactive_and_unsupported_native_work() {
    let adapter = FakeAdapter::new("acp-fixture", "acp");
    let mut fixture = Fixture::new();
    for status in ["pending", "completed", "interrupted", "failed", "cancelled"] {
        fixture.turn["status"] = json!(status);
        assert!(fixture.prepare(&adapter).is_err(), "{status}");
    }
    for (record, key, value) in [
        ("app", "archivedAt", json!("2026-12-06T19:00:00Z")),
        ("app", "deletedAt", json!("2026-12-06T19:00:00Z")),
        ("session", "status", json!("stopped")),
        ("thread", "status", json!("idle")),
        (
            "thread",
            "pendingBackgroundTasks",
            json!([{"id":"subtask"}]),
        ),
        ("turn", "completedAt", json!("2026-12-06T19:00:00Z")),
        ("turn", "startedAt", Value::Null),
        ("turn", "promptDropped", json!(true)),
        ("turn", "nativeTurnRef", Value::Null),
        (
            "turn",
            "nativeTurnRef",
            json!({"driver":"acp","nativeId":"weak","strength":"weak"}),
        ),
        (
            "turn",
            "nativeThreadRef",
            json!({"driver":"acp","nativeId":"different","strength":"strong"}),
        ),
    ] {
        let mut fixture = Fixture::new();
        let target = match record {
            "app" => &mut fixture.app,
            "thread" => &mut fixture.thread,
            "turn" => &mut fixture.turn,
            "session" => &mut fixture.session,
            _ => unreachable!(),
        };
        target[key] = value;
        assert!(fixture.prepare(&adapter).is_err(), "{record}.{key}");
    }
    assert!(adapter.calls().names().is_empty());
}
