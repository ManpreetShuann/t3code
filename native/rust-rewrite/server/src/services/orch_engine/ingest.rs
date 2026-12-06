//! Pure normalization of narrow assistant-text and completed-terminal subsets.
//!
//! The pinned ProviderEventIngestor maps conversation messages directly and
//! strips special tool/file payloads from turn items. We only accept plain
//! assistant messages and assistant-message items, so no such rewrite is
//! needed here. The caller supplies a trusted session/run binding and provider
//! identity; validation and normalization do not write or activate anything.

use serde_json::{Map, Value};

use super::errors::{Decoded, Invalid};
use super::event::{DomainEvent, EventBase, EventKind};
use super::ids::{
    EventId, NodeId, ProviderInstanceId, ProviderThreadId, ProviderTurnId, RawEventId, RunId,
    ThreadId, Timestamp,
};
use super::provider::AdapterEvent;

/// An already resolved active provider binding. Do not construct this from
/// the event body; the caller is responsible for session and run freshness.
pub struct TextBinding<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub node: &'a NodeId,
    pub driver: &'a str,
    pub instance: &'a ProviderInstanceId,
    pub provider_thread: Option<&'a ProviderThreadId>,
    pub provider_turn: Option<&'a ProviderTurnId>,
}

pub fn normalize_assistant_text(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    event_id: EventId,
    raw_event_id: Option<RawEventId>,
    now: Timestamp,
) -> Decoded<DomainEvent> {
    if source != binding.instance
        || event.str_field("driver") != Some(binding.driver)
        || !slug(binding.driver)
        || !slug(source.as_str())
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            event_id.as_str(),
        ]
        .into_iter()
        .all(entity)
        || raw_event_id.as_ref().is_some_and(|id| !entity(id.as_str()))
        || !date(now.as_str())
    {
        return Err(invalid("invalid assistant-text event binding"));
    }
    let (record_key, output_kind) = match event.kind.as_str() {
        "message.updated" => ("message", "message.updated"),
        "turn_item.updated" => ("turnItem", "turn-item.updated"),
        _ => return Err(invalid("unsupported assistant-text adapter event")),
    };
    let record = event
        .field(record_key)
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("invalid assistant-text event record"))?;
    if event.body.len() != 2
        || string(record, "threadId") != Some(binding.thread.as_str())
        || string(record, "runId") != Some(binding.run.as_str())
        || string(record, "nodeId") != Some(binding.node.as_str())
        || !string(record, "id").is_some_and(entity)
        || string(record, "text").is_none()
        || !record.get("streaming").is_some_and(Value::is_boolean)
        || !string(record, "updatedAt").is_some_and(date)
    {
        return Err(invalid("invalid or unscoped assistant-text record"));
    }
    let valid = if record_key == "message" {
        const ALLOWED: &[&str] = &[
            "id",
            "threadId",
            "runId",
            "nodeId",
            "role",
            "text",
            "attachments",
            "streaming",
            "createdAt",
            "updatedAt",
        ];
        fields_allowed(record, ALLOWED)
            && string(record, "role") == Some("assistant")
            && record.get("attachments").is_some_and(empty_array)
            && string(record, "createdAt").is_some_and(date)
    } else {
        plain_assistant_item(record, &binding)
    };
    if !valid {
        return Err(invalid("unsupported or malformed assistant-text record"));
    }
    let mut base = EventBase::server(event_id, binding.thread.clone(), now)
        .with_run(binding.run.clone())
        .with_node(binding.node.clone())
        .with_provider(binding.driver, source.clone());
    base.raw_event_id = raw_event_id;
    let kind = EventKind::parse(output_kind)
        .ok_or_else(|| invalid("assistant-text output event kind is not registered"))?;
    Ok(DomainEvent::new(base, kind, Value::Object(record.clone())))
}

/// Counts from the authoritative pending-native-input projection for this
/// exact thread and provider turn. The success-only slice cannot dismiss
/// pending requests, their nodes, or their turn items.
pub struct PendingNativeInputCounts {
    pub requests: usize,
    pub nodes: usize,
    pub turn_items: usize,
}

/// Validate the ordinary successful root-terminal branch of the pinned
/// ProviderEventIngestor. With no pending native inputs it normalizes to an
/// empty event batch. This is not the separate run/attempt/provider settlement.
/// The caller must establish that the binding owns the currently active root
/// attempt and that the counts come from the same guarded state.
pub fn normalize_completed_root_terminal(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    expected_run_ordinal: i64,
    pending: PendingNativeInputCounts,
) -> Decoded<Vec<DomainEvent>> {
    const ALLOWED: &[&str] = &[
        "driver",
        "providerThreadId",
        "providerTurnId",
        "runOrdinal",
        "status",
        "failure",
        "reason",
        "threadDisposition",
        "retainedRuntimeRequestIds",
    ];
    let provider_thread = binding.provider_thread.map(|id| id.as_str());
    let provider_turn = binding.provider_turn.map(|id| id.as_str());
    if source != binding.instance
        || event.str_field("driver") != Some(binding.driver)
        || !slug(binding.driver)
        || !slug(source.as_str())
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
        ]
        .into_iter()
        .all(entity)
        || !provider_thread.is_some_and(entity)
        || !provider_turn.is_some_and(entity)
        || event.str_field("providerThreadId") != provider_thread
        || event.str_field("providerTurnId") != provider_turn
        || !(1..=9_007_199_254_740_991).contains(&expected_run_ordinal)
        || event.field("runOrdinal").and_then(Value::as_i64) != Some(expected_run_ordinal)
    {
        return Err(invalid("terminal event does not match the bound root turn"));
    }
    if event.kind.as_str() != "turn.terminal"
        || event.str_field("status") != Some("completed")
        || !event.body.get("failure").is_some_and(Value::is_null)
        || event.str_field("threadDisposition") != Some("reusable")
        || !fields_allowed(&event.body, ALLOWED)
        || event
            .body
            .get("reason")
            .is_some_and(|value| !value.is_string())
        || event
            .body
            .get("retainedRuntimeRequestIds")
            .is_some_and(|value| !empty_array(value))
    {
        return Err(invalid("unsupported or malformed completed root terminal"));
    }
    if pending.requests != 0 || pending.nodes != 0 || pending.turn_items != 0 {
        return Err(invalid(
            "completed root terminal needs native-input dismissal",
        ));
    }
    Ok(Vec::new())
}

fn plain_assistant_item(record: &Map<String, Value>, binding: &TextBinding<'_>) -> bool {
    const ALLOWED: &[&str] = &[
        "id",
        "threadId",
        "runId",
        "nodeId",
        "providerThreadId",
        "providerTurnId",
        "nativeItemRef",
        "parentItemId",
        "ordinal",
        "status",
        "title",
        "startedAt",
        "completedAt",
        "updatedAt",
        "type",
        "phase",
        "messageId",
        "text",
        "attachments",
        "streaming",
    ];
    fields_allowed(record, ALLOWED)
        && string(record, "type") == Some("assistant_message")
        && matches_bound_id(record.get("providerThreadId"), binding.provider_thread.map(|id| id.as_str()))
        && matches_bound_id(record.get("providerTurnId"), binding.provider_turn.map(|id| id.as_str()))
        // Refs and child items have additional semantics outside this lane.
        && record.get("nativeItemRef").is_some_and(Value::is_null)
        && record.get("parentItemId").is_some_and(Value::is_null)
        && record.get("ordinal").and_then(Value::as_u64).is_some_and(|v| v <= 9_007_199_254_740_991)
        && matches!(
            string(record, "status"),
            Some("idle" | "pending" | "running" | "waiting" | "completed" | "failed" | "cancelled" | "interrupted")
        )
        && record.get("title").is_some_and(|v| v.is_null() || v.is_string())
        && ["startedAt", "completedAt"].into_iter().all(|key| {
            record.get(key).is_some_and(|v| v.is_null() || v.as_str().is_some_and(date))
        })
        && string(record, "messageId").is_some_and(entity)
        && record.get("phase").is_none_or(|v| matches!(v.as_str(), Some("commentary" | "partial_answer" | "final_answer")))
        && record.get("attachments").is_none_or(empty_array)
}

fn matches_bound_id(value: Option<&Value>, expected: Option<&str>) -> bool {
    match expected {
        Some(expected) => entity(expected) && value.and_then(Value::as_str) == Some(expected),
        None => value.is_some_and(Value::is_null),
    }
}

fn fields_allowed(record: &Map<String, Value>, allowed: &[&str]) -> bool {
    record.keys().all(|key| allowed.contains(&key.as_str()))
}

fn string<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn slug(value: &str) -> bool {
    value.len() <= 64
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn entity(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

fn date(value: &str) -> bool {
    value.ends_with('Z') && value.parse::<jiff::Timestamp>().is_ok()
}

fn invalid(message: &str) -> Invalid {
    Invalid(message.to_owned())
}
