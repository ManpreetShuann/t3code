use serde_json::{Map, Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    first_send::{FirstSendIds, FirstSendPlan, plan_first_send},
    ids::{IdAllocator, Timestamp},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

const NOW: &str = "2026-12-06T19:00:00.000Z";

fn plan(
    template: &Value,
    model: &Map<String, Value>,
    ids: &mut IdAllocator,
) -> Result<FirstSendPlan, t3_native_server::services::orch_engine::errors::Invalid> {
    let command = ServerCommand::decode_client(&json!({
        "type":"message.dispatch","commandId":"cmd","threadId":"thread","messageId":"prompt:x y",
        "text":"Hello fixture","createdBy":"user","creationSource":"mobile","attachments":[],
        "dispatchMode":{"type":"start_immediately"}
    }))
    .unwrap();
    let dispatch =
        bind_ordinary_text_dispatch(&command, &"thread".into(), &"prompt:x y".into()).unwrap();
    plan_first_send(
        &dispatch,
        FirstSendIds {
            run: &"run".into(),
            attempt: &"attempt".into(),
            root: &"root".into(),
            provider_thread: &"provider-thread".into(),
            checkpoint_scope: &"checkpoint-scope".into(),
            instance: &"acp-fixture".into(),
        },
        template,
        model,
        &Timestamp::new(NOW),
        ids,
    )
}

fn template() -> Value {
    json!({
        "id":"provider-thread","appThreadId":"thread","providerSessionId":"session",
        "providerInstanceId":"acp-fixture","driver":"acp","status":"idle",
        "nativeThreadRef":{"driver":"acp","nativeId":"fixture-only","strength":"strong"},
        "ownerNodeId":null,"forkedFrom":null,"nativeConversationHeadRef":null,
        "firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"pendingBackgroundTasks":[],
        "createdAt":NOW,"updatedAt":NOW,"contextUsage":null
    })
}

fn model() -> Map<String, Value> {
    json!({"instanceId":"acp-fixture","model":"fixture-model"})
        .as_object()
        .unwrap()
        .clone()
}

#[test]
fn first_message_plans_exact_event_order_initial_links_and_outbox_request() {
    let mut ids = IdAllocator::seeded((0..7).map(|index| format!("event-{index}")));
    let planned = plan(&template(), &model(), &mut ids).unwrap();
    assert_eq!(ids.issued(), 7);
    assert_eq!(
        planned
            .events
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "provider-thread.updated",
            "run.created",
            "run-attempt.created",
            "node.updated",
            "checkpoint-scope.created",
            "message.updated",
            "turn-item.updated"
        ]
    );
    assert_eq!(planned.events[0].base.driver.as_deref(), Some("acp"));
    assert!(planned.events[0].base.run_id.is_none());
    assert!(planned.events[0].base.node_id.is_none());
    assert_eq!(planned.events[0].payload["status"], "not_loaded");
    assert_eq!(planned.events[0].payload["providerSessionId"], "session");
    assert!(planned.events[0].payload["nativeThreadRef"].is_null());
    for (index, event) in planned.events.iter().enumerate() {
        assert_eq!(event.base.id.as_str(), format!("event-{index}"));
        assert_eq!(event.thread_id().as_str(), "thread");
        assert_eq!(
            event.base.provider_instance_id.as_ref().unwrap().as_str(),
            "acp-fixture"
        );
        assert_eq!(event.base.occurred_at.as_str(), NOW);
        assert!(event.base.raw_event_id.is_none());
        if index > 0 {
            assert!(event.base.driver.is_none());
            assert_eq!(event.base.run_id.as_ref().unwrap().as_str(), "run");
            assert_eq!(event.base.node_id.as_ref().unwrap().as_str(), "root");
        }
    }
    assert_eq!(planned.events[1].payload["status"], "starting");
    assert_eq!(planned.events[2].payload["status"], "pending");
    assert_eq!(
        planned.events[3].payload["checkpointScopeId"],
        "checkpoint-scope"
    );
    assert_eq!(planned.events[4].payload["cwd"], "/fixture-not-executed");
    assert_eq!(planned.events[5].payload["text"], "Hello fixture");
    assert_eq!(
        planned.events[6].payload["id"],
        "turn-item:message:prompt%3Ax%20y"
    );
    assert_eq!(planned.events[6].payload["ordinal"], 1);
    assert_eq!(planned.events[6].payload["creationSource"], "mobile");
    assert_eq!(
        planned.effect.id.as_str(),
        "effect:cmd:provider-turn.start:run"
    );
    assert_eq!(planned.effect.command_id.as_str(), "cmd");
    assert_eq!(planned.effect.thread_id.as_str(), "thread");
    assert_eq!(
        planned.effect.request.to_wire(),
        json!({"type":"provider-turn.start","runId":"run"})
    );
    assert!(planned.effect.available_at.is_none());
}

#[test]
fn malformed_or_foreign_template_and_model_do_not_consume_ids() {
    let mut ids = IdAllocator::seeded(["never"]);
    for (key, value) in [
        ("driver", json!("codex")),
        ("appThreadId", json!("another-thread")),
        (
            "nativeThreadRef",
            json!({"driver":"acp","nativeId":"fixture-only","strength":"weak"}),
        ),
        ("pendingBackgroundTasks", json!(["pending"])),
        ("createdAt", json!("2027-12-06T19:00:00.000Z")),
    ] {
        let mut changed = template();
        changed[key] = value;
        assert!(plan(&changed, &model(), &mut ids).is_err());
    }
    let mut changed_model = model();
    changed_model.insert("instanceId".into(), json!("other-instance"));
    assert!(plan(&template(), &changed_model, &mut ids).is_err());
    assert_eq!(ids.issued(), 0);
}
