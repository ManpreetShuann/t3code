//! Disposable ACP setup data. The database is deliberately distinct from both
//! the fixture thread database and all real provider state. Nothing in this
//! module can start an agent, import credentials, or enable an instance.

use std::{collections::HashSet, fmt, path::PathBuf, time::Duration};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde_json::Value;
use tempfile::TempDir;

use crate::{acp_instance_draft::CreateAcpInstance, acp_registry_settings::AcpSource};

const STORE_FILE: &str = "native-acp-drafts.sqlite";
const APPLICATION_ID: u32 = 0x5433_4144; // T3AD
const VERSION: u32 = 1;
const MAX_INSTANCES: usize = 32;
const MAX_DRAFT_BYTES: usize = 4096;
const MAX_DISPLAY_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreError {
    Collision,
    Limit,
    InvalidDraft,
    Storage,
}

impl From<rusqlite::Error> for StoreError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct StoredAcpInstance {
    pub instance_id: String,
    pub display_name: Option<String>,
    pub source: AcpSource,
    pub enabled: bool,
}

pub struct AcpInstanceStore {
    path: PathBuf,
}

impl fmt::Debug for AcpInstanceStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpInstanceStore").finish_non_exhaustive()
    }
}

impl AcpInstanceStore {
    /// The caller must keep the private, disposable directory alive for the
    /// entire lifetime of the store. Dropping it deliberately deletes drafts.
    pub fn open(disposable_dir: &TempDir) -> Result<Self, StoreError> {
        let store = Self {
            path: disposable_dir.path().join(STORE_FILE),
        };
        let mut conn = store.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application_id: u32 =
            tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match (application_id, version) {
            (APPLICATION_ID, VERSION) => {}
            (0, 0) => {
                if tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
                    row.get::<_, i64>(0)
                })? != 0
                {
                    return Err(StoreError::Storage);
                }
                tx.pragma_update(None, "application_id", APPLICATION_ID)?;
                tx.pragma_update(None, "user_version", VERSION)?;
                tx.execute_batch(
                    "CREATE TABLE acp_drafts (
                        instance_id TEXT NOT NULL PRIMARY KEY,
                        display_name TEXT,
                        source TEXT NOT NULL,
                        preview TEXT NOT NULL
                    ) STRICT;",
                )?;
            }
            _ => return Err(StoreError::Storage),
        }
        tx.commit()?;
        Ok(store)
    }

    pub fn create(&self, draft: CreateAcpInstance) -> Result<(), StoreError> {
        if !valid_id(&draft.instance_id) {
            return Err(StoreError::InvalidDraft);
        }
        let instance_id = draft.instance_id.clone();
        let mut preview = serde_json::to_value(draft).map_err(|_| StoreError::InvalidDraft)?;
        let instance = preview
            .get_mut("instance")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::InvalidDraft)?;
        let display_name = instance
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if !valid_display(display_name.as_deref()) {
            return Err(StoreError::Limit);
        }
        instance.insert("enabled".into(), Value::Bool(false));
        let config = instance
            .get_mut("config")
            .and_then(Value::as_object_mut)
            .ok_or(StoreError::InvalidDraft)?;
        config.remove("authMethodId");
        let source = match config.get("source").and_then(Value::as_str) {
            Some("local") => "local",
            None => "registry",
            _ => return Err(StoreError::InvalidDraft),
        };
        let preview = serde_json::to_string(&preview).map_err(|_| StoreError::InvalidDraft)?;
        if preview.len() > MAX_DRAFT_BYTES {
            return Err(StoreError::Limit);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM acp_drafts WHERE instance_id = ?1)",
            [&instance_id],
            |row| row.get(0),
        )?;
        if existing {
            return Err(StoreError::Collision);
        }
        let count: usize = tx.query_row("SELECT count(*) FROM acp_drafts", [], |row| row.get(0))?;
        if count >= MAX_INSTANCES {
            return Err(StoreError::Limit);
        }
        tx.execute(
            "INSERT INTO acp_drafts (instance_id, display_name, source, preview)
             VALUES (?1, ?2, ?3, ?4)",
            params![instance_id, display_name, source, preview],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Remove exactly one draft from this disposable database. All rows in
    /// this store are disabled by construction; no provider is uninstalled
    /// and no executable, live state, or original settings are touched.
    pub fn remove_disabled_draft(&self, id: &str) -> Result<bool, StoreError> {
        if !valid_id(id) {
            return Err(StoreError::InvalidDraft);
        }
        let mut conn = self.connect(false)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute("DELETE FROM acp_drafts WHERE instance_id = ?1", [id])?;
        if removed > 1 {
            return Err(StoreError::Storage);
        }
        tx.commit()?;
        Ok(removed == 1)
    }

    pub fn list(&self) -> Result<Vec<StoredAcpInstance>, StoreError> {
        let conn = self.connect(false)?;
        let mut query = conn.prepare(
            "SELECT instance_id, display_name, source FROM acp_drafts
             ORDER BY instance_id LIMIT ?1",
        )?;
        let mut rows = query.query([MAX_INSTANCES + 1])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let instance_id: String = row.get(0)?;
            let display_name: Option<String> = row.get(1)?;
            let source = match row.get_ref(2)?.as_str().map_err(|_| StoreError::Storage)? {
                "registry" => AcpSource::Registry,
                "local" => AcpSource::Local,
                _ => return Err(StoreError::Storage),
            };
            if result.len() >= MAX_INSTANCES
                || !valid_id(&instance_id)
                || !valid_display(display_name.as_deref())
            {
                return Err(StoreError::Storage);
            }
            result.push(StoredAcpInstance {
                instance_id,
                display_name,
                source,
                enabled: false,
            });
        }
        Ok(result)
    }

    pub fn ids(&self) -> Result<HashSet<String>, StoreError> {
        Ok(self
            .list()?
            .into_iter()
            .map(|item| item.instance_id)
            .collect())
    }

    fn connect(&self, create: bool) -> Result<Connection, StoreError> {
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let conn = Connection::open_with_flags(&self.path, flags)?;
        conn.busy_timeout(Duration::from_millis(150))?;
        conn.pragma_update(None, "trusted_schema", false)?;
        if !create {
            let application_id: u32 =
                conn.pragma_query_value(None, "application_id", |row| row.get(0))?;
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if (application_id, version) != (APPLICATION_ID, VERSION) {
                return Err(StoreError::Storage);
            }
        }
        Ok(conn)
    }
}

fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= 64
        && bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_display(name: Option<&str>) -> bool {
    name.is_none_or(|name| name.len() <= MAX_DISPLAY_BYTES && !name.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Barrier, thread};

    use serde_json::json;

    use super::*;
    use crate::acp_instance_draft::AcpInstanceDraft;

    fn draft(input: Value) -> CreateAcpInstance {
        serde_json::from_value::<AcpInstanceDraft>(input)
            .expect("decode test draft")
            .prepare(&HashSet::new())
            .expect("prepare test draft")
    }

    fn registry(id: &str) -> CreateAcpInstance {
        draft(json!({
            "selection": {
                "source": "registry",
                "agentId": "example-agent",
                "authMethodId": "not-persisted"
            },
            "instanceIdOverride": id,
            "label": "Example"
        }))
    }

    #[test]
    fn opens_multiple_times_and_reads_disabled_records_in_id_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        assert!(store.list().unwrap().is_empty());
        store.create(registry("zRegistry")).unwrap();
        store
            .create(draft(json!({
                "selection": {
                    "source": "local",
                    "commandPath": "/missing/untrusted-executable",
                    "commandArgs": ["literally; not invoked"]
                },
                "instanceIdOverride": "aLocal"
            })))
            .unwrap();
        let conn = store.connect(false).unwrap();
        let preview: String = conn
            .query_row(
                "SELECT preview FROM acp_drafts WHERE instance_id = 'zRegistry'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!preview.contains("not-persisted"));
        let envelope: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(envelope["instance"]["enabled"], false);
        let preview: String = conn
            .query_row(
                "SELECT preview FROM acp_drafts WHERE instance_id = 'aLocal'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let envelope: Value = serde_json::from_str(&preview).unwrap();
        assert_eq!(
            envelope["instance"]["config"]["commandArgs"][0],
            "literally; not invoked"
        );
        drop(conn);
        drop(store);

        let store = AcpInstanceStore::open(&dir).unwrap();
        assert_eq!(
            store.list().unwrap(),
            vec![
                StoredAcpInstance {
                    instance_id: "aLocal".into(),
                    display_name: None,
                    source: AcpSource::Local,
                    enabled: false,
                },
                StoredAcpInstance {
                    instance_id: "zRegistry".into(),
                    display_name: Some("Example".into()),
                    source: AcpSource::Registry,
                    enabled: false,
                }
            ]
        );
        assert_eq!(
            store.ids().unwrap(),
            HashSet::from(["aLocal".into(), "zRegistry".into()])
        );
    }

    #[test]
    fn one_concurrent_create_wins_duplicate_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        let gate = Barrier::new(2);
        thread::scope(|scope| {
            let create = || {
                gate.wait();
                store.create(registry("sameId"))
            };
            let a = scope.spawn(create);
            let b = scope.spawn(create);
            let a = a.join().unwrap();
            let b = b.join().unwrap();
            assert!(matches!(
                (a, b),
                (Ok(()), Err(StoreError::Collision)) | (Err(StoreError::Collision), Ok(()))
            ));
        });
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn remove_only_deletes_exact_inactive_id_and_keeps_other_draft() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("ToRemove")).unwrap();
        store
            .create(draft(json!({
                "selection": {
                    "source": "local",
                    "commandPath": "/missing/literal-path",
                    "commandArgs": ["never executed"]
                },
                "instanceIdOverride": "toRemove",
                "label": "Other disabled draft"
            })))
            .unwrap();
        let rows = store.list().unwrap();
        let other = rows
            .iter()
            .find(|row| row.instance_id == "toRemove")
            .unwrap();
        let get_preview = |store: &AcpInstanceStore| {
            store
                .connect(false)
                .unwrap()
                .query_row(
                    "SELECT preview FROM acp_drafts WHERE instance_id = ?1",
                    ["toRemove"],
                    |row| row.get::<_, String>(0),
                )
                .unwrap()
        };
        let before = get_preview(&store);
        for bad in [
            "",
            "../ToRemove",
            "ToRemove\0",
            "ToRemove'; --",
            &"x".repeat(65),
        ] {
            assert_eq!(
                store.remove_disabled_draft(bad),
                Err(StoreError::InvalidDraft)
            );
        }
        assert_eq!(store.remove_disabled_draft("unknown"), Ok(false));
        assert_eq!(store.list().unwrap(), rows);
        assert_eq!(store.remove_disabled_draft("ToRemove"), Ok(true));
        assert_eq!(store.remove_disabled_draft("ToRemove"), Ok(false));
        drop(store);
        let reopened = AcpInstanceStore::open(&dir).unwrap();
        assert_eq!(
            reopened.list().unwrap().iter().collect::<Vec<_>>(),
            vec![other]
        );
        assert_eq!(get_preview(&reopened), before);
    }

    #[test]
    fn concurrent_remove_reports_exactly_one_deleted_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store.create(registry("single")).unwrap();
        let gate = Barrier::new(2);
        thread::scope(|scope| {
            let remove = || {
                gate.wait();
                store.remove_disabled_draft("single")
            };
            let a = scope.spawn(remove);
            let b = scope.spawn(remove);
            assert!(matches!(
                (a.join().unwrap(), b.join().unwrap()),
                (Ok(true), Ok(false)) | (Ok(false), Ok(true))
            ));
        });
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn rejects_oversize_drafts_and_caps_instance_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        let oversized = draft(json!({
            "selection": {
                "source": "local",
                "commandPath": "/missing/bin",
                "commandArgs": ["x".repeat(MAX_DRAFT_BYTES)]
            }
        }));
        assert_eq!(store.create(oversized), Err(StoreError::Limit));
        let mut bad_id = registry("valid");
        bad_id.instance_id = "../outside".into();
        assert_eq!(store.create(bad_id), Err(StoreError::InvalidDraft));
        assert_eq!(store.list().unwrap().len(), 0);
        for i in 0..MAX_INSTANCES {
            store.create(registry(&format!("instance{i}"))).unwrap();
        }
        assert_eq!(store.create(registry("overflow")), Err(StoreError::Limit));
        assert_eq!(store.list().unwrap().len(), MAX_INSTANCES);
    }

    #[test]
    fn corrupt_foreign_and_future_databases_are_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        fs::write(&path, "not a database").unwrap();
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(fs::read(&path).unwrap(), b"not a database");

        fs::remove_file(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute("CREATE TABLE unrelated (id INTEGER)", [])
            .unwrap();
        drop(conn);
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );

        fs::remove_file(&path).unwrap();
        let store = AcpInstanceStore::open(&dir).unwrap();
        store
            .connect(false)
            .unwrap()
            .pragma_update(None, "user_version", VERSION + 1)
            .unwrap();
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(store.list(), Err(StoreError::Storage));
        assert_eq!(
            store.remove_disabled_draft("valid"),
            Err(StoreError::Storage)
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_a_database_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let target = target_dir.path().join(STORE_FILE);
        fs::write(&target, "other state").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(STORE_FILE)).unwrap();
        assert_eq!(
            AcpInstanceStore::open(&dir).unwrap_err(),
            StoreError::Storage
        );
        assert_eq!(fs::read(target).unwrap(), b"other state");
    }
}
