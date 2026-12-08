//! Bounded, lossless SQLite replay for one generated ACP owner. Read all
//! scoped events, not just text events, so a cursor never jumps past a kind
//! whose pinned wire projection has not been implemented.

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::{
    bound_acp_owned_store::BoundAcpOwnedStore,
    event::{DomainEvent, StoredEvent},
    ids::{CommandId, ProjectId, ProviderInstanceId, ThreadId},
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;
const MAX_ROWS: usize = 32;
const MAX_ROW_BYTES: usize = 96 * 1024;
const MAX_PAGE_BYTES: usize = 192 * 1024;

pub(super) struct OwnedThreadReplayPage {
    pub(super) rows: Vec<StoredEvent>,
    /// No later scoped row existed at this read transaction's snapshot. A
    /// later poll must still start from the actually ACKed row sequence.
    pub(super) caught_up: bool,
}

/// Access is available only through the private, already-scoped owner.
/// Before calling, its authenticated actor must match the requested thread
/// and serialize this read with its own writes. Never use a global high-water
/// integer as the cursor: the pinned replay frontier is an actual local row.
pub(super) fn read_owned_thread_replay(
    owned: &BoundAcpOwnedStore,
    after_sequence: u64,
) -> Stored<OwnedThreadReplayPage> {
    read_scope(
        owned.store(),
        owned.thread(),
        owned.project(),
        owned.instance(),
        after_sequence,
    )
}

fn read_scope(
    store: &Store,
    thread: &ThreadId,
    project: &ProjectId,
    instance: &ProviderInstanceId,
    after_sequence: u64,
) -> Stored<OwnedThreadReplayPage> {
    if !valid_sequence(after_sequence) {
        return Err(refused());
    }
    let cursor = i64::try_from(after_sequence).map_err(|_| refused())?;
    let tx = store.connection().unchecked_transaction()?;
    let initial: Option<(i64, i64)> = tx
        .query_row(
            "SELECT stream_version, application_event_version FROM orchestration_events
             WHERE sequence=?1 AND aggregate_kind='thread' AND stream_id=?2",
            params![cursor, thread.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((mut version, 2)) = initial else {
        return Err(refused());
    };
    if version < 0 || u64::try_from(version).map_err(|_| refused())? >= after_sequence {
        return Err(refused());
    }

    let (rows, caught_up) = {
        // Include every application-event-version so an unsupported scoped
        // row cannot disappear under a SQL filter. Bound raw allocations
        // before reading them. SQLite-generated IDs are ASCII-shaped in this
        // lane; Rust checks the normalized contents below.
        let mut sql = tx.prepare(
            "SELECT sequence, stream_version, application_event_version,
                CASE WHEN length(CAST(event_id AS BLOB)) <= 256 THEN event_id END,
                CASE WHEN command_id IS NULL THEN NULL
                     WHEN length(CAST(command_id AS BLOB)) <= 256 THEN command_id ELSE '' END,
                CASE WHEN length(CAST(event_type AS BLOB)) <= 128 THEN event_type END,
                CASE WHEN length(CAST(occurred_at AS BLOB)) <= 64 THEN occurred_at END,
                CASE WHEN length(CAST(payload_json AS BLOB)) <= ?3 THEN payload_json END,
                CASE WHEN length(CAST(metadata_json AS BLOB)) <= 4096 THEN metadata_json END
             FROM orchestration_events
             WHERE aggregate_kind='thread' AND stream_id=?1 AND sequence > ?2
             ORDER BY sequence LIMIT ?4",
        )?;
        let mut input = sql.query(params![
            thread.as_str(),
            cursor,
            MAX_ROW_BYTES as i64,
            MAX_ROWS as i64 + 1
        ])?;
        let mut rows = Vec::new();
        let mut last_sequence = after_sequence;
        let mut budget = MAX_PAGE_BYTES;
        let mut caught_up = true;
        while let Some(row) = input.next()? {
            let sequence = u64::try_from(row.get::<_, i64>(0)?).map_err(|_| refused())?;
            let next_version: i64 = row.get(1)?;
            if sequence <= last_sequence
                || !valid_sequence(sequence)
                || version.checked_add(1) != Some(next_version)
                || row.get::<_, i64>(2)? != 2
            {
                return Err(refused());
            }

            let id: String = row.get::<_, Option<_>>(3)?.ok_or_else(refused)?;
            let command: Option<String> = row.get(4)?;
            let kind: String = row.get::<_, Option<_>>(5)?.ok_or_else(refused)?;
            let stamp: String = row.get::<_, Option<_>>(6)?.ok_or_else(refused)?;
            let payload_raw: String = row.get::<_, Option<_>>(7)?.ok_or_else(refused)?;
            let metadata_raw: String = row.get::<_, Option<_>>(8)?.ok_or_else(refused)?;
            let bytes = payload_raw.len()
                + metadata_raw.len()
                + id.len()
                + kind.len()
                + stamp.len()
                + command.as_ref().map_or(0, String::len)
                + 256;
            let event = decode_row(
                thread,
                project,
                instance,
                &id,
                &kind,
                &stamp,
                &payload_raw,
                &metadata_raw,
            )?;
            if let Some(command) = &command
                && !safe_token(command, 256)
            {
                return Err(refused());
            }
            if rows.len() == MAX_ROWS || bytes > budget {
                caught_up = false;
                break;
            }
            budget -= bytes;
            rows.push(StoredEvent {
                sequence,
                command_id: command.map(CommandId::new),
                event,
            });
            last_sequence = sequence;
            version = next_version;
        }
        (rows, caught_up)
    };
    tx.commit()?;
    Ok(OwnedThreadReplayPage { rows, caught_up })
}

#[allow(
    clippy::too_many_arguments,
    reason = "untrusted raw event columns are checked together"
)]
fn decode_row(
    thread: &ThreadId,
    project: &ProjectId,
    instance: &ProviderInstanceId,
    id: &str,
    kind: &str,
    stamp: &str,
    payload_raw: &str,
    metadata_raw: &str,
) -> Stored<DomainEvent> {
    if !safe_token(id, 256) || !stamp.ends_with('Z') || stamp.parse::<jiff::Timestamp>().is_err() {
        return Err(refused());
    }
    let mut wire = json!({"id":id,"threadId":thread,"type":kind,"occurredAt":stamp});
    let wire_map = wire.as_object_mut().ok_or_else(refused)?;
    let payload = decode_canonical_object(payload_raw)?;
    let meta = decode_canonical_object(metadata_raw)?;
    if payload
        .get("threadId")
        .is_some_and(|v| v.as_str() != Some(thread.as_str()))
        || payload
            .get("projectId")
            .is_some_and(|v| v.as_str() != Some(project.as_str()))
        || payload.contains_key("promptSequence")
        || !identity_projection(kind, payload.get("type").and_then(Value::as_str))
    {
        return Err(refused());
    }
    for (key, value) in meta {
        let word = value
            .as_str()
            .filter(|v| safe_token(v, 256))
            .ok_or_else(refused)?;
        match key.as_str() {
            "driver" if word == "acp" => (),
            "providerInstanceId" if word == instance.as_str() => (),
            "runId" | "nodeId" | "rawEventId" => (),
            _ => return Err(refused()),
        }
        wire_map.insert(key, value);
    }
    wire_map.insert("payload".into(), Value::Object(payload));
    let event = DomainEvent::decode(&wire).map_err(|_| refused())?;
    if event.to_wire() != wire {
        return Err(refused());
    }
    Ok(event)
}

/// Rust's event writer emits exactly these canonical JSON objects. Re-encode
/// before accepting so duplicate keys cannot be silently folded in a damaged
/// log. Never fall back to {} or restore a subagent's anchored prompt here.
fn decode_canonical_object(raw: &str) -> Stored<serde_json::Map<String, Value>> {
    let value: Value = serde_json::from_str(raw).map_err(|_| refused())?;
    if serde_json::to_string(&value).map_err(|_| refused())? != raw {
        return Err(refused());
    }
    let Value::Object(object) = value else {
        return Err(refused());
    };
    Ok(object)
}

/// Keep in lockstep with the original signed RPC helper: do not ship an
/// event requiring the pinned projection's redaction/truncation transforms.
fn identity_projection(kind: &str, item: Option<&str>) -> bool {
    match kind {
        "thread.created"
        | "thread.metadata-updated"
        | "run.created"
        | "run.updated"
        | "run-attempt.created"
        | "run-attempt.updated"
        | "node.updated"
        | "provider-session.attached"
        | "provider-session.updated"
        | "provider-thread.updated"
        | "provider-turn.updated"
        | "checkpoint-scope.created"
        | "message.updated" => true,
        "turn-item.updated" => matches!(
            item,
            Some(
                "user_message"
                    | "assistant_message"
                    | "run_interrupt_request"
                    | "run_interrupt_result"
            )
        ),
        _ => false,
    }
}

fn valid_sequence(value: u64) -> bool {
    (1..=MAX_SAFE_SEQUENCE).contains(&value)
}

fn safe_token(value: &str, limit: usize) -> bool {
    !value.is_empty()
        && value.len() <= limit
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn refused() -> StoreError {
    StoreError("the exact owned thread replay is unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orchestration::events::{AgentEvent, EventStore};

    fn append(store: &Store, id: &str, thread: &str, kind: &str, payload: Value) -> u64 {
        let event = AgentEvent {
            id: id.into(),
            thread_id: thread.into(),
            event_type: kind.into(),
            occurred_at: "2026-12-08T12:00:00.000Z".into(),
            payload,
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
        };
        EventStore::new(store).append(None, &[event]).unwrap()[0].sequence as u64
    }

    fn read(store: &Store, seq: u64) -> Stored<OwnedThreadReplayPage> {
        read_scope(
            store,
            &ThreadId::new("thread"),
            &ProjectId::new("project"),
            &ProviderInstanceId::new("provider"),
            seq,
        )
    }

    #[test]
    fn bound_replay_keeps_real_global_sequences_and_refuses_a_missing_local_row() {
        let store = Store::open_memory().unwrap();
        let cursor = append(&store, "genesis", "thread", "thread.created", json!({}));
        let unrelated = append(&store, "foreign", "other", "thread.created", json!({}));
        let assistant = append(
            &store,
            "item",
            "thread",
            "turn-item.updated",
            json!({
                "threadId":"thread","type":"assistant_message","text":"Hello"
            }),
        );
        assert_eq!(assistant, unrelated + 1);
        let empty = read(&store, assistant).unwrap();
        assert!(empty.caught_up && empty.rows.is_empty());
        let page = read(&store, cursor).unwrap();
        assert!(page.caught_up);
        assert_eq!(page.rows[0].sequence, assistant);
        assert_eq!(page.rows[0].event.payload["text"], "Hello");
        assert!(read(&store, unrelated).is_err());
        append(&store, "later", "thread", "message.updated", json!({}));
        store
            .connection()
            .execute("DELETE FROM orchestration_events WHERE event_id='item'", [])
            .unwrap();
        assert!(read(&store, cursor).is_err());
    }

    #[test]
    fn bound_replay_refuses_unknown_projection_or_lossy_json() {
        let store = Store::open_memory().unwrap();
        let cursor = append(&store, "genesis", "thread", "thread.created", json!({}));
        append(
            &store,
            "unknown",
            "thread",
            "thread.metadata-updated",
            json!({}),
        );
        store
            .connection()
            .execute(
                "UPDATE orchestration_events SET payload_json=?1 WHERE event_id='unknown'",
                [r#"{"a":1,"a":2}"#],
            )
            .unwrap();
        assert!(read(&store, cursor).is_err());
        store.connection().execute(
            "UPDATE orchestration_events SET payload_json='{}', event_type='subagent.updated' WHERE event_id='unknown'",
            [],
        ).unwrap();
        assert!(read(&store, cursor).is_err());
    }
}
