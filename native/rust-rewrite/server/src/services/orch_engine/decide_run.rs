//! Stop, interrupt and run-control decisions.
//!
//! Ported from `Orchestrator.ts`: `dispatchThreadStop`, `dispatchRunInterrupt`
//! (with `holdStoppedThread`, `markStoppedRun` and `cancelIdleOrphans`),
//! `dispatchSubagentStop`, `dispatchInterruptUnresponsive`,
//! `dispatchBackgroundWorkSettle` and `dispatchRunOutputSubmit`. A case that
//! has to ask the provider runtime whether a session is alive, send a live
//! session an interrupt, read another thread, or settle a delegated cohort is
//! refused as unported, so a retry works once that seam lands.

#[path = "stop.rs"]
pub mod stop;

#[path = "run_state.rs"]
pub(crate) mod run_state;

#[path = "prepared_run.rs"]
pub mod prepared_run;

#[path = "runtime_request.rs"]
mod runtime_request;

#[path = "provider_session_detach.rs"]
mod provider_session_detach;

pub(crate) use provider_session_detach::decide as decide_provider_session_detach;

/// The prepared-run and runtime-request commands, which `dispatch.rs` routes
/// to `decide_message`. `None` for any other command.
pub(crate) fn decide_prepared_or_request(input: DecideInput<'_>) -> Option<Decided> {
    match input.command.type_tag() {
        "prepared-run.release"
        | "prepared-run.progress"
        | "prepared-run.fail"
        | "prepared-run.retry" => Some(prepared_run::decide(input)),
        "runtime-request.respond" | "runtime-request.delivery.fail" => {
            Some(runtime_request::decide(input))
        }
        _ => None,
    }
}

use serde_json::{Value, json};

use super::super::{Dispatch, ServiceContext};
use super::command::ServerCommand;
use super::decider::DecideInput;
use super::effect::{CancelUnsettled, EffectKind, EffectRequest, PendingEffect};
use super::ids::{CommandId, EffectId};
use super::plan::{Decided, Plan};
use super::state::{ThreadState, field, record_id};
use run_state::{
    At, Refusal, Step, by_id, epoch_ms, has_pending_background_work, is_active_run,
    is_buffered_notification, is_live_run, latest_executed_run, latest_root_failure_item,
    next_turn_item_ordinal, pending_background_items, push, status, stop_reached, work_active,
};

/// The commands this slice decides, as `dispatch.rs` routes them.
pub const OWNED_COMMANDS: &[&str] = &[
    "run.interrupt",
    "run.output.submit",
    "subagent.stop",
    "thread.background-work.settle",
    "thread.interrupt.unresponsive",
    "thread.stop",
];

/// `RUN_STOPPED_BY_USER_REASON`.
const STOPPED_BY_USER: &str = "Stopped by user";

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    let command = input.command;
    let decided = match command.type_tag() {
        "thread.stop" => thread_stop(input),
        "run.interrupt" => run_interrupt(input),
        "subagent.stop" => subagent_stop(input),
        "thread.interrupt.unresponsive" => interrupt_unresponsive(input),
        "thread.background-work.settle" => background_work_settle(input),
        "run.output.submit" => run_output_submit(input),
        _ => return None,
    };
    Some(decided.map_err(|refusal| refusal.reject(command)))
}

/// The RPC tags this slice answers. Empty: `orchestration.forceStopThread`
/// stays on the lane that answers it now.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}

fn reason(command: &ServerCommand) -> Step<Option<&str>> {
    command
        .opt_str_field("reason")
        .map_err(|_| Refusal::Dispatch)
}

fn app_owned(task: &Value) -> bool {
    field(task, "origin") == Some("app_owned")
}

/// `dispatchThreadStop`.
fn thread_stop(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    state.thread.as_ref().ok_or(Refusal::Projection)?;
    if state.deleted() {
        return Ok(Plan::accepted());
    }
    let reason = reason(command)?;
    let stop_delegated = command.opt_bool_field("stopDelegatedTasks") != Ok(Some(false))
        && state.subagents.iter().any(|task| {
            app_owned(task)
                && (field(task, "childThreadId").is_some() || task.get("remoteChild").is_some())
        });
    let latest = state
        .runs
        .iter()
        .rev()
        .find(|run| status(run) != Some("queued"));
    let target = state
        .runs
        .iter()
        .rev()
        .find(|run| is_live_run(run))
        .or_else(|| {
            has_pending_background_work(state, latest)
                .then_some(latest)
                .flatten()
        });
    if let Some(target) = target {
        let mut plan = Plan::accepted();
        let run_id = record_id(target).unwrap_or_default();
        match interrupt(&mut input, &mut plan, run_id, true, reason, false) {
            Ok(cancel) => {
                plan.cancel_unsettled = cancel;
                cancel_idle_orphans(state)?;
                if stop_delegated {
                    plan.effects.push(delegated_tasks_stop(command, reason));
                }
                return Ok(plan);
            }
            Err(Refusal::Unported) => return Err(Refusal::Unported),
            // The original logs the failed interrupt and stops the rest.
            Err(_) => {}
        }
    }
    let mut plan = Plan::accepted();
    let mut reached: Vec<&Value> = target.into_iter().collect();
    if let Some(executed) = latest_executed_run(&state.runs)
        && !is_live_run(executed)
        && !reached
            .iter()
            .any(|run| record_id(run) == record_id(executed))
    {
        reached.push(executed);
    }
    for run in reached {
        mark_stopped_run(&mut input, &mut plan, run, reason);
    }
    if target.is_none()
        && state.subagents.iter().any(|subagent| {
            field(subagent, "origin") == Some("provider_native")
                && field(subagent, "runId").is_some()
                && work_active(subagent)
                && !state.turn_items.iter().any(|item| {
                    field(item, "type") == Some("subagent")
                        && work_active(item)
                        && field(item, "subagentId") == record_id(subagent)
                })
        })
    {
        // `endNativeSubagentTrees` reads each subagent's own thread.
        return Err(Refusal::Unported);
    }
    hold_stopped_thread(&mut input, &mut plan, &[], reason)?;
    cancel_idle_orphans(state)?;
    if stop_delegated {
        plan.effects.push(delegated_tasks_stop(command, reason));
    }
    Ok(plan)
}

/// The `run.interrupt` case of `dispatchOnce`.
fn run_interrupt(mut input: DecideInput<'_>) -> Step<Plan> {
    let command = input.command;
    input.state.thread.as_ref().ok_or(Refusal::Projection)?;
    let hold = command.opt_bool_field("holdQueue") == Ok(Some(true));
    let allow_settled = command.opt_bool_field("allowAlreadySettled") == Ok(Some(true));
    let reason = reason(command)?;
    let run_id = command.str_field("runId").map_err(|_| Refusal::Dispatch)?;
    let mut plan = Plan::accepted();
    plan.cancel_unsettled = interrupt(&mut input, &mut plan, run_id, hold, reason, allow_settled)?;
    if hold {
        cancel_idle_orphans(input.state)?;
        plan.effects.push(delegated_tasks_stop(command, reason));
    }
    Ok(plan)
}

/// `dispatchRunInterrupt` for an active root ACP turn or a pre-provider run.
fn interrupt(
    input: &mut DecideInput<'_>,
    plan: &mut Plan,
    run_id: &str,
    hold: bool,
    reason: Option<&str>,
    allow_settled: bool,
) -> Step<Option<CancelUnsettled>> {
    let state = input.state;
    let command = input.command;
    let run = by_id(&state.runs, run_id);
    let root = run
        .and_then(|run| field(run, "rootNodeId"))
        .and_then(|id| by_id(&state.nodes, id));
    let provider_thread = run
        .and_then(|run| field(run, "providerThreadId"))
        .and_then(|id| by_id(&state.provider_threads, id));
    let (Some(run), Some(root), Some(provider_thread)) = (run, root, provider_thread) else {
        return Err(Refusal::Dispatch);
    };
    let run_id = record_id(run).unwrap_or_default();
    let root_id = record_id(root).unwrap_or_default();
    let provider_thread_id = record_id(provider_thread).unwrap_or_default();
    let active_attempt = field(run, "activeAttemptId");
    let run_attempts: Vec<&str> = active_attempt
        .into_iter()
        .chain(
            state
                .attempts
                .iter()
                .filter(|attempt| field(attempt, "runId") == Some(run_id))
                .filter_map(record_id),
        )
        .collect();
    let turns: Vec<&Value> = state
        .provider_turns
        .iter()
        .filter(|turn| field(turn, "runAttemptId").is_some_and(|id| run_attempts.contains(&id)))
        .collect();
    let latest = state
        .runs
        .iter()
        .rev()
        .find(|run| status(run) != Some("queued"));
    let background =
        latest.and_then(record_id) == Some(run_id) && has_pending_background_work(state, Some(run));
    let provider_turn = turns
        .iter()
        .rev()
        .find(|turn| {
            active_attempt.is_some()
                && field(turn, "runAttemptId") == active_attempt
                && (status(run) == Some("running") || status(turn) == Some("running") || background)
        })
        .copied()
        .or_else(|| {
            background
                .then(|| {
                    state
                        .provider_turns
                        .iter()
                        .rev()
                        .find(|turn| field(turn, "providerThreadId") == Some(provider_thread_id))
                })
                .flatten()
        });
    if provider_turn.is_some() {
        let (session, _) = input
            .policy
            .acp_sessions
            .iter()
            .find(|(_, thread)| thread == provider_thread_id)
            .ok_or(Refusal::Unported)?;
        let active = stop::plan_root_interrupt(
            DecideInput {
                state,
                command,
                policy: input.policy,
                ids: input.ids,
                now: input.now.clone(),
            },
            stop::ActiveInterrupt {
                live_session_id: session,
                supports_interrupt: true,
                next_turn_item_ordinal: next_turn_item_ordinal(state, plan),
            },
            super::ids::RunId::new(run_id),
        )
        .map_err(|_| Refusal::Unported)?;
        *plan = active;
        if hold {
            hold_stopped_thread(input, plan, &[run_id], reason)?;
        }
        return Ok(None);
    }
    if !is_live_run(run) {
        // Force stop picked this run before it settled.
        if allow_settled && !background && !is_active_run(run) && status(run) != Some("queued") {
            return Ok(None);
        }
        return Err(Refusal::Dispatch);
    }
    let attempt = active_attempt
        .and_then(|id| by_id(&state.attempts, id))
        .ok_or(Refusal::Dispatch)?;
    let has_session = |thread_id: Option<&str>| {
        thread_id
            .and_then(|id| by_id(&state.provider_threads, id))
            .is_some_and(|owner| field(owner, "providerSessionId").is_some())
    };
    // Other provider threads' work and a superseded running turn are only
    // interrupted when the runtime still holds their session.
    if (hold || background)
        && pending_background_items(state).iter().any(|item| {
            field(item, "providerTurnId")
                .and_then(|id| by_id(&state.provider_turns, id))
                .is_some_and(|turn| {
                    field(turn, "providerThreadId") != Some(provider_thread_id)
                        && has_session(field(turn, "providerThreadId"))
                })
        })
    {
        return Err(Refusal::Unported);
    }
    let superseded = turns.iter().rev().find(|turn| {
        status(turn) == Some("running")
            && state.attempts.iter().any(|attempt| {
                record_id(attempt) == field(turn, "runAttemptId")
                    && field(attempt, "runId") == Some(run_id)
            })
    });
    if superseded.is_some_and(|turn| has_session(field(turn, "providerThreadId"))) {
        return Err(Refusal::Unported);
    }

    let now = input.now.clone();
    let instance = field(run, "providerInstanceId");
    let at = At {
        run: Some(run_id),
        node: Some(root_id),
        instance,
        ..At::default()
    };
    let encoded = stop::encode_id_component(run_id);
    let request_id = format!("turn-item:run:{encoded}:signal:interrupt-request");
    let ordinal = next_turn_item_ordinal(state, &Plan::accepted());
    let item = |id: &str, parent: Option<&str>, ordinal: u64, result: bool| {
        json!({
            "id": id, "threadId": command.thread_id(), "runId": run_id, "nodeId": root_id,
            "providerThreadId": provider_thread_id, "providerTurnId": null, "nativeItemRef": null,
            "parentItemId": parent, "ordinal": ordinal,
            "status": if result { "interrupted" } else { "completed" },
            "title": if result { "Interrupted" } else { "Interrupt requested" },
            "startedAt": now, "completedAt": now, "updatedAt": now,
            "type": if result { "run_interrupt_result" } else { "run_interrupt_request" },
            "message": if result {
                "Run interrupted before provider start"
            } else {
                reason.unwrap_or(STOPPED_BY_USER)
            },
        })
    };
    let request = item(&request_id, None, ordinal, false);
    let result = item(
        &format!("turn-item:run:{encoded}:signal:interrupt-result"),
        Some(&request_id),
        ordinal + 1,
        true,
    );
    push(plan, input, "turn-item.updated", at, request);
    push(plan, input, "turn-item.updated", at, result);
    if let Some(preparation) = state.turn_items.iter().find(|item| {
        field(item, "runId") == Some(run_id)
            && field(item, "type") == Some("command_execution")
            && field(item, "input") == Some("Preparing workspace")
            && status(item) == Some("running")
    }) {
        let mut payload = preparation.clone();
        payload["status"] = json!("interrupted");
        payload["title"] = json!("Workspace preparation interrupted");
        payload["output"] = json!(reason.unwrap_or("Interrupted before provider start"));
        payload["completedAt"] = json!(now);
        payload["updatedAt"] = json!(now);
        push(plan, input, "turn-item.updated", at, payload);
    }
    for (kind, record) in [
        ("run-attempt.updated", attempt),
        ("node.updated", root),
        ("run.updated", run),
    ] {
        let mut payload = record.clone();
        payload["status"] = json!("interrupted");
        payload["completedAt"] = json!(now);
        push(plan, input, kind, at, payload);
    }

    // `stopRemainingWork`.
    let cohort = field(run, "userMessageId")
        .and_then(|id| by_id(&state.messages, id))
        .and_then(|message| message.get("delegatedCompletion"))
        .and_then(|ownership| field(ownership, "parentRunId"))
        .unwrap_or(run_id);
    if hold {
        hold_stopped_thread(input, plan, &[cohort], reason)?;
    } else if [cohort, run_id]
        .iter()
        .any(|parent| cohort_needs_disposal(state, parent))
    {
        return Err(Refusal::Unported);
    }
    // `dismissPendingSecretRequests`.
    for item in &state.turn_items {
        if field(item, "type") != Some("secret_request")
            || field(item, "runId") != Some(run_id)
            || status(item) != Some("waiting")
            || field(item, "secretStatus") != Some("pending")
        {
            continue;
        }
        let mut payload = item.clone();
        payload["status"] = json!("cancelled");
        payload["secretStatus"] = json!("cancelled");
        payload["completedAt"] = json!(now);
        payload["updatedAt"] = json!(now);
        let at = At {
            node: field(item, "nodeId"),
            ..at
        };
        push(plan, input, "turn-item.updated", at, payload);
    }
    if let Some(scope) = field(root, "checkpointScopeId") {
        plan.effects.push(checkpoint_capture(input, run_id, scope));
    }
    Ok(Some(CancelUnsettled {
        effect_kinds: ["provider-turn.start", "provider-turn.restart"]
            .into_iter()
            .map(|kind| EffectKind::parse(kind).expect("a catalogued effect type"))
            .collect(),
        reason: format!("Run {run_id} was interrupted before its provider turn started."),
    }))
}

/// `disposeStoppedCompletionCohort` returns early unless the run carries a
/// delegated completion or started app-owned tasks; disposing one is not
/// ported.
fn cohort_needs_disposal(state: &ThreadState, parent: &str) -> bool {
    by_id(&state.runs, parent).is_some_and(|run| {
        run.get("delegatedCompletion").is_some()
            || state
                .subagents
                .iter()
                .any(|task| app_owned(task) && field(task, "runId") == Some(parent))
    })
}

/// `markStoppedRun`: records that Stop reached a run, so a late tool call
/// from its agent starts nothing.
fn mark_stopped_run(
    input: &mut DecideInput<'_>,
    plan: &mut Plan,
    run: &Value,
    reason: Option<&str>,
) {
    let state = input.state;
    let (Some(run_id), Some(root), Some(provider_thread)) = (
        record_id(run),
        field(run, "rootNodeId"),
        field(run, "providerThreadId"),
    ) else {
        return;
    };
    let requested = plan.events.iter().any(|event| {
        event.kind.as_str() == "turn-item.updated"
            && field(&event.payload, "runId") == Some(run_id)
            && field(&event.payload, "type") == Some("run_interrupt_request")
    });
    if requested || stop_reached(state, run_id) {
        return;
    }
    let now = input.now.clone();
    let payload = json!({
        "id": format!("turn-item:run:{}:signal:interrupt-request", stop::encode_id_component(run_id)),
        "threadId": input.command.thread_id(), "runId": run_id, "nodeId": root,
        "providerThreadId": provider_thread, "providerTurnId": null, "nativeItemRef": null,
        "parentItemId": null, "ordinal": next_turn_item_ordinal(state, plan),
        "status": "completed", "title": "Interrupt requested",
        "startedAt": now, "completedAt": now, "updatedAt": now,
        "type": "run_interrupt_request", "message": reason.unwrap_or(STOPPED_BY_USER),
    });
    let at = At {
        run: Some(run_id),
        node: Some(root),
        instance: field(run, "providerInstanceId"),
        ..At::default()
    };
    push(plan, input, "turn-item.updated", at, payload);
}

/// `holdStoppedThread`: holds the queue, records a limit recovery, ends pull
/// request watches and closes pending link requests.
fn hold_stopped_thread(
    input: &mut DecideInput<'_>,
    plan: &mut Plan,
    cohort_run_ids: &[&str],
    reason: Option<&str>,
) -> Step<()> {
    let state = input.state;
    let command = input.command;
    let now = input.now.clone();
    let mut thread = state.thread.clone().ok_or(Refusal::Projection)?;
    let existing = thread
        .get("limitRecovery")
        .filter(|recovery| !recovery.is_null())
        .cloned();
    let mut fresh = None;
    if let Some(latest) = latest_executed_run(&state.runs)
        && let Some(failure) =
            latest_root_failure_item(latest, &state.turn_items).and_then(|item| item.get("failure"))
        && field(failure, "class") == Some("usage_limit")
        && let Some(reset_at) = field(failure, "resetAt")
        && run_state::date_parses(reset_at)
        && (existing.as_ref().and_then(|recovery| recovery.get("runId")) != latest.get("id")
            || existing
                .as_ref()
                .and_then(|recovery| recovery.get("resetAt"))
                != failure.get("resetAt"))
    {
        fresh = Some(json!({
            "runId": latest.get("id"), "resetAt": reset_at,
            "autoResume": false, "snooze": false,
        }));
    }
    let is_new = fresh.is_some();
    if let Some(mut recovery) = fresh.or(existing)
        && (is_new || recovery.get("autoResume") == Some(&Value::Bool(true)))
    {
        recovery["autoResume"] = json!(false);
        recovery["requestId"] = json!(command.command_id());
        thread["limitRecovery"] = recovery;
        thread["updatedAt"] = json!(now);
        push(
            plan,
            input,
            "thread.metadata-updated",
            At::default(),
            thread.clone(),
        );
    }
    for run in &state.runs {
        let id = record_id(run).unwrap_or_default();
        if (status(run) == Some("cancelled")
            || (status(run) == Some("failed") && run.get("restartContinuationOfRunId").is_some()))
            && state
                .pending_restart_continuations
                .iter()
                .any(|run| run == id)
        {
            mark_stopped_run(input, plan, run, reason);
        }
        if status(run) != Some("queued") {
            continue;
        }
        if field(run, "userMessageId")
            .and_then(|message| by_id(&state.messages, message))
            .is_some_and(is_buffered_notification)
        {
            // Cancels the buffered notification's queued run, which the
            // queued-run cancel port refuses for notifications.
            return Err(Refusal::Unported);
        }
        if run.get("queueHeld") == Some(&Value::Bool(true)) {
            continue;
        }
        let mut payload = run.clone();
        payload["queueHeld"] = json!(true);
        let at = At {
            run: Some(id),
            instance: field(run, "providerInstanceId"),
            ..At::default()
        };
        push(plan, input, "run.updated", at, payload);
    }
    let links = thread
        .get("pullRequests")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if links.iter().any(|link| link.get("watch").is_some()) {
        let mut payload = thread.clone();
        payload["pullRequests"] = links.iter().map(without_watch).collect();
        let at = At {
            instance: field(&thread, "providerInstanceId"),
            ..At::default()
        };
        push(plan, input, "thread.pull-request-synced", at, payload);
    }
    let mut cohort: Vec<&str> = cohort_run_ids.to_vec();
    cohort.extend(state.runs.iter().filter_map(|run| {
        run.get("delegatedCompletion")
            .and_then(|completion| completion.get("delivery"))
            .filter(|delivery| !delivery.is_null())
            .and(record_id(run))
    }));
    cohort.extend(state.subagents.iter().filter_map(|task| {
        let delivery = task
            .get("completionDelivery")
            .and_then(|delivery| field(delivery, "state"));
        (app_owned(task) && !matches!(delivery, Some("acknowledged" | "delivered" | "disposed")))
            .then(|| field(task, "runId"))
            .flatten()
    }));
    if cohort
        .iter()
        .any(|parent| cohort_needs_disposal(state, parent))
    {
        return Err(Refusal::Unported);
    }
    // `closePendingLinkRequests`.
    for item in &state.turn_items {
        if field(item, "type") != Some("link_request")
            || status(item) != Some("waiting")
            || field(item, "linkStatus") != Some("pending")
        {
            continue;
        }
        let mut payload = item.clone();
        payload["status"] = json!("cancelled");
        payload["linkStatus"] = json!("cancelled");
        payload["completedAt"] = json!(now);
        payload["updatedAt"] = json!(now);
        let at = At {
            run: field(item, "runId"),
            node: field(item, "nodeId"),
            ..At::default()
        };
        push(plan, input, "turn-item.updated", at, payload);
    }
    Ok(())
}

/// `withPullRequestWatch(link, undefined)`: the watch ends and is kept as the
/// link's `endedWatch`.
fn without_watch(link: &Value) -> Value {
    let mut rest = link.clone();
    let Some(object) = rest.as_object_mut() else {
        return rest;
    };
    let previous = object.remove("watch");
    let ended_before = object.remove("endedWatch");
    let ended = match previous {
        Some(watch) if !watch.is_null() => Some(watch),
        _ => ended_before,
    };
    if let Some(ended) = ended {
        object.insert("endedWatch".to_owned(), ended);
    }
    rest
}

/// `cancelIdleOrphans` reads each active app-owned task's child thread.
fn cancel_idle_orphans(state: &ThreadState) -> Step<()> {
    if state
        .subagents
        .iter()
        .any(|task| app_owned(task) && field(task, "childThreadId").is_some() && work_active(task))
    {
        return Err(Refusal::Unported);
    }
    Ok(())
}

/// `delegatedTasksStopEffect`.
fn delegated_tasks_stop(command: &ServerCommand, reason: Option<&str>) -> PendingEffect {
    let mut request = json!({"type": "delegated-tasks.stop"});
    if let Some(reason) = reason {
        request["reason"] = json!(reason);
    }
    PendingEffect::deterministic(
        command.command_id().clone(),
        command.thread_id().clone(),
        EffectRequest::decode(&request).expect("a catalogued effect"),
    )
}

/// The checkpoint capture an interrupted run's end queues.
fn checkpoint_capture(input: &DecideInput<'_>, run_id: &str, scope: &str) -> PendingEffect {
    PendingEffect {
        id: EffectId::new(format!("effect:checkpoint.capture:{run_id}")),
        command_id: CommandId::new(format!("command:effect:checkpoint.capture:{run_id}")),
        thread_id: input.command.thread_id().clone(),
        request: EffectRequest::decode(
            &json!({"type": "checkpoint.capture", "runId": run_id, "scopeId": scope}),
        )
        .expect("a catalogued effect"),
        available_at: None,
    }
}

/// `dispatchSubagentStop`.
fn subagent_stop(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    state.thread.as_ref().ok_or(Refusal::Projection)?;
    let run_id = command.str_field("runId").map_err(|_| Refusal::Dispatch)?;
    let subagent_id = command
        .str_field("subagentId")
        .map_err(|_| Refusal::Dispatch)?;
    let run = by_id(&state.runs, run_id);
    let subagent = by_id(&state.subagents, subagent_id);
    if let Some(task) = subagent
        && app_owned(task)
        && field(task, "childThreadId").is_some()
        && field(task, "runId") == Some(run_id)
    {
        if work_active(task) {
            // Whether the child still runs the task is read from its thread.
            return Err(Refusal::Unported);
        }
        let mut plan = Plan::accepted();
        write_app_owned_task(&mut input, &mut plan, task);
        return Ok(plan);
    }
    let Some(subagent) = subagent.filter(|subagent| {
        let reference = subagent.get("nativeTaskRef");
        field(subagent, "runId") == Some(run_id)
            && field(subagent, "origin") == Some("provider_native")
            && field(subagent, "driver") == Some("claudeAgent")
            && reference.and_then(|reference| field(reference, "strength")) == Some("strong")
            && reference.and_then(|reference| reference.get("nativeId")) != Some(&Value::Null)
    }) else {
        return Err(Refusal::Dispatch);
    };
    if !work_active(subagent) {
        return Ok(Plan::accepted());
    }
    let provider_thread = run
        .and_then(|run| field(run, "providerThreadId"))
        .and_then(|id| by_id(&state.provider_threads, id));
    let provider_turn = provider_thread.and_then(|thread| {
        state
            .provider_turns
            .iter()
            .rev()
            .find(|turn| field(turn, "providerThreadId") == record_id(thread))
    });
    let (Some(thread), Some(_)) = (provider_thread, provider_turn) else {
        return Err(Refusal::Dispatch);
    };
    if field(thread, "providerSessionId").is_none()
        || thread.get("driver") != subagent.get("driver")
        || thread.get("providerInstanceId") != subagent.get("providerInstanceId")
    {
        return Err(Refusal::Dispatch);
    }
    // Queues a `provider-turn.interrupt` for the live session, which only a
    // provider runtime can carry out.
    Err(Refusal::Unported)
}

/// `writeAppOwnedTask`, for a task Stop leaves as it is.
fn write_app_owned_task(input: &mut DecideInput<'_>, plan: &mut Plan, task: &Value) {
    let state = input.state;
    let now = input.now.clone();
    let task_id = record_id(task).unwrap_or_default();
    let at = At {
        node: Some(task_id),
        ..At::default()
    };
    let with_status = |record: &Value| {
        let mut payload = record.clone();
        payload["status"] = task.get("status").cloned().unwrap_or(Value::Null);
        match task.get("completedAt") {
            Some(completed) => payload["completedAt"] = completed.clone(),
            None => {
                if let Some(object) = payload.as_object_mut() {
                    object.remove("completedAt");
                }
            }
        }
        payload
    };
    push(plan, input, "subagent.updated", at, task.clone());
    if let Some(node) = by_id(&state.nodes, task_id).filter(|node| kept_leaf(state, node)) {
        push(plan, input, "node.updated", at, with_status(node));
    }
    for item in &state.turn_items {
        if field(item, "type") != Some("subagent")
            || item.get("runId") != task.get("runId")
            || field(item, "subagentId") != Some(task_id)
        {
            continue;
        }
        let mut payload = with_status(item);
        payload["updatedAt"] = json!(now);
        push(plan, input, "turn-item.updated", at, payload);
    }
}

/// The `omitSettledLeafNodes` read keeps every node but a settled tool or
/// text leaf of a run that is no longer live or queued.
fn kept_leaf(state: &ThreadState, node: &Value) -> bool {
    let settled_leaf = matches!(
        field(node, "kind"),
        Some("tool_call" | "assistant_message" | "reasoning")
    ) && matches!(
        status(node),
        Some("completed" | "interrupted" | "failed" | "cancelled" | "rolled_back")
    );
    let Some(run) = field(node, "runId") else {
        return true;
    };
    !settled_leaf
        || by_id(&state.runs, run).is_some_and(|run| {
            matches!(
                status(run),
                Some("preparing" | "queued" | "starting" | "running" | "waiting")
            )
        })
}

/// `dispatchInterruptUnresponsive`: flags a Stop the provider has not
/// answered, so the client can offer Force stop.
fn interrupt_unresponsive(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    state.thread.as_ref().ok_or(Refusal::Dispatch)?;
    let turn_id = command
        .str_field("providerTurnId")
        .map_err(|_| Refusal::Dispatch)?;
    let mut plan = Plan::accepted();
    let Some(run) = by_id(&state.provider_turns, turn_id).and_then(|turn| {
        state
            .runs
            .iter()
            .find(|run| run.get("activeAttemptId") == turn.get("runAttemptId"))
    }) else {
        return Ok(plan);
    };
    let run_id = record_id(run).unwrap_or_default();
    let signals: Vec<&Value> = state
        .turn_items
        .iter()
        .filter(|item| {
            matches!(
                field(item, "type"),
                Some("run_interrupt_request" | "run_interrupt_result")
            ) && matches!(status(item), Some("completed" | "interrupted"))
                && field(item, "runId") == Some(run_id)
        })
        .collect();
    if signals
        .iter()
        .any(|item| field(item, "type") == Some("run_interrupt_result"))
    {
        return Ok(plan);
    }
    let Some(request) = signals
        .iter()
        .find(|item| field(item, "type") == Some("run_interrupt_request"))
        .filter(|request| request.get("unresponsiveAt").is_none())
    else {
        return Ok(plan);
    };
    let now = input.now.clone();
    let mut payload = (*request).clone();
    payload["unresponsiveAt"] = json!(now);
    payload["updatedAt"] = json!(now);
    let at = At {
        run: Some(run_id),
        node: field(request, "nodeId"),
        instance: field(run, "providerInstanceId"),
        ..At::default()
    };
    push(&mut plan, &mut input, "turn-item.updated", at, payload);
    Ok(plan)
}

/// `dispatchBackgroundWorkSettle`, for work whose run already settled and
/// whose sessions are gone.
fn background_work_settle(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    state.thread.as_ref().ok_or(Refusal::Projection)?;
    if let Some(stopped) = command.field("subagent") {
        let subagent = field(stopped, "id").and_then(|id| by_id(&state.subagents, id));
        let started_late = |subagent: &Value| {
            let started = field(subagent, "startedAt").and_then(epoch_ms);
            let stopped = field(stopped, "stoppedAt").and_then(epoch_ms);
            matches!((started, stopped), (Some(started), Some(stopped)) if started > stopped)
        };
        return match subagent {
            Some(subagent)
                if field(subagent, "origin") == Some("provider_native")
                    && work_active(subagent)
                    && !started_late(subagent) =>
            {
                // `endOrphanedNativeSubagent` and the child thread's turns.
                Err(Refusal::Unported)
            }
            _ => Ok(Plan::accepted()),
        };
    }
    let turn_id = command
        .str_field("providerTurnId")
        .map_err(|_| Refusal::Dispatch)?;
    let stopped_thread = command
        .str_field("providerThreadId")
        .map_err(|_| Refusal::Dispatch)?;
    let mut plan = Plan::accepted();
    let Some(attempt) = by_id(&state.provider_turns, turn_id)
        .and_then(|turn| field(turn, "runAttemptId"))
        .and_then(|id| by_id(&state.attempts, id))
    else {
        return Ok(plan);
    };
    let Some(stopped) = field(attempt, "runId").and_then(|id| by_id(&state.runs, id)) else {
        return Ok(plan);
    };
    if is_live_run(stopped) && field(stopped, "activeAttemptId") != record_id(attempt) {
        return Ok(plan);
    }
    if status(stopped) == Some("running") {
        // `settleInterruptedRun` cascades the run's subagents and result.
        return Err(Refusal::Unported);
    }
    if state
        .runs
        .iter()
        .any(|run| record_id(run) != record_id(stopped) && is_live_run(run))
    {
        return Ok(plan);
    }
    let through = stopped.get("ordinal").and_then(Value::as_f64);
    let has_session = |thread_id: &str| {
        by_id(&state.provider_threads, thread_id)
            .is_some_and(|thread| field(thread, "providerSessionId").is_some())
    };
    let now = input.now.clone();
    for item in pending_background_items(state) {
        let run = field(item, "runId").and_then(|id| by_id(&state.runs, id));
        let ordinal = run.and_then(|run| run.get("ordinal").and_then(Value::as_f64));
        if matches!((ordinal, through), (Some(ordinal), Some(through)) if ordinal > through) {
            continue;
        }
        if let Some(owner) = field(item, "providerThreadId")
            && owner != stopped_thread
            && has_session(owner)
        {
            // Whether that session still runs the work is the runtime's answer.
            return Err(Refusal::Unported);
        }
        if field(item, "type") == Some("subagent") {
            // `endNativeSubagentTrees` reads the subagent's own thread.
            return Err(Refusal::Unported);
        }
        let mut payload = item.clone();
        payload["status"] = json!("interrupted");
        payload["completedAt"] = json!(now);
        payload["updatedAt"] = json!(now);
        let at = At {
            run: field(item, "runId"),
            node: field(item, "nodeId"),
            instance: run.and_then(|run| field(run, "providerInstanceId")),
            ..At::default()
        };
        push(&mut plan, &mut input, "turn-item.updated", at, payload);
    }
    for thread in &state.provider_threads {
        if thread
            .get("pendingBackgroundTasks")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            continue;
        }
        if field(thread, "providerSessionId").is_some() {
            // The stopped thread's session is probed for surviving work, and
            // another thread's session is skipped while it lives.
            return Err(Refusal::Unported);
        }
        let last = thread.get("lastRunOrdinal").and_then(Value::as_f64);
        let idle = status(thread) == Some("active")
            && matches!((last, through), (Some(last), Some(through)) if last <= through);
        let mut payload = thread.clone();
        if idle {
            payload["status"] = json!("idle");
        }
        payload["pendingBackgroundTasks"] = json!([]);
        payload["updatedAt"] = json!(now);
        let at = At {
            driver: field(thread, "driver"),
            instance: field(thread, "providerInstanceId"),
            ..At::default()
        };
        push(
            &mut plan,
            &mut input,
            "provider-thread.updated",
            at,
            payload,
        );
    }
    Ok(plan)
}

/// `dispatchRunOutputSubmit`.
fn run_output_submit(mut input: DecideInput<'_>) -> Step<Plan> {
    let state = input.state;
    let command = input.command;
    state.thread.as_ref().ok_or(Refusal::Dispatch)?;
    let run_id = command.str_field("runId").map_err(|_| Refusal::Dispatch)?;
    let run = by_id(&state.runs, run_id)
        .filter(|run| run.get("outputSchema").is_some())
        .ok_or(Refusal::Dispatch)?;
    let owes = status(run) == Some("completed") && run.get("output").is_none();
    if (!is_active_run(run) && !owes) || stop_reached(state, run_id) {
        return Err(Refusal::Dispatch);
    }
    let now = input.now.clone();
    let value = command.body().get("value").cloned().unwrap_or(Value::Null);
    let at = At {
        run: Some(run_id),
        node: field(run, "rootNodeId"),
        instance: field(run, "providerInstanceId"),
        ..At::default()
    };
    let mut plan = Plan::accepted();
    push(
        &mut plan,
        &mut input,
        "run.output-submitted",
        at,
        json!({"runId": run_id, "output": {"value": value, "submittedAt": now}}),
    );
    Ok(plan)
}
