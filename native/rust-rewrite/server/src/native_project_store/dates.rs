//! UTC observation times for app-owned metadata only. These times do not
//! describe provider activity, message history, or imported records.

use std::collections::BTreeMap;

use rusqlite::Connection;
use time::OffsetDateTime;

use super::{ProjectStore, Snapshot, StoreError};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataDates {
    pub created_at: Option<OffsetDateTime>,
    pub updated_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThreadMetadataDates {
    pub metadata: MetadataDates,
    pub archived_at: Option<OffsetDateTime>,
}

/// Internal typed observation of the same catalog sequence as the date rows.
/// This intentionally has no Serialize implementation: the existing API is
/// not expanded, and absent legacy observations are not assigned dates.
#[derive(Debug, Eq, PartialEq)]
pub struct SnapshotWithDates {
    pub metadata: Snapshot,
    pub projects_by_id: BTreeMap<String, MetadataDates>,
    pub threads_by_id: BTreeMap<String, ThreadMetadataDates>,
}

impl ProjectStore {
    pub fn snapshot_with_dates(&self) -> Result<SnapshotWithDates, StoreError> {
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let metadata = Self::snapshot_rows(&tx)?;
        let mut projects_by_id = BTreeMap::new();
        let mut threads_by_id = BTreeMap::new();
        {
            let mut statement =
                tx.prepare("SELECT created_at_ms, updated_at_ms FROM projects WHERE id = ?1")?;
            for project in &metadata.projects {
                let (created, updated) =
                    statement.query_row([&project.id], |row| Ok((row.get(0)?, row.get(1)?)))?;
                projects_by_id.insert(project.id.clone(), dates(created, updated)?);
            }
            let mut statement = tx.prepare(
                "SELECT created_at_ms, updated_at_ms, archived_at_ms FROM threads WHERE id = ?1",
            )?;
            for thread in &metadata.threads {
                let (created, updated, archived) = statement.query_row([&thread.id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<i64>>(2)?))
                })?;
                if archived.is_some() && thread.archived_sequence.is_none() {
                    return Err(StoreError::Storage);
                }
                threads_by_id.insert(
                    thread.id.clone(),
                    ThreadMetadataDates {
                        metadata: dates(created, updated)?,
                        archived_at: from_millis(archived)?,
                    },
                );
            }
        }
        tx.commit()?;
        Ok(SnapshotWithDates {
            metadata,
            projects_by_id,
            threads_by_id,
        })
    }
}

fn dates(created: Option<i64>, updated: Option<i64>) -> Result<MetadataDates, StoreError> {
    if created.is_some() && updated.is_none() {
        return Err(StoreError::Storage);
    }
    // Wall clocks can move backward; ordering and archive identity remain
    // defined by durable sequence, not these observation times.
    Ok(MetadataDates {
        created_at: from_millis(created)?,
        updated_at: from_millis(updated)?,
    })
}

fn from_millis(value: Option<i64>) -> Result<Option<OffsetDateTime>, StoreError> {
    value
        .map(|value| OffsetDateTime::from_unix_timestamp_nanos(i128::from(value) * 1_000_000))
        .transpose()
        .map_err(|_| StoreError::Storage)
}

pub(super) fn observed_millis(now: OffsetDateTime) -> Result<i64, StoreError> {
    i64::try_from(now.unix_timestamp_nanos().div_euclid(1_000_000)).map_err(|_| StoreError::Storage)
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "ALTER TABLE projects ADD COLUMN created_at_ms INTEGER;
         ALTER TABLE projects ADD COLUMN updated_at_ms INTEGER;
         ALTER TABLE threads ADD COLUMN created_at_ms INTEGER;
         ALTER TABLE threads ADD COLUMN updated_at_ms INTEGER;
         ALTER TABLE threads ADD COLUMN archived_at_ms INTEGER;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_columns_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "ALTER TABLE threads DROP COLUMN archived_at_ms;
         ALTER TABLE threads DROP COLUMN updated_at_ms;
         ALTER TABLE threads DROP COLUMN created_at_ms;
         ALTER TABLE projects DROP COLUMN updated_at_ms;
         ALTER TABLE projects DROP COLUMN created_at_ms;",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::UtcOffset;

    #[test]
    fn timestamps_store_utc_millis_and_reject_out_of_range_observations() {
        let offset = UtcOffset::from_hms(5, 30, 0).unwrap();
        let before_epoch = OffsetDateTime::from_unix_timestamp_nanos(-1)
            .unwrap()
            .to_offset(offset);
        assert_eq!(observed_millis(before_epoch), Ok(-1));
        let decoded = from_millis(Some(-1)).unwrap().unwrap();
        assert_eq!(decoded.offset(), UtcOffset::UTC);
        assert_eq!(decoded.unix_timestamp_nanos(), -1_000_000);
        assert_eq!(from_millis(Some(i64::MAX)), Err(StoreError::Storage));
        assert_eq!(dates(Some(1), None), Err(StoreError::Storage));
    }
}
