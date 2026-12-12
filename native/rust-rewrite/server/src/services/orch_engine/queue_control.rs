//! Queue control and question dismissal.
//!
//! Ported from `Orchestrator.ts`: `dispatchThreadUserInputDismiss` (through
//! `dispatchRuntimeRequestRespond` with a `cancel` decision), the shared
//! `queued-run.start` / `queue.resume` case of `dispatchOnce`, ordinary live text promotion in
//! `dispatchQueuedMessagePromoteToSteer`, and
//! `dispatchNotificationAccepted`. Unsupported provider transitions leave the queue intact.

use serde_json::{Map, Value, json};

use super::super::decide_run::run_state::{
    At, Refusal, Step, by_id, is_active_run, latest_executed_run, push, status,
};
use super::super::decider::DecideInput;
use super::super::errors::Rejection;
use super::super::ids::IdAllocator;
use super::super::plan::{Decided, Plan};
use super::super::state::{ThreadState, field, record_id};
use super::message_dispatch::{follows_current_conversation, worktree_setup_pending};
use super::queue_drain;

pub(super) fn decide(input: DecideInput<'_>) -> Option<Decided> {
    let command = input.command;
    let decided = match command.type_tag() {
        "thread.user-input.dismiss" => dismiss(input),
        "queued-run.start" | "queue.resume" => return Some(resume(input)),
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

/// The `queued-run.start` / `queue.resume` case of `dispatchOnce`: releases
/// every queued run's hold. The drain that then starts one runs after the
/// command commits (`queue_drain`), so a queue it could not start is refused
/// here, before anything is written.
fn resume(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let Some(thread) = state.thread.as_ref() else {
        return Err(Rejection::Projection {
            thread_id: command.thread_id().clone(),
        });
    };
    if inactive(thread) {
        return Err(refused().caused(format!("Thread {} is not active.", command.thread_id())));
    }
    let queued: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| status(run) == Some("queued"))
        .collect();
    let selected = if command.type_tag() == "queued-run.start" {
        let run_id = command.str_field("runId").map_err(|_| refused())?;
        let selected = queued.iter().find(|run| record_id(run) == Some(run_id));
        let message = selected
            .and_then(|run| field(run, "userMessageId"))
            .and_then(|id| by_id(&state.messages, id))
            .filter(|message| field(message, "role") == Some("user"));
        match (selected, message) {
            (Some(selected), Some(message))
                if message.get("delegatedCompletion").is_none()
                    && message.get("notification").is_none()
                    && !state.runs.iter().any(is_active_run) =>
            {
                Some(*selected)
            }
            _ => {
                return Err(refused().caused(
                    "A queued user message can only be sent now while the thread is stopped.",
                ));
            }
        }
    } else {
        None
    };
    let next_instance = selected
        .or_else(|| {
            queue_drain::queued_in_delivery_order(state)
                .first()
                .copied()
        })
        .map(|run| {
            let message = field(run, "userMessageId").and_then(|id| by_id(&state.messages, id));
            let selection = if follows_current_conversation(message) {
                thread.get("modelSelection")
            } else {
                run.get("modelSelection")
            };
            selection
                .and_then(|selection| field(selection, "instanceId"))
                .unwrap_or_default()
        })
        .or_else(|| field(thread, "providerInstanceId"))
        .unwrap_or_default();
    // A manual start only honors a usage limit on the latest executed run.
    if latest_executed_run(&state.runs).is_some_and(|latest| {
        status(latest) == Some("failed")
            && field(latest, "providerInstanceId") == Some(next_instance)
    }) && queue_drain::usage_limit_holds_queue(state, next_instance, None)
    {
        return Err(refused().caused("Continue the limited thread before resuming its queue."));
    }
    if selected.is_some()
        && queue_drain::instance_disabled_for_project(
            input.policy.server_settings.as_ref().unwrap_or(&Map::new()),
            field(thread, "projectId").unwrap_or_default(),
            next_instance,
        )
    {
        return Err(refused().caused(format!(
            "Provider instance {next_instance} is disabled for this project. Choose another \
             provider or enable it before sending this message."
        )));
    }
    // A later run can finish while an older worktree setup still blocks the queue.
    if worktree_setup_pending(state, thread) {
        return Err(refused()
            .caused("Retry worktree setup or choose a workspace before resuming the queue."));
    }
    let mut plan = Plan::accepted();
    let mut released = state.clone();
    for run in &queued {
        let mut payload = (*run).clone();
        payload["queueHeld"] = json!(false);
        if let Some(held) = released
            .runs
            .iter_mut()
            .find(|candidate| record_id(candidate) == record_id(run))
        {
            *held = payload.clone();
        }
        let at = At {
            run: record_id(run),
            instance: field(run, "providerInstanceId"),
            ..At::default()
        };
        push(&mut plan, &mut input, "run.updated", at, payload);
    }
    if queued.is_empty() {
        push(
            &mut plan,
            &mut input,
            "thread.metadata-updated",
            At::default(),
            thread.clone(),
        );
        return Ok(plan);
    }
    let drain = queue_drain::plan(
        &released,
        input.policy,
        &input.now,
        &mut IdAllocator::random(),
        &queue_drain::options_for(command),
    );
    if matches!(drain, queue_drain::Drained::Unported) {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    Ok(plan)
}

/// The refusals `dispatchQueuedMessagePromoteToSteer` makes before it reads
/// goals, compaction or the target turn.
fn promote_to_steer(mut input: DecideInput<'_>) -> Step<Plan> {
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
    let (Some(root), Some(attempt), Some(message)) = (root, attempt, message) else {
        return Err(Refusal::Dispatch);
    };
    if message.get("delegatedCompletion").is_some() || message.get("notification").is_some() {
        return Err(Refusal::Dispatch);
    }
    use super::super::{
        decide_run::run_state::{next_turn_item_ordinal, stop_reached},
        effect::{EffectRequest, PendingEffect},
        ids::EffectId,
    };
    if run["freshContext"] == true || run.get("outputSchema").is_some() {
        return Err(Refusal::Dispatch);
    }
    if input.policy.acp_sessions.is_empty() || input.policy.dispatch_mode_limit.is_some() {
        return Err(Refusal::Unported);
    }
    let target_id = command
        .str_field("targetRunId")
        .map_err(|_| Refusal::Dispatch)?;
    let target = by_id(&state.runs, target_id).ok_or(Refusal::Dispatch)?;
    let instance = field(target, "providerInstanceId").ok_or(Refusal::Projection)?;
    let text = field(message, "text").ok_or(Refusal::Projection)?;
    let target_message = field(target, "userMessageId")
        .and_then(|id| by_id(&state.messages, id))
        .ok_or(Refusal::Projection)?;
    if status(target) != Some("running")
        || stop_reached(state, target_id)
        || field(thread(state)?, "activeRunId") != Some(target_id)
        || field(message, "runId") != Some(run_id)
        || field(root, "runId") != Some(run_id)
        || field(attempt, "runId") != Some(run_id)
        || text.trim().is_empty()
        || text.encode_utf16().count() > 120_000
    {
        return Err(Refusal::Dispatch);
    }
    if text.trim_start().starts_with('/')
        || field(target_message, "text").is_some_and(|s| s.trim_start().starts_with('/'))
        || !message["attachments"].as_array().is_some_and(Vec::is_empty)
        || !message["context"].is_null()
        || !message["senderThreadId"].is_null()
        || !message["scheduledTaskId"].is_null()
        || field(run, "providerInstanceId") != Some(instance)
        || !run["modelSelection"].is_object()
        || run["modelSelection"] != target["modelSelection"]
    {
        return Err(Refusal::Unported);
    }
    let provider = field(target, "providerThreadId").ok_or(Refusal::Projection)?;
    let session = by_id(&state.provider_threads, provider)
        .and_then(|p| field(p, "providerSessionId"))
        .ok_or(Refusal::Dispatch)?;
    if !input
        .policy
        .acp_sessions
        .iter()
        .any(|(s, p)| s == session && p == provider)
    {
        return Err(Refusal::Unported);
    }
    let active_attempt = field(target, "activeAttemptId").ok_or(Refusal::Projection)?;
    let turn = state
        .provider_turns
        .iter()
        .find(|t| {
            field(t, "providerThreadId") == Some(provider)
                && field(t, "runAttemptId") == Some(active_attempt)
                && status(t) == Some("running")
        })
        .and_then(record_id)
        .ok_or(Refusal::Dispatch)?;
    let node = field(target, "rootNodeId").ok_or(Refusal::Projection)?;
    let id = record_id(message).ok_or(Refusal::Projection)?;
    let request = EffectRequest::decode(&json!({
        "type":"provider-turn.steer","providerSessionId":session,"providerThreadId":provider,
        "providerTurnId":turn,"messageId":id,
        "steerFollowUpAfterRunOrdinal":state.runs.iter().filter_map(|r|r["ordinal"].as_u64()).max().unwrap_or(0)
    })).map_err(|_|Refusal::Projection)?;
    let mut plan = Plan::accepted();
    let now = input.now.clone();
    let queued = At {
        run: Some(run_id),
        node: record_id(root),
        instance: Some(instance),
        ..At::default()
    };
    for (tag, record) in [
        ("run.updated", run),
        ("run-attempt.updated", attempt),
        ("node.updated", root),
    ] {
        let mut payload = record.clone();
        payload["status"] = json!("cancelled");
        payload["completedAt"] = json!(now);
        if tag == "run.updated" {
            payload["queuePosition"] = Value::Null;
        }
        push(&mut plan, &mut input, tag, queued, payload);
    }
    let active = At {
        run: Some(target_id),
        node: Some(node),
        instance: Some(instance),
        ..At::default()
    };
    let mut moved = message.clone();
    moved["runId"] = json!(target_id);
    moved["nodeId"] = json!(node);
    moved["createdAt"] = json!(now);
    moved["updatedAt"] = json!(now);
    moved["streaming"] = json!(false);
    push(&mut plan, &mut input, "message.updated", active, moved);
    let mut item = json!({
        "id":format!("turn-item:message:{}",super::message_dispatch::encode(id)),
        "threadId":command.thread_id(),"runId":target_id,"nodeId":node,"providerThreadId":provider,
        "providerTurnId":turn,"nativeItemRef":null,"parentItemId":null,"ordinal":next_turn_item_ordinal(state,&plan),
        "status":"completed","title":null,"startedAt":now,"completedAt":now,"updatedAt":now,
        "type":"user_message","messageId":id,"inputIntent":"promoted_queued_to_steer",
        "text":text,"attachments":[]
    });
    for key in ["createdBy", "creationSource"] {
        if let Some(value) = message.get(key) {
            item[key] = value.clone();
        }
    }
    push(&mut plan, &mut input, "turn-item.updated", active, item);
    plan.effects.push(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:provider-turn.steer:{turn}",
            command.command_id()
        )),
        command_id: command.command_id().clone(),
        thread_id: command.thread_id().clone(),
        request,
        available_at: None,
    });
    Ok(plan)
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
