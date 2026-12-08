//! Explicit offline example. Reads only an already-made, private, quiescent
//! rollback-journal SQLite copy on Linux; never opens a default state path.

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        ffi::{OsStr, OsString},
        fs::File,
        io::Read,
        os::unix::ffi::{OsStrExt, OsStringExt},
        path::{Component, Path, PathBuf},
        time::Duration,
    };

    use rusqlite::{Connection, OpenFlags};
    use rustix::{
        fd::OwnedFd,
        fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags, Stat, fstat, openat2, statat},
        io::Errno,
        process::geteuid,
    };
    use t3_native_protocol::persisted_navigation::{
        PERSISTED_NAVIGATION_MAX_WIRE_BYTES, PersistedNavigationCatalog,
    };
    use t3_native_server::services::orchestration::project_threads_catalog::read_persisted_project_threads_catalog;

    pub(super) const USAGE: &str =
        "Expected --copied-snapshot /absolute/private/copy.sqlite --project EXACT_PROJECT_ID.";
    pub(super) const REFUSED: &str = "The copied project catalog could not be read safely.";
    const MAX_DB_BYTES: i64 = 32 * 1024 * 1024;
    const LINKS: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_MAGICLINKS);
    const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

    pub(super) fn arguments(
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<(PathBuf, String), &'static str> {
        let mut args = args.into_iter();
        if args.next().as_deref() != Some(OsStr::new("--copied-snapshot")) {
            return Err(USAGE);
        }
        let path = args.next().map(PathBuf::from).ok_or(USAGE)?;
        if args.next().as_deref() != Some(OsStr::new("--project")) {
            return Err(USAGE);
        }
        let project = args
            .next()
            .and_then(|value| value.into_string().ok())
            .ok_or(USAGE)?;
        if args.next().is_some()
            || !path.is_absolute()
            || project.is_empty()
            || project.len() > 256
            || project.trim() != project
            || project.chars().any(char::is_control)
        {
            return Err(USAGE);
        }
        Ok((path, project))
    }

    /// Parent and leaf are caller-chosen, never inferred. The private owner and
    /// stable inode checks are not a sandbox against hostile same-UID processes
    /// or a substitute for making a closed copy first. No current DB can be
    /// discovered through this helper.
    pub(super) fn read(path: &Path, project: &str) -> Result<Vec<u8>, &'static str> {
        let scope = Snapshot::probe(path)?;
        scope.require_stable()?;
        let sql = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| REFUSED)?;
        sql.busy_timeout(Duration::from_millis(150))
            .map_err(|_| REFUSED)?;
        sql.pragma_update(None, "trusted_schema", false)
            .map_err(|_| REFUSED)?;
        sql.pragma_update(None, "query_only", true)
            .map_err(|_| REFUSED)?;
        scope.require_stable()?;
        let catalog = read_persisted_project_threads_catalog(&sql, project).map_err(|_| REFUSED)?;
        drop(sql);
        scope.require_stable()?;
        let wire = serde_json::to_vec(&catalog).map_err(|_| REFUSED)?;
        if wire.len() > PERSISTED_NAVIGATION_MAX_WIRE_BYTES {
            return Err(REFUSED);
        }
        // Check the exact emitted bytes against the native consumer contract.
        let mut decoder = serde_json::Deserializer::from_slice(&wire);
        PersistedNavigationCatalog::decode_for_project(&mut decoder, wire.len(), project)
            .map_err(|_| REFUSED)?;
        decoder.end().map_err(|_| REFUSED)?;
        Ok(wire)
    }

    struct Snapshot<'a> {
        directory: OwnedFd,
        parent_path: &'a Path,
        leaf: &'a OsStr,
        parent_identity: Stat,
        created: Stat,
    }

    impl<'a> Snapshot<'a> {
        fn probe(path: &'a Path) -> Result<Self, &'static str> {
            // Require the exact absolute lexical spelling without resolving any
            // symlinks. The basename remains literal and never enters URI parsing.
            if !path.is_absolute()
                || path
                    .components()
                    .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
                || path.components().collect::<PathBuf>().as_os_str() != path.as_os_str()
            {
                return Err(REFUSED);
            }
            let parent_path = path.parent().ok_or(REFUSED)?;
            let leaf = path.file_name().ok_or(REFUSED)?;
            let directory = open_directory(parent_path)?;
            let parent = fstat(&directory).map_err(|_| REFUSED)?;
            if parent.st_uid != geteuid().as_raw() || parent.st_mode & 0o7777 != 0o700 {
                return Err(REFUSED);
            }
            let named = statat(&directory, leaf, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| REFUSED)?;
            require_db(&named)?;
            let fd = openat2(
                &directory,
                leaf,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                LINKS | ResolveFlags::BENEATH,
            )
            .map_err(|_| REFUSED)?;
            let created = fstat(&fd).map_err(|_| REFUSED)?;
            require_db(&created)?;
            if !same_file(&created, &named) {
                return Err(REFUSED);
            }
            let mut file = File::from(fd);
            let mut header = [0_u8; 100];
            file.read_exact(&mut header).map_err(|_| REFUSED)?;
            if &header[..16] != SQLITE_HEADER || header[18..20] != [1, 1] {
                return Err(REFUSED);
            }
            // Close the raw SQLite descriptor before the engine takes POSIX
            // locks; closing a second raw fd later can release those locks.
            drop(file);
            let scope = Self {
                directory,
                parent_path,
                leaf,
                parent_identity: parent,
                created,
            };
            scope.require_stable()?;
            Ok(scope)
        }

        fn require_stable(&self) -> Result<(), &'static str> {
            let current_dir = open_directory(self.parent_path)?;
            let parent = fstat(&current_dir).map_err(|_| REFUSED)?;
            if parent.st_uid != geteuid().as_raw()
                || parent.st_mode & 0o7777 != 0o700
                || parent.st_dev != self.parent_identity.st_dev
                || parent.st_ino != self.parent_identity.st_ino
            {
                return Err(REFUSED);
            }
            let named = statat(&self.directory, self.leaf, AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| REFUSED)?;
            require_db(&named)?;
            if !same_file(&self.created, &named) {
                return Err(REFUSED);
            }
            for suffix in [
                b"-wal".as_slice(),
                b"-shm".as_slice(),
                b"-journal".as_slice(),
            ] {
                let mut sidecar = self.leaf.as_bytes().to_vec();
                sidecar.extend_from_slice(suffix);
                if !matches!(
                    statat(
                        &self.directory,
                        OsString::from_vec(sidecar).as_os_str(),
                        AtFlags::SYMLINK_NOFOLLOW
                    ),
                    Err(Errno::NOENT)
                ) {
                    return Err(REFUSED);
                }
            }
            Ok(())
        }
    }

    fn open_directory(path: &Path) -> Result<OwnedFd, &'static str> {
        openat2(
            rustix::fs::CWD,
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            LINKS,
        )
        .map_err(|_| REFUSED)
    }

    fn require_db(file: &Stat) -> Result<(), &'static str> {
        if FileType::from_raw_mode(file.st_mode) != FileType::RegularFile
            || file.st_uid != geteuid().as_raw()
            || file.st_mode & 0o7777 != 0o600
            || file.st_nlink != 1
            || !(100..=MAX_DB_BYTES).contains(&file.st_size)
        {
            return Err(REFUSED);
        }
        Ok(())
    }

    fn same_file(left: &Stat, right: &Stat) -> bool {
        left.st_dev == right.st_dev
            && left.st_ino == right.st_ino
            && left.st_size == right.st_size
            && left.st_mtime == right.st_mtime
            && left.st_mtime_nsec == right.st_mtime_nsec
            && left.st_ctime == right.st_ctime
            && left.st_ctime_nsec == right.st_ctime_nsec
    }

    #[cfg(test)]
    mod tests {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };

        use serde_json::{Value, json};

        use super::*;

        const PROJECT: &str = "approved-fixture";
        const AT: &str = "2026-05-01T10:00:00.000Z";

        fn fixture(wal: bool) -> (tempfile::TempDir, PathBuf) {
            let directory = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let path = directory.path().join("not-the-default-filename.sqlite");
            let writer = Connection::open(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            if wal {
                writer.pragma_update(None, "journal_mode", "WAL").unwrap();
            }
            let schema = include_str!("../src/services/orchestration/schema.sql");
            for name in ["projection_projects", "orchestration_v2_projection_threads"] {
                let prefix = format!("CREATE TABLE {name} (");
                let ddl = schema
                    .split("\n--;\n")
                    .find(|ddl| ddl.trim_start().starts_with(&prefix))
                    .unwrap();
                writer.execute_batch(ddl).unwrap();
            }
            for (id, title) in [
                (PROJECT, "Generated original project"),
                ("other", "Do not show"),
            ] {
                writer
                    .execute(
                        "INSERT INTO projection_projects
                         (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                     VALUES(?1,?2,'never-read-this-path','never-read-these-scripts',?3,?3)",
                        rusqlite::params![id, title, AT],
                    )
                    .unwrap();
                let payload = json!({"id":id,"projectId":id,"title":"Thread title","updatedAt":AT,
                                     "archivedAt":null,"deletedAt":null});
                writer
                    .execute(
                        "INSERT INTO orchestration_v2_projection_threads
                         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                          created_at,updated_at,payload_json)
                     VALUES(?1,?1,'Thread title','fixture','approval-required','default',?2,?2,?3)",
                        rusqlite::params![id, AT, payload.to_string()],
                    )
                    .unwrap();
            }
            drop(writer);
            (directory, path)
        }

        #[test]
        fn named_closed_private_copy_returns_only_scoped_inert_metadata_and_is_unchanged() {
            let (directory, path) = fixture(false);
            let before = fs::read(&path).unwrap();
            let wire = read(&path, PROJECT).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&wire).unwrap(),
                json!({
                    "project":{"id":PROJECT,"title":"Generated original project"},
                    "threads":[{"id":PROJECT,"projectId":PROJECT,"title":"Thread title"}],
                })
            );
            assert_eq!(read(&path, PROJECT).unwrap(), wire);
            assert_eq!(read(&path, "missing").unwrap_err(), REFUSED);
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(directory.path().read_dir().unwrap().count(), 1);
        }

        #[test]
        fn rejects_links_sidecars_public_paths_and_wal_even_without_a_sidecar() {
            let (dir, path) = fixture(false);
            let symlink_path = dir.path().join("link.sqlite");
            symlink(&path, &symlink_path).unwrap();
            assert_eq!(read(&symlink_path, PROJECT).unwrap_err(), REFUSED);
            fs::remove_file(&symlink_path).unwrap();
            let hard_link = dir.path().join("hard.sqlite");
            fs::hard_link(&path, &hard_link).unwrap();
            assert_eq!(read(&path, PROJECT).unwrap_err(), REFUSED);
            fs::remove_file(&hard_link).unwrap();
            let leaf = path.file_name().unwrap().to_str().unwrap();
            for suffix in ["-wal", "-shm", "-journal"] {
                let sidecar = dir.path().join(format!("{leaf}{suffix}"));
                symlink("nonexistent", &sidecar).unwrap();
                assert_eq!(read(&path, PROJECT).unwrap_err(), REFUSED);
                fs::remove_file(sidecar).unwrap();
            }
            let child = dir.path().join("public-child");
            fs::create_dir(&child).unwrap();
            fs::set_permissions(&child, fs::Permissions::from_mode(0o755)).unwrap();
            let public = child.join("copy.sqlite");
            fs::copy(&path, &public).unwrap();
            assert_eq!(read(&public, PROJECT).unwrap_err(), REFUSED);
            let parent_alias = child.join("alias");
            symlink(dir.path(), &parent_alias).unwrap();
            assert_eq!(
                read(&parent_alias.join(leaf), PROJECT).unwrap_err(),
                REFUSED
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert_eq!(read(&path, PROJECT).unwrap_err(), REFUSED);
            let (_dir, wal) = fixture(true);
            assert_eq!(read(&wal, PROJECT).unwrap_err(), REFUSED);
        }

        #[test]
        fn requires_explicit_absolute_copy_and_project_and_does_not_create_files() {
            let cli = |args: &[&str]| arguments(args.iter().copied().map(OsString::from));
            assert!(cli(&[]).is_err());
            assert!(cli(&["--copied-snapshot", "relative.sqlite", "--project", PROJECT]).is_err());
            assert!(
                cli(&[
                    "--copied-snapshot",
                    "/copy.sqlite",
                    "--project",
                    PROJECT,
                    "unexpected"
                ])
                .is_err()
            );
            assert!(cli(&["--copied-snapshot", "/copy.sqlite", "--project", " alias"]).is_err());
            assert_eq!(
                cli(&["--copied-snapshot", "/copy.sqlite", "--project", PROJECT]).unwrap(),
                (PathBuf::from("/copy.sqlite"), PROJECT.into())
            );
            let (directory, _) = fixture(false);
            let missing = directory.path().join("does-not-exist.snapshot");
            assert_eq!(read(&missing, PROJECT).unwrap_err(), REFUSED);
            assert!(!missing.exists());
        }
    }
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    let (path, project) = match linux::arguments(std::env::args_os().skip(1)) {
        Ok(input) => input,
        Err(message) => {
            eprintln!("{message}");
            return std::process::ExitCode::from(2);
        }
    };
    match linux::read(&path, &project) {
        Ok(wire) if std::io::stdout().lock().write_all(&wire).is_ok() => {
            std::process::ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{}", linux::REFUSED);
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("This read-only example requires Linux with openat2.");
    std::process::ExitCode::FAILURE
}
