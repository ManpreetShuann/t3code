//! Prepare a plain first prompt for an already resolved, root-node session.
//!
//! This deliberately does not open/ensure/resume sessions or run the original
//! start state machine. It is a pure adapter-boundary check for the synthetic
//! path. The caller must resolve and fence the current attempt before using
//! the result; this helper does not persist a claim or call an adapter.

use serde_json::{Map, Value, json};

use super::errors::{Decoded, Invalid};
use super::fake::FakeAdapter;
use super::ids::{
    NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId, ThreadId,
};
use super::project_preview::{PREVIEW_INSTANCE, PREVIEW_MODEL};
use super::provider::{ProviderAdapter, ProviderSession, TurnInput};

pub struct BoundTextTurn<'a> {
    pub thread: &'a ThreadId,
    pub session_id: &'a ProviderSessionId,
    pub provider_thread: &'a ProviderThreadId,
    pub instance: &'a ProviderInstanceId,
    pub driver: &'a str,
}

pub struct TextTurnRequest<'a> {
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root_node: &'a NodeId,
    pub run_ordinal: i64,
    pub provider_turn_ordinal: i64,
    pub app_thread: &'a Value,
    pub provider_thread: &'a Value,
    pub message: &'a Value,
    pub model_selection: &'a Map<String, Value>,
}

/// Mirrors the original simple turn's adapter envelope without its session
/// acquisition, history injection, resume, workspace, or retry behavior.
/// The resolved binding must come from trusted app state, not the prompt.
/// The caller must supply the session obtained from this resolved adapter.
pub fn prepare_bound_text_turn(
    binding: BoundTextTurn<'_>,
    adapter: &dyn ProviderAdapter,
    session: &dyn ProviderSession,
    request: TextTurnRequest<'_>,
) -> Decoded<TurnInput> {
    prepare_text_turn(binding, adapter, session, request, None)
}

/// Prepare exactly the second generated envelope. The caller must prove that
/// the same native session and immediately preceding turn are reusable, then
/// recheck the exact claim before delivering this to the in-process fixture.
pub(in crate::services::orch_engine) fn prepare_bound_generated_continuation_turn(
    binding: BoundTextTurn<'_>,
    adapter: &FakeAdapter,
    session: &dyn ProviderSession,
    request: TextTurnRequest<'_>,
) -> Decoded<TurnInput> {
    if binding.instance.as_str() != PREVIEW_INSTANCE
        || binding.driver != "acp"
        || binding.provider_thread.as_str()
            != format!(
                "fixture-project:provider-thread:{}",
                binding.thread.as_str()
            )
        || binding.session_id.as_str()
            != format!(
                "fixture-project:provider-session:{}",
                binding.thread.as_str()
            )
        || request.run_ordinal != 2
        || request.provider_turn_ordinal != 2
        || request.model_selection.get("model").and_then(Value::as_str) != Some(PREVIEW_MODEL)
        || field(request.message, "text").is_none_or(|text| text.len() > 512)
        || !matches_field(request.message, "creationSource", "web")
    {
        return Err(invalid("unsupported generated continuation turn binding"));
    }
    let native_thread = binding.thread.as_str();
    prepare_text_turn(binding, adapter, session, request, Some(native_thread))
}

/// Prepare only the isolated second wire envelope. The caller retains and
/// fences the exact adapter and session handles from the settled first turn.
/// No session operation, native turn ID, or restart hint is introduced.
#[cfg(test)]
pub(in crate::services::orch_engine) fn prepare_bound_wire_continuation_turn(
    binding: BoundTextTurn<'_>,
    adapter: &crate::acp_provider_adapter::AcpProviderAdapter,
    session: &dyn ProviderSession,
    request: TextTurnRequest<'_>,
) -> Decoded<TurnInput> {
    use super::continuation_proof_sqlite::PreviewIdentity;

    let rejected = || invalid("unsupported wire continuation turn binding");
    let project = field(request.app_thread, "projectId").ok_or_else(rejected)?;
    let thread = binding.thread.as_str();
    PreviewIdentity::Wire
        .require(
            project,
            binding.thread,
            binding.instance,
            binding.provider_thread,
        )
        .map_err(|_| rejected())?;
    if binding.driver != "acp"
        || binding.session_id.as_str() != format!("fixture-project:provider-session:{thread}")
        || request.run_ordinal != 2
        || request.provider_turn_ordinal != 2
        || request.model_selection.get("model").and_then(Value::as_str) != Some(PREVIEW_MODEL)
        || field(request.message, "text").is_none_or(|text| text.len() > 512)
        || !matches_field(request.message, "creationSource", "web")
        || !PreviewIdentity::Wire.matches_recorded_binding(binding.thread, request.provider_thread)
        || !null(request.provider_thread, "ownerNodeId")
        || request
            .app_thread
            .get("cwd")
            .is_some_and(|cwd| !cwd.is_null())
        || !matches_field(
            session.provider_session(),
            "providerInstanceId",
            binding.instance.as_str(),
        )
        || !matches_field(session.provider_session(), "cwd", "/fixture-not-executed")
    {
        return Err(rejected());
    }
    let native_thread = format!("wire-preview-native:{thread}");
    prepare_text_turn(binding, adapter, session, request, Some(&native_thread))
}

fn prepare_text_turn(
    binding: BoundTextTurn<'_>,
    adapter: &dyn ProviderAdapter,
    session: &dyn ProviderSession,
    request: TextTurnRequest<'_>,
    continuation_native_thread: Option<&str>,
) -> Decoded<TurnInput> {
    let continuation = continuation_native_thread.is_some();
    if ![
        binding.thread.as_str(),
        binding.session_id.as_str(),
        binding.provider_thread.as_str(),
        request.run.as_str(),
        request.attempt.as_str(),
        request.root_node.as_str(),
    ]
    .into_iter()
    .all(entity)
        || !slug(binding.instance.as_str())
        || !slug(binding.driver)
        || !(1..=9_007_199_254_740_991).contains(&request.run_ordinal)
        || request.provider_turn_ordinal != if continuation { 2 } else { 1 }
    {
        return Err(invalid("invalid bound text turn identity or ordinal"));
    }

    if adapter.instance_id() != binding.instance || adapter.driver() != binding.driver {
        return Err(invalid(
            "provider adapter does not match the resolved text turn",
        ));
    }

    let record = session.provider_session();
    if !matches_field(record, "id", binding.session_id.as_str())
        || !matches_field(record, "driver", binding.driver)
        || !matches_field(record, "status", "ready")
        // The lightweight FakeSession only exposes id/driver/status. The
        // resolved binding supplies the instance; verify an echoed one too.
        || record.get("providerInstanceId").is_some_and(|value| value.as_str() != Some(binding.instance.as_str()))
    {
        return Err(invalid(
            "provider session does not match the resolved text turn",
        ));
    }

    let app = request.app_thread;
    let target = request.provider_thread;
    if !matches_field(app, "id", binding.thread.as_str())
        || !matches_field(
            app,
            "activeProviderThreadId",
            binding.provider_thread.as_str(),
        )
        || !matches_field(app, "providerInstanceId", binding.instance.as_str())
        || !matches_field(app, "runtimeMode", "approval-required")
        || !matches_field(app, "interactionMode", "default")
        || !["archivedAt", "deletedAt", "worktreePath", "forkedFrom"]
            .into_iter()
            .all(|key| null(app, key))
        || ["workflowRun", "delegatedFrom", "handoff", "linkOrigin"]
            .into_iter()
            .any(|key| app.get(key).is_some_and(|v| !v.is_null()))
        || !matches_field(target, "id", binding.provider_thread.as_str())
        || !matches_field(target, "appThreadId", binding.thread.as_str())
        || !matches_field(target, "driver", binding.driver)
        || !matches_field(target, "providerInstanceId", binding.instance.as_str())
        || !matches_field(target, "providerSessionId", binding.session_id.as_str())
        || !matches!(field(target, "status"), Some("idle" | "active"))
        || !null(target, "forkedFrom")
        || !null(target, "nativeConversationHeadRef")
        || !(if continuation {
            target["firstRunOrdinal"].as_i64() == Some(1)
                && target["lastRunOrdinal"].as_i64() == Some(2)
        } else {
            null(target, "firstRunOrdinal") && null(target, "lastRunOrdinal")
        })
        || !target.get("handoffIds").is_some_and(empty_array)
        || target
            .get("pendingBackgroundTasks")
            .is_some_and(|v| !empty_array(v))
        || !(null(target, "ownerNodeId")
            || matches_field(target, "ownerNodeId", request.root_node.as_str()))
    {
        return Err(invalid(
            "application or provider thread is outside the text turn binding",
        ));
    }
    let target_ref = target
        .get("nativeThreadRef")
        .filter(|value| matches_field(value, "driver", binding.driver))
        .and_then(Value::as_object)
        .filter(|value| {
            value
                .keys()
                .all(|key| matches!(key.as_str(), "driver" | "nativeId" | "strength"))
        });
    if !target_ref.is_some_and(|value| {
        value
            .get("nativeId")
            .and_then(Value::as_str)
            .is_some_and(|native_id| {
                entity(native_id)
                    && continuation_native_thread.is_none_or(|expected| native_id == expected)
            })
            && value.get("strength").and_then(Value::as_str) == Some("strong")
    }) {
        return Err(invalid(
            "resolved provider thread has no supported native reference",
        ));
    }

    let message = request.message;
    if !matches_field(message, "threadId", binding.thread.as_str())
        || !matches_field(message, "runId", request.run.as_str())
        || !matches_field(message, "nodeId", request.root_node.as_str())
        || !matches_field(message, "role", "user")
        || !matches_field(message, "createdBy", "user")
        || field(message, "creationSource").is_none_or(|v| !matches!(v, "web" | "mobile"))
        || message.get("streaming").and_then(Value::as_bool) != Some(false)
        || !message.get("attachments").is_some_and(empty_array)
        || [
            "context",
            "scheduledTaskId",
            "senderThreadId",
            "workflowScript",
            "idleCompaction",
            "linkedSender",
            "notification",
            "delegatedCompletion",
        ]
        .into_iter()
        .any(|key| message.get(key).is_some())
    {
        return Err(invalid(
            "message is not an ordinary text prompt in the bound run",
        ));
    }
    let message_id = field(message, "id")
        .filter(|value| entity(value))
        .ok_or_else(|| invalid("text prompt has no valid id"))?;
    let text = field(message, "text")
        .filter(|value| {
            value.len() <= 64 * 1024 && !value.trim().is_empty() && !value.contains('\0')
        })
        .ok_or_else(|| invalid("text prompt is empty or unsupported"))?;

    let model = request.model_selection;
    if model.len() != 2
        || model.get("instanceId").and_then(Value::as_str) != Some(binding.instance.as_str())
        || !model
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(entity)
    {
        return Err(invalid(
            "text turn model selection is unsupported or out of scope",
        ));
    }

    // The pinned service promotes the provider thread before passing the
    // cloned record to startTurn. This is not a persisted state transition.
    let mut running_provider_thread = target.clone();
    running_provider_thread["status"] = json!("active");
    if !continuation {
        running_provider_thread["firstRunOrdinal"] = json!(request.run_ordinal);
    }
    running_provider_thread["lastRunOrdinal"] = json!(request.run_ordinal);

    Ok(TurnInput {
        thread_id: binding.thread.clone(),
        run_id: request.run.clone(),
        run_ordinal: request.run_ordinal,
        provider_turn_ordinal: request.provider_turn_ordinal,
        attempt_id: request.attempt.clone(),
        root_node_id: request.root_node.clone(),
        app_thread: app.clone(),
        provider_thread: running_provider_thread,
        message: json!({
            "messageId": message_id,
            "text": text,
            "attachments": [],
            "createdBy": "user",
            "creationSource": message["creationSource"],
        }),
        model_selection: model.clone(),
        runtime_policy: Map::from_iter([
            ("runtimeMode".into(), json!("approval-required")),
            ("interactionMode".into(), json!("default")),
            ("cwd".into(), Value::Null),
        ]),
        rest: Map::from_iter([("nativeThreadHasTurns".into(), Value::Bool(continuation))]),
    })
}

fn null(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(Value::is_null)
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn matches_field(value: &Value, key: &str, expected: &str) -> bool {
    field(value, key) == Some(expected)
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn entity(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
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

fn invalid(message: &str) -> Invalid {
    Invalid(message.to_owned())
}
