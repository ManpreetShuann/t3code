//! Pure conversion for the ordinary root-completion fixture's checkpoint intent.
//! Creating a typed PendingEffect here does not write or execute anything.

use serde_json::json;

use super::effect::{EffectRequest, PendingEffect};
use super::errors::{Decoded, Invalid};
use super::ids::{CheckpointScopeId, CommandId, EffectId, RunId, ThreadId};
use super::run_completion::CheckpointCaptureIntent;

const KIND: &str = "checkpoint.capture";

fn canonical_id(value: &str) -> bool {
    !value.is_empty()
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

/// Convert only the intent that belongs to the caller's independently bound
/// completion scope. A valid result alone does not authorize enqueueing:
/// the eventual caller must still fence the finalization transaction.
pub fn checkpoint_capture_effect(
    intent: &CheckpointCaptureIntent,
    thread: &ThreadId,
    run: &RunId,
    scope: &CheckpointScopeId,
) -> Decoded<PendingEffect> {
    if ![thread.as_str(), run.as_str(), scope.as_str()]
        .into_iter()
        .all(canonical_id)
    {
        return Err(Invalid("invalid checkpoint capture scope".into()));
    }

    // RunExecutionService uses one effect and one synthetic command id per
    // run, not PendingEffect::deterministic's general command-derived id.
    let id = EffectId::new(format!("effect:{KIND}:{run}"));
    let command_id = CommandId::new(format!("command:{id}"));
    let request = json!({"type": KIND, "runId": run.as_str(), "scopeId": scope.as_str()});
    if intent.thread_id != *thread
        || intent.id != id
        || intent.command_id != command_id
        || intent.request != request
    {
        return Err(Invalid(
            "checkpoint capture intent does not match scope".into(),
        ));
    }

    Ok(PendingEffect {
        id,
        command_id,
        thread_id: thread.clone(),
        request: EffectRequest::decode(&request)?,
        available_at: None,
    })
}
