//! Pure active-provider interrupt planning for an already resolved live turn.
//!
//! This does not resolve sessions, inspect processes, settle the turn, or own
//! any RPC. Callers need a complete reducer snapshot and a checked live session.

use serde_json::json;

use super::super::decider::DecideInput;
use super::super::effect::{EffectRequest, PendingEffect};
use super::super::event::{DomainEvent, EventKind};
use super::super::ids::{EffectId, NodeId, ProviderInstanceId, RunId};
use super::super::plan::Plan;
use super::super::state::{field, record_id};

/// Facts that the runtime and store must establish under the thread lock.
/// A persisted session record alone cannot prove the session is still live.
pub struct ActiveInterrupt<'a> {
    pub live_session_id: &'a str,
    pub supports_interrupt: bool,
    /// The store's thread-wide next ordinal, even with filtered turn items.
    pub next_turn_item_ordinal: u64,
}

/// The Stage-B slice cannot silently drop the original's other stop paths.
#[derive(Debug, PartialEq, Eq)]
pub enum InterruptUnavailable {
    DifferentCommand,
    UnsupportedCohortOrQueue,
    ThreadUnavailable,
    RunNotInterruptible,
    SessionUnavailable,
    InterruptUnsupported,
    InvalidReason,
    OrdinalOverflow,
}

/// Mirrors JavaScript encodeURIComponent for the one dynamic ID component.
pub(crate) fn encode_id_component(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            use std::fmt::Write;
            write!(out, "%{b:02X}").expect("writing to a String succeeds");
        }
    }
    out
}

/// Plan the narrow normal interrupt path: a running root turn with an
/// interruptible live session and no queue hold or delegated cohort.
pub fn plan_active_interrupt(
    input: DecideInput<'_>,
    facts: ActiveInterrupt<'_>,
) -> Result<Plan, InterruptUnavailable> {
    use InterruptUnavailable as Unavailable;

    let cmd = input.command;
    if cmd.type_tag() != "run.interrupt" {
        return Err(Unavailable::DifferentCommand);
    }
    let state = input.state;
    if state.deleted() || state.thread_id().as_ref() != Some(cmd.thread_id()) {
        return Err(Unavailable::ThreadUnavailable);
    }
    if !matches!(cmd.opt_bool_field("holdQueue"), Ok(None | Some(false))) {
        return Err(Unavailable::UnsupportedCohortOrQueue);
    }
    let id = cmd
        .id_field::<RunId>("runId")
        .map_err(|_| Unavailable::RunNotInterruptible)?;
    plan_root_interrupt(input, facts, id)
}

pub(super) fn plan_root_interrupt(
    mut input: DecideInput<'_>,
    facts: ActiveInterrupt<'_>,
    id: RunId,
) -> Result<Plan, InterruptUnavailable> {
    use InterruptUnavailable as Unavailable;
    let cmd = input.command;
    let state = input.state;
    let run = state.run(&id).ok_or(Unavailable::RunNotInterruptible)?;
    if field(run, "status") != Some("running") {
        return Err(Unavailable::RunNotInterruptible);
    }
    let is_pending =
        |status: Option<&str>| matches!(status, Some("pending" | "running" | "waiting"));
    if !state.subagents.is_empty()
        || state.turn_items.iter().any(|item| {
            field(item, "runId") != Some(id.as_str()) && is_pending(field(item, "status"))
        })
        || state.messages.iter().any(|message| {
            record_id(message) == field(run, "userMessageId")
                && message
                    .get("delegatedCompletion")
                    .is_some_and(|value| !value.is_null())
        })
    {
        return Err(Unavailable::UnsupportedCohortOrQueue);
    }
    let root = field(run, "rootNodeId")
        .filter(|root| {
            state
                .nodes
                .iter()
                .any(|node| record_id(node) == Some(*root))
        })
        .ok_or(Unavailable::RunNotInterruptible)?;
    let provider_thread = field(run, "providerThreadId")
        .and_then(|thread_id| {
            state
                .provider_threads
                .iter()
                .find(|thread| record_id(thread) == Some(thread_id))
        })
        .ok_or(Unavailable::RunNotInterruptible)?;
    let thread_id = record_id(provider_thread).ok_or(Unavailable::RunNotInterruptible)?;
    if facts.live_session_id.is_empty()
        || field(provider_thread, "providerSessionId") != Some(facts.live_session_id)
    {
        return Err(Unavailable::SessionUnavailable);
    }
    if !facts.supports_interrupt {
        return Err(Unavailable::InterruptUnsupported);
    }
    let attempt = field(run, "activeAttemptId").ok_or(Unavailable::RunNotInterruptible)?;
    let turn = state.provider_turns.iter().rfind(|turn| {
        field(turn, "runAttemptId") == Some(attempt)
            && field(turn, "providerThreadId") == Some(thread_id)
            && field(turn, "status") == Some("running")
    });
    let turn_id = turn
        .and_then(record_id)
        .ok_or(Unavailable::RunNotInterruptible)?;
    let instance = field(run, "providerInstanceId").ok_or(Unavailable::RunNotInterruptible)?;
    let message = cmd
        .opt_str_field("reason")
        .map_err(|_| Unavailable::InvalidReason)?
        .unwrap_or("Stopped by user");
    let mut ordinal = facts.next_turn_item_ordinal;
    for item in &state.turn_items {
        if let Some(existing) = item.get("ordinal").and_then(|ordinal| ordinal.as_u64()) {
            let next = existing
                .checked_add(1)
                .ok_or(Unavailable::OrdinalOverflow)?;
            ordinal = ordinal.max(next);
        }
    }
    // The pinned schema transports ordinals as JavaScript numbers.
    if ordinal > 9_007_199_254_740_991 {
        return Err(Unavailable::OrdinalOverflow);
    }

    let item_id = format!(
        "turn-item:run:{}:signal:interrupt-request",
        encode_id_component(id.as_str())
    );
    let effect_id = format!(
        "effect:{}:provider-turn.interrupt:{turn_id}",
        cmd.command_id()
    );
    let now = input.now.clone();
    let mut base = input
        .base()
        .with_run(id.clone())
        .with_node(NodeId::new(root));
    // Original server events do not stamp a driver on this branch.
    base.provider_instance_id = Some(ProviderInstanceId::new(instance));
    let event = DomainEvent::new(
        base,
        EventKind::parse("turn-item.updated").expect("defined in the pinned catalog"),
        json!({
            "id": item_id, "threadId": cmd.thread_id(), "runId": id, "nodeId": root,
            "providerThreadId": thread_id, "providerTurnId": turn_id, "nativeItemRef": null,
            "parentItemId": null, "ordinal": ordinal, "status": "completed",
            "title": "Interrupt requested", "startedAt": now, "completedAt": now,
            "updatedAt": now, "type": "run_interrupt_request", "message": message,
        }),
    );
    let request = EffectRequest::decode(&json!({
        "type": "provider-turn.interrupt", "providerSessionId": facts.live_session_id,
        "providerThreadId": thread_id, "providerTurnId": turn_id,
    }))
    .expect("known effect and fields");
    let pending = PendingEffect {
        id: EffectId::new(effect_id),
        command_id: cmd.command_id().clone(),
        thread_id: cmd.thread_id().clone(),
        request,
        available_at: None,
    };
    Ok(Plan::accepted().with_event(event).with_effect(pending))
}

/// Plan an interrupt before the first provider turn starts. The snapshot and
/// ordinal must come from the same locked thread as an eventual commit. This
/// deliberately refuses prior/restarting turns and queue/delegation work.
pub fn plan_pre_provider_interrupt(
    mut input: DecideInput<'_>,
    next_turn_item_ordinal: u64,
) -> Result<Plan, InterruptUnavailable> {
    use super::super::effect::{CancelUnsettled, EffectKind};
    use InterruptUnavailable as Unavailable;

    let cmd = input.command;
    let state = input.state;
    if cmd.type_tag() != "run.interrupt" {
        return Err(Unavailable::DifferentCommand);
    }
    if state.deleted() || state.thread_id().as_ref() != Some(cmd.thread_id()) {
        return Err(Unavailable::ThreadUnavailable);
    }
    let id = cmd
        .id_field::<RunId>("runId")
        .map_err(|_| Unavailable::RunNotInterruptible)?;
    let run = state.run(&id).ok_or(Unavailable::RunNotInterruptible)?;
    let active = |status| matches!(status, Some("preparing" | "starting" | "running"));
    if !active(field(run, "status")) {
        return Err(Unavailable::RunNotInterruptible);
    }
    // CancelUnsettled is thread-wide, not run-scoped.
    if !matches!(cmd.opt_bool_field("holdQueue"), Ok(None | Some(false)))
        || !state.subagents.is_empty()
        || !state.runtime_requests.is_empty()
        || state
            .runs
            .iter()
            .any(|other| record_id(other) != Some(id.as_str()) && active(field(other, "status")))
        || state.messages.iter().any(|message| {
            record_id(message) == field(run, "userMessageId")
                && message
                    .get("delegatedCompletion")
                    .is_some_and(|value| !value.is_null())
        })
    {
        return Err(Unavailable::UnsupportedCohortOrQueue);
    }
    let root = field(run, "rootNodeId").ok_or(Unavailable::RunNotInterruptible)?;
    let node = state
        .nodes
        .iter()
        .find(|node| record_id(node) == Some(root))
        .ok_or(Unavailable::RunNotInterruptible)?;
    let provider = field(run, "providerThreadId").ok_or(Unavailable::RunNotInterruptible)?;
    if !state
        .provider_threads
        .iter()
        .any(|thread| record_id(thread) == Some(provider))
    {
        return Err(Unavailable::RunNotInterruptible);
    }
    let attempt_id = field(run, "activeAttemptId").ok_or(Unavailable::RunNotInterruptible)?;
    let mut attempts = state
        .attempts
        .iter()
        .filter(|attempt| field(attempt, "runId") == Some(id.as_str()));
    let attempt = attempts
        .next()
        .filter(|attempt| record_id(attempt) == Some(attempt_id))
        .ok_or(Unavailable::RunNotInterruptible)?;
    if attempts.next().is_some()
        || state.provider_turns.iter().any(|turn| {
            field(turn, "runAttemptId") == Some(attempt_id)
                || field(turn, "status") == Some("running")
        })
    {
        return Err(Unavailable::RunNotInterruptible);
    }
    let mut prep = None;
    let mut ordinal = next_turn_item_ordinal;
    for item in &state.turn_items {
        if matches!(
            field(item, "status"),
            Some("pending" | "running" | "waiting")
        ) && (field(item, "runId") != Some(id.as_str())
            || field(item, "type") != Some("command_execution")
            || field(item, "input") != Some("Preparing workspace")
            || field(item, "status") != Some("running")
            || prep.replace(item).is_some())
        {
            return Err(Unavailable::UnsupportedCohortOrQueue);
        }
        if let Some(existing) = item.get("ordinal").and_then(|ordinal| ordinal.as_u64()) {
            ordinal = ordinal.max(
                existing
                    .checked_add(1)
                    .ok_or(Unavailable::OrdinalOverflow)?,
            );
        }
    }
    if ordinal >= 9_007_199_254_740_991 {
        return Err(Unavailable::OrdinalOverflow);
    }
    let instance = field(run, "providerInstanceId").ok_or(Unavailable::RunNotInterruptible)?;
    let reason = cmd
        .opt_str_field("reason")
        .map_err(|_| Unavailable::InvalidReason)?;
    let now = input.now.clone();
    let prefix = format!(
        "turn-item:run:{}:signal:interrupt",
        encode_id_component(id.as_str())
    );
    let request_id = format!("{prefix}-request");
    let item = |is_result| {
        let (item_id, parent, order, status, title, kind, message) = if is_result {
            (
                format!("{prefix}-result"),
                Some(request_id.as_str()),
                ordinal + 1,
                "interrupted",
                "Interrupted",
                "run_interrupt_result",
                "Run interrupted before provider start",
            )
        } else {
            (
                request_id.clone(),
                None,
                ordinal,
                "completed",
                "Interrupt requested",
                "run_interrupt_request",
                reason.unwrap_or("Stopped by user"),
            )
        };
        json!({
            "id":item_id, "threadId":cmd.thread_id(), "runId":id, "nodeId":root,
            "providerThreadId":provider, "providerTurnId":null, "nativeItemRef":null,
            "parentItemId":parent, "ordinal":order, "status":status, "title":title,
            "startedAt":now, "completedAt":now, "updatedAt":now, "type":kind, "message":message,
        })
    };
    let mut plan = Plan::accepted();
    let mut emit = |kind, payload| {
        let mut base = input
            .base()
            .with_run(id.clone())
            .with_node(NodeId::new(root));
        base.provider_instance_id = Some(ProviderInstanceId::new(instance));
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse(kind).expect("defined in pinned catalog"),
            payload,
        ));
    };
    emit("turn-item.updated", item(false));
    emit("turn-item.updated", item(true));
    if let Some(prep) = prep {
        let mut payload = prep.clone();
        payload["status"] = json!("interrupted");
        payload["title"] = json!("Workspace preparation interrupted");
        payload["output"] = json!(reason.unwrap_or("Interrupted before provider start"));
        payload["completedAt"] = json!(now);
        payload["updatedAt"] = json!(now);
        emit("turn-item.updated", payload);
    }
    for (kind, record) in [
        ("run-attempt.updated", attempt),
        ("node.updated", node),
        ("run.updated", run),
    ] {
        let mut payload = record.clone();
        payload["status"] = json!("interrupted");
        payload["completedAt"] = json!(now);
        emit(kind, payload);
    }
    plan.cancel_unsettled = Some(CancelUnsettled {
        effect_kinds: ["provider-turn.start", "provider-turn.restart"]
            .into_iter()
            .map(|kind| EffectKind::parse(kind).expect("defined in pinned catalog"))
            .collect(),
        reason: format!("Run {id} was interrupted before its provider turn started."),
    });
    Ok(plan)
}
