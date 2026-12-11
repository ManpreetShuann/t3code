//! Pure thread lifecycle and preference commands.
//!
//! This slice ports the cases of Orchestrator.ts's `dispatchThreadMutation`
//! that need no provider, cross-thread or visit seam. Provider-affecting
//! mutations and cascades (archive, settle, snooze) remain unclaimed.

use serde_json::{Map, Value, json};

use super::command::ServerCommand;
use super::decide_run::run_state::{epoch_ms, latest_executed_run};
use super::decider::{DecideInput, ProjectRow};
use super::effect::{CancelUnsettled, EffectKind, EffectRequest, PendingEffect};
use super::errors::{InteractionMode, MovedState, Rejection, RuntimeMode};
use super::event::{DomainEvent, EventKind};
use super::ids::{EffectId, NodeId, ProviderInstanceId, RunId, Timestamp};
use super::plan::{Decided, Plan};
use super::provider_switch;
use super::state::{ThreadState, field, record_id};
use super::thread_pull_requests::schema as pr_schema;

/// The complete subset wired through this slice. Adding a command here must
/// not make a case with unimplemented effects look available.
pub const OWNED_COMMANDS: &[&str] = &[
    "thread.active.reorder",
    "thread.archive",
    "thread.auto-settle",
    "thread.auto-settle.set",
    "thread.delete",
    "thread.group.set",
    "thread.interaction-mode.set",
    "thread.issue.link",
    "thread.issue.unlink",
    "thread.link-origin.adopt",
    "thread.mark-unread",
    "thread.metadata.update",
    "thread.model-selection.set",
    "thread.pin",
    "thread.pin.reorder",
    "thread.project.adopt-folder",
    "thread.pull-request-link.sync",
    "thread.pull-request-watch.checks-reopen",
    "thread.pull-request-watch.sync",
    "thread.pull-request.link",
    "thread.pull-request.sync",
    "thread.pull-request.unlink",
    "thread.pull-request.watch",
    "thread.runtime-mode.set",
    "thread.settle",
    "thread.snooze",
    "thread.tag.set",
    "thread.title.regeneration.complete",
    "thread.tool-overrides.set",
    "thread.unarchive",
    "thread.unpin",
    "thread.unsnooze",
    "thread.unsettle",
    "thread.visit",
    "thread.workspace.move",
];

/// `dispatchThreadMutation`'s list of commands an archived thread refuses.
const REFUSED_WHEN_ARCHIVED: &[&str] = &[
    "thread.settle",
    "thread.unsettle",
    "thread.snooze",
    "thread.unsnooze",
    "thread.auto-settle.set",
    "thread.pin",
    "thread.unpin",
    "thread.pin.reorder",
    "thread.active.reorder",
    "thread.pull-request.sync",
];

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    if !OWNED_COMMANDS.contains(&input.command.type_tag()) || unported(&input) {
        return None;
    }
    Some(decide_owned(input))
}

/// `provider.switch`, which `dispatch.rs` routes to the handoff slice but the
/// original carries out in `dispatchThreadMutation`, sharing the plan of
/// `thread.model-selection.set`.
pub fn decide_provider_switch(input: DecideInput<'_>) -> Decided {
    decide_owned(input)
}

/// The parts of `thread.metadata.update` whose seams are not ported yet: limit
/// recovery, pull request linking, a queued continuation, and a workspace
/// change that would detach a live provider session.
fn unported(input: &DecideInput<'_>) -> bool {
    if input.command.type_tag() != "thread.metadata.update" {
        return false;
    }
    let body = input.command.body();
    if ["limitRecovery", "linkedPullRequest", "continuation"]
        .iter()
        .any(|key| body.contains_key(*key))
    {
        return true;
    }
    let Some(path) = body.get("worktreePath") else {
        return false;
    };
    let current = input
        .state
        .thread
        .as_ref()
        .and_then(|thread| thread.get("worktreePath"))
        .unwrap_or(&Value::Null);
    path != current
        && input.state.provider_sessions.iter().any(|session| {
            !matches!(
                session.get("status").and_then(Value::as_str),
                Some("stopped" | "error")
            )
        })
}

fn decide_owned(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let tag = command.type_tag();
    let state = input.state;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: tag.to_owned(),
    };
    let unported = || Rejection::unported(command.command_id(), tag);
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
    match tag {
        "thread.delete" => return delete(input, thread),
        "thread.visit" => return visit(input, thread),
        "thread.auto-settle" => return auto_settle(input, &thread),
        "thread.pull-request-watch.sync" => return pull_request_watch_sync(input, thread),
        "thread.project.adopt-folder" => return adopt_folder(input, thread),
        "thread.link-origin.adopt" => return adopt_link_origin(input, thread),
        _ => {}
    }
    // Side chats live inside their parent; carrying them along is a later slice.
    if matches!(tag, "thread.archive" | "thread.unarchive")
        && !state.cascade.side_chat_ids.is_empty()
        && !present(&thread, "deletedAt")
    {
        return Err(unported());
    }
    if present(&thread, "deletedAt") {
        return Err(refused().caused(format!("Thread {} is deleted.", command.thread_id())));
    }
    if present(&thread, "archivedAt") && REFUSED_WHEN_ARCHIVED.contains(&tag) {
        return Err(refused().caused(format!("Thread {} is archived.", command.thread_id())));
    }

    let now = json!(input.now);
    let mut effects = Vec::new();
    // Archive and settle detach every live session; a mode change only those that cannot switch.
    let mut detach: Option<(&str, bool)> = None;
    let mut terminal_cleanup = false;
    let event = match tag {
        "thread.archive" => {
            if present(&thread, "archivedAt") {
                return Err(refused());
            }
            if state.subagents.iter().any(|task| {
                field(task, "origin") == Some("app_owned")
                    && present_value(task, "childThreadId")
                    && work_active(task)
            }) {
                return Err(refused());
            }
            // Cancelling queued work, delegated cohorts, guest shares and link requests are later slices.
            if state.runs.iter().any(|run| {
                matches!(status(run), "queued" | "preparing")
                    || present_value(run, "delegatedCompletion")
            }) || state.subagents.iter().any(|task| {
                field(task, "origin") == Some("app_owned") && present_value(task, "runId")
            }) || present(&thread, "guestShare")
                || pending_link_request(state)
            {
                return Err(unported());
            }
            thread.insert("archivedAt".into(), now.clone());
            thread.insert("titleRegeneration".into(), Value::Null);
            thread.insert("guestShare".into(), Value::Null);
            end_pull_request_watches(&mut thread);
            touch(&mut thread, &now);
            detach = Some(("Thread archived.", true));
            terminal_cleanup = true;
            "thread.archived"
        }
        "thread.settle" => {
            if let Some(expected) = command.field("expectedLatestRunId") {
                let latest = state.runs.iter().max_by_key(|run| ordinal(run));
                if latest.and_then(|run| run.get("id")) != Some(expected) {
                    return Err(refused());
                }
            }
            let queued: Vec<&Value> = state
                .runs
                .iter()
                .filter(|run| status(run) == "queued")
                .collect();
            let automatic = |run: &&Value| {
                message_for(state, run).is_some_and(|message| {
                    field(message, "role") == Some("user")
                        && (field(message, "createdBy") != Some("user")
                            || ["scheduledTaskId", "notification", "delegatedCompletion"]
                                .iter()
                                .any(|key| message.get(*key).is_some()))
                })
            };
            let pending: Vec<&Value> = state
                .runtime_requests
                .iter()
                .filter(|request| status(request) == "pending")
                .collect();
            let blocking_request = pending.iter().any(|request| {
                field(request, "kind") != Some("user_input")
                    || request
                        .get("responseCapability")
                        .and_then(|capability| capability.get("type"))
                        .and_then(Value::as_str)
                        != Some("message")
            });
            let running = state.runs.iter().any(|run| {
                matches!(
                    status(run),
                    "preparing" | "starting" | "running" | "waiting"
                )
            });
            if blocking_request || running || queued.iter().any(|run| !automatic(run)) {
                return Err(refused());
            }
            // Cancelling automatic queued runs and open questions, and waiting on background work, are later slices.
            if !queued.is_empty()
                || !pending.is_empty()
                || pending_link_request(state)
                || state.turn_items.iter().any(|item| {
                    matches!(
                        field(item, "type"),
                        Some("command_execution" | "dynamic_tool" | "subagent")
                    ) && work_active(item)
                })
            {
                return Err(unported());
            }
            let was_pinned = present(&thread, "pinnedAt");
            let already_settled = thread.get("settledOverride").and_then(Value::as_str)
                == Some("settled")
                && present(&thread, "settledAt")
                && !was_pinned;
            if !already_settled {
                let settled_at = match command.field("settledAt") {
                    Some(value) => iso(value).ok_or_else(refused)?,
                    None => now.clone(),
                };
                thread.insert("settledAt".into(), settled_at);
            }
            thread.insert("settledOverride".into(), json!("settled"));
            if let Some(Value::Object(recovery)) = thread.get_mut("limitRecovery") {
                recovery.insert("autoResume".into(), Value::Bool(false));
                recovery.insert("snooze".into(), Value::Bool(false));
            }
            end_pull_request_watches(&mut thread);
            let was_snoozed = present(&thread, "snoozedUntil") || present(&thread, "snoozedAt");
            for key in [
                "unsettledAt",
                "pinnedAt",
                "pinOrderKey",
                "activeOrderKey",
                "activeOrderAt",
                "snoozedUntil",
                "snoozedAt",
            ] {
                thread.insert(key.into(), Value::Null);
            }
            if !already_settled || was_snoozed {
                touch(&mut thread, &now);
            }
            detach = Some(("Thread settled.", false));
            "thread.settled"
        }
        "thread.snooze" => {
            let until = command
                .field("snoozedUntil")
                .and_then(iso)
                .filter(|until| later_than(until, &input.now))
                .ok_or_else(refused)?;
            if state.runtime_requests.iter().any(|request| {
                status(request) == "pending" && field(request, "kind") != Some("user_input")
            }) {
                return Err(refused());
            }
            // User work held behind a usage limit needs the limit-recovery slice.
            if state.runs.iter().any(|run| {
                status(run) == "queued"
                    && !message_for(state, &run).is_some_and(|message| {
                        ["notification", "delegatedCompletion", "scheduledTaskId"]
                            .iter()
                            .any(|key| message.get(*key).is_some())
                    })
            }) {
                return Err(unported());
            }
            thread.insert("snoozedUntil".into(), until);
            let recovery = match thread.get("limitRecovery") {
                Some(Value::Object(recovery)) => {
                    let mut recovery = recovery.clone();
                    recovery.insert("snooze".into(), Value::Bool(false));
                    Value::Object(recovery)
                }
                _ => Value::Null,
            };
            thread.insert("limitRecovery".into(), recovery);
            thread.insert("snoozedAt".into(), now.clone());
            touch(&mut thread, &now);
            "thread.snoozed"
        }
        "thread.runtime-mode.set" => {
            let mode = command
                .field("runtimeMode")
                .and_then(Value::as_str)
                .and_then(RuntimeMode::parse)
                .ok_or_else(refused)?;
            // Replacing a live session needs the background-work probe, a later slice.
            if live_sessions(state).any(|session| {
                session
                    .pointer("/capabilities/sessions/supportsRuntimeModeSwitchInSession")
                    .and_then(Value::as_bool)
                    != Some(true)
            }) {
                return Err(unported());
            }
            thread.insert("runtimeMode".into(), json!(mode.as_str()));
            touch(&mut thread, &now);
            "thread.runtime-mode-updated"
        }
        "thread.tool-overrides.set" => {
            let overrides = command.field("toolOverrides").ok_or_else(refused)?.clone();
            if !tool_overrides_equal(thread.get("toolOverrides"), Some(&overrides)) {
                // A session's tools are fixed when it opens; replacing a live one needs the
                // background-work probe, a later slice.
                if live_sessions(state).next().is_some() {
                    return Err(unported());
                }
                // `threadHasUnfinishedWork`.
                if state.runs.iter().any(|run| {
                    !matches!(
                        status(run),
                        "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
                    )
                }) || state
                    .runtime_requests
                    .iter()
                    .any(|request| status(request) == "pending")
                {
                    return Err(refused());
                }
            }
            thread.insert("toolOverrides".into(), overrides);
            "thread.tool-overrides-updated"
        }
        "thread.title.regeneration.complete" => {
            let previous_title = thread.get("title").cloned().unwrap_or(Value::Null);
            let request_id = command.field("requestId").ok_or_else(refused)?;
            if thread
                .get("titleRegeneration")
                .and_then(|r| r.get("requestId"))
                == Some(request_id)
            {
                if let Some(title) = command.field("title") {
                    thread.insert("title".into(), title.clone());
                    thread.insert("titleRenamed".into(), Value::Bool(false));
                }
                if let Some(Value::Object(outcome)) = command.field("outcome") {
                    let mut outcome = outcome.clone();
                    outcome.insert("requestId".into(), request_id.clone());
                    outcome.insert("completedAt".into(), now.clone());
                    thread.insert("lastTitleRegeneration".into(), Value::Object(outcome));
                }
                thread.insert("titleRegeneration".into(), Value::Null);
                touch(&mut thread, &now);
            }
            let title_now = thread.get("title").cloned().unwrap_or(Value::Null);
            if title_now != previous_title {
                effects.push(PendingEffect::deterministic(
                    command.command_id().clone(),
                    command.thread_id().clone(),
                    EffectRequest::new(
                        EffectKind::parse("provider-session.apply-thread-title")
                            .expect("effect belongs to original catalog"),
                        json!({ "title": title_now })
                            .as_object()
                            .cloned()
                            .unwrap_or_default(),
                    ),
                ));
            }
            "thread.metadata-updated"
        }
        "thread.unarchive" => {
            if !present(&thread, "archivedAt") {
                return Err(refused());
            }
            thread.insert("archivedAt".into(), Value::Null);
            touch(&mut thread, &now);
            "thread.unarchived"
        }
        "thread.group.set" => {
            // Clients hide groups while the setting is off; this refuses one that still writes.
            if !input.policy.thread_groups_enabled {
                return Err(refused());
            }
            let current = thread.get("group");
            let same = |group: Option<&Value>| {
                ["id", "name"]
                    .iter()
                    .all(|key| group_part(group, key) == group_part(current, key))
            };
            let body = command.body();
            if body
                .get("expectedGroup")
                .is_some_and(|expected| !same(Some(expected)))
            {
                return Err(refused());
            }
            let group = body.get("group").ok_or_else(refused)?.clone();
            if same(Some(&group)) {
                return Ok(Plan::accepted());
            }
            thread.insert("group".into(), group);
            // Like a tag, a group is organization and not activity.
            "thread.tags-updated"
        }
        "thread.metadata.update" => {
            let body = command.body();
            let current = |key| thread.get(key).unwrap_or(&Value::Null);
            if body
                .get("expectedWorktreePath")
                .is_some_and(|expected| expected != current("worktreePath"))
                || body
                    .get("expectedBranch")
                    .is_some_and(|expected| expected != current("branch"))
            {
                return Err(refused());
            }
            if body.get("expectedEmpty") == Some(&Value::Bool(true))
                && (!input.state.messages.is_empty() || !input.state.runs.is_empty())
            {
                return Err(refused());
            }
            let previous_title = current("title").clone();
            let title = command.field("title").cloned();
            if let Some(title) = &title {
                thread.insert("title".into(), title.clone());
                thread.insert("titleRenamed".into(), Value::Bool(true));
            }
            for key in ["branch", "worktreePath"] {
                if let Some(value) = body.get(key) {
                    thread.insert(key.into(), value.clone());
                }
            }
            let regenerate = body.get("regenerateTitle").and_then(Value::as_bool);
            if regenerate == Some(true) {
                thread.insert(
                    "titleRegeneration".into(),
                    json!({ "requestId": command.command_id(), "startedAt": now }),
                );
            } else if regenerate == Some(false) || title.is_some() {
                thread.insert("titleRegeneration".into(), Value::Null);
            }
            touch(&mut thread, &now);
            let effect = |kind, arguments: Value| {
                PendingEffect::deterministic(
                    command.command_id().clone(),
                    command.thread_id().clone(),
                    EffectRequest::new(
                        EffectKind::parse(kind).expect("effect belongs to original catalog"),
                        arguments.as_object().cloned().unwrap_or_default(),
                    ),
                )
            };
            // Queued even while no session is live: it runs after any in-flight turn start publishes one.
            let title_now = thread.get("title").cloned().unwrap_or(Value::Null);
            if title_now != previous_title {
                effects.push(effect(
                    "provider-session.apply-thread-title",
                    json!({ "title": title_now }),
                ));
            }
            if regenerate == Some(true) {
                effects.push(effect(
                    "thread-title.generate",
                    json!({ "kind": { "type": "regenerate" } }),
                ));
            }
            "thread.metadata-updated"
        }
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
        "thread.model-selection.set" | "provider.switch" => {
            let selection = command
                .field("modelSelection")
                .and_then(provider_switch::decode_selection)
                .ok_or_else(refused)?;
            provider_switch::plan(
                command,
                state,
                &thread,
                &selection,
                &input.policy.provider_instances,
            )?;
            let switched = tag == "provider.switch"
                || thread.get("providerInstanceId") != selection.get("instanceId");
            thread.insert("providerInstanceId".into(), selection["instanceId"].clone());
            thread.insert("modelSelection".into(), selection);
            touch(&mut thread, &now);
            if switched {
                "thread.provider-switched"
            } else {
                "thread.model-selection-updated"
            }
        }
        "thread.pull-request.link" | "thread.pull-request.unlink" => {
            let read = |key| {
                command
                    .field(key)
                    .and_then(nonempty_trimmed)
                    .ok_or_else(refused)
            };
            let number = command
                .field("number")
                .and_then(Value::as_u64)
                .filter(|number| (1..=MAX_SAFE_INTEGER).contains(number))
                .ok_or_else(refused)?;
            let link = if tag == "thread.pull-request.link" {
                let source = command
                    .field("source")
                    .and_then(Value::as_str)
                    .filter(|source| {
                        matches!(
                            *source,
                            "manual" | "created" | "agent" | "stack" | "stack-dismissed"
                        )
                    })
                    .ok_or_else(refused)?;
                let web = match command.field("repositoryWebUrl") {
                    None => None,
                    Some(web) => Some(nonempty_trimmed(web).ok_or_else(refused)?),
                };
                Some((read("url")?, source, web))
            } else {
                None
            };
            super::thread_pull_requests::apply(
                &mut thread,
                &super::thread_pull_requests::LinkRequest {
                    host: read("host")?,
                    repository: read("repository")?,
                    number,
                    link,
                },
                &now,
            );
            "thread.pull-request-synced"
        }
        "thread.pull-request.watch" => {
            let read = |key| {
                command
                    .field(key)
                    .and_then(nonempty_trimmed)
                    .ok_or_else(refused)
            };
            let number = command
                .field("number")
                .and_then(Value::as_u64)
                .filter(|number| (1..=MAX_SAFE_INTEGER).contains(number))
                .ok_or_else(refused)?;
            let watching = command
                .field("watching")
                .and_then(Value::as_bool)
                .ok_or_else(refused)?;
            let until = match command.field("until") {
                None => None,
                Some(until) => Some(
                    until
                        .as_str()
                        .filter(|until| matches!(*until, "checks" | "merged"))
                        .ok_or_else(refused)?,
                ),
            };
            let checks_pending = match command.field("checksPending") {
                None => None,
                Some(pending) => Some(pending.as_bool().ok_or_else(refused)?),
            };
            let expected_ended_watch = match command.body().get("expectedEndedWatch") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(at)) => Some(Some(at.as_str())),
                Some(_) => return Err(refused()),
            };
            let link = match command.field("link") {
                None => None,
                Some(link) => {
                    let url = link
                        .get("url")
                        .and_then(nonempty_trimmed)
                        .ok_or_else(refused)?;
                    let source = link
                        .get("source")
                        .and_then(Value::as_str)
                        .filter(|source| {
                            matches!(
                                *source,
                                "manual" | "created" | "agent" | "stack" | "stack-dismissed"
                            )
                        })
                        .ok_or_else(refused)?;
                    let web = match link.get("repositoryWebUrl") {
                        None => None,
                        Some(web) => Some(nonempty_trimmed(web).ok_or_else(refused)?),
                    };
                    Some((url, source, web))
                }
            };
            if watching {
                let subagent = thread
                    .get("lineage")
                    .and_then(|lineage| lineage.get("relationshipToParent"))
                    .and_then(Value::as_str)
                    == Some("subagent");
                if subagent
                    && thread.get("creationSource").and_then(Value::as_str) == Some("provider")
                {
                    return Err(Rejection::SubagentThreadReadOnly {
                        command_id: command.command_id().clone(),
                        thread_id: command.thread_id().clone(),
                    });
                }
                // JavaScript's `!== null` also holds for a missing field.
                let set = |field: &str| thread.get(field) != Some(&Value::Null);
                if thread.get("settledOverride").and_then(Value::as_str) == Some("settled")
                    || set("settledAt")
                    || set("archivedAt")
                    // Child tasks report to their parent, which owns PR monitoring.
                    || subagent
                {
                    return Err(refused());
                }
                // Agent watches catch calls racing Stop; users can still watch.
                if link.is_some_and(|(_, source, _)| source == "agent")
                    && super::thread_pull_requests::stop_reached_latest_run(
                        &state.runs,
                        &state.turn_items,
                    )
                {
                    return Err(refused());
                }
            }
            super::thread_pull_requests::watch(
                &mut thread,
                &super::thread_pull_requests::WatchRequest {
                    host: read("host")?,
                    repository: read("repository")?,
                    number,
                    watching,
                    until,
                    checks_pending,
                    expected_ended_watch,
                    link,
                },
                &now,
            );
            "thread.pull-request-synced"
        }
        "thread.pull-request-link.sync" => {
            let (host, repository, number) = pull_request_key(command).ok_or_else(refused)?;
            let url = match command.field("url") {
                None => None,
                Some(url) => Some(nonempty_trimmed(url).ok_or_else(refused)?),
            };
            let snapshot = command
                .field("snapshot")
                .and_then(pr_schema::snapshot)
                .ok_or_else(refused)?;
            let stack = command
                .body()
                .get("stack")
                .and_then(pr_schema::nullable(pr_schema::stack))
                .ok_or_else(refused)?;
            let Some(link) = super::thread_pull_requests::link_sync(
                &thread, host, repository, number, url, snapshot, stack,
            ) else {
                return Ok(Plan::accepted());
            };
            return Ok(link_updated(&mut input, &thread, vec![link]));
        }
        "thread.pull-request-watch.checks-reopen" => {
            if !super::thread_pull_requests::reopen_checks(&mut thread) {
                return Ok(Plan::accepted());
            }
            "thread.pull-request-synced"
        }
        "thread.pull-request.sync" => {
            let body = command.body();
            let project_id = body
                .get("projectId")
                .and_then(pr_schema::trimmed)
                .ok_or_else(refused)?;
            let snapshot_sequence = body
                .get("snapshotSequence")
                .and_then(pr_schema::non_negative_int)
                .and_then(|sequence| sequence.as_u64())
                .ok_or_else(refused)?;
            let expected = body
                .get("expected")
                .and_then(pr_schema::expected_discovery)
                .ok_or_else(refused)?;
            let branch = body
                .get("branchPullRequest")
                .and_then(pr_schema::nullable(pr_schema::linked_pull_request))
                .ok_or_else(refused)?;
            let linked = match body.get("linkedPullRequest") {
                None => None,
                Some(linked) => Some(pr_schema::linked_pull_request(linked).ok_or_else(refused)?),
            };
            let project = input
                .policy
                .projects
                .iter()
                .find(|project| Some(project.id.as_str()) == project_id.as_str());
            let stored = |key: &str| thread.get(key).unwrap_or(&Value::Null).clone();
            // A replacement rewrites pullRequests, which the expected fields do not capture.
            let replaced_since =
                linked.is_some() && input.policy.thread_sequence.unwrap_or(0) > snapshot_sequence;
            if project.is_none_or(|project| {
                Some(project.workspace_root.as_str()) != expected["workspaceRoot"].as_str()
            }) || replaced_since
                || thread.get("projectId") != Some(&project_id)
                || thread.get("branch") != Some(&expected["branch"])
                || thread.get("worktreePath") != Some(&expected["worktreePath"])
                || !super::thread_pull_requests::linked_pull_requests_equal(
                    &stored("linkedPullRequest"),
                    &expected["linkedPullRequest"],
                )
                || !super::thread_pull_requests::linked_pull_requests_equal(
                    &stored("branchPullRequest"),
                    &expected["branchPullRequest"],
                )
            {
                return Err(refused().caused(format!(
                    "Thread {} changed before pull request discovery.",
                    command.thread_id()
                )));
            }
            super::thread_pull_requests::pull_request_sync(
                &mut thread,
                branch,
                linked.as_ref(),
                &now,
            );
            "thread.pull-request-synced"
        }
        "thread.workspace.move" => {
            refuse_moved_thread(command, &thread)?;
            let reject = |cause: &str| refused().caused(cause);
            let body = command.body();
            if thread.get("projectId") != body.get("expectedProjectId")
                || thread.get("worktreePath") != body.get("expectedWorktreePath")
            {
                return Err(reject("The thread's workspace changed. Try again."));
            }
            // JavaScript's `!== null` also holds for a missing field.
            if thread.get("archivedAt") != Some(&Value::Null)
                || thread
                    .get("lineage")
                    .and_then(|lineage| lineage.get("relationshipToParent"))
                    .and_then(Value::as_str)
                    == Some("subagent")
            {
                return Err(reject(
                    "Only active threads outside a subagent session can change workspace.",
                ));
            }
            if handoff_state(&thread) == Some("pending") {
                return Err(reject(
                    "Cancel the current machine move before changing workspace.",
                ));
            }
            if state.has_active_work() {
                return Err(reject(
                    "Finish or stop the thread's current work before moving it.",
                ));
            }
            // The checkpoint-capture probe reads the outbox, and the destination is checked on disk.
            return Err(unported());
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
        "thread.mark-unread" => {
            let visited_at = state
                .latest_run_completed_at
                .as_deref()
                .and_then(|at| at.parse::<jiff::Timestamp>().ok())
                .and_then(|at| at.checked_sub(jiff::SignedDuration::from_millis(1)).ok())
                .ok_or_else(refused)?;
            // Retire the wake before rewinding the visit, preserving its settlement timer.
            let snoozed_until = thread.get("snoozedUntil").cloned().unwrap_or(Value::Null);
            if !snoozed_until.is_null() && !later_than(&snoozed_until, &input.now) {
                clear_snooze(&mut thread);
                thread.insert("lastSnoozeWakeAt".into(), snoozed_until);
            }
            thread.insert(
                "lastVisitedAt".into(),
                json!(visited_at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()),
            );
            "thread.marked-unread"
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
    let mut plan = Plan::accepted().with_event(DomainEvent::new(
        base,
        EventKind::parse(event).expect("event belongs to original catalog"),
        Value::Object(thread),
    ));
    if let Some((reason, revoke)) = detach {
        for session in live_sessions(state) {
            let Some(session_id) = record_id(session) else {
                continue;
            };
            let mut base = input.base();
            if let Some(instance) = field(session, "providerInstanceId") {
                let instance = ProviderInstanceId::new(instance);
                base = match field(session, "driver") {
                    Some(driver) => base.with_provider(driver, instance),
                    None => base.with_provider_instance(instance),
                };
            }
            plan.events.push(DomainEvent::new(
                base,
                EventKind::parse("provider-session.detached")
                    .expect("event belongs to original catalog"),
                json!({ "providerSessionId": session_id, "detachedAt": now, "reason": reason }),
            ));
            let mut request = json!({ "providerSessionId": session_id, "detail": reason });
            if revoke {
                // Terminal detaches revoke MCP credentials; reattachments keep them.
                request["revokeMcpCredential"] = Value::Bool(true);
            }
            effects.push(PendingEffect {
                id: EffectId::new(format!(
                    "effect:{}:provider-session.detach:{session_id}",
                    command.command_id()
                )),
                command_id: command.command_id().clone(),
                thread_id: command.thread_id().clone(),
                request: EffectRequest::new(
                    EffectKind::parse("provider-session.detach")
                        .expect("effect belongs to original catalog"),
                    request.as_object().cloned().unwrap_or_default(),
                ),
                available_at: None,
            });
        }
    }
    if terminal_cleanup {
        effects.push(PendingEffect::deterministic(
            command.command_id().clone(),
            command.thread_id().clone(),
            EffectRequest::bare(
                EffectKind::parse("terminal.cleanup").expect("effect belongs to original catalog"),
            ),
        ));
    }
    plan.effects = effects;
    Ok(plan)
}

/// `planThreadDeletion` for a thread with no side chats or nested threads.
fn delete(mut input: DecideInput<'_>, mut thread: Map<String, Value>) -> Decided {
    let command = input.command;
    let state = input.state;
    let unported = || Rejection::unported(command.command_id(), command.type_tag());
    // Checked under the thread lock: a message sent since the client looked keeps the thread.
    if command.field("onlyIfUnused") == Some(&Value::Bool(true))
        && (!state.runs.is_empty() || !state.messages.is_empty())
    {
        return Ok(Plan::accepted());
    }
    // Cascades, delegated cohorts and attachment cleanup are later slices.
    if !state.cascade.side_chat_ids.is_empty()
        || !state.cascade.nested_thread_ids.is_empty()
        || state
            .runs
            .iter()
            .any(|run| present_value(run, "delegatedCompletion"))
        || state
            .subagents
            .iter()
            .any(|task| field(task, "origin") == Some("app_owned") && present_value(task, "runId"))
        || state.messages.iter().any(|message| {
            message
                .get("attachments")
                .and_then(Value::as_array)
                .is_some_and(|attachments| !attachments.is_empty())
        })
    {
        return Err(unported());
    }
    let now = json!(input.now);
    if !present(&thread, "deletedAt") {
        thread.insert("deletedAt".into(), now.clone());
    }
    thread.insert("titleRegeneration".into(), Value::Null);
    touch(&mut thread, &now);
    let instance =
        |record: &Value| field(record, "providerInstanceId").map(ProviderInstanceId::new);
    let mut plan = Plan::accepted();
    let mut push = |input: &mut DecideInput<'_>,
                    kind: &str,
                    run: Option<&str>,
                    node: Option<&str>,
                    provider: Option<ProviderInstanceId>,
                    payload: Value| {
        let mut base = input.base();
        base.run_id = run.map(RunId::new);
        base.node_id = node.map(NodeId::new);
        base.provider_instance_id = provider;
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse(kind).expect("event belongs to original catalog"),
            payload,
        ));
    };
    let thread_instance = thread
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .map(ProviderInstanceId::new);
    push(
        &mut input,
        "thread.deleted",
        None,
        None,
        thread_instance,
        Value::Object(thread),
    );

    let active: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| {
            matches!(
                status(run),
                "preparing" | "queued" | "starting" | "running" | "waiting"
            )
        })
        .collect();
    let active_run = |id: Option<&str>| {
        active
            .iter()
            .copied()
            .find(|run| id.is_some() && record_id(run) == id)
    };
    let cancelled = |record: &Value, extra: Value| {
        let mut record = record.as_object().cloned().unwrap_or_default();
        record.insert("status".into(), json!("cancelled"));
        record.extend(extra.as_object().cloned().unwrap_or_default());
        Value::Object(record)
    };
    for run in &active {
        push(
            &mut input,
            "run.updated",
            record_id(run),
            None,
            instance(run),
            cancelled(run, json!({ "queuePosition": null, "completedAt": now })),
        );
    }
    for attempt in &state.attempts {
        let Some(run) = active_run(field(attempt, "runId")) else {
            continue;
        };
        if !matches!(status(attempt), "pending" | "running") {
            continue;
        }
        push(
            &mut input,
            "run-attempt.updated",
            field(attempt, "runId"),
            field(attempt, "rootNodeId"),
            instance(run),
            cancelled(attempt, json!({ "completedAt": now })),
        );
    }
    for node in &state.nodes {
        let Some(run) = active_run(field(node, "runId")) else {
            continue;
        };
        if !work_active(node) {
            continue;
        }
        push(
            &mut input,
            "node.updated",
            record_id(run),
            record_id(node),
            instance(run),
            cancelled(node, json!({ "completedAt": now })),
        );
    }
    for request in state
        .runtime_requests
        .iter()
        .filter(|r| status(r) == "pending")
    {
        push(
            &mut input,
            "runtime-request.updated",
            None,
            field(request, "nodeId"),
            None,
            cancelled(
                request,
                json!({
                    "responseCapability": {"type": "not_resumable", "reason": "The thread was deleted."},
                    "resolvedAt": now,
                }),
            ),
        );
    }
    let effect = |kind: &str, arguments: Value| {
        PendingEffect::deterministic(
            command.command_id().clone(),
            command.thread_id().clone(),
            EffectRequest::new(
                EffectKind::parse(kind).expect("effect belongs to original catalog"),
                arguments.as_object().cloned().unwrap_or_default(),
            ),
        )
    };
    let mut effects = Vec::new();
    // An errored session can still own a reusable live runtime.
    for session in state
        .provider_sessions
        .iter()
        .filter(|s| status(s) != "stopped")
    {
        let Some(session_id) = record_id(session) else {
            continue;
        };
        let mut base = input.base();
        base.driver = field(session, "driver").map(str::to_owned);
        base.provider_instance_id = instance(session);
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse("provider-session.detached").expect("event belongs to original catalog"),
            json!({ "providerSessionId": session_id, "detachedAt": now, "reason": "Thread deleted." }),
        ));
        let mut detach = effect(
            "provider-session.detach",
            json!({ "providerSessionId": session_id, "detail": "Thread deleted.", "revokeMcpCredential": true }),
        );
        detach.id = EffectId::new(format!(
            "effect:{}:provider-session.detach:{session_id}",
            command.command_id()
        ));
        effects.push(detach);
    }
    for kind in [
        "scheduled-tasks.cleanup",
        "terminal.cleanup",
        "preview.cleanup",
        "thread-content.purge",
    ] {
        effects.push(effect(kind, json!({})));
    }
    plan.effects = effects;
    // A continuation would hold off the purge, and a late title would bring text back.
    // A start still opening its session would attach it after the detach above ran.
    plan.cancel_unsettled = Some(CancelUnsettled {
        effect_kinds: [
            "provider-runtime.continue",
            "thread-title.generate",
            "provider-turn.start",
            "provider-turn.restart",
        ]
        .iter()
        .map(|kind| EffectKind::parse(kind).expect("effect belongs to original catalog"))
        .collect(),
        reason: "Thread deleted.".to_owned(),
    });
    Ok(plan)
}

/// `dispatchThreadVisit`: read state only, never the thread's activity time.
fn visit(mut input: DecideInput<'_>, thread: Map<String, Value>) -> Decided {
    let command = input.command;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    if present(&thread, "deletedAt") {
        return Err(refused());
    }
    let visited = command
        .field("visitedAt")
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
        .ok_or_else(refused)?;
    let last = thread
        .get("lastVisitedAt")
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<jiff::Timestamp>().ok());
    let moves_forward = last.is_none_or(|last| visited > last);
    let now_ms = input
        .now
        .as_str()
        .parse::<jiff::Timestamp>()
        .map(|now| now.as_millisecond())
        .map_err(|_| refused())?;
    let opens = (command.field("opened") == Some(&Value::Bool(true))).then(|| {
        record_thread_open(
            thread.get("opens").and_then(Value::as_object),
            now_ms,
            command.field("searchQuery").and_then(Value::as_str),
        )
    });
    if !moves_forward && opens.is_none() {
        // A stale visit changes no read state.
        return Ok(Plan::accepted());
    }
    let mut payload = Map::new();
    payload.insert(
        "lastVisitedAt".into(),
        if moves_forward {
            json!(visited.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        } else {
            thread.get("lastVisitedAt").cloned().unwrap_or(Value::Null)
        },
    );
    if let Some(opens) = opens {
        payload.insert("opens".into(), opens);
    }
    let mut base = input.base();
    base.provider_instance_id = thread
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .map(ProviderInstanceId::new);
    Ok(Plan::accepted().with_event(DomainEvent::new(
        base,
        EventKind::parse("thread.visit-recorded").expect("event belongs to original catalog"),
        Value::Object(payload),
    )))
}

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const THREAD_OPEN_DEDUPE_MS: f64 = 10.0 * 60.0 * 1000.0;
const SEARCH_RECENCY_HALF_LIFE_MS: f64 = 14.0 * DAY_MS;
const PICK_WINDOW_MS: f64 = 21.0 * DAY_MS;
const THREAD_SEARCH_PICK_LIMIT: usize = 3;
const THREAD_SEARCH_PICK_MAX_LENGTH: usize = 32;

/// `recordThreadOpen` (`packages/shared/src/paletteSearch.ts`).
fn record_thread_open(
    previous: Option<&Map<String, Value>>,
    at: i64,
    query: Option<&str>,
) -> Value {
    let at = at as f64;
    let number = |record: &Map<String, Value>, key: &str| record.get(key).and_then(Value::as_f64);
    let pick = picked_query(query.unwrap_or_default());
    let earlier: Vec<Value> = previous
        .and_then(|previous| previous.get("picks"))
        .and_then(Value::as_array)
        .map(|picks| {
            picks
                .iter()
                .filter(|entry| {
                    entry
                        .get("at")
                        .and_then(Value::as_f64)
                        .is_some_and(|t| at - t <= PICK_WINDOW_MS)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let picks: Vec<Value> = if pick.is_empty() {
        earlier
    } else {
        std::iter::once(json!({ "query": pick, "at": js_number(at) }))
            .chain(
                earlier
                    .into_iter()
                    .filter(|entry| entry.get("query").and_then(Value::as_str) != Some(&pick)),
            )
            .take(THREAD_SEARCH_PICK_LIMIT)
            .collect()
    };
    let previous_opened = previous.and_then(|previous| number(previous, "openedAt"));
    let opened_at = previous_opened.map_or(at, |opened| opened.max(at));
    let last_scored_at =
        previous.and_then(|previous| number(previous, "scoredAt").or(previous_opened));
    if let (Some(previous), Some(last_scored_at)) = (previous, last_scored_at)
        && at - last_scored_at < THREAD_OPEN_DEDUPE_MS
    {
        let mut opens = previous.clone();
        opens.insert("openedAt".into(), js_number(opened_at));
        if last_scored_at != opened_at {
            opens.insert("scoredAt".into(), js_number(last_scored_at));
        }
        opens.insert("picks".into(), Value::Array(picks));
        return Value::Object(opens);
    }
    let score = match (
        previous.and_then(|previous| number(previous, "score")),
        last_scored_at,
    ) {
        (Some(score), Some(last)) => {
            score * 2f64.powf(-(at - last).max(0.0) / SEARCH_RECENCY_HALF_LIFE_MS) + 1.0
        }
        _ => 1.0,
    };
    let mut opens = Map::new();
    opens.insert("openedAt".into(), js_number(opened_at));
    if at != opened_at {
        opens.insert("scoredAt".into(), js_number(at));
    }
    opens.insert("score".into(), js_number(score));
    opens.insert("picks".into(), Value::Array(picks));
    Value::Object(opens)
}

/// `pickedQuery`: folded, cut to the stored length without splitting a
/// surrogate pair.
fn picked_query(query: &str) -> String {
    use crate::services::orchestration::fold;
    let mut cut = fold::fold_query_words(&fold::units(query));
    cut.truncate(THREAD_SEARCH_PICK_MAX_LENGTH);
    if cut
        .last()
        .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
    {
        cut.pop();
    }
    fold::string(&cut).trim().to_owned()
}

/// A JavaScript number as `JSON.stringify` writes it: integral values carry
/// no fraction.
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// `threadToolOverridesEqual` (`packages/shared/src/agentTools.ts`).
fn tool_overrides_equal(left: Option<&Value>, right: Option<&Value>) -> bool {
    let switches = |side: Option<&Value>, key: &str| {
        side.and_then(|value| value.get(key))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    ["mcpServers", "skills"]
        .iter()
        .all(|key| switches(left, key) == switches(right, key))
}

fn status(record: &Value) -> &str {
    field(record, "status").unwrap_or_default()
}

/// `isOrchestrationV2WorkActive`.
fn work_active(record: &Value) -> bool {
    matches!(status(record), "pending" | "running" | "waiting")
}

fn ordinal(run: &Value) -> i64 {
    run.get("ordinal")
        .and_then(Value::as_i64)
        .unwrap_or(i64::MIN)
}

fn present_value(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(|value| !value.is_null())
}

fn live_sessions(state: &ThreadState) -> impl Iterator<Item = &Value> {
    state
        .provider_sessions
        .iter()
        .filter(|session| !matches!(status(session), "stopped" | "error"))
}

fn message_for<'a>(state: &'a ThreadState, run: &Value) -> Option<&'a Value> {
    let id = run.get("userMessageId")?;
    state
        .messages
        .iter()
        .find(|message| message.get("id") == Some(id))
}

/// `closePendingLinkRequests` would cancel these.
fn pending_link_request(state: &ThreadState) -> bool {
    state.turn_items.iter().any(|item| {
        field(item, "type") == Some("link_request")
            && status(item) == "waiting"
            && field(item, "linkStatus") == Some("pending")
    })
}

/// `withPullRequestWatch(link, undefined)` on every link: the watch ends and
/// is kept as `endedWatch`.
fn end_pull_request_watches(thread: &mut Map<String, Value>) {
    let Some(Value::Array(links)) = thread.get("pullRequests") else {
        // `thread.pullRequests?.map(...)` leaves a missing or null list unset.
        thread.remove("pullRequests");
        return;
    };
    let links = links
        .iter()
        .map(|link| {
            let Some(link) = link.as_object() else {
                return link.clone();
            };
            let mut rest = link.clone();
            let previous = rest.remove("watch").filter(|watch| !watch.is_null());
            let ended = previous.or_else(|| rest.remove("endedWatch"));
            rest.remove("endedWatch");
            if let Some(ended) = ended {
                rest.insert("endedWatch".into(), ended);
            }
            Value::Object(rest)
        })
        .collect();
    thread.insert("pullRequests".into(), Value::Array(links));
}

/// An Effect `DateTimeUtc` read from the wire, in the form it encodes back to.
fn iso(value: &Value) -> Option<Value> {
    let parsed = value.as_str()?.parse::<jiff::Timestamp>().ok()?;
    Some(json!(parsed.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()))
}

fn later_than(value: &Value, now: &Timestamp) -> bool {
    let parse = |text: &str| text.parse::<jiff::Timestamp>().ok();
    match (value.as_str().and_then(parse), parse(now.as_str())) {
        (Some(value), Some(now)) => value > now,
        _ => false,
    }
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

fn group_part<'a>(group: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    group
        .and_then(|group| group.get(key))
        .filter(|value| !value.is_null())
}

fn present(thread: &Map<String, Value>, field: &str) -> bool {
    thread.get(field).is_some_and(|v| !v.is_null())
}

/// `Number.MAX_SAFE_INTEGER`, the bound of an Effect `Int`.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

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

/// `ProjectStoreV2.get` for the projects `thread.pull-request.sync` and
/// `thread.project.adopt-folder` read, which the caller puts in
/// [`super::decider::RuntimePolicy::projects`]. Deleted projects are left
/// out, as `get` leaves them out.
pub fn project_rows(
    store: &super::sqlite_store::SqliteEngineStore,
    command: &ServerCommand,
) -> Result<Vec<ProjectRow>, super::errors::StoreError> {
    use rusqlite::OptionalExtension;
    let tag = command.type_tag();
    if !matches!(
        tag,
        "thread.pull-request.sync" | "thread.project.adopt-folder"
    ) {
        return Ok(Vec::new());
    }
    let named = command
        .field("projectId")
        .and_then(Value::as_str)
        .map(|id| crate::services::orchestration::decode::js_trim(id).to_owned());
    store.read(|connection| {
        let mut ids: Vec<String> = named.into_iter().collect();
        if tag == "thread.project.adopt-folder"
            && let Some(current) = connection
                .query_row(
                    "SELECT project_id FROM orchestration_v2_projection_threads
                     WHERE thread_id = ?1",
                    [command.thread_id().as_str()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
        {
            ids.push(current);
        }
        let mut rows = Vec::new();
        for id in ids {
            if rows.iter().any(|row: &ProjectRow| row.id == id) {
                continue;
            }
            let row = connection
                .query_row(
                    "SELECT workspace_root, archived_at FROM projection_projects
                     WHERE project_id = ?1 AND deleted_at IS NULL",
                    [&id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            if let Some((workspace_root, archived_at)) = row {
                rows.push(ProjectRow {
                    id,
                    workspace_root,
                    archived: archived_at.is_some(),
                });
            }
        }
        Ok(rows)
    })
}

/// `ThreadPullRequestKey` of a command, trimmed as its schema decodes it.
fn pull_request_key(command: &ServerCommand) -> Option<(&str, &str, u64)> {
    let number = command
        .field("number")
        .and_then(Value::as_u64)
        .filter(|number| (1..=MAX_SAFE_INTEGER).contains(number))?;
    Some((
        command.field("host").and_then(nonempty_trimmed)?,
        command.field("repository").and_then(nonempty_trimmed)?,
        number,
    ))
}

/// One event about the thread as a whole.
fn thread_event(input: &mut DecideInput<'_>, thread: Map<String, Value>, kind: &str) -> Plan {
    let mut base = input.base();
    base.provider_instance_id = thread
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .map(ProviderInstanceId::new);
    Plan::accepted().with_event(DomainEvent::new(
        base,
        EventKind::parse(kind).expect("event belongs to original catalog"),
        Value::Object(thread),
    ))
}

/// A `thread.pull-request-link-updated` event per updated link.
fn link_updated(
    input: &mut DecideInput<'_>,
    thread: &Map<String, Value>,
    links: Vec<Value>,
) -> Plan {
    let instance = thread
        .get("providerInstanceId")
        .and_then(Value::as_str)
        .map(ProviderInstanceId::new);
    let mut plan = Plan::accepted();
    for link in links {
        let mut base = input.base();
        base.provider_instance_id = instance.clone();
        plan.events.push(DomainEvent::new(
            base,
            EventKind::parse("thread.pull-request-link-updated")
                .expect("event belongs to original catalog"),
            link,
        ));
    }
    plan
}

fn handoff_state(thread: &Map<String, Value>) -> Option<&str> {
    thread
        .get("handoff")
        .and_then(|handoff| handoff.get("state"))
        .and_then(Value::as_str)
}

/// `refuseMovedThread`.
fn refuse_moved_thread(
    command: &ServerCommand,
    thread: &Map<String, Value>,
) -> Result<(), Rejection> {
    let state = match handoff_state(thread) {
        Some("departing") => MovedState::Departing,
        Some("departed") => MovedState::Departed,
        _ => return Ok(()),
    };
    Err(Rejection::ThreadMoved {
        command_id: command.command_id().clone(),
        thread_id: command.thread_id().clone(),
        label: thread
            .get("handoff")
            .and_then(|handoff| field(handoff, "label"))
            .unwrap_or_default()
            .to_owned(),
        state,
    })
}

/// The `thread.auto-settle` case of `dispatchOnce`: the sweep's settle, unless
/// the thread changed since the sweep looked or a queued run may still start.
fn auto_settle(input: DecideInput<'_>, thread: &Map<String, Value>) -> Decided {
    let command = input.command;
    let state = input.state;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let snapshot_at = command
        .field("snapshotAt")
        .and_then(Value::as_str)
        .and_then(epoch_ms)
        .ok_or_else(refused)?;
    if let Some(settled_at) = command.field("settledAt") {
        iso(settled_at).ok_or_else(refused)?;
    }
    // Recheck live state; changes and explicit overrides take precedence over the sweep snapshot.
    if thread.get("settledOverride") != Some(&Value::Null)
        || thread
            .get("updatedAt")
            .and_then(Value::as_str)
            .and_then(epoch_ms)
            .is_some_and(|updated| updated > snapshot_at)
    {
        return Err(refused().caused(format!(
            "Thread {} changed before automatic settlement.",
            command.thread_id()
        )));
    }
    // The completion reaction starts or holds the queue just after a run ends; settling
    // first would cancel an automatic wake it was about to start.
    let ended = latest_executed_run(&state.runs)
        .and_then(|run| field(run, "completedAt"))
        .and_then(epoch_ms);
    if let (Some(ended), Some(now)) = (ended, epoch_ms(input.now.as_str()))
        && state.runs.iter().any(|run| status(run) == "queued")
        && (now - ended).abs() < QUEUED_TURN_START_GRACE_MS
    {
        return Err(refused().caused(format!(
            "Thread {} has a queued run that may still start.",
            command.thread_id()
        )));
    }
    let mut settle = json!({
        "type": "thread.settle",
        "commandId": command.command_id().as_str(),
        "threadId": command.thread_id().as_str(),
    });
    if let Some(settled_at) = command.field("settledAt") {
        settle["settledAt"] = settled_at.clone();
    }
    let settle = ServerCommand::decode_internal(&settle).map_err(|_| refused())?;
    decide_owned(DecideInput {
        state,
        command: &settle,
        now: input.now,
        ids: input.ids,
        policy: input.policy,
    })
    .map_err(|rejection| match rejection {
        Rejection::Unsupported { .. } => {
            Rejection::unported(command.command_id(), command.type_tag())
        }
        rejection => rejection,
    })
}

/// `QUEUED_TURN_START_GRACE_MS`.
const QUEUED_TURN_START_GRACE_MS: i64 = 2 * 60 * 1_000;

/// `dispatchPullRequestWatchSync`: rechecks every watch the reactor read,
/// records each read, and leaves the wake it carries to `dispatchMessage`.
fn pull_request_watch_sync(mut input: DecideInput<'_>, thread: Map<String, Value>) -> Decided {
    use super::thread_pull_requests as links;
    let command = input.command;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let body = command.body();
    let mut raw: Vec<&Map<String, Value>> = vec![body];
    if let Some(others) = body.get("others").filter(|others| !others.is_null()) {
        for other in others.as_array().ok_or_else(refused)? {
            raw.push(other.as_object().ok_or_else(refused)?);
        }
    }
    let entries = raw
        .into_iter()
        .map(read_watch_entry)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(refused)?
        .into_iter()
        .map(|entry| {
            let link = links::visible_link(&thread, entry.host, entry.repository, entry.number);
            (entry, link)
        })
        .collect::<Vec<_>>();
    let wake = body.get("wake").filter(|wake| !wake.is_null());
    let set = |key: &str| thread.get(key) != Some(&Value::Null);
    let lineage = thread
        .get("lineage")
        .and_then(|lineage| lineage.get("relationshipToParent"))
        .and_then(Value::as_str);
    let inactive = set("archivedAt")
        || thread.get("settledOverride").and_then(Value::as_str) == Some("settled")
        || set("settledAt")
        || matches!(handoff_state(&thread), Some("departing" | "departed"))
        || (lineage == Some("subagent")
            && thread.get("creationSource").and_then(Value::as_str) == Some("provider"));
    // An idle thread dispatches immediately, bypassing queued-wake validation.
    let monitor = wake
        .and_then(|wake| wake.pointer("/notification/source/kind"))
        .and_then(Value::as_str)
        == Some("monitor");
    let outdated: Vec<bool> = entries
        .iter()
        .map(|(entry, link)| {
            monitor
                && entry.watch.is_some()
                && links::snapshot_ends_watch(
                    link.as_ref().and_then(|link| link.get("snapshot")),
                    entry.started_at,
                )
        })
        .collect();
    if entries.iter().any(|(entry, link)| {
        link.as_ref().and_then(links::watch_started_at) != Some(entry.started_at)
    }) || (wake.is_some() && inactive)
        // One wake cannot drop the news of just some of its pull requests; the sender splits it.
        || (entries.len() > 1 && outdated.iter().any(|outdated| *outdated))
    {
        return Err(refused()
            .caused("The pull request watch ended or its thread settled while it was read."));
    }
    if present(&thread, "deletedAt") {
        return Err(refused().caused(format!("Thread {} is deleted.", command.thread_id())));
    }
    let updated: Vec<Value> = entries
        .iter()
        .filter_map(|(entry, _)| links::watch_sync(&thread, entry))
        .collect();
    let mut plan = link_updated(&mut input, &thread, updated);
    let Some(wake) = wake.filter(|_| !outdated[0]) else {
        return Ok(plan);
    };
    // The wake is a notification message dispatched in the same command.
    let wake = wake.as_object().ok_or_else(refused)?;
    let others = body
        .get("others")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let sections = wake.get("sections").and_then(Value::as_array);
    let stamps: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(index, (entry, _))| {
            let key = crate::services::pull_request_keys::normalize_key(
                crate::services::pull_request_keys::KeySource {
                    host: entry.host,
                    repository: entry.repository,
                    number: entry.number,
                    authority: None,
                    url: None,
                },
            );
            let includes_remarks = if index == 0 {
                wake.get("includesRemarks")
            } else {
                others[index - 1].get("includesRemarks")
            } == Some(&Value::Bool(true));
            let head = if includes_remarks {
                Value::Null
            } else {
                entry
                    .watch
                    .and_then(|watch| watch.get("headSha"))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            let mut stamp = json!({
                "host": key.host, "repository": key.repository, "number": key.number,
                "watchStartedAt": entry.started_at, "headSha": head,
            });
            if entry.watch.is_none() {
                stamp["watchEnded"] = json!(true);
            }
            if let Some(section) = sections
                .filter(|_| entries.len() > 1)
                .and_then(|sections| sections.get(index))
            {
                stamp["section"] = section.clone();
            }
            stamp
        })
        .collect();
    let mut notification = wake
        .get("notification")
        .cloned()
        .filter(Value::is_object)
        .ok_or_else(refused)?;
    if notification.pointer("/source/kind").and_then(Value::as_str) == Some("monitor") {
        let mut source = json!({"kind": "monitor", "pullRequest": stamps[0]});
        if stamps.len() > 1 {
            source["otherPullRequests"] = json!(stamps[1..]);
        }
        notification["source"] = source;
    }
    let message = ServerCommand::decode_internal(&json!({
        "type": "message.dispatch", "commandId": command.command_id(),
        "threadId": command.thread_id(),
        "messageId": wake.get("messageId"), "text": wake.get("text"),
        "notification": notification, "attachments": [],
        "dispatchMode": {"type": "queue_after_active"},
        "createdBy": "agent", "creationSource": "server",
    }))
    .map_err(|_| refused())?;
    // The message reads the thread as the link updates left it.
    let mut after = input.state.clone();
    if let Some(Value::Object(stored)) = after.thread.as_mut() {
        for event in &plan.events {
            let link = &event.payload;
            if let Some(Value::Array(links)) = stored.get_mut("pullRequests")
                && let Some(slot) = links.iter_mut().find(|candidate| {
                    ["host", "repository", "number"]
                        .iter()
                        .all(|key| candidate.get(*key) == link.get(*key))
                })
            {
                *slot = link.clone();
            }
        }
    }
    let sent = super::dispatch::decide(DecideInput {
        state: &after,
        command: &message,
        now: input.now.clone(),
        ids: input.ids,
        policy: input.policy,
    })
    .ok_or_else(refused)??;
    plan.events.extend(sent.events);
    plan.effects.extend(sent.effects);
    Ok(plan)
}

/// `dispatchThreadProjectAdoptFolder`: moves a thread to a project rooted at
/// the folder it already works in, so its cwd never changes.
fn adopt_folder(mut input: DecideInput<'_>, mut thread: Map<String, Value>) -> Decided {
    let command = input.command;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let reject =
        |cause: String| refused().caused(format!("Thread {} {cause}", command.thread_id()));
    if present(&thread, "deletedAt") {
        return Err(reject("is deleted.".into()));
    }
    if input.state.has_active_work() {
        return Err(reject(
            "still has work in progress. Finish or stop it first.".into(),
        ));
    }
    let project_id = command
        .field("projectId")
        .and_then(Value::as_str)
        .ok_or_else(refused)?;
    let row = |id: Option<&str>| {
        input
            .policy
            .projects
            .iter()
            .find(|project| Some(project.id.as_str()) == id)
    };
    let Some(target) = row(Some(project_id)) else {
        return Err(reject(format!(
            "cannot move to missing project {project_id}."
        )));
    };
    let current = row(thread.get("projectId").and_then(Value::as_str));
    // The thread always lands in the project root, so the move must not change its cwd.
    let cwd = thread
        .get("worktreePath")
        .and_then(Value::as_str)
        .or(current.map(|project| project.workspace_root.as_str()));
    if cwd != Some(target.workspace_root.as_str()) {
        return Err(reject(format!(
            "does not work in {}.",
            target.workspace_root
        )));
    }
    let now = json!(input.now);
    thread.insert("projectId".into(), json!(project_id));
    thread.insert("worktreePath".into(), Value::Null);
    touch(&mut thread, &now);
    Ok(thread_event(&mut input, thread, "thread.metadata-updated"))
}

/// `dispatchThreadLinkOriginAdopt`: lifts the fence from a thread that was
/// moved here.
fn adopt_link_origin(mut input: DecideInput<'_>, mut thread: Map<String, Value>) -> Decided {
    let command = input.command;
    if present(&thread, "deletedAt") {
        return Err(Rejection::Dispatch {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
        }
        .caused(format!(
            "Thread {} is deleted.",
            thread
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(command.thread_id().as_str())
        )));
    }
    let Some(mut origin) = thread.get("linkOrigin").and_then(Value::as_object).cloned() else {
        return Ok(Plan::accepted());
    };
    if origin.get("adopted") == Some(&Value::Bool(true)) {
        return Ok(Plan::accepted());
    }
    origin.insert("adopted".into(), Value::Bool(true));
    let now = json!(input.now);
    thread.insert("linkOrigin".into(), Value::Object(origin));
    touch(&mut thread, &now);
    Ok(thread_event(&mut input, thread, "thread.metadata-updated"))
}

fn read_watch_entry(
    entry: &Map<String, Value>,
) -> Option<super::thread_pull_requests::WatchSyncEntry<'_>> {
    let watch = entry.get("watch")?;
    Some(super::thread_pull_requests::WatchSyncEntry {
        host: entry.get("host")?.as_str()?,
        repository: entry.get("repository")?.as_str()?,
        number: entry.get("number")?.as_u64()?,
        started_at: entry.get("startedAt")?.as_str()?,
        watch: (!watch.is_null()).then_some(watch),
        checks_pending_before: entry.contains_key("checksPendingBefore"),
        ended_watch: entry.get("endedWatch").filter(|ended| !ended.is_null()),
    })
}
