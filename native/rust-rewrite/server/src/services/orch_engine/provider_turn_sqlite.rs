//! Passive event/projection transactions for normalized running and completed
//! provider turns. Ordinary root settlement follows the completed fact.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::event::{DomainEvent, StoredEvent};
use super::ids::{ProviderTurnId, RunAttemptId};
use super::ingest::TextBinding;
use super::project_provider_turn_sqlite::project_completed_provider_turn;
use super::project_running_provider_turn_sqlite::project_running_provider_turn;
use super::run_fence_sqlite::require_current_running_attempt;
use super::run_start_sqlite::RunStartTarget;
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

/// Persist the first observed running turn's event and original existing-scope
/// projection atomically. This does not call the provider, update attempt or
/// node links, or replace the runner's before/after-call ownership checks.
pub fn persist_running_provider_turn(
    store: &Store,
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
