//! Atomic persisted inputs for a future original thread projection.
//!
//! A native catalog thread has no original provider/model binding or runtime
//! mode. Neither a fixture preference nor a generated session key proves any
//! of those required fields. This is an internal read, not a wire payload.

use rusqlite::OptionalExtension;
use time::OffsetDateTime;

use super::{
    MAX_TITLE_BYTES, ProjectStore, StoreError, Thread, previous_sequence, safe_title_characters,
    valid_id,
};

#[derive(Debug, Eq, PartialEq)]
pub struct OriginalThreadPin {
    pub observed_at: OffsetDateTime,
    pub order_key: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct OriginalThreadMetadata {
    pub thread: Thread,
    pub created_at: Option<OffsetDateTime>,
    pub updated_at: Option<OffsetDateTime>,
    pub archived_at: Option<OffsetDateTime>,
    pub pin: Option<OriginalThreadPin>,
    pub has_native_preview_turns: bool,
    pub has_native_provider_identity: bool,
}

fn decode_date(millis: i64) -> Result<OffsetDateTime, StoreError> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .map_err(|_| StoreError::Storage)
}

impl ProjectStore {
    /// Read only one known thread and its bounded metadata. There is no event
    /// sequence in the result: the native catalog receipt sequence is not an
    /// original stream cursor.
    pub fn original_thread_metadata(
        &self,
        thread_id: &str,
    ) -> Result<OriginalThreadMetadata, StoreError> {
        if !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let sequence = previous_sequence(&tx)?;
        let (
            thread,
            created,
            updated,
            archived,
            pinned,
            order_key,
            pin_sequence,
            preview,
            provider,
        ) = tx
            .query_row(
                "SELECT t.project_id, t.title, t.archived_sequence,
                        t.created_at_ms, t.updated_at_ms, t.archived_at_ms,
                        p.pinned_at_ms, p.order_key, p.pin_sequence,
                        EXISTS (SELECT 1 FROM chat_turns c WHERE c.thread_id = t.id),
                        EXISTS (SELECT 1 FROM native_provider_sessions s WHERE s.thread_id = t.id)
                 FROM threads t LEFT JOIN native_thread_pins p ON p.thread_id = t.id
                 WHERE t.id = ?1 AND EXISTS (SELECT 1 FROM projects j WHERE j.id = t.project_id)",
                [thread_id],
                |row| {
                    Ok((
                        Thread {
                            id: thread_id.to_owned(),
                            project_id: row.get(0)?,
                            title: row.get(1)?,
                            archived_sequence: row.get(2)?,
                        },
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, Option<i64>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<u64>>(8)?,
                        row.get(9)?,
                        row.get(10)?,
                    ))
                },
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if !valid_id(&thread.project_id)
            || thread.title.is_empty()
            || thread.title.len() > MAX_TITLE_BYTES
            || thread.title.trim() != thread.title
            || !safe_title_characters(&thread.title)
            || thread
                .archived_sequence
                .is_some_and(|archive| !(1..=sequence).contains(&archive))
            || (created.is_some() && updated.is_none())
            || (archived.is_some() && thread.archived_sequence.is_none())
        {
            return Err(StoreError::Storage);
        }
        let pin = match (pinned, pin_sequence, order_key) {
            (None, None, None) => None,
            (Some(millis), Some(pin_sequence), order_key)
                if (1..=sequence).contains(&pin_sequence)
                    && order_key.as_ref().is_none_or(|key| {
                        !key.is_empty()
                            && key.len() <= 128
                            && key.trim() == key
                            && safe_title_characters(key)
                    }) =>
            {
                Some(OriginalThreadPin {
                    observed_at: decode_date(millis)?,
                    order_key,
                })
            }
            _ => return Err(StoreError::Storage),
        };
        let result = OriginalThreadMetadata {
            thread,
            created_at: created.map(decode_date).transpose()?,
            updated_at: updated.map(decode_date).transpose()?,
            archived_at: archived.map(decode_date).transpose()?,
            pin,
            has_native_preview_turns: preview,
            has_native_provider_identity: provider,
        };
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_project_store::{Command, ThreadPinCommand};
    use tempfile::tempdir;
    use uuid::Uuid;

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    #[test]
    fn only_reads_persisted_metadata_and_preserves_unknown_legacy_dates() {
        let directory = tempdir().unwrap();
        let project_id = id();
        let thread_id = id();
        let archived_sequence;
        {
            let store = ProjectStore::open(directory.path()).unwrap();
            assert_eq!(
                store.original_thread_metadata("bad"),
                Err(StoreError::Invalid)
            );
            assert_eq!(
                store.original_thread_metadata(&thread_id),
                Err(StoreError::NotFound)
            );
            store
                .dispatch(Command::ProjectCreate {
                    command_id: id(),
                    project_id: project_id.clone(),
                    title: "Project".into(),
                })
                .unwrap();
            store
                .dispatch(Command::ThreadCreate {
                    command_id: id(),
                    project_id: project_id.clone(),
                    thread_id: thread_id.clone(),
                    title: "Native thread".into(),
                })
                .unwrap();
            let fresh = store.original_thread_metadata(&thread_id).unwrap();
            assert_eq!(fresh.thread.project_id, project_id);
            assert!(fresh.created_at.is_some());
            assert_eq!(fresh.created_at, fresh.updated_at);
            assert!(!fresh.has_native_preview_turns && !fresh.has_native_provider_identity);
            assert_eq!(fresh.pin, None);
            assert_eq!(fresh.archived_at, None);
            store
                .dispatch_thread_pin(ThreadPinCommand::Pin {
                    command_id: id(),
                    thread_id: thread_id.clone(),
                    order_key: Some("in-order".into()),
                })
                .unwrap();
            archived_sequence = store
                .dispatch(Command::ThreadArchive {
                    command_id: id(),
                    thread_id: thread_id.clone(),
                })
                .unwrap()
                .sequence;
        }
        let store = ProjectStore::open(directory.path()).unwrap();
        let result = store.original_thread_metadata(&thread_id).unwrap();
        assert_eq!(result.thread.archived_sequence, Some(archived_sequence));
        assert!(result.archived_at.is_some());
        assert_eq!(result.pin.unwrap().order_key.as_deref(), Some("in-order"));

        let conn = store.connect(true).unwrap();
        conn.execute(
            "UPDATE threads SET created_at_ms = NULL, updated_at_ms = NULL, archived_at_ms = NULL
             WHERE id = ?1",
            [&thread_id],
        )
        .unwrap();
        let legacy = store.original_thread_metadata(&thread_id).unwrap();
        assert_eq!(legacy.thread.archived_sequence, Some(archived_sequence));
        assert_eq!(
            (legacy.created_at, legacy.updated_at, legacy.archived_at),
            (None, None, None)
        );
        conn.execute(
            "UPDATE threads SET created_at_ms = 1 WHERE id = ?1",
            [&thread_id],
        )
        .unwrap();
        assert_eq!(
            store.original_thread_metadata(&thread_id),
            Err(StoreError::Storage)
        );
    }
}
