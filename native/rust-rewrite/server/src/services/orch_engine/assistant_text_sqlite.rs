//! Atomically append and project a small batch of normalized assistant facts
//! without treating them as accepted client commands.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::event::{DomainEvent, StoredEvent};
use super::ids::RunAttemptId;
use super::ingest::TextBinding;
use super::project_text_sqlite::{
    AssistantMessageProvenance, project_plain_assistant_messages_with_provenance,
};
use super::run_fence_sqlite::require_current_running_attempt;
use super::store_sqlite::agent_event;

const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;

/// Writes one normalized plain message fact, or one partial/final pair for
/// the same message. The caller has already validated the adapter source.
/// Neither a command receipt nor a notification is created here.
pub fn persist_plain_assistant_text(
    store: &Store,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[DomainEvent],
) -> Stored<Vec<StoredEvent>> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let stored = persist_plain_assistant_text_in(&tx, binding, attempt, events)?;
    tx.commit()?;
    Ok(stored)
}

/// Write normalized text under the caller's existing transaction. The
/// public writer and atomic wire settlement share exactly the same fences.
pub(super) fn persist_plain_assistant_text_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[DomainEvent],
) -> Stored<Vec<StoredEvent>> {
    persist_assistant_text_with_provenance(
        tx,
        binding,
        attempt,
        events,
        AssistantMessageProvenance::Legacy,
    )
}

/// Accept only the exact bound first-turn final message after the trusted
/// completion normalizer has stamped the original provider provenance.
pub(super) fn persist_bound_acp_assistant_text_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    event: &DomainEvent,
) -> Stored<Vec<StoredEvent>> {
    persist_bound_provider_message_in(tx, binding, attempt, 1, event)
}

pub(super) fn persist_bound_acp_second_assistant_text_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    event: &DomainEvent,
) -> Stored<Vec<StoredEvent>> {
    persist_bound_provider_message_in(tx, binding, attempt, 2, event)
}

fn persist_bound_provider_message_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    ordinal: u64,
    event: &DomainEvent,
) -> Stored<Vec<StoredEvent>> {
    let Some(turn) = binding.provider_turn else {
        return Err(unsupported());
    };
    if binding.driver != "acp"
        || turn.as_str() != format!("acp-text-turn:{attempt}:{ordinal}")
        || event.payload["id"] != format!("acp-text-reply:{turn}")
        || event.payload["streaming"] != false
    {
        return Err(unsupported());
    }
    persist_assistant_text_with_provenance(
        tx,
        binding,
        attempt,
        std::slice::from_ref(event),
        AssistantMessageProvenance::BoundAcpProvider,
    )
}

fn persist_assistant_text_with_provenance(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[DomainEvent],
    provenance: AssistantMessageProvenance,
) -> Stored<Vec<StoredEvent>> {
    if !(1..=2).contains(&events.len())
        || !binding
            .provider_thread
            .is_some_and(|id| entity(id.as_str()))
        || !binding.provider_turn.is_some_and(|id| entity(id.as_str()))
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            binding.driver,
            binding.instance.as_str(),
        ]
        .into_iter()
        .all(entity)
        || !events
            .iter()
            .all(|event| bounded_fact(event, binding, provenance))
    {
        return Err(unsupported());
    }

    if let [partial, final_fact] = events
        && (partial.base.id == final_fact.base.id
            || partial.payload["id"] != final_fact.payload["id"]
            || partial.payload["streaming"] != true
            || final_fact.payload["streaming"] != false)
    {
        return Err(unsupported());
    }

    require_current_running_attempt(tx, binding.thread, binding.run, attempt)?;
    let rows = events.iter().map(agent_event).collect::<Vec<_>>();
    let appended = EventStore::append_in_transaction(tx, None, &rows)?;
    let stored = appended
        .into_iter()
        .zip(events)
        .map(|(row, event)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|sequence| (1..=MAX_SAFE_SEQUENCE).contains(sequence))
                .ok_or_else(|| StoreError("invalid assistant-text event sequence".into()))?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event: event.clone(),
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    project_plain_assistant_messages_with_provenance(tx, binding, &stored, provenance)?;
    Ok(stored)
}

/// Bound the raw record before EventStore serializes it. The projector
/// additionally verifies timestamp order, settled-state and row ownership.
fn bounded_fact(
    event: &DomainEvent,
    binding: &TextBinding<'_>,
    provenance: AssistantMessageProvenance,
) -> bool {
    let base = &event.base;
    let fields = &event.payload;
    event.kind.as_str() == "message.updated"
        && &base.thread_id == binding.thread
        && base.run_id.as_ref() == Some(binding.run)
        && base.node_id.as_ref() == Some(binding.node)
        && base.driver.as_deref() == Some(binding.driver)
        && base.provider_instance_id.as_ref() == Some(binding.instance)
        && entity(base.id.as_str())
        && base
            .raw_event_id
            .as_ref()
            .is_none_or(|id| entity(id.as_str()))
        && timestamp(base.occurred_at.as_str())
        && provenance.accepts(fields)
        && fields["id"].as_str().is_some_and(entity)
        && fields["threadId"] == binding.thread.as_str()
        && fields["runId"] == binding.run.as_str()
        && fields["nodeId"] == binding.node.as_str()
        && fields["role"] == "assistant"
        && fields["text"]
            .as_str()
            .is_some_and(|text| text.len() <= MAX_TEXT_BYTES)
        && fields["streaming"].is_boolean()
        && fields["attachments"].as_array().is_some_and(Vec::is_empty)
        && fields["createdAt"].as_str().is_some_and(timestamp)
        && fields["updatedAt"].as_str().is_some_and(timestamp)
}

fn timestamp(value: &str) -> bool {
    value.len() <= 64 && value.ends_with('Z') && value.parse::<jiff::Timestamp>().is_ok()
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn unsupported() -> StoreError {
    StoreError("unsupported plain assistant facts".into())
}
