//! The client-owned config directory: which server the desktop talks to and
//! the bearer session it was paired with. Nothing here is read from, or
//! written into, a server's own state directory.
//!
//! One file, `sessions.json`, maps a server origin to its stored session, so
//! switching between a local and a remote server keeps both pairings. The
//! file holds a credential, so it is created with mode 0600 and replaced
//! atomically.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const FILE: &str = "sessions.json";
const DIRECTORY_ENV: &str = "T3_NATIVE_DESKTOP_CONFIG_DIR";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoredSession {
    pub(crate) bearer: String,
    pub(crate) label: String,
    /// Seconds the server said the bearer lives for, as of `paired_at_ms`.
    #[serde(default)]
    pub(crate) expires_in_seconds: Option<u64>,
    #[serde(default)]
    pub(crate) paired_at_ms: u64,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct Document {
    #[serde(default)]
    servers: BTreeMap<String, StoredSession>,
}

#[derive(Clone, Debug)]
pub(crate) struct ConfigStore {
    directory: PathBuf,
}

impl ConfigStore {
    pub(crate) fn at(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// `$T3_NATIVE_DESKTOP_CONFIG_DIR`, else the platform's per-user config
    /// directory. `None` only when the machine names no home at all.
    pub(crate) fn default_location() -> Option<Self> {
        if let Some(explicit) = std::env::var_os(DIRECTORY_ENV).filter(|value| !value.is_empty()) {
            return Some(Self::at(explicit));
        }
        let home = std::env::var_os("HOME").filter(|value| !value.is_empty());
        let base = if cfg!(target_os = "macos") {
            PathBuf::from(home?).join("Library/Application Support")
        } else if cfg!(windows) {
            PathBuf::from(std::env::var_os("APPDATA").filter(|value| !value.is_empty())?)
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.map(|home| PathBuf::from(home).join(".config")))?
        };
        Some(Self::at(base.join("t3-native-desktop")))
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn path(&self) -> PathBuf {
        self.directory.join(FILE)
    }

    fn read(&self) -> Document {
        // A missing or damaged file means no stored pairing; pairing again repairs it.
        fs::read(self.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write(&self, document: &Document) -> io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        let bytes = serde_json::to_vec_pretty(document).map_err(io::Error::other)?;
        let scratch = self
            .directory
            .join(format!("{FILE}.{}.tmp", std::process::id()));
        write_private(&scratch, &bytes)?;
        fs::rename(&scratch, self.path())
    }

    // Keep navigation separate so a UI selection never rewrites credentials.
    fn navigation(&self) -> BTreeMap<String, String> {
        fs::read(self.directory.join("navigation.json")).ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub(crate) fn last_thread(&self, origin: &str) -> Option<String> {
        self.navigation().remove(origin)
    }

    pub(crate) fn remember_thread(&self, origin: &str, id: Option<&str>) {
        let mut saved = self.navigation();
        if let Some(id) = id {
            saved.insert(origin.to_owned(), id.to_owned());
        } else {
            saved.remove(origin);
        }
        let result = (|| -> io::Result<()> {
            fs::create_dir_all(&self.directory)?;
            let tmp = self.directory.join(format!("navigation.{}.tmp", std::process::id()));
            write_private(&tmp, &serde_json::to_vec(&saved).map_err(io::Error::other)?)?;
            fs::rename(tmp, self.directory.join("navigation.json"))
        })();
        if let Err(error) = result { eprintln!("Could not save thread selection: {error}"); }
    }

    pub(crate) fn load(&self, origin: &str) -> Option<StoredSession> {
        self.read().servers.remove(origin)
    }

    pub(crate) fn save(&self, origin: &str, session: StoredSession) -> io::Result<()> {
        let mut document = self.read();
        document.servers.insert(origin.to_owned(), session);
        self.write(&document)
    }

    /// Forget a pairing, such as one the server revoked. Missing is not an error.
    pub(crate) fn clear(&self, origin: &str) -> io::Result<()> {
        let mut document = self.read();
        if document.servers.remove(origin).is_some() {
            self.write(&document)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "t3-config-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn session(bearer: &str) -> StoredSession {
        StoredSession {
            bearer: bearer.into(),
            label: "Desktop".into(),
            expires_in_seconds: Some(2_592_000),
            paired_at_ms: 1,
        }
    }

    #[test]
    fn a_pairing_survives_a_restart_per_origin_and_can_be_forgotten() {
        let dir = scratch("roundtrip");
        let store = ConfigStore::at(dir.join("nested"));
        assert_eq!(store.load("http://127.0.0.1:1"), None);
        store.save("http://127.0.0.1:1", session("one")).unwrap();
        store.save("http://host:2", session("two")).unwrap();
        let reopened = ConfigStore::at(dir.join("nested"));
        assert_eq!(reopened.load("http://127.0.0.1:1"), Some(session("one")));
        assert_eq!(reopened.load("http://host:2"), Some(session("two")));
        reopened.clear("http://127.0.0.1:1").unwrap();
        assert_eq!(reopened.load("http://127.0.0.1:1"), None);
        assert_eq!(reopened.load("http://host:2"), Some(session("two")));
        reopened.clear("http://never-paired:3").unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_file_holding_a_credential_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let store = ConfigStore::at(&dir);
        store.save("http://127.0.0.1:1", session("secret")).unwrap();
        let mode = fs::metadata(dir.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(fs::read_dir(&dir).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_damaged_file_reads_as_no_pairing_and_is_replaced_on_the_next_save() {
        let dir = scratch("damaged");
        fs::write(dir.join(FILE), b"{ not json").unwrap();
        let store = ConfigStore::at(&dir);
        assert_eq!(store.load("http://127.0.0.1:1"), None);
        store.save("http://127.0.0.1:1", session("fresh")).unwrap();
        assert_eq!(store.load("http://127.0.0.1:1"), Some(session("fresh")));
        fs::remove_dir_all(dir).unwrap();
    }
}
