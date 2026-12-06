//! Read-side seam for bounded command replay. No RPC or Store registration.
//!
//! EventStore restores stored prompt anchors and selects the domain event's
//! metadata fields before returning rows. This adapter validates those
//! observable values, not raw SQLite JSON that EventStore has already decoded.

use serde_json::Value;

use super::super::orchestration::events::{EventStore, ReadQuery, StoredEvent as SqliteEvent};
use super::errors::StoreError;
use super::event::{DomainEvent, StoredEvent};
use super::ids::CommandId;
use super::store::Stored;

/// A replay is all-or-nothing. Reserve one additional row to detect overflow.
pub const MAX_COMMAND_REPLAY_EVENTS: usize = 512;
const MAX_WIRE_SEQUENCE: i64 = 9_007_199_254_740_991;

fn invalid_row() -> StoreError {
    StoreError("malformed orchestration event row".into())
}

fn canonical_id(text: &str) -> bool {
    !text.is_empty()
        && text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == text
        && !text.contains('\0')
}

fn provider_slug(text: &str) -> bool {
    let mut chars = text.bytes();
    text.len() <= 64
        && chars.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && chars.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Convert a legacy read row without dropping invalid optional metadata, and
/// keep the original command and stream metadata on the engine event.
pub fn decode_stored_event(row: SqliteEvent) -> Stored<StoredEvent> {
    if !(1..=MAX_WIRE_SEQUENCE).contains(&row.sequence)
        || row
            .command_id
            .as_deref()
            .is_some_and(|id| !canonical_id(id))
    {
        return Err(invalid_row());
    }
    let object = row.event.as_object().ok_or_else(invalid_row)?;
    for field in ["id", "threadId"] {
        if !object
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(canonical_id)
        {
            return Err(invalid_row());
        }
    }
    for field in [
        "runId",
        "nodeId",
        "rawEventId",
        "driver",
        "providerInstanceId",
    ] {
        let valid = if matches!(field, "driver" | "providerInstanceId") {
            provider_slug
        } else {
            canonical_id
        };
        if object
            .get(field)
            .is_some_and(|value| !value.as_str().is_some_and(valid))
        {
            return Err(invalid_row());
        }
    }
    if !object.get("payload").is_some_and(Value::is_object)
        || !object
            .get("occurredAt")
            .and_then(Value::as_str)
            .is_some_and(|value| value.parse::<jiff::Timestamp>().is_ok())
    {
        return Err(invalid_row());
    }
    let event = DomainEvent::decode(&row.event).map_err(|_| invalid_row())?;
    let sequence = u64::try_from(row.sequence).map_err(|_| invalid_row())?;
    Ok(StoredEvent {
        sequence,
        command_id: row.command_id.map(CommandId::new),
        event,
    })
}

/// Read all agent events written by a single command, or fail without returning
/// a partial result. The legacy convenience read has no overall row cap. This
/// caps rows, not the size of an individual stored payload.
pub fn read_command_events(
    events: &EventStore<'_>,
    command_id: &CommandId,
) -> Stored<Vec<StoredEvent>> {
    let id = command_id.as_str();
    if !canonical_id(id) {
        return Err(StoreError("invalid orchestration replay command id".into()));
    }
    let rows = events.read_agent_events(&ReadQuery {
        // Bypass the public default's positive safe-integer filter so
        // malformed sequence numbers that SQLite surfaces are rejected here.
        after_sequence: i64::MIN,
        through_sequence: Some(i64::MAX),
        command_id: Some(id.to_owned()),
        limit: Some((MAX_COMMAND_REPLAY_EVENTS + 1) as i64),
        ..ReadQuery::default()
    })?;
    if rows.len() > MAX_COMMAND_REPLAY_EVENTS {
        return Err(StoreError(
            "orchestration command replay exceeds event limit".into(),
        ));
    }
    let mut previous = 0;
    rows.into_iter()
        .map(|row| {
            if row.command_id.as_deref() != Some(id) {
                return Err(invalid_row());
            }
            let event = decode_stored_event(row)?;
            if event.sequence <= previous {
                return Err(invalid_row());
            }
            previous = event.sequence;
            Ok(event)
        })
        .collect()
}
