//! The guest share and guest message commands.
//!
//! Ports `GuestShareDecider.ts` and `Orchestrator.ts`'s `dispatchGuestShare`
//! and `releaseGuestAttachments`. Share and message ids arrive on the command:
//! `GuestShareService` mints them (and the tokens derived from them) before it
//! dispatches, so nothing here allocates one. Sending a guest message is part
//! of `message.dispatch`; [`decide_guest_message_send`] is its decision.

use serde_json::{Map, Value, json};

use super::decider::DecideInput;
use super::effect::{EffectKind, EffectRequest, PendingEffect};
use super::errors::Rejection;
use super::event::{DomainEvent, EventKind};
use super::ids::{EffectId, ProviderInstanceId, Timestamp};
use super::plan::{Decided, Plan};

pub const OWNED_COMMANDS: &[&str] = &[
    "thread.guest-share.open",
    "thread.guest-share.redeem",
    "thread.guest-share.close",
    "thread.guest-message.submit",
    "thread.guest-message.dismiss",
];

/// `GUEST_PENDING_MESSAGE_LIMIT` (`contracts/guestShare.ts`).
pub const GUEST_PENDING_MESSAGE_LIMIT: usize = 3;
/// `GUEST_RESOLVED_MESSAGE_LIMIT`.
pub const GUEST_RESOLVED_MESSAGE_LIMIT: usize = 20;
/// `GUEST_PENDING_ATTACHMENT_BYTES_LIMIT`.
pub const GUEST_PENDING_ATTACHMENT_BYTES_LIMIT: f64 = 20.0 * 1024.0 * 1024.0;

/// `GUEST_FAILURE`: the refusals a guest may be told about.
/// `GuestShareService` matches a dispatch failure's cause against these.
pub mod failure {
    pub const INACTIVE: &str = "This guest link is no longer active.";
    pub const USED: &str = "This guest link was already used.";
    pub const BUSY: &str = "Wait for the owner to answer your earlier messages.";
    pub const FILES_BUSY: &str =
        "Wait for the owner to answer your earlier messages before you attach more files.";
}

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    if !OWNED_COMMANDS.contains(&input.command.type_tag()) {
        return None;
    }
    Some(dispatch_guest_share(input))
}

/// `dispatchGuestShare`.
fn dispatch_guest_share(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let refused = |cause: String| {
        Rejection::Dispatch {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
        }
        .caused(cause)
    };
    let Some(thread) = state.thread.as_ref().and_then(Value::as_object) else {
        return Err(Rejection::Projection {
            thread_id: command.thread_id().clone(),
        });
    };
    if present(thread, "deletedAt") {
        return Err(refused(format!(
            "Thread {} is deleted.",
            command.thread_id()
        )));
    }
    let Some(next) =
        decide_guest_share_command(thread, command.type_tag(), command.body(), &input.now)
            .map_err(refused)?
    else {
        return Ok(Plan::accepted());
    };
    let mut base = input.base();
    base.provider_instance_id = thread
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .map(ProviderInstanceId::new);
    let before = share_of(thread);
    let after = share_of(&next);
    let mut plan = Plan::accepted().with_event(DomainEvent::new(
        base,
        EventKind::parse("thread.guest-share-updated").expect("event belongs to original catalog"),
        Value::Object(next.clone()),
    ));
    if let Some(effect) = release_guest_attachments(command, before, after) {
        plan.effects.push(effect);
    }
    Ok(plan)
}

/// `releaseGuestAttachments`: the cleanup of the files a share change left
/// behind, or `None` when it left none.
pub fn release_guest_attachments(
    command: &super::command::ServerCommand,
    before: Option<&Map<String, Value>>,
    after: Option<&Map<String, Value>>,
) -> Option<PendingEffect> {
    let attachment_ids = released_guest_attachment_ids(before, after);
    if attachment_ids.is_empty() {
        return None;
    }
    Some(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:guest-attachment.cleanup",
            command.command_id()
        )),
        command_id: command.command_id().clone(),
        thread_id: command.thread_id().clone(),
        request: EffectRequest::new(
            EffectKind::parse("attachment.cleanup").expect("effect belongs to original catalog"),
            json!({ "attachmentIds": attachment_ids })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        ),
        available_at: None,
    })
}

/// The thread's share, `thread.guestShare ?? null`.
pub fn share_of(thread: &Map<String, Value>) -> Option<&Map<String, Value>> {
    thread.get("guestShare").and_then(Value::as_object)
}

/// `releasedGuestAttachmentIds`: the files of waiting messages that were
/// dismissed or dropped with the share. A sent message keeps its files.
pub fn released_guest_attachment_ids(
    before: Option<&Map<String, Value>>,
    after: Option<&Map<String, Value>>,
) -> Vec<String> {
    let kept: Vec<&Value> = match (before, after) {
        (Some(before), Some(after)) if after.get("id") == before.get("id") => messages(after)
            .iter()
            .filter(|message| status(message) != Some("dismissed"))
            .flat_map(|message| attachments(message).iter())
            .filter_map(|attachment| attachment.get("id"))
            .collect(),
        _ => Vec::new(),
    };
    pending_attachments(before)
        .into_iter()
        .filter_map(|attachment| attachment.get("id"))
        .filter(|id| !kept.contains(id))
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect()
}

/// `decideGuestShareCommand`. `Ok(None)` is the original returning the
/// thread itself, which `dispatchGuestShare` turns into no event.
pub fn decide_guest_share_command(
    thread: &Map<String, Value>,
    command_type: &str,
    command: &Map<String, Value>,
    now: &Timestamp,
) -> Result<Option<Map<String, Value>>, String> {
    let share = share_of(thread);
    let now_value = json!(now);
    let with_share = |guest_share: Value| {
        let mut next = thread.clone();
        next.insert("guestShare".into(), guest_share);
        next.insert("updatedAt".into(), now_value.clone());
        Ok(Some(next))
    };
    let arg = |name: &str| command.get(name).cloned().unwrap_or(Value::Null);

    match command_type {
        "thread.guest-share.open" => {
            if present(thread, "archivedAt") {
                return Err("Archived threads cannot be shared.".into());
            }
            if share.is_some_and(|share| messages(share).iter().any(is_pending)) {
                return Err(
                    "Answer or dismiss waiting guest messages before replacing this link.".into(),
                );
            }
            with_share(json!({
                "id": arg("shareId"),
                "host": arg("host"),
                "createdAt": now_value,
                "expiresAt": arg("expiresAt"),
                "guestName": null,
                "messages": [],
            }))
        }
        "thread.guest-share.close" => match share {
            None => Ok(None),
            Some(_) => with_share(Value::Null),
        },
        "thread.guest-share.redeem" => {
            let Some(share) = share.filter(|share| {
                share.get("id") == command.get("shareId") && !is_expired(share, now)
            }) else {
                return Err(failure::INACTIVE.into());
            };
            if share.get("guestName") != Some(&Value::Null) {
                return Err(failure::USED.into());
            }
            let mut next = share.clone();
            next.insert("guestName".into(), arg("guestName"));
            with_share(Value::Object(next))
        }
        "thread.guest-message.submit" => {
            let Some(share) = share.filter(|share| {
                share.get("id") == command.get("shareId")
                    && share.get("guestName") != Some(&Value::Null)
                    && !is_expired(share, now)
            }) else {
                return Err(failure::INACTIVE.into());
            };
            if messages(share)
                .iter()
                .filter(|message| is_pending(message))
                .count()
                >= GUEST_PENDING_MESSAGE_LIMIT
            {
                return Err(failure::BUSY.into());
            }
            let submitted: &[Value] = command
                .get("attachments")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice);
            let pending_bytes: f64 = pending_attachments(Some(share))
                .into_iter()
                .chain(submitted)
                .map(|attachment| {
                    attachment
                        .get("sizeBytes")
                        .and_then(Value::as_f64)
                        .unwrap_or(f64::NAN)
                })
                .sum();
            if !submitted.is_empty() && pending_bytes > GUEST_PENDING_ATTACHMENT_BYTES_LIMIT {
                return Err(failure::FILES_BUSY.into());
            }
            let mut message = json!({
                "id": arg("guestMessageId"),
                "text": arg("text"),
                "status": "pending",
                "submittedAt": now_value,
            });
            if !submitted.is_empty() {
                message["attachments"] = Value::Array(submitted.to_vec());
            }
            let mut listed = messages(share).to_vec();
            listed.push(message);
            let mut guest_share = share.clone();
            guest_share.insert("messages".into(), Value::Array(trim_resolved(listed)));
            // A request needs the owner, so a settled thread comes back as a new message brings it.
            if thread.get("settledOverride").and_then(Value::as_str) == Some("settled") {
                let mut next = thread.clone();
                next.insert("guestShare".into(), Value::Object(guest_share));
                next.insert("settledOverride".into(), Value::Null);
                next.insert("settledAt".into(), Value::Null);
                next.insert("unsettledAt".into(), now_value.clone());
                next.insert("updatedAt".into(), now_value.clone());
                return Ok(Some(next));
            }
            with_share(Value::Object(guest_share))
        }
        "thread.guest-message.dismiss" => {
            let Some(share) = share else {
                return Err("This thread has no guest link.".into());
            };
            let next = resolve_message(share, command.get("guestMessageId"), "dismissed")?;
            with_share(Value::Object(next))
        }
        other => unreachable!("`{other}` is not a guest share command"),
    }
}

/// What `decideGuestMessageSend` returns: the thread with the message marked
/// sent, the text the agent receives, and the attribution clients show.
#[derive(Clone, PartialEq, Debug)]
pub struct GuestMessageSend {
    pub thread: Map<String, Value>,
    pub text: String,
    pub guest: Value,
}

/// `decideGuestMessageSend`. `text` names the guest so the agent does not
/// take it for the owner's words, and so a guest cannot start a slash command.
pub fn decide_guest_message_send(
    thread: &Map<String, Value>,
    guest_message_id: &Value,
    now: &Timestamp,
) -> Result<GuestMessageSend, String> {
    let Some(share) = share_of(thread) else {
        return Err("This thread has no guest link.".into());
    };
    let message = messages(share)
        .iter()
        .find(|candidate| candidate.get("id") == Some(guest_message_id));
    let name = match share.get("guestName") {
        None | Some(Value::Null) => Value::String("Guest".into()),
        Some(name) => name.clone(),
    };
    let guest_text = match message.and_then(|message| message.get("text")) {
        None | Some(Value::Null) => Value::String(String::new()),
        Some(text) => text.clone(),
    };
    let next = resolve_message(share, Some(guest_message_id), "sent")?;
    let mut updated = thread.clone();
    updated.insert("guestShare".into(), Value::Object(next));
    updated.insert("updatedAt".into(), json!(now));
    Ok(GuestMessageSend {
        thread: updated,
        text: format!(
            "Message from guest {}, sent by the owner:\n\n{}",
            js_string(&name),
            js_string(&guest_text)
        ),
        guest: json!({
            "guestMessageId": guest_message_id,
            "name": name,
            "text": guest_text,
            "shareId": share.get("id").cloned().unwrap_or(Value::Null),
        }),
    })
}

/// `guestShareAfterCancelledSend`: a queued guest send the owner cancelled
/// shows as dismissed. `None` is the original returning the thread itself,
/// for a share that changed since the send.
pub fn guest_share_after_cancelled_send(
    thread: &Map<String, Value>,
    guest_message_id: &Value,
    share_id: &Value,
    now: &Timestamp,
) -> Option<Map<String, Value>> {
    let share = share_of(thread)?;
    if share.get("id") != Some(share_id) {
        return None;
    }
    let message = messages(share)
        .iter()
        .find(|candidate| candidate.get("id") == Some(guest_message_id))?;
    if status(message) != Some("sent") {
        return None;
    }
    let mut next_share = share.clone();
    next_share.insert(
        "messages".into(),
        Value::Array(
            messages(share)
                .iter()
                .map(|candidate| with_status(candidate, guest_message_id, "dismissed"))
                .collect(),
        ),
    );
    let mut next = thread.clone();
    next.insert("guestShare".into(), Value::Object(next_share));
    next.insert("updatedAt".into(), json!(now));
    Some(next)
}

/// `resolveMessage`.
fn resolve_message(
    share: &Map<String, Value>,
    guest_message_id: Option<&Value>,
    resolved: &str,
) -> Result<Map<String, Value>, String> {
    let id = guest_message_id.unwrap_or(&Value::Null);
    let message = messages(share)
        .iter()
        .find(|candidate| candidate.get("id") == Some(id));
    if !message.is_some_and(is_pending) {
        return Err(format!("Guest message {} is not pending.", js_string(id)));
    }
    let mut next = share.clone();
    next.insert(
        "messages".into(),
        Value::Array(trim_resolved(
            messages(share)
                .iter()
                .map(|candidate| with_status(candidate, id, resolved))
                .collect(),
        )),
    );
    Ok(next)
}

fn with_status(message: &Value, id: &Value, resolved: &str) -> Value {
    let mut message = message.clone();
    if message.get("id") == Some(id) {
        if let Some(object) = message.as_object_mut() {
            object.insert("status".into(), Value::String(resolved.to_owned()));
        }
    }
    message
}

/// `trimResolved`: every pending message and only the newest resolved ones.
fn trim_resolved(messages: Vec<Value>) -> Vec<Value> {
    let mut budget = GUEST_RESOLVED_MESSAGE_LIMIT;
    let mut kept: Vec<Value> = Vec::new();
    for message in messages.into_iter().rev() {
        if !is_pending(&message) {
            if budget == 0 {
                continue;
            }
            budget -= 1;
        }
        kept.push(message);
    }
    kept.reverse();
    kept
}

/// `isExpired`: `now >= Date.parse(expiresAt)`. An unreadable date is `NaN`
/// there, which never compares as expired.
fn is_expired(share: &Map<String, Value>, now: &Timestamp) -> bool {
    let (Some(now), Some(expires)) = (
        epoch_millis(now.as_str()),
        share
            .get("expiresAt")
            .and_then(Value::as_str)
            .and_then(epoch_millis),
    ) else {
        return false;
    };
    now >= expires
}

/// The ISO forms `Date.parse` reads: a timestamp with an offset, or a bare
/// date at UTC midnight. The server always writes `toISOString()`.
fn epoch_millis(text: &str) -> Option<i64> {
    if let Ok(timestamp) = text.parse::<jiff::Timestamp>() {
        return Some(timestamp.as_millisecond());
    }
    if text.len() != 10 {
        return None;
    }
    format!("{text}T00:00:00Z")
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|timestamp| timestamp.as_millisecond())
}

fn pending_attachments(share: Option<&Map<String, Value>>) -> Vec<&Value> {
    share
        .map(|share| {
            messages(share)
                .iter()
                .filter(|message| is_pending(message))
                .flat_map(|message| attachments(message).iter())
                .collect()
        })
        .unwrap_or_default()
}

fn messages(share: &Map<String, Value>) -> &[Value] {
    share
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn attachments(message: &Value) -> &[Value] {
    message
        .get("attachments")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn status(message: &Value) -> Option<&str> {
    message.get("status").and_then(Value::as_str)
}

fn is_pending(message: &Value) -> bool {
    status(message) == Some("pending")
}

fn present(thread: &Map<String, Value>, field: &str) -> bool {
    thread.get(field).is_some_and(|value| !value.is_null())
}

/// A value as a JavaScript template literal prints it.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}
