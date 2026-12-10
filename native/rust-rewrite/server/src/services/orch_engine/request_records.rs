//! `thread.created.record` and the four card records an agent's ask writes:
//! `secret_request.record`, `feedback_request.record`,
//! `handoff_request.record` and `link_request.record`.
//!
//! Ported from `Orchestrator.ts`: `dispatchCreatedThreadRecord`,
//! `dispatchSecretRequestRecord`, `dispatchFeedbackRequestRecord`,
//! `dispatchHandoffRequestRecord` and `dispatchLinkRequestRecord` with
//! `askedForLinkedMachine`. The card records read their thread through
//! `getRunCardRecords` or a turn-item-type filter, so an existing card is only
//! ever found among items of its own type.
//!
//! A link answer that carries a `wake` sends the agent a notification through
//! `dispatchMessage` in the same commit; message notifications are not ported,
//! so that case is refused as unported and nothing is recorded.

use serde_json::{Map, Value, json};

use super::command::ServerCommand;
use super::decide_run::run_state::{
    At, by_id, is_active_run, next_turn_item_ordinal, push, stop_reached,
};
use super::decide_run::stop::encode_id_component;
use super::decider::DecideInput;
use super::errors::Rejection;
use super::fork::provider_turn_for_run;
use super::ids::ThreadId;
use super::plan::{Decided, Plan};
use super::state::{ThreadState, field, record_id};

/// The thread `execute` loads into `RuntimePolicy::fork_source` beside the
/// keyed one: `thread.created.record` reads its target's projection too.
pub fn target_thread_id(command: &ServerCommand) -> Option<ThreadId> {
    match command.type_tag() {
        "thread.created.record" => command.opt_id_field("targetThreadId").ok()?,
        _ => None,
    }
}

fn refused(command: &ServerCommand, cause: impl Into<String>) -> Rejection {
    invalid(command).caused(cause)
}

fn invalid(command: &ServerCommand) -> Rejection {
    Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    }
}

fn missing_projection(thread_id: &ThreadId) -> Rejection {
    Rejection::Projection {
        thread_id: thread_id.clone(),
    }
    .caused(format!(
        "No orchestration projection exists for thread {thread_id}."
    ))
}

/// `getThreadRecords` (or `getRunCardRecords`) on a thread with no projection.
fn thread_row<'a>(state: &'a ThreadState, thread_id: &ThreadId) -> Result<&'a Value, Rejection> {
    state
        .thread
        .as_ref()
        .ok_or_else(|| missing_projection(thread_id))
}

fn str_field<'a>(command: &'a ServerCommand, name: &str) -> Result<&'a str, Rejection> {
    command.str_field(name).map_err(|_| invalid(command))
}

/// A field as JavaScript reads it off a record: `undefined` and `null` are
/// both nullish to `??`.
fn present<'a>(record: Option<&'a Value>, name: &str) -> Option<&'a Value> {
    record
        .and_then(|record| record.get(name))
        .filter(|value| !value.is_null())
}

fn or_null(value: Option<&Value>) -> Value {
    value.cloned().unwrap_or(Value::Null)
}

/// `{ ...(command.x === undefined ? {} : { x: command.x }) }` for each name.
fn copy_optional(object: &mut Map<String, Value>, command: &ServerCommand, names: &[&str]) {
    for name in names {
        if let Some(value) = command.body().get(*name) {
            object.insert((*name).to_owned(), value.clone());
        }
    }
}

/// The card of `card_type` this command answers. The original reads only that
/// type's items, so an item of another type under the same id is not found.
fn existing_card<'a>(
    state: &'a ThreadState,
    card_type: &str,
    turn_item_id: &str,
) -> Option<&'a Value> {
    state.turn_items.iter().find(|item| {
        field(item, "type") == Some(card_type) && record_id(item) == Some(turn_item_id)
    })
}

fn provider_turn_id(state: &ThreadState, run: &Value) -> Value {
    or_null(provider_turn_for_run(state, run).and_then(|turn| turn.get("id")))
}

/// `thread.unsnoozed` before a card's answer, when the answer clears a snooze.
fn unsnooze(plan: &mut Plan, input: &mut DecideInput<'_>, thread: &Value) {
    let mut payload = thread.as_object().cloned().unwrap_or_default();
    payload.insert("snoozedUntil".into(), Value::Null);
    payload.insert("snoozedAt".into(), Value::Null);
    payload.insert("updatedAt".into(), json!(input.now));
    push(
        plan,
        input,
        "thread.unsnoozed",
        At {
            instance: field(thread, "providerInstanceId"),
            ..At::default()
        },
        Value::Object(payload),
    );
}

/// `projection.thread.snoozedUntil != null`.
fn snoozed(thread: &Value) -> bool {
    present(Some(thread), "snoozedUntil").is_some()
}

/// `dispatchCreatedThreadRecord`.
pub fn created_thread_record(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let parent = thread_row(state, command.thread_id())?;
    let target_id: ThreadId = command
        .id_field("targetThreadId")
        .map_err(|_| invalid(command))?;
    let target = input
        .policy
        .fork_source
        .as_ref()
        .and_then(|target| target.thread.as_ref().map(|thread| (target, thread)));
    let Some((target_state, target)) = target else {
        return Err(missing_projection(&target_id));
    };
    let run_id = str_field(command, "parentRunId")?;
    let node_id = str_field(command, "parentNodeId")?;
    let run = by_id(&state.runs, run_id);
    let node = by_id(&state.nodes, node_id);
    let (Some(run), Some(node)) = (run, node) else {
        return Err(refused(
            command,
            format!("Parent node {node_id} is not the root of run {run_id}."),
        ));
    };
    if field(node, "runId") != Some(run_id) || field(run, "rootNodeId") != Some(node_id) {
        return Err(refused(
            command,
            format!("Parent node {node_id} is not the root of run {run_id}."),
        ));
    }
    if parent.get("projectId") != target.get("projectId") {
        return Err(refused(
            command,
            format!("Target thread {target_id} belongs to another project."),
        ));
    }
    let target_run_id = command
        .body()
        .get("targetRunId")
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(target_run) = target_run_id.as_str()
        && by_id(&target_state.runs, target_run).is_none()
    {
        return Err(refused(
            command,
            format!("Target run {target_run} does not belong to thread {target_id}."),
        ));
    }
    let now = json!(input.now);
    let mut plan = Plan::default();
    let ordinal = next_turn_item_ordinal(state, &plan);
    let selection = target.get("modelSelection");
    let payload = json!({
        "id": format!(
            "turn-item:created-thread:{}",
            encode_id_component(command.command_id().as_str())
        ),
        "threadId": command.thread_id(), "runId": run_id, "nodeId": node_id,
        "providerThreadId": or_null(run.get("providerThreadId")),
        "providerTurnId": provider_turn_id(state, run),
        "nativeItemRef": null, "parentItemId": null, "ordinal": ordinal,
        "status": "completed", "title": or_null(target.get("title")),
        "startedAt": now, "completedAt": now, "updatedAt": now,
        "type": "thread_created", "targetThreadId": target_id,
        "targetRunId": target_run_id,
        "targetProviderInstanceId": or_null(selection.and_then(|s| s.get("instanceId"))),
        "targetModel": or_null(selection.and_then(|s| s.get("model"))),
    });
    push(
        &mut plan,
        &mut input,
        "turn-item.updated",
        At {
            run: Some(run_id),
            node: Some(node_id),
            instance: field(run, "providerInstanceId"),
            ..At::default()
        },
        payload,
    );
    Ok(plan)
}

/// The fields every card record shares, in the original's key order.
struct CardBase<'a> {
    turn_item_id: &'a str,
    run_id: &'a str,
    node_id: Value,
    provider_thread_id: Value,
    provider_turn_id: Value,
    ordinal: Value,
    status: &'a str,
    title: Value,
    started_at: Value,
    pending: bool,
}

impl CardBase<'_> {
    fn object(&self, input: &DecideInput<'_>) -> Map<String, Value> {
        let now = json!(input.now);
        let value = json!({
            "id": self.turn_item_id, "threadId": input.command.thread_id(),
            "runId": self.run_id, "nodeId": self.node_id,
            "providerThreadId": self.provider_thread_id,
            "providerTurnId": self.provider_turn_id,
            "nativeItemRef": null, "parentItemId": null, "ordinal": self.ordinal,
            "status": self.status, "title": self.title, "startedAt": self.started_at,
            "completedAt": if self.pending { Value::Null } else { now.clone() },
            "updatedAt": now,
        });
        value.as_object().cloned().unwrap_or_default()
    }
}

/// `dispatchSecretRequestRecord`.
pub fn secret_request_record(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread = thread_row(state, command.thread_id())?;
    let run_id = str_field(command, "runId")?;
    let command_node = str_field(command, "nodeId")?;
    let turn_item_id = str_field(command, "turnItemId")?;
    let secret_status = str_field(command, "secretStatus")?;
    let Some(run) = by_id(&state.runs, run_id) else {
        return Err(refused(command, format!("Run {run_id} was not found.")));
    };
    let existing = existing_card(state, "secret_request", turn_item_id);
    if existing.is_none() && field(run, "rootNodeId") != Some(command_node) {
        return Err(refused(
            command,
            format!("Node {command_node} is not the root of run {run_id}."),
        ));
    }
    if existing.is_some_and(|card| field(card, "runId") != Some(run_id)) {
        return Err(refused(
            command,
            format!("Secret request {turn_item_id} belongs to another run."),
        ));
    }
    let node_id = present(existing, "nodeId")
        .cloned()
        .unwrap_or_else(|| json!(command_node));
    let unchanged = existing.is_some_and(|card| {
        field(card, "secretStatus") != Some("pending") || secret_status == "pending"
    });
    let pending = secret_status == "pending";
    let mut plan = Plan::default();
    let turn_item = match existing.filter(|_| unchanged) {
        Some(card) => card.clone(),
        None => {
            let (provider_thread_id, provider_turn_id) = match existing {
                None => (
                    or_null(run.get("providerThreadId")),
                    provider_turn_id(state, run),
                ),
                Some(card) => (
                    or_null(card.get("providerThreadId")),
                    or_null(card.get("providerTurnId")),
                ),
            };
            let mut item = CardBase {
                turn_item_id,
                run_id,
                node_id: node_id.clone(),
                provider_thread_id,
                provider_turn_id,
                ordinal: card_ordinal(state, &plan, existing),
                status: if pending {
                    "waiting"
                } else if secret_status == "saved" {
                    "completed"
                } else {
                    "cancelled"
                },
                title: or_null(command.body().get("label")),
                started_at: started_at(existing, &input),
                pending,
            }
            .object(&input);
            item.insert("type".into(), json!("secret_request"));
            item.insert("label".into(), or_null(command.body().get("label")));
            item.insert("reason".into(), or_null(command.body().get("reason")));
            copy_optional(
                &mut item,
                command,
                &["url", "placeholder", "delivery", "fields"],
            );
            item.insert("secretStatus".into(), json!(secret_status));
            Value::Object(item)
        }
    };
    if !unchanged && secret_status == "saved" && snoozed(thread) {
        unsnooze(&mut plan, &mut input, thread);
    }
    push(
        &mut plan,
        &mut input,
        "turn-item.updated",
        At {
            run: Some(run_id),
            node: node_id.as_str(),
            instance: field(run, "providerInstanceId"),
            ..At::default()
        },
        turn_item,
    );
    Ok(plan)
}

/// `existing?.ordinal ?? (yield* nextTurnItemOrdinal(projection))`.
fn card_ordinal(state: &ThreadState, plan: &Plan, existing: Option<&Value>) -> Value {
    present(existing, "ordinal")
        .cloned()
        .unwrap_or_else(|| json!(next_turn_item_ordinal(state, plan)))
}

/// `existing?.startedAt ?? now`.
fn started_at(existing: Option<&Value>, input: &DecideInput<'_>) -> Value {
    present(existing, "startedAt")
        .cloned()
        .unwrap_or_else(|| json!(input.now))
}

/// What `dispatchFeedbackRequestRecord` and `dispatchHandoffRequestRecord`
/// share: the run and card checks, and the card's base fields.
struct Answer<'a> {
    run: &'a Value,
    existing: Option<&'a Value>,
    node_id: Value,
}

/// The checks after the decided-card guards, which differ per card.
fn answer_run<'a>(
    command: &ServerCommand,
    state: &'a ThreadState,
    existing: Option<&'a Value>,
) -> Result<Answer<'a>, Rejection> {
    let run_id = str_field(command, "runId")?;
    let command_node = str_field(command, "nodeId")?;
    let Some(run) = by_id(&state.runs, run_id) else {
        return Err(refused(command, format!("Run {run_id} does not exist.")));
    };
    if existing.is_none() && field(run, "rootNodeId") != Some(command_node) {
        return Err(refused(
            command,
            format!("Node {command_node} is not the root of run {run_id}."),
        ));
    }
    let node_id = present(existing, "nodeId")
        .cloned()
        .unwrap_or_else(|| json!(command_node));
    Ok(Answer {
        run,
        existing,
        node_id,
    })
}

fn answer_base<'a>(
    input: &DecideInput<'_>,
    answer: &Answer<'_>,
    turn_item_id: &'a str,
    run_id: &'a str,
    status: &'a str,
    title: &str,
    pending: bool,
) -> Map<String, Value> {
    let state = input.state;
    CardBase {
        turn_item_id,
        run_id,
        node_id: answer.node_id.clone(),
        provider_thread_id: present(answer.existing, "providerThreadId")
            .or_else(|| answer.run.get("providerThreadId"))
            .cloned()
            .unwrap_or(Value::Null),
        provider_turn_id: match answer.existing {
            None => provider_turn_id(state, answer.run),
            Some(card) => or_null(card.get("providerTurnId")),
        },
        ordinal: card_ordinal(state, &Plan::default(), answer.existing),
        status,
        title: json!(title),
        started_at: started_at(answer.existing, input),
        pending,
    }
    .object(input)
}

fn push_answer(
    plan: &mut Plan,
    input: &mut DecideInput<'_>,
    answer: &Answer<'_>,
    run_id: &str,
    item: Map<String, Value>,
) {
    push(
        plan,
        input,
        "turn-item.updated",
        At {
            run: Some(run_id),
            node: answer.node_id.as_str(),
            instance: field(answer.run, "providerInstanceId"),
            ..At::default()
        },
        Value::Object(item),
    );
}

/// `dispatchFeedbackRequestRecord`.
pub fn feedback_request_record(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    thread_row(state, command.thread_id())?;
    let run_id = str_field(command, "runId")?;
    let turn_item_id = str_field(command, "turnItemId")?;
    let feedback_status = str_field(command, "feedbackStatus")?;
    let existing = existing_card(state, "feedback_request", turn_item_id);
    if existing.is_some_and(|card| field(card, "runId") != Some(run_id)) {
        return Err(refused(
            command,
            format!("Turn item {turn_item_id} is not a feedback report of run {run_id}."),
        ));
    }
    if existing.is_some_and(|card| field(card, "feedbackStatus") != Some("pending"))
        || (existing.is_some() && feedback_status == "pending")
    {
        return Ok(Plan::default());
    }
    let answer = answer_run(command, state, existing)?;
    let pending = feedback_status == "pending";
    let status = if pending {
        "waiting"
    } else if feedback_status == "sent" {
        "completed"
    } else {
        "cancelled"
    };
    let mut item = answer_base(
        &input,
        &answer,
        turn_item_id,
        run_id,
        status,
        "Feedback for the T3 team",
        pending,
    );
    item.insert("type".into(), json!("feedback_request"));
    item.insert("preview".into(), or_null(command.body().get("preview")));
    copy_optional(&mut item, command, &["conversationTrace"]);
    item.insert("feedbackStatus".into(), json!(feedback_status));
    let mut plan = Plan::default();
    push_answer(&mut plan, &mut input, &answer, run_id, item);
    Ok(plan)
}

/// `dispatchHandoffRequestRecord`.
pub fn handoff_request_record(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    thread_row(state, command.thread_id())?;
    let run_id = str_field(command, "runId")?;
    let turn_item_id = str_field(command, "turnItemId")?;
    let handoff_status = str_field(command, "handoffStatus")?;
    let existing = existing_card(state, "handoff_request", turn_item_id);
    if existing.is_some_and(|card| field(card, "runId") != Some(run_id)) {
        return Err(refused(
            command,
            format!("Turn item {turn_item_id} is not a move request of run {run_id}."),
        ));
    }
    if existing.is_some_and(|card| field(card, "handoffStatus") != Some("pending")) {
        if handoff_status == "declined" {
            return Err(refused(
                command,
                "This request to move the thread was already answered.",
            ));
        }
        return Ok(Plan::default());
    }
    if existing.is_some() && handoff_status == "pending" {
        return Ok(Plan::default());
    }
    let answer = answer_run(command, state, existing)?;
    let pending = handoff_status == "pending";
    let status = if pending {
        "waiting"
    } else if handoff_status == "accepted" {
        "completed"
    } else {
        "cancelled"
    };
    let mut item = answer_base(
        &input,
        &answer,
        turn_item_id,
        run_id,
        status,
        "Move this thread",
        pending,
    );
    item.insert("type".into(), json!("handoff_request"));
    copy_optional(
        &mut item,
        command,
        &["environmentId", "label", "projectId", "continuationPrompt"],
    );
    item.insert("handoffStatus".into(), json!(handoff_status));
    copy_optional(
        &mut item,
        command,
        &["acceptedEnvironmentId", "acceptedLabel"],
    );
    let mut plan = Plan::default();
    push_answer(&mut plan, &mut input, &answer, run_id, item);
    Ok(plan)
}

/// JavaScript's `text?.trim().toLowerCase() ?? ""`.
fn normalize(text: Option<&Value>) -> String {
    text.and_then(Value::as_str)
        .map(|text| text.trim_matches(super::delegate::js_space).to_lowercase())
        .unwrap_or_default()
}

/// `askedForLinkedMachine`.
fn asked_for_linked_machine(card: &Value, linked: &ServerCommand) -> bool {
    let body = linked.body();
    if card.get("requestedAccess") != body.get("requestedAccess") {
        return false;
    }
    if let Some(environment) = card.get("environmentId") {
        return Some(environment) == body.get("linkedEnvironmentId");
    }
    if let Some(url) = card.get("url") {
        return body.get("url") == Some(url);
    }
    let hint = normalize(card.get("hint"));
    !hint.is_empty()
        && hint == normalize(body.get("hint"))
        && hint == normalize(body.get("linkedLabel"))
}

/// `dispatchLinkRequestRecord`.
pub fn link_request_record(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread = thread_row(state, command.thread_id())?;
    let run_id = str_field(command, "runId")?;
    let command_node = str_field(command, "nodeId")?;
    let turn_item_id = str_field(command, "turnItemId")?;
    let link_status = str_field(command, "linkStatus")?;
    let Some(run) = by_id(&state.runs, run_id) else {
        return Err(refused(command, format!("Run {run_id} was not found.")));
    };
    let existing = existing_card(state, "link_request", turn_item_id);
    if existing.is_some_and(|card| field(card, "runId") != Some(run_id)) {
        return Err(refused(
            command,
            format!("Link request {turn_item_id} belongs to another run."),
        ));
    }
    if existing.is_none() && field(run, "rootNodeId") != Some(command_node) {
        return Err(refused(
            command,
            format!("Node {command_node} is not the root of run {run_id}."),
        ));
    }
    if existing.is_none() && (!is_active_run(run) || stop_reached(state, run_id)) {
        return Err(refused(command, format!("Run {run_id} is not active.")));
    }
    let node_id = present(existing, "nodeId")
        .cloned()
        .unwrap_or_else(|| json!(command_node));
    let unchanged = existing.is_some_and(|card| {
        field(card, "linkStatus") != Some("pending") || link_status == "pending"
    });
    let pending = link_status == "pending";
    let mut plan = Plan::default();
    let turn_item = match existing.filter(|_| unchanged) {
        Some(card) => card.clone(),
        None => {
            let mut item: Map<String, Value> = command
                .body()
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "type" | "commandId" | "turnItemId" | "answeringTurnItemIds" | "wake"
                    )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            item.insert("id".into(), json!(turn_item_id));
            match existing {
                None => {
                    item.insert(
                        "providerThreadId".into(),
                        or_null(run.get("providerThreadId")),
                    );
                    item.insert("providerTurnId".into(), provider_turn_id(state, run));
                }
                Some(card) => {
                    item.insert("nodeId".into(), or_null(card.get("nodeId")));
                    item.insert(
                        "providerThreadId".into(),
                        or_null(card.get("providerThreadId")),
                    );
                    item.insert("providerTurnId".into(), or_null(card.get("providerTurnId")));
                }
            }
            item.insert("nativeItemRef".into(), Value::Null);
            item.insert("parentItemId".into(), Value::Null);
            item.insert("ordinal".into(), card_ordinal(state, &plan, existing));
            let status = match link_status {
                "pending" => "waiting",
                "linked" => "completed",
                "failed" => "failed",
                _ => "cancelled",
            };
            item.insert("status".into(), json!(status));
            let nullish = |name| command.body().get(name).filter(|value| !value.is_null());
            let title = nullish("label")
                .or_else(|| nullish("url"))
                .cloned()
                .unwrap_or_else(|| json!("Link an environment"));
            item.insert("title".into(), title);
            item.insert("startedAt".into(), started_at(existing, &input));
            item.insert(
                "completedAt".into(),
                if pending {
                    Value::Null
                } else {
                    json!(input.now)
                },
            );
            item.insert("updatedAt".into(), json!(input.now));
            item.insert("type".into(), json!("link_request"));
            Value::Object(item)
        }
    };
    let linked = !unchanged && link_status == "linked";
    if linked && snoozed(thread) {
        unsnooze(&mut plan, &mut input, thread);
    }
    let ordinal = turn_item.get("ordinal").and_then(Value::as_f64);
    push(
        &mut plan,
        &mut input,
        "turn-item.updated",
        At {
            run: Some(run_id),
            node: node_id.as_str(),
            instance: field(run, "providerInstanceId"),
            ..At::default()
        },
        turn_item,
    );
    if linked {
        let answering = command
            .body()
            .get("answeringTurnItemIds")
            .and_then(Value::as_array);
        for item in &state.turn_items {
            let later = matches!(
                (item.get("ordinal").and_then(Value::as_f64), ordinal),
                (Some(item), Some(linked)) if item >= linked
            );
            if field(item, "type") != Some("link_request")
                || field(item, "linkStatus") != Some("pending")
                || later
                || answering.is_some_and(|ids| ids.iter().any(|id| id.as_str() == record_id(item)))
                || !asked_for_linked_machine(item, command)
            {
                continue;
            }
            let mut closed = item.as_object().cloned().unwrap_or_default();
            closed.insert("status".into(), json!("cancelled"));
            closed.insert("linkStatus".into(), json!("cancelled"));
            closed.insert("completedAt".into(), json!(input.now));
            closed.insert("updatedAt".into(), json!(input.now));
            push(
                &mut plan,
                &mut input,
                "turn-item.updated",
                At {
                    run: field(item, "runId"),
                    node: field(item, "nodeId"),
                    ..At::default()
                },
                Value::Object(closed),
            );
        }
    }
    let wakes = command.body().contains_key("wake")
        && !unchanged
        && thread.get("archivedAt") == Some(&Value::Null)
        && thread.get("deletedAt") == Some(&Value::Null);
    if wakes {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    Ok(plan)
}
