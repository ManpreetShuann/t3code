//! Small opt-in storage boundary for a literal saved preview, never a
//! resumable thread, credential, launch capability, or proof of its author.
//! Only a trusted caller should export a generated, completed transcript;
//! the reader independently treats all stored bytes as untrusted text.

use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat, fstat, fsync, mkdirat, open,
        openat, renameat_with, statat, unlinkat,
    },
    process::geteuid,
};
use t3_native_protocol::{RETAINED_PREVIEW_MAX_JSON_BYTES, RetainedPreviewTranscript};

const FILE_NAME: &str = "transcript.json";
const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 64;
const INVALID_DIRECTORY: &str =
    "Use an absolute, normalized preview directory inside a private parent without symlinks.";
const INVALID_TRANSCRIPT: &str = "The saved preview transcript is missing or invalid.";
const WRITE_FAILED: &str = "Could not save the preview transcript.";
const DURABILITY_UNCONFIRMED: &str =
    "The preview directory was published, but its durability could not be confirmed.";

const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Publish one fresh owner-private directory. There is no replace or update
/// path. An existing file, link, or directory at the destination is refused.
pub fn write_new(
    directory: &Path,
    transcript: &RetainedPreviewTranscript,
) -> Result<(), &'static str> {
    transcript.validate().map_err(|_| INVALID_TRANSCRIPT)?;
    let bytes = serde_json::to_vec(transcript).map_err(|_| INVALID_TRANSCRIPT)?;
    if bytes.is_empty() || bytes.len() > RETAINED_PREVIEW_MAX_JSON_BYTES {
        return Err(INVALID_TRANSCRIPT);
    }
    let (parent, leaf) = private_parent(directory)?;
    // Check before allocating any staging directory; the final promotion
    // independently enforces no replacement even if the name appears later.
    if !statat(&parent, leaf, AtFlags::SYMLINK_NOFOLLOW)
        .is_err_and(|error| error == rustix::io::Errno::NOENT)
    {
        return Err(WRITE_FAILED);
    }
    let stage_name = format!(".t3-preview-save-{}", uuid::Uuid::new_v4());
    mkdirat(
        &parent,
        stage_name.as_str(),
        Mode::from_bits_truncate(0o700),
    )
    .map_err(|_| WRITE_FAILED)?;
    let stage = openat(&parent, stage_name.as_str(), DIRECTORY_FLAGS, Mode::empty())
        .map_err(|_| WRITE_FAILED)?;
    if !strict_private_directory(&fstat(&stage).map_err(|_| WRITE_FAILED)?) {
        return Err(WRITE_FAILED);
    }
    let result = (|| {
        let mut file = File::from(
            openat(
                &stage,
                FILE_NAME,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o600),
            )
            .map_err(|_| WRITE_FAILED)?,
        );
        if !private_file(&fstat(&file).map_err(|_| WRITE_FAILED)?) {
            return Err(WRITE_FAILED);
        }
        file.write_all(&bytes).map_err(|_| WRITE_FAILED)?;
        file.sync_all().map_err(|_| WRITE_FAILED)?;
        drop(file);
        fsync(&stage).map_err(|_| WRITE_FAILED)?;
        if !same_entry(&parent, stage_name.as_str(), &stage) {
            return Err(WRITE_FAILED);
        }
        renameat_with(
            &parent,
            stage_name.as_str(),
            &parent,
            leaf,
            RenameFlags::NOREPLACE,
        )
        .map_err(|_| WRITE_FAILED)
    })();
    if let Err(error) = result {
        // Cleanup stays confined to the creator-owned staging directory.
        // Never delete the requested destination or an unrelated replacement.
        if same_entry(&parent, stage_name.as_str(), &stage) {
            let _ = unlinkat(&stage, FILE_NAME, AtFlags::empty());
            let _ = unlinkat(&parent, stage_name.as_str(), AtFlags::REMOVEDIR);
        }
        return Err(error);
    }
    fsync(&parent).map_err(|_| DURABILITY_UNCONFIRMED)
}

/// Read only an exact, bounded two-text transcript from the fixed artifact.
/// This is an inert export, not an authoritative original-event projection.
pub fn read(directory: &Path) -> Result<RetainedPreviewTranscript, &'static str> {
    let (parent, leaf) = private_parent(directory)?;
    let scope =
        openat(&parent, leaf, DIRECTORY_FLAGS, Mode::empty()).map_err(|_| INVALID_TRANSCRIPT)?;
    if !strict_private_directory(&fstat(&scope).map_err(|_| INVALID_TRANSCRIPT)?) {
        return Err(INVALID_TRANSCRIPT);
    }
    require_shape(&scope)?;
    let before =
        statat(&scope, FILE_NAME, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| INVALID_TRANSCRIPT)?;
    if !private_file(&before) {
        return Err(INVALID_TRANSCRIPT);
    }
    let file = File::from(
        openat(
            &scope,
            FILE_NAME,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| INVALID_TRANSCRIPT)?,
    );
    let opened = fstat(&file).map_err(|_| INVALID_TRANSCRIPT)?;
    let len = usize::try_from(opened.st_size).map_err(|_| INVALID_TRANSCRIPT)?;
    if !private_file(&opened)
        || !same_inode(&before, &opened)
        || !(1..=RETAINED_PREVIEW_MAX_JSON_BYTES).contains(&len)
    {
        return Err(INVALID_TRANSCRIPT);
    }
    let mut bytes = Vec::with_capacity(len);
    (&file)
        .take((RETAINED_PREVIEW_MAX_JSON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID_TRANSCRIPT)?;
    let after = fstat(&file).map_err(|_| INVALID_TRANSCRIPT)?;
    if bytes.len() != len
        || !private_file(&after)
        || after.st_size != opened.st_size
        || !same_entry(&scope, FILE_NAME, &file)
        || !same_entry(&parent, leaf, &scope)
    {
        return Err(INVALID_TRANSCRIPT);
    }
    require_shape(&scope)?;
    // serde_json accepts trailing whitespace. Our fixed canonical encoder
    // writes none, so reject any appended bytes, including a blank line.
    if bytes.last() != Some(&b'}') {
        return Err(INVALID_TRANSCRIPT);
    }
    let transcript: RetainedPreviewTranscript =
        serde_json::from_slice(&bytes).map_err(|_| INVALID_TRANSCRIPT)?;
    transcript.validate().map_err(|_| INVALID_TRANSCRIPT)?;
    Ok(transcript)
}

fn private_parent(directory: &Path) -> Result<(OwnedFd, &OsStr), &'static str> {
    let length = directory.as_os_str().as_bytes().len();
    if !directory.is_absolute() || length > MAX_PATH_BYTES {
        return Err(INVALID_DIRECTORY);
    }
    let leaf = directory.file_name().ok_or(INVALID_DIRECTORY)?;
    let parent = directory.parent().ok_or(INVALID_DIRECTORY)?;
    let mut fd = open("/", DIRECTORY_FLAGS, Mode::empty()).map_err(|_| INVALID_DIRECTORY)?;
    let mut normalized = PathBuf::from("/");
    let mut parts = parent.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(INVALID_DIRECTORY);
    }
    for (index, component) in parts.enumerate() {
        let Component::Normal(name) = component else {
            return Err(INVALID_DIRECTORY);
        };
        if index >= MAX_PATH_COMPONENTS {
            return Err(INVALID_DIRECTORY);
        }
        fd = openat(&fd, name, DIRECTORY_FLAGS, Mode::empty()).map_err(|_| INVALID_DIRECTORY)?;
        normalized.push(name);
    }
    normalized.push(leaf);
    // The component walk never follows any symlink. This byte comparison
    // also rejects skipped "." components, doubled separators, and trailing /.
    let parent_stat = fstat(&fd).map_err(|_| INVALID_DIRECTORY)?;
    if normalized.as_os_str() != directory.as_os_str()
        || parent_stat.st_uid != geteuid().as_raw()
        || parent_stat.st_mode & 0o022 != 0
    {
        return Err(INVALID_DIRECTORY);
    }
    Ok((fd, leaf))
}

fn strict_private_directory(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && stat.st_uid == geteuid().as_raw()
        && stat.st_mode & 0o7777 == 0o700
}

fn private_file(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_uid == geteuid().as_raw()
        && stat.st_nlink == 1
        && stat.st_mode & 0o7777 == 0o600
}

fn same_inode(left: &Stat, right: &Stat) -> bool {
    left.st_dev == right.st_dev && left.st_ino == right.st_ino
}

fn same_entry(
    parent: &OwnedFd,
    name: impl rustix::path::Arg,
    open_fd: impl rustix::fd::AsFd,
) -> bool {
    match (
        fstat(open_fd),
        statat(parent, name, AtFlags::SYMLINK_NOFOLLOW),
    ) {
        (Ok(opened), Ok(named)) => same_inode(&opened, &named),
        _ => false,
    }
}

fn require_shape(scope: &OwnedFd) -> Result<(), &'static str> {
    let mut entries = Dir::read_from(scope).map_err(|_| INVALID_TRANSCRIPT)?;
    let mut found = false;
    while let Some(entry) = entries.read() {
        match entry
            .map_err(|_| INVALID_TRANSCRIPT)?
            .file_name()
            .to_bytes()
        {
            b"." | b".." => {}
            name if name == FILE_NAME.as_bytes() && !found => found = true,
            _ => return Err(INVALID_TRANSCRIPT),
        }
    }
    found.then_some(()).ok_or(INVALID_TRANSCRIPT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    const STAMP: &str = "2026-12-08T04:01:04.000Z";
    const PROMPT: &str = "Exactly one preview message.";

    fn transcript() -> RetainedPreviewTranscript {
        RetainedPreviewTranscript::new(
            "Preview thread".into(),
            PROMPT.into(),
            "A generated reply.".into(),
            STAMP.into(),
        )
        .unwrap()
    }

    fn temp_output() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().canonicalize().unwrap().join("saved-preview");
        (temp, output)
    }

    #[test]
    fn retained_preview_file_round_trip_and_no_replacement() {
        let (_temp, output) = temp_output();
        write_new(&output, &transcript()).unwrap();
        assert_eq!(read(&output).unwrap().prompt(), PROMPT);
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(output.join(FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let bytes = fs::read(output.join(FILE_NAME)).unwrap();
        assert!(write_new(&output, &transcript()).is_err());
        assert_eq!(bytes, fs::read(output.join(FILE_NAME)).unwrap());
    }

    #[test]
    fn retained_preview_file_refuses_symlinks_extras_and_loose_modes() {
        let (temp, output) = temp_output();
        write_new(&output, &transcript()).unwrap();
        let alias = temp.path().join("alias");
        symlink(&output, &alias).unwrap();
        assert!(read(&alias).is_err());
        assert!(write_new(&alias.join("not-written"), &transcript()).is_err());
        let file = output.join(FILE_NAME);
        let outside = temp.path().join("other");
        fs::rename(&file, &outside).unwrap();
        symlink(&outside, &file).unwrap();
        assert!(read(&output).is_err());
        fs::remove_file(&file).unwrap();
        fs::rename(outside, &file).unwrap();

        let extra = output.join("not-expected");
        fs::write(&extra, b"").unwrap();
        assert!(read(&output).is_err());
        fs::remove_file(extra).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(read(&output).is_err());
    }

    #[test]
    fn retained_preview_file_refuses_trailing_bytes_and_hard_links() {
        let (temp, output) = temp_output();
        write_new(&output, &transcript()).unwrap();
        let file = output.join(FILE_NAME);
        let alias = temp.path().join("hard-link");
        fs::hard_link(&file, &alias).unwrap();
        assert!(read(&output).is_err());
        fs::remove_file(alias).unwrap();
        let mut bytes = fs::read(&file).unwrap();
        bytes.push(b'\n');
        fs::write(&file, &bytes).unwrap();
        assert!(read(&output).is_err());
        fs::write(&file, vec![b'x'; RETAINED_PREVIEW_MAX_JSON_BYTES + 1]).unwrap();
        assert!(read(&output).is_err());
    }
}
