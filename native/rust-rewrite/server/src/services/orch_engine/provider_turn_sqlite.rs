//! Passive event/projection transaction for one normalized completed provider
//! turn. The separate ordinary root settlement runs after this commits.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::event::{DomainEvent, StoredEvent};
use super::ids::RunAttemptId;
use super::ingest::TextBinding;
use super::project_provider_turn_sqlite::project_completed_provider_turn;
use super::run_fence_sqlite::require_current_running_attempt;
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
