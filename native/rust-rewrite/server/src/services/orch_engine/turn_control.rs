//! Bound ordinary Stop for one live root provider turn.
//!
//! ProviderTurnControlService.ts loads the execution target and forwards its
//! providerThread/providerTurnId with requestRuntimeRestart=true. This
//! standard helper only manufactures that envelope. Unlike the original full path, it
//! refuses settled turns (which may still own background work), replacement
//! sessions, and native subagent operations. The caller must resolve the
//! current adapter and its exact live session, and fence the projection
//! before delivering; the helpers only read adapter identity and never release anything.

use serde_json::{Map, Value};

use crate::acp_provider_adapter::AcpProviderAdapter;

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
    prepare_interrupt(binding, adapter, records, InterruptMode::NativeRestart)
}

/// Prepares an explicit no-restart cancellation for the injected text-only
/// ACP adapter. ACP identifies the live session but does not supply a native
/// turn ID; the adapter's live worker checks the exact app turn at delivery.
/// This is not a fallback for providers that promise runtime restart.
pub fn prepare_bound_acp_wire_interrupt(
    binding: BoundInterrupt<'_>,
    adapter: &AcpProviderAdapter,
    records: InterruptRecords<'_>,
) -> Decoded<InterruptInput> {
    prepare_interrupt(binding, adapter, records, InterruptMode::AcpWireCancel)
}

enum InterruptMode {
    NativeRestart,
    AcpWireCancel,
}

fn prepare_interrupt(
    binding: BoundInterrupt<'_>,
    adapter: &dyn ProviderAdapter,
    records: InterruptRecords<'_>,
    mode: InterruptMode,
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
    let rest = match mode {
        InterruptMode::NativeRestart => {
            if turn
                .get("nativeThreadRef")
                .is_some_and(|recorded| recorded != native_thread)
                || !turn
                    .get("nativeTurnRef")
                    .is_some_and(|reference| strong_native_ref(reference, binding.driver))
            {
                return Err(invalid("turn has no matching supported native reference"));
            }
            Map::from_iter([("requestRuntimeRestart".into(), Value::Bool(true))])
        }
        InterruptMode::AcpWireCancel => {
            if turn.get("nativeThreadRef") != Some(native_thread)
                || !is_null(turn, "nativeTurnRef")
                || !is_null(target, "ownerNodeId")
            {
                return Err(invalid("turn has no matching ACP wire binding"));
            }
            Map::new()
        }
    };
    Ok(InterruptInput {
        provider_thread: target.clone(),
        provider_turn_id: binding.provider_turn.clone(),
        rest,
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

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::DuplexStream;

    use super::*;
    use crate::acp_transport::ProtocolGeneration;

    #[test]
    fn wire_cancel_requires_explicit_null_and_matching_strong_thread_without_restart() {
        let thread = ThreadId::new("app-thread");
        let provider_thread = ProviderThreadId::new("provider-thread");
        let provider_turn = ProviderTurnId::new("app-turn");
        let session = ProviderSessionId::new("app-session");
        let instance = ProviderInstanceId::new("isolated-acp");
        let attempt = RunAttemptId::new("attempt");
        let root = NodeId::new("root");
        let adapter = AcpProviderAdapter::new(
            instance.clone(),
            "text",
            ProtocolGeneration::V1,
            || -> super::super::provider::Adapted<DuplexStream> {
                panic!("preparing cancellation must not open an ACP stream")
            },
        )
        .unwrap();
        let binding = || BoundInterrupt {
            thread: &thread,
            provider_thread: &provider_thread,
            provider_turn: &provider_turn,
            session_id: &session,
            instance: &instance,
            driver: "acp",
            attempt: &attempt,
            root_node: &root,
        };
        let app = json!({
            "id":"app-thread", "activeProviderThreadId":"provider-thread",
            "providerInstanceId":"isolated-acp", "archivedAt":null, "deletedAt":null
        });
        let native_ref = json!({"driver":"acp","nativeId":"wire-session","strength":"strong"});
        let target = json!({
            "id":"provider-thread", "appThreadId":"app-thread",
            "providerInstanceId":"isolated-acp", "driver":"acp",
            "providerSessionId":"app-session", "status":"active", "ownerNodeId":null,
            "pendingBackgroundTasks":[], "nativeThreadRef":native_ref
        });
        let live = json!({
            "id":"app-session", "providerInstanceId":"isolated-acp","driver":"acp","status":"ready"
        });
        let wire_turn = json!({
            "id":"app-turn","providerThreadId":"provider-thread","runAttemptId":"attempt",
            "nodeId":"root","status":"running","startedAt":"2026-12-07T06:01:00.000Z",
            "completedAt":null,"nativeTurnRef":null,"nativeThreadRef":native_ref
        });
        let wire_cancel = |turn: &Value| {
            prepare_bound_acp_wire_interrupt(
                binding(),
                &adapter,
                InterruptRecords {
                    app_thread: &app,
                    provider_thread: &target,
                    provider_turn: turn,
                    live_session: &live,
                },
            )
        };
        let standard_stop = |turn: &Value| {
            prepare_bound_interrupt(
                binding(),
                &adapter,
                InterruptRecords {
                    app_thread: &app,
                    provider_thread: &target,
                    provider_turn: turn,
                    live_session: &live,
                },
            )
        };
        let wire = wire_cancel(&wire_turn).unwrap();
        assert_eq!(wire.provider_turn_id, provider_turn);
        assert_eq!(wire.provider_thread, target);
        assert!(wire.rest.is_empty());
        assert!(standard_stop(&wire_turn).is_err());

        let mut missing_turn = wire_turn.clone();
        missing_turn
            .as_object_mut()
            .unwrap()
            .remove("nativeTurnRef");
        let mut missing_thread = wire_turn.clone();
        missing_thread
            .as_object_mut()
            .unwrap()
            .remove("nativeThreadRef");
        let mut different_thread = wire_turn.clone();
        different_thread["nativeThreadRef"]["nativeId"] = json!("other-session");
        let mut different_attempt = wire_turn.clone();
        different_attempt["runAttemptId"] = json!("other-attempt");
        let mut native_turn = wire_turn;
        native_turn["nativeTurnRef"] =
            json!({"driver":"acp","nativeId":"wire-turn","strength":"strong"});
        for rejected in [
            missing_turn,
            missing_thread,
            different_thread,
            different_attempt,
            native_turn.clone(),
        ] {
            assert!(wire_cancel(&rejected).is_err());
        }
        let standard = standard_stop(&native_turn).unwrap();
        assert_eq!(standard.rest.len(), 1);
        assert_eq!(standard.rest["requestRuntimeRestart"], Value::Bool(true));
    }
}
