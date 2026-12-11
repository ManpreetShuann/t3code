//! The New task and Edit task form of Settings -> Scheduled tasks.
//!
//! Builds a `ScheduledTaskUpsertInput` (packages/contracts/src/scheduledTask.ts)
//! the way `scheduleFromDraft` and `submit` do in ScheduledTasksSettings.tsx.
//! An edit keeps every stored field the form does not show (thread, workspace
//! strategy, model, modes, webhook filters) so a save never resets them.

use serde_json::{Map, Value, json};

pub(crate) const MIN_INTERVAL_MS: u64 = 60_000;
pub(crate) const MAX_DELIVERY_AGE_MINUTES: u64 = 24 * 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Interval,
    FixedTime,
    Once,
    Webhook,
}

impl Mode {
    pub(crate) const ALL: [Self; 4] = [Self::Interval, Self::FixedTime, Self::Once, Self::Webhook];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Interval => "Interval",
            Self::FixedTime => "Fixed time",
            Self::Once => "Once",
            Self::Webhook => "Webhook",
        }
    }

    fn of(schedule: &Value) -> Self {
        match schedule.get("type").and_then(Value::as_str) {
            Some("fixed_time") => Self::FixedTime,
            Some("once") => Self::Once,
            Some("webhook") => Self::Webhook,
            _ => Self::Interval,
        }
    }
}

pub(crate) const FIELDS: [&str; 12] = [
    "title",
    "prompt",
    "interval",
    "time",
    "run-at",
    "max-age",
    "replay-key",
    "coalesce-key",
    "coalesce-window",
    "signature-secret",
    "signature-header",
    "signature-prefix",
];

/// The text fields' contents, by `FIELDS` name.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Texts(pub(crate) [String; 12]);

impl Texts {
    pub(crate) fn get(&self, name: &str) -> &str {
        FIELDS.iter().position(|field| *field == name).map_or("", |index| &self.0[index])
    }

    pub(crate) fn set(&mut self, name: &str, value: String) {
        if let Some(index) = FIELDS.iter().position(|field| *field == name) {
            self.0[index] = value;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Draft {
    pub(crate) editing: Option<String>,
    pub(crate) texts: Texts,
    pub(crate) enabled: bool,
    pub(crate) project_id: String,
    pub(crate) mode: Mode,
    pub(crate) weekdays: [bool; 7],
    pub(crate) signature: bool,
    pub(crate) signature_encoding: &'static str,
    /// Stored fields the form leaves alone: thread, mode, workspace, model, runtime and interaction mode.
    kept: Map<String, Value>,
    stored_webhook: Option<Value>,
}

const KEPT: [&str; 6] = ["threadId", "threadMode", "workspaceStrategy", "modelSelection", "runtimeMode", "interactionMode"];

impl Draft {
    /// A new task: runs in the project's checkout with the model and modes new threads start with.
    pub(crate) fn new_task(project_id: &str, model_selection: Value, runtime_mode: &str, interaction_mode: &str) -> Self {
        let mut kept = Map::new();
        kept.insert("workspaceStrategy".into(), json!({"type": "root"}));
        kept.insert("modelSelection".into(), model_selection);
        kept.insert("runtimeMode".into(), json!(runtime_mode));
        kept.insert("interactionMode".into(), json!(interaction_mode));
        let mut texts = Texts::default();
        texts.set("interval", "60".into());
        texts.set("time", "09:00".into());
        Self {
            editing: None,
            texts,
            enabled: true,
            project_id: project_id.to_owned(),
            mode: Mode::Interval,
            weekdays: [false; 7],
            signature: false,
            signature_encoding: "hex",
            kept,
            stored_webhook: None,
        }
    }

    pub(crate) fn from_task(task: &Value) -> Self {
        let text = |key: &str| task.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        let schedule = task.get("schedule").cloned().unwrap_or(Value::Null);
        let mode = Mode::of(&schedule);
        let mut texts = Texts::default();
        texts.set("title", text("title"));
        texts.set("prompt", text("prompt"));
        texts.set("interval", "60".into());
        texts.set("time", "09:00".into());
        let mut weekdays = [false; 7];
        let (mut signature, mut encoding) = (false, "hex");
        match mode {
            Mode::Interval => {
                let ms = schedule.get("everyMs").and_then(Value::as_u64).unwrap_or(MIN_INTERVAL_MS);
                texts.set("interval", format_minutes(ms));
            }
            Mode::FixedTime => {
                texts.set("time", schedule.get("timeOfDay").and_then(Value::as_str).unwrap_or("09:00").to_owned());
                for day in schedule.get("weekdays").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64) {
                    if let Some(slot) = weekdays.get_mut(day as usize) {
                        *slot = true;
                    }
                }
            }
            Mode::Once => texts.set("run-at", schedule.get("runAt").and_then(Value::as_str).unwrap_or("").to_owned()),
            Mode::Webhook => {
                if let Some(age) = schedule.get("maxDeliveryAgeMinutes").and_then(Value::as_u64) {
                    texts.set("max-age", age.to_string());
                }
                let dedupe = schedule.get("dedupe");
                for (field, key) in [("replay-key", "replayKey"), ("coalesce-key", "coalesceKey")] {
                    texts.set(field, dedupe.and_then(|d| d.get(key)).and_then(Value::as_str).unwrap_or("").to_owned());
                }
                if let Some(window) = dedupe.and_then(|d| d.get("coalesceWindowSeconds")).and_then(Value::as_u64) {
                    texts.set("coalesce-window", window.to_string());
                }
                if let Some(sign) = schedule.get("signature").filter(|sign| sign.is_object()) {
                    signature = true;
                    texts.set("signature-header", sign.get("header").and_then(Value::as_str).unwrap_or("").to_owned());
                    encoding = if sign.get("encoding").and_then(Value::as_str) == Some("base64") { "base64" } else { "hex" };
                    texts.set("signature-prefix", sign.get("prefix").and_then(Value::as_str).unwrap_or("").to_owned());
                }
            }
        }
        let kept = KEPT.iter().filter_map(|key| task.get(*key).filter(|value| !value.is_null()).map(|value| ((*key).to_owned(), value.clone()))).collect();
        Self {
            editing: task.get("id").and_then(Value::as_str).map(str::to_owned),
            texts,
            enabled: task.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            project_id: text("projectId"),
            mode,
            weekdays,
            signature,
            signature_encoding: encoding,
            kept,
            stored_webhook: (mode == Mode::Webhook).then(|| task.get("webhook").cloned().unwrap_or(Value::Null)),
        }
    }

    fn has_stored_secret(&self) -> bool {
        self.stored_webhook.as_ref().and_then(|webhook| webhook.get("hasSecret")).and_then(Value::as_bool) == Some(true)
    }

    /// The `ScheduledTaskUpsertSchedule`, or the title and sentence the original reports.
    pub(crate) fn schedule(&self) -> Result<Value, (&'static str, String)> {
        let text = |name: &str| self.texts.get(name).trim().to_owned();
        match self.mode {
            Mode::Interval => {
                let minutes: f64 = text("interval").parse().unwrap_or(f64::NAN);
                let ms = (minutes * 60_000.0).round();
                if !ms.is_finite() || ms < MIN_INTERVAL_MS as f64 {
                    return Err(("Invalid interval", "Enter an interval of at least one minute.".into()));
                }
                Ok(json!({"type": "interval", "everyMs": ms as u64}))
            }
            Mode::FixedTime => {
                let time = text("time");
                if !valid_time_of_day(&time) {
                    return Err(("Invalid run time", "Pick a time.".into()));
                }
                let days: Vec<usize> = (0..7).filter(|day| self.weekdays[*day]).collect();
                Ok(if days.is_empty() || days.len() == 7 {
                    json!({"type": "fixed_time", "timeOfDay": time})
                } else {
                    json!({"type": "fixed_time", "timeOfDay": time, "weekdays": days})
                })
            }
            Mode::Once => {
                let run_at = text("run-at");
                if !valid_iso_with_offset(&run_at) {
                    return Err(("Invalid run time", "Pick a date and time.".into()));
                }
                Ok(json!({"type": "once", "runAt": run_at}))
            }
            Mode::Webhook => self.webhook_schedule(),
        }
    }

    fn webhook_schedule(&self) -> Result<Value, (&'static str, String)> {
        let text = |name: &str| self.texts.get(name).trim().to_owned();
        let age = text("max-age");
        let max_age = if age.is_empty() {
            Value::Null
        } else {
            match age.parse::<u64>() {
                Ok(minutes) if (1..=MAX_DELIVERY_AGE_MINUTES).contains(&minutes) => json!(minutes),
                _ => {
                    return Err((
                        "Invalid age limit",
                        format!("Enter whole minutes from 1 to {MAX_DELIVERY_AGE_MINUTES}, or leave it blank."),
                    ));
                }
            }
        };
        for (name, message) in [
            ("replay-key", "Duplicate request key must contain a valid request placeholder."),
            ("coalesce-key", "Coalesce key must contain a valid request placeholder."),
        ] {
            let value = text(name);
            if !value.is_empty() && !is_dedupe_template(&value) {
                return Err(("Invalid webhook settings", message.into()));
            }
        }
        let window = text("coalesce-window");
        let window = if window.is_empty() {
            None
        } else {
            match window.parse::<u64>() {
                Ok(seconds) if (10..=3600).contains(&seconds) => Some(seconds),
                _ => return Err(("Invalid webhook settings", "Coalesce window must be whole seconds from 10 to 3600.".into())),
            }
        };
        let signature = if self.signature {
            let header = text("signature-header");
            let secret = text("signature-secret");
            if header.is_empty() || (secret.is_empty() && !self.has_stored_secret()) {
                return Err(("Signing secret is required", "Enter the signature header and secret.".into()));
            }
            let mut sign = json!({"header": header, "encoding": self.signature_encoding, "prefix": self.texts.get("signature-prefix")});
            if !secret.is_empty() {
                sign["secret"] = json!(secret);
            }
            sign
        } else {
            Value::Null
        };
        let mut dedupe = Map::new();
        for (name, key) in [("replay-key", "replayKey"), ("coalesce-key", "coalesceKey")] {
            if !text(name).is_empty() {
                dedupe.insert(key.into(), json!(text(name)));
            }
        }
        if let Some(window) = window {
            dedupe.insert("coalesceWindowSeconds".into(), json!(window));
        }
        Ok(json!({"type": "webhook", "signature": signature, "maxDeliveryAgeMinutes": max_age, "dedupe": dedupe}))
    }

    /// The `scheduledTasks.upsert` payload.
    pub(crate) fn upsert(&self) -> Result<Value, (&'static str, String)> {
        let title = self.texts.get("title").trim();
        let prompt = self.texts.get("prompt").trim();
        if title.is_empty() || prompt.is_empty() || self.project_id.is_empty() || !self.kept.contains_key("modelSelection") {
            return Err(("Scheduled task is incomplete", "Add a title, prompt, project, and model.".into()));
        }
        let mut input = Map::new();
        if let Some(id) = &self.editing {
            input.insert("id".into(), json!(id));
            input.insert("requireExisting".into(), json!(true));
        }
        input.insert("title".into(), json!(title));
        input.insert("prompt".into(), json!(prompt));
        input.insert("enabled".into(), json!(self.enabled));
        input.insert("schedule".into(), self.schedule()?);
        input.insert("projectId".into(), json!(self.project_id));
        for (key, value) in &self.kept {
            input.insert(key.clone(), value.clone());
        }
        input.insert("creationSource".into(), json!("web"));
        Ok(Value::Object(input))
    }
}

fn format_minutes(ms: u64) -> String {
    if ms % 60_000 == 0 {
        (ms / 60_000).to_string()
    } else {
        format!("{}", ms as f64 / 60_000.0)
    }
}

fn valid_time_of_day(value: &str) -> bool {
    let Some((hour, minute)) = value.split_once(':') else { return false };
    let digits = |text: &str, len: std::ops::RangeInclusive<usize>| len.contains(&text.len()) && text.chars().all(|c| c.is_ascii_digit());
    digits(hour, 1..=2) && digits(minute, 2..=2) && hour.parse::<u32>().is_ok_and(|hour| hour < 24) && minute.parse::<u32>().is_ok_and(|minute| minute < 60)
}

/// `ISO_WITH_OFFSET` and `isIsoWithOffset`.
pub(crate) fn valid_iso_with_offset(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 17 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') || bytes.get(10) != Some(&b'T') || bytes.get(13) != Some(&b':') {
        return false;
    }
    let number = |range: std::ops::Range<usize>| value.get(range).filter(|text| text.chars().all(|c| c.is_ascii_digit())).and_then(|text| text.parse::<u32>().ok());
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute)) = (number(0..4), number(5..7), number(8..10), number(11..13), number(14..16)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&month) || day < 1 || day > days[month as usize - 1] || hour > 23 || minute > 59 {
        return false;
    }
    let mut rest = &value[16..];
    if let Some(after) = rest.strip_prefix(':') {
        let Some(seconds) = after.get(..2).and_then(|text| text.parse::<u32>().ok()).filter(|s| *s < 60) else { return false };
        let _ = seconds;
        rest = &after[2..];
        if let Some(fraction) = rest.strip_prefix('.') {
            let digits = fraction.chars().take_while(char::is_ascii_digit).count();
            if digits == 0 {
                return false;
            }
            rest = &fraction[digits..];
        }
    }
    if rest == "Z" {
        return true;
    }
    let mut chars = rest.chars();
    matches!(chars.next(), Some('+' | '-'))
        && rest.len() == 6
        && rest.get(1..3).is_some_and(|h| h.chars().all(|c| c.is_ascii_digit()))
        && rest.get(3..4) == Some(":")
        && rest.get(4..6).is_some_and(|m| m.chars().all(|c| c.is_ascii_digit()))
}

/// `isWebhookDedupeTemplate`: at least one request placeholder and no stray braces.
pub(crate) fn is_dedupe_template(template: &str) -> bool {
    let mut remainder = String::new();
    let mut rest = template;
    let mut placeholders = 0;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        let expression = &after[..end];
        if expression.contains(['{', '}']) || !valid_expression(expression.trim()) {
            return false;
        }
        placeholders += 1;
        remainder.push_str(&rest[..start]);
        rest = &after[end + 2..];
    }
    remainder.push_str(rest);
    placeholders > 0 && !remainder.contains("{{") && !remainder.contains("}}")
}

fn valid_expression(expression: &str) -> bool {
    if expression == "request" {
        return true;
    }
    let mut parts = expression.split('.');
    matches!(parts.next(), Some("body" | "headers" | "query")) && parts.all(|part| !part.trim().is_empty())
}

pub(crate) fn deliveries_request(id: &str) -> (&'static str, Value) {
    ("scheduledTasks.listWebhookDeliveries", json!({"id": id, "acceptAnyOutcome": true}))
}

/// `webhookDeliveryLabel`.
pub(crate) fn delivery_label(outcome: &str, pending_window: bool) -> String {
    match outcome {
        "accepted" if pending_window => "Opened window".into(),
        "accepted" => "Ran".into(),
        "dispatch_failed" => "Run failed".into(),
        "duplicate" => "Duplicate".into(),
        "coalesced" => "Coalesced".into(),
        "filtered" => "Filtered".into(),
        "rejected_signature" => "Bad signature".into(),
        "disabled" => "Task paused".into(),
        "rate_limited" => "Rate limited".into(),
        "expired" => "Too old".into(),
        other => other.replace('_', " "),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Delivery {
    pub(crate) label: String,
    pub(crate) received_at: String,
    pub(crate) method: String,
    pub(crate) body_bytes: u64,
    pub(crate) error: Option<String>,
}

pub(crate) fn parse_deliveries(reply: &Value) -> Vec<Delivery> {
    reply
        .get("deliveries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|delivery| Delivery {
            label: delivery_label(delivery.get("outcome").and_then(Value::as_str).unwrap_or(""), delivery.get("pendingWindow").and_then(Value::as_bool) == Some(true)),
            received_at: delivery.get("receivedAt").and_then(Value::as_str).unwrap_or("").to_owned(),
            method: delivery.get("method").and_then(Value::as_str).unwrap_or("").to_owned(),
            body_bytes: delivery.get("bodyBytes").and_then(Value::as_u64).unwrap_or(0),
            error: delivery.get("error").and_then(Value::as_str).map(str::to_owned),
        })
        .collect()
}

pub(crate) fn upsert_request(input: Value) -> (&'static str, Value) {
    ("scheduledTasks.upsert", input)
}

pub(crate) fn rotate_token_request(id: &str) -> (&'static str, Value) {
    ("scheduledTasks.rotateWebhookToken", json!({"id": id}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> Value {
        json!({
            "id": "t1", "title": "Nightly", "prompt": "Run the tests", "enabled": false, "projectId": "p1",
            "threadId": "th1", "threadMode": "continue",
            "schedule": {"type": "fixed_time", "timeOfDay": "02:00", "weekdays": [1, 2, 3]},
            "workspaceStrategy": {"type": "existing_worktree", "worktreePath": "/w"},
            "modelSelection": {"instanceId": "codex", "model": "gpt-5"},
            "runtimeMode": "approval-required", "interactionMode": "plan",
        })
    }

    #[test]
    fn editing_keeps_the_stored_fields_the_form_does_not_show() {
        let mut draft = Draft::from_task(&stored());
        assert_eq!((draft.mode, draft.enabled, draft.weekdays[2]), (Mode::FixedTime, false, true));
        draft.texts.set("title", "  Nightly tests ".into());
        let input = draft.upsert().unwrap();
        assert_eq!(input["id"], "t1");
        assert_eq!(input["requireExisting"], true);
        assert_eq!(input["title"], "Nightly tests");
        assert_eq!(input["schedule"], json!({"type": "fixed_time", "timeOfDay": "02:00", "weekdays": [1, 2, 3]}));
        for key in ["threadId", "threadMode", "workspaceStrategy", "modelSelection", "runtimeMode", "interactionMode"] {
            assert_eq!(input[key], stored()[key], "{key}");
        }
        assert_eq!(input["creationSource"], "web");
    }

    #[test]
    fn a_new_task_runs_in_the_root_checkout_with_the_given_model() {
        let mut draft = Draft::new_task("p1", json!({"instanceId": "codex", "model": "m"}), "full-access", "default");
        assert_eq!(draft.upsert().unwrap_err().0, "Scheduled task is incomplete");
        draft.texts.set("title", "Hello".into());
        draft.texts.set("prompt", "Say hi".into());
        draft.texts.set("interval", "0.5".into());
        assert_eq!(draft.upsert().unwrap_err(), ("Invalid interval", "Enter an interval of at least one minute.".into()));
        draft.texts.set("interval", "5".into());
        let input = draft.upsert().unwrap();
        assert_eq!(input["schedule"], json!({"type": "interval", "everyMs": 300_000}));
        assert_eq!(input["workspaceStrategy"], json!({"type": "root"}));
        assert!(input.get("id").is_none() && input.get("threadId").is_none());
    }

    #[test]
    fn times_and_dates_are_checked_like_the_contract() {
        let mut draft = Draft::new_task("p", json!({}), "full-access", "default");
        draft.mode = Mode::FixedTime;
        draft.texts.set("time", "24:00".into());
        assert_eq!(draft.schedule().unwrap_err().0, "Invalid run time");
        draft.texts.set("time", "7:05".into());
        draft.weekdays = [true; 7];
        assert_eq!(draft.schedule().unwrap(), json!({"type": "fixed_time", "timeOfDay": "7:05"}));
        draft.mode = Mode::Once;
        for bad in ["", "2026-02-30T10:00:00Z", "2026-03-12T10:00", "2026-03-12 10:00:00Z"] {
            draft.texts.set("run-at", bad.into());
            assert!(draft.schedule().is_err(), "{bad}");
        }
        for good in ["2026-03-12T09:30:00Z", "2026-03-12T09:30+02:00", "2028-02-29T00:00:00.5-05:00"] {
            draft.texts.set("run-at", good.into());
            assert_eq!(draft.schedule().unwrap()["runAt"], good);
        }
    }

    #[test]
    fn webhook_settings_validate_and_keep_a_stored_secret() {
        let task = json!({
            "id": "w", "title": "Hook", "prompt": "p", "enabled": true, "projectId": "p",
            "modelSelection": {}, "runtimeMode": "full-access", "interactionMode": "default",
            "schedule": {"type": "webhook", "signature": {"header": "x-sig", "encoding": "base64", "prefix": "sha256="}, "maxDeliveryAgeMinutes": 30, "dedupe": {"replayKey": "{{body.id}}"}},
            "webhook": {"path": "/api/hooks/w", "url": null, "hasSecret": true},
        });
        let mut draft = Draft::from_task(&task);
        assert!(draft.signature && draft.signature_encoding == "base64");
        let schedule = draft.schedule().unwrap();
        assert_eq!(schedule["signature"], json!({"header": "x-sig", "encoding": "base64", "prefix": "sha256="}));
        assert_eq!(schedule["maxDeliveryAgeMinutes"], 30);
        assert_eq!(schedule["dedupe"], json!({"replayKey": "{{body.id}}"}));
        draft.texts.set("max-age", "1441".into());
        assert_eq!(draft.schedule().unwrap_err().0, "Invalid age limit");
        draft.texts.set("max-age", "".into());
        draft.texts.set("coalesce-key", "id".into());
        assert_eq!(draft.schedule().unwrap_err().1, "Coalesce key must contain a valid request placeholder.");
        draft.texts.set("coalesce-key", "{{headers.x-id}}".into());
        draft.texts.set("coalesce-window", "5".into());
        assert_eq!(draft.schedule().unwrap_err().1, "Coalesce window must be whole seconds from 10 to 3600.");
        draft.texts.set("coalesce-window", "60".into());
        draft.stored_webhook = None;
        assert_eq!(draft.schedule().unwrap_err().0, "Signing secret is required");
        draft.texts.set("signature-secret", "s3cret".into());
        assert_eq!(draft.schedule().unwrap()["signature"]["secret"], "s3cret");
    }

    #[test]
    fn deliveries_read_with_the_original_labels() {
        let reply = json!({"deliveries": [
            {"id": "d1", "taskId": "t", "receivedAt": "2026-01-01T00:00:00Z", "method": "POST", "contentType": null, "bodyBytes": 12, "outcome": "rejected_signature", "signatureVerified": false, "missingFields": [], "error": "Bad"},
            {"id": "d2", "taskId": "t", "receivedAt": "2026-01-01T00:00:01Z", "method": "POST", "contentType": null, "bodyBytes": 0, "outcome": "accepted", "pendingWindow": true, "signatureVerified": true, "missingFields": [], "error": null},
            {"id": "d3", "taskId": "t", "receivedAt": "x", "method": "POST", "contentType": null, "bodyBytes": 0, "outcome": "future_kind", "signatureVerified": true, "missingFields": [], "error": null},
        ]});
        let labels: Vec<_> = parse_deliveries(&reply).iter().map(|delivery| delivery.label.clone()).collect();
        assert_eq!(labels, ["Bad signature", "Opened window", "future kind"]);
        assert_eq!(deliveries_request("t").1, json!({"id": "t", "acceptAnyOutcome": true}));
        assert_eq!(delivery_label("accepted", false), "Ran");
    }

    #[test]
    fn dedupe_templates_need_a_request_placeholder() {
        for good in ["{{body.id}}", "{{ headers.x-id }}-{{query.a}}", "{{request}}"] {
            assert!(is_dedupe_template(good), "{good}");
        }
        for bad in ["", "plain", "{{body}}x{{", "{{nope.id}}", "{{body.}}", "{{ }}"] {
            assert!(!is_dedupe_template(bad), "{bad}");
        }
    }
}
