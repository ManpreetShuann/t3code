//! Descriptor-confined storage for the opt-in scratch settings lane.
use std::{io, path::Path};

#[cfg(target_os = "linux")]
use std::{
    fs::File,
    io::{Read as _, Write as _},
};

#[cfg(target_os = "linux")]
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, FileType, Mode, OFlags, ResolveFlags, Stat},
    io::Errno,
};

#[cfg(target_os = "linux")]
const CONFIG: &str = "native-keybindings-scratch.json";
#[cfg(target_os = "linux")]
const LIMIT: usize = 512 * 1024;

pub(crate) struct ScratchStore {
    pub(super) lock: tokio::sync::Mutex<()>,
    #[cfg(target_os = "linux")]
    directory: OwnedFd,
}

#[cfg(target_os = "linux")]
const CHILD_RESOLUTION: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS)
    .union(ResolveFlags::NO_XDEV);

#[cfg(not(target_os = "linux"))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Scratch keybindings require Linux descriptor-confined storage.",
    )
}

#[cfg(target_os = "linux")]
fn unavailable() -> io::Error {
    io::Error::other("Scratch keybinding storage is unavailable.")
}

impl ScratchStore {
    /// Pin an explicit, owner-controlled directory once at scratch admission.
    /// Subsequent I/O is relative to this descriptor, not the directory name.
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            if !root.is_absolute() || root.parent().is_none() {
                return Err(unavailable());
            }
            let directory = fs::openat2(
                fs::CWD,
                root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
                ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
            )?;
            let directory_stat = fs::fstat(&directory)?;
            if FileType::from_raw_mode(directory_stat.st_mode) != FileType::Directory
                || directory_stat.st_uid != rustix::process::geteuid().as_raw()
                || directory_stat.st_mode & 0o022 != 0
            {
                return Err(unavailable());
            }
            // No fallback on a kernel which cannot enforce confinement.
            fs::openat2(
                &directory,
                ".",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                CHILD_RESOLUTION,
            )?;
            Ok(Self {
                lock: tokio::sync::Mutex::new(()),
                directory,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            Err(unsupported())
        }
    }

    pub(super) fn read(&self) -> io::Result<Option<String>> {
        #[cfg(target_os = "linux")]
        {
            let descriptor = match fs::openat2(
                &self.directory,
                CONFIG,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
                CHILD_RESOLUTION,
            ) {
                Ok(descriptor) => descriptor,
                Err(Errno::NOENT) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let before = checked(&descriptor)?;
            let mut file = File::from(descriptor);
            let mut raw = String::new();
            let count = (&mut file)
                .take(LIMIT as u64 + 1)
                .read_to_string(&mut raw)?;
            let after = checked(&file)?;
            if count > LIMIT
                || !unchanged(&before, &after)
                || Some(count) != usize::try_from(after.st_size).ok()
            {
                return Err(unavailable());
            }
            Ok(Some(raw))
        }
        #[cfg(not(target_os = "linux"))]
        Err(unsupported())
    }

    pub(super) fn write(&self, raw: &[u8]) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            if raw.len() > LIMIT {
                return Err(unavailable());
            }
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(|_| unavailable())?;
            let temporary = format!(".native-keybindings-scratch-{}", hex::encode(random));
            let descriptor = fs::openat2(
                &self.directory,
                temporary.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
                CHILD_RESOLUTION,
            )?;
            let outcome = (|| -> io::Result<()> {
                let mut file = File::from(descriptor);
                file.write_all(raw)?;
                file.sync_all()?;
                let info = checked(&file)?;
                if Some(raw.len()) != usize::try_from(info.st_size).ok() {
                    return Err(unavailable());
                }
                fs::renameat(&self.directory, temporary.as_str(), &self.directory, CONFIG)?;
                fs::fsync(&self.directory)?;
                Ok(())
            })();
            if outcome.is_err() {
                // Only the fresh, exclusive temporary name is cleaned up.
                let _ = fs::unlinkat(&self.directory, temporary.as_str(), AtFlags::empty());
            }
            outcome
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = raw;
            Err(unsupported())
        }
    }
}

#[cfg(target_os = "linux")]
fn checked(descriptor: impl rustix::fd::AsFd) -> io::Result<Stat> {
    let info = fs::fstat(descriptor)?;
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
        || info.st_nlink != 1
        || info.st_uid != rustix::process::geteuid().as_raw()
        || info.st_mode & 0o022 != 0
        || usize::try_from(info.st_size).map_or(true, |len| len > LIMIT)
    {
        return Err(unavailable());
    }
    Ok(info)
}

#[cfg(target_os = "linux")]
fn unchanged(before: &Stat, after: &Stat) -> bool {
    before.st_dev == after.st_dev
        && before.st_ino == after.st_ino
        && before.st_size == after.st_size
        && before.st_mtime == after.st_mtime
        && before.st_mtime_nsec == after.st_mtime_nsec
        && before.st_ctime == after.st_ctime
        && before.st_ctime_nsec == after.st_ctime_nsec
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn scratch_keybindings_keep_held_directory_when_its_name_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("scratch-state");
        let retained = root.path().join("held-state");
        let replacement = root.path().join("alternate-state");
        fs::create_dir(&state).unwrap();
        fs::create_dir(&replacement).unwrap();
        fs::write(state.join("keybindings.json"), "held ordinary file").unwrap();
        fs::write(replacement.join(CONFIG), "outside scratch file").unwrap();
        fs::write(
            replacement.join("keybindings.json"),
            "outside ordinary file",
        )
        .unwrap();
        let store = ScratchStore::open(&state).unwrap();

        store.write(b"held scratch original").unwrap();
        fs::rename(&state, &retained).unwrap();
        std::os::unix::fs::symlink(&replacement, &state).unwrap();
        assert!(ScratchStore::open(&state).is_err());
        assert_eq!(
            store.read().unwrap().as_deref(),
            Some("held scratch original")
        );
        store.write(b"held scratch changed").unwrap();
        assert_eq!(
            fs::read_to_string(retained.join(CONFIG)).unwrap(),
            "held scratch changed"
        );
        assert_eq!(
            fs::read_to_string(retained.join("keybindings.json")).unwrap(),
            "held ordinary file"
        );
        assert_eq!(
            fs::read_to_string(replacement.join(CONFIG)).unwrap(),
            "outside scratch file"
        );
        assert_eq!(
            fs::read_to_string(replacement.join("keybindings.json")).unwrap(),
            "outside ordinary file"
        );
    }
}
