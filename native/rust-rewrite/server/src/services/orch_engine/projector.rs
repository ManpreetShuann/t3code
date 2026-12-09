//! The event fold: one domain event at a time onto one thread aggregate.
//!
//! Ported from `ProjectionStore.ts::applyToProjection` (line 1067) and the
//! helpers above it (lines 966 to 1040). This is the engine's only fold, which
//! was open decision 2 of `tasks/RUST-ORCH-PLAN.md`: `services/orchestration`
//! holds no fold of its own (it reads projection rows sqlite already holds), so
//! there is nothing to drift from. Recorded as a default pending Manu/Dot in
//! `tasks/RUST-SWARM-ORCH-CORE.md`.
//!
//! Each arm is driven by [`EventKind::record`] and [`EventKind::freshness`],
//! so the 50 event types produce one `match` over 21 record targets rather
//! than 50 arms that would each have to be read against the original.
//!
//! One divergence from the plan's sketch: section 1.6 said "`thread.deleted`
//! clears the aggregate". The original does not. `thread.deleted` is in the
//! group that replaces `projection.thread` with the payload, and the payload
//! carries `deletedAt`; the read path is what treats such a thread as absent
//! (`services/orchestration/projection.rs`). Following the original keeps a
//! deleted thread's history foldable, which a purge effect needs.

use serde_json::{Map, Value};

use super::event::{DomainEvent, Freshness, RecordTarget, StoredEvent};
use super::state::{ThreadState, field, record_id};

/// Applies one event. Unknown events cannot reach here: `DomainEvent::decode`
/// refuses a `type` the original does not declare.
pub fn apply(state: &mut ThreadState, event: &DomainEvent) {
    let occurred_at = event.base.occurred_at.clone();
    let target = event.kind.record();
    let freshness = event.kind.freshness();

    // Every arm but the three that keep the timestamp stamps the thread row
    // and the aggregate with the event's time first (`base` in the original).
    if freshness != Freshness::Keep {
        state.updated_at = occurred_at.clone();
        if let Some(thread) = state.thread.as_mut().and_then(Value::as_object_mut) {
            thread.insert(
                "updatedAt".to_owned(),
                Value::String(occurred_at.to_string()),
            );
        }
    }

    match target {
        RecordTarget::Thread => {
            state.thread = Some(event.payload.clone());
            if freshness == Freshness::Payload {
                // A reorder or a link refresh keeps the orchestrator's own
                // activity time, which the payload carries.
                if let Some(updated) = field(&event.payload, "updatedAt") {
                    state.updated_at = super::ids::Timestamp::new(updated);
                }
            }
        }
        RecordTarget::ThreadPullRequestLink => apply_pull_request_link(state, &event.payload),
        RecordTarget::ThreadVisit => apply_thread_visit(state, &event.payload),
        RecordTarget::Runs => {
            let previous = find_by_id(&state.runs, record_id(&event.payload));
            let next = preserve_run_recorded_fields(previous, &event.payload);
            upsert_by_id(&mut state.runs, next);
        }
        RecordTarget::RunPatch => patch_run(state, event),
        RecordTarget::Attempts => upsert_by_id(&mut state.attempts, event.payload.clone()),
        RecordTarget::Nodes => upsert_by_id(&mut state.nodes, event.payload.clone()),
        RecordTarget::Subagents => {
            let previous = find_by_id(&state.subagents, record_id(&event.payload));
            let next = preserve_completion_delivery(previous, &event.payload);
            upsert_by_id(&mut state.subagents, next);
        }
        RecordTarget::ProviderSessions => {
            upsert_by_id(&mut state.provider_sessions, event.payload.clone());
        }
        RecordTarget::ProviderSessionRemoved => {
            let gone = field(&event.payload, "providerSessionId").map(str::to_owned);
            state
                .provider_sessions
                .retain(|session| record_id(session) != gone.as_deref());
        }
        RecordTarget::ProviderThreads => apply_provider_thread(state, event),
        RecordTarget::ProviderTurns => {
            let previous = find_by_id(&state.provider_turns, record_id(&event.payload));
            let next = preserve_token_usage(previous, &event.payload);
            upsert_by_id(&mut state.provider_turns, next);
        }
        RecordTarget::RuntimeRequests => {
            upsert_by_id(&mut state.runtime_requests, event.payload.clone());
        }
        RecordTarget::Messages => upsert_by_id(&mut state.messages, event.payload.clone()),
        RecordTarget::TurnItems => upsert_by_id(&mut state.turn_items, event.payload.clone()),
        RecordTarget::Plans => upsert_by_id(&mut state.plans, event.payload.clone()),
        RecordTarget::CheckpointScopes => {
            upsert_by_id(&mut state.checkpoint_scopes, event.payload.clone());
        }
        RecordTarget::Checkpoints => upsert_by_id(&mut state.checkpoints, event.payload.clone()),
        RecordTarget::ContextHandoffs => {
            upsert_by_id(&mut state.context_handoffs, event.payload.clone());
        }
        RecordTarget::ContextTransfers => {
            upsert_by_id(&mut state.context_transfers, event.payload.clone());
        }
        // `checkpoint.rollback-requested`, which the original's fold returns
        // unchanged apart from the timestamps above.
        RecordTarget::None => {}
    }
}

/// Replay, for a test and for recovery.
pub fn fold(events: impl IntoIterator<Item = StoredEvent>) -> ThreadState {
    let mut state = ThreadState::default();
    for stored in events {
        apply(&mut state, &stored.event);
    }
    state
}

/// `upsertById`: replace the record with this id, else append.
fn upsert_by_id(records: &mut Vec<Value>, next: Value) {
    let id = record_id(&next).map(str::to_owned);
    match records
        .iter()
        .position(|record| record_id(record) == id.as_deref())
    {
        Some(at) => records[at] = next,
        None => records.push(next),
    }
}

fn find_by_id<'a>(records: &'a [Value], id: Option<&str>) -> Option<&'a Value> {
    let id = id?;
    records.iter().find(|record| record_id(record) == Some(id))
}

/// Copies one field from `previous` into `next` when `next` leaves it out.
fn inherit(next: &mut Map<String, Value>, previous: Option<&Value>, name: &str) {
    if next.get(name).is_some_and(|value| !value.is_null()) {
        return;
    }
    if let Some(value) = previous
        .and_then(|record| record.get(name))
        .filter(|value| !value.is_null())
    {
        next.insert(name.to_owned(), value.clone());
    }
}

fn object_of(record: &Value) -> Map<String, Value> {
    record.as_object().cloned().unwrap_or_default()
}

/// `preserveRunRecordedFields`: a lifecycle write carries the run as it was
/// read, so four fields only a dedicated command sets survive it. `output` is
/// stronger than the other three: the previous value always wins, because only
/// `run.output-submitted` may set it.
pub(super) fn preserve_run_recorded_fields(previous: Option<&Value>, next: &Value) -> Value {
    let Some(previous) = previous else {
        return next.clone();
    };
    let mut merged = object_of(next);
    inherit(&mut merged, Some(previous), "delegatedCompletion");
    inherit(
        &mut merged,
        Some(previous),
        "restartCancelledBackgroundWork",
    );
    inherit(&mut merged, Some(previous), "explicitQueue");
    if let Some(output) = previous.get("output").filter(|value| !value.is_null()) {
        merged.insert("output".to_owned(), output.clone());
    }
    Value::Object(merged)
}

/// `preserveCompletionDelivery`.
pub(super) fn preserve_completion_delivery(previous: Option<&Value>, next: &Value) -> Value {
    let mut merged = object_of(next);
    inherit(&mut merged, previous, "completionDelivery");
    Value::Object(merged)
}

/// `upsertProviderTurn`: a turn update with no usage keeps the usage it had.
pub(super) fn preserve_token_usage(previous: Option<&Value>, next: &Value) -> Value {
    let mut merged = object_of(next);
    inherit(&mut merged, previous, "tokenUsage");
    Value::Object(merged)
}

/// The two events that patch one field of one run rather than replacing it.
fn patch_run(state: &mut ThreadState, event: &DomainEvent) {
    let Some(field_name) = event.kind.patch_field() else {
        return;
    };
    let Some(run_id) = field(&event.payload, "runId").map(str::to_owned) else {
        return;
    };
    let Some(value) = event.payload.get(field_name).cloned() else {
        return;
    };
    for run in &mut state.runs {
        if record_id(run) != Some(run_id.as_str()) {
            continue;
        }
        if let Some(object) = run.as_object_mut() {
            object.insert(field_name.to_owned(), value.clone());
        }
    }
}

/// `provider-thread.updated`: upserts the thread and, when the row belongs to
/// this app thread and is not a queued placeholder, points the thread row's
/// `activeProviderThreadId` at it.
fn apply_provider_thread(state: &mut ThreadState, event: &DomainEvent) {
    let payload = &event.payload;
    let belongs = state
        .thread
        .as_ref()
        .and_then(record_id)
        .zip(field(payload, "appThreadId"))
        .is_some_and(|(thread_id, app_thread_id)| thread_id == app_thread_id);
    if belongs
        && !is_queued_placeholder(payload)
        && let Some(id) = record_id(payload).map(str::to_owned)
        && let Some(thread) = state.thread.as_mut().and_then(Value::as_object_mut)
    {
        thread.insert("activeProviderThreadId".to_owned(), Value::String(id));
    }
    let previous = find_by_id(&state.provider_threads, record_id(payload));
    let next = attribute_pending_background_tasks(payload, previous, event.base.run_id.as_ref());
    upsert_by_id(&mut state.provider_threads, next);
}

/// `isQueuedProviderThreadPlaceholder` (`orchestrationV2.ts` line 1483): a row
/// a queued run reserved and no adapter has opened yet.
pub(super) fn is_queued_placeholder(payload: &Value) -> bool {
    let null = |name: &str| payload.get(name).is_none_or(Value::is_null);
    field(payload, "status") == Some("not_loaded")
        && null("firstRunOrdinal")
        && null("nativeThreadRef")
        && null("providerSessionId")
}

/// `attributePendingBackgroundTasks`: an adapter resends a whole roster with no
/// run ids, so a task keeps the run it first appeared under, and anything still
/// unattributed takes the event's run.
pub(super) fn attribute_pending_background_tasks(
    payload: &Value,
    previous: Option<&Value>,
    run_id: Option<&super::ids::RunId>,
) -> Value {
    let Some(tasks) = payload
        .get("pendingBackgroundTasks")
        .and_then(Value::as_array)
    else {
        return payload.clone();
    };
    if tasks
        .iter()
        .all(|task| task.get("runId").is_some_and(|value| !value.is_null()))
    {
        return payload.clone();
    }
    let known: Vec<(String, Value)> = previous
        .and_then(|record| record.get("pendingBackgroundTasks"))
        .and_then(Value::as_array)
        .map(|previous| {
            previous
                .iter()
                .filter_map(|task| {
                    Some((
                        field(task, "taskId")?.to_owned(),
                        task.get("runId").cloned().unwrap_or(Value::Null),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let attributed = tasks
        .iter()
        .map(|task| {
            if task.get("runId").is_some_and(|value| !value.is_null()) {
                return task.clone();
            }
            let task_id = field(task, "taskId").unwrap_or_default();
            // A task the previous roster knew keeps its run, even when that
            // run was absent there; only an unknown task takes the event's.
            let owner = match known.iter().find(|(known_id, _)| known_id == task_id) {
                Some((_, owner)) => owner.clone(),
                None => run_id
                    .map(|run| Value::String(run.to_string()))
                    .unwrap_or(Value::Null),
            };
            if owner.is_null() {
                return task.clone();
            }
            let mut object = object_of(task);
            object.insert("runId".to_owned(), owner);
            Value::Object(object)
        })
        .collect::<Vec<_>>();
    let mut merged = object_of(payload);
    merged.insert(
        "pendingBackgroundTasks".to_owned(),
        Value::Array(attributed),
    );
    Value::Object(merged)
}

/// `applyOrchestrationV2ThreadVisit` (`orchestrationV2.ts` line 666).
pub(super) fn apply_thread_visit(state: &mut ThreadState, payload: &Value) {
    let Some(thread) = state.thread.as_mut().and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(last_visited_at) = payload.get("lastVisitedAt") {
        thread.insert("lastVisitedAt".to_owned(), last_visited_at.clone());
    }
    if let Some(opens) = payload.get("opens").filter(|value| !value.is_null()) {
        thread.insert("opens".to_owned(), opens.clone());
    }
}

/// `applyThreadPullRequestLinkUpdate`
/// (`packages/source-control-core/src/shared/threadPullRequests.ts` line 425):
/// replaces the link whose key matches, leaving the rest alone.
///
/// Gap, the same one `services/orchestration/shell.rs` records for
/// `threadPullRequestsOf`: the original compares canonical keys from the
/// source-control host registry, which resolves an authority out of the link's
/// URL. Here the key is the stored `host`/`repository`/`number` triple,
/// compared case-insensitively. A link stored under a non-canonical host
/// therefore would not match. ORCH-THREAD owns the `thread.pull-request.*`
/// commands and the registry port with them.
pub(super) fn apply_pull_request_link(state: &mut ThreadState, payload: &Value) {
    let Some(thread) = state.thread.as_mut().and_then(Value::as_object_mut) else {
        return;
    };
    let Some(links) = thread.get_mut("pullRequests").and_then(Value::as_array_mut) else {
        return;
    };
    let key = |link: &Value| {
        (
            field(link, "host").unwrap_or_default().to_lowercase(),
            field(link, "repository").unwrap_or_default().to_lowercase(),
            link.get("number").and_then(Value::as_i64),
        )
    };
    let updated = key(payload);
    for link in links.iter_mut() {
        if key(link) == updated {
            *link = payload.clone();
        }
    }
}
