//! Plan a scoped first ordinary ACP text dispatch. The SQL caller must
//! independently establish that the scoped thread is a pristine root and
//! atomically apply this batch and its outbox effect. No provider is called here.

use serde_json::{Map, Value, json};

use super::{
    effect::{EffectRequest, PendingEffect},
    errors::Invalid,
    event::{DomainEvent, EventBase, EventKind},
    ids::{
        CheckpointScopeId, EffectId, IdAllocator, NodeId, ProviderInstanceId, ProviderThreadId,
        RunAttemptId, RunId, Timestamp,
    },
    ordinary_text_dispatch::OrdinaryTextDispatch,
};

#[derive(Clone, Copy)]
pub struct FirstSendIds<'a> {
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root: &'a NodeId,
    pub provider_thread: &'a ProviderThreadId,
    pub checkpoint_scope: &'a CheckpointScopeId,
    pub instance: &'a ProviderInstanceId,
}

pub struct FirstSendPlan {
    pub events: Vec<DomainEvent>,
    pub effect: PendingEffect,
}

pub(super) const FIXTURE_CWD: &str = "/fixture-not-executed";

pub fn plan_first_send(
    dispatch: &OrdinaryTextDispatch<'_>,
    target: FirstSendIds<'_>,
    provider_template: &Value,
    model: &Map<String, Value>,
    now: &Timestamp,
    event_ids: &mut IdAllocator,
) -> Result<FirstSendPlan, Invalid> {
    plan_first_send_in_cwd(
        dispatch,
        target,
        provider_template,
        model,
        now,
        event_ids,
        FIXTURE_CWD,
    )
}

/// The caller must bind the spelling to its trusted opened ACP session.
/// This only records the path and never opens it.
pub(super) fn plan_first_send_in_cwd(
    dispatch: &OrdinaryTextDispatch<'_>,
    target: FirstSendIds<'_>,
    provider_template: &Value,
    model: &Map<String, Value>,
    now: &Timestamp,
    event_ids: &mut IdAllocator,
    cwd: &str,
) -> Result<FirstSendPlan, Invalid> {
    const TAGS: [&str; 7] = [
        "provider-thread.updated",
        "run.created",
        "run-attempt.created",
        "node.updated",
        "checkpoint-scope.created",
        "message.updated",
        "turn-item.updated",
    ];

    let thread = dispatch.thread_id();
    let message = dispatch.message_id();
    let source = dispatch.source().as_str();
    let FirstSendIds {
        run,
        attempt,
        root,
        provider_thread,
        checkpoint_scope,
        instance,
    } = target;
    let clock = timestamp(now.as_str()).ok_or_else(refused)?;
    let session = provider_template["providerSessionId"]
        .as_str()
        .filter(|value| canonical_id(value))
        .ok_or_else(refused)?;
    if !canonical_id(cwd)
        || (cwd != FIXTURE_CWD && !std::path::Path::new(cwd).is_absolute())
        || ![
            run.as_str(),
            attempt.as_str(),
            root.as_str(),
            provider_thread.as_str(),
            checkpoint_scope.as_str(),
            instance.as_str(),
        ]
        .into_iter()
        .all(canonical_id)
        || model.len() != 2
        || model.get("instanceId").and_then(Value::as_str) != Some(instance.as_str())
        || !model
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(canonical_id)
        || ![
            ("id", provider_thread.as_str()),
            ("appThreadId", thread.as_str()),
            ("providerInstanceId", instance.as_str()),
            ("driver", "acp"),
            ("status", "idle"),
        ]
        .into_iter()
        .all(|(key, value)| provider_template[key].as_str() == Some(value))
        || !clean_template(provider_template, clock)
    {
        return Err(refused());
    }

    let kinds = TAGS
        .into_iter()
        .map(|tag| EventKind::parse(tag).ok_or_else(refused))
        .collect::<Result<Vec<_>, _>>()?;
    let request = EffectRequest::decode(&json!({"type":"provider-turn.start","runId":run}))?;
    let effect = PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:provider-turn.start:{run}",
            dispatch.command_id()
        )),
        command_id: dispatch.command_id().clone(),
        thread_id: thread.clone(),
        request,
        available_at: None,
    };
    let records = [
        json!({
            "id":provider_thread,"driver":"acp","providerInstanceId":instance,
            "providerSessionId":session,"appThreadId":thread,"ownerNodeId":null,
            "nativeThreadRef":null,"nativeConversationHeadRef":null,"status":"not_loaded",
            "firstRunOrdinal":1,"lastRunOrdinal":1,"handoffIds":[],"forkedFrom":null,
            "pendingBackgroundTasks":[],"contextUsage":null,"createdAt":now,"updatedAt":now
        }),
        json!({
            "id":run,"threadId":thread,"ordinal":1,"providerInstanceId":instance,
            "modelSelection":model,"providerThreadId":provider_thread,"userMessageId":message,
            "rootNodeId":root,"activeAttemptId":attempt,"status":"starting","queuePosition":null,
            "requestedAt":now,"startedAt":null,"completedAt":null,"checkpointId":null,
            "contextHandoffId":null
        }),
        json!({
            "id":attempt,"runId":run,"attemptOrdinal":1,"rootNodeId":root,
            "providerInstanceId":instance,"providerThreadId":provider_thread,"providerTurnId":null,
            "reason":"initial","status":"pending","startedAt":null,"completedAt":null
        }),
        json!({
            "id":root,"threadId":thread,"runId":run,"parentNodeId":null,"rootNodeId":root,
            "kind":"root_turn","status":"pending","countsForRun":true,
            "providerThreadId":provider_thread,"providerTurnId":null,"nativeItemRef":null,
            "runtimeRequestId":null,"checkpointScopeId":checkpoint_scope,
            "startedAt":null,"completedAt":null
        }),
        json!({
            "id":checkpoint_scope,"threadId":thread,"runId":run,"nodeId":root,
            "parentScopeId":null,"providerThreadId":provider_thread,"kind":"root_run",
            "ordinalWithinParent":0,"advancesAppRunCount":true,"cwd":cwd,
            "createdAt":now
        }),
        json!({
            "id":message,"threadId":thread,"runId":run,"nodeId":root,"role":"user",
            "text":dispatch.text(),"attachments":[],"streaming":false,
            "createdBy":"user","creationSource":source,"createdAt":now,"updatedAt":now
        }),
        json!({
            "id":user_turn_item_id(message.as_str()),"threadId":thread,"runId":run,"nodeId":root,
            "providerThreadId":provider_thread,"providerTurnId":null,"nativeItemRef":null,
            "parentItemId":null,"ordinal":1,"status":"completed","title":null,"startedAt":now,
            "completedAt":now,"updatedAt":now,"type":"user_message","messageId":message,
            "inputIntent":"turn_start","text":dispatch.text(),"attachments":[],"createdBy":"user",
            "creationSource":source
        }),
    ];
    let events = kinds
        .into_iter()
        .zip(records)
        .enumerate()
        .map(|(index, (kind, record))| {
            let mut base =
                EventBase::server(event_ids.next_event_id(), thread.clone(), now.clone());
            base.provider_instance_id = Some(instance.clone());
            if index == 0 {
                base.driver = Some("acp".into());
            } else {
                base.run_id = Some(run.clone());
                base.node_id = Some(root.clone());
            }
            DomainEvent::new(base, kind, record)
        })
        .collect();
    Ok(FirstSendPlan { events, effect })
}

fn clean_template(provider: &Value, now: jiff::Timestamp) -> bool {
    let native = &provider["nativeThreadRef"];
    [
        "ownerNodeId",
        "nativeConversationHeadRef",
        "forkedFrom",
        "firstRunOrdinal",
        "lastRunOrdinal",
    ]
    .into_iter()
    .all(|key| provider.get(key) == Some(&Value::Null))
        && ["contextUsage", "nativeMetadata", "goal"]
            .into_iter()
            .all(|key| provider.get(key).is_none_or(Value::is_null))
        && provider.get("handoffIds").is_some_and(empty_array)
        && provider
            .get("pendingBackgroundTasks")
            .is_none_or(empty_array)
        && native.as_object().is_some_and(|record| record.len() == 3)
        && native["driver"] == "acp"
        && native["strength"] == "strong"
        && native["nativeId"].as_str().is_some_and(canonical_id)
        && ["createdAt", "updatedAt"].into_iter().all(|key| {
            provider[key]
                .as_str()
                .and_then(timestamp)
                .is_some_and(|value| value <= now)
        })
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn canonical_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn timestamp(value: &str) -> Option<jiff::Timestamp> {
    if value.len() <= 35 && value.ends_with('Z') {
        value.parse().ok()
    } else {
        None
    }
}

/// Match the pinned encodeURIComponent-based user-message item identifier.
fn user_turn_item_id(message_id: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut item = String::from("turn-item:message:");
    for byte in message_id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            item.push(char::from(byte));
        } else {
            item.push('%');
            item.push(char::from(HEX[usize::from(byte >> 4)]));
            item.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    item
}

fn refused() -> Invalid {
    Invalid("first send is outside the ordinary ACP fixture scope".into())
}
