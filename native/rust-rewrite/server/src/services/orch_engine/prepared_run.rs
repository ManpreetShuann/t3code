//! The workspace-preparation commands a run's launch sends while it prepares
//! the run's checkout.
//!
//! Ported from `Orchestrator.ts`: `preparedRunState`,
//! `dispatchPreparedRunProgress`, `dispatchPreparedRunRelease`,
//! `dispatchPreparedRunFail` and `dispatchPreparedRunRetry`. A retry is always
//! followed by `ThreadLaunchService.prepareRun`, which prepares the checkout
//! again; that is not ported, so an accepted retry is refused as unported
//! rather than committed and left preparing forever. Its refusals are the
//! original's.

use serde_json::{Map, Value, json};

use super::super::decider::DecideInput;
use super::super::effect::{EffectKind, EffectRequest, PendingEffect};
use super::super::errors::{MovedState, Rejection, RuntimeMode};
use super::super::ids::EffectId;
use super::super::plan::{Decided, Plan};
use super::super::state::{ThreadState, field, record_id};
use super::run_state::{
    At, by_id, is_active_run, latest_executed_run, next_turn_item_ordinal, push, status,
};

/// `WORKSPACE_PREPARATION_INPUT`.
const PREPARATION_INPUT: &str = "Preparing workspace";
/// `ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE`.
const FAILURE_CODE: &str = "workspace_preparation_failed";

pub(crate) fn decide(input: DecideInput<'_>) -> Decided {
    let command = input.command;
    if input.policy.dispatch_mode_limit.is_some() {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    match command.type_tag() {
        "prepared-run.progress" => progress(input),
        "prepared-run.release" => release(input),
        "prepared-run.fail" => fail(input),
        _ => plan_retry(input).and_then(|_| {
            Err(Rejection::unported(
                command.command_id(),
                command.type_tag(),
            ))
        }),
    }
}

fn rejected(input: &DecideInput<'_>) -> Rejection {
    Rejection::Dispatch {
        command_id: input.command.command_id().clone(),
        command_type: input.command.type_tag().to_owned(),
    }
}

/// `loadProjectionForCommand`: a thread with no projection fails the read.
fn thread<'a>(input: &DecideInput<'a>) -> Result<&'a Value, Rejection> {
    input.state.thread.as_ref().ok_or_else(|| {
        let thread_id = input.command.thread_id();
        Rejection::Projection {
            thread_id: thread_id.clone(),
        }
        .caused(format!(
            "No orchestration projection exists for thread {thread_id}."
        ))
    })
}

struct Prepared<'a> {
    run: &'a Value,
    attempt: &'a Value,
    root: &'a Value,
    provider_thread: &'a Value,
    item: &'a Value,
}

impl<'a> Prepared<'a> {
    fn at(&self) -> At<'a> {
        At {
            run: record_id(self.run),
            node: record_id(self.root),
            instance: field(self.run, "providerInstanceId"),
            ..At::default()
        }
    }
}

/// `preparedRunState`.
fn prepared<'a>(state: &'a ThreadState, input: &DecideInput<'_>) -> Option<Prepared<'a>> {
    let run_id = input.command.field("runId").and_then(Value::as_str)?;
    let run = by_id(&state.runs, run_id)?;
    let awaiting = if input.command.type_tag() == "prepared-run.retry" {
        matches!(status(run), Some("failed" | "interrupted"))
    } else {
        status(run) == Some("preparing")
    };
    if !awaiting {
        return None;
    }
    let linked = |records: &'a [Value], key: &str| by_id(records, field(run, key)?);
    let item = state.turn_items.iter().find(|item| {
        field(item, "runId") == Some(run_id)
            && field(item, "type") == Some("command_execution")
            && field(item, "input") == Some(PREPARATION_INPUT)
    })?;
    Some(Prepared {
        run,
        attempt: linked(&state.attempts, "activeAttemptId")?,
        root: linked(&state.nodes, "rootNodeId")?,
        provider_thread: linked(&state.provider_threads, "providerThreadId")?,
        item,
    })
}

fn not_awaiting(input: &DecideInput<'_>) -> Rejection {
    let run_id = input.command.field("runId").and_then(Value::as_str);
    rejected(input).caused(format!(
        "Run {} is not awaiting workspace preparation.",
        run_id.unwrap_or_default()
    ))
}

fn with(record: &Value, changes: Value) -> Value {
    let mut record = record.clone();
    if let (Some(record), Value::Object(changes)) = (record.as_object_mut(), changes) {
        record.extend(changes);
    }
    record
}

/// `dispatchPreparedRunProgress`.
fn progress(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    thread(&input)?;
    let prepared = prepared(state, &input).ok_or_else(|| not_awaiting(&input))?;
    let title = if input.command.field("phase") == Some(&json!("worktree")) {
        "Preparing worktree"
    } else {
        "Starting setup script"
    };
    let now = input.now.clone();
    let mut plan = Plan::accepted();
    let item = with(prepared.item, json!({"title": title, "updatedAt": now}));
    push(
        &mut plan,
        &mut input,
        "turn-item.updated",
        prepared.at(),
        item,
    );
    Ok(plan)
}

/// `RuntimePolicy.resolve`'s `cwd`, after its ceiling check: the thread's
/// worktree, else its project's workspace root. The root is loaded only for
/// the commands that resolve a policy, so a missing one here means it was not
/// loaded rather than that the project is gone.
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
        .ok_or_else(|| Rejection::unported(input.command.command_id(), input.command.type_tag()))
}

/// `encodeURIComponent`, as `joinId` applies it to each part.
pub(crate) fn encode(value: &str) -> String {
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

/// `dispatchPreparedRunRelease`.
fn release(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    let stored_thread = thread(&input)?;
    let prepared = prepared(state, &input).ok_or_else(|| not_awaiting(&input))?;
    let cwd = resolve_cwd(&input, stored_thread)?;
    let now = input.now.clone();
    let thread_id = command.thread_id();
    let run_id = record_id(prepared.run).unwrap_or_default();
    // `checkpointService.prepareRootRunScope`.
    let scope_id = format!(
        "checkpoint-scope:thread:{}:name:root",
        encode(thread_id.as_str())
    );
    let scope = json!({
        "id": scope_id, "threadId": thread_id, "runId": run_id,
        "nodeId": record_id(prepared.root), "parentScopeId": null,
        "providerThreadId": record_id(prepared.provider_thread), "kind": "root_run",
        "ordinalWithinParent": 0, "advancesAppRunCount": true, "cwd": cwd, "createdAt": now,
    });
    let at = prepared.at();
    let mut plan = Plan::accepted();
    push(&mut plan, &mut input, "checkpoint-scope.created", at, scope);
    let root = with(prepared.root, json!({"checkpointScopeId": scope_id}));
    push(&mut plan, &mut input, "node.updated", at, root);
    let item = with(
        prepared.item,
        json!({
            "status": "completed", "title": "Workspace ready",
            "output": "Workspace preparation completed.", "exitCode": 0,
            "completedAt": now, "updatedAt": now,
        }),
    );
    push(&mut plan, &mut input, "turn-item.updated", at, item);
    let run = with(prepared.run, json!({"status": "starting"}));
    push(&mut plan, &mut input, "run.updated", at, run);
    let mut arguments = Map::new();
    arguments.insert("runId".into(), json!(run_id));
    plan.effects.push(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:provider-turn.start:{run_id}",
            command.command_id()
        )),
        command_id: command.command_id().clone(),
        thread_id: thread_id.clone(),
        request: EffectRequest::new(
            EffectKind::parse("provider-turn.start").expect("catalogued effect"),
            arguments,
        ),
        available_at: None,
    });
    Ok(plan)
}

/// `dispatchPreparedRunFail`.
fn fail(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    thread(&input)?;
    let prepared = prepared(state, &input).ok_or_else(|| not_awaiting(&input))?;
    let failure = command.field("failure").cloned().unwrap_or(Value::Null);
    let now = input.now.clone();
    let at = prepared.at();
    let run_id = record_id(prepared.run).unwrap_or_default();
    let mut plan = Plan::accepted();
    let attempt = with(
        prepared.attempt,
        json!({"status": "failed", "completedAt": now}),
    );
    push(&mut plan, &mut input, "run-attempt.updated", at, attempt);
    let root = with(
        prepared.root,
        json!({"status": "failed", "completedAt": now}),
    );
    push(&mut plan, &mut input, "node.updated", at, root);
    let item = with(
        prepared.item,
        json!({
            "status": "failed", "title": "Workspace preparation failed",
            "output": failure.get("message"), "exitCode": 1,
            "completedAt": now, "updatedAt": now,
        }),
    );
    push(&mut plan, &mut input, "turn-item.updated", at, item);
    // `idAllocator.derive.turnItemFromProviderItem`.
    let error_id = format!(
        "turn-item:provider:{}:native-item:{}",
        encode(field(prepared.provider_thread, "driver").unwrap_or_default()),
        encode(&format!("workspace-preparation-failure:{run_id}"))
    );
    let error = json!({
        "id": error_id, "threadId": command.thread_id(), "runId": run_id,
        "nodeId": record_id(prepared.root),
        "providerThreadId": record_id(prepared.provider_thread),
        "providerTurnId": null, "nativeItemRef": null, "parentItemId": null,
        "ordinal": next_turn_item_ordinal(state, &Plan::accepted()),
        "status": "failed", "title": "Workspace preparation failed",
        "startedAt": now, "completedAt": now, "updatedAt": now, "type": "error",
        "failure": with(&failure, json!({"code": FAILURE_CODE})),
    });
    push(&mut plan, &mut input, "turn-item.updated", at, error);
    let run = with(
        prepared.run,
        json!({"status": "failed", "completedAt": now}),
    );
    push(&mut plan, &mut input, "run.updated", at, run);
    Ok(plan)
}

/// `dispatchPreparedRunRetry`, before the preparation it is followed by.
/// `WorkspaceRetryStopped` reads false outside `retryPreparation`'s scope.
pub fn plan_retry(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    let stored_thread = thread(&input)?;
    if let Some(handoff) = stored_thread.get("handoff") {
        let moved = match field(handoff, "state") {
            Some("departing") => Some(MovedState::Departing),
            Some("departed") => Some(MovedState::Departed),
            _ => None,
        };
        if let Some(moved) = moved {
            return Err(Rejection::ThreadMoved {
                command_id: command.command_id().clone(),
                thread_id: command.thread_id().clone(),
                label: field(handoff, "label").unwrap_or_default().to_owned(),
                state: moved,
            });
        }
    }
    let run_id = command
        .field("runId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // The original loads only these item types for the run.
    let loaded = |item: &&Value| {
        field(item, "runId") == Some(run_id)
            && matches!(
                field(item, "type"),
                Some(
                    "command_execution"
                        | "error"
                        | "run_interrupt_request"
                        | "run_interrupt_result"
                )
            )
    };
    let prepared = prepared(state, &input);
    let failure_item = state.turn_items.iter().filter(loaded).find(|item| {
        field(item, "type") == Some("error")
            && status(item) == Some("failed")
            && item.pointer("/failure/code") == Some(&json!(FAILURE_CODE))
    });
    let no_retry = || {
        rejected(&input).caused(format!(
            "Run {run_id} has no workspace preparation to retry."
        ))
    };
    let Some(prepared) = prepared else {
        return Err(no_retry());
    };
    let run = prepared.run;
    let interrupted = status(run) == Some("interrupted");
    let retryable = match run.get("workspacePreparation") {
        None => false,
        Some(preparation) if interrupted => {
            field(preparation, "type") == Some("worktree")
                && run.get("startedAt") == Some(&Value::Null)
                && status(prepared.item) == Some("interrupted")
        }
        Some(_) => failure_item.is_some(),
    };
    let active = |key: &str| stored_thread.get(key).is_none_or(|value| !value.is_null());
    if !retryable || active("archivedAt") || active("deletedAt") {
        return Err(no_retry());
    }
    if state
        .runs
        .iter()
        .any(|other| record_id(other) != record_id(run) && is_active_run(other))
    {
        return Err(rejected(&input).caused("Another run is active on this thread."));
    }
    let now = input.now.clone();
    let at = prepared.at();
    let mut plan = Plan::accepted();
    // Retry reuses the run, so an earlier Stop must stop applying to it.
    for item in state.turn_items.iter().filter(loaded) {
        let stop_item = matches!(
            field(item, "type"),
            Some("run_interrupt_request" | "run_interrupt_result")
        );
        if !(failure_item == Some(item) || (interrupted && stop_item)) {
            continue;
        }
        let payload = with(item, json!({"status": "cancelled", "updatedAt": now}));
        push(&mut plan, &mut input, "turn-item.updated", at, payload);
    }
    let mut item = prepared.item.clone();
    if let Some(object) = item.as_object_mut() {
        for key in ["output", "exitCode", "outputIndicatesFailure"] {
            object.remove(key);
        }
    }
    let item = with(
        &item,
        json!({
            "status": "running", "title": PREPARATION_INPUT,
            "completedAt": null, "updatedAt": now,
        }),
    );
    push(&mut plan, &mut input, "turn-item.updated", at, item);
    let attempt = with(
        prepared.attempt,
        json!({"status": "pending", "completedAt": null}),
    );
    push(&mut plan, &mut input, "run-attempt.updated", at, attempt);
    let root = with(
        prepared.root,
        json!({"status": "pending", "completedAt": null}),
    );
    push(&mut plan, &mut input, "node.updated", at, root);
    let updated = with(run, json!({"status": "preparing", "completedAt": null}));
    push(&mut plan, &mut input, "run.updated", at, updated);
    // Messages held by this preparation follow the run again. A later run's hold stays in place.
    let owns_queue = latest_executed_run(&state.runs).and_then(record_id) == record_id(run);
    for queued in &state.runs {
        if !owns_queue
            || status(queued) != Some("queued")
            || queued.get("queueHeld") != Some(&Value::Bool(true))
        {
            continue;
        }
        let at = At {
            run: record_id(queued),
            instance: field(queued, "providerInstanceId"),
            ..At::default()
        };
        let payload = with(queued, json!({"queueHeld": false}));
        push(&mut plan, &mut input, "run.updated", at, payload);
    }
    Ok(plan)
}
