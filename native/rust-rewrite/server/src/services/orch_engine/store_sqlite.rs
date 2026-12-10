//! Single-thread SQLite commit seam. Not registered with an RPC or a worker.
//!
//! The caller must supply the actual projection writer before using this in an
//! engine adapter. Notifications and cancellation signals belong after commit.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::{AgentEvent, EventStore},
    receipts::{Aggregate, Receipt, ReceiptStore},
};
use super::command::ServerCommand;
use super::event::{DomainEvent, StoredEvent};
use super::ids::{EffectId, ThreadId};
use super::outbox_sqlite::SqliteOutbox;
use super::store::{CommitInput, Committed};

/// What a caller may publish or signal only after the transaction commits.
pub struct SqliteCommitted {
    pub result: Committed,
    pub cancelled_effect_ids: Vec<EffectId>,
}

/// Persist one accepted, thread-local command against the original schema.
/// This is not a substitute for the multi-thread fork/delegation path, event
/// normalization, projection implementation, or authorization at the RPC edge.
pub fn commit_single_thread(
    store: &Store,
    input: CommitInput<'_>,
    apply_projection: impl FnOnce(&Transaction<'_>, &[StoredEvent]) -> Stored<()>,
) -> Stored<SqliteCommitted> {
    if fork_source(input.command).is_some() {
        return Err(StoreError(
            "command is outside the single-thread commit scope".into(),
        ));
    }
    commit_inner(store, input, false, None, apply_projection)
}

/// The engine's ordinary commit: turn-item positions are normalized before the
/// append (`EventSink.normalizeEvents`) and every event is folded into the
/// projection rows in the same transaction.
///
/// A fork that groups an ungrouped source also rewrites the source's thread
/// row, so a fork's or merge-back's events may name its source thread too.
pub fn commit_projected(store: &Store, input: CommitInput<'_>) -> Stored<SqliteCommitted> {
    let source = fork_source(input.command);
    commit_inner(
        store,
        input,
        true,
        source.as_ref(),
        super::projection_sqlite::apply_stored,
    )
}

/// The `sourceThreadId` of `thread.fork` and `thread.merge_back`, which key on
/// their target thread.
fn fork_source(command: &ServerCommand) -> Option<ThreadId> {
    match command.type_tag() {
        "thread.fork" | "thread.merge_back" => command.opt_id_field("sourceThreadId").ok()?,
        _ => None,
    }
}

fn commit_inner(
    store: &Store,
    input: CommitInput<'_>,
    normalize: bool,
    source: Option<&ThreadId>,
    apply_projection: impl FnOnce(&Transaction<'_>, &[StoredEvent]) -> Stored<()>,
) -> Stored<SqliteCommitted> {
    let thread = input.command.thread_id();
    let id = input.command.command_id();
    if input
        .events
        .iter()
        .any(|event| event.thread_id() != thread && Some(event.thread_id()) != source)
        || input
            .effects
            .iter()
            .any(|effect| &effect.thread_id != thread || &effect.command_id != id)
    {
        return Err(StoreError(
            "command is outside the single-thread commit scope".into(),
        ));
    }
    let now = input
        .accepted_at
        .as_str()
        .parse::<jiff::Timestamp>()
        .map_err(|_| StoreError("invalid accepted-at timestamp".into()))?;
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let receipts = ReceiptStore::on_connection(&tx);
    let mut receipt = Receipt {
        command_id: id.as_str().to_owned(),
        aggregate_kind: Aggregate::Thread,
        aggregate_id: thread.as_str().to_owned(),
        command_type: input.command.type_tag().to_owned(),
        accepted_at: input.accepted_at.as_str().to_owned(),
        result_sequence: 0,
        status: "accepted".into(),
        error: None,
    };
    if !receipts.insert_if_absent(&receipt)? {
        let existing = receipts
            .get(id.as_str())?
            .ok_or_else(|| StoreError("duplicate receipt not found".into()))?;
        let sequence = sequence_number(existing.result_sequence)?;
        tx.commit()?;
        return Ok(SqliteCommitted {
            result: Committed {
                committed: false,
                sequence,
                stored_events: Vec::new(),
            },
            cancelled_effect_ids: Vec::new(),
        });
    }
    let mut events = input.events.to_vec();
    if normalize {
        super::projection_sqlite::normalize_turn_items(&tx, &mut events)?;
    }
    let rows: Vec<_> = events.iter().map(agent_event).collect();
    let appended = EventStore::append_in_transaction(&tx, Some(id.as_str()), &rows)?;
    let stored_events: Vec<_> = appended
        .iter()
        .zip(&events)
        .map(|(row, event)| {
            Ok(StoredEvent {
                sequence: sequence_number(row.sequence)?,
                command_id: Some(id.clone()),
                event: event.clone(),
            })
        })
        .collect::<Stored<_>>()?;
    receipt.result_sequence = match appended.last() {
        Some(last) => last.sequence,
        None => EventStore::new(store).latest_agent_sequence(Some(thread.as_str()))?,
    };
    let sequence = sequence_number(receipt.result_sequence)?;
    apply_projection(&tx, &stored_events)?;
    SqliteOutbox::enqueue_in(&tx, input.effects, now)?;
    receipts.upsert(&receipt)?;
    let cancelled_effect_ids = match input.cancel_unsettled {
        Some(cancel) => {
            SqliteOutbox::cancel_in(&tx, thread, &cancel.effect_kinds, &cancel.reason, now)?
        }
        None => Vec::new(),
    };
    tx.commit()?;
    Ok(SqliteCommitted {
        result: Committed {
            committed: true,
            sequence,
            stored_events,
        },
        cancelled_effect_ids,
    })
}

fn sequence_number(value: i64) -> Stored<u64> {
    u64::try_from(value).map_err(|_| StoreError("negative event sequence".into()))
}

pub(crate) fn agent_event(event: &DomainEvent) -> AgentEvent {
    let base = &event.base;
    AgentEvent {
        id: base.id.as_str().to_owned(),
        thread_id: base.thread_id.as_str().to_owned(),
        event_type: event.kind.as_str().to_owned(),
        occurred_at: base.occurred_at.as_str().to_owned(),
        payload: event.payload.clone(),
        run_id: base.run_id.as_ref().map(|id| id.as_str().to_owned()),
        node_id: base.node_id.as_ref().map(|id| id.as_str().to_owned()),
        driver: base.driver.clone(),
        provider_instance_id: base
            .provider_instance_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        raw_event_id: base.raw_event_id.as_ref().map(|id| id.as_str().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::{
        command::ServerCommand,
        effect::{CancelUnsettled, EffectRequest, PendingEffect},
        event::{EventBase, EventKind},
        ids::{EffectId, EventId, ThreadId, Timestamp},
    };
    use serde_json::json;

    const NOW: &str = "2026-01-01T00:00:00Z";

    fn fixture(id: &str, thread: &str) -> (ServerCommand, DomainEvent, PendingEffect) {
        let command = ServerCommand::decode_client(&json!({
            "type": "thread.stop", "commandId": id, "threadId": thread
        }))
        .unwrap();
        let event = DomainEvent::new(
            EventBase::server(
                EventId::new(format!("event-{id}")),
                command.thread_id().clone(),
                Timestamp::new(NOW),
            ),
            EventKind::parse("thread.archived").unwrap(),
            json!({"id": thread, "updatedAt": NOW}),
        );
        let effect = PendingEffect {
            id: EffectId::new(format!("effect-{id}")),
            command_id: command.command_id().clone(),
            thread_id: command.thread_id().clone(),
            request: EffectRequest::decode(
                &json!({"type": "thread-title.generate", "kind": {"type": "regenerate"}}),
            )
            .unwrap(),
            available_at: None,
        };
        (command, event, effect)
    }

    fn store_at(path: &std::path::Path) -> Store {
        let store = Store::open(path).unwrap();
        store
            .connection()
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS projection_probe (sequence INTEGER NOT NULL UNIQUE)",
            )
            .unwrap();
        store
    }

    fn apply(tx: &Transaction<'_>, stored: &[StoredEvent]) -> Stored<()> {
        for event in stored {
            tx.execute("INSERT INTO projection_probe VALUES (?1)", [event.sequence])?;
        }
        Ok(())
    }

    fn count(store: &Store, table: &str) -> i64 {
        store
            .connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[test]
    fn commit_and_cancel_survive_reopen_and_duplicate_never_projects_twice() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(dir.path());
        let (command, event, effect) = fixture("first", "thread-1");
        let (stop, _, _) = fixture("stop", "thread-1");
        let effects = [effect];
        let events = [event];
        let committed = commit_single_thread(
            &store,
            CommitInput {
                command: &command,
                accepted_at: Timestamp::new(NOW),
                events: &events,
                effects: &effects,
                cancel_unsettled: None,
            },
            apply,
        )
        .unwrap();
        assert!(committed.result.committed);
        assert_eq!(committed.result.stored_events[0].event, events[0]);
        let sequence = committed.result.sequence;
        let cancellation = CancelUnsettled {
            effect_kinds: vec![effects[0].request.kind],
            reason: "Stopped".into(),
        };
        let cancelled = commit_single_thread(
            &store,
            CommitInput {
                command: &stop,
                accepted_at: Timestamp::new(NOW),
                events: &[],
                effects: &[],
                cancel_unsettled: Some(&cancellation),
            },
            apply,
        )
        .unwrap();
        assert_eq!(cancelled.result.sequence, sequence);
        assert_eq!(cancelled.cancelled_effect_ids, vec![effects[0].id.clone()]);
        drop(store);

        let store = Store::open(dir.path()).unwrap();
        let replayed = commit_single_thread(
            &store,
            CommitInput {
                command: &command,
                accepted_at: Timestamp::new(NOW),
                events: &events,
                effects: &effects,
                cancel_unsettled: None,
            },
            |_, _| panic!("duplicate must not project"),
        )
        .unwrap();
        assert!(!replayed.result.committed);
        assert_eq!(replayed.result.sequence, sequence);
        assert!(replayed.result.stored_events.is_empty());
        assert_eq!(count(&store, "projection_probe"), 1);
        assert_eq!(count(&store, "orchestration_events"), 1);
        assert_eq!(count(&store, "orchestration_command_receipts"), 2);
        assert_eq!(count(&store, "orchestration_v2_effect_outbox"), 1);
        let status: String = store
            .connection()
            .query_row(
                "SELECT status FROM orchestration_v2_effect_outbox",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "cancelled");
    }

    #[test]
    fn late_outbox_error_rolls_back_receipt_events_projection_and_effects() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_at(dir.path());
        let (command, event, effect) = fixture("rollback", "thread-1");
        let mut broken = effect.clone().at(Timestamp::new("invalid"));
        broken.id = EffectId::new("broken");
        let result = commit_single_thread(
            &store,
            CommitInput {
                command: &command,
                accepted_at: Timestamp::new(NOW),
                events: &[event],
                effects: &[effect, broken],
                cancel_unsettled: None,
            },
            apply,
        );
        assert!(result.is_err());
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        for table in [
            "projection_probe",
            "orchestration_events",
            "orchestration_command_receipts",
            "orchestration_v2_effect_outbox",
        ] {
            assert_eq!(count(&store, table), 0, "{table}");
        }
    }

    #[test]
    fn rejects_cross_thread_plan_before_writes() {
        let store = Store::open_memory().unwrap();
        let (command, mut event, _) = fixture("scope", "thread-1");
        event.base.thread_id = ThreadId::new("thread-2");
        let result = commit_single_thread(
            &store,
            CommitInput {
                command: &command,
                accepted_at: Timestamp::new(NOW),
                events: &[event],
                effects: &[],
                cancel_unsettled: None,
            },
            |_, _| panic!("scope mismatch must not project"),
        );
        assert!(result.is_err());
        assert_eq!(count(&store, "orchestration_command_receipts"), 0);
    }
}
