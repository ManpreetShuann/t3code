//! Pure queued-message decisions. Dispatch remains gated on all command
//! slices; this module does not change the existing RPC path on its own.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::command::ServerCommand;
use super::decider::{DecideInput, RuntimePolicy};
use super::errors::Rejection;
use super::event::{DomainEvent, EventKind};
use super::ids::{NodeId, ProviderInstanceId, RunId};
use super::plan::{Decided, Plan};
use super::state::{ThreadState, field, record_id};

#[path = "message_dispatch.rs"]
mod message_dispatch;
#[path = "queue_control.rs"]
mod queue_control;
#[path = "queue_drain.rs"]
pub mod queue_drain;

pub(crate) use message_dispatch::intake as message_intake;

pub const OWNED_COMMANDS: &[&str] = &[
    "message.dispatch",
    "queued-run.reorder",
    "queued-run.edit",
    "queued-run.cancel",
    "thread.create",
    "notification.delivery.accept",
    "queue.resume",
    "queued-message.promote-to-steer",
    "queued-run.start",
    "thread.user-input.dismiss",
    "prepared-run.release",
    "prepared-run.progress",
    "prepared-run.fail",
    "prepared-run.retry",
    "runtime-request.respond",
    "runtime-request.delivery.fail",
];

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    match input.command.type_tag() {
        // Native imports ride on a slice not ported yet; committing the bare
        // thread would leave it without its provider thread.
        "thread.create" if input.command.field("importedNativeThread").is_some() => None,
        "thread.create" if input.command.field("initialMessage").is_some() => {
            Some(create_with_first_message(input))
        }
        "thread.create" => Some(super::thread_create::decide(input)),
        "message.dispatch" => Some(message_dispatch::decide(input)),
        "queued-run.reorder" => Some(reorder(input)),
        "queued-run.edit" => Some(edit(input)),
        "queued-run.cancel" => Some(cancel(input)),
        tag if tag.starts_with("prepared-run.") || tag.starts_with("runtime-request.") => {
            super::decide_run::decide_prepared_or_request(input)
        }
        _ => queue_control::decide(input),
    }
}

/// `dispatchOnce`'s `thread.create` case: the thread, then `dispatchMessage`
/// for `threadCreateInitialMessage`, in one plan, so no client sees the new
/// thread idle before its run exists. The message is decided against the
/// thread the first event creates, as `getProjectionWithPendingEvents` reads
/// it. It skips what `dispatchOnce`'s `message.dispatch` case checks (the
/// thread is new, so none of it applies) and the dispatch mode limit (a
/// thread that does not exist has no shell to limit).
fn create_with_first_message(input: DecideInput<'_>) -> Decided {
    let DecideInput {
        state,
        command,
        now,
        ids,
        policy,
    } = input;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let message = first_message_command(command).ok_or_else(refused)?;
    let mut plan = super::thread_create::decide(DecideInput {
        state,
        command,
        now: now.clone(),
        ids: &mut *ids,
        policy,
    })?;
    let created = plan
        .events
        .first()
        .map(|event| event.payload.clone())
        .ok_or_else(refused)?;
    let workspace_root = policy.project_workspace_root.clone().or_else(|| {
        let project = command.field("projectId").and_then(Value::as_str)?;
        policy
            .projects
            .iter()
            .find(|row| row.id == project)
            .map(|row| row.workspace_root.clone())
    });
    let policy = RuntimePolicy {
        dispatch_mode_limit: None,
        project_workspace_root: workspace_root,
        ..policy.clone()
    };
    let seeded = ThreadState {
        thread: Some(created),
        updated_at: now.clone(),
        ..ThreadState::default()
    };
    let sent = message_dispatch::decide(DecideInput {
        state: &seeded,
        command: &message,
        now,
        ids,
        policy: &policy,
    })?;
    plan.events.extend(sent.events);
    plan.effects.extend(sent.effects);
    plan.cancel_unsettled = sent.cancel_unsettled;
    plan.update_delegated_completion_only_run_id = sent.update_delegated_completion_only_run_id;
    Ok(plan)
}

/// `threadCreateInitialMessage`: the `message.dispatch` a first message
/// becomes, under the create command's id, model and provenance. A
/// `workspaceStrategy` defers the start instead of starting at once.
fn first_message_command(command: &ServerCommand) -> Option<ServerCommand> {
    let initial = command.field("initialMessage")?.as_object()?;
    let mut payload = Map::new();
    for (name, value) in initial {
        if name != "workspaceStrategy" {
            payload.insert(name.clone(), value.clone());
        }
    }
    payload.insert("type".into(), json!("message.dispatch"));
    payload.insert("commandId".into(), json!(command.command_id()));
    payload.insert("threadId".into(), json!(command.thread_id()));
    payload.insert(
        "modelSelection".into(),
        command.field("modelSelection")?.clone(),
    );
    payload.insert(
        "dispatchMode".into(),
        match initial.get("workspaceStrategy") {
            None => json!({"type": "start_immediately"}),
            Some(strategy) => json!({"type": "defer_start", "workspaceStrategy": strategy}),
        },
    );
    payload.insert("createdBy".into(), command.field("createdBy")?.clone());
    payload.insert(
        "creationSource".into(),
        command.field("creationSource")?.clone(),
    );
    ServerCommand::decode_internal(&Value::Object(payload)).ok()
}

struct Queued<'a> {
    id: &'a str,
    provider: &'a str,
    node: Option<&'a str>,
    ordinal: u64,
    position: Option<u64>,
    completion: bool,
    notification: bool,
    record: &'a Value,
}

fn reorder(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let reject = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let thread_id = command.thread_id().as_str();
    if input.state.thread.as_ref().and_then(record_id) != Some(thread_id) || input.state.deleted() {
        return Err(reject());
    }
    let moving_id = command.str_field("runId").map_err(|_| reject())?;
    let before = match command.body().get("beforeRunId") {
        Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
        _ => return Err(reject()),
    };
    let positive = |n: &Value| n.as_u64().filter(|n| *n > 0);
    let mut messages = HashMap::new();
    for message in &input.state.messages {
        if field(message, "role") == Some("user")
            && let Some(id) = record_id(message)
            && messages.insert(id, message).is_some()
        {
            return Err(reject());
        }
    }

    let mut runs = Vec::new();
    let mut ids = HashSet::new();
    for run in &input.state.runs {
        if field(run, "status") != Some("queued") {
            continue;
        }
        let id = record_id(run)
            .filter(|id| !id.is_empty())
            .ok_or_else(reject)?;
        if field(run, "threadId") != Some(thread_id) || !ids.insert(id) {
            return Err(reject());
        }
        // The original loads the user messages needed to distinguish ordinary
        // runs from automatic deliveries. Never guess when state is incomplete.
        let message = field(run, "userMessageId")
            .and_then(|id| messages.get(id))
            .ok_or_else(reject)?;
        let ordinal = run.get("ordinal").and_then(positive).ok_or_else(reject)?;
        let position = match run.get("queuePosition") {
            Some(value) if !value.is_null() => Some(positive(value).ok_or_else(reject)?),
            _ => None,
        };
        let provider = field(run, "providerInstanceId")
            .filter(|id| !id.is_empty())
            .ok_or_else(reject)?;
        let node = match run.get("rootNodeId") {
            Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
            _ => return Err(reject()),
        };
        runs.push(Queued {
            id,
            provider,
            node,
            ordinal,
            position,
            completion: message.get("delegatedCompletion").is_some(),
            notification: message.get("notification").is_some(),
            record: run,
        });
    }

    // QueuedRunOrder.ts sorts by position then ordinal. Its time-based
    // interleave preserves both partitions' internal order; the reorder
    // command immediately separates those partitions again. Sorting once and
    // partitioning here preserves the exact order without parsing timestamps.
    runs.sort_by_key(|run| (run.position.unwrap_or(run.ordinal), run.ordinal));
    let (automatic, mut ordinary): (Vec<_>, Vec<_>) =
        runs.into_iter().partition(|run| run.completion);
    let moving = ordinary
        .iter()
        .position(|run| run.id == moving_id && !run.notification)
        .ok_or_else(reject)?;
    let moving = ordinary.remove(moving);
    let index = if let Some(before) = before {
        ordinary
            .iter()
            .position(|run| run.id == before)
            .ok_or_else(reject)?
    } else {
        ordinary.len()
    };
    ordinary.insert(index, moving);

    let mut plan = Plan::accepted();
    for (index, run) in automatic.into_iter().chain(ordinary).enumerate() {
        let position = index as u64 + 1;
        if run.position == Some(position) {
            continue;
        }
        let mut payload = run.record.clone();
        payload["queuePosition"] = Value::from(position);
        let mut base = input.base().with_run(RunId::new(run.id));
        base.provider_instance_id = Some(ProviderInstanceId::new(run.provider));
        if let Some(node) = run.node {
            base = base.with_node(NodeId::new(node));
        }
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse("run.updated").expect("catalogued run update"),
            payload,
        ));
    }
    Ok(plan)
}

/// Owner edits can pin a model and retain or remove the message’s existing uploads.
fn edit(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let reject = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let thread = command.thread_id().as_str();
    if input.state.thread.as_ref().and_then(record_id) != Some(thread) || input.state.deleted() {
        return Err(reject());
    }

    let text = command
        .body()
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(reject)?;
    // Until the original goal parser and provider policy are ported, leave
    // slash edits unavailable. Preserve untrimmed text in the actual event.
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if trimmed.is_empty() || trimmed.starts_with('/') || command.field("context").is_some() {
        return Err(reject());
    }
    let run_id = command.str_field("runId").map_err(|_| reject())?;
    let run = unique(
        input
            .state
            .runs
            .iter()
            .filter(|run| record_id(run) == Some(run_id)),
    )
    .ok_or_else(reject)?;
    if field(run, "threadId") != Some(thread)
        || field(run, "status") != Some("queued")
        || run.get("outputSchema").is_some()
        || run.get("steerWhenReadyRunId").is_some()
    {
        return Err(reject());
    }
    let provider = field(run, "providerInstanceId")
        .filter(|id| !id.is_empty())
        .ok_or_else(reject)?;
    let node = match run.get("rootNodeId") {
        Some(Value::Null) => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.as_str()),
        _ => return Err(reject()),
    };
    let message_id = field(run, "userMessageId")
        .filter(|id| !id.is_empty())
        .ok_or_else(reject)?;
    let message = unique(
        input
            .state
            .messages
            .iter()
            .filter(|message| record_id(message) == Some(message_id)),
    )
    .ok_or_else(reject)?;
    let is_editable_row = |record: &Value| {
        field(record, "threadId") == Some(thread)
            && field(record, "runId") == Some(run_id)
            && record.get("attachments").is_some_and(Value::is_array)
            && record
                .get("context")
                .is_none_or(|context| context.is_object() && context.get("guest").is_none())
            && record
                .get("workflowScript")
                .is_none_or(|value| value.as_bool() == Some(false))
    };
    if !is_editable_row(message)
        || field(message, "role") != Some("user")
        || message.get("notification").is_some()
        || message.get("delegatedCompletion").is_some()
    {
        return Err(reject());
    }
    let mut candidates = input.state.turn_items.iter().filter(|item| {
        field(item, "type") == Some("user_message") && field(item, "messageId") == Some(message_id)
    });
    let item = candidates.next();
    if candidates.next().is_some()
        || item
            .is_some_and(|item| !is_editable_row(item) || record_id(item).is_none_or(str::is_empty))
    {
        return Err(reject());
    }

    use super::effect::{EffectRequest, PendingEffect};
    use crate::services::server_misc::attachments::{parse_thread_segment, to_safe_thread_segment};
    let mut plan = Plan::accepted();
    if let Some(attachments) = command.field("attachments") {
        let kept = attachments.as_array().ok_or_else(reject)?;
        let old = message["attachments"].as_array().ok_or_else(reject)?;
        let mut ids = HashSet::new();
        // A client cannot introduce an arbitrary disk reference or change an upload's metadata.
        for file in kept {
            if !old.contains(file) || !ids.insert(field(file, "id").ok_or_else(reject)?) {
                return Err(reject());
            }
        }
        let segment = to_safe_thread_segment(thread);
        let dropped: Vec<_> = old
            .iter()
            .filter_map(|file| field(file, "id"))
            .filter(|id| {
                !ids.contains(id) && segment.is_some() && parse_thread_segment(id) == segment
            })
            .collect();
        if !dropped.is_empty() {
            let request = EffectRequest::decode(&json!({
                "type":"attachment.cleanup","attachmentIds":dropped,"skipReferenced":true
            }))
            .map_err(|_| reject())?;
            plan.effects.push(PendingEffect::deterministic(
                command.command_id().clone(),
                command.thread_id().clone(),
                request,
            ));
        }
    }
    if let Some(raw) = command.field("modelSelection") {
        let selection = super::provider_switch::decode_selection(raw).ok_or_else(reject)?;
        if field(&selection, "instanceId") != Some(provider) {
            return Err(reject());
        }
        let mut updated = run.clone();
        updated["modelSelection"] = selection;
        let mut base = input.base().with_run(RunId::new(run_id));
        base.provider_instance_id = Some(ProviderInstanceId::new(provider));
        if let Some(node) = node {
            base = base.with_node(NodeId::new(node));
        }
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse("run.updated").expect("run update"),
            updated,
        ));
    }
    for (kind, row) in std::iter::once(("message.updated", message))
        .chain(item.map(|item| ("turn-item.updated", item)))
    {
        let mut payload = row.clone();
        if let Some(attachments) = command.field("attachments") {
            payload["attachments"] = attachments.clone();
        }
        if kind == "message.updated" && command.field("modelSelection").is_some() {
            payload
                .as_object_mut()
                .ok_or_else(reject)?
                .remove("followsThreadSelection");
        }
        payload["text"] = Value::from(text);
        payload["updatedAt"] = Value::from(input.now.as_str());
        let mut base = input.base().with_run(RunId::new(run_id));
        base.provider_instance_id = Some(ProviderInstanceId::new(provider));
        if let Some(node) = node {
            base = base.with_node(NodeId::new(node));
        }
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse(kind).expect("catalogued edit update"),
            payload,
        ));
    }
    Ok(plan)
}

/// Cancel an ordinary queued run. Guest-share and delegated-cohort
/// disposal are separate policies; never partially cancel those deliveries.
fn cancel(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let reject = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let thread = command.thread_id().as_str();
    if input.state.thread.as_ref().and_then(record_id) != Some(thread) || input.state.deleted() {
        return Err(reject());
    }

    let run_id = command.str_field("runId").map_err(|_| reject())?;
    if run_id.is_empty() {
        return Err(reject());
    }
    let run = unique(
        input
            .state
            .runs
            .iter()
            .filter(|run| record_id(run) == Some(run_id)),
    )
    .ok_or_else(reject)?;
    if field(run, "threadId") != Some(thread)
        || field(run, "status") != Some("queued")
        || run.get("delegatedCompletion").is_some()
    {
        return Err(reject());
    }
    let provider = field(run, "providerInstanceId")
        .filter(|id| !id.is_empty())
        .ok_or_else(reject)?;
    let message_id = field(run, "userMessageId")
        .filter(|id| !id.is_empty())
        .ok_or_else(reject)?;
    let message = unique(
        input
            .state
            .messages
            .iter()
            .filter(|row| record_id(row) == Some(message_id)),
    )
    .ok_or_else(reject)?;
    if field(message, "threadId") != Some(thread)
        || field(message, "runId") != Some(run_id)
        || field(message, "role") != Some("user")
        || message.get("delegatedCompletion").is_some()
        || message.get("notification").is_some()
        || message
            .get("context")
            .is_some_and(|context| !context.is_object() || context.get("guest").is_some())
    {
        return Err(reject());
    }

    let nullable_id = |key: &str| match run.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if !id.is_empty() => Ok(Some(id.as_str())),
        _ => Err(reject()),
    };
    let node_id = nullable_id("rootNodeId")?;
    let attempt_id = nullable_id("activeAttemptId")?;
    let node = node_id
        .map(|id| {
            unique(
                input
                    .state
                    .nodes
                    .iter()
                    .filter(|row| record_id(row) == Some(id)),
            )
            .filter(|row| {
                field(row, "threadId") == Some(thread)
                    && field(row, "runId") == Some(run_id)
                    && field(row, "rootNodeId") == Some(id)
                    && row.get("parentNodeId").is_some_and(Value::is_null)
            })
            .ok_or_else(reject)
        })
        .transpose()?;
    let attempt = attempt_id
        .map(|id| {
            unique(
                input
                    .state
                    .attempts
                    .iter()
                    .filter(|row| record_id(row) == Some(id)),
            )
            .filter(|row| {
                node_id.is_some()
                    && field(row, "rootNodeId") == node_id
                    && field(row, "runId") == Some(run_id)
                    && field(row, "providerInstanceId") == Some(provider)
            })
            .ok_or_else(reject)
        })
        .transpose()?;

    let mut plan = Plan::accepted();
    for (kind, row) in std::iter::once(("run.updated", run))
        .chain(attempt.map(|row| ("run-attempt.updated", row)))
        .chain(node.map(|row| ("node.updated", row)))
    {
        let mut payload = row.clone();
        payload["status"] = Value::from("cancelled");
        payload["completedAt"] = Value::from(input.now.as_str());
        if kind == "run.updated" {
            payload["queuePosition"] = Value::Null;
        }
        let mut base = input.base().with_run(RunId::new(run_id));
        base.provider_instance_id = Some(ProviderInstanceId::new(provider));
        if let Some(id) = node_id {
            base = base.with_node(NodeId::new(id));
        }
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse(kind).expect("catalogued cancellation update"),
            payload,
        ));
    }
    Ok(plan)
}

fn unique<T>(mut records: impl Iterator<Item = T>) -> Option<T> {
    let first = records.next()?;
    records.next().is_none().then_some(first)
}
