//! The queue drain: after a run settles, the next waiting message starts.
//!
//! Ported from `Orchestrator.ts` `startNextQueuedRunOnce` (with
//! `usageLimitHoldsQueue`, `queuedRunModelSelection` and `nextQueuedRun`), for
//! the queue this server builds: ordinary user messages that wait on the
//! thread's own provider and model. [`plan`] is the pure decision. Whatever
//! the original would hand to a seam this server does not run (a provider
//! switch or handoff, a fresh context, a goal, a notification or delegated
//! completion in the queue, an unread steer, a scope that must be prepared
//! again) makes it answer [`Drained::Unported`] with nothing written, so the
//! queue waits as it did before this port.
//!
//! The drain is called from the places the original calls it: before a send
//! that starts or queues work (`dispatchCommandWithReceipt`), after
//! `queue.resume` and `queued-run.start` commit, and when a run ends
//! (`handleRunUpdate`, in `acp_turn`). The original also gates every command on
//! the latest run's checkpoint capture (`holdRunAwaitingCapture`); here a
//! completed run whose `checkpoint.capture` is still pending is not drained
//! until the capture settles. This server hosts no workspace runtime, so
//! `acp_turn` fails the capture as unavailable and drains the thread then.

use serde_json::{Map, Value, json};

use super::super::decide_run::run_state::{
    by_id, epoch_ms, is_active_run, latest_executed_run, latest_root_failure_item, status,
};
use super::super::decider::RuntimePolicy;
use super::super::effect::{EffectKind, EffectRequest, PendingEffect};
use super::super::errors::RuntimeMode;
use super::super::event::{DomainEvent, EventBase, EventKind};
use super::super::ids::{
    CommandId, EffectId, IdAllocator, NodeId, ProviderInstanceId, RunId, ThreadId, Timestamp,
};
use super::super::provider_switch::model_selections_equal;
use super::super::state::{StateFilter, ThreadState, field, record_id};
use super::super::store::Store;
use super::message_dispatch::{
    cancelled_before_start, context_boundary_ordinal, conversation_provider_thread, encode,
    follows_current_conversation, has_unread_steer, is_goal_command, model_switch_from,
    multiple_threads_per_session, next_run_ordinal, notification_source_kind,
    notification_turn_item, predates_boundary, root_provider_threads_for_provider,
    wake_work_started_at,
};
use crate::services::provider_instances::Availability;

#[path = "queue_drain_wakes.rs"]
mod wakes;

/// `startNextQueuedRun`'s options.
#[derive(Clone, Copy, Default, Debug)]
pub struct Options<'a> {
    pub failed_run_id: Option<&'a str>,
    pub ended_run_id: Option<&'a str>,
    /// `queued-run.start` names the run to start.
    pub queued_run_id: Option<&'a str>,
    /// Treat the latest executed run as the one that just ended.
    pub latest_run_ended: bool,
    /// A person asked, so a usage limit's reset time does not hold the queue.
    pub user_started: bool,
}

/// What a drain did or declined to do.
pub enum Drained {
    /// Nothing waits, or nothing may start yet.
    Nothing,
    /// Events (and the start effect) for the store to write.
    Write {
        events: Vec<DomainEvent>,
        effects: Vec<PendingEffect>,
    },
    /// A shape this port does not carry out; nothing was written.
    Unported,
    /// The latest run's checkpoint capture has not settled.
    AwaitsCapture,
}

impl Drained {
    /// Whether the queue is now as the original leaves it: a send need not
    /// wait for anything the drain could not start.
    pub fn settled(&self) -> bool {
        matches!(self, Self::Nothing | Self::Write { .. })
    }
}

fn is_true(record: &Value, key: &str) -> bool {
    record.get(key) == Some(&Value::Bool(true))
}

fn number(record: &Value, key: &str) -> Option<f64> {
    record.get(key).and_then(Value::as_f64)
}

/// `queuedRunsInDeliveryOrder` for a queue with no delegated completion.
pub(super) fn queued_in_delivery_order(state: &ThreadState) -> Vec<&Value> {
    let mut queued: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| status(run) == Some("queued"))
        .collect();
    let position = |run: &Value| {
        number(run, "queuePosition")
            .or_else(|| number(run, "ordinal"))
            .unwrap_or(0.0)
    };
    let ordinal = |run: &Value| number(run, "ordinal").unwrap_or(0.0);
    queued.sort_by(|left, right| {
        position(left)
            .total_cmp(&position(right))
            .then(ordinal(left).total_cmp(&ordinal(right)))
    });
    queued
}

/// `instanceDisabledForProject`.
pub(super) fn instance_disabled_for_project(
    settings: &Map<String, Value>,
    project_id: &str,
    instance_id: &str,
) -> bool {
    let project_override = settings
        .get("projectSettingsOverrides")
        .and_then(|overrides| overrides.get(project_id))
        .and_then(|project| project.get("providerInstances"))
        .and_then(|instances| instances.get(instance_id))
        .and_then(|instance| instance.get("enabled"))
        .and_then(Value::as_bool);
    if let Some(enabled) = project_override {
        return !enabled;
    }
    let Some(config) = settings
        .get("providerInstances")
        .and_then(|instances| instances.get(instance_id))
    else {
        return false;
    };
    let enabled = config.get("enabled").and_then(Value::as_bool);
    let config_enabled = config
        .get("config")
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    if enabled == Some(false) || config_enabled == Some(false) {
        return true;
    }
    !enabled.or(config_enabled).unwrap_or_else(|| {
        !matches!(
            field(config, "driver"),
            Some("cursor" | "fx" | "kiro" | "muse" | "pi" | "opencode" | "antigravity")
        )
    })
}

/// `usageLimitHoldsQueue`: the provider's latest run stopped on its usage
/// limit and nothing ran after it. With `now` (an automatic start), a reported
/// reset still in the future holds the queue even after another provider ran.
pub(crate) fn usage_limit_holds_queue(
    state: &ThreadState,
    instance_id: &str,
    now: Option<i64>,
) -> bool {
    let mut latest_session: Option<&Value> = None;
    for session in &state.provider_sessions {
        if field(session, "providerInstanceId") != Some(instance_id) {
            continue;
        }
        let updated = |record: &Value| field(record, "updatedAt").and_then(epoch_ms);
        if latest_session.is_none_or(|latest| updated(session) > updated(latest)) {
            latest_session = Some(session);
        }
    }
    let session_error = latest_session.and_then(|session| field(session, "lastError"));
    let runs: Vec<Value> = state
        .runs
        .iter()
        .filter(|run| field(run, "providerInstanceId") == Some(instance_id))
        .cloned()
        .collect();
    let Some(executed) = latest_executed_run(&runs) else {
        return false;
    };
    if status(executed) != Some("failed") {
        return false;
    }
    let failure =
        latest_root_failure_item(executed, &state.turn_items).and_then(|item| item.get("failure"));
    let current = failure.filter(|failure| {
        session_error.is_none() || session_error == failure.get("message").and_then(Value::as_str)
    });
    if current.and_then(|failure| field(failure, "class")) != Some("usage_limit") {
        return false;
    }
    if latest_executed_run(&state.runs).and_then(record_id) == record_id(executed) {
        return true;
    }
    let Some(now) = now else {
        return false;
    };
    failure
        .and_then(|failure| field(failure, "resetAt"))
        .and_then(epoch_ms)
        .is_some_and(|reset| reset > now)
}

/// `isHandoffSourceRun`.
fn is_handoff_source_run(run: &Value) -> bool {
    matches!(status(run), Some("completed" | "failed" | "interrupted"))
        || (status(run) == Some("cancelled") && run.get("startedAt") != Some(&Value::Null))
}

fn event(
    ids: &mut IdAllocator,
    thread: &ThreadId,
    now: &Timestamp,
    tag: &str,
    stamp: (Option<&str>, Option<&str>, Option<&str>),
    payload: Value,
) -> DomainEvent {
    let (run, node, instance) = stamp;
    let mut base = EventBase::server(ids.next_event_id(), thread.clone(), now.clone());
    base.run_id = run.map(RunId::new);
    base.node_id = node.map(NodeId::new);
    base.provider_instance_id = instance.map(ProviderInstanceId::new);
    DomainEvent::new(
        base,
        EventKind::parse(tag).expect("a catalogued event type"),
        payload,
    )
}

/// `startNextQueuedRunOnce`.
pub fn plan(
    state: &ThreadState,
    policy: &RuntimePolicy,
    now: &Timestamp,
    ids: &mut IdAllocator,
    options: &Options<'_>,
) -> Drained {
    let Some(thread) = state.thread.as_ref() else {
        return Drained::Nothing;
    };
    // `requeueUnreadSteers` places these first.
    if has_unread_steer(state) {
        return Drained::Unported;
    }
    let queued: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| status(run) == Some("queued"))
        .collect();
    // `canStartQueuedRun`, and the projection's own idle checks.
    if thread.get("archivedAt") != Some(&Value::Null)
        || thread.get("deletedAt") != Some(&Value::Null)
        || thread
            .get("handoff")
            .is_some_and(|handoff| field(handoff, "state") != Some("failed"))
        || state.runs.iter().any(is_active_run)
        || !queued.iter().any(|run| !is_true(run, "queueHeld"))
    {
        return Drained::Nothing;
    }
    // Task wakes are cancelled, rewritten and interleaved before anything
    // starts, as are delegated completions.
    let message_of =
        |run: &Value| field(run, "userMessageId").and_then(|id| by_id(&state.messages, id));
    if queued.iter().any(|run| {
        message_of(run).is_none_or(|message| {
            message.get("delegatedCompletion").is_some()
                || message.get("notification").is_some_and(|notice| {
                    let source = notice.get("source").unwrap_or(&Value::Null);
                    notification_source_kind(source) == Some("delegated_task")
                })
        })
    }) {
        return Drained::Unported;
    }
    let order = queued_in_delivery_order(state);
    let stored = match options.queued_run_id {
        Some(id) => order.iter().find(|run| record_id(run) == Some(id)),
        None => order.iter().find(|run| !is_true(run, "queueHeld")),
    };
    let Some(stored) = stored.copied() else {
        return Drained::Nothing;
    };
    // A pull request watch wake is cancelled or rewritten first, and the rest
    // of the drain goes on from what that leaves.
    if let Some(settled) = wakes::settle(state, policy, now, ids, options, stored) {
        return settled;
    }
    let Some(queued_message) = message_of(stored) else {
        return Drained::Unported;
    };
    let follows_current = follows_current_conversation(Some(queued_message));
    let selection = if follows_current {
        thread.get("modelSelection")
    } else {
        stored.get("modelSelection")
    }
    .cloned()
    .unwrap_or(Value::Null);
    let Some(instance_id) = field(&selection, "instanceId").map(str::to_owned) else {
        return Drained::Unported;
    };
    let now_ms = epoch_ms(now.as_str());
    if usage_limit_holds_queue(
        state,
        &instance_id,
        if options.user_started { None } else { now_ms },
    ) {
        return Drained::Nothing;
    }
    if field(thread, "runtimeMode")
        .and_then(RuntimeMode::parse)
        .is_some_and(|mode| mode.is_above(policy.max_runtime_mode))
    {
        return Drained::Nothing;
    }

    let thread_id = ThreadId::new(record_id(thread).unwrap_or_default());
    let failed_run = latest_executed_run(&state.runs);
    let ended_run_id = if options.latest_run_ended {
        failed_run.and_then(record_id)
    } else {
        options.ended_run_id
    };
    let failed_run_id = if options.latest_run_ended
        && failed_run.is_some_and(|run| status(run) == Some("failed"))
    {
        failed_run.and_then(record_id)
    } else {
        options.failed_run_id
    };
    let failure_class = match (failed_run, failed_run_id) {
        (Some(run), Some(id)) if record_id(run) == Some(id) => {
            latest_root_failure_item(run, &state.turn_items)
                .and_then(|item| item.get("failure"))
                .and_then(|failure| field(failure, "class"))
        }
        _ => None,
    };
    let worktree_missing = ended_run_id.is_some()
        && failed_run.is_some_and(|run| {
            record_id(run) == ended_run_id
                && run.get("startedAt") == Some(&Value::Null)
                && run
                    .get("workspacePreparation")
                    .and_then(|preparation| field(preparation, "type"))
                    == Some("worktree")
        })
        && thread.get("worktreePath") == Some(&Value::Null);
    let empty = Map::new();
    let instance_disabled = instance_disabled_for_project(
        policy.server_settings.as_ref().unwrap_or(&empty),
        field(thread, "projectId").unwrap_or_default(),
        &instance_id,
    );
    let provider_failed = failure_class.is_some_and(|class| class != "validation_error")
        && failed_run
            .is_some_and(|run| field(run, "providerInstanceId") == Some(instance_id.as_str()));
    if worktree_missing || instance_disabled || provider_failed {
        // A buffered provider wake stays unheld there, which is not carried out.
        if queued.iter().any(|run| {
            message_of(run)
                .is_some_and(super::super::decide_run::run_state::is_buffered_notification)
        }) {
            return Drained::Unported;
        }
        let events = queued
            .iter()
            .map(|run| {
                let mut payload = (*run).clone();
                payload["queueHeld"] = json!(true);
                event(
                    ids,
                    &thread_id,
                    now,
                    "run.updated",
                    (record_id(run), None, field(run, "providerInstanceId")),
                    payload,
                )
            })
            .collect();
        return Drained::Write {
            events,
            effects: Vec::new(),
        };
    }

    let run_ordinal = number(stored, "ordinal").unwrap_or(0.0);
    let newer_run_ids: Vec<&str> = state
        .runs
        .iter()
        .filter(|run| {
            status(run) != Some("queued") && number(run, "ordinal").unwrap_or(0.0) > run_ordinal
        })
        .filter_map(record_id)
        .collect();
    let started_ahead = state.turn_items.iter().any(|item| {
        matches!(field(item, "type"), Some("user_message" | "notification"))
            && field(item, "runId").is_some_and(|run| newer_run_ids.contains(&run))
    });
    let ordinal = if started_ahead {
        next_run_ordinal(state)
    } else {
        run_ordinal as u64
    };
    let run_id = record_id(stored).unwrap_or_default();
    let command_id = CommandId::new(format!("command:system:start-queued:{run_id}"));
    let (Some(root_node_id), Some(attempt_id), Some(stored_thread_id)) = (
        field(stored, "rootNodeId"),
        field(stored, "activeAttemptId"),
        field(stored, "providerThreadId"),
    ) else {
        return Drained::Unported;
    };
    let (Some(root_node), Some(attempt), Some(stored_provider_thread)) = (
        by_id(&state.nodes, root_node_id),
        by_id(&state.attempts, attempt_id),
        by_id(&state.provider_threads, stored_thread_id),
    ) else {
        return Drained::Unported;
    };
    // A node without a scope was queued while its workspace was prepared;
    // the scope is prepared again at the start.
    let Some(stored_scope) =
        field(root_node, "checkpointScopeId").and_then(|id| by_id(&state.checkpoint_scopes, id))
    else {
        return Drained::Unported;
    };

    let text = field(queued_message, "text").unwrap_or_default();
    if is_goal_command(text, queued_message.get("attachments"))
        || is_true(stored, "freshContext")
        || stored.get("restartContinuationOfRunId").is_some()
        || field(thread, "historyOrigin") == Some("v1_import")
    {
        return Drained::Unported;
    }
    let driver = match policy.provider_instances.get(&instance_id) {
        Some(instance) if matches!(instance.availability, Availability::Live { .. }) => {
            instance.driver.clone()
        }
        _ => return Drained::Unported,
    };

    let active_provider_thread = conversation_provider_thread(state, thread);
    let boundary = context_boundary_ordinal(state);
    let follows_latest_context = follows_current
        || field(stored_provider_thread, "providerInstanceId") != Some(instance_id.as_str())
        || predates_boundary(stored_provider_thread, boundary);
    let target_provider_thread = if follows_latest_context {
        match active_provider_thread {
            Some(active)
                if field(active, "providerInstanceId") == Some(instance_id.as_str())
                    && !predates_boundary(active, boundary) =>
            {
                Some(active)
            }
            _ => root_provider_threads_for_provider(state, thread, &instance_id)
                .first()
                .copied(),
        }
    } else {
        Some(stored_provider_thread)
    };
    // A conversation on another instance starts a provider thread and may hand
    // the history over.
    let Some(target) = target_provider_thread else {
        return Drained::Unported;
    };
    let selection_changed = !thread
        .get("modelSelection")
        .is_some_and(|current| model_selections_equal(current, &selection));
    let switch_from_active = follows_current
        && active_provider_thread.is_some_and(|active| {
            field(active, "providerInstanceId") != Some(instance_id.as_str())
        });
    let latest_handoff_run = state
        .runs
        .iter()
        .rev()
        .find(|run| is_handoff_source_run(run));
    if selection_changed
        || switch_from_active
        || latest_handoff_run
            .is_some_and(|run| field(run, "providerInstanceId") != Some(instance_id.as_str()))
    {
        return Drained::Unported;
    }

    // The scope is reused only where it names the directory the run executes in.
    let cwd = match field(thread, "worktreePath") {
        Some(worktree) => worktree.to_owned(),
        None => match &policy.project_workspace_root {
            Some(root) => root.clone(),
            None => return Drained::Unported,
        },
    };
    if field(stored_scope, "cwd") != Some(cwd.as_str())
        || record_id(stored_provider_thread) != record_id(target)
        || field(attempt, "providerInstanceId") != Some(instance_id.as_str())
    {
        return Drained::Unported;
    }

    let provider_session_id = match field(target, "providerSessionId") {
        Some(session) => session.to_owned(),
        None => match multiple_threads_per_session(&driver) {
            Some(true) => format!(
                "provider-session:provider-instance:{}:shared",
                encode(&instance_id)
            ),
            Some(false) => format!(
                "provider-session:provider-instance:{}:thread:{}:{}",
                encode(&instance_id),
                encode(thread_id.as_str()),
                ids.next_id()
            ),
            None => return Drained::Unported,
        },
    };
    let now_text = now.as_str();
    let mut provider_thread = target.clone();
    provider_thread["providerSessionId"] = json!(provider_session_id);
    provider_thread["status"] = json!(if field(target, "status") == Some("error") {
        "error"
    } else {
        "not_loaded"
    });
    if target.get("firstRunOrdinal").is_none_or(Value::is_null) {
        provider_thread["firstRunOrdinal"] = json!(ordinal);
    }
    provider_thread["lastRunOrdinal"] = json!(ordinal);
    provider_thread["updatedAt"] = json!(now_text);
    let target_id = record_id(target).unwrap_or_default().to_owned();

    // `wakeWorkStartedAt` stamps the work an agent's own message continues.
    let queue_delivery_is_automatic = !(ended_run_id.is_none()
        || is_true(stored, "queueHeld")
        || ended_run_id.is_some_and(|ended| {
            state.turn_items.iter().any(|item| {
                field(item, "type") == Some("run_interrupt_request")
                    && status(item) == Some("completed")
                    && field(item, "runId") == Some(ended)
            })
        }));
    if field(queued_message, "createdBy") == Some("agent")
        && field(queued_message, "creationSource") == Some("mcp")
        && queued_message.get("senderThreadId").is_some()
        && queue_delivery_is_automatic
    {
        return Drained::Unported;
    }

    let mut starting = stored.clone();
    starting["modelSelection"] = selection.clone();
    starting["providerInstanceId"] = json!(instance_id);
    starting["providerThreadId"] = json!(target_id);
    starting["ordinal"] = json!(ordinal);
    starting["status"] = json!("starting");
    starting["queuePosition"] = Value::Null;
    starting["startedAt"] = Value::Null;
    starting["contextHandoffId"] = Value::Null;
    if queued_message.get("notification").is_some()
        && let Some(started) = wake_work_started_at(state)
    {
        starting["workStartedAt"] = started;
    }

    let message_id = field(queued_message, "id").unwrap_or_default();
    let mut item = match state.turn_items.iter().find(|candidate| {
        field(candidate, "type") == Some("user_message")
            && field(candidate, "runId") == Some(run_id)
            && field(candidate, "messageId") == field(stored, "userMessageId")
    }) {
        Some(existing) => existing.clone(),
        None => {
            let mut item = json!({
                "id": format!("turn-item:message:{}", encode(message_id)),
                "threadId": thread_id, "runId": run_id, "nodeId": root_node_id,
                "providerThreadId": target_id, "providerTurnId": null, "nativeItemRef": null,
                "parentItemId": null, "ordinal": ordinal * 100, "status": "completed",
                "title": null, "type": "user_message", "messageId": message_id,
                "text": text, "attachments": queued_message.get("attachments").cloned().unwrap_or(json!([])),
                "createdBy": queued_message.get("createdBy").cloned().unwrap_or(Value::Null),
                "creationSource": queued_message.get("creationSource").cloned().unwrap_or(Value::Null),
            });
            for key in [
                "context",
                "scheduledTaskId",
                "senderThreadId",
                "linkedSender",
                "idleCompaction",
            ] {
                if let Some(value) = queued_message.get(key).filter(|value| !value.is_null()) {
                    item[key] = value.clone();
                }
            }
            item
        }
    };
    item["providerThreadId"] = json!(target_id);
    item["inputIntent"] = json!("queued_turn");
    item["status"] = json!("completed");
    item["startedAt"] = json!(now_text);
    item["completedAt"] = json!(now_text);
    item["updatedAt"] = json!(now_text);
    if let Some(from) = model_switch_from(state, &selection) {
        item["modelSwitch"] = json!({"from": from, "to": selection});
    }
    if let (Some(notice), Value::Object(fields)) = (queued_message.get("notification"), &item) {
        item = Value::Object(notification_turn_item(fields.clone(), notice));
    }

    let stamp = |run: bool| {
        (
            run.then_some(run_id),
            run.then_some(root_node_id),
            Some(instance_id.as_str()),
        )
    };
    let events = vec![
        event(
            ids,
            &thread_id,
            now,
            "provider-thread.updated",
            stamp(false),
            provider_thread,
        ),
        event(ids, &thread_id, now, "turn-item.updated", stamp(true), item),
        event(ids, &thread_id, now, "run.updated", stamp(true), starting),
    ];
    let effect_event = format!(
        "event:thread:{}:command:{}:{}",
        encode(thread_id.as_str()),
        encode(command_id.as_str()),
        ids.next_id()
    );
    let effects = vec![PendingEffect {
        id: EffectId::new(format!(
            "effect:{command_id}:provider-turn.start:{run_id}:{effect_event}"
        )),
        command_id,
        thread_id: thread_id.clone(),
        request: EffectRequest::new(
            EffectKind::parse("provider-turn.start").expect("catalogued effect"),
            json!({"runId": run_id})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        ),
        available_at: None,
    }];
    Drained::Write { events, effects }
}

/// `latestStartedRun`.
fn latest_started_run(state: &ThreadState) -> Option<&Value> {
    state
        .runs
        .iter()
        .filter(|run| status(run) != Some("queued") && !cancelled_before_start(run))
        .fold(None, |latest: Option<&Value>, run| match latest {
            Some(latest) if number(run, "ordinal") <= number(latest, "ordinal") => Some(latest),
            _ => Some(run),
        })
}

/// `awaitsCheckpointCapture` of the latest started run, which the original's
/// command reads count as still `waiting`.
async fn awaits_capture(store: &dyn Store, state: &ThreadState) -> bool {
    let Some(run) = latest_started_run(state) else {
        return false;
    };
    if status(run) != Some("completed") || run.get("checkpointId") != Some(&Value::Null) {
        return false;
    }
    let capture = format!(
        "effect:checkpoint.capture:{}",
        record_id(run).unwrap_or_default()
    );
    store.effect_unsettled(&capture).await.unwrap_or(false)
}

/// `startNextQueuedRun` under the thread's lock, which the caller holds: reads
/// the thread, plans, and writes what the plan says.
pub async fn start_next_queued_run(
    store: &dyn Store,
    policy: &RuntimePolicy,
    thread: &ThreadId,
    options: &Options<'_>,
) -> Result<Drained, super::super::errors::StoreError> {
    let state = store.load_state(thread, &StateFilter::default()).await?;
    if awaits_capture(store, &state).await {
        return Ok(Drained::AwaitsCapture);
    }
    let mut ids = IdAllocator::random();
    let drained = plan(&state, policy, &Timestamp::now(), &mut ids, options);
    if let Drained::Write { events, effects } = &drained {
        store.write_system(thread, events.clone(), effects).await?;
    }
    Ok(drained)
}

/// Whether `dispatchCommandWithReceipt` drains the queue before this command.
pub fn drains_before(command: &super::super::command::ServerCommand) -> bool {
    command.type_tag() == "message.dispatch"
        && command.field("restartContinuationOfRunId").is_none()
        && command.field("steerFollowUpOfRunId").is_none()
        && matches!(
            command
                .field("dispatchMode")
                .and_then(|mode| field(mode, "type")),
            Some("start_immediately" | "queue_after_active" | "defer_start")
        )
}

/// Whether the command starts the queue once it commits.
pub fn drains_after(command: &super::super::command::ServerCommand) -> bool {
    matches!(command.type_tag(), "queue.resume" | "queued-run.start")
}

/// The options a command's own drain runs with.
pub fn options_for(command: &super::super::command::ServerCommand) -> Options<'_> {
    if drains_after(command) {
        Options {
            user_started: true,
            queued_run_id: if command.type_tag() == "queued-run.start" {
                command.field("runId").and_then(Value::as_str)
            } else {
                None
            },
            ..Options::default()
        }
    } else {
        Options {
            latest_run_ended: true,
            ..Options::default()
        }
    }
}

/// What a drain outside a command reads: the instances, settings and project
/// root the command path hands its decider.
fn policy_for(
    state_dir: &std::path::Path,
    store: &super::super::sqlite_store::SqliteEngineStore,
    thread: &ThreadId,
) -> RuntimePolicy {
    use rusqlite::OptionalExtension as _;
    let project_workspace_root = store
        .read(|connection| {
            Ok(connection
                .query_row(
                    "SELECT project.workspace_root
                     FROM orchestration_v2_projection_threads AS thread
                     JOIN projection_projects AS project
                       ON project.project_id = thread.project_id
                     WHERE thread.thread_id = ?1 AND project.deleted_at IS NULL",
                    [thread.as_str()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })
        .ok()
        .flatten();
    RuntimePolicy {
        provider_instances: crate::services::provider_instances::load(state_dir),
        project_workspace_root,
        server_settings: crate::services::settings::store::load(state_dir)
            .ok()
            .map(|loaded| loaded.settings),
        ..RuntimePolicy::default()
    }
}

/// `after_run_ended` for the store of `state_dir`, then wakes the effect
/// worker for the start it queued.
pub async fn after_run_ended_in(
    state_dir: &std::path::Path,
    thread: &ThreadId,
    run_id: &str,
    after_capture_failure: bool,
) {
    let Ok(store) = super::super::sqlite_store::shared(state_dir) else {
        return;
    };
    let policy = policy_for(state_dir, &store, thread);
    if after_run_ended(&*store, &policy, thread, run_id, after_capture_failure).await {
        super::super::effect_worker::wake(state_dir);
    }
}

/// `handleRunUpdate`'s drain for a run that ended, or whose capture gave up.
/// Takes the thread's lock. A capture failure writes no run update, so the
/// drain there only runs if the run is still the latest one started.
pub async fn after_run_ended(
    store: &dyn Store,
    policy: &RuntimePolicy,
    thread: &ThreadId,
    run_id: &str,
    after_capture_failure: bool,
) -> bool {
    let lock = super::super::thread_lock(thread.as_str());
    let _guard = lock.lock().await;
    let Ok(state) = store.load_state(thread, &StateFilter::default()).await else {
        return false;
    };
    let Some(run) = by_id(&state.runs, run_id) else {
        return false;
    };
    if after_capture_failure && latest_started_run(&state).and_then(record_id) != Some(run_id) {
        return false;
    }
    let failed = status(run) == Some("failed");
    let options = Options {
        ended_run_id: Some(run_id),
        failed_run_id: failed.then_some(run_id),
        ..Options::default()
    };
    match start_next_queued_run(store, policy, thread, &options).await {
        Ok(Drained::Write { .. }) => true,
        Ok(_) => false,
        Err(error) => {
            eprintln!("The next queued run did not start for {thread}: {error:?}");
            false
        }
    }
}
