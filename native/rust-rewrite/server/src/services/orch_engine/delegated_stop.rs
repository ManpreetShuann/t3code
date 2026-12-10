//! The `delegated-tasks.stop` effect: `ThreadManagementService.stopDelegatedTasks`
//! with its `childNeedsStop`, dispatching each stop through the engine's
//! own write path as the original dispatches through its orchestrator.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use serde_json::{Value, json};

use super::super::command::ServerCommand;
use super::super::decide_run::run_state::{has_pending_background_work, status, work_active};
use super::super::decider::RuntimePolicy;
use super::super::ids::ThreadId;
use super::super::state::{StateFilter, ThreadState, field, record_id};
use super::super::store::Store;

type Failure = String;

/// `stopDelegatedTasks`: ends each app-owned task's child thread or remote
/// task, walking nested children, and fails with the first failure once
/// every task has been tried.
pub fn stop_delegated_tasks<'a>(
    store: &'a dyn Store,
    thread_id: &'a str,
    command_id: &'a str,
    reason: Option<&'a str>,
) -> Pin<Box<dyn Future<Output = Result<(), Failure>> + Send + 'a>> {
    Box::pin(async move {
        let subagents = load(store, thread_id).await?.subagents;
        let app_owned = |task: &Value| field(task, "origin") == Some("app_owned");
        let active_child_thread_ids: HashSet<&str> = subagents
            .iter()
            .filter(|task| app_owned(task) && work_active(task))
            .filter_map(|task| field(task, "childThreadId"))
            .collect();
        let mut stopped_child_thread_ids = HashSet::new();
        let mut failures = Vec::new();
        for task in &subagents {
            if !app_owned(task) {
                continue;
            }
            let Some(child_thread_id) = field(task, "childThreadId") else {
                // A task in a linked environment ends here; its follower then
                // stops it there.
                if task.get("remoteChild").is_none() {
                    continue;
                }
                let task_id = record_id(task).unwrap_or_default();
                let command_id = format!("{command_id}:stop:{task_id}");
                let command = if task.get("result").is_none_or(Value::is_null) {
                    json!({
                        "type": "delegated_task.remote.complete",
                        "commandId": command_id,
                        "parentThreadId": thread_id,
                        "taskId": task_id,
                        "status": "interrupted",
                        "result": match reason {
                            None => "Stopped with its parent.".to_owned(),
                            Some(reason) => format!("Stopped with its parent: {reason}"),
                        },
                    })
                } else {
                    json!({
                        "type": "delegated_task.remote.stop",
                        "commandId": command_id,
                        "parentThreadId": thread_id,
                        "taskId": task_id,
                    })
                };
                if let Err(error) = dispatch(store, &command).await {
                    failures.push(error);
                }
                continue;
            };
            // Follow-up tasks reuse a child thread; walk its subtree only once.
            if !stopped_child_thread_ids.insert(child_thread_id) {
                continue;
            }
            let stop_child = async {
                let mut should_stop = active_child_thread_ids.contains(child_thread_id);
                let mut has_app_owned_children = true;
                if !should_stop {
                    let child = load(store, child_thread_id).await?;
                    should_stop = child_needs_stop(&child);
                    has_app_owned_children = child.subagents.iter().any(app_owned);
                }
                if should_stop {
                    let mut command = json!({
                        "type": "thread.stop",
                        "commandId": format!("{command_id}:stop:{child_thread_id}"),
                        "threadId": child_thread_id,
                        "stopDelegatedTasks": false,
                    });
                    if let Some(reason) = reason {
                        command["reason"] = json!(reason);
                    }
                    dispatch(store, &command).await?;
                }
                if has_app_owned_children {
                    stop_delegated_tasks(store, child_thread_id, command_id, reason).await?;
                }
                Ok::<(), Failure>(())
            };
            if let Err(error) = stop_child.await {
                failures.push(error);
            }
        }
        match failures.into_iter().next() {
            Some(failure) => Err(failure),
            None => Ok(()),
        }
    })
}

/// `orchestrator.getThreadRecords`, which fails for a thread it cannot find.
async fn load(store: &dyn Store, thread_id: &str) -> Result<ThreadState, Failure> {
    let state = store
        .load_state(&ThreadId::new(thread_id), &StateFilter::default())
        .await
        .map_err(|error| error.0)?;
    if state.thread.is_none() {
        return Err(format!("Thread {thread_id} was not found."));
    }
    Ok(state)
}

async fn dispatch(store: &dyn Store, payload: &Value) -> Result<(), Failure> {
    let command =
        ServerCommand::decode_internal(payload).map_err(|invalid| invalid.to_wire().to_string())?;
    super::super::execute(store, &command, &RuntimePolicy::default())
        .await
        .map(drop)
        .map_err(|rejection| {
            rejection
                .to_dispatch_error(command.command_id(), command.type_tag())
                .to_string()
        })
}

/// `childNeedsStop`: whether the child still has work a `thread.stop` would
/// end. Read as the original reads the child, with only its pending, running
/// and waiting command, tool, subagent and link-request turn items.
fn child_needs_stop(child: &ThreadState) -> bool {
    if child.deleted() {
        return false;
    }
    let thread = child.thread.as_ref().expect("a loaded thread");
    let turn_items: Vec<Value> = child
        .turn_items
        .iter()
        .filter(|item| {
            matches!(
                field(item, "type"),
                Some("command_execution" | "dynamic_tool" | "subagent" | "link_request")
            ) && work_active(item)
        })
        .cloned()
        .collect();
    let latest_run = child
        .runs
        .iter()
        .rev()
        .find(|run| status(run) != Some("queued"));
    let present =
        |record: &Value, name: &str| record.get(name).is_some_and(|value| !value.is_null());
    let has_stoppable_run = child.runs.iter().any(|run| {
        matches!(
            status(run),
            Some("preparing" | "starting" | "running" | "queued")
        ) || run
            .get("delegatedCompletion")
            .is_some_and(|cohort| present(cohort, "delivery"))
    });
    let limit_recovery = thread
        .get("limitRecovery")
        .filter(|value| value.is_object());
    let has_pending_recovery = latest_run.is_some_and(|latest| {
        status(latest) == Some("cancelled")
            || (status(latest) == Some("failed")
                && (latest.get("restartContinuationOfRunId").is_some()
                    || limit_recovery.and_then(|recovery| recovery.get("runId"))
                        != latest.get("id")
                    || limit_recovery.and_then(|recovery| recovery.get("autoResume"))
                        != Some(&Value::Bool(false))))
    });
    let has_pending_subagent = child.subagents.iter().any(|task| {
        let has_run = !matches!(task.get("runId"), Some(Value::Null));
        match field(task, "origin") {
            Some("provider_native") => has_run && work_active(task),
            Some("app_owned") => {
                work_active(task)
                    || (has_run
                        && !matches!(
                            task.get("completionDelivery")
                                .and_then(|delivery| field(delivery, "state")),
                            Some("acknowledged" | "delivered" | "disposed")
                        ))
            }
            _ => false,
        }
    });
    let watched = thread
        .get("pullRequests")
        .and_then(Value::as_array)
        .is_some_and(|links| links.iter().any(|link| link.get("watch").is_some()));
    let background = ThreadState {
        turn_items,
        ..child.clone()
    };
    has_stoppable_run
        || has_pending_recovery
        || limit_recovery.and_then(|recovery| recovery.get("autoResume"))
            == Some(&Value::Bool(true))
        || watched
        || has_pending_background_work(&background, latest_run)
        || background.turn_items.iter().any(|item| {
            field(item, "type") == Some("link_request")
                && field(item, "linkStatus") == Some("pending")
        })
        || has_pending_subagent
}
