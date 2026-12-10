//! `checkpoint.rollback` and its failure path, `checkpoint.rollback.fail`.
//!
//! Ported from `Orchestrator.ts`: `dispatchCheckpointRollback` (with
//! `CommandPolicy.ts::ensureRollback`, the rewind-handoff part of
//! `ProjectionStore.getCheckpointRollbackContext` and
//! `CheckpointRestoreSafety.ts`'s answer for a thread with no worktree) and
//! `dispatchCheckpointRollbackFail`. A rollback commits a request and queues
//! `provider-thread.rollback`; the provider and the files are rolled back by
//! that effect, not here.
//!
//! The original asks the thread's provider adapter for its capabilities before
//! anything else is checked. This server hosts no provider runtime, so
//! [`decide`] refuses a rollback that gets that far as not yet available;
//! [`rollback`] takes the capabilities for when that seam lands. A file
//! restore into a worktree needs `TaskFolderStore` and a filesystem isolation
//! check, and is refused the same way.

use serde_json::{Value, json};

use super::command::ServerCommand;
use super::decider::DecideInput;
use super::effect::{EffectRequest, PendingEffect};
use super::errors::Rejection;
use super::event::{DomainEvent, EventBase, EventKind};
use super::fork::provider_turn_for_run;
use super::ids::{EffectId, ProviderInstanceId, ThreadId};
use super::plan::{Decided, Plan};
use super::provider::ProviderCapabilities;
use super::state::{ThreadState, field, record_id};

/// The commands this slice decides, as `dispatch.rs` routes them.
pub const OWNED_COMMANDS: &[&str] = &["checkpoint.rollback", "checkpoint.rollback.fail"];

/// `SHARED_WORKSPACE_RESTORE_MESSAGE`.
pub const SHARED_WORKSPACE_RESTORE_MESSAGE: &str = "File restore requires an isolated worktree. This workspace may contain changes from another thread or a side chat. Rewind the conversation without restoring files instead, or delete side chats you no longer need.";

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    match input.command.type_tag() {
        "checkpoint.rollback" => Some(rollback(input, None)),
        "checkpoint.rollback.fail" => Some(rollback_fail(input)),
        _ => None,
    }
}

fn dispatch_error(command: &ServerCommand) -> Rejection {
    Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    }
}

fn refused(command: &ServerCommand, cause: impl Into<String>) -> Rejection {
    dispatch_error(command).caused(cause)
}

fn not_found(thread_id: &ThreadId) -> String {
    format!("No orchestration projection exists for thread {thread_id}.")
}

/// JavaScript `value === null` on a schema field.
fn is_null(record: &Value, name: &str) -> bool {
    record.get(name) == Some(&Value::Null)
}

fn number(record: &Value, name: &str) -> Option<f64> {
    record.get(name).and_then(Value::as_f64)
}

/// `isIntermediateCheckpointBaseline`.
fn intermediate_baseline(checkpoint: &Value) -> bool {
    is_null(checkpoint, "appRunOrdinal")
        && is_null(checkpoint, "runId")
        && number(checkpoint, "ordinalWithinScope").is_some_and(|ordinal| ordinal > 0.0)
}

/// `appRunOrdinal ?? ordinalWithinScope`.
fn target_ordinal(checkpoint: &Value) -> Option<f64> {
    number(checkpoint, "appRunOrdinal").or_else(|| number(checkpoint, "ordinalWithinScope"))
}

/// `CommandPolicy.ts::ensureRollback`, as the `cause` its refusal carries.
fn ensure_rollback(
    command: &ServerCommand,
    instance: &str,
    capabilities: &ProviderCapabilities,
) -> Result<(), String> {
    let capability = |group: &str, name: &str| {
        capabilities
            .get(group)
            .and_then(|group| group.get(name))
            .and_then(Value::as_bool)
            == Some(true)
    };
    let unsupported = |capability: &str, detail: &str| {
        format!(
            "{instance} cannot satisfy {capability} for command {}: {detail}",
            command.command_id()
        )
    };
    // Without native truncation, the next turn replays the kept conversation as a handoff.
    if !capability("threads", "canRollbackThread")
        || (!capability("checkpointing", "providerCanRollbackConversation")
            && !capability("context", "canConsumeHandoffSummaries"))
    {
        return Err(unsupported(
            "rollback",
            "providerInstanceId conversation rollback is unavailable",
        ));
    }
    if !capability("checkpointing", "providerRollbackReturnsSnapshot") {
        return Err(unsupported(
            "rollback_snapshot",
            "rollback must return a providerInstanceId thread snapshot",
        ));
    }
    Ok(())
}

/// `findProviderHandoffAtRewindBoundary`.
fn handoff_at_rewind_boundary<'a>(
    provider_thread: &Value,
    predecessor: &Value,
    handoff: &'a Value,
) -> Option<&'a Value> {
    let source = field(predecessor, "providerThreadId");
    let next_ordinal = number(predecessor, "ordinal").map(|ordinal| ordinal + 1.0);
    if field(predecessor, "status") != Some("failed")
        || !is_null(predecessor, "checkpointId")
        || source.is_none()
        || source == record_id(provider_thread)
        || number(provider_thread, "firstRunOrdinal") != next_ordinal
    {
        return None;
    }
    let from = handoff
        .get("fromProviderThreadIds")
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == source));
    (field(handoff, "toProviderThreadId") == record_id(provider_thread)
        && from
        && handoff
            .pointer("/coveredRunOrdinals/to")
            .and_then(Value::as_f64)
            == number(predecessor, "ordinal")
        && field(handoff, "strategy") == Some("full_thread_summary")
        && field(handoff, "status") == Some("ready"))
    .then_some(handoff)
}

/// `getCheckpointRollbackContext(...).rewindHandoff` for an intermediate
/// baseline: the full-summary handoff that opened the provider thread right
/// after the failed run the baseline stands for.
fn rewind_handoff<'a>(
    state: &'a ThreadState,
    thread: &Value,
    provider_thread: &Value,
    checkpoint_id: &str,
    scope_id: &str,
) -> Option<&'a Value> {
    let checkpoint = state
        .checkpoints
        .iter()
        .find(|candidate| record_id(candidate) == Some(checkpoint_id))?;
    let scope = state
        .checkpoint_scopes
        .iter()
        .find(|candidate| record_id(candidate) == Some(scope_id))?;
    if field(checkpoint, "scopeId") != record_id(scope)
        || field(checkpoint, "status") == Some("stale")
        || record_id(provider_thread) != field(thread, "activeProviderThreadId")
        || field(provider_thread, "providerInstanceId")
            != thread
                .pointer("/modelSelection/instanceId")
                .and_then(Value::as_str)
        || field(scope, "kind") != Some("root_run")
        || !intermediate_baseline(checkpoint)
    {
        return None;
    }
    let ordinal = target_ordinal(checkpoint)?;
    for source in state.runs.iter().filter(|run| {
        number(run, "ordinal") == Some(ordinal) && field(run, "status") == Some("failed")
    }) {
        for destination in state.runs.iter().filter(|run| {
            number(run, "ordinal") == Some(ordinal + 1.0)
                && run.get("rootNodeId") == checkpoint.get("nodeId")
        }) {
            let Some(handoff_id) = field(destination, "contextHandoffId") else {
                continue;
            };
            if let Some(handoff) = state
                .context_handoffs
                .iter()
                .find(|handoff| record_id(handoff) == Some(handoff_id))
            {
                return handoff_at_rewind_boundary(provider_thread, source, handoff);
            }
        }
    }
    None
}

/// `dispatchCheckpointRollback`. `capabilities` is what the thread's provider
/// adapter answers `getCapabilities` with; `None` refuses as not yet available
/// at the point the original would ask for it.
pub fn rollback(input: DecideInput<'_>, capabilities: Option<&ProviderCapabilities>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread_id = command.thread_id();
    let thread = state.thread.as_ref().ok_or_else(|| {
        Rejection::Projection {
            thread_id: thread_id.clone(),
        }
        .caused(not_found(thread_id))
    })?;
    if !is_null(thread, "deletedAt") {
        return Err(refused(command, format!("Thread {thread_id} is deleted.")));
    }
    let active = thread.get("activeProviderThreadId");
    let Some(provider_thread) = state
        .provider_threads
        .iter()
        .find(|candidate| candidate.get("id").is_some() && candidate.get("id") == active)
    else {
        return Err(refused(
            command,
            "No active provider thread exists for rollback.",
        ));
    };
    let provider_thread_id = record_id(provider_thread).unwrap_or_default();
    if is_null(provider_thread, "providerSessionId") {
        return Err(refused(
            command,
            format!("Provider thread {provider_thread_id} has no provider session."),
        ));
    }
    let instance = thread
        .pointer("/modelSelection/instanceId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(capabilities) = capabilities else {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    };
    ensure_rollback(command, instance, capabilities).map_err(|cause| refused(command, cause))?;

    let checkpoint_id = command
        .str_field("checkpointId")
        .map_err(|_| dispatch_error(command))?;
    let scope_id = command
        .str_field("scopeId")
        .map_err(|_| dispatch_error(command))?;
    let restore_files = command
        .opt_bool_field("restoreFiles")
        .map_err(|_| dispatch_error(command))?;
    let keeps_files = restore_files == Some(false);
    let Some(checkpoint) = state
        .checkpoints
        .iter()
        .find(|candidate| record_id(candidate) == Some(checkpoint_id))
    else {
        return Err(refused(
            command,
            format!("Checkpoint {checkpoint_id} was not found."),
        ));
    };
    let baseline = intermediate_baseline(checkpoint);
    let ordinal = target_ordinal(checkpoint).unwrap_or(f64::NAN);
    if baseline {
        if !keeps_files {
            return Err(refused(
                command,
                "The preceding run has no file checkpoint. Rewind the conversation and keep file changes.",
            ));
        }
        let inline = rewind_handoff(state, thread, provider_thread, checkpoint_id, scope_id)
            .and_then(|handoff| handoff.pointer("/delivery/status"))
            == Some(&json!("inline"));
        if !inline {
            return Err(refused(
                command,
                "The provider conversation cannot be restored to the start of this handoff.",
            ));
        }
    }
    // `taskFolderStore.findContaining` reads the task folders on disk.
    if !keeps_files && !is_null(thread, "worktreePath") {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    // With no task folder, no repository restores without the thread's own snapshot.
    let checkpoint_status = field(checkpoint, "status").unwrap_or("undefined");
    if checkpoint_status != "ready"
        && !(checkpoint_status == "error" && keeps_files)
        && !(checkpoint_status == "missing" && keeps_files)
    {
        return Err(refused(
            command,
            format!("Checkpoint {checkpoint_id} is {checkpoint_status} and cannot be restored."),
        ));
    }
    let checkpoint_scope = field(checkpoint, "scopeId");
    let Some(scope) = state
        .checkpoint_scopes
        .iter()
        .find(|candidate| checkpoint_scope.is_some() && record_id(candidate) == checkpoint_scope)
    else {
        return Err(refused(
            command,
            format!(
                "Checkpoint scope {} was not found.",
                checkpoint_scope.unwrap_or("undefined")
            ),
        ));
    };
    let target_scope_id = record_id(scope).unwrap_or_default();
    if target_scope_id != scope_id {
        return Err(refused(
            command,
            format!(
                "Checkpoint {checkpoint_id} belongs to scope {target_scope_id}, not {scope_id}."
            ),
        ));
    }
    // A repository's checkpoints follow the thread's; they are not a place to rewind to.
    if scope.get("repositoryPath").is_some_and(Value::is_string) {
        return Err(refused(
            command,
            format!(
                "Checkpoint {checkpoint_id} belongs to a tracked repository; roll back to the thread's own checkpoint instead."
            ),
        ));
    }
    // `isCheckpointRestoreIsolated` treats a thread with no worktree as shared.
    if !keeps_files {
        return Err(refused(command, SHARED_WORKSPACE_RESTORE_MESSAGE));
    }
    if !baseline && ordinal > 0.0 {
        let target_run = state
            .runs
            .iter()
            .find(|run| number(run, "ordinal") == Some(ordinal));
        let target_turn = target_run.and_then(|run| provider_turn_for_run(state, run));
        let (Some(_), Some(turn)) = (
            target_run.filter(|run| field(run, "status") != Some("rolled_back")),
            target_turn,
        ) else {
            return Err(refused(
                command,
                format!(
                    "Cannot roll back to checkpoint {checkpoint_id}: its provider turn is unavailable."
                ),
            ));
        };
        if field(turn, "providerThreadId") != Some(provider_thread_id) {
            return Err(refused(
                command,
                format!(
                    "Cannot roll back provider thread {provider_thread_id} to checkpoint {checkpoint_id}: target provider turn {} belongs to provider thread {}.",
                    record_id(turn).unwrap_or("undefined"),
                    field(turn, "providerThreadId").unwrap_or("null")
                ),
            ));
        }
    }

    let now = input.now.clone();
    let mut requested = thread.clone();
    requested["rollbackRequestId"] = json!(command.command_id());
    requested["rollbackFailure"] = Value::Null;
    requested["rollbackUnrestored"] = Value::Null;
    requested["updatedAt"] = json!(now);
    let mut plan = Plan::accepted();
    let mut base = EventBase::server(input.ids.next_event_id(), thread_id.clone(), now.clone());
    if let Some(own) = field(thread, "providerInstanceId") {
        base = base.with_provider_instance(ProviderInstanceId::new(own));
    }
    plan.events.push(DomainEvent::new(
        base,
        EventKind::parse("thread.metadata-updated").expect("a catalogued event"),
        requested,
    ));
    let base = EventBase::server(input.ids.next_event_id(), thread_id.clone(), now.clone())
        .with_provider_instance(ProviderInstanceId::new(instance));
    plan.events.push(DomainEvent::new(
        base,
        EventKind::parse("checkpoint.rollback-requested").expect("a catalogued event"),
        json!({"scopeId": target_scope_id, "checkpointId": checkpoint_id, "requestedAt": now}),
    ));
    let mut request = json!({
        "type": "provider-thread.rollback",
        "providerThreadId": provider_thread_id,
        "checkpointId": checkpoint_id,
        "scopeId": target_scope_id,
    });
    if let Some(restore_files) = restore_files {
        request["restoreFiles"] = json!(restore_files);
    }
    plan.effects.push(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:provider-thread.rollback:{provider_thread_id}:{checkpoint_id}",
            command.command_id()
        )),
        command_id: command.command_id().clone(),
        thread_id: thread_id.clone(),
        request: EffectRequest::decode(&request).expect("a catalogued effect"),
        available_at: None,
    });
    Ok(plan)
}

/// `dispatchCheckpointRollbackFail`.
fn rollback_fail(input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let thread_id = command.thread_id();
    let Some(thread) = input.state.thread.as_ref() else {
        return Err(refused(command, not_found(thread_id)));
    };
    if !is_null(thread, "deletedAt") {
        return Ok(Plan::accepted());
    }
    let request_id = command
        .str_field("requestId")
        .map_err(|_| dispatch_error(command))?;
    if field(thread, "rollbackRequestId") != Some(request_id) {
        return Err(refused(
            command,
            format!("Rollback {request_id} is no longer the thread's current rollback."),
        ));
    }
    let message = command
        .body()
        .get("message")
        .cloned()
        .unwrap_or(Value::Null);
    let now = input.now.clone();
    let mut failed = thread.clone();
    failed["rollbackFailure"] = json!({"requestId": request_id, "message": message});
    failed["updatedAt"] = json!(now);
    let mut base = EventBase::server(input.ids.next_event_id(), thread_id.clone(), now);
    if let Some(own) = field(thread, "providerInstanceId") {
        base = base.with_provider_instance(ProviderInstanceId::new(own));
    }
    Ok(Plan::accepted().with_event(DomainEvent::new(
        base,
        EventKind::parse("thread.metadata-updated").expect("a catalogued event"),
        failed,
    )))
}
