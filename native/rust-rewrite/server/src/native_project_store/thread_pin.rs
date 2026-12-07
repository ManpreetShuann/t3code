//! Durable pin metadata for app-owned catalog threads. It neither changes
//! archive state nor reads or modifies provider sessions or conversation data.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    MAX_THREADS, ProjectStore, Receipt, ReceiptSlot, StoreError, dates, previous_sequence,
    reserve_receipt, safe_title_characters, valid_id,
};

const MAX_ORDER_KEY_BYTES: usize = 128;

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum ThreadPinCommand {
    #[serde(rename = "thread.pin")]
    Pin {
        command_id: String,
        thread_id: String,
        #[serde(
            default,
            deserialize_with = "present_order_key",
            skip_serializing_if = "Option::is_none"
        )]
        order_key: Option<String>,
    },
    #[serde(rename = "thread.unpin")]
    Unpin {
        command_id: String,
        thread_id: String,
    },
}

fn present_order_key<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    // Pinned schema optional does not mean nullable.
    String::deserialize(deserializer).map(Some)
}

impl ThreadPinCommand {
    fn ids(&self) -> (&str, &str) {
        match self {
            Self::Pin {
                command_id,
                thread_id,
                ..
            }
            | Self::Unpin {
                command_id,
                thread_id,
            } => (command_id, thread_id),
        }
    }

    fn normalize(&mut self) -> Result<(), StoreError> {
        let (command_id, thread_id) = self.ids();
        if !valid_id(command_id) || !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        if let Self::Pin {
            order_key: Some(key),
            ..
        } = self
        {
            let normalized = key.trim();
            if key.len() > MAX_ORDER_KEY_BYTES
                || normalized.is_empty()
                || !safe_title_characters(key)
            {
                return Err(StoreError::Invalid);
            }
            *key = normalized.to_owned();
        }
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ThreadPinSnapshot {
    pub sequence: u64,
    pub pins: Vec<ThreadPinRow>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPinRow {
    pub thread_id: String,
    pub pinned_at: String,
    pub order_key: Option<String>,
    pub archived: bool,
}

impl ProjectStore {
    pub fn dispatch_thread_pin(&self, command: ThreadPinCommand) -> Result<Receipt, StoreError> {
        self.dispatch_thread_pin_with_clock(command, OffsetDateTime::now_utc)
    }

    fn dispatch_thread_pin_with_clock(
        &self,
        mut command: ThreadPinCommand,
        read_clock: impl FnOnce() -> OffsetDateTime,
    ) -> Result<Receipt, StoreError> {
        command.normalize()?;
        let normalized = serde_json::to_vec(&command).map_err(|_| StoreError::Invalid)?;
        let (command_id, thread_id) = command.ids();
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sequence = match reserve_receipt(&tx, command_id, &normalized)? {
            ReceiptSlot::Replay(receipt) => return Ok(receipt),
            ReceiptSlot::New(sequence) => sequence,
        };
        let archived: bool = tx
            .query_row(
                "SELECT archived_sequence IS NOT NULL FROM threads WHERE id = ?1",
                [thread_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if archived {
            // The active preview cannot modify a dormant archived pin. An
            // exact receipt replay still returns the already committed result.
            return Err(StoreError::Conflict);
        }
        let already_pinned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_thread_pins WHERE thread_id = ?1)",
            [thread_id],
            |row| row.get(0),
        )?;
        let changed = match (&command, already_pinned) {
            (ThreadPinCommand::Pin { order_key, .. }, false) => {
                let observed = dates::observed_millis(read_clock())?;
                tx.execute(
                    "INSERT INTO native_thread_pins
                        (thread_id, pinned_at_ms, order_key, pin_sequence) VALUES (?1, ?2, ?3, ?4)",
                    params![thread_id, observed, order_key, sequence],
                )?;
                Some(observed)
            }
            (ThreadPinCommand::Unpin { .. }, true) => {
                let observed = dates::observed_millis(read_clock())?;
                tx.execute(
                    "DELETE FROM native_thread_pins WHERE thread_id = ?1",
                    [thread_id],
                )?;
                Some(observed)
            }
            _ => None,
        };
        if let Some(observed) = changed {
            tx.execute(
                "UPDATE threads SET updated_at_ms = ?2 WHERE id = ?1",
                params![thread_id, observed],
            )?;
        }
        tx.commit()?;
        Ok(Receipt { sequence })
    }

    pub(crate) fn move_thread_pin(
        &self,
        command_id: &str,
        project_id: &str,
        thread_id: &str,
        neighbor_thread_id: &str,
        expected_sequence: u64,
    ) -> Result<Receipt, StoreError> {
        if ![command_id, project_id, thread_id, neighbor_thread_id]
            .into_iter()
            .all(valid_id)
            || thread_id == neighbor_thread_id
        {
            return Err(StoreError::Invalid);
        }
        let normalized = serde_json::to_vec(&serde_json::json!({
            "type": "native.thread.pin.move",
            "commandId": command_id,
            "projectId": project_id,
            "threadId": thread_id,
            "neighborThreadId": neighbor_thread_id,
            "expectedSequence": expected_sequence,
        }))
        .map_err(|_| StoreError::Invalid)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sequence = match reserve_receipt(&tx, command_id, &normalized)? {
            ReceiptSlot::Replay(receipt) => return Ok(receipt),
            ReceiptSlot::New(sequence) => sequence,
        };
        // Replay precedes CAS. Any rejected new move rolls back its receipt.
        if sequence.checked_sub(1) != Some(expected_sequence) {
            return Err(StoreError::Conflict);
        }
        let mut pins = {
            let mut query = tx.prepare(
                "SELECT p.thread_id
                 FROM native_thread_pins p JOIN threads t ON t.id=p.thread_id
                 WHERE t.project_id=?1 AND t.archived_sequence IS NULL
                 ORDER BY p.order_key IS NULL, p.order_key COLLATE BINARY, p.pin_sequence DESC, p.thread_id
                 LIMIT ?2",
            )?;
            query
                .query_map(params![project_id, MAX_THREADS + 1], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<Result<Vec<_>, _>>()?
        };
        if pins.len() as u64 > MAX_THREADS {
            return Err(StoreError::Limit);
        }
        let source = pins
            .iter()
            .position(|id| id == thread_id)
            .ok_or(StoreError::Conflict)?;
        let neighbor = pins
            .iter()
            .position(|id| id == neighbor_thread_id)
            .ok_or(StoreError::Conflict)?;
        if source.abs_diff(neighbor) != 1 {
            return Err(StoreError::Conflict);
        }
        pins.swap(source, neighbor);
        // Fixed-width binary ranks also work for equal or NULL prior keys.
        // Do not change original pin time, archive state, or other projects.
        let mut update =
            tx.prepare("UPDATE native_thread_pins SET order_key=?2 WHERE thread_id=?1")?;
        for (index, id) in pins.iter().enumerate() {
            if update.execute(params![id, format!("native-rank:{index:016x}")])? != 1 {
                return Err(StoreError::Storage);
            }
        }
        drop(update);
        tx.commit()?;
        Ok(Receipt { sequence })
    }

    /// One atomic sequence and pin list, separate from the existing metadata
    /// response. The client may hide dormant archived rows without destroying
    /// their stored pin.
    pub fn thread_pins(&self) -> Result<ThreadPinSnapshot, StoreError> {
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let sequence = previous_sequence(&tx)?;
        let pins = {
            let mut statement = tx.prepare(
                "SELECT native_thread_pins.thread_id, pinned_at_ms, order_key,
                        threads.archived_sequence IS NOT NULL, pin_sequence
                 FROM native_thread_pins JOIN threads ON threads.id = native_thread_pins.thread_id
                 ORDER BY threads.archived_sequence IS NOT NULL, order_key IS NULL,
                          order_key COLLATE BINARY, pin_sequence DESC, native_thread_pins.thread_id
                 LIMIT ?1",
            )?;
            let mut rows = statement.query([MAX_THREADS + 1])?;
            let mut pins = Vec::new();
            while let Some(row) = rows.next()? {
                if pins.len() as u64 >= MAX_THREADS {
                    return Err(StoreError::Limit);
                }
                let thread_id: String = row.get(0)?;
                let pinned_at: i64 = row.get(1)?;
                let order_key: Option<String> = row.get(2)?;
                let archived = row.get(3)?;
                let pin_sequence: u64 = row.get(4)?;
                if !valid_id(&thread_id)
                    || !(1..=sequence).contains(&pin_sequence)
                    || order_key.as_deref().is_some_and(|key| {
                        key.is_empty()
                            || key.len() > MAX_ORDER_KEY_BYTES
                            || key.trim() != key
                            || !safe_title_characters(key)
                    })
                {
                    return Err(StoreError::Storage);
                }
                let pinned_at =
                    OffsetDateTime::from_unix_timestamp_nanos(i128::from(pinned_at) * 1_000_000)
                        .map_err(|_| StoreError::Storage)?
                        .format(&Rfc3339)
                        .map_err(|_| StoreError::Storage)?;
                pins.push(ThreadPinRow {
                    thread_id,
                    pinned_at,
                    order_key,
                    archived,
                });
            }
            pins
        };
        tx.commit()?;
        Ok(ThreadPinSnapshot { sequence, pins })
    }
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_thread_pins (
            thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id),
            pinned_at_ms INTEGER NOT NULL,
            order_key TEXT CHECK (order_key IS NULL OR length(CAST(order_key AS BLOB)) BETWEEN 1 AND 128),
            pin_sequence INTEGER NOT NULL UNIQUE REFERENCES receipts(sequence) CHECK (pin_sequence > 0)
        ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    super::provider_identity::remove_model_binding_for_migration_test(conn)?;
    conn.execute_batch("DROP TABLE native_thread_pins;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::{
        super::{AppearancePreference, Command, WORKSPACE_IDENTITY_VERSION},
        *,
    };

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn add_thread(store: &ProjectStore) -> String {
        let project_id = id();
        let thread_id = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project_id.clone(),
                title: "Generated project".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                thread_id: thread_id.clone(),
                project_id,
                title: "Generated thread".into(),
            })
            .unwrap();
        thread_id
    }

    fn pin(command_id: &str, thread_id: &str, key: Option<&str>) -> ThreadPinCommand {
        ThreadPinCommand::Pin {
            command_id: command_id.into(),
            thread_id: thread_id.into(),
            order_key: key.map(str::to_owned),
        }
    }

    fn unpin(command_id: &str, thread_id: &str) -> ThreadPinCommand {
        ThreadPinCommand::Unpin {
            command_id: command_id.into(),
            thread_id: thread_id.into(),
        }
    }

    #[test]
    fn exact_receipts_share_catalog_namespace_and_preserve_first_pin_on_repeat() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let thread = add_thread(&store);
        let before = store.snapshot().unwrap();
        let pin_id = id();
        let first = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        assert_eq!(
            store
                .dispatch_thread_pin_with_clock(pin(&pin_id, &thread, Some(" order-a ")), || first),
            Ok(Receipt { sequence: 3 })
        );
        let saved = store.thread_pins().unwrap();
        assert_eq!(saved.pins[0].pinned_at, first.format(&Rfc3339).unwrap());
        assert_eq!(saved.pins[0].order_key.as_deref(), Some("order-a"));
        assert!(!saved.pins[0].archived);
        assert_eq!(store.snapshot().unwrap().threads, before.threads);
        assert_eq!(store.snapshot().unwrap().projects, before.projects);
        assert_eq!(
            store.snapshot_with_dates().unwrap().threads_by_id[&thread]
                .metadata
                .updated_at,
            Some(first)
        );
        assert!(store.chat_history(&thread, None).unwrap().turns.is_empty());
        drop(store);

        let store = ProjectStore::open(state.path()).unwrap();
        assert_eq!(
            store
                .dispatch_thread_pin_with_clock(pin(&pin_id, &thread, Some("order-a")), || panic!(
                    "receipt replay should not resample time"
                )),
            Ok(Receipt { sequence: 3 })
        );
        assert_eq!(
            store.dispatch_thread_pin(pin(&pin_id, &thread, Some("different"))),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch_thread_pin(unpin(&pin_id, &thread)),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch(Command::ThreadUpdate {
                command_id: pin_id,
                thread_id: thread.clone(),
                title: "Conflicting title".into(),
            }),
            Err(StoreError::Conflict)
        );
        // A new pin command is accepted, but first timestamp/order survive.
        assert_eq!(
            store.dispatch_thread_pin_with_clock(pin(&id(), &thread, Some("order-b")), || panic!(
                "fresh no-op should not resample time"
            )),
            Ok(Receipt { sequence: 4 })
        );
        assert_eq!(store.thread_pins().unwrap().pins, saved.pins);
        assert_eq!(
            store.snapshot_with_dates().unwrap().threads_by_id[&thread]
                .metadata
                .updated_at,
            Some(first)
        );

        let unpin_id = id();
        assert_eq!(
            store.dispatch_thread_pin(unpin(&unpin_id, &thread)),
            Ok(Receipt { sequence: 5 })
        );
        assert!(store.thread_pins().unwrap().pins.is_empty());
        assert_eq!(
            store.dispatch_thread_pin(unpin(&unpin_id, &thread)),
            Ok(Receipt { sequence: 5 })
        );
        assert_eq!(
            store.dispatch_thread_pin_with_clock(unpin(&id(), &thread), || panic!(
                "fresh unpin no-op should not resample time"
            )),
            Ok(Receipt { sequence: 6 })
        );
    }

    #[test]
    fn legacy_migration_keeps_old_data_and_archive_preserves_dormant_pin() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let thread = add_thread(&store);
        store
            .save_appearance_preference(AppearancePreference::Dark)
            .unwrap();
        let before = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        remove_table_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", WORKSPACE_IDENTITY_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(state.path()).unwrap();
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        assert_eq!(
            store.appearance_preference(),
            Ok(Some(AppearancePreference::Dark))
        );
        assert!(store.thread_pins().unwrap().pins.is_empty());
        let pin_id = id();
        store
            .dispatch_thread_pin(pin(&pin_id, &thread, None))
            .unwrap();
        let prior = store.thread_pins().unwrap();
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: thread.clone(),
            })
            .unwrap();
        let archived = store.thread_pins().unwrap();
        assert!(archived.pins[0].archived);
        assert_eq!(archived.pins[0].pinned_at, prior.pins[0].pinned_at);
        assert_eq!(
            store.dispatch_thread_pin(pin(&pin_id, &thread, None)),
            Ok(Receipt { sequence: 3 })
        );
        assert_eq!(
            store.dispatch_thread_pin(unpin(&id(), &thread)),
            Err(StoreError::Conflict)
        );
        store
            .dispatch(Command::ThreadUnarchive {
                command_id: id(),
                thread_id: thread,
            })
            .unwrap();
        assert_eq!(store.thread_pins().unwrap().pins, prior.pins);
    }

    #[test]
    fn strict_pin_wire_syntax_and_bounds_fail_closed() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let thread = add_thread(&store);
        let base = json!({"type":"thread.pin","commandId":id(),"threadId":thread});
        assert!(serde_json::from_value::<ThreadPinCommand>(base.clone()).is_ok());
        for (name, value) in [
            ("orderKey", json!(null)),
            ("unknown", json!("key")),
            ("title", json!(null)),
        ] {
            let mut invalid = base.clone();
            invalid[name] = value;
            assert!(serde_json::from_value::<ThreadPinCommand>(invalid).is_err());
        }
        let duplicate = format!(
            r#"{{"type":"thread.pin","threadId":"{thread}","commandId":"{}","orderKey":"x","orderKey":"y"}}"#,
            id()
        );
        assert!(serde_json::from_str::<ThreadPinCommand>(&duplicate).is_err());
        for bad in ["", "\u{202e}hidden", &"x".repeat(129)] {
            assert_eq!(
                store.dispatch_thread_pin(pin(&id(), &thread, Some(bad))),
                Err(StoreError::Invalid)
            );
        }
        assert_eq!(
            store.dispatch_thread_pin(pin(&id(), &id(), None)),
            Err(StoreError::NotFound)
        );
        assert_eq!(store.thread_pins().unwrap().sequence, 2);
    }

    #[test]
    fn private_move_is_scoped_adjacent_cas_and_durable_for_keyless_pins() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let project = id();
        let a = id();
        let b = id();
        let c = id();
        let dormant = id();
        let other = add_thread(&store);
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: "Generated project".into(),
            })
            .unwrap();
        for thread in [&a, &b, &c, &dormant] {
            store
                .dispatch(Command::ThreadCreate {
                    command_id: id(),
                    thread_id: thread.clone(),
                    project_id: project.clone(),
                    title: "Generated thread".into(),
                })
                .unwrap();
            store.dispatch_thread_pin(pin(&id(), thread, None)).unwrap();
        }
        store
            .dispatch_thread_pin(pin(&id(), &other, Some("external")))
            .unwrap();
        store
            .dispatch(Command::ThreadArchive {
                command_id: id(),
                thread_id: dormant.clone(),
            })
            .unwrap();
        let before = store.thread_pins().unwrap();
        let sequence = before.sequence;
        for (source, neighbor, expected) in [
            (&c, &a, sequence),
            (&c, &other, sequence),
            (&c, &dormant, sequence),
            (&c, &b, sequence - 1),
        ] {
            assert_eq!(
                store.move_thread_pin(&id(), &project, source, neighbor, expected),
                Err(StoreError::Conflict)
            );
        }
        assert_eq!(store.thread_pins().unwrap(), before);
        let command = id();
        let moved = Ok(Receipt {
            sequence: sequence + 1,
        });
        assert_eq!(
            store.move_thread_pin(&command, &project, &c, &b, sequence),
            moved
        );
        drop(store);
        let store = ProjectStore::open(state.path()).unwrap();
        let after = store.thread_pins().unwrap();
        let observed: Vec<_> = after
            .pins
            .iter()
            .filter(|row| row.thread_id != other && !row.archived)
            .map(|row| row.thread_id.as_str())
            .collect();
        assert_eq!(observed, [b.as_str(), c.as_str(), a.as_str()]);
        for row in &after.pins {
            let prior = before
                .pins
                .iter()
                .find(|prior| prior.thread_id == row.thread_id)
                .unwrap();
            assert_eq!(row.pinned_at, prior.pinned_at);
            if row.archived || row.thread_id == other {
                assert_eq!(row, prior);
            }
        }
        assert_eq!(
            store.move_thread_pin(&command, &project, &c, &b, sequence),
            moved
        );
        assert_eq!(
            store.move_thread_pin(&command, &project, &b, &c, sequence + 1),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.thread_pins().unwrap(), after);
    }
}
