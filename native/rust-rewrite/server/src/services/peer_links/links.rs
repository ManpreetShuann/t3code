//! The stored links and the typed errors the family answers with.
//!
//! The original keeps a row per link in `peer_environment_links` and the
//! peer's session token in the server secret store (`peer/PeerLinks.ts`).
//! This port keeps the same fields in `state_dir/peer_links/links.json` and
//! each token in `state_dir/peer_links/tokens/<secret name>.bin`, so a token
//! still goes under a name of its own before a record points at it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value, json};

use super::decode::ACCESS_LEVELS;

pub const LINKS_FILE: &str = "links.json";
pub const DIRECTORY: &str = "peer_links";

pub const LINKED_ENVIRONMENTS_OFF: &str =
    "Linked environments is off on this machine. Turn it on in Settings → Labs.";

/// What a link's session is called in the peer's Connections, before this
/// environment's label.
pub const LINK_CLIENT_NAME_PREFIX: &str = "T3 Code · ";

/// One link, as the file keeps it.
#[derive(Debug, Clone)]
pub struct StoredLink {
    pub environment_id: String,
    pub secret_name: String,
    pub label: String,
    pub urls: Vec<String>,
    pub access: String,
    pub linked_at: String,
    pub expires_at: String,
    pub last_reached_at: Option<String>,
    pub last_error: Option<String>,
    /// A token from before link fencing would not hold a linked agent to its
    /// limits, so the link counts as expired until a new pairing code.
    pub fenced: bool,
}

impl StoredLink {
    /// `toLink`: the wire `PeerLink`, whose `expiresAt` falls back to
    /// `linkedAt` for an unfenced link.
    pub fn to_wire(&self) -> Value {
        json!({
            "environmentId": self.environment_id,
            "label": self.label,
            "urls": self.urls,
            "access": self.access,
            "linkedAt": self.linked_at,
            "expiresAt": self.expires_at(),
            "lastReachedAt": self.last_reached_at,
            "lastError": self.last_error,
        })
    }

    pub fn expires_at(&self) -> String {
        if self.fenced {
            self.expires_at.clone()
        } else {
            self.linked_at.clone()
        }
    }

    /// Whether the link may still be used at `now`, both ISO timestamps.
    pub fn is_live(&self, now: &str) -> bool {
        super::clock::is_after(&self.expires_at(), now)
    }

    fn to_record(&self) -> Value {
        json!({
            "environmentId": self.environment_id,
            "secretName": self.secret_name,
            "label": self.label,
            "urls": self.urls,
            "access": self.access,
            "linkedAt": self.linked_at,
            "expiresAt": self.expires_at,
            "lastReachedAt": self.last_reached_at,
            "lastError": self.last_error,
            "fenced": self.fenced,
        })
    }

    fn from_record(record: &Map<String, Value>) -> Option<Self> {
        let text = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
        let access = text("access").filter(|access| ACCESS_LEVELS.contains(&access.as_str()))?;
        Some(Self {
            environment_id: text("environmentId")?,
            secret_name: text("secretName")?,
            label: text("label").unwrap_or_default(),
            urls: record
                .get("urls")
                .and_then(Value::as_array)
                .map(|urls| {
                    urls.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            access,
            linked_at: text("linkedAt")?,
            expires_at: text("expiresAt")?,
            last_reached_at: text("lastReachedAt"),
            last_error: text("lastError"),
            fenced: record
                .get("fenced")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// The original's fixed storage failure, which keeps its cause out of the
/// reply and in the log.
#[derive(Debug)]
pub struct StorageError(pub String);

pub fn storage_failure(error: &StorageError) -> Value {
    eprintln!("Peer link storage failed: {}", error.0);
    peer_link_error(
        "storage",
        "Linked environments could not be read or saved here. The server log has details.",
        None,
    )
}

/// `PeerLinkError`: why linking or calling a peer failed.
pub fn peer_link_error(reason: &str, message: &str, answered_as: Option<&str>) -> Value {
    let mut error = json!({
        "_tag": "PeerLinkError",
        "reason": reason,
        "message": message,
    });
    if let (Some(map), Some(answered_as)) = (error.as_object_mut(), answered_as) {
        map.insert("answeredAs".into(), json!(answered_as));
    }
    error
}

/// `PeerLinkThreadReadError`: why a linked environment's thread could not be
/// read. `label` is null until the link is known.
pub fn thread_read_error(reason: &str, label: Option<&str>, message: &str) -> Value {
    json!({
        "_tag": "PeerLinkThreadReadError",
        "reason": reason,
        "label": label,
        "message": message,
    })
}

/// `PeerLinkRequestError`, whose `message` is a getter on the class and so
/// never travels on the wire.
pub fn request_error(reason: &str) -> Value {
    json!({"_tag": "PeerLinkRequestError", "reason": reason})
}

pub fn directory(state_dir: &Path) -> PathBuf {
    state_dir.join(DIRECTORY)
}

fn links_path(state_dir: &Path) -> PathBuf {
    directory(state_dir).join(LINKS_FILE)
}

fn token_path(state_dir: &Path, secret_name: &str) -> PathBuf {
    directory(state_dir).join("tokens").join(secret_name)
}

/// One lock per links file, so two connections never interleave a read and a
/// write of the same file.
fn write_lock(state_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(locks.entry(links_path(state_dir)).or_default())
}

fn io_failure(operation: &str, error: &std::io::Error) -> StorageError {
    StorageError(format!("{operation}: {error}"))
}

/// Every link, ordered by label then environment id, as the original's
/// `SELECT ... ORDER BY label, environment_id` is.
pub fn load(state_dir: &Path) -> Result<Vec<StoredLink>, StorageError> {
    let raw = match std::fs::read_to_string(links_path(state_dir)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_failure("read", &error)),
    };
    let value: Value =
        serde_json::from_str(&raw).map_err(|error| StorageError(format!("parse: {error}")))?;
    let mut links: Vec<StoredLink> = value
        .get("links")
        .and_then(Value::as_array)
        .map(|records| {
            records
                .iter()
                .filter_map(Value::as_object)
                .filter_map(StoredLink::from_record)
                .collect()
        })
        .unwrap_or_default();
    links.sort_by(|left, right| {
        (&left.label, &left.environment_id).cmp(&(&right.label, &right.environment_id))
    });
    Ok(links)
}

pub fn find(state_dir: &Path, environment_id: &str) -> Result<Option<StoredLink>, StorageError> {
    Ok(load(state_dir)?
        .into_iter()
        .find(|link| link.environment_id == environment_id))
}

fn write(state_dir: &Path, links: &[StoredLink]) -> Result<(), StorageError> {
    let directory = directory(state_dir);
    std::fs::create_dir_all(&directory).map_err(|error| io_failure("create", &error))?;
    let body = serde_json::to_vec_pretty(&json!({
        "links": links.iter().map(StoredLink::to_record).collect::<Vec<_>>(),
    }))
    .map_err(|error| StorageError(format!("encode: {error}")))?;
    let temp = directory.join(format!(".links.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&temp, &body).map_err(|error| io_failure("write", &error))?;
    std::fs::rename(&temp, links_path(state_dir)).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        io_failure("publish", &error)
    })
}

/// Replaces the link to this environment, or adds it. Returns the record it
/// replaced, whose token the caller then removes.
pub fn upsert(state_dir: &Path, link: &StoredLink) -> Result<Option<StoredLink>, StorageError> {
    let lock = write_lock(state_dir);
    let _held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut links = load(state_dir)?;
    let previous = links
        .iter()
        .position(|stored| stored.environment_id == link.environment_id)
        .map(|index| links.remove(index));
    links.push(link.clone());
    write(state_dir, &links)?;
    Ok(previous)
}

/// Forgets the link, as the original's `DELETE ... RETURNING` does.
pub fn remove(state_dir: &Path, environment_id: &str) -> Result<Option<StoredLink>, StorageError> {
    let lock = write_lock(state_dir);
    let _held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut links = load(state_dir)?;
    let Some(index) = links
        .iter()
        .position(|stored| stored.environment_id == environment_id)
    else {
        return Ok(None);
    };
    let removed = links.remove(index);
    write(state_dir, &links)?;
    Ok(Some(removed))
}

/// Changes one link in place, ignoring a failure as the original's
/// `Effect.ignoreCause` does for a label, an outcome and an expiry.
fn update(state_dir: &Path, environment_id: &str, change: impl FnOnce(&mut StoredLink)) {
    let lock = write_lock(state_dir);
    let _held = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Ok(mut links) = load(state_dir) else {
        return;
    };
    let Some(link) = links
        .iter_mut()
        .find(|stored| stored.environment_id == environment_id)
    else {
        return;
    };
    change(link);
    let _ = write(state_dir, &links);
}

/// A peer's label follows its machine name, so the link takes the one its own
/// address answers with.
pub fn set_label(state_dir: &Path, environment_id: &str, label: &str) {
    update(state_dir, environment_id, |link| {
        link.label = label.to_owned();
    });
}

/// Records the outcome of a call, so listing shows whether the peer answered
/// last time.
pub fn record_outcome(state_dir: &Path, environment_id: &str, error: Option<&str>, now: &str) {
    update(state_dir, environment_id, |link| match error {
        None => {
            link.last_reached_at = Some(now.to_owned());
            link.last_error = None;
        }
        Some(message) => link.last_error = Some(message.to_owned()),
    });
}

/// Records a later end the peer gives the link's session: using a link renews
/// it there. An earlier one is ignored, as the original's `WHERE expires_at <`
/// is.
pub fn record_expiry(state_dir: &Path, environment_id: &str, expires_at: &str) {
    update(state_dir, environment_id, |link| {
        if super::clock::is_after(expires_at, &link.expires_at) {
            link.expires_at = expires_at.to_owned();
        }
    });
}

pub fn put_token(state_dir: &Path, secret_name: &str, token: &str) -> Result<(), StorageError> {
    let path = token_path(state_dir, secret_name);
    let parent = path.parent().expect("a token sits in a directory");
    std::fs::create_dir_all(parent).map_err(|error| io_failure("create", &error))?;
    std::fs::write(&path, token.as_bytes()).map_err(|error| io_failure("write", &error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn read_token(state_dir: &Path, secret_name: &str) -> Option<String> {
    std::fs::read_to_string(token_path(state_dir, secret_name)).ok()
}

pub fn remove_token(state_dir: &Path, secret_name: &str) {
    let _ = std::fs::remove_file(token_path(state_dir, secret_name));
}

/// This environment's own id, which the server writes beside its state.
pub fn self_environment_id(state_dir: &Path) -> Option<String> {
    std::fs::read_to_string(state_dir.join("environment-id"))
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

/// This environment's own label, as `main.rs` builds its descriptor.
pub const SELF_LABEL: &str = "T3 Rust preview";

#[cfg(test)]
mod tests {
    use super::*;

    fn link(environment_id: &str, label: &str) -> StoredLink {
        StoredLink {
            environment_id: environment_id.into(),
            secret_name: format!("peer-link-{environment_id}"),
            label: label.into(),
            urls: vec!["https://peer.ts.net".into()],
            access: "full-access".into(),
            linked_at: "2026-01-01T00:00:00.000Z".into(),
            expires_at: "2026-02-01T00:00:00.000Z".into(),
            last_reached_at: None,
            last_error: None,
            fenced: true,
        }
    }

    #[test]
    fn records_round_trip_in_label_order_and_replace_in_place() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = root.path();
        assert!(load(state).expect("an empty list").is_empty());
        upsert(state, &link("env:b", "Studio")).expect("the first link");
        upsert(state, &link("env:a", "Attic")).expect("the second link");
        let stored = load(state).expect("both links");
        assert_eq!(
            stored.iter().map(|l| l.label.as_str()).collect::<Vec<_>>(),
            vec!["Attic", "Studio"]
        );
        let mut renamed = link("env:a", "Attic Mini");
        renamed.secret_name = "peer-link-new".into();
        let previous = upsert(state, &renamed)
            .expect("the replacement")
            .expect("a previous row");
        assert_eq!(previous.secret_name, "peer-link-env:a");
        assert_eq!(load(state).expect("the links").len(), 2);
        let removed = remove(state, "env:a")
            .expect("the removal")
            .expect("the row");
        assert_eq!(removed.label, "Attic Mini");
        assert!(remove(state, "env:a").expect("no second removal").is_none());
    }

    #[test]
    fn an_unfenced_link_reads_as_expired_and_outcomes_record() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = root.path();
        let mut unfenced = link("env:a", "Attic");
        unfenced.fenced = false;
        assert_eq!(unfenced.expires_at(), unfenced.linked_at);
        assert!(!unfenced.is_live("2026-01-15T00:00:00.000Z"));
        upsert(state, &link("env:a", "Attic")).expect("the link");
        record_outcome(
            state,
            "env:a",
            Some("Attic did not answer."),
            "2026-01-02T00:00:00.000Z",
        );
        let stored = find(state, "env:a").expect("a read").expect("the link");
        assert_eq!(stored.last_error.as_deref(), Some("Attic did not answer."));
        assert!(stored.last_reached_at.is_none());
        record_outcome(state, "env:a", None, "2026-01-03T00:00:00.000Z");
        let stored = find(state, "env:a").expect("a read").expect("the link");
        assert_eq!(
            stored.last_reached_at.as_deref(),
            Some("2026-01-03T00:00:00.000Z")
        );
        assert!(stored.last_error.is_none());
        record_expiry(state, "env:a", "2026-01-01T00:00:00.000Z");
        assert_eq!(
            find(state, "env:a")
                .expect("a read")
                .expect("the link")
                .expires_at,
            "2026-02-01T00:00:00.000Z"
        );
        record_expiry(state, "env:a", "2026-03-01T00:00:00.000Z");
        assert_eq!(
            find(state, "env:a")
                .expect("a read")
                .expect("the link")
                .expires_at,
            "2026-03-01T00:00:00.000Z"
        );
    }

    #[test]
    fn a_token_is_written_read_and_removed_under_its_own_name() {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = root.path();
        put_token(state, "peer-link-abc", "token-value").expect("the token");
        assert_eq!(
            read_token(state, "peer-link-abc").as_deref(),
            Some("token-value")
        );
        remove_token(state, "peer-link-abc");
        assert!(read_token(state, "peer-link-abc").is_none());
    }
}
