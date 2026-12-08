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
    use t3_native_protocol::{
        copied_bundle::MAX_BUNDLE_TRANSCRIPTS,
        persisted_navigation::{PERSISTED_NAVIGATION_MAX_WIRE_BYTES, PersistedNavigationCatalog},
    };
    use t3_native_server::services::orchestration::{
        copied_project_bundle::read_persisted_copied_project_bundle,
        project_threads_catalog::read_persisted_project_threads_catalog,
        thread_text_transcript::{
            SavedThreadTextTranscript, read_persisted_thread_text_transcript,
        },
    };

    pub(super) const USAGE: &str = "Expected --copied-snapshot /absolute/private/copy.sqlite --project EXACT_PROJECT_ID [--thread EXACT_THREAD_ID | --bundle --thread EXACT_THREAD_ID [--thread EXACT_THREAD_ID ...]].";
    pub(super) const REFUSED: &str = "The copied project data could not be read safely.";
    const MAX_TRANSCRIPT_WIRE_BYTES: usize = 4 * 1024 * 1024 + 4096;
    const MAX_DB_BYTES: i64 = 32 * 1024 * 1024;
    const LINKS: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_MAGICLINKS);
    const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

    #[derive(Debug, Eq, PartialEq)]
    pub(super) struct Input {
        pub path: PathBuf,
        pub project: String,
        pub thread: Option<String>,
        pub bundle: Vec<String>,
    }

    pub(super) fn arguments(
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<Input, &'static str> {
        let mut args = args.into_iter();
        if args.next().as_deref() != Some(OsStr::new("--copied-snapshot")) {
            return Err(USAGE);
        }
        let path = args.next().map(PathBuf::from).ok_or(USAGE)?;
        if args.next().as_deref() != Some(OsStr::new("--project")) {
            return Err(USAGE);
        }
        let project = read_id(args.next())?;
        let mut bundle = Vec::new();
        let thread = match args.next().as_deref() {
            None => None,
            Some(flag) if flag == OsStr::new("--thread") => Some(read_thread_id(args.next())?),
            Some(flag) if flag == OsStr::new("--bundle") => {
                while let Some(flag) = args.next() {
                    if flag != OsStr::new("--thread") || bundle.len() == MAX_BUNDLE_TRANSCRIPTS {
                        return Err(USAGE);
                    }
                    let id = read_thread_id(args.next())?;
                    if bundle.contains(&id) {
                        return Err(USAGE);
                    }
                    bundle.push(id);
                }
                if bundle.is_empty() {
                    return Err(USAGE);
                }
                None
            }
            Some(_) => return Err(USAGE),
        };
        if args.next().is_some() || !path.is_absolute() {
            return Err(USAGE);
        }
        Ok(Input {
            path,
            project,
            thread,
            bundle,
        })
    }

    fn read_id(argument: Option<OsString>) -> Result<String, &'static str> {
        let id = argument
            .and_then(|value| value.into_string().ok())
            .ok_or(USAGE)?;
        if id.is_empty() || id.len() > 256 || id.trim() != id || id.chars().any(char::is_control) {
            return Err(USAGE);
        }
        Ok(id)
    }

    fn read_thread_id(argument: Option<OsString>) -> Result<String, &'static str> {
        let id = read_id(argument)?;
        if id.starts_with("--") {
            return Err(USAGE);
        }
        Ok(id)
    }

    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ThreadEnvelope<'a> {
        project_id: &'a str,
        transcript: SavedThreadTextTranscript,
    }

    /// Parent and leaf are caller-chosen, never inferred. The private owner and
    /// stable inode checks are not a sandbox against hostile same-UID processes
    /// or a substitute for making a closed copy first. No current DB can be
    /// discovered through this helper.
    pub(super) fn read(
        path: &Path,
        project: &str,
        thread: Option<&str>,
    ) -> Result<Vec<u8>, &'static str> {
        read_output(path, project, thread, None)
    }

    pub(super) fn read_bundle(
        path: &Path,
        project: &str,
        thread_ids: &[String],
    ) -> Result<Vec<u8>, &'static str> {
        read_output(path, project, None, Some(thread_ids))
    }

    fn read_output(
        path: &Path,
        project: &str,
        thread: Option<&str>,
        bundle: Option<&[String]>,
    ) -> Result<Vec<u8>, &'static str> {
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
        let wire = if let Some(ids) = bundle {
            read_persisted_copied_project_bundle(&sql, project, ids).map_err(|_| REFUSED)?
        } else if let Some(thread_id) = thread {
            let transcript = read_persisted_thread_text_transcript(&sql, project, thread_id)
                .map_err(|_| REFUSED)?;
            if transcript.thread_id != thread_id {
                return Err(REFUSED);
            }
            let wire = serde_json::to_vec(&ThreadEnvelope {
                project_id: project,
                transcript,
            })
            .map_err(|_| REFUSED)?;
            if wire.len() > MAX_TRANSCRIPT_WIRE_BYTES {
                return Err(REFUSED);
            }
            wire
        } else {
            let catalog =
                read_persisted_project_threads_catalog(&sql, project).map_err(|_| REFUSED)?;
            let wire = serde_json::to_vec(&catalog).map_err(|_| REFUSED)?;
            if wire.len() > PERSISTED_NAVIGATION_MAX_WIRE_BYTES {
                return Err(REFUSED);
            }
            // Preserve the exact project-only wire and consumer validation.
            let mut decoder = serde_json::Deserializer::from_slice(&wire);
            PersistedNavigationCatalog::decode_for_project(&mut decoder, wire.len(), project)
                .map_err(|_| REFUSED)?;
            decoder.end().map_err(|_| REFUSED)?;
            wire
        };
        drop(sql);
        scope.require_stable()?;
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
        const THREAD: &str = "thread-approved-fixture";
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
            for name in [
                "projection_projects",
                "orchestration_v2_projection_threads",
                "orchestration_v2_projection_runs",
                "orchestration_v2_projection_turn_items",
            ] {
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
                let thread = format!("thread-{id}");
                let payload = json!({"id":thread,"projectId":id,"title":"Thread title","updatedAt":AT,
                                     "archivedAt":null,"deletedAt":null,"forkedFrom":null});
                writer
                    .execute(
                        "INSERT INTO orchestration_v2_projection_threads
                         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                          created_at,updated_at,payload_json)
                     VALUES(?1,?2,'Thread title','fixture','approval-required','default',?3,?3,?4)",
                        rusqlite::params![thread, id, AT, payload.to_string()],
                    )
                    .unwrap();
            }
            for owner in [PROJECT, "other"] {
                let thread = format!("thread-{owner}");
                let run = format!("run-{owner}");
                let run_payload = json!({"id":run,"threadId":thread,"status":"completed"});
                writer
                    .execute(
                        "INSERT INTO orchestration_v2_projection_runs
                         (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                         VALUES(?1,?2,1,'fixture','completed',?3,?4)",
                        rusqlite::params![run, thread, AT, run_payload.to_string()],
                    )
                    .unwrap();
                for (ordinal, kind, text) in [
                    (100, "user_message", "Generated question"),
                    (101, "assistant_message", "Generated answer"),
                ] {
                    let item = format!("item-{owner}-{ordinal}");
                    let message = format!("message-{ordinal}");
                    let payload = json!({
                        "id":item,"threadId":thread,"runId":run,"ordinal":ordinal,
                        "type":kind,"status":"completed","updatedAt":AT,"messageId":message,
                        "text":text,"createdBy":"user","inputIntent":"turn_start","streaming":false,
                    });
                    writer.execute(
                        "INSERT INTO orchestration_v2_projection_turn_items
                             (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
                         VALUES(?1,?2,?3,?4,?5,'completed',?6,?7)",
                        rusqlite::params![item,thread,run,ordinal,kind,AT,payload.to_string()],
                    ).unwrap();
                }
            }
            drop(writer);
            (directory, path)
        }

        #[test]
        fn named_closed_private_copy_returns_only_scoped_inert_metadata_and_is_unchanged() {
            let (directory, path) = fixture(false);
            let before = fs::read(&path).unwrap();
            let wire = read(&path, PROJECT, None).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&wire).unwrap(),
                json!({
                    "project":{"id":PROJECT,"title":"Generated original project"},
                    "threads":[{"id":THREAD,"projectId":PROJECT,"title":"Thread title"}],
                })
            );
            assert_eq!(read(&path, PROJECT, None).unwrap(), wire);
            assert_eq!(read(&path, "missing", None).unwrap_err(), REFUSED);
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(directory.path().read_dir().unwrap().count(), 1);
        }

        #[test]
        fn thread_mode_binds_the_exact_approved_project_and_does_not_modify_the_copy() {
            let (directory, path) = fixture(false);
            let before = fs::read(&path).unwrap();
            let wire = read(&path, PROJECT, Some(THREAD)).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&wire).unwrap(),
                json!({
                    "projectId":PROJECT,
                    "transcript":{"threadId":THREAD,"title":"Thread title","updatedAt":AT,
                        "items":[
                            {"itemId":format!("item-{PROJECT}-100"),"messageId":"message-100",
                             "ordinal":100,"role":"user","text":"Generated question"},
                            {"itemId":format!("item-{PROJECT}-101"),"messageId":"message-101",
                             "ordinal":101,"role":"assistant","text":"Generated answer"}
                        ]
                    }
                })
            );
            assert_eq!(
                read(&path, PROJECT, Some("thread-other")).unwrap_err(),
                REFUSED
            );
            assert_eq!(read(&path, "other", Some(THREAD)).unwrap_err(), REFUSED);
            assert_eq!(read(&path, PROJECT, Some("missing")).unwrap_err(), REFUSED);
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(directory.path().read_dir().unwrap().count(), 1);
        }

        #[test]
        fn bundle_emits_only_the_selected_transcript_and_leaves_the_snapshot_unchanged() {
            let (directory, path) = fixture(false);
            let before = fs::read(&path).unwrap();
            let wire = read_bundle(&path, PROJECT, &[THREAD.into()]).unwrap();
            let mut frames = wire.strip_prefix(b"T3CB\x01").unwrap();
            let mut next = || {
                let (length, rest) = frames.split_at(4);
                let length = u32::from_be_bytes(length.try_into().unwrap()) as usize;
                let (frame, tail) = rest.split_at(length);
                frames = tail;
                serde_json::from_slice::<Value>(frame).unwrap()
            };
            assert_eq!(next()["project"]["id"], PROJECT);
            let transcript = next();
            assert_eq!(transcript["projectId"], PROJECT);
            assert_eq!(transcript["transcript"]["threadId"], THREAD);
            assert_eq!(
                transcript["transcript"]["items"][1]["text"],
                "Generated answer"
            );
            assert!(frames.is_empty());
            assert_eq!(
                read_bundle(&path, PROJECT, &[THREAD.into(), "thread-other".into()]).unwrap_err(),
                REFUSED
            );
            assert_eq!(
                read_bundle(&path, PROJECT, &[THREAD.into(), THREAD.into()]).unwrap_err(),
                REFUSED
            );
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(directory.path().read_dir().unwrap().count(), 1);
        }

        #[test]
        fn rejects_links_sidecars_public_paths_and_wal_even_without_a_sidecar() {
            let (dir, path) = fixture(false);
            let symlink_path = dir.path().join("link.sqlite");
            symlink(&path, &symlink_path).unwrap();
            assert_eq!(read(&symlink_path, PROJECT, None).unwrap_err(), REFUSED);
            fs::remove_file(&symlink_path).unwrap();
            let hard_link = dir.path().join("hard.sqlite");
            fs::hard_link(&path, &hard_link).unwrap();
            assert_eq!(read(&path, PROJECT, None).unwrap_err(), REFUSED);
            fs::remove_file(&hard_link).unwrap();
            let leaf = path.file_name().unwrap().to_str().unwrap();
            for suffix in ["-wal", "-shm", "-journal"] {
                let sidecar = dir.path().join(format!("{leaf}{suffix}"));
                symlink("nonexistent", &sidecar).unwrap();
                assert_eq!(read(&path, PROJECT, None).unwrap_err(), REFUSED);
                fs::remove_file(sidecar).unwrap();
            }
            let child = dir.path().join("public-child");
            fs::create_dir(&child).unwrap();
            fs::set_permissions(&child, fs::Permissions::from_mode(0o755)).unwrap();
            let public = child.join("copy.sqlite");
            fs::copy(&path, &public).unwrap();
            assert_eq!(read(&public, PROJECT, None).unwrap_err(), REFUSED);
            let parent_alias = child.join("alias");
            symlink(dir.path(), &parent_alias).unwrap();
            assert_eq!(
                read(&parent_alias.join(leaf), PROJECT, None).unwrap_err(),
                REFUSED
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert_eq!(read(&path, PROJECT, None).unwrap_err(), REFUSED);
            let (_dir, wal) = fixture(true);
            assert_eq!(read(&wal, PROJECT, None).unwrap_err(), REFUSED);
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
                Input {
                    path: PathBuf::from("/copy.sqlite"),
                    project: PROJECT.into(),
                    thread: None,
                    bundle: Vec::new()
                }
            );
            assert!(cli(&["--copied-snapshot", "/copy.sqlite", "--thread", PROJECT]).is_err());
            assert!(
                cli(&[
                    "--copied-snapshot",
                    "/copy.sqlite",
                    "--project",
                    PROJECT,
                    "--thread"
                ])
                .is_err()
            );
            assert!(
                cli(&[
                    "--copied-snapshot",
                    "/copy.sqlite",
                    "--project",
                    PROJECT,
                    "--thread",
                    "--other"
                ])
                .is_err()
            );
            let chosen = cli(&[
                "--copied-snapshot",
                "/copy.sqlite",
                "--project",
                PROJECT,
                "--thread",
                "thread-exact",
            ])
            .unwrap();
            assert_eq!(chosen.project, PROJECT);
            assert_eq!(chosen.thread.as_deref(), Some("thread-exact"));
            let prefix = [
                "--copied-snapshot",
                "/copy.sqlite",
                "--project",
                PROJECT,
                "--bundle",
            ];
            assert!(cli(&prefix).is_err());
            for suffix in [
                vec!["--thread", THREAD, "--thread", THREAD],
                vec!["--thread", THREAD, "--thread"],
                vec![
                    "--thread", "1", "--thread", "2", "--thread", "3", "--thread", "4", "--thread",
                    "5",
                ],
            ] {
                assert!(cli(&[prefix.as_slice(), &suffix].concat()).is_err());
            }
            let chosen =
                cli(&[prefix.as_slice(), &["--thread", "b", "--thread", "a"]].concat()).unwrap();
            assert_eq!(chosen.bundle, ["b", "a"]);
            assert_eq!(chosen.thread, None);
            let (directory, _) = fixture(false);
            let missing = directory.path().join("does-not-exist.snapshot");
            assert_eq!(read(&missing, PROJECT, None).unwrap_err(), REFUSED);
            assert!(!missing.exists());
        }
    }
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    let input = match linux::arguments(std::env::args_os().skip(1)) {
        Ok(input) => input,
        Err(message) => {
            eprintln!("{message}");
            return std::process::ExitCode::from(2);
        }
    };
    let result = if input.bundle.is_empty() {
        linux::read(&input.path, &input.project, input.thread.as_deref())
    } else {
        linux::read_bundle(&input.path, &input.project, &input.bundle)
    };
    match result {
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
