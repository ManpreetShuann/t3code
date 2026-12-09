//! Queue control and question dismissal.
//!
//! Ported from `Orchestrator.ts`: `dispatchThreadUserInputDismiss` (through
//! `dispatchRuntimeRequestRespond` with a `cancel` decision), the shared
//! `queued-run.start` / `queue.resume` case of `dispatchOnce`, the refusals
//! that open `dispatchQueuedMessagePromoteToSteer`, and
//! `dispatchNotificationAccepted`. Whatever starts a queued run, steers a live
//! turn or offers a delegated completion is refused as unported.

use serde_json::{Value, json};

use super::super::decide_run::run_state::{
    At, Refusal, Step, by_id, is_active_run, latest_executed_run, push, status,
};
use super::super::decider::DecideInput;
use super::super::plan::{Decided, Plan};
use super::super::state::{ThreadState, field, record_id};

pub(super) fn decide(input: DecideInput<'_>) -> Option<Decided> {
    let command = input.command;
    let decided = match command.type_tag() {
        "thread.user-input.dismiss" => dismiss(input),
        "queued-run.start" | "queue.resume" => resume(input),
        "queued-message.promote-to-steer" => promote_to_steer(input),
        "notification.delivery.accept" => accept_notification(input),
        _ => return None,
    };
    Some(decided.map_err(|refusal| refusal.reject(command)))
}

fn thread(state: &ThreadState) -> Step<&Value> {
    state.thread.as_ref().ok_or(Refusal::Projection)
}

/// `thread.archivedAt !== null || thread.deletedAt !== null`.
fn inactive(thread: &Value) -> bool {
    ["archivedAt", "deletedAt"]
        .iter()
        .any(|key| thread.get(*key) != Some(&Value::Null))
}

/// `dispatchThreadUserInputDismiss`: cancels a question that is answered by a
/// message, so nothing is sent to the agent.
fn dismiss(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    thread(state)?;
    let request_id = command
        .str_field("requestId")
        .map_err(|_| Refusal::Dispatch)?;
    let request = by_id(&state.runtime_requests, request_id)
        .filter(|request| status(request) == Some("pending"))
        .ok_or(Refusal::Dispatch)?;
    let capability = request
        .get("responseCapability")
        .and_then(|capability| field(capability, "type"));
    if field(request, "kind") != Some("user_input") || capability != Some("message") {
        return Err(Refusal::Dispatch);
    }
    let now = input.now.clone();
    let node_id = field(request, "nodeId");
    let node = node_id.and_then(|id| by_id(&state.nodes, id));
    let node_run = node.and_then(|node| field(node, "runId"));
    let item = state.turn_items.iter().find(|item| {
        field(item, "nodeId") == node_id
            && matches!(
                field(item, "type"),
                Some("approval_request" | "user_input_request")
            )
            && field(item, "requestId") == Some(request_id)
    });
    let mut plan = Plan::accepted();
    let mut resolved = request.clone();
    resolved["status"] = json!("resolved");
    resolved["resolvedAt"] = json!(now);
    resolved["decision"] = json!("cancel");
    let at = At {
        run: node_run,
        node: node_id,
        ..At::default()
    };
    push(
        &mut plan,
        &mut input,
        "runtime-request.updated",
        at,
        resolved,
    );
    if let Some(node) = node {
        let mut payload = node.clone();
        payload["status"] = json!("cancelled");
        payload["completedAt"] = json!(now);
        let at = At {
            run: node_run,
            node: record_id(node),
            ..At::default()
        };
        push(&mut plan, &mut input, "node.updated", at, payload);
    }
    if let Some(item) = item {
        let mut payload = item.clone();
        payload["status"] = json!("cancelled");
        payload["completedAt"] = json!(now);
        payload["updatedAt"] = json!(now);
        let at = At {
            run: field(item, "runId"),
            node: field(item, "nodeId"),
            ..At::default()
        };
        push(&mut plan, &mut input, "turn-item.updated", at, payload);
    }
    Ok(plan)
}

/// The `queued-run.start` / `queue.resume` case of `dispatchOnce`, for a
/// resume that finds nothing queued. Starting a queued run is the queue
/// drain, which is not ported.
fn resume(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    let thread = thread(state)?;
    if inactive(thread) {
        return Err(Refusal::Dispatch);
    }
    let queued: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| status(run) == Some("queued"))
        .collect();
    if command.type_tag() == "queued-run.start" {
        let run_id = command.str_field("runId").map_err(|_| Refusal::Dispatch)?;
        let selected = queued
            .iter()
            .find(|run| record_id(run) == Some(run_id))
            .ok_or(Refusal::Dispatch)?;
        let message = field(selected, "userMessageId")
            .and_then(|id| by_id(&state.messages, id))
            .filter(|message| field(message, "role") == Some("user"))
            .ok_or(Refusal::Dispatch)?;
        if message.get("delegatedCompletion").is_some()
            || message.get("notification").is_some()
            || state.runs.iter().any(is_active_run)
        {
            return Err(Refusal::Dispatch);
        }
    }
    // `usageLimitHoldsQueue` reads the failed run's provider session error.
    if latest_executed_run(&state.runs).is_some_and(|run| status(run) == Some("failed")) {
        return Err(Refusal::Unported);
    }
    if command.type_tag() == "queued-run.start" {
        // Reads the provider settings, then starts the run.
        return Err(Refusal::Unported);
    }
    if thread.get("worktreePath") == Some(&Value::Null)
        && state.runs.iter().any(|run| {
            matches!(status(run), Some("failed" | "interrupted"))
                && run.get("startedAt") == Some(&Value::Null)
                && run
                    .get("workspacePreparation")
                    .and_then(|preparation| field(preparation, "type"))
                    == Some("worktree")
        })
    {
        return Err(Refusal::Dispatch);
    }
    if !queued.is_empty() {
        return Err(Refusal::Unported);
    }
    let mut plan = Plan::accepted();
    push(
        &mut plan,
        &mut input,
        "thread.metadata-updated",
        At::default(),
        thread.clone(),
    );
    Ok(plan)
}

/// The refusals `dispatchQueuedMessagePromoteToSteer` makes before it reads
/// goals, compaction or the target turn.
fn promote_to_steer(input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    if inactive(thread(state)?) {
        return Err(Refusal::Dispatch);
    }
    let run_id = command
        .str_field("queuedRunId")
        .map_err(|_| Refusal::Dispatch)?;
    let run = by_id(&state.runs, run_id)
        .filter(|run| status(run) == Some("queued"))
        .ok_or(Refusal::Dispatch)?;
    let root = field(run, "rootNodeId").and_then(|id| by_id(&state.nodes, id));
    let attempt = field(run, "activeAttemptId").and_then(|id| by_id(&state.attempts, id));
    let message = field(run, "userMessageId")
        .and_then(|id| by_id(&state.messages, id))
        .filter(|message| field(message, "role") == Some("user"));
    let (Some(_), Some(_), Some(message)) = (root, attempt, message) else {
        return Err(Refusal::Dispatch);
    };
    if message.get("delegatedCompletion").is_some() || message.get("notification").is_some() {
        return Err(Refusal::Dispatch);
    }
    Err(Refusal::Unported)
}

/// `dispatchNotificationAccepted`, when no delegated completion delivery is
/// open on the thread.
fn accept_notification(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    let thread = thread(state)?;
    command
        .str_field("messageId")
        .map_err(|_| Refusal::Dispatch)?;
    // A message that closes its cohort's open delivery claims the next wake,
    // and the post-commit offer sends every open delivery. Each such run has
    // a delivery, and neither step is ported.
    if state.runs.iter().any(|run| {
        run.get("delegatedCompletion")
            .and_then(|completion| completion.get("delivery"))
            .is_some_and(|delivery| !delivery.is_null())
    }) {
        return Err(Refusal::Unported);
    }
    let mut plan = Plan::accepted();
    push(
        &mut plan,
        &mut input,
        "thread.metadata-updated",
        At::default(),
        thread.clone(),
    );
    Ok(plan)
}
