//! `triggerWebhook` of the original: what a request to a task's URL does once
//! the route has read it.
//!
//! Direct requests run the whole pipeline: the rejection window, the enabled
//! flag, the signature, filters, the one-minute run window, replay keys, the
//! prompt, the queue bound, the delivery log and the run itself. Not ported:
//! requests the T3 Connect relay holds (they carry a signed relay proof), and
//! coalescing windows (`dedupe.coalesceKey`), which need the pending-window
//! dispatcher. A delivery that needs a coalescing window answers
//! [`Outcome::Unavailable`] before it is logged or counted.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::ScheduledTasks;
use crate::services::scheduled::schedule::Schedule;
use crate::services::scheduled::store::{
    DeliveryWrite, PROMPT_TOO_LONG, Task, WEBHOOK_ROUTE_PREFIX, encode_uri_component,
};
use crate::services::scheduled::webhook_signature::verify_signature;
use crate::services::scheduled::webhook_template::{
    WebhookRequest, describe_failed_filter, find_failed_filter, js_trim, redact_headers,
    redact_query, render_prompt,
};

const RATE_LIMIT_PER_MINUTE: usize = 60;
const MAX_QUEUED_PER_TASK: usize = 20;
const LOG_PER_MINUTE: usize = 10;
const LOG_BODY_LIMIT: usize = 64 * 1024;
const LOG_PROMPT_LIMIT: usize = 64 * 1024;
/// `PROVIDER_SEND_TURN_MAX_INPUT_CHARS`.
const MAX_PROMPT_CHARS: usize = 120_000;

/// What the route read of one request.
pub struct Trigger {
    pub hook_id: String,
    pub token: String,
    pub method: String,
    pub query: String,
    /// Lower-case names, without cookies.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// `triggerWebhook`'s result, which the route maps to a status.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Accepted {
        delivery_id: String,
        outcome: &'static str,
    },
    NotFound,
    RejectedSignature,
    Disabled,
    RateLimited(&'static str),
    Error,
    /// The task needs a feature this server does not run.
    Unavailable,
}

#[derive(Default)]
struct Window {
    accepted: Vec<(u64, i64)>,
    rejected_logged: bool,
}

#[derive(PartialEq)]
enum Slot {
    Allowed,
    FirstRejected,
    Rejected,
}

#[derive(Clone, Copy)]
enum Which {
    Run,
    Rejected,
}

#[derive(Default)]
struct Limits {
    run: HashMap<String, Window>,
    rejected: HashMap<String, Window>,
    filtered_log: HashMap<String, Vec<i64>>,
    dedupe_log: HashMap<String, Vec<i64>>,
    queued: HashMap<String, usize>,
    permits: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

#[derive(Default)]
pub(super) struct State {
    limits: Mutex<Limits>,
    reservations: AtomicU64,
}

impl State {
    fn limits(&self) -> std::sync::MutexGuard<'_, Limits> {
        self.limits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reservation(&self) -> u64 {
        self.reservations.fetch_add(1, Ordering::Relaxed)
    }

    /// Sliding one-minute window for deliveries that can start work.
    fn take_slot(&self, which: Which, id: &str, now: i64, reservation: u64) -> Slot {
        let mut limits = self.limits();
        let windows = match which {
            Which::Run => &mut limits.run,
            Which::Rejected => &mut limits.rejected,
        };
        let window = windows.entry(id.to_owned()).or_default();
        window.accepted.retain(|(_, at)| now - at < 60_000);
        if window.accepted.len() >= RATE_LIMIT_PER_MINUTE {
            let first = !window.rejected_logged;
            window.rejected_logged = true;
            return if first {
                Slot::FirstRejected
            } else {
                Slot::Rejected
            };
        }
        window.accepted.push((reservation, now));
        window.rejected_logged = false;
        Slot::Allowed
    }

    fn run_window_full(&self, id: &str, now: i64) -> bool {
        self.limits().run.get(id).is_some_and(|window| {
            window
                .accepted
                .iter()
                .filter(|(_, at)| now - at < 60_000)
                .count()
                >= RATE_LIMIT_PER_MINUTE
        })
    }

    fn refund_rejection(&self, id: &str, reservation: u64) {
        if let Some(window) = self.limits().rejected.get_mut(id) {
            window.accepted.retain(|(held, _)| *held != reservation);
        }
    }

    fn take_log_slot(&self, filtered: bool, id: &str, now: i64) -> bool {
        let mut limits = self.limits();
        let log = if filtered {
            &mut limits.filtered_log
        } else {
            &mut limits.dedupe_log
        };
        let recent = log.entry(id.to_owned()).or_default();
        recent.retain(|at| now - at < 60_000);
        if recent.len() >= LOG_PER_MINUTE {
            return false;
        }
        recent.push(now);
        true
    }

    fn queue_full(&self, key: &str) -> bool {
        self.limits().queued.get(key).copied().unwrap_or(0) >= MAX_QUEUED_PER_TASK
    }

    fn queue(&self, key: &str) {
        *self.limits().queued.entry(key.to_owned()).or_default() += 1;
    }

    fn release_queue(&self, key: &str) {
        let mut limits = self.limits();
        if let Some(count) = limits.queued.get_mut(key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                limits.queued.remove(key);
            }
        }
    }

    fn permit(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(self.limits().permits.entry(id.to_owned()).or_default())
    }
}

/// `deliveryRequestBody`: the part of the body the log keeps. A character the
/// byte limit split is dropped, not replaced.
fn logged_body(body: &[u8], full_text: &str) -> (String, bool) {
    if body.len() <= LOG_BODY_LIMIT {
        return (full_text.to_owned(), false);
    }
    let mut text = String::new();
    let mut chunks = body[..LOG_BODY_LIMIT].utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        text.push_str(chunk.valid());
        let invalid = chunk.invalid();
        let incomplete_tail = chunks.peek().is_none()
            && std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none());
        if !invalid.is_empty() && !incomplete_tail {
            text.push('\u{fffd}');
        }
    }
    (text, true)
}

/// `loggedWebhookPrompt`: at most 64K UTF-16 units, never half a pair.
fn logged_prompt(prompt: &str) -> String {
    let mut units = 0;
    prompt
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= LOG_PROMPT_LIMIT
        })
        .collect()
}

fn headers_json(headers: &[(String, String)]) -> String {
    let members: Vec<String> = headers
        .iter()
        .map(|(name, value)| format!("{}:{}", json_text(name), json_text(value)))
        .collect();
    format!("{{{}}}", members.join(","))
}

fn json_text(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

fn missing_json(missing: &[String]) -> String {
    serde_json::to_string(missing).unwrap_or_else(|_| "[]".to_owned())
}

/// `key` of `webhookDedupe.ts`: the digest of a rendered replay or coalesce
/// template, empty when a field is missing.
fn dedupe_key(template: Option<&str>, request: &WebhookRequest<'_>) -> String {
    use sha2::{Digest, Sha256};
    let Some(template) = template else {
        return String::new();
    };
    let rendered = render_prompt(template, request, "", true);
    if !rendered.missing.is_empty() || rendered.prompt.is_empty() {
        return String::new();
    }
    hex::encode(Sha256::digest(rendered.prompt.as_bytes()))
}

fn new_frame_id() -> Option<String> {
    let mut bytes = [0_u8; 6];
    getrandom::fill(&mut bytes).ok()?;
    Some(hex::encode(bytes))
}

struct Logged<'a> {
    signature_verified: bool,
    missing: &'a [String],
    rendered_prompt: Option<&'a str>,
    error: Option<&'a str>,
}

impl ScheduledTasks {
    /// Everything up to the run is synchronous, so the checks and the claim
    /// on a replay key cannot interleave with another delivery. The run
    /// itself is spawned and needs a Tokio runtime.
    pub fn trigger_webhook(self: &Arc<Self>, request: Trigger) -> Outcome {
        let row = match self.find(&request.hook_id) {
            Ok(Some(row)) => row,
            Ok(None) => return Outcome::NotFound,
            Err(_) => return Outcome::Error,
        };
        let token_matches = row
            .webhook_token
            .as_deref()
            .is_some_and(|stored| constant_time_equals(&request.token, stored));
        let Schedule::Webhook(webhook) = &row.task.schedule else {
            return Outcome::NotFound;
        };
        if !token_matches {
            return Outcome::NotFound;
        }
        let task = &row.task;
        let (now, now_iso) = self.now();
        let Ok(random) = uuid_text() else {
            return Outcome::Error;
        };
        let delivery_id = format!("delivery:{random}");
        let path = format!(
            "{WEBHOOK_ROUTE_PREFIX}/{}",
            encode_uri_component(&request.hook_id)
        );
        let body_text = String::from_utf8_lossy(&request.body).into_owned();
        let (body_for_log, truncated) = logged_body(&request.body, &body_text);
        let headers_for_log = headers_json(&redact_headers(&request.headers));
        let query_for_log = redact_query(&request.query);
        let log = |outcome: &str, details: Logged<'_>| -> Result<(), ()> {
            let rendered = details.rendered_prompt.map(logged_prompt);
            self.store
                .record_delivery(&DeliveryWrite {
                    id: &delivery_id,
                    task_id: &task.id,
                    received_at: &now_iso,
                    method: &request.method,
                    query: &query_for_log,
                    headers_json: &headers_for_log,
                    body: &body_for_log,
                    body_bytes: request.body.len() as i64,
                    body_truncated: truncated,
                    outcome,
                    signature_verified: details.signature_verified,
                    missing_fields_json: &missing_json(details.missing),
                    rendered_prompt: rendered.as_deref(),
                    error: details.error,
                })
                .map_err(|_| ())
        };
        let plain = |signature_verified: bool| Logged {
            signature_verified,
            missing: &[],
            rendered_prompt: None,
            error: None,
        };
        let limited = |outcome: &'static str, logged: Result<(), ()>| match logged {
            Ok(()) => Outcome::RateLimited(outcome),
            Err(()) => Outcome::Error,
        };

        let rejection = self.webhook.reservation();
        match self
            .webhook
            .take_slot(Which::Rejected, &task.id, now, rejection)
        {
            Slot::Allowed => {}
            Slot::FirstRejected => {
                return limited("rate_limited", log("rate_limited", plain(false)));
            }
            Slot::Rejected => return Outcome::RateLimited("rate_limited"),
        }
        if !task.enabled {
            return match log("disabled", plain(false)) {
                Ok(()) => Outcome::Disabled,
                Err(()) => Outcome::Error,
            };
        }
        let signed = webhook.signature.is_some();
        if let Some(signature) = &webhook.signature {
            let verified = row.webhook_secret.as_deref().is_some_and(|secret| {
                verify_signature(
                    &signature.header,
                    &signature.prefix,
                    &signature.encoding,
                    secret,
                    &request.headers,
                    &request.body,
                )
            });
            if !verified {
                return match log("rejected_signature", plain(false)) {
                    Ok(()) => Outcome::RejectedSignature,
                    Err(()) => Outcome::Error,
                };
            }
        }
        // A delivery that did not come through the relay is stamped now, so
        // it is never too old.
        let view = WebhookRequest {
            method: &request.method,
            path: &path,
            query: &request.query,
            headers: &request.headers,
            body_text: &body_text,
        };
        let refund = || self.webhook.refund_rejection(&task.id, rejection);
        let accepted = |outcome: &'static str| Outcome::Accepted {
            delivery_id: delivery_id.clone(),
            outcome,
        };

        let filters = webhook.filters.as_deref().unwrap_or(&[]);
        if let Some(failed) = find_failed_filter(filters, &view) {
            if self.webhook.take_log_slot(true, &task.id, now) {
                let described = describe_failed_filter(&failed);
                let logged = log(
                    "filtered",
                    Logged {
                        error: Some(&described),
                        ..plain(signed)
                    },
                );
                if logged.is_err() {
                    return Outcome::Error;
                }
            }
            refund();
            return accepted("filtered");
        }

        let mut replay_key = String::new();
        if let Some(dedupe) = &webhook.dedupe {
            let template = |name: &str| dedupe.get(name).and_then(Value::as_str);
            replay_key = dedupe_key(template("replayKey"), &view);
            if self
                .store
                .has_replay_key(&task.id, &replay_key, now)
                .unwrap_or(false)
            {
                refund();
                if self.webhook.take_log_slot(false, &task.id, now)
                    && log("duplicate", plain(signed)).is_err()
                {
                    return Outcome::Error;
                }
                return accepted("duplicate");
            }
            if !dedupe_key(template("coalesceKey"), &view).is_empty() {
                refund();
                return Outcome::Unavailable;
            }
        } else if self.webhook.run_window_full(&task.id, now) {
            let reservation = self.webhook.reservation();
            let slot = self
                .webhook
                .take_slot(Which::Run, &task.id, now, reservation);
            return if slot == Slot::FirstRejected {
                limited("rate_limited", log("rate_limited", plain(signed)))
            } else {
                Outcome::RateLimited("rate_limited")
            };
        }

        let Some(frame_id) = new_frame_id() else {
            return Outcome::Error;
        };
        let rendered = render_prompt(&task.prompt, &view, &frame_id, false);
        if js_trim(&rendered.prompt).encode_utf16().count() > MAX_PROMPT_CHARS {
            let logged = log(
                "dispatch_failed",
                Logged {
                    signature_verified: signed,
                    missing: &rendered.missing,
                    rendered_prompt: Some(&rendered.prompt),
                    error: Some(PROMPT_TOO_LONG),
                },
            );
            return match logged {
                Ok(()) => accepted("prompt_too_long"),
                Err(()) => Outcome::Error,
            };
        }
        refund();

        let queue_key = format!("{}\u{0}{}", task.id, task.created_at);
        if self.webhook.queue_full(&queue_key) {
            return Outcome::RateLimited("queue_full");
        }
        let reservation = self.webhook.reservation();
        match self
            .webhook
            .take_slot(Which::Run, &task.id, now, reservation)
        {
            Slot::Allowed => {}
            Slot::FirstRejected => {
                return limited("rate_limited", log("rate_limited", plain(signed)));
            }
            Slot::Rejected => return Outcome::RateLimited("rate_limited"),
        }
        if self
            .store
            .claim_replay_key(&task.id, &replay_key, &delivery_id, now)
            .is_err()
        {
            return Outcome::Error;
        }
        let logged = log(
            "accepted",
            Logged {
                signature_verified: signed,
                missing: &rendered.missing,
                rendered_prompt: Some(&rendered.prompt),
                error: None,
            },
        );
        if logged.is_err() {
            self.store.release_replay(&delivery_id);
            return Outcome::Error;
        }
        self.webhook.queue(&queue_key);
        let this = Arc::clone(self);
        let run_task = task.clone();
        let run_delivery = delivery_id.clone();
        let prompt = rendered.prompt;
        tokio::spawn(async move {
            let permit = this.webhook.permit(&run_task.id);
            let turn = permit.lock().await;
            this.run_delivery(&run_task, &run_delivery, &prompt).await;
            drop(turn);
            this.webhook.release_queue(&queue_key);
        });
        accepted("accepted")
    }

    /// `runWebhookDelivery`: the run a delivery started, and what it does to
    /// the delivery's log row. A run that dispatched keeps the replay key
    /// even when its bookkeeping fails.
    async fn run_delivery(&self, task: &Task, delivery_id: &str, prompt: &str) {
        let skipped = |reason: &str| {
            self.store.mark_delivery_failed(delivery_id, reason);
            self.store.release_replay(delivery_id);
        };
        let active = match self.find(&task.id) {
            Ok(Some(row)) => row.task,
            Ok(None) => return skipped("The task was deleted before this delivery ran."),
            Err(_) => return skipped(START_FAILED),
        };
        let reason = if active.created_at != task.created_at {
            Some("The task was replaced before this delivery ran.")
        } else if !active.schedule.is_webhook() {
            Some("The task's trigger changed before this delivery ran.")
        } else if !active.enabled {
            Some("The task was paused before this delivery ran.")
        } else {
            None
        };
        if let Some(reason) = reason {
            return skipped(reason);
        }
        let (started, started_iso) = self.now();
        let marked = self
            .store
            .mark_running_for(&active.id, &started_iso, Some(delivery_id));
        if !matches!(marked, Ok(true)) {
            return skipped(START_FAILED);
        }
        self.notify();
        let fire_key = format!("{}:webhook:{delivery_id}", active.id);
        let command_id = format!("scheduled-task:{fire_key}");
        let message_id = format!("scheduled-task-message:{fire_key}");
        let dispatched = self
            .dispatch_run(&active, command_id, &message_id, prompt)
            .await;
        let started_ok = dispatched.is_ok();
        let (completed, completed_iso) = self.now();
        match self.record_run(
            &active,
            started,
            &started_iso,
            completed,
            &completed_iso,
            &message_id,
            dispatched,
        ) {
            Ok(_) if started_ok => {}
            Ok(_) => skipped(START_FAILED),
            Err(error) => {
                let source = Task {
                    last_run_at: Some(started_iso),
                    ..active.clone()
                };
                let next = self.next_run_after_run(&source, started, completed);
                let _ = self.store.release_stuck_run(
                    &active.id,
                    &error.message,
                    next.as_deref(),
                    &completed_iso,
                );
                self.notify();
                if started_ok {
                    self.store.mark_delivery_failed(
                        delivery_id,
                        "The run started, but completion could not be recorded.",
                    );
                } else {
                    skipped(START_FAILED);
                }
            }
        }
    }
}

const START_FAILED: &str = "The run failed to start.";

fn uuid_text() -> Result<String, ()> {
    Ok(uuid::Uuid::new_v4().to_string())
}

/// `constantTimeEquals`: both sides are hashed so length does not leak.
fn constant_time_equals(left: &str, right: &str) -> bool {
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;
    let left: [u8; 32] = Sha256::digest(left).into();
    let right: [u8; 32] = Sha256::digest(right).into();
    bool::from(left.ct_eq(&right))
}
