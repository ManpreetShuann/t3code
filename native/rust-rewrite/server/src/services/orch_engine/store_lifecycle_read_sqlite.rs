//! Scoped thread-row read for snapshot-guarded lifecycle planning.
//! It does not load derived state, run records, or provider sessions.

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

use super::super::orchestration::db::{StoreError, Stored};
use super::ids::ThreadId;

const MAX_THREAD_PAYLOAD_BYTES: i64 = 512 * 1024;

/// A validated record and the original SQL bytes, not reserialized JSON.
/// Compare the exact string inside the commit transaction before projecting.
#[derive(Debug)]
pub struct LifecycleSnapshot {
    raw_payload: String,
    record: Value,
}

impl LifecycleSnapshot {
    pub fn raw_payload(&self) -> &str {
        &self.raw_payload
    }

    pub fn record(&self) -> &Value {
        &self.record
    }
}

/// Missing and tombstoned threads are not eligible lifecycle snapshots.
/// Malformed, oversized, or inconsistent rows fail closed.
pub fn load_lifecycle_snapshot(
    connection: &Connection,
    thread: &ThreadId,
) -> Stored<Option<LifecycleSnapshot>> {
    let row = connection
        .query_row(
            "SELECT archived_at, CASE WHEN length(CAST(payload_json AS BLOB)) <= ?2
                     THEN payload_json END
             FROM orchestration_v2_projection_threads
             WHERE thread_id = ?1 AND deleted_at IS NULL",
            (thread.as_str(), MAX_THREAD_PAYLOAD_BYTES),
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?;
    let Some((archived, raw)) = row else {
        return Ok(None);
    };
    let raw_payload =
        raw.ok_or_else(|| StoreError("thread projection exceeds snapshot limit".into()))?;
    let record: Value = serde_json::from_str(&raw_payload)
        .map_err(|_| StoreError("invalid thread projection snapshot".into()))?;
    let expected_archive = archived
        .as_ref()
        .map_or(Value::Null, |value| Value::from(value.as_str()));
    if record.get("id").and_then(Value::as_str) != Some(thread.as_str())
        || record.get("archivedAt") != Some(&expected_archive)
        || record.get("deletedAt") != Some(&Value::Null)
    {
        return Err(StoreError("inconsistent thread projection snapshot".into()));
    }
    Ok(Some(LifecycleSnapshot {
        raw_payload,
        record,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orchestration::db::Store;

    const TIME: &str = "2026-12-01T12:00:00Z";

    fn insert(store: &Store, id: &str, data: &str, archived: Option<&str>, deleted: Option<&str>) {
        store.connection().execute(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
              created_at, updated_at, archived_at, deleted_at, payload_json)
             VALUES (?1, 'project', 'thread', 'fixture', 'full-access', 'default', ?2, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, TIME, archived, deleted, data],
        ).unwrap();
    }

    #[test]
    fn keeps_raw_bytes_and_distinguishes_missing_or_tombstoned_thread() {
        let store = Store::open_memory().unwrap();
        let raw = "{ \"id\": \"active\", \"archivedAt\": null, \"deletedAt\": null }";
        insert(&store, "active", raw, None, None);
        insert(&store, "deleted", "not JSON", None, Some(TIME));
        let loaded = load_lifecycle_snapshot(store.connection(), &ThreadId::new("active"))
            .unwrap()
            .unwrap();
        assert_eq!(loaded.raw_payload(), raw);
        assert_eq!(loaded.record()["id"], "active");
        for id in ["deleted", "missing"] {
            assert!(
                load_lifecycle_snapshot(store.connection(), &ThreadId::new(id))
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn rejects_malformed_oversized_and_cross_thread_payloads() {
        let store = Store::open_memory().unwrap();
        insert(&store, "malformed", "not JSON", None, None);
        insert(
            &store,
            "cross",
            r#"{"id":"other","archivedAt":null,"deletedAt":null}"#,
            None,
            None,
        );
        insert(
            &store,
            "inconsistent",
            r#"{"id":"inconsistent","archivedAt":null,"deletedAt":null}"#,
            Some(TIME),
            None,
        );
        let oversized = format!(
            "{{\"id\":\"large\",\"archivedAt\":null,\"deletedAt\":null,\"title\":\"{}\"}}",
            "é".repeat(270_000)
        );
        insert(&store, "large", &oversized, None, None);
        for id in ["malformed", "cross", "inconsistent", "large"] {
            assert!(
                load_lifecycle_snapshot(store.connection(), &ThreadId::new(id)).is_err(),
                "{id}"
            );
        }
    }
}
