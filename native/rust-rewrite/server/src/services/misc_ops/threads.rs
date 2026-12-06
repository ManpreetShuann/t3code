//! The methods that answer a thread: a guest link, the answers to a thread's
//! secret and feedback cards, and moving a thread to a linked environment.
//!
//! This lane serves no orchestration store, so none of these threads exists
//! here. Each method still decodes its payload exactly as the original does
//! and then answers with the original's own typed error for a thread, card or
//! tunnel that is not there:
//!
//! * `guestShare.create` reads `guestSharingEnabled` first
//!   (apps/server/src/guest/GuestShareService.ts `create`) and refuses with
//!   `disabled` while the beta is off; past that it needs a running T3 Connect
//!   tunnel, which this lane has none of, so the answer is
//!   `connect_unavailable`.
//! * `secrets.answerRequest` and `agentFeedback.answerRequest` look their card
//!   up in the thread's turn items first and answer `not_found` when it is
//!   absent (apps/server/src/secrets/SecretRequests.ts `answer`,
//!   apps/server/src/feedback/FeedbackStore.ts `answer`).
//! * every `threadHandoff` method reads the thread first and answers
//!   `not_found` with "The thread was not found."
//!   (apps/server/src/peer/handoff/ThreadHandoff.ts).

use serde_json::{Value, json};

use super::{ServiceContext, settings_read, wire};

// ── Guest links ──────────────────────────────────────────────────────

pub fn decode_guest_share(payload: &Value) -> Result<String, String> {
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("threadId"), "threadId")
}

pub fn guest_share_refusal(ctx: &ServiceContext) -> Value {
    let enabled = settings_read::load(&ctx.state_dir)
        .map(|settings| settings.guest_sharing_enabled())
        // `sharingEnabled` reads false when the settings cannot be read.
        .unwrap_or(false);
    guest_share_error(if enabled {
        "connect_unavailable"
    } else {
        "disabled"
    })
}

/// `GuestShareCreateError` carries only its reason: its message is a getter
/// over the reason, which the client holds too.
fn guest_share_error(reason: &str) -> Value {
    json!({ "_tag": "GuestShareCreateError", "reason": reason })
}

// ── A thread's secret card ───────────────────────────────────────────

pub struct SecretAnswer {
    /// A `reference` answer, which the original charges `providers:manage` for.
    pub reference_answer: bool,
}

pub fn decode_secret_answer(payload: &Value) -> Result<SecretAnswer, String> {
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("threadId"), "threadId")?;
    wire::id(fields.get("turnItemId"), "turnItemId")?;
    let answer = wire::object(fields.get("answer").unwrap_or(&Value::Null), "answer")?;
    let kind = wire::literal(
        answer.get("type"),
        &["save", "decline", "reference"],
        "answer.type",
    )?;
    match kind.as_str() {
        // One of the two `save` members: a single secret, or one value per field.
        "save" => match answer.get("values") {
            Some(_) => {
                let values = wire::object(
                    answer.get("values").unwrap_or(&Value::Null),
                    "answer.values",
                )?;
                for (name, value) in values {
                    wire::trimmed_non_empty(Some(value), &format!("answer.values.{name}"))?;
                }
                Ok(SecretAnswer {
                    reference_answer: false,
                })
            }
            None => {
                wire::trimmed_non_empty(answer.get("secret"), "answer.secret")?;
                Ok(SecretAnswer {
                    reference_answer: false,
                })
            }
        },
        "decline" => Ok(SecretAnswer {
            reference_answer: false,
        }),
        _ => {
            let reference = wire::object(
                answer.get("reference").unwrap_or(&Value::Null),
                "answer.reference",
            )?;
            let provider =
                wire::trimmed_non_empty(reference.get("provider"), "answer.reference.provider")?;
            wire::max_length(&provider, 64, "answer.reference.provider")?;
            if !is_secret_provider_slug(&provider) {
                return Err("answer.reference.provider must be a provider slug".to_owned());
            }
            let path =
                wire::trimmed_non_empty(reference.get("reference"), "answer.reference.reference")?;
            wire::max_length(&path, 1024, "answer.reference.reference")?;
            if path.contains(['\r', '\n']) {
                return Err("answer.reference.reference must be one line".to_owned());
            }
            Ok(SecretAnswer {
                reference_answer: true,
            })
        }
    }
}

/// `SecretProviderSlug`: `^[a-zA-Z0-9][a-zA-Z0-9_-]*$`, so `1Password` fits.
fn is_secret_provider_slug(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn secret_request_not_found() -> Value {
    json!({ "_tag": "SecretRequestError", "reason": "not_found" })
}

// ── A thread's feedback card ─────────────────────────────────────────

pub fn decode_feedback_answer(payload: &Value) -> Result<(), String> {
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("threadId"), "threadId")?;
    wire::id(fields.get("turnItemId"), "turnItemId")?;
    wire::literal(fields.get("answer"), &["send", "decline"], "answer")?;
    wire::optional_boolean(fields.get("includeConversation"), "includeConversation")?;
    Ok(())
}

pub fn feedback_request_not_found() -> Value {
    json!({ "_tag": "AgentFeedbackRequestError", "reason": "not_found" })
}

// ── Thread handoff ───────────────────────────────────────────────────

pub fn decode_handoff_thread(payload: &Value) -> Result<String, String> {
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("threadId"), "threadId")
}

pub fn decode_handoff_start(payload: &Value) -> Result<(), String> {
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("threadId"), "threadId")?;
    wire::id(fields.get("environmentId"), "environmentId")?;
    wire::optional_trimmed_non_empty(fields.get("projectId"), "projectId")?;
    wire::optional_trimmed_non_empty(fields.get("turnItemId"), "turnItemId")?;
    Ok(())
}

pub fn decode_handoff_cancel(payload: &Value) -> Result<(), String> {
    let fields = wire::object(payload, "payload")?;
    wire::id(fields.get("threadId"), "threadId")?;
    wire::optional_trimmed_non_empty(fields.get("turnItemId"), "turnItemId")?;
    Ok(())
}

pub fn handoff_thread_not_found() -> Value {
    json!({
        "_tag": "ThreadHandoffError",
        "reason": "not_found",
        "message": "The thread was not found.",
    })
}
