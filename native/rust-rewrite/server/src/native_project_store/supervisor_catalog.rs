//! Private fresh catalog custody for a trusted in-process supervisor. No
//! existing DB, path picker, provider session, or launch authority is accepted.

#[cfg(unix)]
use std::{fs, os::unix::fs::MetadataExt, path::Path};

use uuid::Uuid;

#[cfg(unix)]
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
#[cfg(unix)]
use sha2::{Digest, Sha256};

#[cfg(unix)]
use super::{
    APPLICATION_ID, MAX_TITLE_BYTES, VERSION, identity, previous_sequence, safe_title_characters,
};
use super::{Command, ProjectStore, Receipt, StoreError, valid_id};

/// A freshly created disposable catalog, never adopted from a caller path.
/// The owner can apply ordinary catalog metadata commands, not provider writes.
/// This is app-level file custody, not a sandbox against the same OS user.
pub struct SupervisorDisposableCatalog {
    owner: Uuid,
    #[cfg(unix)]
    identity: CatalogIdentity,
    catalog: ProjectStore,
    _root: tempfile::TempDir,
}

/// Non-wire observation of one exact active selected parent and child.
/// It cannot open a provider or reserve an operation, and another store cannot
/// validate it even if the persisted IDs, names, and lifecycle generation agree.
pub struct SelectedActiveCatalogThread {
    owner: Uuid,
    selection: CatalogSelection,
}

impl SelectedActiveCatalogThread {
    pub fn project_id(&self) -> &str {
        &self.selection.project
    }

    pub fn project_title(&self) -> &str {
        &self.selection.project_title
    }

    pub fn thread_id(&self) -> &str {
        &self.selection.thread
    }

    pub fn thread_title(&self) -> &str {
        &self.selection.thread_title
    }

    /// Actual stored thread lifecycle generation, not an orchestration
    /// sequence. The native catalog assigns a new one at archive and restore.
    pub const fn generation(&self) -> u64 {
        self.selection.generation
    }
}

#[derive(PartialEq, Eq)]
struct CatalogSelection {
    project: String,
    project_title: String,
    thread: String,
    thread_title: String,
    generation: u64,
    observed_ms: [i64; 4],
}

impl SupervisorDisposableCatalog {
    pub fn new() -> Result<Self, StoreError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let root = tempfile::Builder::new()
                .prefix("t3-supervisor-catalog-")
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .map_err(|_| StoreError::Storage)?;
            let canonical = root
                .path()
                .canonicalize()
                .map_err(|_| StoreError::Storage)?;
            let root_before = FileIdentity::current(&canonical, true)?;
            let catalog = ProjectStore::open(&canonical)?;
            let identity = CatalogIdentity {
                root: root_before,
                database: FileIdentity::current(&catalog.file, false)?,
            };
            let this = Self {
                owner: Uuid::new_v4(),
                identity,
                catalog,
                _root: root,
            };
            this.require_custody()?;
            Ok(this)
        }
        #[cfg(not(unix))]
        {
            Err(StoreError::Storage)
        }
    }

    /// Apply only the catalog's existing metadata command contract to this
    /// freshly generated DB. There is no raw connection or path accessor.
    pub fn apply(&self, command: Command) -> Result<Receipt, StoreError> {
        self.require_custody()?;
        let receipt = self.catalog.dispatch(command)?;
        self.require_custody()?;
        Ok(receipt)
    }

    pub fn select(
        &self,
        project_id: &str,
        thread_id: &str,
    ) -> Result<SelectedActiveCatalogThread, StoreError> {
        if !valid_id(project_id) || !valid_id(thread_id) {
            return Err(StoreError::Invalid);
        }
        let selection = self.read_active(project_id, thread_id)?;
        Ok(SelectedActiveCatalogThread {
            owner: self.owner,
            selection,
        })
    }

    /// Recheck from one current catalog snapshot, not the UI's metadata copy.
    /// This does not make an operation in any other database atomic with
    /// this read. The supervisor must serialize its own next step separately.
    pub fn revalidate(&self, prior: &SelectedActiveCatalogThread) -> Result<(), StoreError> {
        if self.owner != prior.owner {
            return Err(StoreError::Conflict);
        }
        let current = self.read_active(prior.project_id(), prior.thread_id())?;
        if current != prior.selection {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    fn read_active(&self, project: &str, thread: &str) -> Result<CatalogSelection, StoreError> {
        #[cfg(unix)]
        {
            self.require_custody()?;
            let mut connection = Connection::open_with_flags(
                &self.catalog.file,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            connection.busy_timeout(std::time::Duration::from_millis(500))?;
            connection.pragma_update(None, "query_only", true)?;
            connection.pragma_update(None, "trusted_schema", false)?;
            let tx = connection.transaction()?;
            if identity(&tx)? != (APPLICATION_ID, VERSION) {
                return Err(StoreError::Storage);
            }
            let selected = tx.query_row(
                "SELECT CASE WHEN typeof(p.title)='text' AND octet_length(p.title)<=?3 THEN p.title END,
                        CASE WHEN typeof(t.title)='text' AND octet_length(t.title)<=?3 THEN t.title END,
                        t.chat_generation, t.archived_sequence, t.archived_at_ms,
                        p.created_at_ms, p.updated_at_ms, t.created_at_ms, t.updated_at_ms
                 FROM threads t JOIN projects p ON p.id=t.project_id
                 WHERE p.id=?1 AND t.id=?2",
                params![project, thread, MAX_TITLE_BYTES],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?, row.get::<_, Option<u64>>(3)?,
                    row.get::<_, Option<i64>>(4)?, [row.get::<_, i64>(5)?,
                        row.get(6)?, row.get(7)?, row.get(8)?])),
            ).optional()?;
            let Some((project_title, thread_title, generation, archived, archived_at, observed_ms)) =
                selected
            else {
                return Err(StoreError::NotFound);
            };
            if archived.is_some() != archived_at.is_some() {
                return Err(StoreError::Storage);
            }
            if archived.is_some() {
                return Err(StoreError::Conflict);
            }
            if [project_title.as_str(), thread_title.as_str()]
                .into_iter()
                .any(|title| {
                    title.is_empty() || title.trim() != title || !safe_title_characters(title)
                })
                || observed_ms.iter().any(|at| {
                    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(*at) * 1_000_000)
                        .is_err()
                })
                || generation > previous_sequence(&tx)?
            {
                return Err(StoreError::Storage);
            }
            if generation != 0 {
                // A nonzero generation for an *active* thread must be the
                // exact successful restore of that thread, not a sibling's
                // receipt or any unrelated catalog command at that sequence.
                let recorded = tx
                    .query_row(
                        "SELECT id,fingerprint FROM receipts WHERE sequence=?1
                     AND typeof(id)='text' AND octet_length(id)=36
                     AND typeof(fingerprint)='blob' AND octet_length(fingerprint)=32",
                        [generation],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
                    )
                    .optional()?;
                let Some((command_id, fingerprint)) = recorded else {
                    return Err(StoreError::Storage);
                };
                if !valid_id(&command_id) {
                    return Err(StoreError::Storage);
                }
                let bytes = serde_json::to_vec(&Command::ThreadUnarchive {
                    command_id,
                    thread_id: thread.to_owned(),
                })
                .map_err(|_| StoreError::Storage)?;
                let expected: [u8; 32] = Sha256::digest(bytes).into();
                if fingerprint != expected {
                    return Err(StoreError::Storage);
                }
            }
            tx.commit()?;
            self.require_custody()?;
            Ok(CatalogSelection {
                project: project.to_owned(),
                project_title,
                thread: thread.to_owned(),
                thread_title,
                generation,
                observed_ms,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (project, thread);
            Err(StoreError::Storage)
        }
    }

    fn require_custody(&self) -> Result<(), StoreError> {
        #[cfg(unix)]
        {
            let parent = self.catalog.file.parent().ok_or(StoreError::Storage)?;
            if self.identity.root == FileIdentity::current(parent, true)?
                && self.identity.database == FileIdentity::current(&self.catalog.file, false)?
            {
                return Ok(());
            }
        }
        Err(StoreError::Storage)
    }
}

#[cfg(unix)]
struct CatalogIdentity {
    root: FileIdentity,
    database: FileIdentity,
}

#[cfg(unix)]
#[derive(PartialEq, Eq)]
struct FileIdentity(u64, u64);

#[cfg(unix)]
impl FileIdentity {
    fn current(path: &Path, directory: bool) -> Result<Self, StoreError> {
        let metadata = fs::symlink_metadata(path).map_err(|_| StoreError::Storage)?;
        if metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o077 != 0
            || if directory {
                !metadata.is_dir()
            } else {
                !metadata.is_file() || metadata.nlink() != 1
            }
        {
            return Err(StoreError::Storage);
        }
        Ok(Self(metadata.dev(), metadata.ino()))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn seed(catalog: &SupervisorDisposableCatalog, project: &str, thread: &str) {
        catalog
            .apply(Command::ProjectCreate {
                command_id: id(),
                project_id: project.to_owned(),
                title: "Real project title".into(),
            })
            .unwrap();
        catalog
            .apply(Command::ThreadCreate {
                command_id: id(),
                project_id: project.to_owned(),
                thread_id: thread.to_owned(),
                title: "Real thread title".into(),
            })
            .unwrap();
    }

    #[test]
    fn exact_selected_row_survives_sibling_writes_but_not_archive_restore() {
        let catalog = SupervisorDisposableCatalog::new().unwrap();
        let (project, thread, sibling) = (id(), id(), id());
        seed(&catalog, &project, &thread);
        let selected = catalog.select(&project, &thread).unwrap();
        assert_eq!(selected.project_id(), project);
        assert_eq!(selected.thread_id(), thread);
        assert_eq!(selected.project_title(), "Real project title");
        assert_eq!(selected.thread_title(), "Real thread title");
        assert_eq!(selected.generation(), 0);

        seed(&catalog, &sibling, &id());
        assert_eq!(catalog.revalidate(&selected), Ok(()));
        assert!(matches!(
            catalog.select(&sibling, &thread),
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            catalog.select(&project, &id()),
            Err(StoreError::NotFound)
        ));
        assert!(matches!(
            catalog.select(&project, "not-an-id"),
            Err(StoreError::Invalid)
        ));

        let archive = catalog
            .apply(Command::ThreadArchive {
                command_id: id(),
                thread_id: thread.clone(),
            })
            .unwrap();
        assert_ne!(archive.sequence, selected.generation());
        assert_eq!(catalog.revalidate(&selected), Err(StoreError::Conflict));
        let restore = catalog
            .apply(Command::ThreadUnarchive {
                command_id: id(),
                thread_id: thread.clone(),
            })
            .unwrap();
        assert_eq!(catalog.revalidate(&selected), Err(StoreError::Conflict));
        let restored = catalog.select(&project, &thread).unwrap();
        assert_eq!(restored.generation(), restore.sequence);
        assert_eq!(catalog.revalidate(&restored), Ok(()));
    }

    #[test]
    fn title_authority_corrupt_rows_and_other_owner_are_refused() {
        let owner = SupervisorDisposableCatalog::new().unwrap();
        let other = SupervisorDisposableCatalog::new().unwrap();
        let (project, thread) = (id(), id());
        seed(&owner, &project, &thread);
        seed(&other, &project, &thread);
        let selected = owner.select(&project, &thread).unwrap();
        assert_eq!(other.revalidate(&selected), Err(StoreError::Conflict));
        owner
            .apply(Command::ProjectUpdate {
                command_id: id(),
                project_id: project.clone(),
                title: "Current project name".into(),
            })
            .unwrap();
        assert_eq!(owner.revalidate(&selected), Err(StoreError::Conflict));
        let current = owner.select(&project, &thread).unwrap();
        assert_eq!(current.project_title(), "Current project name");
        assert_eq!(current.generation(), selected.generation());

        let connection = owner.catalog.connect(true).unwrap();
        connection
            .execute(
                "UPDATE threads SET created_at_ms=NULL WHERE id=?1",
                [&thread],
            )
            .unwrap();
        assert!(matches!(
            owner.select(&project, &thread),
            Err(StoreError::Storage)
        ));
        connection
            .execute(
                "UPDATE threads SET created_at_ms=0,chat_generation=9999 WHERE id=?1",
                [&thread],
            )
            .unwrap();
        assert!(matches!(
            owner.select(&project, &thread),
            Err(StoreError::Storage)
        ));
        connection
            .execute(
                "UPDATE threads SET chat_generation=0,title='  ' WHERE id=?1",
                [&thread],
            )
            .unwrap();
        assert!(matches!(
            owner.select(&project, &thread),
            Err(StoreError::Storage)
        ));
    }

    #[test]
    fn a_replaced_database_inode_is_not_the_owned_catalog() {
        let catalog = SupervisorDisposableCatalog::new().unwrap();
        let (project, thread) = (id(), id());
        seed(&catalog, &project, &thread);
        let selected = catalog.select(&project, &thread).unwrap();
        let original = catalog.catalog.file.with_extension("original-sqlite");
        fs::rename(&catalog.catalog.file, &original).unwrap();
        fs::copy(&original, &catalog.catalog.file).unwrap();
        assert_eq!(catalog.revalidate(&selected), Err(StoreError::Storage));
    }
}
