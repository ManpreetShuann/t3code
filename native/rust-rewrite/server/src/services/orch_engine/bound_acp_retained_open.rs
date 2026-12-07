//! Read-only reopen for an explicit, app-owned generated ACP scratch identity.
//! This is not a path-picker, a provider capability, or protection against
//! another process deliberately modifying files as the same OS user.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::{fs, io};

#[cfg(unix)]
use rusqlite::{Connection, OpenFlags};

#[cfg(unix)]
use crate::services::orchestration::db::{DATABASE_FILE, manifest};
use crate::services::orchestration::db::{Store, StoreError, Stored};

#[cfg(unix)]
const WORKSPACE: &str = "workspace";
#[cfg(unix)]
const SIDECARS: [&str; 3] = [
    "statev2.sqlite-wal",
    "statev2.sqlite-shm",
    "statev2.sqlite-journal",
];

/// This fingerprint is minted at creation on a trusted, generated directory.
/// Reopen checks it; it never repeats capture on an existing supplied path.
pub(crate) struct RetainedScratchIdentity {
    root: PathBuf,
    cwd: PathBuf,
    #[cfg(unix)]
    uid: u32,
    #[cfg(unix)]
    root_identity: FileIdentity,
    #[cfg(unix)]
    cwd_identity: FileIdentity,
    #[cfg(unix)]
    db_identity: FileIdentity,
}

#[cfg(unix)]
#[derive(Clone, Copy, Eq, PartialEq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
impl FileIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }
}

impl RetainedScratchIdentity {
    /// Capture the files the owner just created. This does not open SQLite
    /// and allows the writer's normal sidecars during its lifetime.
    pub(crate) fn capture_created(root: &Path) -> Stored<Self> {
        #[cfg(unix)]
        {
            if !canonical_root(root) {
                return Err(refused());
            }
            let cwd = root.join(WORKSPACE);
            let uid = rustix::process::geteuid().as_raw();
            let root_meta = metadata(root, uid, true)?;
            let cwd_meta = metadata(&cwd, uid, true)?;
            let db_meta = metadata(&root.join(DATABASE_FILE), uid, false)?;
            let identity = Self {
                root: root.to_path_buf(),
                cwd,
                uid,
                root_identity: FileIdentity::from_metadata(&root_meta),
                cwd_identity: FileIdentity::from_metadata(&cwd_meta),
                db_identity: FileIdentity::from_metadata(&db_meta),
            };
            identity.require_files()?;
            Ok(identity)
        }
        #[cfg(not(unix))]
        {
            let _ = root;
            Err(refused())
        }
    }

    #[cfg(test)]
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Open only a closed, checkpointed rollback-mode file. Read-only SQLite
    /// can otherwise create auxiliary files when it opens a WAL-mode database
    /// in a writable directory. We do not ignore a stale or committed WAL.
    pub(crate) fn open_readonly(&self) -> Stored<Store> {
        #[cfg(unix)]
        {
            self.require_clean_paths()?;
            self.require_rollback_header()?;
            let database = self.root.join(DATABASE_FILE);
            let connection = Connection::open_with_flags(
                &database,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_NOFOLLOW
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(|_| refused())?;
            connection
                .busy_timeout(std::time::Duration::from_millis(150))
                .map_err(|_| refused())?;
            connection
                .pragma_update(None, "trusted_schema", false)
                .map_err(|_| refused())?;
            connection
                .pragma_update(None, "query_only", true)
                .map_err(|_| refused())?;
            self.require_clean_paths()?;
            validate_base_manifest(&connection)?;
            self.require_clean_paths()?;
            Store::from_retained_readonly(connection, database)
        }
        #[cfg(not(unix))]
        {
            Err(refused())
        }
    }

    #[cfg(unix)]
    fn require_files(&self) -> Stored<()> {
        if self.uid != rustix::process::geteuid().as_raw()
            || !canonical_root(&self.root)
            || FileIdentity::from_metadata(&metadata(&self.root, self.uid, true)?)
                != self.root_identity
            || FileIdentity::from_metadata(&metadata(&self.cwd, self.uid, true)?)
                != self.cwd_identity
            || FileIdentity::from_metadata(&metadata(
                &self.root.join(DATABASE_FILE),
                self.uid,
                false,
            )?) != self.db_identity
        {
            return Err(refused());
        }
        Ok(())
    }

    #[cfg(unix)]
    fn require_clean_paths(&self) -> Stored<()> {
        self.require_files()?;
        for file in SIDECARS {
            if !matches!(fs::symlink_metadata(self.root.join(file)), Err(error) if error.kind() == io::ErrorKind::NotFound)
            {
                return Err(refused());
            }
        }
        Ok(())
    }

    /// Probe and close before SQLite opens the inode. Closing a separate raw
    /// descriptor while SQLite owns POSIX locks can release those locks.
    #[cfg(unix)]
    fn require_rollback_header(&self) -> Stored<()> {
        use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(self.root.join(DATABASE_FILE))
            .map_err(|_| refused())?;
        let meta = file.metadata().map_err(|_| refused())?;
        if !valid_metadata(&meta, self.uid, false)
            || FileIdentity::from_metadata(&meta) != self.db_identity
        {
            return Err(refused());
        }
        let mut header = [0_u8; 100];
        file.read_exact(&mut header).map_err(|_| refused())?;
        if &header[..16] != b"SQLite format 3\0" || header[18..20] != [1, 1] {
            return Err(refused());
        }
        Ok(())
    }
}

#[cfg(unix)]
fn canonical_root(root: &Path) -> bool {
    root.to_str()
        .is_some_and(|text| text.len() <= 4096 && !text.chars().any(char::is_control))
        && root.is_absolute()
        && root.parent().is_some()
        && fs::canonicalize(root).is_ok_and(|path| path.as_os_str() == root.as_os_str())
}

#[cfg(unix)]
fn metadata(path: &Path, uid: u32, directory: bool) -> Stored<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !valid_metadata(&metadata, uid, directory) {
        return Err(refused());
    }
    Ok(metadata)
}

#[cfg(unix)]
fn valid_metadata(meta: &fs::Metadata, uid: u32, directory: bool) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    meta.uid() == uid
        && if directory {
            meta.is_dir() && meta.permissions().mode() & 0o7777 == 0o700
        } else {
            meta.is_file() && meta.nlink() == 1 && meta.permissions().mode() & 0o7777 == 0o600
        }
}

#[cfg(unix)]
fn validate_base_manifest(connection: &Connection) -> Stored<()> {
    let expected = manifest();
    let mut query = connection
        .prepare(
            "SELECT migration_id,
                CASE WHEN typeof(name)='text' AND octet_length(name)<=256 THEN name END
         FROM effect_sql_migrations ORDER BY migration_id LIMIT ?1",
        )
        .map_err(|_| refused())?;
    let mut rows = query.query([expected.len() + 1]).map_err(|_| refused())?;
    for (id, name) in expected {
        let row = rows.next().map_err(|_| refused())?.ok_or_else(refused)?;
        if row.get::<_, i64>(0).map_err(|_| refused())? != id
            || row.get::<_, String>(1).map_err(|_| refused())? != name
        {
            return Err(refused());
        }
    }
    if rows.next().map_err(|_| refused())?.is_some() {
        return Err(refused());
    }
    Ok(())
}

fn refused() -> StoreError {
    StoreError("retained ACP scratch database unavailable".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    fn generated() -> (tempfile::TempDir, Store, RetainedScratchIdentity) {
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = fs::canonicalize(root.path()).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path.join(WORKSPACE))
            .unwrap();
        let database = path.join(DATABASE_FILE);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&database)
            .unwrap();
        fs::set_permissions(&database, fs::Permissions::from_mode(0o600)).unwrap();
        let store = Store::open(&path).unwrap();
        let identity = RetainedScratchIdentity::capture_created(&path).unwrap();
        (root, store, identity)
    }

    fn close_cleanly(store: Store) {
        let conn = store.connection();
        let checkpoint: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(checkpoint, (0, 0, 0));
        let journal: String = conn
            .query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "delete");
    }

    #[test]
    fn clean_generated_database_is_readonly_and_never_creates_auxiliaries() {
        let (_root, writer, identity) = generated();
        assert!(identity.open_readonly().is_err());
        close_cleanly(writer);
        let reader = identity.open_readonly().unwrap();
        let connection = reader.connection();
        assert!(connection.is_readonly(rusqlite::MAIN_DB).unwrap());
        assert!(
            connection
                .execute_batch("CREATE TABLE forbidden_writes(id TEXT)")
                .is_err()
        );
        assert_eq!(
            connection
                .pragma_query_value(None, "trusted_schema", |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        for suffix in SIDECARS {
            assert!(!identity.root().join(suffix).exists());
        }
    }

    #[test]
    fn refuses_unexpected_auxiliaries_modes_and_substituted_database_inode() {
        let (_root, writer, identity) = generated();
        close_cleanly(writer);
        for suffix in SIDECARS {
            let path = identity.root().join(suffix);
            symlink("nowhere", &path).unwrap();
            assert!(identity.open_readonly().is_err());
            fs::remove_file(path).unwrap();
        }
        fs::set_permissions(identity.cwd(), fs::Permissions::from_mode(0o750)).unwrap();
        assert!(identity.open_readonly().is_err());
        fs::set_permissions(identity.cwd(), fs::Permissions::from_mode(0o700)).unwrap();
        let db = identity.root().join(DATABASE_FILE);
        let old_inode = identity.root().join("saved.db");
        fs::rename(&db, &old_inode).unwrap();
        fs::copy(&old_inode, &db).unwrap();
        assert!(identity.open_readonly().is_err());
    }
}
