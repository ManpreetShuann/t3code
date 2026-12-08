//! Passive transaction seam for the five ordinary starting-to-running facts.
//! No provider is started here, and caller projection is required.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::event::{DomainEvent, StoredEvent};
use super::ids::{
    IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId,
    RunId, ThreadId, Timestamp,
};
use super::project_run_start_sqlite::project_started_root_run;
use super::project_session_binding_sqlite::{SessionBindingTarget, project_ready_session_binding};
use super::run_fence_sqlite::{require_current_running_attempt, require_current_starting_attempt};
use super::run_start::{ResolvedRootStart, RootStartScope, plan_started_root_run};
use super::start_claim_delivery_sqlite::{StartDeliveryClaim, require_current_start_claim};
use super::start_snapshot_sqlite::load_ordinary_start_snapshot;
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

/// Load and plan an ordinary start under the same immediate transaction as
/// the startup append and projection. Resolved provider records and scope
/// arrive from a trusted fixture caller. A separate live-attempt/lease check
/// still belongs immediately before adapter delivery, not inside this write.
pub fn prepare_and_persist_ordinary_root_start(
    store: &Store,
    scope: RootStartScope<'_>,
    resolved: ResolvedRootStart<'_>,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    prepare_and_persist(store, None, scope, resolved, started_at, ids, false)
}

/// Load, plan and apply startup under the same transaction as the durable
/// claim check. The adapter caller still rechecks the lease before delivery.
pub fn prepare_and_persist_claimed_ordinary_root_start(
    store: &Store,
    claim: &StartDeliveryClaim<'_>,
    scope: RootStartScope<'_>,
    resolved: ResolvedRootStart<'_>,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    prepare_and_persist(store, Some(claim), scope, resolved, started_at, ids, false)
}

/// A bound ACP owner records the actual session attachment in the same
/// writer transaction as the checked first root startup.
pub(super) fn prepare_and_persist_claimed_bound_root_start(
    store: &Store,
    claim: &StartDeliveryClaim<'_>,
    scope: RootStartScope<'_>,
    resolved: ResolvedRootStart<'_>,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    prepare_and_persist(store, Some(claim), scope, resolved, started_at, ids, true)
}

fn prepare_and_persist(
    store: &Store,
    claim: Option<&StartDeliveryClaim<'_>>,
    scope: RootStartScope<'_>,
    resolved: ResolvedRootStart<'_>,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
    attach_session: bool,
) -> Stored<Vec<StoredEvent>> {
    let target = RunStartTarget {
        thread: scope.thread,
        run: scope.run,
        attempt: scope.attempt,
        root_node: scope.root_node,
        provider_thread: scope.provider_thread,
        provider_session: scope.provider_session,
        instance: scope.instance,
        driver: scope.driver,
    };
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    if let Some(claim) = claim {
        require_current_start_claim(&tx, claim, &target)?;
    }
    require_current_starting_attempt(&tx, target.thread, target.run, target.attempt)?;
    let snapshot = load_ordinary_start_snapshot(&tx, &target, scope.checkpoint_scope)?;
    let events = plan_started_root_run(&snapshot, scope, resolved, started_at, ids)
        .map_err(|_| StoreError("ordinary root start is outside the supported startup".into()))?;
    let mut stored = write_ordinary_root_start_in(&tx, target, &events, |tx, rows| {
        project_started_root_run(tx, &target, rows)
    })?;
    if attach_session {
        let kind = super::event::EventKind::parse("provider-session.attached")
            .ok_or_else(|| StoreError("unknown bound ACP session attachment".into()))?;
        let event = DomainEvent::new(
            super::event::EventBase::server(
                ids.next_event_id(),
                target.thread.clone(),
                started_at.clone(),
            )
            .with_provider(target.driver, target.instance.clone()),
            kind,
            events[0].payload.clone(),
        );
        let rows = EventStore::append_in_transaction(&tx, None, &[agent_event(&event)])?;
        let [row] = rows.as_slice() else {
            return Err(StoreError("missing bound ACP session attachment".into()));
        };
        let attachment = StoredEvent {
            sequence: u64::try_from(row.sequence)
                .map_err(|_| StoreError("invalid bound ACP attachment sequence".into()))?,
            command_id: None,
            event,
        };
        project_ready_session_binding(
            &tx,
            &SessionBindingTarget {
                thread: target.thread,
                session: target.provider_session,
                instance: target.instance,
                driver: target.driver,
            },
            std::slice::from_ref(&attachment),
        )?;
        stored.push(attachment);
    }
    tx.commit()?;
    Ok(stored)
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
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let stored = write_ordinary_root_start_in(&tx, target, events, apply_projection)?;
    tx.commit()?;
    Ok(stored)
}

pub(super) fn write_ordinary_root_start_in(
    tx: &Transaction<'_>,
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

    require_current_starting_attempt(tx, target.thread, target.run, target.attempt)?;
    let agent_events = events.iter().map(agent_event).collect::<Vec<_>>();
    let rows = EventStore::append_in_transaction(tx, None, &agent_events)?;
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
    apply_projection(tx, &stored)?;
    require_current_running_attempt(tx, target.thread, target.run, target.attempt)?;
    Ok(stored)
}
