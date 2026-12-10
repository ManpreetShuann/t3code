//! The `delegated_task.*` commands, keyed on `parentThreadId`.
//!
//! Ported from `Orchestrator.ts`: `dispatchDelegatedTaskRequest` (its parent
//! checks), `dispatchRemoteDelegatedTaskRequest`, `.Start`, `.Stop` and
//! `.Complete` (with `emitRemoteStopOwed`), `dispatchDelegatedTaskWakePolicy`
//! and `dispatchDelegatedTaskCompletionDeliveryResolution`, with their helpers
//! `planDelegatedCompletionDelivery`, `delegatedCompletionPlanEvents`,
//! `delegatedCompletionWakeDetail`, `queuedRunCancellationEvents` and
//! `subagentThreadTitle`. Every event lands on the parent thread.
//!
//! A local request starts a turn in a new child thread, and a committed wake
//! is offered to the provider continuation service
//! (`offerDelegatedCompletionDeliveries`); neither runs here, so both are
//! refused as unported, which leaves nothing recorded.
//!
//! `thread.created.record` and the four `*_request.record` commands are routed
//! here too and decided in `request_records.rs`.

use serde_json::{Value, json};

use super::command::ServerCommand;
use super::decide_run::run_state::{
    At, by_id, is_active_run, is_live_run, latest_executed_run, next_turn_item_ordinal, push,
    status, stop_reached,
};
use super::decide_run::stop::encode_id_component;
use super::decider::DecideInput;
use super::errors::Rejection;
use super::fork::provider_turn_for_run;
use super::ids::{ProviderInstanceId, RunId};
use super::plan::{Decided, Plan};
use super::provider_registry::LookupError;
use super::request_records;
use super::state::{ThreadState, field, record_id};
use crate::services::provider_instances::Availability;

/// The commands this slice decides, as `dispatch.rs` routes them.
pub const OWNED_COMMANDS: &[&str] = &[
    "delegated_task.completion-delivery.acknowledge",
    "delegated_task.completion-delivery.dispose",
    "delegated_task.remote.complete",
    "delegated_task.remote.request",
    "delegated_task.remote.start",
    "delegated_task.remote.stop",
    "delegated_task.request",
    "delegated_task.wake-policy",
    "thread.created.record",
    "secret_request.record",
    "feedback_request.record",
    "handoff_request.record",
    "link_request.record",
];

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    Some(match input.command.type_tag() {
        "delegated_task.request" => request(input),
        "delegated_task.remote.request" => remote_request(input),
        "delegated_task.remote.start" => remote_start(input),
        "delegated_task.remote.stop" => remote_stop(input),
        "delegated_task.remote.complete" => remote_complete(input),
        "delegated_task.wake-policy" => wake_policy(input),
        "delegated_task.completion-delivery.acknowledge"
        | "delegated_task.completion-delivery.dispose" => delivery_resolution(input),
        "thread.created.record" => request_records::created_thread_record(input),
        "secret_request.record" => request_records::secret_request_record(input),
        "feedback_request.record" => request_records::feedback_request_record(input),
        "handoff_request.record" => request_records::handoff_request_record(input),
        "link_request.record" => request_records::link_request_record(input),
        _ => return None,
    })
}

fn refused(command: &ServerCommand, cause: impl Into<String>) -> Rejection {
    invalid(command).caused(cause)
}

fn invalid(command: &ServerCommand) -> Rejection {
    Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    }
}

fn unported(command: &ServerCommand) -> Rejection {
    Rejection::unported(command.command_id(), command.type_tag())
}

/// `getThreadRecords` on a parent with no projection.
fn parent_thread<'a>(
    state: &'a ThreadState,
    command: &ServerCommand,
) -> Result<&'a Value, Rejection> {
    state.thread.as_ref().ok_or_else(|| {
        let thread_id = command.thread_id();
        Rejection::Projection {
            thread_id: thread_id.clone(),
        }
        .caused(format!(
            "No orchestration projection exists for thread {thread_id}."
        ))
    })
}

/// A JavaScript `value !== null` on a schema field, which an absent key passes.
fn not_null(record: &Value, name: &str) -> bool {
    record.get(name) != Some(&Value::Null)
}

fn str_field<'a>(command: &'a ServerCommand, name: &str) -> Result<&'a str, Rejection> {
    command.str_field(name).map_err(|_| invalid(command))
}

fn delivery_state(task: &Value) -> Option<&str> {
    task.pointer("/completionDelivery/state")
        .and_then(Value::as_str)
}

/// `isTerminalDelegatedTaskStatus`.
fn terminal_task(task: &Value) -> bool {
    matches!(
        status(task),
        Some("completed" | "failed" | "cancelled" | "interrupted")
    )
}

fn app_owned(task: &Value) -> bool {
    field(task, "origin") == Some("app_owned")
}

fn task_node_id(command: &ServerCommand) -> String {
    format!(
        "node:delegated-task:{}",
        encode_id_component(command.command_id().as_str())
    )
}

fn task_turn_item_id(command: &ServerCommand) -> String {
    format!(
        "turn-item:delegated-task:{}",
        encode_id_component(command.command_id().as_str())
    )
}

/// `with(record, [(key, value)])`: `{ ...record, key: value }`.
fn with(record: &Value, entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let mut object = record.as_object().cloned().unwrap_or_default();
    for (key, value) in entries {
        object.insert(key.to_owned(), value);
    }
    Value::Object(object)
}

/// JavaScript's `\s`, which `String.prototype.trim` strips.
pub(crate) fn js_space(ch: char) -> bool {
    matches!(ch,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `subagentThreadTitle` (`provider-core/server/subagentProjection.ts`):
/// lengths are UTF-16 units and the cut falls between grapheme clusters.
pub fn subagent_thread_title(
    parent_title: &str,
    title: Option<&str>,
    prompt: &str,
    ordinal: usize,
) -> String {
    let trimmed = |value: &str| {
        let value = value.trim_matches(js_space);
        (!value.is_empty()).then(|| value.to_owned())
    };
    let Some(detail) = title.and_then(trimmed).or_else(|| trimmed(prompt)) else {
        return format!("{parent_title} subagent {ordinal}");
    };
    let units: Vec<u16> = detail.encode_utf16().collect();
    if units.len() <= 72 {
        return detail;
    }
    let mut end = 0;
    while end < units.len() {
        let next = crate::services::orchestration::snippet::cluster_end(&units, end, units.len());
        if next > 69 {
            break;
        }
        end = next;
    }
    format!("{}...", String::from_utf16_lossy(&units[..end]))
}

/// `followUpOwnerRun` (`CommandPolicy.ts`): the latest active run by ordinal,
/// else the last that ran.
fn follow_up_owner_run(runs: &[Value]) -> Option<&Value> {
    let ordinal = |run: &Value| {
        run.get("ordinal")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NAN)
    };
    runs.iter()
        .filter(|run| is_active_run(run))
        .fold(None, |best: Option<&Value>, run| match best {
            Some(best) if !(ordinal(run) > ordinal(best)) => Some(best),
            _ => Some(run),
        })
        .or_else(|| latest_executed_run(runs))
}

/// `backgroundSubagentOutlivesRun` reads the thread shell's pending background
/// tasks, which this server does not derive. Where the shell could list a
/// native subagent for the run, the request would go on to start a child, so
/// this answers whether that is possible rather than whether it holds.
fn background_subagent_may_outlive(state: &ThreadState, run: &Value) -> bool {
    let Some(thread) = state.thread.as_ref() else {
        return false;
    };
    let instance = run.get("providerInstanceId");
    thread.get("archivedAt").is_none_or(Value::is_null)
        && !state.runs.iter().any(is_active_run)
        && latest_executed_run(&state.runs).and_then(record_id) == record_id(run)
        && (state.provider_threads.iter().any(|provider| {
            provider
                .get("pendingBackgroundTasks")
                .and_then(Value::as_array)
                .is_some_and(|tasks| {
                    tasks.iter().any(|task| {
                        field(task, "kind") == Some("subagent")
                            && task.get("providerInstanceId") == instance
                    })
                })
        }) || super::decide_run::run_state::pending_background_items(state)
            .iter()
            .any(|item| field(item, "type") == Some("subagent")))
}

/// `dispatchDelegatedTaskRequest` up to the point where it creates the child
/// thread and dispatches the task into it, which needs a provider runtime.
fn request(input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    parent_thread(state, command)?;
    let run_id = str_field(command, "parentRunId")?;
    let node_id = str_field(command, "parentNodeId")?;
    let run = match by_id(&state.runs, run_id) {
        Some(run) if is_active_run(run) => run,
        Some(run) if background_subagent_may_outlive(state, run) => {
            return Err(unported(command));
        }
        _ => {
            return Err(refused(
                command,
                format!("Parent run {run_id} is not active."),
            ));
        }
    };
    let parent_run_id = record_id(run).unwrap_or_default();
    if stop_reached(state, parent_run_id) {
        return Err(refused(
            command,
            format!("Parent run {run_id} is stopping."),
        ));
    }
    let node = by_id(&state.nodes, node_id);
    if node.is_none_or(|node| field(node, "runId") != Some(parent_run_id))
        || run.get("rootNodeId") == Some(&Value::Null)
    {
        return Err(refused(
            command,
            format!("Parent node {node_id} is not part of active run {parent_run_id}."),
        ));
    }
    let instance_id = command
        .field("modelSelection")
        .and_then(|selection| field(selection, "instanceId"))
        .ok_or_else(|| invalid(command))?;
    match input.policy.provider_instances.get(instance_id) {
        Some(instance)
            if matches!(
                instance.availability,
                Availability::Live { .. } | Availability::NeedsSecrets
            ) =>
        {
            Err(unported(command))
        }
        _ => {
            let instance_id = ProviderInstanceId::new(instance_id);
            let message = LookupError {
                instance_id: instance_id.clone(),
            }
            .message();
            Err(Rejection::ProviderAdapter {
                command_id: command.command_id().clone(),
                provider_instance_id: instance_id,
            }
            .caused(message))
        }
    }
}

/// `dispatchRemoteDelegatedTaskRequest`.
fn remote_request(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread = parent_thread(state, command)?;
    let run_id = str_field(command, "parentRunId")?;
    let parent_node_id = str_field(command, "parentNodeId")?;
    let task = str_field(command, "task")?;
    let title = command
        .opt_str_field("title")
        .map_err(|_| invalid(command))?;
    let driver = str_field(command, "driver")?;
    let selection = command
        .field("modelSelection")
        .ok_or_else(|| invalid(command))?;
    let instance = field(selection, "instanceId").ok_or_else(|| invalid(command))?;
    let remote_child = command
        .object_field("remoteChild")
        .map_err(|_| invalid(command))?;
    let follows_up = state.subagents.iter().any(|task| {
        not_null(task, "result")
            && task.pointer("/remoteChild/environmentId") == remote_child.get("environmentId")
            && task.pointer("/remoteChild/threadId") == remote_child.get("threadId")
    });
    let run = by_id(&state.runs, run_id).filter(|run| {
        let bound = if follows_up {
            follow_up_owner_run(&state.runs).and_then(record_id) == record_id(run)
        } else {
            is_active_run(run)
        };
        bound && run.get("rootNodeId") != Some(&Value::Null)
    });
    let Some(run) = run else {
        return Err(refused(
            command,
            format!("Parent run {run_id} is not active."),
        ));
    };
    if stop_reached(state, record_id(run).unwrap_or_default()) {
        return Err(refused(
            command,
            format!("Parent run {run_id} is stopping."),
        ));
    }
    let now = json!(input.now);
    let node_id = task_node_id(command);
    let turn_item_id = task_turn_item_id(command);
    let task_title = subagent_thread_title(
        field(thread, "title").unwrap_or("undefined"),
        title,
        task,
        state.subagents.len() + 1,
    );
    let status = if command.field("queued") == Some(&Value::Bool(true)) {
        "pending"
    } else {
        "running"
    };
    let run_value = run.get("id").cloned().unwrap_or(Value::Null);
    let root = run.get("rootNodeId").cloned().unwrap_or(Value::Null);
    let at = At {
        run: record_id(run),
        node: Some(&node_id),
        driver: Some(driver),
        instance: Some(instance),
    };
    let mut plan = Plan::accepted();
    push(
        &mut plan,
        &mut input,
        "node.updated",
        at,
        json!({
            "id": node_id, "threadId": command.thread_id(), "runId": run_value,
            "parentNodeId": parent_node_id, "rootNodeId": root, "kind": "subagent",
            "status": status, "countsForRun": false, "providerThreadId": null,
            "providerTurnId": null, "nativeItemRef": null, "runtimeRequestId": null,
            "checkpointScopeId": null, "startedAt": now, "completedAt": null,
        }),
    );
    let mut subagent = json!({
        "id": node_id, "threadId": command.thread_id(), "runId": run_value,
        "parentNodeId": parent_node_id, "origin": "app_owned", "createdBy": "agent",
        "driver": driver, "providerInstanceId": instance, "providerThreadId": null,
        "childThreadId": null, "remoteChild": remote_child, "nativeTaskRef": null,
        "prompt": task, "title": title, "model": selection.get("model").cloned().unwrap_or(Value::Null),
        "modelSelection": selection,
        "status": status, "result": null, "startedAt": now, "completedAt": null, "updatedAt": now,
    });
    if let Some(wake) = command.field("completionWake") {
        subagent["completionWake"] = wake.clone();
    }
    push(&mut plan, &mut input, "subagent.updated", at, subagent);
    let ordinal = next_turn_item_ordinal(state, &plan);
    push(
        &mut plan,
        &mut input,
        "turn-item.updated",
        at,
        json!({
            "id": turn_item_id, "threadId": command.thread_id(), "runId": run_value,
            "nodeId": node_id,
            "providerThreadId": run.get("providerThreadId").cloned().unwrap_or(Value::Null),
            "providerTurnId": provider_turn_for_run(state, run)
                .and_then(|turn| turn.get("id").cloned())
                .unwrap_or(Value::Null),
            "nativeItemRef": null, "parentItemId": null, "ordinal": ordinal,
            "status": status, "title": title.map_or(task_title, str::to_owned),
            "startedAt": now, "completedAt": null, "updatedAt": now, "type": "subagent",
            "subagentId": node_id, "origin": "app_owned", "driver": driver,
            "providerInstanceId": instance, "childThreadId": null, "remoteChild": remote_child,
            "prompt": task, "result": null,
        }),
    );
    Ok(plan)
}

/// The task's node and subagent turn item, written with `status` and `extra`.
fn write_node_and_item(
    plan: &mut Plan,
    input: &mut DecideInput<'_>,
    task: &Value,
    node: Value,
    item: Value,
) {
    let state = input.state;
    let task_id = record_id(task).unwrap_or_default();
    let driver = field(task, "driver");
    if let Some(found) = by_id(&state.nodes, task_id) {
        let at = At {
            run: field(found, "runId"),
            node: record_id(found),
            driver,
            instance: None,
        };
        push(
            plan,
            input,
            "node.updated",
            at,
            with(found, as_entries(node)),
        );
    }
    if let Some(found) = state.turn_items.iter().find(|candidate| {
        field(candidate, "type") == Some("subagent")
            && field(candidate, "subagentId") == Some(task_id)
    }) {
        let at = At {
            run: field(found, "runId"),
            node: field(found, "nodeId"),
            driver,
            instance: None,
        };
        push(
            plan,
            input,
            "turn-item.updated",
            at,
            with(found, as_entries(item)),
        );
    }
}

fn as_entries(patch: Value) -> Vec<(&'static str, Value)> {
    const KEYS: &[&str] = &["status", "result", "completedAt", "updatedAt"];
    let patch = patch.as_object().cloned().unwrap_or_default();
    KEYS.iter()
        .filter_map(|key| patch.get(*key).map(|value| (*key, value.clone())))
        .collect()
}

/// A task's own `subagent.updated`, stamped as the original stamps it.
fn emit_task(plan: &mut Plan, input: &mut DecideInput<'_>, task: Value, with_instance: bool) {
    let run = field(&task, "runId").map(str::to_owned);
    let node = record_id(&task).map(str::to_owned);
    let driver = field(&task, "driver").map(str::to_owned);
    let instance = field(&task, "providerInstanceId")
        .filter(|_| with_instance)
        .map(str::to_owned);
    let at = At {
        run: run.as_deref(),
        node: node.as_deref(),
        driver: driver.as_deref(),
        instance: instance.as_deref(),
    };
    push(plan, input, "subagent.updated", at, task);
}

/// `dispatchRemoteDelegatedTaskStart`.
fn remote_start(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    parent_thread(state, command)?;
    let task_id = str_field(command, "taskId")?;
    let Some(task) = state.subagents.iter().find(|candidate| {
        record_id(candidate) == Some(task_id)
            && app_owned(candidate)
            && candidate.get("remoteChild").is_some()
            && status(candidate) == Some("pending")
            && candidate.get("result") == Some(&Value::Null)
    }) else {
        return Err(refused(
            command,
            format!(
                "Delegated task {task_id} is not a pending remote task of thread {}.",
                command.thread_id()
            ),
        ));
    };
    let now = json!(input.now);
    let mut plan = Plan::accepted();
    emit_task(
        &mut plan,
        &mut input,
        with(
            task,
            [("status", json!("running")), ("updatedAt", now.clone())],
        ),
        false,
    );
    write_node_and_item(
        &mut plan,
        &mut input,
        task,
        json!({"status": "running"}),
        json!({"status": "running", "updatedAt": now}),
    );
    Ok(plan)
}

/// `emitRemoteStopOwed`.
fn remote_stop_owed(input: &mut DecideInput<'_>, plan: &mut Plan, task: &Value) {
    let remote = task.get("remoteChild").cloned().unwrap_or(Value::Null);
    let count = remote.get("stopCount").and_then(Value::as_u64).unwrap_or(0);
    let remote = with(
        &remote,
        [
            ("stoppedThere", json!(false)),
            ("stopCount", json!(count + 1)),
        ],
    );
    let now = json!(input.now);
    emit_task(
        plan,
        input,
        with(task, [("remoteChild", remote), ("updatedAt", now)]),
        false,
    );
}

/// `dispatchRemoteDelegatedTaskStop`.
fn remote_stop(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    parent_thread(state, command)?;
    let task_id = str_field(command, "taskId")?;
    let Some(task) = state.subagents.iter().find(|candidate| {
        record_id(candidate) == Some(task_id)
            && app_owned(candidate)
            && candidate.get("remoteChild").is_some()
            && not_null(candidate, "result")
    }) else {
        return Err(refused(
            command,
            format!(
                "Delegated task {task_id} is not a finished remote task of thread {}.",
                command.thread_id()
            ),
        ));
    };
    let mut plan = Plan::accepted();
    remote_stop_owed(&mut input, &mut plan, task);
    Ok(plan)
}

/// `omitSettledSubagents: { except }`: an ended task whose completion was
/// acknowledged, delivered or disposed is skipped unless its run is active.
fn unsettled_subagents<'a>(state: &'a ThreadState, except: &str) -> Vec<&'a Value> {
    let settled = |task: &Value| {
        terminal_task(task)
            && matches!(
                delivery_state(task),
                Some("acknowledged" | "delivered" | "disposed")
            )
            && !state.runs.iter().any(|run| {
                record_id(run).is_some()
                    && record_id(run) == field(task, "runId")
                    && matches!(
                        status(run),
                        Some("preparing" | "queued" | "starting" | "running" | "waiting")
                    )
            })
    };
    state
        .subagents
        .iter()
        .filter(|task| record_id(task) == Some(except) || !settled(task))
        .collect()
}

/// The parent records `planDelegatedCompletionDelivery` reads.
struct Records<'a> {
    thread: &'a Value,
    runs: &'a [Value],
    messages: Vec<&'a Value>,
    subagents: Vec<&'a Value>,
}

impl<'a> Records<'a> {
    fn new(state: &'a ThreadState, thread: &'a Value, user_messages: bool) -> Self {
        Self {
            thread,
            runs: &state.runs,
            messages: state
                .messages
                .iter()
                .filter(|message| !user_messages || field(message, "role") == Some("user"))
                .collect(),
            subagents: state.subagents.iter().collect(),
        }
    }

    /// `completionDeliveryMessage`.
    fn message(&self, delivery: Option<&Value>) -> Option<&'a Value> {
        let id = delivery?.get("messageId")?;
        self.messages
            .iter()
            .copied()
            .find(|message| message.get("id") == Some(id))
    }

    /// `completionDeliveryRun`.
    fn run(&self, delivery: Option<&Value>) -> Option<&'a Value> {
        let message_run = self
            .message(delivery)
            .and_then(|message| message.get("runId"));
        self.runs
            .iter()
            .find(|run| message_run.is_some() && run.get("id") == message_run)
    }
}

/// What `planDelegatedCompletionDelivery` answers.
struct DeliveryPlan {
    task: Value,
    parent_run: Option<Value>,
    message: Option<Value>,
}

impl DeliveryPlan {
    fn task(task: Value) -> Self {
        Self {
            task,
            parent_run: None,
            message: None,
        }
    }
}

fn claimed(task: &Value, state: &str) -> Value {
    with(
        task,
        [(
            "completionDelivery",
            json!({"state": state, "observedByRunId": null}),
        )],
    )
}

fn id_list(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `Array.from(new Set([...ids, id]))`.
fn with_id(ids: &[Value], id: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for candidate in ids.iter().chain([id]) {
        if !out.contains(candidate) {
            out.push(candidate.clone());
        }
    }
    out
}

/// `DELEGATED_RESULT_INLINE_BYTES`.
const RESULT_INLINE_BYTES: usize = 16_000;

/// `delegatedCompletionWakeDetail`.
fn wake_detail(task_ids: &[Value], tasks: &[&Value]) -> String {
    let mut remaining = RESULT_INLINE_BYTES;
    task_ids
        .iter()
        .map(|id| {
            let id_text = id.as_str().unwrap_or("undefined");
            let task = tasks.iter().find(|task| task.get("id") == Some(id));
            let present = |name: &str| {
                task.and_then(|task| task.get(name))
                    .filter(|value| !value.is_null())
            };
            let thread = present("childThreadId")
                .map(|child| format!(" in child thread {}", child.as_str().unwrap_or_default()))
                .unwrap_or_default();
            let title = present("title")
                .map(|title| format!(" ({})", title.as_str().unwrap_or_default()))
                .unwrap_or_default();
            let state = match task {
                None => " reached a terminal state".to_owned(),
                Some(task) => format!(" [{}]", status(task).unwrap_or("undefined")),
            };
            let label = format!("Delegated task {id_text}{title}{thread}{state}");
            if let Some(result) = present("result") {
                let detail = format!("{label}:\n{}", result.as_str().unwrap_or_default());
                if detail.len() <= remaining {
                    remaining -= detail.len();
                    return detail;
                }
            }
            format!("{label}. Use task_status with taskId {id_text} to read the result.")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `planDelegatedCompletionDelivery`.
fn plan_delivery(
    input: &mut DecideInput<'_>,
    records: &Records<'_>,
    parent_run: Option<&Value>,
    task: &Value,
    updated: Value,
) -> DeliveryPlan {
    if matches!(
        delivery_state(&updated),
        Some("acknowledged" | "delivered" | "disposed")
    ) {
        return DeliveryPlan::task(updated);
    }
    let cohort = parent_run
        .and_then(|run| run.get("delegatedCompletion"))
        .filter(|cohort| !cohort.is_null());
    let Some(parent_run) = parent_run.filter(|_| {
        !not_null(records.thread, "archivedAt")
            && !not_null(records.thread, "deletedAt")
            && cohort.is_none_or(|cohort| field(cohort, "disposition") == Some("open"))
    }) else {
        return DeliveryPlan::task(claimed(&updated, "disposed"));
    };
    if field(task, "completionWake").unwrap_or("settled_only") == "settled_only"
        && is_live_run(parent_run)
    {
        return DeliveryPlan::task(updated);
    }
    let task_id = task.get("id").cloned().unwrap_or(Value::Null);
    let delivery = cohort
        .and_then(|cohort| cohort.get("delivery"))
        .filter(|delivery| !delivery.is_null());
    if let Some(delivery) = delivery {
        let delivery_run = records.run(Some(delivery));
        if delivery_run.is_some_and(|run| {
            status(run) == Some("queued") && run.get("userMessageId") == delivery.get("messageId")
        }) {
            let task_ids = with_id(&id_list(delivery.get("taskIds")), &task_id);
            let next = with(
                cohort.unwrap_or(&Value::Null),
                [("delivery", with(delivery, [("taskIds", json!(task_ids))]))],
            );
            let tasks: Vec<&Value> = records
                .subagents
                .iter()
                .map(|candidate| {
                    if candidate.get("id") == updated.get("id") {
                        &updated
                    } else {
                        *candidate
                    }
                })
                .collect();
            let message = records.message(Some(delivery)).map(|message| {
                with(
                    message,
                    [
                        ("text", json!(wake_detail(&task_ids, &tasks))),
                        (
                            "delegatedCompletion",
                            json!({
                                "parentRunId": parent_run.get("id"),
                                "generation": delivery.get("generation"),
                                "taskIds": task_ids,
                            }),
                        ),
                        ("updatedAt", json!(input.now)),
                    ],
                )
            });
            return DeliveryPlan {
                task: claimed(&updated, "claimed"),
                parent_run: Some(with(parent_run, [("delegatedCompletion", next)])),
                message,
            };
        }
        if delivery_run.is_some() {
            // The terminal-run listener reserves successor wakes.
            return DeliveryPlan::task(claimed(&updated, "pending"));
        }
        let task_ids = with_id(&id_list(delivery.get("taskIds")), &task_id);
        let next = with(
            cohort.unwrap_or(&Value::Null),
            [("delivery", with(delivery, [("taskIds", json!(task_ids))]))],
        );
        return DeliveryPlan {
            task: claimed(&updated, "claimed"),
            parent_run: Some(with(parent_run, [("delegatedCompletion", next)])),
            message: None,
        };
    }
    let generation = cohort
        .and_then(|cohort| cohort.get("nextGeneration"))
        .and_then(Value::as_i64)
        .unwrap_or(1);
    let message_id = format!(
        "message:thread:{}:ordinal:{}:{}",
        encode_id_component(field(parent_run, "threadId").unwrap_or("undefined")),
        input.state.messages.len() + 1,
        input.ids.next_id()
    );
    let next = with(
        cohort.unwrap_or(&Value::Null),
        [
            ("disposition", json!("open")),
            ("nextGeneration", json!(generation + 1)),
            (
                "delivery",
                json!({"generation": generation, "messageId": message_id, "taskIds": [task_id]}),
            ),
        ],
    );
    DeliveryPlan {
        task: claimed(&updated, "claimed"),
        parent_run: Some(with(parent_run, [("delegatedCompletion", next)])),
        message: None,
    }
}

/// `delegatedCompletionPlanEvents`.
fn delivery_events(
    input: &mut DecideInput<'_>,
    plan: &mut Plan,
    delivery: &DeliveryPlan,
    thread_instance: Option<&str>,
) {
    let run_instance = delivery
        .parent_run
        .as_ref()
        .and_then(|run| field(run, "providerInstanceId"));
    if let Some(run) = &delivery.parent_run {
        let at = At {
            run: record_id(run),
            node: field(run, "rootNodeId"),
            driver: None,
            instance: field(run, "providerInstanceId"),
        };
        push(plan, input, "run.updated", at, run.clone());
    }
    if let Some(message) = &delivery.message {
        let at = At {
            run: field(message, "runId"),
            node: field(message, "nodeId"),
            driver: None,
            instance: run_instance.or(thread_instance),
        };
        push(plan, input, "message.updated", at, message.clone());
    }
}

fn delivered_run(plan: &mut Plan, delivery: &DeliveryPlan) {
    plan.update_delegated_completion_only_run_id = delivery
        .parent_run
        .as_ref()
        .and_then(record_id)
        .map(RunId::new);
}

/// `dispatchRemoteDelegatedTaskComplete`.
fn remote_complete(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread = parent_thread(state, command)?;
    let task_id = str_field(command, "taskId")?;
    let subagents = unsettled_subagents(state, task_id);
    let Some(task) = subagents.iter().copied().find(|candidate| {
        record_id(candidate) == Some(task_id)
            && app_owned(candidate)
            && candidate.get("remoteChild").is_some()
    }) else {
        return Err(refused(
            command,
            format!(
                "Delegated task {task_id} is not a remote task of thread {}.",
                command.thread_id()
            ),
        ));
    };
    let stopped_there = command.field("stoppedThere").and_then(Value::as_str);
    let task_stops = task
        .pointer("/remoteChild/stopCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let command_stops = command
        .opt_u64_field("stopCount")
        .map_err(|_| invalid(command))?
        .unwrap_or(0);
    let mut plan = Plan::accepted();
    if stopped_there == Some("stopped") && command_stops != task_stops {
        return Ok(plan);
    }
    let remote = task.get("remoteChild").cloned().unwrap_or(Value::Null);
    let remote_child = match stopped_there {
        None => remote.clone(),
        Some(_) => with(&remote, [("stoppedThere", json!(true))]),
    };
    let now = json!(input.now);
    if not_null(task, "result") {
        // A Stop or cancel here that lost the race to the result still owes its stop.
        let Some(stopped_there) = stopped_there else {
            remote_stop_owed(&mut input, &mut plan, task);
            return Ok(plan);
        };
        let stopped = remote.get("stoppedThere");
        let owes_stop = matches!(status(task), Some("cancelled" | "interrupted"))
            || stopped == Some(&Value::Bool(false));
        if stopped == Some(&Value::Bool(true)) || (owes_stop && stopped_there != "stopped") {
            return Ok(plan);
        }
        emit_task(
            &mut plan,
            &mut input,
            with(task, [("remoteChild", remote_child), ("updatedAt", now)]),
            false,
        );
        return Ok(plan);
    }
    let result = command.field("result").cloned().unwrap_or(Value::Null);
    let task_status = command.field("status").cloned().unwrap_or(Value::Null);
    let mut entries = vec![
        ("remoteChild", remote_child),
        ("status", task_status.clone()),
        ("result", result.clone()),
    ];
    if let Some(model) = command.field("executedModel") {
        entries.push(("executedModel", model.clone()));
    }
    entries.push(("completedAt", now.clone()));
    entries.push(("updatedAt", now.clone()));
    let updated = with(task, entries);
    let parent_run = field(task, "runId").and_then(|run| by_id(&state.runs, run));
    let mut records = Records::new(state, thread, true);
    records.subagents = subagents.clone();
    let delivery = plan_delivery(&mut input, &records, parent_run, task, updated);
    emit_task(&mut plan, &mut input, delivery.task.clone(), false);
    delivery_events(
        &mut input,
        &mut plan,
        &delivery,
        field(thread, "providerInstanceId"),
    );
    write_node_and_item(
        &mut plan,
        &mut input,
        task,
        json!({"status": task_status, "completedAt": now}),
        json!({"status": task_status, "result": result, "completedAt": now, "updatedAt": now}),
    );
    offer_check(&input, plan)
}

/// `dispatchDelegatedTaskWakePolicy`.
fn wake_policy(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread = parent_thread(state, command)?;
    let task_id = str_field(command, "taskId")?;
    let wake = str_field(command, "completionWake")?;
    let subagents = unsettled_subagents(state, task_id);
    let Some(task) = subagents
        .iter()
        .copied()
        .find(|candidate| record_id(candidate) == Some(task_id) && app_owned(candidate))
    else {
        return Err(refused(
            command,
            format!(
                "Delegated task {task_id} is not an app-owned task of thread {}.",
                command.thread_id()
            ),
        ));
    };
    if field(task, "completionWake") == Some(wake) {
        return Err(refused(
            command,
            format!(
                "Delegated task {task_id} already wakes the parent with completionWake {wake}."
            ),
        ));
    }
    let now = json!(input.now);
    let updated = with(task, [("completionWake", json!(wake)), ("updatedAt", now)]);
    // Finalization already offered for ended parent runs; another offer would duplicate the wake.
    let parent_run = field(task, "runId").and_then(|run| by_id(&state.runs, run));
    let delivery = match parent_run {
        Some(run) if wake == "always" && terminal_task(task) && is_live_run(run) => {
            let mut records = Records::new(state, thread, false);
            records.subagents = subagents.clone();
            Some(plan_delivery(
                &mut input,
                &records,
                Some(run),
                &updated,
                updated.clone(),
            ))
        }
        _ => None,
    };
    let mut plan = Plan::accepted();
    match delivery {
        None => emit_task(&mut plan, &mut input, updated, true),
        Some(delivery) => {
            emit_task(&mut plan, &mut input, delivery.task.clone(), true);
            delivery_events(
                &mut input,
                &mut plan,
                &delivery,
                field(thread, "providerInstanceId"),
            );
            delivered_run(&mut plan, &delivery);
        }
    }
    offer_check(&input, plan)
}

/// `queuedRunCancellationEvents`.
fn cancel_queued_run(input: &mut DecideInput<'_>, plan: &mut Plan, run: &Value) {
    let state = input.state;
    let now = json!(input.now);
    let root = field(run, "rootNodeId").and_then(|id| by_id(&state.nodes, id));
    let attempt = field(run, "activeAttemptId").and_then(|id| by_id(&state.attempts, id));
    let at = At {
        run: record_id(run),
        node: field(run, "rootNodeId"),
        driver: None,
        instance: field(run, "providerInstanceId"),
    };
    push(
        plan,
        input,
        "run.updated",
        at,
        with(
            run,
            [
                ("status", json!("cancelled")),
                ("queuePosition", Value::Null),
                ("completedAt", now.clone()),
            ],
        ),
    );
    let Some(root) = root else { return };
    let at = At {
        node: record_id(root),
        ..at
    };
    if let Some(attempt) = attempt {
        push(
            plan,
            input,
            "run-attempt.updated",
            at,
            with(
                attempt,
                [("status", json!("cancelled")), ("completedAt", now.clone())],
            ),
        );
    }
    push(
        plan,
        input,
        "node.updated",
        at,
        with(root, [("status", json!("cancelled")), ("completedAt", now)]),
    );
}

/// `dispatchDelegatedTaskCompletionDeliveryResolution`.
fn delivery_resolution(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let thread = parent_thread(state, command)?;
    let task_id = str_field(command, "taskId")?;
    let Some(task) = state
        .subagents
        .iter()
        .find(|candidate| record_id(candidate) == Some(task_id) && app_owned(candidate))
    else {
        return Err(refused(
            command,
            format!(
                "Delegated task {task_id} is not an app-owned task of thread {}.",
                command.thread_id()
            ),
        ));
    };
    let acknowledge = command.type_tag() == "delegated_task.completion-delivery.acknowledge";
    let target = if acknowledge {
        "acknowledged"
    } else {
        "disposed"
    };
    let now = json!(input.now);
    let parent_run = field(task, "runId").and_then(|run| by_id(&state.runs, run));
    let mut plan = Plan::accepted();
    let observed = command.body().get("observedByRunId");
    // A late wait can arrive after finalization held the result for its still-live spawning run.
    if acknowledge && observed == Some(&Value::Null) {
        if !terminal_task(task)
            || delivery_state(task) != Some("pending")
            || parent_run.is_some_and(is_live_run)
        {
            return offer_check(&input, plan);
        }
        let records = Records::new(state, thread, true);
        let delivery = plan_delivery(&mut input, &records, parent_run, task, task.clone());
        if delivery_state(&delivery.task) == Some("pending") {
            return offer_check(&input, plan);
        }
        emit_task(&mut plan, &mut input, delivery.task.clone(), true);
        delivery_events(
            &mut input,
            &mut plan,
            &delivery,
            field(thread, "providerInstanceId"),
        );
        delivered_run(&mut plan, &delivery);
        return offer_check(&input, plan);
    }
    // Two valid observations can race after their read preflight; the second re-emits the row.
    if delivery_state(task) == Some(target)
        || (acknowledge && delivery_state(task) == Some("disposed"))
    {
        emit_task(&mut plan, &mut input, task.clone(), true);
        return Ok(plan);
    }
    let observed_by = if acknowledge {
        observed.cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    emit_task(
        &mut plan,
        &mut input,
        with(
            task,
            [
                (
                    "completionDelivery",
                    json!({"state": target, "observedByRunId": observed_by}),
                ),
                ("updatedAt", now.clone()),
            ],
        ),
        true,
    );
    let Some(parent_run) = parent_run else {
        return Ok(plan);
    };
    let Some(cohort) = parent_run
        .get("delegatedCompletion")
        .filter(|cohort| !cohort.is_null())
    else {
        return Ok(plan);
    };
    let Some(delivery) = cohort
        .get("delivery")
        .filter(|delivery| !delivery.is_null())
    else {
        return Ok(plan);
    };
    let task_ids = id_list(delivery.get("taskIds"));
    let own_id = task.get("id").cloned().unwrap_or(Value::Null);
    if !task_ids.contains(&own_id) {
        return Ok(plan);
    }
    let records = Records::new(state, thread, true);
    let delivery_run = records.run(Some(delivery));
    let remaining: Vec<Value> = task_ids.into_iter().filter(|id| *id != own_id).collect();
    let clear =
        remaining.is_empty() && delivery_run.is_none_or(|run| status(run) == Some("queued"));
    let next = with(
        cohort,
        [(
            "delivery",
            if clear {
                Value::Null
            } else {
                with(delivery, [("taskIds", json!(remaining))])
            },
        )],
    );
    let at = At {
        run: record_id(parent_run),
        node: field(parent_run, "rootNodeId"),
        driver: None,
        instance: field(parent_run, "providerInstanceId"),
    };
    push(
        &mut plan,
        &mut input,
        "run.updated",
        at,
        with(parent_run, [("delegatedCompletion", next)]),
    );
    plan.update_delegated_completion_only_run_id = record_id(parent_run).map(RunId::new);
    let Some(delivery_run) = delivery_run.filter(|run| status(run) == Some("queued")) else {
        return Ok(plan);
    };
    if remaining.is_empty() {
        cancel_queued_run(&mut input, &mut plan, delivery_run);
        return Ok(plan);
    }
    if let Some(message) = records.message(Some(delivery)) {
        let tasks: Vec<&Value> = state.subagents.iter().collect();
        let at = At {
            run: record_id(delivery_run),
            node: field(delivery_run, "rootNodeId"),
            driver: None,
            instance: field(delivery_run, "providerInstanceId"),
        };
        push(
            &mut plan,
            &mut input,
            "message.updated",
            at,
            with(
                message,
                [
                    ("text", json!(wake_detail(&remaining, &tasks))),
                    (
                        "delegatedCompletion",
                        json!({
                            "parentRunId": parent_run.get("id"),
                            "generation": delivery.get("generation"),
                            "taskIds": remaining,
                        }),
                    ),
                    ("updatedAt", now),
                ],
            ),
        );
    }
    Ok(plan)
}

/// `isUndeliveredMailboxSteer` (`NotificationMailbox.ts`).
fn undelivered_mailbox_steer(state: &ThreadState, runs: &[Value], message: &Value) -> bool {
    if message.get("delegatedCompletion").is_none() {
        return false;
    }
    let Some(run) = runs
        .iter()
        .find(|run| run.get("id").is_some() && run.get("id") == message.get("runId"))
    else {
        return false;
    };
    let latest_turn = field(run, "activeAttemptId").and_then(|attempt| {
        state
            .provider_turns
            .iter()
            .filter(|turn| field(turn, "runAttemptId") == Some(attempt))
            .fold(None, |latest: Option<&Value>, turn| {
                let ordinal = |turn: &Value| turn.get("ordinal").and_then(Value::as_f64);
                match latest {
                    Some(latest) if !(ordinal(turn) > ordinal(latest)) => Some(latest),
                    _ => Some(turn),
                }
            })
    });
    run.get("userMessageId") != message.get("id")
        && (matches!(
            status(run),
            Some("completed" | "failed" | "interrupted" | "cancelled" | "rolled_back")
        ) || latest_turn.is_some_and(|turn| status(turn) == Some("completed")))
}

/// Records with this plan's run and message writes applied, as the original
/// reads them back after the commit.
fn committed(records: &[Value], plan: &Plan, kind: &str) -> Vec<Value> {
    let mut out = records.to_vec();
    for event in plan
        .events
        .iter()
        .filter(|event| event.kind.as_str() == kind)
    {
        let id = event.payload.get("id");
        match out.iter_mut().find(|record| record.get("id") == id) {
            Some(record) => *record = event.payload.clone(),
            None => out.push(event.payload.clone()),
        }
    }
    out
}

/// `offerDelegatedCompletionDeliveries` runs after the commit and hands an open
/// wake to the provider continuation service, which this server does not
/// host. A plan that would reach it is refused as unported instead, so the
/// wake is not committed without its delivery.
fn offers_wake(state: &ThreadState, plan: &Plan) -> bool {
    let Some(thread) = state.thread.as_ref() else {
        return false;
    };
    if not_null(thread, "archivedAt") || not_null(thread, "deletedAt") {
        return false;
    }
    let runs = committed(&state.runs, plan, "run.updated");
    let messages = committed(&state.messages, plan, "message.updated");
    runs.iter().any(|run| {
        let Some(cohort) = run
            .get("delegatedCompletion")
            .filter(|cohort| !cohort.is_null())
        else {
            return false;
        };
        let Some(delivery) = cohort
            .get("delivery")
            .filter(|delivery| !delivery.is_null())
        else {
            return false;
        };
        if field(cohort, "disposition") != Some("open")
            || id_list(delivery.get("taskIds")).is_empty()
        {
            return false;
        }
        if let Some(message) = messages
            .iter()
            .find(|message| message.get("id") == delivery.get("messageId"))
            && (message.get("delegatedCompletion").is_none()
                || message.get("runId") == Some(&Value::Null)
                || !undelivered_mailbox_steer(state, &runs, message))
        {
            return false;
        }
        field(run, "providerThreadId")
            .is_some_and(|provider| by_id(&state.provider_threads, provider).is_some())
    })
}

fn offer_check(input: &DecideInput<'_>, plan: Plan) -> Decided {
    let reaches_commit = !plan.events.is_empty()
        || (input.command.type_tag() == "delegated_task.completion-delivery.acknowledge"
            && input.command.body().get("observedByRunId") == Some(&Value::Null));
    if reaches_commit && offers_wake(input.state, &plan) {
        return Err(unported(input.command));
    }
    Ok(plan)
}
