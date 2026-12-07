//! Project pin metadata in the app-owned SQLite catalog. This store does not
//! modify the existing catalog snapshot, workspace links, or provider state.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    MAX_PROJECTS, ProjectStore, Receipt, ReceiptSlot, StoreError, dates, previous_sequence,
    reserve_receipt, valid_id,
};

/// Narrow subset of the baseline project.update command. Other project
/// fields cannot enter this method through decoding or direct construction.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum ProjectPinCommand {
    #[serde(rename = "project.update")]
    Update {
        command_id: String,
        project_id: String,
        pinned: bool,
    },
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ProjectPinSnapshot {
    pub sequence: u64,
    pub pins: Vec<ProjectPinRow>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPinRow {
    pub project_id: String,
    pub pinned_at: String,
}

impl ProjectStore {
    pub fn dispatch_project_pin(&self, command: ProjectPinCommand) -> Result<Receipt, StoreError> {
        self.dispatch_project_pin_with_clock(command, OffsetDateTime::now_utc)
    }

    fn dispatch_project_pin_with_clock(
        &self,
        command: ProjectPinCommand,
        read_clock: impl FnOnce() -> OffsetDateTime,
    ) -> Result<Receipt, StoreError> {
        let ProjectPinCommand::Update {
            command_id,
            project_id,
            pinned,
        } = &command;
        if !valid_id(command_id) || !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        let normalized = serde_json::to_vec(&command).map_err(|_| StoreError::Invalid)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sequence = match reserve_receipt(&tx, command_id, &normalized)? {
            ReceiptSlot::Replay(receipt) => return Ok(receipt),
            ReceiptSlot::New(sequence) => sequence,
        };
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
            [project_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(StoreError::NotFound);
        }
        let observed = dates::observed_millis(read_clock())?;
        if *pinned {
            // A new command that pins an already pinned project preserves
            // the original observed pin time and stable pin order.
            tx.execute(
                "INSERT INTO native_project_pins (project_id, pinned_at_ms, pin_sequence)
                 VALUES (?1, ?2, ?3) ON CONFLICT(project_id) DO NOTHING",
                params![project_id, observed, sequence],
            )?;
        } else {
            tx.execute(
                "DELETE FROM native_project_pins WHERE project_id = ?1",
                [project_id],
            )?;
        }
        // As in original project.update, a new accepted command advances
        // updatedAt even when the pinned flag already has the requested value.
        if tx.execute(
            "UPDATE projects SET updated_at_ms = ?2 WHERE id = ?1",
            params![project_id, observed],
        )? != 1
        {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(Receipt { sequence })
    }

    /// Observe the bounded list and catalog sequence on one SQLite snapshot.
    pub fn project_pins(&self) -> Result<ProjectPinSnapshot, StoreError> {
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let sequence = previous_sequence(&tx)?;
        let pins = {
            let mut statement = tx.prepare(
                "SELECT p.project_id, p.pinned_at_ms, p.pin_sequence, projects.id, receipts.sequence
                 FROM native_project_pins p
                 LEFT JOIN projects ON projects.id=p.project_id
                 LEFT JOIN receipts ON receipts.sequence=p.pin_sequence
                 ORDER BY p.pin_sequence DESC, p.project_id LIMIT ?1",
            )?;
            let mut rows = statement.query([MAX_PROJECTS + 1])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                if result.len() as u64 >= MAX_PROJECTS {
                    return Err(StoreError::Limit);
                }
                let id: String = row.get(0)?;
                let millis: i64 = row.get(1)?;
                let pin_sequence: u64 = row.get(2)?;
                let project: Option<String> = row.get(3)?;
                let receipt: Option<u64> = row.get(4)?;
                if !valid_id(&id)
                    || !(1..=sequence).contains(&pin_sequence)
                    || project.as_deref() != Some(id.as_str())
                    || receipt != Some(pin_sequence)
                {
                    return Err(StoreError::Storage);
                }
                let pinned_at =
                    OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
                        .map_err(|_| StoreError::Storage)?
                        .format(&Rfc3339)
                        .map_err(|_| StoreError::Storage)?;
                result.push(ProjectPinRow {
                    project_id: id,
                    pinned_at,
                });
            }
            result
        };
        tx.commit()?;
        Ok(ProjectPinSnapshot { sequence, pins })
    }
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    const DDL: &str = "CREATE TABLE native_project_pins (
        project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id),
        pinned_at_ms INTEGER NOT NULL,
        pin_sequence INTEGER NOT NULL UNIQUE REFERENCES receipts(sequence) CHECK (pin_sequence > 0)
    ) STRICT, WITHOUT ROWID";
    // Older fixture versions may retain the current empty companion table.
    // Refuse other object types/shapes and never import/backfill preexisting rows.
    let existing: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT type, sql FROM sqlite_schema WHERE name='native_project_pins'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match existing {
        None => conn.execute_batch(DDL)?,
        Some((kind, Some(sql))) if kind == "table" && sql == DDL => {
            let empty: bool = conn.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM native_project_pins)",
                [],
                |row| row.get(0),
            )?;
            if !empty {
                return Err(StoreError::Storage);
            }
        }
        Some(_) => return Err(StoreError::Storage),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_project_store::{Command, DORMANT_PROJECTION_VERSION};
    use serde_json::{Value, json};
    use uuid::Uuid;

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn command(command_id: &str, project_id: &str, pinned: bool) -> ProjectPinCommand {
        ProjectPinCommand::Update {
            command_id: command_id.to_owned(),
            project_id: project_id.to_owned(),
            pinned,
        }
    }

    fn new_project(store: &ProjectStore) -> (String, String) {
        let create_id = id();
        let project = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: create_id.clone(),
                project_id: project.clone(),
                title: "Isolated project".to_owned(),
            })
            .unwrap();
        (create_id, project)
    }

    fn at(secs: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(secs).unwrap()
    }

    #[test]
    fn wire_is_exact_boolean_and_does_not_accept_other_workspace_fields() {
        let base = json!({"type":"project.update","commandId":id(),"projectId":id(),"pinned":true});
        assert!(serde_json::from_value::<ProjectPinCommand>(base.clone()).is_ok());
        for forbidden in [
            ("pinned", Value::Null),
            ("pinned", json!("true")),
            ("workspaceRoot", json!("/do-not-use")),
            ("autoPull", json!(true)),
            ("archived", json!(true)),
            ("title", json!("do not rename")),
        ] {
            let mut modified = base.clone();
            modified[forbidden.0] = forbidden.1;
            assert!(serde_json::from_value::<ProjectPinCommand>(modified).is_err());
        }
        let mut missing = base;
        missing.as_object_mut().unwrap().remove("pinned");
        assert!(serde_json::from_value::<ProjectPinCommand>(missing).is_err());
    }

    #[test]
    fn exact_retry_conflict_and_original_pin_time_survive_reopen() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let (create, project) = new_project(&store);
        let pinned = id();
        let before = store.project_pins().unwrap();
        assert_eq!(
            store.dispatch_project_pin(command(&create, &project, true)),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.dispatch_project_pin(command(&id(), &id(), true)),
            Err(StoreError::NotFound)
        );
        assert_eq!(
            store.dispatch_project_pin(command("not-a-command-id", &project, true)),
            Err(StoreError::Invalid)
        );
        assert_eq!(
            store.dispatch_project_pin(command(&id(), "not-a-project-id", false)),
            Err(StoreError::Invalid)
        );
        assert_eq!(store.project_pins().unwrap(), before);
        assert_eq!(
            store.dispatch_project_pin_with_clock(command(&pinned, &project, true), || at(1)),
            Ok(Receipt { sequence: 2 })
        );
        let first = store.project_pins().unwrap();
        assert_eq!(first.pins.len(), 1);
        assert_eq!(first.pins[0].project_id, project);
        assert_eq!(first.pins[0].pinned_at, "1970-01-01T00:00:01Z");

        assert_eq!(
            store.dispatch_project_pin_with_clock(command(&id(), &project, true), || at(2)),
            Ok(Receipt { sequence: 3 })
        );
        let repeated = store.project_pins().unwrap();
        assert_eq!(repeated.pins, first.pins);
        assert_eq!(
            store.snapshot_with_dates().unwrap().projects_by_id[&project].updated_at,
            Some(at(2))
        );
        drop(store);

        let reopened = ProjectStore::open(state.path()).unwrap();
        assert_eq!(reopened.project_pins().unwrap(), repeated);
        assert_eq!(
            reopened.dispatch_project_pin_with_clock(command(&pinned, &project, true), || panic!(
                "retry read clock"
            )),
            Ok(Receipt { sequence: 2 })
        );
        assert_eq!(
            reopened.dispatch_project_pin(command(&pinned, &project, false)),
            Err(StoreError::Conflict)
        );
        assert_eq!(reopened.project_pins().unwrap(), repeated);
        assert_eq!(
            reopened.dispatch_project_pin_with_clock(command(&id(), &project, false), || at(3)),
            Ok(Receipt { sequence: 4 })
        );
        assert!(reopened.project_pins().unwrap().pins.is_empty());
    }

    #[test]
    fn v15_preserves_metadata_and_receipts_without_inventing_pins() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let (created, project) = new_project(&store);
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                thread_id: id(),
                project_id: project.clone(),
                title: "Preserve child".to_owned(),
            })
            .unwrap();
        let before = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        conn.execute_batch("DROP TABLE native_project_pins;")
            .unwrap();
        conn.pragma_update(None, "user_version", DORMANT_PROJECTION_VERSION)
            .unwrap();
        drop(conn);
        drop(store);
        let store = ProjectStore::open(state.path()).unwrap();
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        assert!(store.project_pins().unwrap().pins.is_empty());
        assert_eq!(
            store.dispatch_project_pin(command(&created, &project, true)),
            Err(StoreError::Conflict)
        );
    }
    #[test]
    fn v15_migration_rejects_an_unexpected_companion_shape() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        new_project(&store);
        let conn = store.connect(true).unwrap();
        conn.execute_batch(
            "DROP TABLE native_project_pins;
             CREATE TABLE native_project_pins (
                 project_id TEXT, pinned_at_ms INTEGER, pin_sequence INTEGER
             );",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", DORMANT_PROJECTION_VERSION)
            .unwrap();
        assert!(matches!(
            ProjectStore::open(state.path()),
            Err(StoreError::Storage)
        ));
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            DORMANT_PROJECTION_VERSION
        );
    }
}
