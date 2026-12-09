//! Run and turn-item predicates the run-control and queue commands share.
//!
//! Each mirrors a helper the original's `Orchestrator.ts` imports from
//! `@t3tools/shared` or defines beside its dispatchers; the doc comment names
//! it. They read the projection records as the original's JSON objects.

use serde_json::Value;

use super::super::decider::DecideInput;
use super::super::event::{DomainEvent, EventKind};
use super::super::ids::{NodeId, ProviderInstanceId, RunId};
use super::super::plan::Plan;
use super::super::state::{ThreadState, field, record_id};

/// Where an event is stamped. Each field is the original's optional event key.
#[derive(Clone, Copy, Default)]
pub(crate) struct At<'a> {
    pub run: Option<&'a str>,
    pub node: Option<&'a str>,
    pub driver: Option<&'a str>,
    pub instance: Option<&'a str>,
}

/// `emit(events, command)(event)`: a fresh event id, the command's thread and
/// clock, and the keys the original spreads onto the event.
pub(crate) fn push(
    plan: &mut Plan,
    input: &mut DecideInput<'_>,
    kind: &str,
    at: At<'_>,
    payload: Value,
) {
    let mut base = input.base();
    base.run_id = at.run.map(RunId::new);
    base.node_id = at.node.map(NodeId::new);
    base.driver = at.driver.map(str::to_owned);
    base.provider_instance_id = at.instance.map(ProviderInstanceId::new);
    plan.events.push(DomainEvent::new(
        base,
        EventKind::parse(kind).expect("a catalogued event type"),
        payload,
    ));
}

pub(crate) fn status(record: &Value) -> Option<&str> {
    field(record, "status")
}

/// `isActiveRun` (`CommandPolicy.ts`).
pub(crate) fn is_active_run(run: &Value) -> bool {
    matches!(
        status(run),
        Some("preparing" | "starting" | "running" | "waiting")
    )
}

/// `isLiveRun` (`Orchestrator.ts`).
pub(crate) fn is_live_run(run: &Value) -> bool {
    matches!(status(run), Some("preparing" | "starting" | "running"))
}

/// `isOrchestrationV2WorkActive`.
pub(crate) fn work_active(record: &Value) -> bool {
    matches!(status(record), Some("pending" | "running" | "waiting"))
}

/// `DateTime.toEpochMillis` of a stored ISO instant.
pub(crate) fn epoch_ms(value: &str) -> Option<i64> {
    value
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|instant| instant.as_millisecond())
}

/// `Number.isFinite(Date.parse(value))` for the ISO shapes the original stores.
pub(crate) fn date_parses(value: &str) -> bool {
    epoch_ms(value).is_some()
        || value.parse::<jiff::civil::DateTime>().is_ok()
        || value.parse::<jiff::civil::Date>().is_ok()
}

/// `runRanAfter` (`orchestrationV2ThreadError.ts`): unfinished runs count as
/// latest, then the later end, then the higher ordinal.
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

/// `latestExecutedRun` (`orchestrationV2ThreadError.ts`).
pub(crate) fn latest_executed_run(runs: &[Value]) -> Option<&Value> {
    let mut latest: Option<&Value> = None;
    for run in runs {
        if status(run) == Some("queued")
            || (status(run) == Some("cancelled") && run.get("startedAt") == Some(&Value::Null))
        {
            continue;
        }
        if latest.is_none_or(|latest| ran_after(run, latest)) {
            latest = Some(run);
        }
    }
    latest
}

/// `latestRootProviderFailureItem` (`orchestrationV2ThreadError.ts`).
pub(crate) fn latest_root_failure_item<'a>(run: &Value, items: &'a [Value]) -> Option<&'a Value> {
    if status(run) != Some("failed") {
        return None;
    }
    let updated = |item: &Value| field(item, "updatedAt").and_then(epoch_ms);
    let ordinal = |item: &Value| item.get("ordinal").and_then(Value::as_f64);
    let mut latest: Option<&Value> = None;
    for item in items {
        if field(item, "type") != Some("error")
            || status(item) != Some("failed")
            || item.get("runId") != run.get("id")
            || item.get("nodeId") != run.get("rootNodeId")
        {
            continue;
        }
        let later = latest.is_none_or(|latest| {
            let (now, then) = (updated(item), updated(latest));
            now > then
                || (now == then
                    && (ordinal(item) > ordinal(latest)
                        || (ordinal(item) == ordinal(latest)
                            && record_id(item) > record_id(latest))))
        });
        if later {
            latest = Some(item);
        }
    }
    latest
}

/// `projectionStore.hasRunInterruptRequest`: Stop reached this run.
pub(crate) fn stop_reached(state: &ThreadState, run_id: &str) -> bool {
    state.turn_items.iter().any(|item| {
        field(item, "type") == Some("run_interrupt_request")
            && field(item, "runId") == Some(run_id)
            && status(item) != Some("cancelled")
    })
}

/// `nextTurnItemOrdinal`: the store's next ordinal (`MAX + 1`, or 1), raised
/// past every turn item this plan already wrote.
pub(crate) fn next_turn_item_ordinal(state: &ThreadState, plan: &Plan) -> u64 {
    let ordinal = |item: &Value| item.get("ordinal").and_then(Value::as_u64);
    let stored = state
        .turn_items
        .iter()
        .filter_map(ordinal)
        .max()
        .map_or(1, |max| max + 1);
    plan.events
        .iter()
        .filter(|event| event.kind.as_str() == "turn-item.updated")
        .filter_map(|event| ordinal(&event.payload))
        .fold(stored, |next, existing| next.max(existing + 1))
}

/// `pendingBackgroundTurnItems` (`orchestrationV2PendingBackgroundWork.ts`).
pub(crate) fn pending_background_items(state: &ThreadState) -> Vec<&Value> {
    let rolled_back: Vec<&str> = state
        .runs
        .iter()
        .filter(|run| status(run) == Some("rolled_back"))
        .filter_map(record_id)
        .collect();
    state
        .turn_items
        .iter()
        .filter(|item| {
            matches!(
                field(item, "type"),
                Some("command_execution" | "dynamic_tool" | "subagent")
            ) && work_active(item)
                && !(field(item, "type") == Some("dynamic_tool")
                    && item
                        .get("input")
                        .and_then(Value::as_object)
                        .is_some_and(|input| input.get("persistent") == Some(&Value::Bool(true))))
                && field(item, "runId").is_none_or(|run| !rolled_back.contains(&run))
        })
        .collect()
}

/// Whether `derivePendingBackgroundWork` lists any task, called as the
/// original's Stop calls it: without pull requests and `hasActiveRun`.
pub(crate) fn has_pending_background_work(state: &ThreadState, latest: Option<&Value>) -> bool {
    if state.runs.iter().any(is_live_run) {
        return false;
    }
    let Some(latest) = latest else { return false };
    if !matches!(
        status(latest),
        Some("cancelled" | "completed" | "failed" | "interrupted" | "waiting")
    ) {
        return false;
    }
    let active = state
        .thread
        .as_ref()
        .and_then(|thread| field(thread, "activeProviderThreadId"));
    state
        .provider_threads
        .iter()
        .filter(|thread| active.is_none_or(|active| record_id(thread) == Some(active)))
        .flat_map(|thread| {
            thread
                .get("pendingBackgroundTasks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .any(|task| field(task, "taskId").is_some_and(|id| !id.is_empty()))
        || !pending_background_items(state).is_empty()
}

/// `isBufferedProviderNotification` (`NotificationMailbox.ts`).
pub(crate) fn is_buffered_notification(message: &Value) -> bool {
    field(message, "createdBy") == Some("agent")
        && field(message, "creationSource") == Some("provider")
        && message.get("notification").is_some()
        && message.get("delegatedCompletion").is_none()
}

/// How a run-control decision refuses: the original's dispatch or projection
/// error, or a case that needs a seam this server has not ported.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Refusal {
    Dispatch,
    Projection,
    Unported,
}

pub(crate) type Step<T> = Result<T, Refusal>;

impl Refusal {
    pub(crate) fn reject(
        self,
        command: &super::super::command::ServerCommand,
    ) -> super::super::errors::Rejection {
        use super::super::errors::Rejection;
        match self {
            Self::Dispatch => Rejection::Dispatch {
                command_id: command.command_id().clone(),
                command_type: command.type_tag().to_owned(),
            },
            Self::Projection => Rejection::Projection {
                thread_id: command.thread_id().clone(),
            },
            Self::Unported => Rejection::unported(command.command_id(), command.type_tag()),
        }
    }
}

/// The first record whose `id` is `id`, as `Array.prototype.find` reads it.
pub(crate) fn by_id<'a>(records: &'a [Value], id: &str) -> Option<&'a Value> {
    records.iter().find(|record| record_id(record) == Some(id))
}
