//! Answering a provider's approval or question, and recording an answer whose
//! delivery failed.
//!
//! Ported from `Orchestrator.ts`: `dispatchRuntimeRequestRespond` (with
//! `getRuntimeResponseContext` and `decodeUserInputAnswers`) and
//! `dispatchRuntimeRequestDeliveryFail`. A live answer is delivered by the
//! `runtime-request.respond` effect, as in the original. A question answered by
//! message sends that message into the thread through `dispatchMessage`, after
//! checking the project's provider enablement; neither is ported, so that path
//! is refused as unported once its own checks pass.

use serde_json::{Map, Value, json};

use super::super::decider::DecideInput;
use super::super::effect::{EffectKind, EffectRequest, PendingEffect};
use super::super::errors::{MovedState, Rejection};
use super::super::ids::EffectId;
use super::super::plan::{Decided, Plan};
use super::super::state::{field, record_id};
use super::prepared_run::encode;
use super::run_state::{At, by_id, next_turn_item_ordinal, push, status};
use crate::services::orchestration::decode::js_trim;

/// `RUNTIME_REQUEST_DELIVERY_FAILED_MESSAGE`.
const DELIVERY_FAILED: &str = "T3 Code could not confirm that your answer reached the agent. \
                               If the run stays stuck, stop it and try again.";

pub(crate) fn decide(input: DecideInput<'_>) -> Decided {
    let command = input.command;
    if input.policy.dispatch_mode_limit.is_some() {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    match command.type_tag() {
        "runtime-request.respond" => respond(input),
        _ => delivery_fail(input),
    }
}

fn rejected(input: &DecideInput<'_>) -> Rejection {
    Rejection::Dispatch {
        command_id: input.command.command_id().clone(),
        command_type: input.command.type_tag().to_owned(),
    }
}

fn missing_thread(input: &DecideInput<'_>) -> String {
    format!(
        "No orchestration projection exists for thread {}.",
        input.command.thread_id()
    )
}

/// `getRuntimeResponseContext`'s node and item for a request.
fn request_context<'a>(
    input: &DecideInput<'a>,
    request: &'a Value,
) -> (Option<&'a Value>, Option<&'a Value>) {
    let state = input.state;
    let node_id = field(request, "nodeId");
    let node = node_id.and_then(|id| by_id(&state.nodes, id));
    let item = state.turn_items.iter().find(|item| {
        node_id.is_some()
            && field(item, "nodeId") == node_id
            && matches!(
                field(item, "type"),
                Some("approval_request" | "user_input_request")
            )
            && item.get("requestId") == request.get("id")
    });
    (node, item)
}

/// `decodeUserInputAnswers`, then the original's unwrapping of
/// `{ answers: [...] }`. A refusal carries the schema's own message.
fn decode_answers(answers: &Value) -> Result<Value, String> {
    let Some(entries) = answers.as_object() else {
        return Err("Expected object".to_owned());
    };
    let mut decoded = Map::new();
    for (key, answer) in entries {
        let at = format!("  at [{}]", serde_json::to_string(key).unwrap_or_default());
        let strings =
            |list: &Vec<Value>, at: &str| match list.iter().position(|value| !value.is_string()) {
                Some(index) => Err(format!("Expected string\n{at}[{index}]")),
                None => Ok(Value::Array(list.clone())),
            };
        let value = match answer {
            Value::String(_) => answer.clone(),
            Value::Array(list) => strings(list, &at)?,
            Value::Object(object) => match object.get("answers") {
                None => return Err(format!("Missing key\n{at}[\"answers\"]")),
                Some(Value::Array(list)) => strings(list, &format!("{at}[\"answers\"]"))?,
                Some(_) => return Err(format!("Expected array\n{at}[\"answers\"]")),
            },
            _ => return Err(format!("Expected string | array | object\n{at}")),
        };
        decoded.insert(key.clone(), value);
    }
    Ok(Value::Object(decoded))
}

fn set(record: &mut Value, key: &str, value: Value) {
    if let Some(object) = record.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

/// `dispatchRuntimeRequestRespond`.
fn respond(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    let Some(stored_thread) = state.thread.as_ref() else {
        return Err(Rejection::Projection {
            thread_id: command.thread_id().clone(),
        }
        .caused(missing_thread(&input)));
    };
    let request_id = command
        .field("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(request) = by_id(&state.runtime_requests, request_id) else {
        return Err(rejected(&input).caused(format!("Runtime request {request_id} was not found.")));
    };
    if status(request) != Some("pending") {
        let status = request.get("status").and_then(Value::as_str);
        return Err(rejected(&input).caused(format!(
            "Runtime request {request_id} is {}.",
            status.unwrap_or("undefined")
        )));
    }
    let capability = request.get("responseCapability").unwrap_or(&Value::Null);
    let capability_type = field(capability, "type");
    if capability_type == Some("not_resumable") {
        let reason = field(capability, "reason").unwrap_or_default();
        return Err(rejected(&input).caused(reason));
    }
    let kind = field(request, "kind");
    let decision = command.field("decision").and_then(Value::as_str);
    let feedback = command.field("feedback").and_then(Value::as_str);
    if let Some(feedback) = feedback
        && (capability_type != Some("live")
            || capability.get("supportsFeedback") != Some(&Value::Bool(true))
            || kind == Some("user_input")
            || decision != Some("decline")
            || js_trim(feedback).is_empty())
    {
        return Err(rejected(&input)
            .caused("Feedback requires a live approval that supports it and a decline decision."));
    }
    let session_id = match capability_type {
        Some("live") => field(capability, "providerSessionId"),
        _ => None,
    };
    let session = session_id.and_then(|id| by_id(&state.provider_sessions, id));
    if let Some(session_id) = session_id
        && session.is_none()
    {
        return Err(
            rejected(&input).caused(format!("Provider session {session_id} was not found."))
        );
    }
    let mut answers = command.field("answers").cloned();
    if kind == Some("user_input")
        && let Some(raw) = &answers
    {
        answers = Some(decode_answers(raw).map_err(|cause| rejected(&input).caused(cause))?);
    }

    let (node, item) = request_context(&input, request);
    let questions: Vec<&Value> = item
        .filter(|item| field(item, "type") == Some("user_input_request"))
        .and_then(|item| item.get("questions"))
        .and_then(Value::as_array)
        .map(|questions| questions.iter().collect())
        .unwrap_or_default();
    let is_question = item.is_some_and(|item| field(item, "type") == Some("user_input_request"));
    // Adapters forward answer keys verbatim, so a key that names no question is lost silently.
    if capability_type == Some("live")
        && is_question
        && let Some(Value::Object(entries)) = &answers
        && let Some(unknown) = entries.keys().find(|key| {
            !questions
                .iter()
                .any(|question| field(question, "id") == Some(key.as_str()))
        })
    {
        return Err(rejected(&input).caused(format!(
            "No question has the id \"{unknown}\". Key each answer by a question id."
        )));
    }
    let cancelled = matches!(decision, Some("decline" | "cancel"));
    let node_status = if cancelled { "cancelled" } else { "completed" };
    if capability_type == Some("message") && !cancelled {
        if !is_question {
            return Err(rejected(&input).caused("The question for this request was not found."));
        }
        if let Some(handoff) = stored_thread.get("handoff") {
            let moved = match field(handoff, "state") {
                Some("departing") => Some(MovedState::Departing),
                Some("departed") => Some(MovedState::Departed),
                _ => None,
            };
            if let Some(moved) = moved {
                return Err(Rejection::ThreadMoved {
                    command_id: command.command_id().clone(),
                    thread_id: command.thread_id().clone(),
                    label: field(handoff, "label").unwrap_or_default().to_owned(),
                    state: moved,
                });
            }
        }
        // The provider-enablement check and the answer's `dispatchMessage`.
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }

    let now = input.now.clone();
    let mut resolved = request.clone();
    set(&mut resolved, "status", json!("resolved"));
    set(&mut resolved, "resolvedAt", json!(now));
    if let Some(decision) = decision {
        set(&mut resolved, "decision", json!(decision));
    }
    if let Some(feedback) = feedback {
        set(&mut resolved, "feedback", json!(feedback));
    }
    if let Some(answers) = &answers {
        set(&mut resolved, "answers", answers.clone());
    }
    let request_node_id = field(request, "nodeId");
    let node_run = node.and_then(|node| field(node, "runId"));
    let mut plan = Plan::accepted();
    if let Some(feedback) = feedback {
        let message_id = format!("approval-feedback:{request_id}");
        let at = At {
            run: node_run,
            node: request_node_id,
            ..At::default()
        };
        let message = json!({
            "id": message_id, "threadId": command.thread_id(), "runId": node_run,
            "nodeId": request_node_id, "role": "user", "text": feedback, "attachments": [],
            "streaming": false, "createdBy": "user", "creationSource": "server",
            "createdAt": now, "updatedAt": now,
        });
        push(&mut plan, &mut input, "message.updated", at, message);
        let provider_thread_id = item
            .and_then(|item| field(item, "providerThreadId"))
            .or_else(|| node.and_then(|node| field(node, "providerThreadId")));
        let turn_item = json!({
            "id": format!("turn-item:message:{}", encode(&message_id)),
            "threadId": command.thread_id(), "runId": node_run, "nodeId": request_node_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": request.get("providerTurnId"),
            "nativeItemRef": null, "parentItemId": null,
            "ordinal": next_turn_item_ordinal(state, &Plan::accepted()),
            "status": "completed", "title": null,
            "startedAt": now, "completedAt": now, "updatedAt": now,
            "type": "user_message", "messageId": message_id, "inputIntent": "steer",
            "text": feedback, "attachments": [], "createdBy": "user", "creationSource": "server",
        });
        push(&mut plan, &mut input, "turn-item.updated", at, turn_item);
    }
    let driver = session.and_then(|session| field(session, "driver"));
    let instance = session.and_then(|session| field(session, "providerInstanceId"));
    let at = At {
        run: node_run,
        node: request_node_id,
        driver,
        instance,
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
        set(&mut payload, "status", json!(node_status));
        set(&mut payload, "completedAt", json!(now));
        let at = At {
            run: node_run,
            node: record_id(node),
            driver,
            instance,
        };
        push(&mut plan, &mut input, "node.updated", at, payload);
    }
    if let Some(item) = item {
        let mut payload = item.clone();
        if is_question && let Some(answers) = &answers {
            let text_by_id: Map<String, Value> = questions
                .iter()
                .filter_map(|question| {
                    Some((
                        field(question, "id")?.to_owned(),
                        question.get("question")?.clone(),
                    ))
                })
                .collect();
            let attachments = command
                .field("attachmentsByQuestionId")
                .cloned()
                .unwrap_or_else(|| json!({}));
            set(
                &mut payload,
                "questionAnswer",
                json!({
                    "requestId": request_id, "answers": answers,
                    "attachmentsByQuestionId": attachments, "questionTextById": text_by_id,
                }),
            );
        }
        set(&mut payload, "status", json!(node_status));
        set(&mut payload, "completedAt", json!(now));
        set(&mut payload, "updatedAt", json!(now));
        let at = At {
            run: field(item, "runId"),
            node: field(item, "nodeId"),
            driver,
            instance,
        };
        push(&mut plan, &mut input, "turn-item.updated", at, payload);
    }
    let Some(session_id) = session_id else {
        // A message-answered question that was dismissed sends nothing.
        return Ok(plan);
    };
    if kind == Some("user_input")
        && !cancelled
        && stored_thread
            .get("snoozedUntil")
            .is_some_and(|until| !until.is_null())
    {
        let mut thread = stored_thread.clone();
        set(&mut thread, "snoozedUntil", Value::Null);
        set(&mut thread, "snoozedAt", Value::Null);
        set(&mut thread, "updatedAt", json!(now));
        let at = At {
            instance: field(stored_thread, "providerInstanceId"),
            ..At::default()
        };
        push(&mut plan, &mut input, "thread.unsnoozed", at, thread);
    }
    let mut arguments = Map::new();
    arguments.insert("providerSessionId".into(), json!(session_id));
    arguments.insert("requestId".into(), json!(request_id));
    if let Some(decision) = decision {
        arguments.insert("decision".into(), json!(decision));
    }
    if let Some(feedback) = feedback {
        arguments.insert("feedback".into(), json!(feedback));
    }
    if let Some(answers) = answers {
        arguments.insert("answers".into(), answers);
    }
    plan.effects.push(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:runtime-request.respond:{request_id}",
            command.command_id()
        )),
        command_id: command.command_id().clone(),
        thread_id: command.thread_id().clone(),
        request: EffectRequest::new(
            EffectKind::parse("runtime-request.respond").expect("catalogued effect"),
            arguments,
        ),
        available_at: None,
    });
    Ok(plan)
}

/// `dispatchRuntimeRequestDeliveryFail`: the answer stays recorded and the
/// timeline shows that its delivery was not confirmed. A deleted thread or a
/// request with no node plans nothing, which the commit refuses.
fn delivery_fail(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    let Some(thread) = state.thread.as_ref() else {
        return Err(rejected(&input).caused(missing_thread(&input)));
    };
    if thread.get("deletedAt") != Some(&Value::Null) {
        return Ok(Plan::accepted());
    }
    let request_id = command
        .field("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(request) = by_id(&state.runtime_requests, request_id) else {
        return Ok(Plan::accepted());
    };
    let (Some(node), _) = request_context(&input, request) else {
        return Ok(Plan::accepted());
    };
    let now = input.now.clone();
    let node_run = field(node, "runId");
    let at = At {
        run: node_run,
        node: record_id(node),
        instance: field(thread, "providerInstanceId"),
        ..At::default()
    };
    let item = json!({
        "id": format!("turn-item:runtime-request-delivery-failure:{request_id}"),
        "threadId": command.thread_id(), "runId": node.get("runId"), "nodeId": record_id(node),
        "providerThreadId": node.get("providerThreadId"),
        "providerTurnId": node.get("providerTurnId"),
        "nativeItemRef": null, "parentItemId": null,
        "ordinal": next_turn_item_ordinal(state, &Plan::accepted()),
        "status": "failed", "title": "Answer delivery not confirmed",
        "startedAt": now, "completedAt": now, "updatedAt": now, "type": "error",
        "failure": {
            "class": "transport_error", "message": DELIVERY_FAILED,
            "code": null, "retryable": null,
        },
    });
    let mut plan = Plan::accepted();
    push(&mut plan, &mut input, "turn-item.updated", at, item);
    Ok(plan)
}
