//! Early read-only lookup for ordinary single-thread commands. A missing
//! receipt is not authorization to dispatch; the eventual writer must still
//! fence the command and check idempotency in its own transaction.

use super::super::orchestration::{
    db::Store as SqliteStore,
    events::{EventStore, ReadQuery},
};
use super::command::ServerCommand;
use super::commit::DispatchResult;
use super::errors::Rejection;
use super::store::ReceiptStatus;
use super::store_read_sqlite::{
    MAX_COMMAND_REPLAY_EVENTS, decode_stored_event, read_command_events, read_thread_receipt,
};

/// Return an exact prior accepted result or the stored same-thread rejection.
/// Only genuine receipt absence is a miss. Unsupported and inconsistent
/// markers are sticky failures, so the caller cannot treat them as permission
/// to start provider work again.
pub fn read_early_thread_replay(
    store: &SqliteStore,
    command: &ServerCommand,
) -> Result<Option<DispatchResult>, Rejection> {
    let refuse = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    let tag = command.type_tag();
    // The original gives these slices cross-thread/cascading behavior. This
    // helper deliberately does not replay those commands even if a historic
    // instance happened to touch only one thread.
    if matches!(
        tag,
        "thread.fork"
            | "thread.merge_back"
            | "thread.archive"
            | "thread.unarchive"
            | "thread.delete"
    ) || tag.starts_with("delegated_task.")
    {
        return Err(refuse());
    }

    // Read receipt, replays and any receipt-only anchor in one snapshot.
    // A caller that already established a SQLite transaction owns that scope.
    let transaction = if store.connection().is_autocommit() {
        Some(
            store
                .connection()
                .unchecked_transaction()
                .map_err(|_| refuse())?,
        )
    } else {
        None
    };
    let result = read_in_snapshot(store, command, refuse);
    if let Some(transaction) = transaction {
        transaction.commit().map_err(|_| refuse())?;
    }
    result
}

fn read_in_snapshot(
    store: &SqliteStore,
    command: &ServerCommand,
    refuse: impl Fn() -> Rejection + Copy,
) -> Result<Option<DispatchResult>, Rejection> {
    let thread = command.thread_id();
    let id = command.command_id();
    let receipt = read_thread_receipt(store, thread, id).map_err(|_| refuse())?;

    // Examine only the bounded indexed metadata before loading payloads.
    // EventStore excludes projects and older streams, but those rows must
    // still prevent a miss or partial replay when they share this command ID.
    let (count, scoped): (usize, usize) = store
        .connection()
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE
                WHEN aggregate_kind = 'thread' AND stream_id = ?2
                  AND application_event_version = 2 AND sequence > 0
                THEN 1 ELSE 0 END), 0)
             FROM (SELECT aggregate_kind, stream_id, application_event_version, sequence
                   FROM orchestration_events INDEXED BY idx_orch_events_command_id
                   WHERE command_id = ?1 LIMIT ?3)",
            rusqlite::params![id.as_str(), thread.as_str(), MAX_COMMAND_REPLAY_EVENTS + 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| refuse())?;
    if count != scoped || count > MAX_COMMAND_REPLAY_EVENTS {
        return Err(refuse());
    }
    let Some(receipt) = receipt else {
        return if count == 0 { Ok(None) } else { Err(refuse()) };
    };
    if receipt.command_type != command.type_tag() {
        return Err(refuse());
    }
    let events = EventStore::new(store);
    let stored_events = read_command_events(&events, id).map_err(|_| refuse())?;
    if stored_events.len() != count
        || stored_events
            .iter()
            .any(|row| row.event.thread_id() != thread)
    {
        return Err(refuse());
    }
    let sequence = receipt.result_sequence;
    if let Some(last) = stored_events.last() {
        if receipt.status != ReceiptStatus::Accepted || last.sequence != sequence {
            return Err(refuse());
        }
    } else if sequence != 0 {
        // Pinned receipt-only commands store their thread's current high-water.
        // Validate the precise marker, rather than using today's high-water or
        // accepting a missing tail as an empty result. A pruned marker fails closed.
        let bound = i64::try_from(sequence).map_err(|_| refuse())?;
        let mut rows = events
            .read_agent_events(&ReadQuery {
                after_sequence: bound - 1,
                through_sequence: Some(bound),
                thread_id: Some(thread.as_str().to_owned()),
                limit: Some(1),
                ..ReadQuery::default()
            })
            .map_err(|_| refuse())?;
        let marker = rows.pop().ok_or_else(refuse)?;
        let marker = decode_stored_event(marker).map_err(|_| refuse())?;
        if marker.sequence != sequence || marker.command_id.as_ref() == Some(id) {
            return Err(refuse());
        }
    }

    if receipt.status == ReceiptStatus::Rejected {
        return Err(Rejection::CommandPreviouslyRejected {
            command_id: id.clone(),
            command_type: command.type_tag().to_owned(),
            detail: receipt
                .error
                .unwrap_or_else(|| "Previously rejected.".to_owned()),
        });
    }
    Ok(Some(DispatchResult {
        sequence,
        stored_events,
        replayed: true,
    }))
}
