//! Passive event/projection transactions for normalized provider-turn facts.
//! Persisting an observation is separate from settling the root run.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::event::{DomainEvent, StoredEvent};
use super::ids::{ProviderTurnId, RunAttemptId};
use super::ingest::TextBinding;
use super::project_provider_turn_sqlite::{
    project_completed_provider_turn, project_interrupted_provider_turn,
};
use super::project_running_provider_turn_sqlite::project_running_provider_turn;
use super::run_fence_sqlite::require_current_running_attempt;
use super::run_start_sqlite::RunStartTarget;
use super::start_claim_delivery_sqlite::{
    StartDeliveryClaim, require_claimed_ordinary_start_delivery,
};
use super::store_sqlite::agent_event;

/// The caller has already validated the adapter source. Persist that one
/// provider fact and exact existing-row projection together, without a command
/// receipt or publication. No provider turn is started or stopped here.
pub fn persist_completed_provider_turn(
    store: &Store,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    event: &DomainEvent,
) -> Stored<StoredEvent> {
    if event.kind.as_str() != "provider-turn.updated" {
        return Err(StoreError(
            "expected one completed provider-turn event".into(),
        ));
    }
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, binding.thread, binding.run, attempt)?;
    let row = EventStore::append_in_transaction(&tx, None, &[agent_event(event)])?
        .pop()
        .ok_or_else(|| StoreError("completed provider-turn append returned no event".into()))?;
    let sequence = u64::try_from(row.sequence)
        .ok()
        .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
        .ok_or_else(|| StoreError("invalid completed provider-turn sequence".into()))?;
    let stored = StoredEvent {
        sequence,
        command_id: None,
        event: event.clone(),
    };
    project_completed_provider_turn(&tx, binding, attempt, std::slice::from_ref(&stored))?;
    tx.commit()?;
    Ok(stored)
}

/// Append an observed interruption and update the exact provider-turn row.
/// This does not settle the application run or acknowledge an outbox effect.
pub fn persist_interrupted_provider_turn(
    store: &Store,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    event: &DomainEvent,
) -> Stored<StoredEvent> {
    if event.kind.as_str() != "provider-turn.updated" || event.payload["status"] != "interrupted" {
        return Err(StoreError(
            "expected one interrupted provider-turn event".into(),
        ));
    }
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, binding.thread, binding.run, attempt)?;
    let row = EventStore::append_in_transaction(&tx, None, &[agent_event(event)])?
        .pop()
        .ok_or_else(|| StoreError("interrupted provider-turn append returned no event".into()))?;
    let sequence = u64::try_from(row.sequence)
        .ok()
        .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
        .ok_or_else(|| StoreError("invalid interrupted provider-turn sequence".into()))?;
    let stored = StoredEvent {
        sequence,
        command_id: None,
        event: event.clone(),
    };
    project_interrupted_provider_turn(&tx, binding, attempt, std::slice::from_ref(&stored))?;
    tx.commit()?;
    Ok(stored)
}

/// Recheck the caller's exact start claim and atomically persist the first
/// observed running turn with its projection. The caller still must check
/// its claim immediately before calling the adapter; this writer never calls
/// an adapter or modifies the attempt/root's optional turn links.
pub fn persist_claimed_running_provider_turn(
    store: &Store,
    claim: &StartDeliveryClaim<'_>,
    target: &RunStartTarget<'_>,
    provider_turn: &ProviderTurnId,
    native_thread_id: &str,
    event: &DomainEvent,
) -> Stored<StoredEvent> {
    if event.kind.as_str() != "provider-turn.updated" || event.payload["status"] != "running" {
        return Err(StoreError(
            "expected the first running provider-turn event".into(),
        ));
    }
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_claimed_ordinary_start_delivery(&tx, claim, target)?;
    let row = EventStore::append_in_transaction(&tx, None, &[agent_event(event)])?
        .pop()
        .ok_or_else(|| StoreError("running provider-turn append returned no event".into()))?;
    let sequence = u64::try_from(row.sequence)
        .ok()
        .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
        .ok_or_else(|| StoreError("invalid running provider-turn sequence".into()))?;
    let stored = StoredEvent {
        sequence,
        command_id: None,
        event: event.clone(),
    };
    project_running_provider_turn(
        &tx,
        target,
        provider_turn,
        native_thread_id,
        std::slice::from_ref(&stored),
    )?;
    tx.commit()?;
    Ok(stored)
}
