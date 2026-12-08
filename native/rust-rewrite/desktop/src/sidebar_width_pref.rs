//! Local layout only, in an explicitly opted-in private directory.
//! The caller controls the canonical directory and its parents; this is not a
//! defense against another process with authority to replace those paths.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) const DEFAULT_WIDTH: f32 = 256.;
const MIN_SAVED: f32 = 120.;
const MAX_SAVED: f32 = 8192.;
const FILE: &str = "sidebar-width";
const MAX_BYTES: u64 = 32;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub(super) struct Preference(PathBuf);

impl Preference {
    pub(super) fn from_env() -> Option<Self> {
        Self::open(&PathBuf::from(std::env::var_os(
            "T3_NATIVE_SIDEBAR_PREFERENCES_DIR",
        )?))
    }

    fn open(dir: &Path) -> Option<Self> {
        if !dir.is_absolute() || !private_directory(dir) {
            return None;
        }
        Some(Self(dir.to_owned()))
    }

    pub(super) fn load(&self) -> f32 {
        self.read().unwrap_or(DEFAULT_WIDTH)
    }

    fn read(&self) -> Option<f32> {
        if !private_directory(&self.0) {
            return None;
        }
        let path = self.0.join(FILE);
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        let width = std::str::from_utf8(&bytes).ok()?.trim().parse().ok()?;
        valid(width).then_some(width)
    }

    pub(super) fn save(&self, width: f32) -> io::Result<()> {
        if !valid(width) || !private_directory(&self.0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = self.0.join(FILE);
        if width == DEFAULT_WIDTH {
            return match fs::remove_file(path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            };
        }

        let temporary = self.0.join(format!(
            ".sidebar-width.{}.{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
        ));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let written = writeln!(file, "{width}").and_then(|()| file.sync_all());
        drop(file);
        let result = written.and_then(|()| fs::rename(&temporary, path));
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }
}

fn valid(width: f32) -> bool {
    (MIN_SAVED..=MAX_SAVED).contains(&width)
}

fn private_directory(dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || fs::canonicalize(dir).ok().as_deref() != Some(dir) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn effective_limits(viewport: f32, rail: f32) -> (f32, f32) {
    let min = (viewport * 0.28).clamp(MIN_SAVED, 208.);
    let max = (viewport.floor() - rail - 640.).clamp(min, MAX_SAVED);
    (min, max)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "t3-sidebar-test-{}-{}",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
            ));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&path).expect("new isolated directory");
            Self(path.canonicalize().expect("canonical scratch directory"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn explicit_width_survives_relaunch_and_transient_viewport_limits_until_reset() {
        let dir = Scratch::new();
        let pref = Preference::open(&dir.0).unwrap();
        assert_eq!(pref.load(), DEFAULT_WIDTH);
        assert!(!dir.0.join(FILE).exists());
        pref.save(432.5).unwrap();
        let reopened = Preference::open(&dir.0).unwrap();
        let preferred = reopened.load();
        let (min, max) = effective_limits(870., 7.);
        assert_eq!(preferred.clamp(min, max), 223.);
        let (min, max) = effective_limits(1440., 7.);
        assert_eq!(preferred.clamp(min, max), 432.5);
        assert_eq!(reopened.load(), 432.5);
        reopened.save(DEFAULT_WIDTH).unwrap();
        assert!(!dir.0.join(FILE).exists());
        assert_eq!(Preference::open(&dir.0).unwrap().load(), DEFAULT_WIDTH);
    }

    #[test]
    fn malformed_values_fail_to_default_without_writing_or_accepting_unbounded_inputs() {
        let dir = Scratch::new();
        let pref = Preference::open(&dir.0).unwrap();
        for malformed in [
            &b"NaN"[..],
            b"inf",
            b"50000",
            b"2",
            b"12px",
            b"123\n345",
            &[b'7'; 50],
        ] {
            fs::write(dir.0.join(FILE), malformed).unwrap();
            assert_eq!(pref.load(), DEFAULT_WIDTH);
            assert!(pref.save(f32::NAN).is_err());
            assert_eq!(fs::read(dir.0.join(FILE)).unwrap(), malformed);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_shared_directories_and_does_not_follow_value_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = Scratch::new();
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Preference::open(&dir.0).is_none());
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o700)).unwrap();
        let pref = Preference::open(&dir.0).unwrap();
        let alias = dir.0.join("alias");
        symlink(&dir.0, &alias).unwrap();
        assert!(Preference::open(&alias).is_none());
        let unrelated = dir.0.join("unrelated");
        fs::write(&unrelated, "430").unwrap();
        symlink(&unrelated, dir.0.join(FILE)).unwrap();
        assert_eq!(pref.load(), DEFAULT_WIDTH);
        pref.save(345.).unwrap();
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "430");
        assert_eq!(pref.load(), 345.);
    }
}
