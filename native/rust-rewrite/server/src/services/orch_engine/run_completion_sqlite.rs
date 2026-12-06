//! Transaction seam for a planned ordinary root completion. It is not an RPC
//! or a worker: nothing executes the checkpoint effect or publishes events here.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::checkpoint_intent::checkpoint_capture_effect;
use super::event::StoredEvent;
use super::ids::{CheckpointScopeId, RunAttemptId, RunId, ThreadId};
use super::outbox_sqlite::SqliteOutbox;
use super::project_run_completion_sqlite::project_completed_root_run;
use super::run_completion::{CompletedRootRunPlan, RootCompletionScope};
use super::run_fence_sqlite::require_current_running_attempt;
use super::store_sqlite::agent_event;

pub struct CompletionTarget<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub checkpoint_scope: &'a CheckpointScopeId,
}

/// Compose the ordinary-root event writer with its existing-row SQLite projection.
/// This entry point is intentionally not called by a live engine/service yet.
pub fn persist_ordinary_root_completion(
    store: &Store,
    scope: &RootCompletionScope<'_>,
    plan: &CompletedRootRunPlan,
) -> Stored<Vec<StoredEvent>> {
    write_ordinary_root_completion(
        store,
        CompletionTarget {
            thread: scope.thread,
            run: scope.run,
            attempt: scope.attempt,
            checkpoint_scope: scope.checkpoint_scope,
        },
        plan,
        |tx, rows| project_completed_root_run(tx, scope, rows),
    )
}

/// Appends the planned facts and pending checkpoint in one transaction, with
/// the caller's projection writer. Unlike command dispatch, provider completion
/// does not invent a command receipt or assign its checkpoint command ID to its
/// events. The current attempt and a completed projection are checked on this
/// same writer transaction. Publishing and waking the outbox are caller work
/// after success; neither happens here.
pub fn write_ordinary_root_completion(
    store: &Store,
    target: CompletionTarget<'_>,
    plan: &CompletedRootRunPlan,
    apply_projection: impl FnOnce(&Transaction<'_>, &[StoredEvent]) -> Stored<()>,
) -> Stored<Vec<StoredEvent>> {
    let [attempt, run, node, provider] = &plan.events;
    let check_scope = |event: &super::event::DomainEvent| event.thread_id() == target.thread;
    if !plan.events.iter().all(check_scope)
        || [
            attempt.kind.as_str(),
            run.kind.as_str(),
            node.kind.as_str(),
            provider.kind.as_str(),
        ] != [
            "run-attempt.updated",
            "run.updated",
            "node.updated",
            "provider-thread.updated",
        ]
        || [attempt, run, node].iter().any(|event| {
            event.base.run_id.as_ref() != Some(target.run) || event.payload["status"] != "completed"
        })
        || attempt.payload["id"] != target.attempt.as_str()
        || run.payload["id"] != target.run.as_str()
        || run.payload["activeAttemptId"] != target.attempt.as_str()
        || node.payload["checkpointScopeId"] != target.checkpoint_scope.as_str()
        || provider.payload["status"] != "idle"
    {
        return Err(StoreError("invalid ordinary root completion plan".into()));
    }
    let effect = checkpoint_capture_effect(
        &plan.checkpoint,
        target.thread,
        target.run,
        target.checkpoint_scope,
    )
    .map_err(|_| StoreError("invalid root completion checkpoint intent".into()))?;
    let now = run
        .base
        .occurred_at
        .as_str()
        .parse::<jiff::Timestamp>()
        .map_err(|_| StoreError("invalid root completion timestamp".into()))?;

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, target.thread, target.run, target.attempt)?;
    let rows = plan.events.iter().map(agent_event).collect::<Vec<_>>();
    let rows = EventStore::append_in_transaction(&tx, None, &rows)?;
    let stored = rows
        .iter()
        .zip(&plan.events)
        .map(|(row, domain)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
                .ok_or_else(|| StoreError("invalid root completion sequence".into()))?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event: domain.clone(),
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    apply_projection(&tx, &stored)?;
    require_completed_attempt(&tx, &target)?;
    SqliteOutbox::enqueue_in(&tx, &[effect], now)?;
    tx.commit()?;
    Ok(stored)
}

fn require_completed_attempt(tx: &Transaction<'_>, target: &CompletionTarget<'_>) -> Stored<()> {
    let matches: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_runs
            WHERE run_id = ?1 AND thread_id = ?2 AND status = 'completed'
              AND CASE WHEN typeof(payload_json) = 'text'
                            AND length(CAST(payload_json AS BLOB)) <= 524288
                            AND json_valid(payload_json)
                       THEN json_extract(payload_json, '$.status') = 'completed'
                            AND json_extract(payload_json, '$.activeAttemptId') = ?3
                            AND json_extract(payload_json, '$.id') = ?1
                            AND json_extract(payload_json, '$.threadId') = ?2
                       ELSE 0 END
        )",
        (
            target.run.as_str(),
            target.thread.as_str(),
            target.attempt.as_str(),
        ),
        |row| row.get(0),
    )?;
    if !matches {
        return Err(StoreError(
            "root completion projection did not settle the fenced attempt".into(),
        ));
    }
    Ok(())
}
