//! Passive transaction seam for the five ordinary starting-to-running facts.
//! No provider is started here, and caller projection is required.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::event::{DomainEvent, StoredEvent};
use super::ids::{
    NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId, ThreadId,
};
use super::project_run_start_sqlite::project_started_root_run;
use super::run_fence_sqlite::{require_current_running_attempt, require_current_starting_attempt};
use super::store_sqlite::agent_event;

/// Trusted, already resolved identities, not fields from an RPC payload.
#[derive(Clone, Copy)]
pub struct RunStartTarget<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root_node: &'a NodeId,
    pub provider_thread: &'a ProviderThreadId,
    pub provider_session: &'a ProviderSessionId,
    pub instance: &'a ProviderInstanceId,
    pub driver: &'a str,
}

/// Apply the exact existing-row ordinary start projection before any provider
/// call. This passive seam does not claim a lease or enable a public handler.
pub fn persist_ordinary_root_start(
    store: &Store,
    target: &RunStartTarget<'_>,
    events: &[DomainEvent; 5],
) -> Stored<Vec<StoredEvent>> {
    write_ordinary_root_start(store, *target, events, |tx, rows| {
        project_started_root_run(tx, target, rows)
    })
}

/// The original provider-start service does this write before invoking its
/// adapter. The caller supplies the projection implementation and still owns
/// post-commit delivery, leases, and publication. Appends no receipt or effect.
pub fn write_ordinary_root_start(
    store: &Store,
    target: RunStartTarget<'_>,
    events: &[DomainEvent; 5],
    apply_projection: impl FnOnce(&Transaction<'_>, &[StoredEvent]) -> Stored<()>,
) -> Stored<Vec<StoredEvent>> {
    let [session, provider_thread, run, attempt, node] = events;
    let occurred_at = run.base.occurred_at.as_str();
    let valid_binding = |event: &DomainEvent| {
        event.thread_id() == target.thread
            && event.base.provider_instance_id.as_ref() == Some(target.instance)
            && event.base.occurred_at.as_str() == occurred_at
            && event.base.raw_event_id.is_none()
    };
    if !events.iter().all(valid_binding)
        || !occurred_at.ends_with('Z')
        || occurred_at.parse::<jiff::Timestamp>().is_err()
        || events.each_ref().map(|event| event.kind.as_str())
            != [
                "provider-session.updated",
                "provider-thread.updated",
                "run.updated",
                "run-attempt.updated",
                "node.updated",
            ]
        || [session, provider_thread].iter().any(|event| {
            event.base.run_id.is_some()
                || event.base.node_id.is_some()
                || event.base.driver.as_deref() != Some(target.driver)
        })
        || [run, attempt, node].iter().any(|event| {
            event.base.run_id.as_ref() != Some(target.run)
                || event.base.node_id.as_ref() != Some(target.root_node)
                || event.base.driver.is_some()
                || event.payload["status"] != "running"
        })
        || session.payload["id"] != target.provider_session.as_str()
        || session.payload["status"] != "ready"
        || provider_thread.payload["id"] != target.provider_thread.as_str()
        || provider_thread.payload["appThreadId"] != target.thread.as_str()
        || provider_thread.payload["providerSessionId"] != target.provider_session.as_str()
        || provider_thread.payload["status"] != "active"
        || run.payload["id"] != target.run.as_str()
        || run.payload["threadId"] != target.thread.as_str()
        || run.payload["activeAttemptId"] != target.attempt.as_str()
        || attempt.payload["id"] != target.attempt.as_str()
        || attempt.payload["runId"] != target.run.as_str()
        || node.payload["id"] != target.root_node.as_str()
        || node.payload["runId"] != target.run.as_str()
    {
        return Err(StoreError("invalid ordinary root start event batch".into()));
    }

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_starting_attempt(&tx, target.thread, target.run, target.attempt)?;
    let agent_events = events.iter().map(agent_event).collect::<Vec<_>>();
    let rows = EventStore::append_in_transaction(&tx, None, &agent_events)?;
    let stored = rows
        .into_iter()
        .zip(events)
        .map(|(row, event)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
                .ok_or_else(|| StoreError("invalid root start event sequence".into()))?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event: event.clone(),
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    apply_projection(&tx, &stored)?;
    require_current_running_attempt(&tx, target.thread, target.run, target.attempt)?;
    tx.commit()?;
    Ok(stored)
}
