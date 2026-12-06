//! Opt-in, local Git metadata for one explicitly linked native project.
//! The caller must separately authorize each read. The held root descriptor
//! must match the recorded Linux device/inode before opening either fixed
//! metadata file. A symbolic HEAD is a label, never a path to resolve.
//! This never invokes Git, reads a worktree file, or resolves a gitfile,
//! config, symlink, or split index.

use crate::{git_index_inventory::Inventory, native_project_store::ProjectStore};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkedIndexError {
    Unsupported,
    Unbound,
    Unavailable,
    UnsafeFile,
    TooLarge,
    InvalidIndex,
    InvalidHead,
}

pub fn read_linked_git_index(
    store: &ProjectStore,
    project_id: &str,
) -> Result<Inventory, LinkedIndexError> {
    #[cfg(target_os = "linux")]
    {
        linux::read(store, project_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store, project_id);
        Err(LinkedIndexError::Unsupported)
    }
}

/// Read only the linked directory's fixed HEAD metadata. A local symbolic
/// branch is a label; it need not resolve to an existing branch. Detached
/// HEAD returns None and never exposes the object ID.
pub fn read_linked_git_head(
    store: &ProjectStore,
    project_id: &str,
) -> Result<Option<String>, LinkedIndexError> {
    #[cfg(target_os = "linux")]
    {
        linux::read_head(store, project_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store, project_id);
        Err(LinkedIndexError::Unsupported)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{fs::File, io::Read, os::fd::AsRawFd, path::Path};

    use rustix::{
        fs::{self, FileType, Mode, OFlags, ResolveFlags, Stat},
        io::Errno,
    };

    use super::{Inventory, LinkedIndexError as Error, ProjectStore};
    use crate::{
        git_index_inventory::{MAX_INDEX_BYTES, parse_index_v2},
        native_project_store::StoreError,
    };

    const FLAGS: OFlags = OFlags::PATH.union(OFlags::CLOEXEC);
    const DIRECTORY: OFlags = FLAGS.union(OFlags::DIRECTORY);
    const NO_LINKS: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_MAGICLINKS);
    const WITHIN_ROOT: ResolveFlags = NO_LINKS
        .union(ResolveFlags::BENEATH)
        .union(ResolveFlags::NO_XDEV);

    const MAX_HEAD_BYTES: usize = 512;
    const MAX_BRANCH_BYTES: usize = 240;

    // There is deliberately no caller-provided metadata-relative path or
    // read budget. This confines use to exactly one of the fixed reads.
    #[derive(Clone, Copy)]
    enum MetadataFile {
        Index,
        Head,
    }

    impl MetadataFile {
        const fn path(self) -> &'static str {
            match self {
                Self::Index => ".git/index",
                Self::Head => ".git/HEAD",
            }
        }

        const fn limit(self) -> usize {
            match self {
                Self::Index => MAX_INDEX_BYTES,
                Self::Head => MAX_HEAD_BYTES,
            }
        }
    }

    pub(super) fn read(store: &ProjectStore, project_id: &str) -> Result<Inventory, Error> {
        let bytes = read_linked_metadata(store, project_id, MetadataFile::Index)?;
        parse_index_v2(&bytes).map_err(|_| Error::InvalidIndex)
    }

    pub(super) fn read_head(
        store: &ProjectStore,
        project_id: &str,
    ) -> Result<Option<String>, Error> {
        let bytes = read_linked_metadata(store, project_id, MetadataFile::Head)?;
        parse_head(&bytes)
    }

    fn parse_head(bytes: &[u8]) -> Result<Option<String>, Error> {
        let line = bytes.strip_suffix(b"\n").ok_or(Error::InvalidHead)?;
        if line.len() == 40
            && line
                .iter()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            && line.iter().any(|byte| *byte != b'0')
        {
            return Ok(None);
        }
        let label = line
            .strip_prefix(b"ref: refs/heads/")
            .ok_or(Error::InvalidHead)?;
        if label.len() > MAX_BRANCH_BYTES
            || label.windows(2).any(|pair| pair == b"..")
            || label.split(|byte| *byte == b'/').any(|component| {
                !component.first().is_some_and(u8::is_ascii_alphanumeric)
                    || !component.last().is_some_and(u8::is_ascii_alphanumeric)
                    || component.ends_with(b".lock")
                    || !component.iter().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
            })
        {
            return Err(Error::InvalidHead);
        }
        let branch = std::str::from_utf8(label).map_err(|_| Error::InvalidHead)?;
        Ok(Some(branch.into()))
    }

    fn read_linked_metadata(
        store: &ProjectStore,
        project_id: &str,
        metadata: MetadataFile,
    ) -> Result<Vec<u8>, Error> {
        let approved =
            store
                .linked_workspace_identity(project_id)
                .map_err(|error| match error {
                    StoreError::Invalid | StoreError::NotFound => Error::Unbound,
                    // A legacy binding's unobserved identity is deliberately generic.
                    _ => Error::Unavailable,
                })?;
        read_metadata(&approved.root, approved.dev, approved.ino, metadata)
    }

    fn reject_open(error: Errno) -> Error {
        match error {
            Errno::LOOP | Errno::XDEV | Errno::NOTDIR => Error::UnsafeFile,
            Errno::NOSYS | Errno::INVAL => Error::Unsupported,
            _ => Error::Unavailable,
        }
    }

    fn read_metadata(
        path: &Path,
        expected_dev: u64,
        expected_ino: u64,
        metadata: MetadataFile,
    ) -> Result<Vec<u8>, Error> {
        // Do not canonicalize and then open with ordinary path traversal: a
        // swapped symlink anywhere in the stored path must fail closed.
        let root =
            fs::openat2(fs::CWD, path, DIRECTORY, Mode::empty(), NO_LINKS).map_err(reject_open)?;
        let stat = fs::fstat(&root).map_err(|_| Error::Unavailable)?;
        if stat.st_dev != expected_dev || stat.st_ino != expected_ino {
            // A different regular directory at the same path gives no
            // authority to look up Git metadata there. Resolve below
            // the held original descriptor, not the workspace string again.
            return Err(Error::UnsafeFile);
        }
        let limit = metadata.limit();
        let target = fs::openat2(&root, metadata.path(), FLAGS, Mode::empty(), WITHIN_ROOT)
            .map_err(reject_open)?;
        let initial = checked_stat(&target, limit)?;

        // O_PATH checks the target's type without I/O. Reopen only this held
        // descriptor through a verified procfs mount; never re-resolve the
        // workspace pathname with readable flags or open a special file.
        let proc_root = fs::open("/proc", DIRECTORY | OFlags::NOFOLLOW, Mode::empty())
            .map_err(|_| Error::Unavailable)?;
        let fs_type = fs::fstatfs(&proc_root)
            .map_err(|_| Error::Unavailable)?
            .f_type;
        if fs_type != fs::PROC_SUPER_MAGIC {
            return Err(Error::Unsupported);
        }
        let proc_fds = fs::openat2(
            &proc_root,
            "self/fd",
            DIRECTORY,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(reject_open)?;
        let fd_name = target.as_raw_fd().to_string();
        let readable = fs::openat(
            &proc_fds,
            fd_name.as_str(),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
        )
        .map_err(|_| Error::Unavailable)?;
        let before = checked_stat(&readable, limit)?;
        if !same_snapshot(&initial, &before) {
            return Err(Error::UnsafeFile);
        }

        let file = File::from(readable);
        let mut bytes = Vec::new();
        (&file)
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Unavailable)?;
        if bytes.len() > limit {
            return Err(Error::TooLarge);
        }
        let after = checked_stat(&file, limit)?;
        if !same_snapshot(&before, &after) || usize::try_from(after.st_size) != Ok(bytes.len()) {
            return Err(Error::UnsafeFile);
        }
        Ok(bytes)
    }

    fn checked_stat(fd: impl std::os::fd::AsFd, limit: usize) -> Result<Stat, Error> {
        let st = fs::fstat(fd).map_err(|_| Error::Unavailable)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 {
            return Err(Error::UnsafeFile);
        }
        if !usize::try_from(st.st_size).is_ok_and(|len| len <= limit) {
            return Err(Error::TooLarge);
        }
        Ok(st)
    }

    fn same_snapshot(a: &Stat, b: &Stat) -> bool {
        a.st_dev == b.st_dev
            && a.st_ino == b.st_ino
            && a.st_mode == b.st_mode
            && a.st_size == b.st_size
            && a.st_mtime == b.st_mtime
            && a.st_mtime_nsec == b.st_mtime_nsec
            && a.st_ctime == b.st_ctime
            && a.st_ctime_nsec == b.st_ctime_nsec
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{
        fs,
        os::unix::{fs::symlink, prelude::PermissionsExt as _},
        path::PathBuf,
    };

    use uuid::Uuid;

    use super::{
        LinkedIndexError as Error, ProjectStore, read_linked_git_head, read_linked_git_index,
    };
    use crate::{
        git_index_inventory::{IndexMode, MAX_INDEX_BYTES},
        native_project_store::Command,
    };

    const INDEX_V2: &str = concat!(
        "444952430000000200000001000000010000000000000001000000000000000100000001000081a4",
        "000000000000000000000000abababababababababababababababababababab000c67656e6572",
        "617465642e72730000000000001c10a873601e5e6429a0a8f0e4b9391232bdb88e"
    );

    struct Fixture {
        area: tempfile::TempDir,
        store: ProjectStore,
        project: String,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let area = tempfile::tempdir().unwrap();
            let state = area.path().join("private-state");
            fs::create_dir(&state).unwrap();
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
            let root = area.path().join("generated-workspace");
            fs::create_dir(&root).unwrap();
            let root = fs::canonicalize(root).unwrap();
            let store = ProjectStore::open(&state).unwrap();
            let project = Uuid::new_v4().to_string();
            store
                .dispatch(Command::ProjectCreate {
                    command_id: Uuid::new_v4().to_string(),
                    project_id: project.clone(),
                    title: "Generated workspace".into(),
                })
                .unwrap();
            Self {
                area,
                store,
                project,
                root,
            }
        }

        fn bind(&self) {
            self.store
                .link_project_workspace(&self.project, &self.root)
                .unwrap();
        }

        fn index(&self) -> PathBuf {
            self.root.join(".git/index")
        }

        fn head(&self) -> PathBuf {
            self.root.join(".git/HEAD")
        }

        fn read_head(&self) -> Result<Option<String>, Error> {
            read_linked_git_head(&self.store, &self.project)
        }

        fn read(&self) -> Result<crate::git_index_inventory::Inventory, Error> {
            read_linked_git_index(&self.store, &self.project)
        }
    }

    #[test]
    fn refuses_unbound_projects_even_if_generated_repository_exists() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.index().parent().unwrap()).unwrap();
        fs::write(fixture.index(), hex::decode(INDEX_V2).unwrap()).unwrap();
        assert!(matches!(fixture.read(), Err(Error::Unbound)));
        assert!(matches!(
            read_linked_git_index(&fixture.store, "not-a-project"),
            Err(Error::Unbound)
        ));
    }

    #[test]
    fn reads_only_generated_index_and_ignores_configuration_and_worktree() {
        let fixture = Fixture::new();
        let git_dir = fixture.root.join(".git");
        fs::create_dir(&git_dir).unwrap();
        let bytes = hex::decode(INDEX_V2).unwrap();
        fs::write(fixture.index(), &bytes).unwrap();
        fs::write(git_dir.join("config"), "not read or parsed").unwrap();
        fixture.bind();

        // The indexed file need not exist. The result comes from index v2,
        // not a directory walk, process, worktree file or config.
        let found = fixture.read().unwrap();
        assert_eq!(found.entries.len(), 1);
        assert_eq!(found.entries[0].path, "generated.rs");
        assert_eq!(found.entries[0].mode, IndexMode::Regular);
        assert_eq!(found.entries[0].stage, 0);
        assert_eq!(fs::read(fixture.index()).unwrap(), bytes);
    }

    #[test]
    fn rejects_root_gitdir_index_symlinks_and_gitfile_redirection() {
        let fixture = Fixture::new();
        fixture.bind();
        let external = fixture.area.path().join("external-gitdir");
        fs::create_dir(&external).unwrap();
        let bytes = hex::decode(INDEX_V2).unwrap();
        fs::write(external.join("index"), &bytes).unwrap();

        let git_dir = fixture.root.join(".git");
        symlink(&external, &git_dir).unwrap();
        assert!(matches!(fixture.read(), Err(Error::UnsafeFile)));
        fs::remove_file(&git_dir).unwrap();
        fs::write(&git_dir, format!("gitdir: {}\n", external.display())).unwrap();
        assert!(matches!(fixture.read(), Err(Error::UnsafeFile)));
        fs::remove_file(&git_dir).unwrap();
        fs::create_dir(&git_dir).unwrap();
        symlink(external.join("index"), fixture.index()).unwrap();
        assert!(matches!(fixture.read(), Err(Error::UnsafeFile)));
        fs::remove_file(fixture.index()).unwrap();
        fs::write(fixture.index(), &bytes).unwrap();

        let moved = fixture.area.path().join("moved-workspace");
        fs::rename(&fixture.root, &moved).unwrap();
        symlink(&moved, &fixture.root).unwrap();
        assert!(matches!(fixture.read(), Err(Error::UnsafeFile)));
    }

    #[test]
    fn legacy_link_without_observed_identity_requires_an_explicit_same_root_rebind() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.root.join(".git")).unwrap();
        fs::write(fixture.index(), hex::decode(INDEX_V2).unwrap()).unwrap();
        fixture.bind();

        let conn = rusqlite::Connection::open(
            fixture
                .area
                .path()
                .join("private-state")
                .join(crate::native_project_store::STORE_FILE),
        )
        .unwrap();
        assert_eq!(
            conn.execute(
                "UPDATE native_project_workspaces SET root_device = NULL, root_inode = NULL
                 WHERE project_id = ?1",
                [&fixture.project],
            )
            .unwrap(),
            1
        );
        drop(conn);

        assert_eq!(fixture.read(), Err(Error::Unavailable));
        fixture.bind();
        assert_eq!(fixture.read().unwrap().entries[0].path, "generated.rs");
    }

    #[test]
    fn rejects_same_path_different_directory_before_lookup_but_keeps_original() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.root.join(".git")).unwrap();
        let bytes = hex::decode(INDEX_V2).unwrap();
        fs::write(fixture.index(), &bytes).unwrap();
        fixture.bind();
        assert_eq!(fixture.read().unwrap().entries[0].path, "generated.rs");

        let original = fixture.area.path().join("kept-original-directory");
        fs::rename(&fixture.root, &original).unwrap();
        fs::create_dir(&fixture.root).unwrap();
        // Even with no index at all in the replacement directory, report
        // identity failure rather than attempting to look up its index.
        assert_eq!(fixture.read(), Err(Error::UnsafeFile));
        fs::create_dir(fixture.root.join(".git")).unwrap();
        fs::write(fixture.index(), &bytes).unwrap();
        assert_eq!(fixture.read(), Err(Error::UnsafeFile));
        fs::remove_dir_all(&fixture.root).unwrap();

        // Preserve the approved inode; a normal change to that directory or
        // atomic index file replacement does not revoke its physical identity.
        fs::rename(&original, &fixture.root).unwrap();
        fs::write(fixture.root.join("generated.rs"), "not read").unwrap();
        let rewritten = fixture.root.join(".git/index.lock");
        fs::write(&rewritten, &bytes).unwrap();
        fs::rename(&rewritten, fixture.index()).unwrap();
        assert_eq!(fixture.read().unwrap().entries[0].path, "generated.rs");
    }

    #[test]
    fn rejects_nonregular_hardlinked_oversized_and_truncated_index_files() {
        let fixture = Fixture::new();
        fixture.bind();
        fs::create_dir_all(fixture.index()).unwrap();
        assert!(matches!(fixture.read(), Err(Error::UnsafeFile)));
        fs::remove_dir(fixture.index()).unwrap();

        let bytes = hex::decode(INDEX_V2).unwrap();
        let alias = fixture.area.path().join("hardlink-target");
        fs::write(&alias, &bytes).unwrap();
        fs::hard_link(&alias, fixture.index()).unwrap();
        assert!(matches!(fixture.read(), Err(Error::UnsafeFile)));
        fs::remove_file(fixture.index()).unwrap();

        let file = fs::File::create(fixture.index()).unwrap();
        file.set_len(MAX_INDEX_BYTES as u64 + 1).unwrap();
        assert!(matches!(fixture.read(), Err(Error::TooLarge)));
        drop(file);
        fs::write(fixture.index(), &bytes[..bytes.len() - 1]).unwrap();
        assert!(matches!(fixture.read(), Err(Error::InvalidIndex)));
    }

    #[test]
    fn head_reads_only_the_symbolic_label_or_returns_redacted_detached_state() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.root.join(".git")).unwrap();
        fs::write(fixture.head(), b"ref: refs/heads/feature/Build-2.1\n").unwrap();
        assert_eq!(fixture.read_head(), Err(Error::Unbound));
        fixture.bind();
        // This branch does not exist: a fixed HEAD read does not open refs
        // or the index, so it can report the symbolic label even before a commit.
        assert_eq!(fixture.read_head(), Ok(Some("feature/Build-2.1".into())));
        fs::write(
            fixture.head(),
            b"0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(fixture.read_head(), Ok(None));
        assert!(!fixture.root.join(".git/refs").exists());
        assert!(!fixture.index().exists());
    }

    #[test]
    fn head_rejects_untrusted_ref_formats_ids_and_large_files() {
        let fixture = Fixture::new();
        fs::create_dir(fixture.root.join(".git")).unwrap();
        fixture.bind();
        for bad in [
            b"ref: refs/tags/private\n".as_slice(),
            b"ref: refs/remotes/origin/main\n",
            b"ref: refs/heads/main",
            b"ref: refs/heads/main\r\n",
            b"ref: refs/heads/main\nref: refs/heads/unsafe\n",
            b"ref: refs/heads/a/../b\n",
            b"ref: refs/heads/a..b\n",
            b"ref: refs/heads/-name\n",
            b"ref: refs/heads/name_\n",
            b"ref: refs/heads/x.lock/name\n",
            b"ref: refs/heads/a/@{1}\n",
            b"ref: refs/heads/a//b\n",
            b"ref: refs/heads/\n",
            b"ref: refs/heads/branch\0hidden\n",
            b"ref: refs/heads/user:token\n",
            b"ref: refs/heads/\xc3\xa9\n",
            b"0123456789ABCDEF0123456789abcdef01234567\n",
            b"0000000000000000000000000000000000000000\n",
        ] {
            fs::write(fixture.head(), bad).unwrap();
            assert_eq!(fixture.read_head(), Err(Error::InvalidHead));
        }

        let largest = "a".repeat(240);
        fs::write(fixture.head(), format!("ref: refs/heads/{largest}\n")).unwrap();
        assert_eq!(fixture.read_head(), Ok(Some(largest.clone())));
        fs::write(fixture.head(), format!("ref: refs/heads/{largest}Z\n")).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::InvalidHead));
        fs::write(fixture.head(), vec![b'x'; 513]).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::TooLarge));
    }

    #[test]
    fn head_refuses_directory_substitution_and_does_not_follow_gitfiles_or_links() {
        let fixture = Fixture::new();
        fixture.bind();
        let external = fixture.area.path().join("other-gitdir");
        fs::create_dir(&external).unwrap();
        fs::write(external.join("HEAD"), b"ref: refs/heads/out-of-scope\n").unwrap();

        let git_dir = fixture.root.join(".git");
        symlink(&external, &git_dir).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::UnsafeFile));
        fs::remove_file(&git_dir).unwrap();
        fs::write(&git_dir, format!("gitdir: {}\n", external.display())).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::UnsafeFile));
        fs::remove_file(&git_dir).unwrap();
        fs::create_dir(&git_dir).unwrap();

        symlink(external.join("HEAD"), fixture.head()).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::UnsafeFile));
        fs::remove_file(fixture.head()).unwrap();
        fs::hard_link(external.join("HEAD"), fixture.head()).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::UnsafeFile));
        fs::remove_file(fixture.head()).unwrap();
        fs::create_dir(fixture.head()).unwrap();
        assert_eq!(fixture.read_head(), Err(Error::UnsafeFile));
        fs::remove_dir(fixture.head()).unwrap();

        let moved = fixture.area.path().join("previous-root");
        fs::rename(&fixture.root, &moved).unwrap();
        fs::create_dir_all(fixture.root.join(".git")).unwrap();
        fs::write(fixture.head(), b"ref: refs/heads/out-of-scope\n").unwrap();
        assert_eq!(fixture.read_head(), Err(Error::UnsafeFile));
    }
}
