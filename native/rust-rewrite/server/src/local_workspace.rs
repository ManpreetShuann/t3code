//! Private Linux building block for a caller-approved, bounded source preview.
//! It is intentionally disconnected from all HTTP, RPC and CLI entry points.
//! An approved manifest grants access to those bytes; filename filtering is
//! defense in depth, not a promise that source code contains no secrets.

use std::{collections::BTreeSet, fs::File, io::Read, os::fd::AsRawFd, path::Path};

use rustix::{
    fd::OwnedFd,
    fs::{self, FileType, Mode, OFlags, ResolveFlags, Stat},
};

const FILE_LIMIT: usize = 32;
const TEXT_LIMIT: usize = 8 * 1024;
const RELATIVE_LIMIT: usize = 192;
const DEPTH_LIMIT: usize = 8;

const WITHIN_ROOT: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS)
    .union(ResolveFlags::NO_XDEV);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadError {
    InvalidRoot,
    InvalidManifest,
    NotApproved,
    Unavailable,
    UnsafeFile,
    TooLarge,
    NonText,
}

pub struct ApprovedWorkspace {
    root: OwnedFd,
    proc_fds: OwnedFd,
    manifest: BTreeSet<String>,
}

impl ApprovedWorkspace {
    /// Pin the operator-selected directory and a finite immutable manifest.
    /// Neither root nor manifest may come from a later preview request.
    /// Callers must obtain separate approval for precisely these files.
    pub fn open(root: &Path, approved: &[&str]) -> Result<Self, ReadError> {
        if !root.is_absolute() || root.parent().is_none() {
            return Err(ReadError::InvalidRoot);
        }
        if approved.is_empty() || approved.len() > FILE_LIMIT {
            return Err(ReadError::InvalidManifest);
        }
        let mut manifest = BTreeSet::new();
        for path in approved {
            if !safe_source_path(path) || !manifest.insert((*path).to_owned()) {
                return Err(ReadError::InvalidManifest);
            }
        }
        // No canonicalize-then-open fallback. The operator selects a fully
        // qualified root; opening it may legitimately enter a separate mount.
        let fd_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let root = fs::openat2(
            fs::CWD,
            root,
            fd_flags,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|_| ReadError::Unavailable)?;
        // Prove the kernel accepts the full restrictive flag set now.
        fs::openat2(&root, ".", fd_flags, Mode::empty(), WITHIN_ROOT)
            .map_err(|_| ReadError::Unavailable)?;

        // Opening the magic link is safe only for our own still-held O_PATH
        // descriptor. The relative numeric name is never taken from input.
        let proc_root = fs::open("/proc", fd_flags | OFlags::NOFOLLOW, Mode::empty())
            .map_err(|_| ReadError::Unavailable)?;
        if fs::fstatfs(&proc_root)
            .map_err(|_| ReadError::Unavailable)?
            .f_type
            != fs::PROC_SUPER_MAGIC
        {
            return Err(ReadError::Unavailable);
        }
        // `self` is a kernel-generated relative symlink on procfs. Follow
        // it beneath the verified mount, not through another mounted tree.
        let proc_fds = fs::openat2(
            &proc_root,
            "self/fd",
            fd_flags,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|_| ReadError::Unavailable)?;
        Ok(Self {
            root,
            proc_fds,
            manifest,
        })
    }

    /// List approved relative identifiers, not the workspace's directory entries.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.manifest.iter().map(String::as_str)
    }

    /// Read at most 8 KiB from exactly one approved path. This opens a
    /// descriptor relative to the original root even if the root is renamed.
    pub fn read_text(&self, path: &str) -> Result<String, ReadError> {
        let path = self.manifest.get(path).ok_or(ReadError::NotApproved)?;
        let (_, _, buffer) = self.read_confined_regular(path, TEXT_LIMIT)?;
        let text = String::from_utf8(buffer).map_err(|_| ReadError::NonText)?;
        if text.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }) {
            return Err(ReadError::NonText);
        }
        Ok(text)
    }

    /// Only the isolated, explicitly comparison-enabled Files listener uses
    /// this method. Read an approved text file and the fixed Git index through
    /// the same pinned root, without invoking Git or requesting other paths.
    pub fn compare_approved_index_bytes(
        &self,
        path: &str,
    ) -> Result<crate::git_index_inventory::FileByteComparison, ReadError> {
        if !self.manifest.contains(path) {
            return Err(ReadError::NotApproved);
        }
        let (index, before, bytes) =
            self.read_confined_regular(".git/index", crate::git_index_inventory::MAX_INDEX_BYTES)?;
        let text = self.read_text(path)?;
        let comparison =
            crate::git_index_inventory::compare_regular_bytes(&bytes, path, text.as_bytes())
                .map_err(|_| ReadError::UnsafeFile)?;
        // Prevent an optimistic comparison from mixing file bytes with an
        // in-place rewrite of the index read earlier in the request.
        let after = checked_stat(&index, crate::git_index_inventory::MAX_INDEX_BYTES)?;
        if !same_snapshot(&before, &after) {
            return Err(ReadError::UnsafeFile);
        }
        Ok(comparison)
    }

    fn read_confined_regular(
        &self,
        relative: &str,
        limit: usize,
    ) -> Result<(File, Stat, Vec<u8>), ReadError> {
        let target = fs::openat2(
            &self.root,
            relative,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            WITHIN_ROOT,
        )
        .map_err(|_| ReadError::Unavailable)?;
        // Opening the path directly O_RDONLY would let a special file cause
        // I/O side effects before metadata could be checked.
        let initial = checked_stat(&target, limit)?;
        let fd_name = target.as_raw_fd().to_string();
        let content_fd = fs::openat(
            &self.proc_fds,
            fd_name.as_str(),
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
        )
        .map_err(|_| ReadError::Unavailable)?;
        let before = checked_stat(&content_fd, limit)?;
        if !same_snapshot(&initial, &before) {
            return Err(ReadError::UnsafeFile);
        }
        let file = File::from(content_fd);
        let mut buffer = Vec::new();
        (&file)
            .take((limit + 1) as u64)
            .read_to_end(&mut buffer)
            .map_err(|_| ReadError::Unavailable)?;
        if buffer.len() > limit {
            return Err(ReadError::TooLarge);
        }
        let after = checked_stat(&file, limit)?;
        if !same_snapshot(&before, &after) || after.st_size as usize != buffer.len() {
            return Err(ReadError::UnsafeFile);
        }
        Ok((file, after, buffer))
    }
}

fn checked_stat(fd: impl std::os::fd::AsFd, limit: usize) -> Result<Stat, ReadError> {
    let st = fs::fstat(fd).map_err(|_| ReadError::Unavailable)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 {
        return Err(ReadError::UnsafeFile);
    }
    match usize::try_from(st.st_size) {
        Ok(size) if size <= limit => {}
        _ => return Err(ReadError::TooLarge),
    }
    Ok(st)
}

fn same_snapshot(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
        && a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
        && a.st_ctime == b.st_ctime
        && a.st_ctime_nsec == b.st_ctime_nsec
}

fn safe_source_path(path: &str) -> bool {
    if path.is_empty() || path.len() > RELATIVE_LIMIT {
        return false;
    }
    let mut filename = "";
    for (depth, segment) in path.split('/').enumerate() {
        if depth == DEPTH_LIMIT
            || segment.is_empty()
            || segment.starts_with(['.', ' '])
            || segment.ends_with(['.', ' '])
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-. ".contains(&byte))
        {
            return false;
        }
        if segment.split(['.', '-', '_', ' ']).any(|word| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "secret"
                    | "secrets"
                    | "credentials"
                    | "credential"
                    | "passwd"
                    | "password"
                    | "key"
                    | "keys"
                    | "token"
                    | "tokens"
                    | "auth"
                    | "env"
            )
        }) {
            return false;
        }
        filename = segment;
    }
    let extension = filename.rsplit_once('.').map(|(_, extension)| extension);
    matches!(
        extension,
        Some(
            "rs" | "toml"
                | "md"
                | "txt"
                | "py"
                | "go"
                | "c"
                | "cpp"
                | "h"
                | "hpp"
                | "java"
                | "kt"
                | "swift"
                | "lua"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "css"
                | "html"
                | "json"
                | "yaml"
                | "yml"
                | "sh"
        )
    ) || matches!(filename, "Makefile" | "Dockerfile" | "LICENSE")
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use super::*;

    #[test]
    fn path_filter_and_manifest_are_exact_and_bounded() {
        assert!(safe_source_path("src/lib.rs"));
        assert!(safe_source_path("docs/Release notes.md"));
        assert!(safe_source_path("Dockerfile"));
        for denied in [
            "",
            "/src/lib.rs",
            "src//lib.rs",
            "src/../lib.rs",
            ".git/config.txt",
            "nested/.env.txt",
            "Config/credentials.json",
            "keys/test.txt",
            "src/lib.rs/",
            "src/lib.exe",
            "src/ lib.rs",
            "src/outlined\n.rs",
            "src/main.rs\0",
            "src/x\\lib.rs",
            "a/b/c/d/e/f/g/h/i.rs",
        ] {
            assert!(!safe_source_path(denied), "{denied:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            ApprovedWorkspace::open(dir.path(), &["lib.rs", "lib.rs"]),
            Err(ReadError::InvalidManifest)
        ));
        assert!(matches!(
            ApprovedWorkspace::open(dir.path(), &["main.rs"; FILE_LIMIT + 1]),
            Err(ReadError::InvalidManifest)
        ));
        assert!(matches!(
            ApprovedWorkspace::open(Path::new("/"), &["main.rs"]),
            Err(ReadError::InvalidRoot)
        ));
    }

    #[test]
    fn reads_only_approved_source_and_remains_pinned_after_rename() {
        let base = tempfile::tempdir().unwrap();
        let original = base.path().join("project");
        fs::create_dir_all(original.join("src")).unwrap();
        fs::write(
            original.join("src/lib.rs"),
            "pub fn answer() -> u32 { 42 }\n",
        )
        .unwrap();
        fs::write(
            original.join("unapproved.txt"),
            "not in the approved manifest\n",
        )
        .unwrap();
        let workspace = ApprovedWorkspace::open(&original, &["src/lib.rs"]).unwrap();
        assert_eq!(workspace.paths().collect::<Vec<_>>(), ["src/lib.rs"]);
        assert_eq!(
            workspace.read_text("unapproved.txt"),
            Err(ReadError::NotApproved)
        );
        let moved = base.path().join("moved");
        fs::rename(&original, &moved).unwrap();
        fs::create_dir_all(original.join("src")).unwrap();
        fs::write(
            original.join("src/lib.rs"),
            "do not read this replacement\n",
        )
        .unwrap();
        assert_eq!(
            workspace.read_text("src/lib.rs").as_deref(),
            Ok("pub fn answer() -> u32 { 42 }\n")
        );
    }

    #[test]
    fn rejects_links_nonregular_files_and_confined_path_escape() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("project");
        fs::create_dir_all(root.join("folder.rs")).unwrap();
        let outside = base.path().join("outside.txt");
        fs::write(&outside, "outside the manifest root\n").unwrap();
        symlink(&outside, root.join("link.txt")).unwrap();
        symlink(base.path(), root.join("jump")).unwrap();
        fs::hard_link(&outside, root.join("hard.txt")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            root.join("fifo.txt").as_path(),
            FileType::Fifo,
            Mode::RUSR | Mode::WUSR,
            0,
        )
        .unwrap();
        let workspace = ApprovedWorkspace::open(
            &root,
            &[
                "link.txt",
                "hard.txt",
                "jump/outside.txt",
                "folder.rs",
                "fifo.txt",
            ],
        )
        .unwrap();
        for denied in [
            "link.txt",
            "hard.txt",
            "jump/outside.txt",
            "folder.rs",
            "fifo.txt",
        ] {
            assert!(workspace.read_text(denied).is_err(), "{denied}");
        }
        let symlink_root = base.path().join("alias");
        symlink(&root, &symlink_root).unwrap();
        assert!(matches!(
            ApprovedWorkspace::open(&symlink_root, &["hard.txt"]),
            Err(ReadError::Unavailable)
        ));
    }

    #[test]
    fn rejects_oversize_invalid_utf8_binary_and_visual_controls() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.rs");
        fs::write(&input, "x".repeat(TEXT_LIMIT)).unwrap();
        let workspace = ApprovedWorkspace::open(dir.path(), &["source.rs"]).unwrap();
        assert_eq!(workspace.read_text("source.rs").unwrap().len(), TEXT_LIMIT);
        fs::write(&input, "x".repeat(TEXT_LIMIT + 1)).unwrap();
        assert_eq!(workspace.read_text("source.rs"), Err(ReadError::TooLarge));
        for bad in [&b"\xff"[..], &b"x\0y"[..], "a\u{202e}b".as_bytes()] {
            fs::write(&input, bad).unwrap();
            assert_eq!(workspace.read_text("source.rs"), Err(ReadError::NonText));
        }
        fs::write(&input, "\t✓\r\n").unwrap();
        assert_eq!(workspace.read_text("source.rs").as_deref(), Ok("\t✓\r\n"));
    }
}
