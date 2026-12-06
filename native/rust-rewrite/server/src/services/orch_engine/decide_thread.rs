//! Pure thread lifecycle and preference commands.
//!
//! This slice ports the event-only cases of Orchestrator.ts's
//! `dispatchThreadMutation`. Cross-thread cascades, provider-affecting
//! mutations and commands needing an outbox/visit seam remain unclaimed.

use serde_json::{Map, Value, json};

use super::decider::DecideInput;
use super::errors::{InteractionMode, Rejection};
use super::event::{DomainEvent, EventKind};
use super::ids::ProviderInstanceId;
use super::plan::{Decided, Plan};

/// The complete subset wired through this slice. Adding a command here must
/// not make a case with unimplemented effects look available.
pub const OWNED_COMMANDS: &[&str] = &[
    "thread.active.reorder",
    "thread.auto-settle.set",
    "thread.interaction-mode.set",
    "thread.issue.link",
    "thread.issue.unlink",
    "thread.pin",
    "thread.pin.reorder",
    "thread.tag.set",
    "thread.unpin",
    "thread.unsnooze",
    "thread.unsettle",
];

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    if !OWNED_COMMANDS.contains(&input.command.type_tag()) {
        return None;
    }
    Some(decide_owned(input))
}

fn decide_owned(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let tag = command.type_tag();
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: tag.to_owned(),
    };
    let Some(mut thread) = input
        .state
        .thread
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
    else {
        return Err(Rejection::Projection {
            thread_id: command.thread_id().clone(),
        });
    };
    if present(&thread, "deletedAt")
        || (present(&thread, "archivedAt")
            && !matches!(
                tag,
                "thread.interaction-mode.set"
                    | "thread.tag.set"
                    | "thread.issue.link"
                    | "thread.issue.unlink"
            ))
    {
        return Err(refused());
    }

    let now = json!(input.now);
    let event = match tag {
        "thread.auto-settle.set" => {
            let enabled = command
                .field("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(refused)?;
            let original = thread.get("autoSettleDisabledAt").cloned();
            let changed = enabled == original.as_ref().is_some_and(|v| !v.is_null());
            thread.insert(
                "autoSettleDisabledAt".into(),
                if enabled {
                    Value::Null
                } else {
                    original
                        .filter(|v| !v.is_null())
                        .unwrap_or_else(|| now.clone())
                },
            );
            if changed {
                touch(&mut thread, &now);
            }
            "thread.auto-settle-set"
        }
        "thread.interaction-mode.set" => {
            let mode = command
                .field("interactionMode")
                .and_then(Value::as_str)
                .and_then(InteractionMode::parse)
                .ok_or_else(refused)?;
            thread.insert("interactionMode".into(), json!(mode.as_str()));
            touch(&mut thread, &now);
            "thread.interaction-mode-updated"
        }
        "thread.issue.link" | "thread.issue.unlink" => {
            let issue = IssueKey::read(command.body()).ok_or_else(refused)?;
            let link = if tag == "thread.issue.link" {
                let read = |key| {
                    command
                        .field(key)
                        .and_then(nonempty_trimmed)
                        .ok_or_else(refused)
                };
                let source = command
                    .field("source")
                    .and_then(Value::as_str)
                    .ok_or_else(refused)?;
                if !matches!(source, "automatic" | "agent" | "manual") {
                    return Err(refused());
                }
                Some((
                    source == "automatic",
                    json!({
                        "tracker": issue.tracker, "host": issue.host.to_lowercase(),
                        "scope": issue.scope, "key": issue.key, "source": source,
                        "projectId": read("projectId")?, "url": read("url")?,
                        "displayKey": read("displayKey")?, "title": read("title")?,
                        "linkedAt": now,
                    }),
                ))
            } else {
                None
            };
            let mut links = array_field(&thread, "issues").ok_or_else(refused)?;
            let mut dismissed =
                array_field(&thread, "dismissedJiraIssueKeys").ok_or_else(refused)?;
            let automatic = link.as_ref().is_some_and(|(automatic, _)| *automatic);
            let jira = issue.tracker == "jira";
            let identity = issue.identity();
            let existing = links.iter().position(|candidate| {
                candidate
                    .as_object()
                    .and_then(IssueKey::read)
                    .is_some_and(|candidate| {
                        candidate.identity() == identity
                            || (automatic
                                && jira
                                && candidate.tracker == "jira"
                                && candidate.key == issue.key)
                    })
            });
            let was_dismissed = jira && dismissed.iter().any(|key| key.as_str() == Some(issue.key));
            match (link, existing, was_dismissed) {
                (None, Some(index), was_dismissed) => {
                    links.remove(index);
                    thread.insert("issues".into(), json!(links));
                    if jira && !was_dismissed {
                        dismissed.push(json!(issue.key));
                        thread.insert("dismissedJiraIssueKeys".into(), json!(dismissed));
                    }
                    touch(&mut thread, &now);
                }
                (Some((false, record)), None, true) => {
                    dismissed.retain(|key| key.as_str() != Some(issue.key));
                    thread.insert("dismissedJiraIssueKeys".into(), json!(dismissed));
                    links.push(record);
                    thread.insert("issues".into(), json!(links));
                    touch(&mut thread, &now);
                }
                (Some((_, record)), None, false) => {
                    links.push(record);
                    thread.insert("issues".into(), json!(links));
                    touch(&mut thread, &now);
                }
                _ => {}
            }
            "thread.issue-synced"
        }
        "thread.pin" => {
            let order = match command.body().get("orderKey") {
                Some(value) => Some(nonempty_trimmed(value).ok_or_else(refused)?),
                None => None,
            };
            let pinned = present(&thread, "pinnedAt");
            let settled = thread.get("settledOverride").and_then(Value::as_str) == Some("settled");
            let snoozed = present(&thread, "snoozedUntil");
            if !pinned {
                thread.insert("pinnedAt".into(), now.clone());
                if let Some(order) = order {
                    thread.insert("pinOrderKey".into(), json!(order));
                }
            }
            if settled {
                thread.insert("settledOverride".into(), json!("active"));
                thread.insert("settledAt".into(), Value::Null);
                thread.insert("unsettledAt".into(), now.clone());
            }
            clear_snooze(&mut thread);
            if snoozed {
                thread.insert("lastSnoozeWakeAt".into(), now.clone());
            }
            if !pinned || settled || snoozed {
                touch(&mut thread, &now);
            }
            "thread.pinned"
        }
        "thread.unpin" => {
            let pinned = present(&thread, "pinnedAt");
            thread.insert("pinnedAt".into(), Value::Null);
            thread.insert("pinOrderKey".into(), Value::Null);
            if pinned {
                touch(&mut thread, &now);
            }
            "thread.unpinned"
        }
        "thread.pin.reorder" => {
            if !present(&thread, "pinnedAt") {
                return Err(refused());
            }
            let order = command
                .field("orderKey")
                .and_then(nonempty_trimmed)
                .ok_or_else(refused)?;
            if thread.get("pinOrderKey").and_then(Value::as_str) != Some(order) {
                touch(&mut thread, &now);
            }
            thread.insert("pinOrderKey".into(), json!(order));
            "thread.pin-reordered"
        }
        "thread.active.reorder" => {
            if present(&thread, "pinnedAt")
                || thread.get("settledOverride").and_then(Value::as_str) == Some("settled")
            {
                return Err(refused());
            }
            let order = command
                .field("orderKey")
                .and_then(nonempty_trimmed)
                .ok_or_else(refused)?;
            thread.insert("activeOrderKey".into(), json!(order));
            "thread.active-reordered"
        }
        "thread.tag.set" => {
            let name = command
                .field("tag")
                .and_then(nonempty_trimmed)
                .filter(|s| s.encode_utf16().count() <= 64 && !s.chars().any(char::is_control))
                .ok_or_else(refused)?;
            let tagged = command
                .field("tagged")
                .and_then(Value::as_bool)
                .ok_or_else(refused)?;
            let mut tags = thread
                .get("tags")
                .and_then(Value::as_array)
                .filter(|list| list.iter().all(Value::is_string))
                .cloned()
                .unwrap_or_default();
            if tagged {
                if !tags.iter().any(|item| item.as_str() == Some(name)) {
                    tags.push(json!(name));
                }
            } else {
                tags.retain(|item| item.as_str() != Some(name));
            }
            thread.insert("tags".into(), json!(tags));
            "thread.tags-updated"
        }
        "thread.unsnooze" => {
            if command.field("reason").and_then(Value::as_str) != Some("user") {
                return Err(refused());
            }
            let snoozed = present(&thread, "snoozedUntil");
            clear_snooze(&mut thread);
            if snoozed {
                thread.insert("lastSnoozeWakeAt".into(), now.clone());
                touch(&mut thread, &now);
            }
            "thread.unsnoozed"
        }
        "thread.unsettle" => {
            if command.field("reason").and_then(Value::as_str) != Some("user") {
                return Err(refused());
            }
            let anchor = match command.body().get("restoreUnsettledAt") {
                None => now.clone(),
                Some(Value::Null) => Value::Null,
                Some(Value::String(s)) => json!(
                    s.parse::<jiff::Timestamp>()
                        .map_err(|_| refused())?
                        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
                        .to_string()
                ),
                _ => return Err(refused()),
            };
            let already_active =
                thread.get("settledOverride").and_then(Value::as_str) == Some("active");
            thread.insert("settledOverride".into(), json!("active"));
            thread.insert("settledAt".into(), Value::Null);
            if already_active {
                thread.entry("unsettledAt").or_insert(Value::Null);
            } else {
                thread.insert("unsettledAt".into(), anchor);
                touch(&mut thread, &now);
            }
            "thread.unsettled"
        }
        _ => unreachable!("owned commands and cases must match"),
    };

    let mut base = input.base();
    base.provider_instance_id = thread
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .map(ProviderInstanceId::new);
    Ok(Plan::accepted().with_event(DomainEvent::new(
        base,
        EventKind::parse(event).expect("event belongs to original catalog"),
        Value::Object(thread),
    )))
}

struct IssueKey<'a> {
    tracker: &'a str,
    host: &'a str,
    scope: &'a str,
    key: &'a str,
}

impl<'a> IssueKey<'a> {
    fn read(row: &'a Map<String, Value>) -> Option<Self> {
        let field = |key| row.get(key).and_then(nonempty_trimmed);
        let tracker = field("tracker")?;
        if tracker.len() > 64
            || !tracker.as_bytes().first()?.is_ascii_lowercase()
            || !tracker
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return None;
        }
        Some(Self {
            tracker,
            host: field("host")?,
            scope: field("scope")?,
            key: field("key")?,
        })
    }

    fn identity(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}",
            self.tracker,
            self.host.to_lowercase(),
            self.scope.to_lowercase(),
            self.key
        )
    }
}

fn array_field(thread: &Map<String, Value>, field: &str) -> Option<Vec<Value>> {
    match thread.get(field) {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(items)) => Some(items.clone()),
        _ => None,
    }
}

fn present(thread: &Map<String, Value>, field: &str) -> bool {
    thread.get(field).is_some_and(|v| !v.is_null())
}

fn touch(thread: &mut Map<String, Value>, now: &Value) {
    thread.insert("updatedAt".into(), now.clone());
}

fn clear_snooze(thread: &mut Map<String, Value>) {
    thread.insert("snoozedUntil".into(), Value::Null);
    thread.insert("snoozedAt".into(), Value::Null);
}

/// The pinned Effect schema's TrimmedString applies JavaScript's trim.
fn nonempty_trimmed(value: &Value) -> Option<&str> {
    let trimmed = value.as_str()?.trim_matches(|c| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
                | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    });
    (!trimmed.is_empty()).then_some(trimmed)
}
