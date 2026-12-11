//! `message.dispatch`: a message someone sends to a thread.
//!
//! Ported from `Orchestrator.ts`: the queue drain `dispatch` runs before a send
//! (`startNextQueuedRun`, in [`super::queue_drain`]; `requeueUnreadSteers` is
//! not ported), the `message.dispatch` case of
//! `dispatchOnce` (`refuseNativeSubagentMessage`, `refuseMovedThread`,
//! `emitGuestMessageSent`, `withoutGuestAttribution`), `dispatchMessage` through
//! its queue and start paths, and `refuseAboveRuntimeModeCeiling`. The intake
//! before the orchestrator (`withCreationProvenance`, `withGuestAttachments`,
//! `claimPendingAttachments`, `assertDispatchTargetEnabled`) is [`intake`].
//!
//! What needs a live provider runtime or a seam this server lacks is refused as
//! not yet available: steering or restarting a live turn, continuations,
//! notifications, delegated completions, goal commands beside a live run,
//! plan references,
//! output schemas, subagent follow-ups, provider switches, fork and merge-back
//! transfers, sessions a fresh context would detach, deferred starts, legacy
//! imports, and a send behind a queue whose drain this server cannot run.

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

use super::super::command::ServerCommand;
use super::super::decide_run::run_state::{
    At, by_id, epoch_ms, is_active_run, latest_executed_run, next_turn_item_ordinal, push, status,
    stop_reached,
};
use super::super::decider::DecideInput;
use super::super::effect::{EffectKind, EffectRequest, PendingEffect};
use super::super::errors::{CeilingRefusal, MovedState, Rejection, RuntimeMode};
use super::super::ids::{EffectId, ProviderInstanceId};
use super::super::plan::{Decided, Plan};
use super::super::provider_registry::LookupError;
use super::super::provider_switch::{decode_selection, model_selections_equal};
use super::super::state::{ThreadState, field, record_id};
use crate::services::orchestration::decode::js_trim;
use crate::services::provider_instances::{Availability, ProviderInstances};

/// `PROVIDER_SEND_TURN_MAX_INPUT_CHARS`.
const MAX_INPUT_CHARS: usize = 120_000;
const CITATION_MARKER: &str = "[Assistant quote](t3-citation://v1/";

pub(super) fn decide(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let policy = input.policy;
    let body = command.body();
    let unported = || Rejection::unported(command.command_id(), command.type_tag());
    let has = |name: &str| command.field(name).is_some();

    // `refuseAboveDispatchModeLimit` under the lock is not ported.
    if policy.dispatch_mode_limit.is_some() {
        return Err(unported());
    }
    let mode = body.get("dispatchMode").ok_or_else(|| rejected(&input))?;
    let mut mode = Mode::parse(mode).ok_or_else(|| rejected(&input))?;
    // `dispatch` drains the queue first (`queue_drain`); what it could not
    // start is still waiting here.
    if !has("restartContinuationOfRunId")
        && !has("steerFollowUpOfRunId")
        && matches!(mode, Mode::Start | Mode::Queue | Mode::Defer)
        && !policy.queue_drain_settled
        && queue_drain_pending(state)
    {
        return Err(unported());
    }

    // `refuseNativeSubagentMessage` and `refuseMovedThread`.
    let Some(stored_thread) = state.thread.as_ref() else {
        return Err(Rejection::Projection {
            thread_id: command.thread_id().clone(),
        }
        .caused(format!(
            "No orchestration projection exists for thread {}.",
            command.thread_id()
        )));
    };
    let lineage = stored_thread.get("lineage").unwrap_or(&Value::Null);
    let relationship = field(lineage, "relationshipToParent");
    if relationship == Some("subagent")
        && field(stored_thread, "creationSource") == Some("provider")
    {
        return Err(Rejection::SubagentThreadReadOnly {
            command_id: command.command_id().clone(),
            thread_id: command.thread_id().clone(),
        });
    }
    if let Some(handoff) = stored_thread.get("handoff") {
        let state = match field(handoff, "state") {
            Some("departing") => Some(MovedState::Departing),
            Some("departed") => Some(MovedState::Departed),
            _ => None,
        };
        if let Some(state) = state {
            return Err(Rejection::ThreadMoved {
                command_id: command.command_id().clone(),
                thread_id: command.thread_id().clone(),
                label: field(handoff, "label").unwrap_or_default().to_owned(),
                state,
            });
        }
    }

    let mut plan = Plan::accepted();
    // `emitGuestMessageSent`: the share update commits before the message,
    // and the message carries the guest's words and attribution.
    let guest_send = match command.field("guestMessageId") {
        None => None,
        Some(guest_message_id) => {
            let thread = stored_thread.as_object().ok_or_else(|| rejected(&input))?;
            let sent = super::super::guest::decide_guest_message_send(
                thread,
                guest_message_id,
                &input.now,
            )
            .map_err(|cause| rejected(&input).caused(cause))?;
            push(
                &mut plan,
                &mut input,
                "thread.guest-share-updated",
                At {
                    instance: field(stored_thread, "providerInstanceId"),
                    ..At::default()
                },
                Value::Object(sent.thread.clone()),
            );
            Some(sent)
        }
    };
    let guest_thread;
    let stored_thread = match &guest_send {
        Some(sent) => {
            guest_thread = Value::Object(sent.thread.clone());
            &guest_thread
        }
        None => stored_thread,
    };

    let text = match &guest_send {
        Some(sent) => sent.text.as_str(),
        None => command
            .field("text")
            .and_then(Value::as_str)
            .ok_or_else(|| rejected(&input))?,
    };
    ensure_within_input_limit(&input, text)?;

    // Each of these reads or drives work this server does not run yet.
    let notification = command.field("notification");
    let stale_question_wake = notification.is_some_and(|notice| {
        notice
            .get("source")
            .and_then(|source| field(source, "kind"))
            == Some("delegated_task")
            && field(notice, "outcome") == Some("updated")
    });
    if [
        "steerFollowUpOfRunId",
        "steerFollowUpAfterRunOrdinal",
        "manualContinuationOfRunId",
        "usageLimitContinuationOfRunId",
        "restartContinuationOfRunId",
        "idleCompaction",
        "sourcePlanRef",
        "outputSchema",
    ]
    .iter()
    .any(|name| has(name))
        || stale_question_wake
        || matches!(mode, Mode::Defer)
        || relationship == Some("subagent")
        || field(stored_thread, "historyOrigin") == Some("v1_import")
    {
        return Err(unported());
    }

    let attachments = command
        .field("attachments")
        .cloned()
        .ok_or_else(|| rejected(&input))?;
    let context = match &guest_send {
        Some(sent) => Some(json!({"version": 1, "records": [], "guest": sent.guest})),
        None => command.field("context").map(|context| {
            let mut context = context.clone();
            if let Some(object) = context.as_object_mut() {
                object.remove("guest");
            }
            context
        }),
    };
    let created_by = command
        .field("createdBy")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let creation_source = command
        .field("creationSource")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let scheduled_task_id = command.field("scheduledTaskId");
    let sender_thread_id = command.field("senderThreadId").and_then(Value::as_str);
    let requested_selection = match command.field("modelSelection") {
        Some(selection) => Some(decode_selection(selection).ok_or_else(|| rejected(&input))?),
        None => None,
    };
    let fresh_context = command.field("freshContext") == Some(&Value::Bool(true));
    let maintenance = is_native_maintenance(text, Some(&attachments));
    let now = input.now.as_str().to_owned();
    let mut thread = stored_thread.clone();
    let thread_instance = field(stored_thread, "providerInstanceId").map(str::to_owned);
    fn at_thread(instance: &Option<String>) -> At<'_> {
        At {
            instance: instance.as_deref(),
            ..At::default()
        }
    }

    if thread.get("lastVisitedAt").is_none_or(Value::is_null) && !maintenance {
        thread["lastVisitedAt"] = json!(one_millisecond_before(&now).ok_or_else(unported)?);
        push(
            &mut plan,
            &mut input,
            "thread.metadata-updated",
            at_thread(&thread_instance),
            thread.clone(),
        );
    }

    let continued_task_id = if sender_thread_id == Some(command.thread_id().as_str()) {
        state
            .runs
            .iter()
            .find(|run| is_active_run(run))
            .and_then(|run| run.get("delegatedTaskId"))
            .cloned()
    } else {
        None
    };

    if thread
        .get("settledOverride")
        .is_some_and(|value| !value.is_null())
    {
        let unsettled_at = if field(&thread, "settledOverride") == Some("active") {
            thread.get("unsettledAt").cloned().unwrap_or(Value::Null)
        } else {
            json!(now)
        };
        thread["settledOverride"] = Value::Null;
        thread["settledAt"] = Value::Null;
        thread["unsettledAt"] = unsettled_at;
        thread["updatedAt"] = json!(now);
        push(
            &mut plan,
            &mut input,
            "thread.unsettled",
            at_thread(&thread_instance),
            thread.clone(),
        );
    }
    let automatic_wake = notification.is_some()
        || command.field("delegatedCompletion").is_some()
        || scheduled_task_id.is_some();
    if thread
        .get("snoozedUntil")
        .is_some_and(|value| !value.is_null())
        && !automatic_wake
    {
        thread["snoozedUntil"] = Value::Null;
        thread["snoozedAt"] = Value::Null;
        thread["updatedAt"] = json!(now);
        push(
            &mut plan,
            &mut input,
            "thread.unsnoozed",
            at_thread(&thread_instance),
            thread.clone(),
        );
    }

    let title_seed = command.field("titleSeed").and_then(Value::as_str);
    let seeds_untitled_thread = title_seed.is_some()
        && state.messages.is_empty()
        && !has_title_set_before_first_message(&thread, title_seed);
    if !maintenance
        && (seeds_untitled_thread
            || (created_by == "user"
                && thread.get("titleRenamed") != Some(&Value::Bool(true))
                && only_maintenance_history(state)))
    {
        if let Some(seed) = title_seed {
            thread["title"] = json!(seed);
        }
        thread["titleRegeneration"] = json!({"requestId": command.command_id(), "startedAt": now});
        thread["updatedAt"] = json!(now);
        push(
            &mut plan,
            &mut input,
            "thread.metadata-updated",
            at_thread(&thread_instance),
            thread.clone(),
        );
        plan.effects.push(PendingEffect::deterministic(
            command.command_id().clone(),
            command.thread_id().clone(),
            EffectRequest::new(
                EffectKind::parse("thread-title.generate").expect("catalogued effect"),
                json!({"kind": {"type": "initial", "messageId": command.field("messageId")}})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            ),
        ));
    }

    let mut model_selection = requested_selection
        .clone()
        .or_else(|| thread.get("modelSelection").cloned())
        .ok_or_else(|| rejected(&input))?;
    // Native goal commands must not steer an existing turn. Running one beside
    // a live run stops or queues it, which this server does not carry out.
    let goal = parse_goal_command(text, Some(&attachments));
    let goal_native = match goal {
        None => false,
        Some(_) => match goal_driver(
            &input,
            &policy.provider_instances,
            field(&model_selection, "instanceId").unwrap_or_default(),
        )? {
            GoalDriver::Native => true,
            GoalDriver::None => false,
            GoalDriver::Unported => return Err(unported()),
        },
    };
    if goal_native && state.runs.iter().any(is_active_run) {
        return Err(unported());
    }
    mode = if goal_native {
        resolve_delivery_intent(
            state,
            mode,
            command.field("deliveryIntent").and_then(Value::as_str),
        )
    } else {
        resolve_message_dispatch(
            state,
            mode,
            command.field("deliveryIntent"),
            text,
            &attachments,
        )
    };
    if let Mode::Steer(target) | Mode::Restart(target) = &mode {
        let restart = matches!(mode, Mode::Restart(_));
        if let Some(target) = by_id(&state.runs, target)
            && (status(target) == Some("completed") || (restart && !is_active_run(target)))
        {
            mode = Mode::Start;
        }
    }
    let auto_intent = command.field("deliveryIntent").and_then(Value::as_str) == Some("auto");
    if let Mode::Steer(target) | Mode::Restart(target) = &mode
        && auto_intent
        && stop_reached(state, target)
    {
        mode = Mode::Queue;
    }
    if auto_intent && created_by == "agent" && matches!(mode, Mode::Steer(_) | Mode::Restart(_)) {
        let earlier = state.runs.iter().any(|run| {
            status(run) == Some("queued")
                && run.get("queueHeld") != Some(&Value::Bool(true))
                && run.get("explicitQueue") != Some(&Value::Bool(true))
                && field(run, "userMessageId")
                    .and_then(|id| by_id(&state.messages, id))
                    .is_some_and(|message| {
                        field(message, "createdBy") == Some("agent")
                            && field(message, "senderThreadId") == sender_thread_id
                    })
        });
        if earlier {
            mode = Mode::Queue;
        }
    }
    if let Mode::Restart(target) = &mode
        && stop_reached(state, target)
    {
        mode = Mode::Start;
    }
    if fresh_context && matches!(mode, Mode::Steer(_) | Mode::Restart(_)) {
        mode = Mode::Queue;
    }
    if notification.is_some() {
        if created_by != "agent"
            || !matches!(creation_source, "server" | "provider")
            || !matches!(mode, Mode::Queue)
        {
            return Err(rejected(&input)
                .caused("Notifications must be server- or provider-created queued messages."));
        }
        // A task wake can steer the turn that spawned it, and so can a command or
        // pull request notice on a running goal; this server does not steer.
        let kind = notification
            .and_then(|notice| notice.get("source"))
            .and_then(notification_source_kind);
        let goal_notice = creation_source == "server"
            && (kind == Some("command")
                || (kind == Some("monitor")
                    && notification
                        .and_then(|notice| notice.pointer("/source/pullRequest"))
                        .is_some()));
        if kind == Some("delegated_task")
            || (goal_notice && state.runs.iter().any(|run| status(run) == Some("running")))
        {
            return Err(unported());
        }
    }
    if command.field("delegatedCompletion").is_some() {
        if created_by != "agent" || creation_source != "server" || !matches!(mode, Mode::Queue) {
            return Err(rejected(&input)
                .caused("Delegated completion delivery must be a server-created queued message."));
        }
        return Err(unported());
    }
    // Steering and restarting reach the live turn.
    if matches!(mode, Mode::Steer(_) | Mode::Restart(_)) {
        return Err(unported());
    }
    // `wakeWorkStartedAt` reads a previous run's work clock.
    if created_by == "agent"
        && creation_source == "mcp"
        && sender_thread_id.is_some_and(|sender| {
            state.subagents.iter().any(|subagent| {
                field(subagent, "origin") == Some("app_owned")
                    && field(subagent, "childThreadId") == Some(sender)
            })
        })
    {
        return Err(unported());
    }

    let active_provider_thread = if fresh_context {
        field(&thread, "activeProviderThreadId").and_then(|id| by_id(&state.provider_threads, id))
    } else {
        conversation_provider_thread(state, &thread)
    };
    let active_run = state.runs.iter().find(|run| is_active_run(run));
    let latest_run = latest_executed_run(&state.runs);
    let worktree_missing_run = latest_run.filter(|latest| {
        active_run.is_none()
            && matches!(status(latest), Some("failed" | "interrupted"))
            && latest.get("startedAt") == Some(&Value::Null)
            && latest
                .get("workspacePreparation")
                .and_then(|preparation| field(preparation, "type"))
                == Some("worktree")
            && thread.get("worktreePath") == Some(&Value::Null)
    });
    let queue_behind_run = active_run.or(worktree_missing_run);
    let pending_merge_backs: Vec<&Value> = state
        .context_transfers
        .iter()
        .filter(|transfer| {
            field(transfer, "type") == Some("merge_back")
                && field(transfer, "targetThreadId") == record_id(&thread)
                && status(transfer) == Some("pending")
        })
        .collect();
    let should_queue = queue_behind_run.is_some();
    // Monitor notices and buffered provider wakes never pick a model.
    let incoming = json!({
        "createdBy": created_by, "creationSource": creation_source,
        "notification": command.field("notification"),
    });
    let incoming = match incoming {
        Value::Object(mut incoming) => {
            if notification.is_none() {
                incoming.remove("notification");
            }
            Value::Object(incoming)
        }
        other => other,
    };
    let picks_no_model = follows_current_conversation(Some(&incoming))
        || super::super::decide_run::run_state::is_buffered_notification(&incoming);
    let follows_thread_selection = requested_selection.is_none()
        && (scheduled_task_id.is_some() || (should_queue && !picks_no_model));
    if should_queue && requested_selection.is_none() && !picks_no_model {
        model_selection = queue_tail_model_selection(state, &thread);
    }
    let instance_id = field(&model_selection, "instanceId")
        .unwrap_or_default()
        .to_owned();
    ensure_goal_command_supported(&input, goal, &instance_id)?;
    let worktree_setup_unresolved = worktree_setup_pending(state, &thread);
    let sent_by_user_from_client = created_by == "user"
        && matches!(creation_source, "web" | "mobile")
        && scheduled_task_id.is_none();
    let held_runs_to_release: Vec<&Value> = if sent_by_user_from_client
        && !worktree_setup_unresolved
    {
        state
            .runs
            .iter()
            .filter(|run| {
                status(run) == Some("queued") && run.get("queueHeld") == Some(&Value::Bool(true))
            })
            .collect()
    } else {
        Vec::new()
    };
    for held in &held_runs_to_release {
        let mut payload = (*held).clone();
        payload["queueHeld"] = json!(false);
        let at = At {
            run: record_id(held),
            instance: field(held, "providerInstanceId"),
            ..At::default()
        };
        push(&mut plan, &mut input, "run.updated", at, payload);
    }

    let message_for = |run_id: &str, node_id: &str, text: &str| {
        let mut message = Map::new();
        message.insert("createdBy".into(), json!(created_by));
        message.insert("creationSource".into(), json!(creation_source));
        copy_optional(
            &mut message,
            command.body(),
            &["scheduledTaskId", "senderThreadId"],
        );
        copy_optional(&mut message, command.body(), &["linkedSender"]);
        if let Some(notice) = notification {
            message.insert("notification".into(), encode_notification(notice));
        }
        if follows_thread_selection {
            message.insert("followsThreadSelection".into(), json!(true));
        }
        message.insert("id".into(), json!(command.field("messageId")));
        message.insert("threadId".into(), json!(command.thread_id()));
        message.insert("runId".into(), json!(run_id));
        message.insert("nodeId".into(), json!(node_id));
        message.insert("role".into(), json!("user"));
        message.insert("text".into(), json!(text));
        if let Some(context) = &context {
            message.insert("context".into(), context.clone());
        }
        message.insert("attachments".into(), attachments.clone());
        message.insert("streaming".into(), json!(false));
        message.insert("createdAt".into(), json!(now));
        message.insert("updatedAt".into(), json!(now));
        Value::Object(message)
    };
    let ids = RunIds::new(command.thread_id().as_str(), next_run_ordinal(state));
    // `wakeWorkStartedAt`: a wake continues the work of the run that last started.
    let work_started_at = notification.and_then(|_| wake_work_started_at(state));
    let run_record = |provider_thread_id: &str, status: &str, queue: Option<(u64, bool)>| {
        let mut run = Map::new();
        run.insert("id".into(), json!(ids.run));
        run.insert("threadId".into(), json!(command.thread_id()));
        run.insert("ordinal".into(), json!(ids.ordinal));
        run.insert("providerInstanceId".into(), json!(instance_id));
        run.insert("modelSelection".into(), model_selection.clone());
        run.insert("providerThreadId".into(), json!(provider_thread_id));
        run.insert("userMessageId".into(), json!(command.field("messageId")));
        run.insert("rootNodeId".into(), json!(ids.root));
        run.insert("activeAttemptId".into(), json!(ids.attempt));
        run.insert("status".into(), json!(status));
        if let Some((_, held)) = queue {
            if command.field("explicitQueue") == Some(&Value::Bool(true)) {
                run.insert("explicitQueue".into(), json!(true));
            }
            if held {
                run.insert("queueHeld".into(), json!(true));
            }
        }
        run.insert(
            "queuePosition".into(),
            queue.map_or(Value::Null, |(position, _)| json!(position)),
        );
        run.insert("requestedAt".into(), json!(now));
        run.insert("startedAt".into(), Value::Null);
        run.insert("completedAt".into(), Value::Null);
        run.insert("checkpointId".into(), Value::Null);
        run.insert("contextHandoffId".into(), Value::Null);
        if let Some(task) = &continued_task_id {
            run.insert("delegatedTaskId".into(), task.clone());
        }
        if let Some(started) = &work_started_at {
            run.insert("workStartedAt".into(), started.clone());
        }
        if fresh_context {
            run.insert("freshContext".into(), json!(true));
        }
        Value::Object(run)
    };
    let attempt_record = |provider_thread_id: &str| {
        json!({
            "id": ids.attempt, "runId": ids.run, "attemptOrdinal": 1, "rootNodeId": ids.root,
            "providerInstanceId": instance_id, "providerThreadId": provider_thread_id,
            "providerTurnId": null, "reason": "initial", "status": "pending",
            "startedAt": null, "completedAt": null,
        })
    };
    let node_record = |provider_thread_id: &str, scope: Option<&Value>| {
        json!({
            "id": ids.root, "threadId": command.thread_id(), "runId": ids.run,
            "parentNodeId": null, "rootNodeId": ids.root, "kind": "root_turn",
            "status": "pending", "countsForRun": true, "providerThreadId": provider_thread_id,
            "providerTurnId": null, "nativeItemRef": null, "runtimeRequestId": null,
            "checkpointScopeId": scope.and_then(record_id), "startedAt": null,
            "completedAt": null,
        })
    };
    let at_run = At {
        run: Some(&ids.run),
        node: Some(&ids.root),
        instance: Some(&instance_id),
        ..At::default()
    };
    let instances = &policy.provider_instances;

    if let Some(queue_behind) = queue_behind_run {
        if !pending_merge_backs.is_empty() {
            return Err(rejected(&input).caused(format!(
                "Thread {} has a pending merge-back transfer; queued merge-back consumption is \
                 not implemented yet.",
                command.thread_id()
            )));
        }
        let queue_provider_thread = active_provider_thread.or_else(|| {
            field(queue_behind, "providerThreadId")
                .and_then(|id| by_id(&state.provider_threads, id))
        });
        let Some(queue_provider_thread) = queue_provider_thread else {
            return Err(rejected(&input).caused(format!(
                "Active run {} has no provider thread for queued dispatch.",
                record_id(queue_behind).unwrap_or_default()
            )));
        };
        let target_provider_thread = if fresh_context {
            None
        } else if field(queue_provider_thread, "providerInstanceId") == Some(instance_id.as_str()) {
            Some(queue_provider_thread)
        } else {
            root_provider_threads_for_provider(state, &thread, &instance_id)
                .first()
                .copied()
        };
        let driver = adapter_driver(&input, instances, &instance_id, AdapterMiss::Dispatch)?;
        let selected_session = target_provider_thread
            .and_then(|thread| field(thread, "providerSessionId"))
            .and_then(|id| by_id(&state.provider_sessions, id));
        let queues = selected_session
            .and_then(|session| session.get("capabilities"))
            .and_then(|capabilities| capabilities.get("turns"))
            .and_then(|turns| turns.get("supportsQueuedMessages"))
            .is_none_or(|supported| supported == &Value::Bool(true));
        if !queues {
            return Err(rejected(&input).caused(format!(
                "{} cannot queue messages behind an active run.",
                provider_display_name(&instance_id)
            )));
        }
        let new_provider_thread = target_provider_thread.is_none().then(|| {
            json!({
                "id": provider_thread_id(&driver, &ids.run),
                "driver": driver, "providerInstanceId": instance_id, "providerSessionId": null,
                "appThreadId": command.thread_id(), "ownerNodeId": null, "nativeThreadRef": null,
                "nativeConversationHeadRef": null, "status": "not_loaded",
                "firstRunOrdinal": null, "lastRunOrdinal": null, "handoffIds": [],
                "forkedFrom": null, "createdAt": now, "updatedAt": now,
            })
        });
        let provider_thread_id = target_provider_thread
            .or(new_provider_thread.as_ref())
            .and_then(record_id)
            .unwrap_or_default()
            .to_owned();
        let scope = if status(queue_behind) == Some("preparing") || worktree_missing_run.is_some() {
            None
        } else {
            let cwd = resolve_cwd(&input, &thread)?;
            Some(root_scope(&input, &ids, &provider_thread_id, &cwd))
        };
        let queue_is_held = state.runs.iter().any(|run| {
            status(run) == Some("queued") && run.get("queueHeld") == Some(&Value::Bool(true))
        });
        let wake_skips_hold = !worktree_setup_unresolved
            && active_run.is_some_and(|active| {
                queue_is_held
                    && created_by == "agent"
                    && creation_source == "provider"
                    && !stop_reached(state, record_id(active).unwrap_or_default())
            });
        let held = worktree_missing_run.is_some()
            || (held_runs_to_release.is_empty() && queue_is_held && !wake_skips_hold);
        let position = state
            .runs
            .iter()
            .filter(|run| status(run) == Some("queued"))
            .filter_map(|run| {
                run.get("queuePosition")
                    .and_then(Value::as_u64)
                    .or_else(|| run.get("ordinal").and_then(Value::as_u64))
            })
            .max()
            .unwrap_or(0)
            + 1;

        if let Some(provider_thread) = new_provider_thread {
            let at = At {
                instance: Some(&instance_id),
                ..At::default()
            };
            push(
                &mut plan,
                &mut input,
                "provider-thread.updated",
                at,
                provider_thread,
            );
        }
        let run = run_record(&provider_thread_id, "queued", Some((position, held)));
        push(&mut plan, &mut input, "run.created", at_run, run);
        let attempt = attempt_record(&provider_thread_id);
        push(
            &mut plan,
            &mut input,
            "run-attempt.created",
            at_run,
            attempt,
        );
        let node = node_record(&provider_thread_id, scope.as_ref());
        push(&mut plan, &mut input, "node.updated", at_run, node);
        if let Some(scope) = scope {
            push(
                &mut plan,
                &mut input,
                "checkpoint-scope.created",
                at_run,
                scope,
            );
        }
        let message = message_for(&ids.run, &ids.root, text);
        push(&mut plan, &mut input, "message.updated", at_run, message);
        let message_id = command.field("messageId").and_then(Value::as_str);
        if let Some(existing) = state.turn_items.iter().find(|item| {
            field(item, "type") == Some("user_message") && field(item, "messageId") == message_id
        }) {
            let mut item = existing.clone();
            item["runId"] = json!(ids.run);
            item["nodeId"] = json!(ids.root);
            item["providerThreadId"] = json!(provider_thread_id);
            item["providerTurnId"] = Value::Null;
            item["inputIntent"] = json!("queued_turn");
            item["status"] = json!("pending");
            item["startedAt"] = Value::Null;
            item["completedAt"] = Value::Null;
            item["updatedAt"] = json!(now);
            push(&mut plan, &mut input, "turn-item.updated", at_run, item);
        }
        return refuse_above_ceiling(&input, &thread, plan);
    }

    let supersedes_fork_transfer = fresh_context && scheduled_task_id.is_none();
    let pending_fork_transfer = (!supersedes_fork_transfer)
        .then(|| {
            state.context_transfers.iter().find(|transfer| {
                field(transfer, "type") == Some("fork")
                    && field(transfer, "targetThreadId") == record_id(&thread)
                    && status(transfer) == Some("pending")
            })
        })
        .flatten();
    let mut merge_sources: Vec<&str> = pending_merge_backs
        .iter()
        .filter_map(|transfer| field(transfer, "sourceThreadId"))
        .collect();
    merge_sources.sort_unstable();
    merge_sources.dedup();
    if merge_sources.len() > 1 {
        return Err(rejected(&input).caused(format!(
            "Thread {} has pending merge-back transfers from multiple forks.",
            command.thread_id()
        )));
    }
    let thread_selection = thread.get("modelSelection").unwrap_or(&Value::Null);
    if !model_selections_equal(thread_selection, &model_selection)
        || thread_instance.as_deref() != Some(instance_id.as_str())
    {
        let kind = if thread_instance.as_deref() == Some(instance_id.as_str()) {
            "thread.model-selection-updated"
        } else {
            "thread.provider-switched"
        };
        let mut payload = thread.clone();
        payload["providerInstanceId"] = json!(instance_id);
        payload["modelSelection"] = model_selection.clone();
        payload["updatedAt"] = json!(now);
        let at = At {
            instance: Some(&instance_id),
            ..At::default()
        };
        push(&mut plan, &mut input, kind, at, payload);
    }
    if fresh_context && (pending_fork_transfer.is_some() || !pending_merge_backs.is_empty()) {
        return Err(rejected(&input).caused(if pending_merge_backs.is_empty() {
            "A fresh session can't start while a fork or merge is still being applied."
        } else {
            "Send a message without /clear to apply the merged context first."
        }));
    }
    let is_provider_switch = active_provider_thread
        .is_some_and(|active| field(active, "providerInstanceId") != Some(instance_id.as_str()));
    // Transfers, provider handoffs and detaching a live session are not ported.
    if pending_fork_transfer.is_some()
        || !pending_merge_backs.is_empty()
        || is_provider_switch
        || (fresh_context && !sessions_released_by_fresh_context(state, active_provider_thread))
    {
        return Err(unported());
    }

    let reusable = if fresh_context {
        None
    } else {
        active_provider_thread
    };
    let driver = adapter_driver(&input, instances, &instance_id, AdapterMiss::Adapter)?;
    let session_id = match reusable.and_then(|thread| field(thread, "providerSessionId")) {
        Some(session) => session.to_owned(),
        None => match multiple_threads_per_session(&driver) {
            Some(true) => format!(
                "provider-session:provider-instance:{}:shared",
                encode(&instance_id)
            ),
            Some(false) => format!(
                "provider-session:provider-instance:{}:thread:{}:{}",
                encode(&instance_id),
                encode(command.thread_id().as_str()),
                input.ids.next_id()
            ),
            // A runtime probe decides it.
            None => return Err(unported()),
        },
    };
    let provider_thread = match reusable {
        Some(existing) => {
            let mut provider_thread = existing.clone();
            provider_thread["providerSessionId"] = json!(session_id);
            provider_thread["lastRunOrdinal"] = json!(ids.ordinal);
            provider_thread["updatedAt"] = json!(now);
            provider_thread
        }
        None => json!({
            "id": provider_thread_id(&driver, &ids.run),
            "driver": driver, "providerInstanceId": instance_id, "providerSessionId": session_id,
            "appThreadId": command.thread_id(), "ownerNodeId": null, "nativeThreadRef": null,
            "nativeConversationHeadRef": null, "status": "not_loaded",
            "firstRunOrdinal": ids.ordinal, "lastRunOrdinal": ids.ordinal, "handoffIds": [],
            "forkedFrom": null, "createdAt": now, "updatedAt": now,
        }),
    };
    let provider_thread_id = record_id(&provider_thread).unwrap_or_default().to_owned();
    let cwd = resolve_cwd(&input, &thread)?;
    let scope = root_scope(&input, &ids, &provider_thread_id, &cwd);
    let run = run_record(&provider_thread_id, "starting", None);

    let mut item = Map::new();
    item.insert("createdBy".into(), json!(created_by));
    item.insert("creationSource".into(), json!(creation_source));
    copy_optional(
        &mut item,
        command.body(),
        &["scheduledTaskId", "senderThreadId"],
    );
    copy_optional(&mut item, command.body(), &["linkedSender"]);
    item.insert(
        "id".into(),
        json!(format!(
            "turn-item:message:{}",
            encode(
                command
                    .field("messageId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            )
        )),
    );
    item.insert("threadId".into(), json!(command.thread_id()));
    item.insert("runId".into(), json!(ids.run));
    item.insert("nodeId".into(), json!(ids.root));
    item.insert("providerThreadId".into(), json!(provider_thread_id));
    item.insert("providerTurnId".into(), Value::Null);
    item.insert("nativeItemRef".into(), Value::Null);
    item.insert("parentItemId".into(), Value::Null);
    item.insert(
        "ordinal".into(),
        json!(next_turn_item_ordinal(state, &plan)),
    );
    item.insert("status".into(), json!("completed"));
    item.insert("title".into(), Value::Null);
    item.insert("startedAt".into(), json!(now));
    item.insert("completedAt".into(), json!(now));
    item.insert("updatedAt".into(), json!(now));
    item.insert("type".into(), json!("user_message"));
    item.insert("messageId".into(), json!(command.field("messageId")));
    item.insert("inputIntent".into(), json!("turn_start"));
    item.insert("text".into(), json!(text));
    if let Some(context) = &context {
        item.insert("context".into(), context.clone());
    }
    item.insert("attachments".into(), attachments.clone());
    if fresh_context {
        item.insert("freshContext".into(), json!(true));
    }
    if let Some(from) = model_switch_from(state, &model_selection) {
        item.insert(
            "modelSwitch".into(),
            json!({"from": from, "to": model_selection}),
        );
    }

    let at = At {
        driver: Some(&driver),
        instance: Some(&instance_id),
        ..At::default()
    };
    push(
        &mut plan,
        &mut input,
        "provider-thread.updated",
        at,
        provider_thread,
    );
    push(&mut plan, &mut input, "run.created", at_run, run);
    let attempt = attempt_record(&provider_thread_id);
    push(
        &mut plan,
        &mut input,
        "run-attempt.created",
        at_run,
        attempt,
    );
    let node = node_record(&provider_thread_id, Some(&scope));
    push(&mut plan, &mut input, "node.updated", at_run, node);
    push(
        &mut plan,
        &mut input,
        "checkpoint-scope.created",
        at_run,
        scope,
    );
    let message = message_for(&ids.run, &ids.root, text);
    push(&mut plan, &mut input, "message.updated", at_run, message);
    let item = match notification {
        Some(notice) => notification_turn_item(item, &encode_notification(notice)),
        None => item,
    };
    push(
        &mut plan,
        &mut input,
        "turn-item.updated",
        at_run,
        Value::Object(item),
    );
    plan.effects.push(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:provider-turn.start:{}",
            command.command_id(),
            ids.run
        )),
        command_id: command.command_id().clone(),
        thread_id: command.thread_id().clone(),
        request: EffectRequest::new(
            EffectKind::parse("provider-turn.start").expect("catalogued effect"),
            json!({"runId": ids.run})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        ),
        available_at: None,
    });
    refuse_above_ceiling(&input, &thread, plan)
}

/// What a client's send goes through before the orchestrator sees it:
/// `withCreationProvenance` (`ws.ts`) stamps the sender as the user, then
/// `ThreadMessageIntake.dispatchCommand` checks the attachments and
/// `assertDispatchTargetEnabled` the provider instance. Also answers the
/// project's workspace root, which `RuntimePolicy.resolve` reads. A refusal
/// here is not recorded against the command id, as the original's is not.
pub(crate) async fn intake(
    state_dir: &std::path::Path,
    store: &super::super::sqlite_store::SqliteEngineStore,
    command: &ServerCommand,
) -> Result<(ServerCommand, Option<String>), Rejection> {
    use super::super::store::Store;
    use rusqlite::OptionalExtension;
    let refused = |command: &ServerCommand| Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let thread_id = command.thread_id().as_str();
    match command.type_tag() {
        "message.dispatch" => {}
        // `withCreationProvenance`: only the server stamps a link's origin,
        // a remote parent or a workflow step, or folds in a first message.
        "thread.create" => {
            let mut payload = command.to_payload();
            let object = payload.as_object_mut().ok_or_else(|| refused(command))?;
            for stamped in [
                "linkOrigin",
                "delegatedFrom",
                "initialMessage",
                "workflowRun",
            ] {
                object.remove(stamped);
            }
            object.insert("createdBy".into(), json!("user"));
            let stamped = ServerCommand::decode_client(&payload).map_err(|_| refused(command))?;
            return Ok((stamped, None));
        }
        // `RuntimePolicy.resolve` reads the project's root for the run's cwd.
        "prepared-run.release"
        | "queue.resume"
        | "queued-run.start"
        | "thread.pull-request-watch.sync" => {
            let root = store
                .read(|connection| {
                    Ok(connection
                        .query_row(
                            "SELECT project.workspace_root
                             FROM orchestration_v2_projection_threads AS thread
                             JOIN projection_projects AS project
                               ON project.project_id = thread.project_id
                             WHERE thread.thread_id = ?1 AND project.deleted_at IS NULL",
                            [thread_id],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()?)
                })
                .map_err(|_| refused(command))?;
            return Ok((command.clone(), root));
        }
        "runtime-request.respond" => return respond_intake(command).map(|command| (command, None)),
        _ => return Ok((command.clone(), None)),
    }
    let thread = store
        .read(|connection| {
            Ok(connection
                .query_row(
                    "SELECT project_id, payload_json FROM orchestration_v2_projection_threads
                     WHERE thread_id = ?1",
                    [thread_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?)
        })
        .map_err(|_| refused(command))?;
    let mut payload = command.to_payload();
    payload["createdBy"] = json!("user");
    // `withGuestAttachments`: a guest send carries the files the guest
    // attached, never ones a client names.
    if let Some(guest_message_id) = command.field("guestMessageId") {
        let Some((_, thread)) = &thread else {
            return Err(Rejection::unported(
                command.command_id(),
                command.type_tag(),
            ));
        };
        let thread: Value = serde_json::from_str(thread).unwrap_or(Value::Null);
        payload["attachments"] = thread
            .get("guestShare")
            .and_then(|share| share.get("messages"))
            .and_then(Value::as_array)
            .and_then(|messages| {
                messages.iter().find(|message| {
                    message.get("id") == Some(guest_message_id)
                        && field(message, "status") == Some("pending")
                })
            })
            .and_then(|message| message.get("attachments"))
            .cloned()
            .unwrap_or_else(|| json!([]));
    }
    let command = ServerCommand::decode_client(&payload).map_err(|_| refused(command))?;
    checked_attachments(&command)?;
    // A missing thread is refused by the decider, as the orchestrator refuses it.
    let Some((project_id, payload)) = thread else {
        return Ok((command, None));
    };
    let workspace_root = store
        .read(|connection| {
            Ok(connection
                .query_row(
                    "SELECT workspace_root FROM projection_projects
                     WHERE project_id = ?1 AND deleted_at IS NULL",
                    [&project_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })
        .map_err(|_| refused(&command))?;
    let replayed = store
        .receipt(command.command_id())
        .await
        .map_err(|_| refused(&command))?
        .is_some();
    if !replayed {
        let thread: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
        let instance = command
            .field("modelSelection")
            .and_then(decode_selection)
            .or_else(|| thread.get("modelSelection").cloned())
            .and_then(|selection| field(&selection, "instanceId").map(str::to_owned))
            .unwrap_or_default();
        let settings = crate::services::settings::store::load(state_dir)
            .map(|loaded| loaded.settings)
            .unwrap_or_default();
        if !instance_enabled_for_project(&settings, &project_id, &instance) {
            return Err(refused(&command).caused(format!(
                "Provider instance \"{instance}\" is disabled for project {project_id}."
            )));
        }
    }
    Ok((command, workspace_root))
}

/// `ThreadMessageIntake.dispatchCommand` for an answer that names files: it
/// claims them and, for a live question, appends their paths to the answers.
/// Neither is ported, so only an answer with no files goes on, with its
/// answers defaulted to `{}` as the original's rewrite leaves them.
fn respond_intake(command: &ServerCommand) -> Result<ServerCommand, Rejection> {
    let Some(by_question) = command.field("attachmentsByQuestionId") else {
        return Ok(command.clone());
    };
    let has_files = by_question.as_object().is_none_or(|by_question| {
        by_question
            .values()
            .any(|files| files.as_array().is_none_or(|files| !files.is_empty()))
    });
    if has_files {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    let mut payload = command.to_payload();
    if payload.get("answers").is_none_or(Value::is_null) {
        payload["answers"] = json!({});
    }
    ServerCommand::decode_client(&payload).map_err(|_| Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    })
}

fn checked_attachments(command: &ServerCommand) -> Result<(), Rejection> {
    let refused = |cause: &str| {
        Rejection::Dispatch {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
        }
        .caused(cause)
    };
    let attachments = command
        .field("attachments")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if attachments.len() > 100 {
        return Err(refused(
            "You can attach up to 100 files per message or question response.",
        ));
    }
    let image_bytes: f64 = attachments
        .iter()
        .filter(|attachment| {
            field(attachment, "type") == Some("image")
                || field(attachment, "mimeType").is_some_and(|mime| {
                    matches!(
                        mime.to_lowercase().as_str(),
                        "image/gif" | "image/jpeg" | "image/png" | "image/webp"
                    )
                })
        })
        .filter_map(|attachment| attachment.get("sizeBytes").and_then(Value::as_f64))
        .sum();
    if image_bytes > 80.0 * 1024.0 * 1024.0 {
        return Err(refused(
            "Images can total up to 80 MiB per message or question response. Use smaller \
             images or send fewer at once.",
        ));
    }
    let mut ids: Vec<&str> = attachments
        .iter()
        .map(|attachment| field(attachment, "id").unwrap_or_default())
        .collect();
    ids.sort_unstable();
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(refused("Duplicate attachment ids are not allowed."));
    }
    // A pending upload is moved into the thread's folder first, which is not ported.
    if attachments.iter().any(|attachment| {
        field(attachment, "id")
            .and_then(crate::services::server_misc::attachments::parse_thread_segment)
            .as_deref()
            == Some("pending")
    }) {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    Ok(())
}

/// `resolveProjectProviderInstanceEnabled` (`packages/contracts/src/settings.ts`).
fn instance_enabled_for_project(
    settings: &Map<String, Value>,
    project_id: &str,
    instance_id: &str,
) -> bool {
    let config = settings
        .get("providerInstances")
        .and_then(|instances| instances.get(instance_id));
    if config.and_then(|config| field(config, "driver")) == Some("grok") {
        return false;
    }
    let project_override = settings
        .get("projectSettingsOverrides")
        .and_then(|overrides| overrides.get(project_id))
        .and_then(|project| project.get("providerInstances"))
        .and_then(|instances| instances.get(instance_id))
        .and_then(|instance| instance.get("enabled"))
        .and_then(Value::as_bool);
    if let Some(enabled) = project_override {
        return enabled;
    }
    let Some(config) = config else {
        return matches!(instance_id, "codex" | "claudeAgent");
    };
    let config_enabled = config
        .get("config")
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    let enabled = config.get("enabled").and_then(Value::as_bool);
    if enabled == Some(false) || config_enabled == Some(false) {
        return false;
    }
    enabled.or(config_enabled).unwrap_or_else(|| {
        !matches!(
            field(config, "driver"),
            Some("cursor" | "fx" | "kiro" | "muse" | "pi" | "opencode" | "antigravity")
        )
    })
}

fn rejected(input: &DecideInput<'_>) -> Rejection {
    Rejection::Dispatch {
        command_id: input.command.command_id().clone(),
        command_type: input.command.type_tag().to_owned(),
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Mode {
    Start,
    Queue,
    Defer,
    Steer(String),
    Restart(String),
}

impl Mode {
    fn parse(value: &Value) -> Option<Self> {
        let target = || field(value, "targetRunId").map(str::to_owned);
        Some(match field(value, "type")? {
            "start_immediately" => Self::Start,
            "queue_after_active" => Self::Queue,
            "defer_start" => Self::Defer,
            "steer_active" => Self::Steer(target()?),
            "restart_active" => Self::Restart(target()?),
            _ => return None,
        })
    }
}

/// `resolveMessageDispatch` and `resolveMessageDispatchIntent` (`CommandPolicy.ts`).
fn resolve_message_dispatch(
    state: &ThreadState,
    requested: Mode,
    intent: Option<&Value>,
    text: &str,
    attachments: &Value,
) -> Mode {
    let mode = resolve_delivery_intent(state, requested, intent.and_then(Value::as_str));
    let mode = match mode {
        Mode::Steer(target) => {
            let run = by_id(&state.runs, &target);
            let target_message = run
                .and_then(|run| field(run, "userMessageId"))
                .and_then(|id| by_id(&state.messages, id));
            let turns = run
                .filter(|run| is_active_run(run))
                .and_then(|run| provider_turn_capabilities(state, run));
            if target_message.is_some_and(|message| {
                is_native_maintenance(
                    field(message, "text").unwrap_or_default(),
                    message.get("attachments"),
                )
            }) || turns.is_some_and(|turns| {
                !flag(turns, "supportsActiveSteering") && provider_switch_waits_for_turn(turns)
            }) {
                Mode::Queue
            } else {
                Mode::Steer(target)
            }
        }
        mode => mode,
    };
    if matches!(mode, Mode::Steer(_)) && is_slash_command(text, attachments) {
        Mode::Queue
    } else {
        mode
    }
}

/// `resolveDeliveryIntent` (`CommandPolicy.ts`).
fn resolve_delivery_intent(state: &ThreadState, requested: Mode, intent: Option<&str>) -> Mode {
    let Some(intent) = intent else {
        return requested;
    };
    let Some(active) = state.runs.iter().rev().find(|run| is_active_run(run)) else {
        return Mode::Start;
    };
    let active_id = record_id(active).unwrap_or_default().to_owned();
    match intent {
        "steer" => return Mode::Steer(active_id),
        "restart" => return Mode::Restart(active_id),
        _ => {}
    }
    let turn_running = state.provider_turns.iter().any(|turn| {
        turn.get("runAttemptId") == active.get("activeAttemptId") && status(turn) == Some("running")
    });
    if matches!(status(active), Some("preparing" | "starting")) || !turn_running {
        return Mode::Queue;
    }
    let capabilities = provider_turn_capabilities(state, active);
    let supports = |name| capabilities.is_some_and(|turns| flag(turns, name));
    if supports("supportsActiveSteering") {
        Mode::Steer(active_id)
    } else if supports("supportsQueuedMessages") {
        Mode::Queue
    } else if supports("supportsSteeringByInterruptRestart") {
        Mode::Restart(active_id)
    } else {
        Mode::Queue
    }
}

/// `providerTurnCapabilities`: the turn capabilities of the session a run's
/// provider thread is bound to.
fn provider_turn_capabilities<'a>(state: &'a ThreadState, run: &Value) -> Option<&'a Value> {
    let provider_thread =
        field(run, "providerThreadId").and_then(|id| by_id(&state.provider_threads, id))?;
    let session = field(provider_thread, "providerSessionId")
        .and_then(|id| by_id(&state.provider_sessions, id))?;
    session.get("capabilities")?.get("turns")
}

/// `providerSwitchWaitsForTurn`.
fn provider_switch_waits_for_turn(turns: &Value) -> bool {
    flag(turns, "supportsQueuedMessages")
        && !(flag(turns, "supportsInterrupt") && flag(turns, "supportsSteeringByInterruptRestart"))
}

fn flag(record: &Value, name: &str) -> bool {
    record.get(name) == Some(&Value::Bool(true))
}

/// `isNativeMaintenanceCommand` (`CommandPolicy.ts`).
fn is_native_maintenance(text: &str, attachments: Option<&Value>) -> bool {
    attachments
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
        && matches!(
            js_trim(text).to_lowercase().as_str(),
            "/compact" | "/logout"
        )
}

/// `isSlashCommand` (`packages/shared/src/composerTrigger.ts`):
/// `/^\/[\w:-]+(?:\s|$)/u` on the trimmed text.
fn is_slash_command(text: &str, attachments: &Value) -> bool {
    if attachments
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        return false;
    }
    let Some(rest) = js_trim(text).strip_prefix('/') else {
        return false;
    };
    let name_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-')))
        .unwrap_or(rest.len());
    name_len > 0 && rest[name_len..].chars().next().is_none_or(is_js_whitespace)
}

/// `parseGoalCommand` (`packages/contracts/src/orchestrationV2.ts`) finds a
/// command: `/^\/goal(?:\s+([\s\S]*))?$/u` on the trimmed text.
pub(super) fn is_goal_command(text: &str, attachments: Option<&Value>) -> bool {
    parse_goal_command(text, attachments).is_some()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Goal {
    Show,
    Clear,
    Pause,
    Resume,
    Set,
}

/// `parseGoalCommand`: the argument of `/goal`, read by its first word.
pub(super) fn parse_goal_command(text: &str, attachments: Option<&Value>) -> Option<Goal> {
    if attachments
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return None;
    }
    let trimmed = js_trim(text);
    let rest = trimmed.strip_prefix("/goal")?;
    if !rest.chars().next().is_none_or(is_js_whitespace) {
        return None;
    }
    Some(match js_trim(rest).to_lowercase().as_str() {
        "" | "edit" => Goal::Show,
        "clear" => Goal::Clear,
        "pause" => Goal::Pause,
        "resume" => Goal::Resume,
        _ => Goal::Set,
    })
}

enum GoalDriver {
    /// The provider runs `/goal` itself.
    Native,
    None,
    /// Whether it does depends on capabilities this server does not read.
    Unported,
}

/// `goalDriverFor`.
fn goal_driver(
    input: &DecideInput<'_>,
    instances: &ProviderInstances,
    instance_id: &str,
) -> Result<GoalDriver, Rejection> {
    Ok(
        match adapter_driver(input, instances, instance_id, AdapterMiss::Dispatch)?.as_str() {
            "codex" | "claudeAgent" => GoalDriver::Native,
            "opencode" | "antigravity" => GoalDriver::Unported,
            _ => GoalDriver::None,
        },
    )
}

/// `ensureGoalCommandSupported`: a goal control a native provider cannot take
/// would otherwise become a new objective.
fn ensure_goal_command_supported(
    input: &DecideInput<'_>,
    goal: Option<Goal>,
    instance_id: &str,
) -> Result<(), Rejection> {
    let Some(goal) = goal.filter(|goal| *goal != Goal::Set) else {
        return Ok(());
    };
    let driver = match goal_driver(input, &input.policy.provider_instances, instance_id)? {
        GoalDriver::Unported => {
            return Err(Rejection::unported(
                input.command.command_id(),
                input.command.type_tag(),
            ));
        }
        GoalDriver::None => return Ok(()),
        GoalDriver::Native => adapter_driver(
            input,
            &input.policy.provider_instances,
            instance_id,
            AdapterMiss::Dispatch,
        )?,
    };
    if driver == "claudeAgent" && matches!(goal, Goal::Pause | Goal::Resume) {
        return Err(rejected(input).caused(
            "Claude goals cannot be paused or resumed. Send /goal clear to remove the goal.",
        ));
    }
    Ok(())
}

fn is_js_whitespace(c: char) -> bool {
    js_trim(c.encode_utf8(&mut [0; 4])).is_empty()
}

/// `ensureWithinTurnInputLimit`: the UTF-16 length of the text the provider
/// would receive once assistant citations are expanded.
fn ensure_within_input_limit(input: &DecideInput<'_>, text: &str) -> Result<(), Rejection> {
    let length = text.encode_utf16().count();
    if text.contains(CITATION_MARKER) {
        // Expansion only quotes what the links hold, so a short text stays under the limit.
        if length * 9 + 1_000 > MAX_INPUT_CHARS {
            return Err(Rejection::unported(
                input.command.command_id(),
                input.command.type_tag(),
            ));
        }
        return Ok(());
    }
    if length > MAX_INPUT_CHARS {
        return Err(Rejection::CommandRejected {
            command_id: input.command.command_id().clone(),
            command_type: input.command.type_tag().to_owned(),
        }
        .caused(format!(
            "Message exceeds {} characters after expanding quotes (it has {}). Shorten it and \
             try again.",
            thousands(MAX_INPUT_CHARS),
            thousands(length)
        )));
    }
    Ok(())
}

/// `Number.prototype.toLocaleString("en-US")` for a whole number.
fn thousands(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn one_millisecond_before(now: &str) -> Option<String> {
    let instant = now.parse::<jiff::Timestamp>().ok()?;
    let earlier = instant
        .checked_sub(jiff::SignedDuration::from_millis(1))
        .ok()?;
    Some(earlier.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// `hasTitleSetBeforeFirstMessage`.
fn has_title_set_before_first_message(thread: &Value, title_seed: Option<&str>) -> bool {
    if thread.get("titleRenamed") == Some(&Value::Bool(true)) {
        return true;
    }
    let title = js_trim(field(thread, "title").unwrap_or_default());
    thread.get("forkedFrom").is_none_or(Value::is_null)
        && thread
            .get("lineage")
            .and_then(|lineage| lineage.get("sideChat"))
            != Some(&Value::Bool(true))
        && !title.is_empty()
        && title != "New thread"
        && !is_placeholder_title(title)
        && Some(title) != title_seed.map(js_trim)
}

/// `isPlaceholderThreadTitle`: `/ thread \d+$/u`.
fn is_placeholder_title(title: &str) -> bool {
    let digits = title.len() - title.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    digits > 0 && title[..title.len() - digits].ends_with(" thread ")
}

/// Whether every user prompt so far is `/compact` or `/logout`, and there is
/// at least one. The full projection holds every user message, so the
/// original's second read returns nothing new.
fn only_maintenance_history(state: &ThreadState) -> bool {
    let user_messages: Vec<&Value> = state
        .messages
        .iter()
        .filter(|message| field(message, "role") == Some("user"))
        .collect();
    let items = state
        .turn_items
        .iter()
        .filter(|item| field(item, "type") == Some("user_message"));
    let maintenance = |record: &Value| {
        is_native_maintenance(
            field(record, "text").unwrap_or_default(),
            record.get("attachments"),
        )
    };
    !user_messages.is_empty()
        && user_messages.iter().all(|message| maintenance(message))
        && items.into_iter().all(maintenance)
}

/// `nextRunOrdinal`.
pub(super) fn next_run_ordinal(state: &ThreadState) -> u64 {
    state
        .runs
        .iter()
        .filter_map(|run| run.get("ordinal").and_then(Value::as_u64))
        .max()
        .unwrap_or(0)
        + 1
}

/// The ids `IdAllocator.derive` gives a new run.
struct RunIds {
    ordinal: u64,
    run: String,
    attempt: String,
    root: String,
}

impl RunIds {
    fn new(thread_id: &str, ordinal: u64) -> Self {
        let run = format!("run:thread:{}:ordinal:{ordinal}", encode(thread_id));
        Self {
            ordinal,
            attempt: format!("run-attempt:run:{}:attempt:1", encode(&run)),
            root: format!("node:run:{}:root", encode(&run)),
            run,
        }
    }
}

fn provider_thread_id(driver: &str, run_id: &str) -> String {
    format!(
        "provider-thread:provider:{}:native-thread:{}",
        encode(driver),
        encode(&format!("pending:{run_id}"))
    )
}

/// `encodeURIComponent`, as `joinId` applies it to each part.
pub(super) fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `checkpointService.prepareRootRunScope`.
fn root_scope(input: &DecideInput<'_>, ids: &RunIds, provider_thread_id: &str, cwd: &str) -> Value {
    let thread_id = input.command.thread_id();
    json!({
        "id": format!("checkpoint-scope:thread:{}:name:root", encode(thread_id.as_str())),
        "threadId": thread_id, "runId": ids.run, "nodeId": ids.root, "parentScopeId": null,
        "providerThreadId": provider_thread_id, "kind": "root_run", "ordinalWithinParent": 0,
        "advancesAppRunCount": true, "cwd": cwd, "createdAt": input.now,
    })
}

/// `RuntimePolicy.resolve`'s `cwd`, after its ceiling check: the thread's
/// worktree, else its project's workspace root.
fn resolve_cwd(input: &DecideInput<'_>, thread: &Value) -> Result<String, Rejection> {
    let policy = input.policy;
    if let Some(mode) = field(thread, "runtimeMode").and_then(RuntimeMode::parse)
        && let Some(ceiling) = policy.max_runtime_mode
        && mode.is_above(Some(ceiling))
    {
        let limit = format!(
            "{} limits threads to {}.",
            policy.organization,
            ceiling.label()
        );
        return Err(
            rejected(input).caused(format!("{limit} Switch this thread's mode to continue."))
        );
    }
    if let Some(worktree) = field(thread, "worktreePath") {
        return Ok(worktree.to_owned());
    }
    policy
        .project_workspace_root
        .clone()
        .ok_or_else(|| rejected(input).caused("Project not found."))
}

/// `refuseAboveRuntimeModeCeiling` over a plan that starts work on this thread.
fn refuse_above_ceiling(input: &DecideInput<'_>, thread: &Value, plan: Plan) -> Decided {
    let starts_work = plan
        .events
        .iter()
        .any(|event| matches!(event.kind.as_str(), "run.created" | "run-attempt.created"));
    if let Some(ceiling) = input.policy.max_runtime_mode
        && let Some(mode) = field(thread, "runtimeMode").and_then(RuntimeMode::parse)
        && starts_work
        && mode.is_above(Some(ceiling))
    {
        return Err(Rejection::RuntimeModeAboveCeiling {
            command_id: input.command.command_id().clone(),
            thread_id: input.command.thread_id().clone(),
            refused: CeilingRefusal::Turn,
            runtime_mode: mode,
            max_runtime_mode: ceiling,
            organization: input.policy.organization.clone(),
        });
    }
    Ok(plan)
}

#[derive(Clone, Copy)]
enum AdapterMiss {
    /// The queue path maps the lookup failure to a dispatch error.
    Dispatch,
    /// The start path maps it to `OrchestratorProviderAdapterError`.
    Adapter,
}

/// `providerAdapters.get(instanceId)`'s driver: only a live instance has an adapter.
fn adapter_driver(
    input: &DecideInput<'_>,
    instances: &ProviderInstances,
    instance_id: &str,
    miss: AdapterMiss,
) -> Result<String, Rejection> {
    match instances.get(instance_id) {
        Some(instance) if matches!(instance.availability, Availability::Live { .. }) => {
            Ok(instance.driver.clone())
        }
        Some(instance) if matches!(instance.availability, Availability::NeedsSecrets) => Err(
            Rejection::unported(input.command.command_id(), input.command.type_tag()),
        ),
        _ => {
            let instance_id = ProviderInstanceId::new(instance_id);
            let message = LookupError {
                instance_id: instance_id.clone(),
            }
            .message();
            Err(match miss {
                AdapterMiss::Dispatch => rejected(input).caused(message),
                AdapterMiss::Adapter => Rejection::ProviderAdapter {
                    command_id: input.command.command_id().clone(),
                    provider_instance_id: instance_id,
                }
                .caused(message),
            })
        }
    }
}

/// Each adapter's `capabilities.sessions.supportsMultipleProviderThreadsPerSession`;
/// `None` where the adapter decides at runtime or this port has not checked it.
pub(super) fn multiple_threads_per_session(driver: &str) -> Option<bool> {
    match driver {
        "codex" => Some(true),
        "claudeAgent" | "cursor" | "pi" | "muse" | "fx" | "kiro" | "acpRegistry" => Some(false),
        _ => None,
    }
}

/// `providerDisplayName` (`UserFacingErrors.ts`) without the driver display
/// names: the instance id without an `Agent` suffix, capitalized.
fn provider_display_name(instance_id: &str) -> String {
    let cut = instance_id.len().saturating_sub(5);
    let trimmed = match (instance_id.get(..cut), instance_id.get(cut..)) {
        (Some(head), Some(tail)) if tail.eq_ignore_ascii_case("agent") => head.trim(),
        _ => instance_id.trim(),
    };
    let mut chars = trimmed.chars();
    match chars.next() {
        None => instance_id.to_owned(),
        Some(first) => first.to_uppercase().chain(chars).collect(),
    }
}

/// `sessionsReleasedByFreshContext` finds nothing, so a fresh context detaches no session.
fn sessions_released_by_fresh_context(
    state: &ThreadState,
    active_provider_thread: Option<&Value>,
) -> bool {
    let session_id = active_provider_thread.and_then(|thread| field(thread, "providerSessionId"));
    !state.provider_sessions.iter().any(|session| {
        session_id.is_some()
            && record_id(session) == session_id
            && !matches!(status(session), Some("stopped" | "error"))
            && session
                .get("capabilities")
                .and_then(|capabilities| capabilities.get("sessions"))
                .and_then(|sessions| sessions.get("supportsMultipleProviderThreadsPerSession"))
                != Some(&Value::Bool(true))
    })
}

/// The queue drain `dispatch` runs before a send that starts or queues work:
/// `requeueUnreadSteers` has a steer to place, or `startNextQueuedRun` has a
/// run to start (or a wake to cancel).
fn queue_drain_pending(state: &ThreadState) -> bool {
    if has_unread_steer(state) {
        return true;
    }
    let Some(thread) = state.thread.as_ref() else {
        return false;
    };
    let idle = thread.get("archivedAt").is_some_and(Value::is_null)
        && thread.get("deletedAt").is_some_and(Value::is_null)
        && thread
            .get("handoff")
            .is_none_or(|handoff| field(handoff, "state") == Some("failed"))
        && !state.runs.iter().any(is_active_run);
    idle && state.runs.iter().any(|run| {
        status(run) == Some("queued")
            && (run.get("queueHeld") != Some(&Value::Bool(true))
                || field(run, "userMessageId")
                    .and_then(|id| by_id(&state.messages, id))
                    .is_some_and(|message| message.get("notification").is_some()))
    })
}

/// A steer its run ended without reading, which `requeueUnreadSteers` places.
pub(super) fn has_unread_steer(state: &ThreadState) -> bool {
    state.turn_items.iter().any(|item| {
        field(item, "type") == Some("user_message")
            && status(item) == Some("pending")
            && matches!(
                field(item, "inputIntent"),
                Some("steer" | "promoted_queued_to_steer")
            )
            && field(item, "runId")
                .and_then(|id| by_id(&state.runs, id))
                .is_some_and(|run| {
                    !is_active_run(run)
                        && field(item, "messageId")
                            .and_then(|id| by_id(&state.messages, id))
                            .is_some_and(|message| message.get("runId") == item.get("runId"))
                })
    })
}

/// `worktreeSetupPending`.
pub(super) fn worktree_setup_pending(state: &ThreadState, thread: &Value) -> bool {
    thread.get("worktreePath") == Some(&Value::Null)
        && state.runs.iter().any(|run| {
            matches!(status(run), Some("failed" | "interrupted"))
                && run.get("startedAt") == Some(&Value::Null)
                && run
                    .get("workspacePreparation")
                    .and_then(|preparation| field(preparation, "type"))
                    == Some("worktree")
        })
}

/// `wakeWorkStartedAt` for a wake: the work clock of the run that started last.
pub(super) fn wake_work_started_at(state: &ThreadState) -> Option<Value> {
    state
        .runs
        .iter()
        .filter_map(|run| Some((field(run, "startedAt")?, run)))
        .max_by(|(left, a), (right, b)| {
            left.cmp(right).then_with(|| {
                let ordinal = |run: &Value| run.get("ordinal").and_then(Value::as_f64);
                ordinal(a)
                    .partial_cmp(&ordinal(b))
                    .unwrap_or(Ordering::Equal)
            })
        })
        .and_then(|(_, run)| {
            ["workStartedAt", "startedAt", "requestedAt"]
                .into_iter()
                .find_map(|name| run.get(name).filter(|value| !value.is_null()))
                .cloned()
        })
}

/// The kind a notification source means: the schema decodes the legacy
/// `background_command` and `background_task` + `work: "subagent"` shapes
/// to `command` and `subagent`.
pub(super) fn notification_source_kind(source: &Value) -> Option<&str> {
    match field(source, "kind") {
        Some("background_command") => Some("command"),
        Some("background_task") if field(source, "work") == Some("subagent") => Some("subagent"),
        kind => kind,
    }
}

/// A notification as events carry it: the schema encodes a command and a
/// subagent source in the legacy shapes older clients decode.
pub(super) fn encode_notification(notification: &Value) -> Value {
    let mut notification = notification.clone();
    let Some(source) = notification.get("source").cloned() else {
        return notification;
    };
    let encoded = match notification_source_kind(&source) {
        Some("command") => Some(json!({"kind": "background_command"})),
        Some("subagent") => {
            let mut encoded = json!({"kind": "background_task", "work": "subagent"});
            if let Some(child) = source.get("childThreadId") {
                encoded["childThreadId"] = child.clone();
            }
            Some(encoded)
        }
        _ => None,
    };
    if let Some(encoded) = encoded {
        notification["source"] = encoded;
    }
    notification
}

/// `notificationTurnItem` for a message without a delegated completion: the
/// user message's item becomes the notice, minus what only a prompt carries.
pub(super) fn notification_turn_item(
    mut item: Map<String, Value>,
    notification: &Value,
) -> Map<String, Value> {
    for name in [
        "type",
        "messageId",
        "inputIntent",
        "text",
        "attachments",
        "createdBy",
        "creationSource",
        "scheduledTaskId",
        "modelSwitch",
    ] {
        item.remove(name);
    }
    item.insert("type".into(), json!("notification"));
    if let Some(notice) = notification.as_object() {
        for (name, value) in notice {
            item.insert(name.clone(), value.clone());
        }
    }
    item
}

/// `followsCurrentConversation`.
pub(super) fn follows_current_conversation(message: Option<&Value>) -> bool {
    message.is_some_and(|message| {
        message.get("delegatedCompletion").is_some()
            || message.get("followsThreadSelection") == Some(&Value::Bool(true))
            || (message
                .get("notification")
                .and_then(|notice| notice.get("source"))
                .and_then(|source| field(source, "kind"))
                == Some("monitor")
                && !super::super::decide_run::run_state::is_buffered_notification(message))
    })
}

/// `queueTailModelSelection`: the last queued pick in delivery order. Delegated
/// completions always follow the conversation, so the interleave by request
/// time cannot change which run that is.
fn queue_tail_model_selection(state: &ThreadState, thread: &Value) -> Value {
    let mut queued: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| status(run) == Some("queued"))
        .collect();
    let ordinal = |run: &Value| run.get("ordinal").and_then(Value::as_f64).unwrap_or(0.0);
    let position = |run: &Value| {
        run.get("queuePosition")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| ordinal(run))
    };
    queued.sort_by(|left, right| {
        position(left)
            .total_cmp(&position(right))
            .then(ordinal(left).total_cmp(&ordinal(right)))
    });
    queued
        .into_iter()
        .rev()
        .find(|run| {
            !follows_current_conversation(
                field(run, "userMessageId").and_then(|id| by_id(&state.messages, id)),
            )
        })
        .and_then(|run| run.get("modelSelection").cloned())
        .or_else(|| thread.get("modelSelection").cloned())
        .unwrap_or(Value::Null)
}

/// `cancelledBeforeStart` (`RestartBackgroundNote.ts`).
pub(super) fn cancelled_before_start(run: &Value) -> bool {
    status(run) == Some("cancelled")
        && run.get("startedAt") == Some(&Value::Null)
        && run.get("restartContinuationOfRunId").is_none()
}

/// `scheduledRunTaskId` (`contextBoundary.ts`).
fn scheduled_run_task_id<'a>(run: &Value, items: &'a [Value]) -> Option<&'a Value> {
    let ordinal = |item: &Value| item.get("ordinal").and_then(Value::as_f64).unwrap_or(0.0);
    let mut prompt: Option<&Value> = None;
    for item in items {
        if field(item, "type") != Some("user_message") {
            continue;
        }
        if item.get("runId") == run.get("id") {
            if prompt.is_none_or(|prompt| {
                prompt.get("runId") != run.get("id") || ordinal(item) < ordinal(prompt)
            }) {
                prompt = Some(item);
            }
        } else if prompt.is_none() && item.get("messageId") == run.get("userMessageId") {
            prompt = Some(item);
        }
    }
    prompt.and_then(|prompt| prompt.get("scheduledTaskId"))
}

/// `isScheduledFreshRun`.
fn is_scheduled_fresh_run(run: &Value, items: &[Value]) -> bool {
    run.get("freshContext") == Some(&Value::Bool(true))
        && scheduled_run_task_id(run, items).is_some()
}

/// `contextBoundaryOrdinal`.
pub(super) fn context_boundary_ordinal(state: &ThreadState) -> u64 {
    state
        .runs
        .iter()
        .filter(|run| {
            run.get("freshContext") == Some(&Value::Bool(true))
                && status(run) != Some("queued")
                && !cancelled_before_start(run)
                && !is_scheduled_fresh_run(run, &state.turn_items)
        })
        .filter_map(|run| run.get("ordinal").and_then(Value::as_u64))
        .max()
        .unwrap_or(0)
}

/// `providerThreadPredatesBoundary`.
pub(super) fn predates_boundary(provider_thread: &Value, boundary: u64) -> bool {
    boundary > 0
        && provider_thread
            .get("firstRunOrdinal")
            .and_then(Value::as_u64)
            .is_none_or(|first| first < boundary)
}

/// `conversationProviderThread`: the thread's active provider thread unless a
/// context boundary or a fresh-session schedule left it behind.
pub(super) fn conversation_provider_thread<'a>(
    state: &'a ThreadState,
    thread: &Value,
) -> Option<&'a Value> {
    let items = &state.turn_items;
    let fresh_schedule_ids: Vec<&Value> = state
        .runs
        .iter()
        .filter(|run| {
            status(run) != Some("queued")
                && !cancelled_before_start(run)
                && is_scheduled_fresh_run(run, items)
        })
        .filter_map(|run| scheduled_run_task_id(run, items))
        .collect();
    let started_by_scheduled_fresh_run = |provider_thread: &Value| {
        state.runs.iter().any(|run| {
            run.get("ordinal").is_some()
                && run.get("ordinal") == provider_thread.get("firstRunOrdinal")
                && (is_scheduled_fresh_run(run, items)
                    || (run.get("ordinal").and_then(Value::as_u64) == Some(1)
                        && fresh_schedule_ids
                            .contains(&scheduled_run_task_id(run, items).unwrap_or(&Value::Null))))
        })
    };
    let active = field(thread, "activeProviderThreadId")
        .and_then(|id| by_id(&state.provider_threads, id))?;
    let boundary = context_boundary_ordinal(state);
    if !started_by_scheduled_fresh_run(active) && !predates_boundary(active, boundary) {
        return Some(active);
    }
    let last = |candidate: &Value| {
        candidate
            .get("lastRunOrdinal")
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let mut candidates: Vec<&Value> = state
        .provider_threads
        .iter()
        .filter(|candidate| {
            candidate.get("appThreadId") == thread.get("id")
                && candidate.get("ownerNodeId") == Some(&Value::Null)
                && candidate
                    .get("lastRunOrdinal")
                    .is_some_and(|last| !last.is_null())
                && !predates_boundary(candidate, boundary)
                && !started_by_scheduled_fresh_run(candidate)
        })
        .collect();
    candidates.sort_by_key(|candidate| std::cmp::Reverse(last(candidate)));
    candidates.first().copied().or(Some(active))
}

/// `rootProviderThreadsForProvider`, newest first.
pub(super) fn root_provider_threads_for_provider<'a>(
    state: &'a ThreadState,
    thread: &Value,
    instance_id: &str,
) -> Vec<&'a Value> {
    let boundary = context_boundary_ordinal(state);
    let mut threads: Vec<&Value> = state
        .provider_threads
        .iter()
        .filter(|candidate| {
            field(candidate, "providerInstanceId") == Some(instance_id)
                && candidate.get("appThreadId") == thread.get("id")
                && candidate.get("ownerNodeId") == Some(&Value::Null)
                && !predates_boundary(candidate, boundary)
        })
        .collect();
    let last = |candidate: &Value| {
        candidate
            .get("lastRunOrdinal")
            .and_then(Value::as_i64)
            .unwrap_or(0)
    };
    let updated = |candidate: &Value| {
        field(candidate, "updatedAt")
            .and_then(epoch_ms)
            .unwrap_or(0)
    };
    threads.sort_by(|left, right| {
        last(right)
            .cmp(&last(left))
            .then(updated(right).cmp(&updated(left)))
    });
    threads
}

/// `modelSwitchSince` (`modelSwitch.ts`): the selection of the latest run the
/// timeline shows, when it differs from `to`.
pub(super) fn model_switch_from(state: &ThreadState, to: &Value) -> Option<Value> {
    let shown: Vec<&str> = state
        .turn_items
        .iter()
        .filter(|item| {
            field(item, "type") == Some("user_message")
                && !(field(item, "inputIntent") == Some("queued_turn")
                    && status(item) == Some("pending"))
                && !field(item, "messageId").is_some_and(|id| id.starts_with("async-answer:"))
                && !(js_trim(field(item, "text").unwrap_or_default()).to_lowercase() == "/compact"
                    && item
                        .get("attachments")
                        .and_then(Value::as_array)
                        .is_none_or(Vec::is_empty))
        })
        .filter_map(|item| field(item, "messageId"))
        .collect();
    let mut previous: Option<&Value> = None;
    for run in &state.runs {
        let anchors = !matches!(status(run), Some("rolled_back" | "queued"))
            && (field(run, "userMessageId").is_some_and(|id| shown.contains(&id))
                || run.get("contextHandoffId").is_some_and(|id| !id.is_null()));
        if anchors && previous.is_none_or(|previous| ran_after(run, previous)) {
            previous = Some(run);
        }
    }
    let from = previous?.get("modelSelection")?;
    (!model_selections_equal(from, to)).then(|| from.clone())
}

/// `runRanAfter` (`orchestrationV2ThreadError.ts`).
fn ran_after(run: &Value, other: &Value) -> bool {
    let end = |candidate: &Value| {
        field(candidate, "completedAt")
            .filter(|at| !at.is_empty())
            .and_then(epoch_ms)
            .unwrap_or(i64::MAX)
    };
    let ordinal = |candidate: &Value| candidate.get("ordinal").and_then(Value::as_f64);
    if end(run) == end(other) {
        matches!((ordinal(run), ordinal(other)), (Some(a), Some(b)) if a > b)
    } else {
        end(run) > end(other)
    }
}

fn copy_optional(target: &mut Map<String, Value>, body: &Map<String, Value>, names: &[&str]) {
    for name in names {
        if let Some(value) = body.get(*name).filter(|value| !value.is_null()) {
            target.insert((*name).to_owned(), value.clone());
        }
    }
}
