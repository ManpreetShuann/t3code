//! Bound ordinary Stop for one live root provider turn.
//!
//! ProviderTurnControlService.ts loads the execution target and forwards its
//! providerThread/providerTurnId with requestRuntimeRestart=true. This
//! helper only manufactures that envelope. Unlike the original full path, it
//! refuses settled turns (which may still own background work), replacement
//! sessions, and native subagent operations. The caller must resolve the
//! current adapter and its exact live session, and fence the projection
//! before delivering; the helper only reads adapter identity and never releases anything.

use serde_json::{Map, Value};

use super::errors::{Decoded, Invalid};
use super::ids::{
    NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, ProviderTurnId, RunAttemptId,
    ThreadId,
};
use super::provider::{InterruptInput, ProviderAdapter, ProviderSessionRecord};

pub struct BoundInterrupt<'a> {
    pub thread: &'a ThreadId,
    pub provider_thread: &'a ProviderThreadId,
    pub provider_turn: &'a ProviderTurnId,
    pub session_id: &'a ProviderSessionId,
    pub instance: &'a ProviderInstanceId,
    pub driver: &'a str,
    pub attempt: &'a RunAttemptId,
    pub root_node: &'a NodeId,
}

pub struct InterruptRecords<'a> {
    pub app_thread: &'a Value,
    pub provider_thread: &'a Value,
    pub provider_turn: &'a Value,
    /// The record of the exact live session resolved from the adapter, not
    /// another persisted projection from before it was released.
    pub live_session: &'a ProviderSessionRecord,
}

/// Validates the resolved active-turn binding and prepares an adapter payload
/// without executing an interrupt. The input records are trusted projections;
/// this does not decode every field of their full wire schemas.
pub fn prepare_bound_interrupt(
    binding: BoundInterrupt<'_>,
    adapter: &dyn ProviderAdapter,
    records: InterruptRecords<'_>,
) -> Decoded<InterruptInput> {
    if ![
        binding.thread.as_str(),
        binding.provider_thread.as_str(),
        binding.provider_turn.as_str(),
        binding.session_id.as_str(),
        binding.instance.as_str(),
        binding.driver,
        binding.attempt.as_str(),
        binding.root_node.as_str(),
    ]
    .into_iter()
    .all(entity)
    {
        return Err(invalid("invalid interrupt binding identity"));
    }
    if adapter.instance_id() != binding.instance || adapter.driver() != binding.driver {
        return Err(invalid("adapter does not match the resolved interrupt"));
    }

    let session = records.live_session;
    if !matches_field(session, "id", binding.session_id.as_str())
        || !matches_field(session, "providerInstanceId", binding.instance.as_str())
        || !matches_field(session, "driver", binding.driver)
        || !matches!(field(session, "status"), Some("ready" | "running"))
    {
        return Err(invalid("session does not match the resolved interrupt"));
    }

    let app = records.app_thread;
    let target = records.provider_thread;
    if !matches_field(app, "id", binding.thread.as_str())
        || !matches_field(
            app,
            "activeProviderThreadId",
            binding.provider_thread.as_str(),
        )
        || !matches_field(app, "providerInstanceId", binding.instance.as_str())
        || !is_null(app, "archivedAt")
        || !is_null(app, "deletedAt")
        || !matches_field(target, "id", binding.provider_thread.as_str())
        || !matches_field(target, "appThreadId", binding.thread.as_str())
        || !matches_field(target, "providerInstanceId", binding.instance.as_str())
        || !matches_field(target, "driver", binding.driver)
        || !matches_field(target, "providerSessionId", binding.session_id.as_str())
        || !matches_field(target, "status", "active")
        || !(is_null(target, "ownerNodeId")
            || matches_field(target, "ownerNodeId", binding.root_node.as_str()))
        || target
            .get("pendingBackgroundTasks")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
    {
        return Err(invalid(
            "provider thread is outside the active interrupt binding",
        ));
    }

    let turn = records.provider_turn;
    if !matches_field(turn, "id", binding.provider_turn.as_str())
        || !matches_field(turn, "providerThreadId", binding.provider_thread.as_str())
        || !matches_field(turn, "runAttemptId", binding.attempt.as_str())
        || !matches_field(turn, "nodeId", binding.root_node.as_str())
        || !matches_field(turn, "status", "running")
        || !field(turn, "startedAt").is_some_and(|value| value.parse::<jiff::Timestamp>().is_ok())
        || !is_null(turn, "completedAt")
        || turn.get("promptDropped").is_some()
    {
        return Err(invalid("turn is not the bound live root turn"));
    }

    let native_thread = target
        .get("nativeThreadRef")
        .filter(|reference| strong_native_ref(reference, binding.driver))
        .ok_or_else(|| invalid("provider thread has no supported native reference"))?;
    if turn
        .get("nativeThreadRef")
        .is_some_and(|recorded| recorded != native_thread)
        || !turn
            .get("nativeTurnRef")
            .is_some_and(|reference| strong_native_ref(reference, binding.driver))
    {
        return Err(invalid("turn has no matching supported native reference"));
    }
    Ok(InterruptInput {
        provider_thread: target.clone(),
        provider_turn_id: binding.provider_turn.clone(),
        rest: Map::from_iter([("requestRuntimeRestart".into(), Value::Bool(true))]),
    })
}

fn strong_native_ref(reference: &Value, driver: &str) -> bool {
    reference
        .as_object()
        .is_some_and(|fields| fields.len() == 3)
        && matches_field(reference, "driver", driver)
        && matches_field(reference, "strength", "strong")
        && field(reference, "nativeId").is_some_and(entity)
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4_096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn is_null(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(Value::is_null)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn matches_field(value: &Value, key: &str, expected: &str) -> bool {
    field(value, key) == Some(expected)
}

fn invalid(message: &str) -> Invalid {
    Invalid(message.to_owned())
}
