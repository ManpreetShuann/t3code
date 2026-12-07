//! Exclusive scratch persistence for the explicitly owned ACP route.
//!
//! The project and thread are seeded once into a new database, not imported
//! from the active catalog. No existing state or workspace path is accepted.
//! Filesystem privacy here is against other OS users, not a sandbox for a
//! provider process running under the same UID.

use std::path::{Path, PathBuf};

use super::{
    ids::{ProjectId, ProviderInstanceId, ThreadId, Timestamp},
    outbox_sqlite::SqliteOutbox,
};
use crate::{
    native_project_store::{Project, Snapshot, Thread},
    services::orchestration::db::{Store, StoreError, Stored},
};

/// Only the disposable owner may create this read-only projection. It
/// carries no worktree path, session details, or catalog write capability.
pub(super) struct BoundAcpCatalog(Snapshot);

impl BoundAcpCatalog {
    pub(super) fn snapshot(&self) -> &Snapshot {
        &self.0
    }
}

pub struct BoundAcpOwnedStore {
    store: Store,
    outbox: SqliteOutbox,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    cwd: PathBuf,
    // Keep the lifetime of the private root beyond both DB connections.
    _root: tempfile::TempDir,
}

impl BoundAcpOwnedStore {
    /// Provision one fresh scratch project and pristine app thread. No
    /// provider session, effects or runs are created by this operation.
    pub fn new(instance: ProviderInstanceId, created_at: Timestamp) -> Stored<Self> {
        #[cfg(unix)]
        {
            use std::{
                fs::{DirBuilder, Permissions},
                os::unix::fs::{DirBuilderExt, PermissionsExt},
            };

            use rusqlite::{Connection, OpenFlags, params};
            use serde_json::json;

            use crate::services::orchestration::db::DATABASE_FILE;

            let instance_id = instance.as_str();
            let created_at = created_at.as_str();
            if instance_id.is_empty()
                || instance_id.len() > 256
                || instance_id.trim() != instance_id
                || instance_id.chars().any(char::is_control)
                || !created_at.ends_with('Z')
                || !created_at.parse::<jiff::Timestamp>().is_ok_and(|stamp| {
                    stamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == created_at
                })
            {
                return Err(StoreError("invalid ACP scratch scope metadata".into()));
            }
            let private_error =
                |_| StoreError("could not create a private ACP scratch directory".into());
            let root = tempfile::Builder::new()
                .prefix("t3-acp-")
                .permissions(Permissions::from_mode(0o700))
                .tempdir()
                .map_err(private_error)?;
            let cwd = root.path().join("workspace");
            DirBuilder::new()
                .mode(0o700)
                .create(&cwd)
                .map_err(private_error)?;
            let cwd = cwd.canonicalize().map_err(private_error)?;
            let workspace_root = cwd
                .to_str()
                .filter(|value| value.len() <= 4096 && !value.chars().any(char::is_control))
                .ok_or_else(|| StoreError("invalid private ACP scratch workspace path".into()))?;

            let project = ProjectId::new(uuid::Uuid::new_v4().to_string());
            let thread = ThreadId::new(uuid::Uuid::new_v4().to_string());
            let store = Store::open(root.path())
                .map_err(|_| StoreError("could not initialize ACP scratch state".into()))?;
            // No persisted AppThread creation projector exists for this
            // isolated path. Seed only the exact canonical projection rows
            // read by the scoped binder, atomically, in a freshly migrated DB.
            let txn = store.connection().unchecked_transaction()?;
            txn.execute(
                "INSERT INTO projection_projects
                     (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                 VALUES (?1,'ACP scratch project',?2,'[]',?3,?3)",
                params![project.as_str(), workspace_root, created_at],
            )?;
            const TITLE: &str = "ACP scratch thread";
            const RUNTIME: &str = "approval-required";
            const INTERACTION: &str = "default";
            let thread_payload = json!({
                "id": thread.as_str(), "projectId": project.as_str(),
                "providerInstanceId": instance_id, "title": TITLE,
                "runtimeMode": RUNTIME, "interactionMode": INTERACTION,
                "createdAt": created_at, "updatedAt": created_at,
                "archivedAt": null, "deletedAt": null, "activeProviderThreadId": null,
                "forkedFrom": null, "worktreePath": null
            });
            txn.execute(
                "INSERT INTO orchestration_v2_projection_threads
                     (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                      created_at,updated_at,payload_json,provider_instance_id)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?7,?8,?4)",
                params![
                    thread.as_str(),
                    project.as_str(),
                    TITLE,
                    instance_id,
                    RUNTIME,
                    INTERACTION,
                    created_at,
                    thread_payload.to_string()
                ],
            )?;
            txn.commit()?;
            // Do not set CREATE: this must be the already seeded database.
            let outbox = Connection::open_with_flags(
                root.path().join(DATABASE_FILE),
                OpenFlags::SQLITE_OPEN_READ_WRITE,
            )
            .map(SqliteOutbox::new)
            .map_err(|_| StoreError("could not attach the ACP scratch outbox".into()))?;

            Ok(Self {
                store,
                outbox,
                project,
                thread,
                instance,
                cwd,
                _root: root,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (instance, created_at);
            Err(StoreError(
                "private ACP scratch storage is unavailable".into(),
            ))
        }
    }

    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub fn instance(&self) -> &ProviderInstanceId {
        &self.instance
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Take the initial catalog view from the same authoritative scratch DB.
    /// The owner never renames, adds, or archives these rows, so this view is
    /// immutable for the lifetime of the paired private router.
    pub(super) fn catalog(&self) -> Stored<BoundAcpCatalog> {
        let (project_title, thread_title): (String, String) = self
            .store
            .connection()
            .query_row(
                "SELECT p.title,t.title
             FROM projection_projects p
             JOIN orchestration_v2_projection_threads t ON t.project_id=p.project_id
             WHERE p.project_id=?1 AND p.archived_at IS NULL AND p.deleted_at IS NULL
               AND t.thread_id=?2 AND t.provider_instance_id=?3
               AND t.archived_at IS NULL AND t.deleted_at IS NULL",
                rusqlite::params![
                    self.project.as_str(),
                    self.thread.as_str(),
                    self.instance.as_str()
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|_| StoreError("ACP scratch catalog scope unavailable".into()))?;
        Ok(BoundAcpCatalog(Snapshot {
            // The normal DTO requires sequence >= membership count. The
            // private scope has two initial members and no mutation API.
            sequence: 2,
            projects: vec![Project {
                id: self.project.as_str().to_owned(),
                title: project_title,
            }],
            threads: vec![Thread {
                id: self.thread.as_str().to_owned(),
                project_id: self.project.as_str().to_owned(),
                title: thread_title,
                archived_sequence: None,
            }],
        }))
    }

    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    pub(crate) fn outbox(&self) -> &SqliteOutbox {
        &self.outbox
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn scratch_scopes_are_fresh_private_and_removed_on_drop() {
        let at = Timestamp::new("2026-12-06T19:00:00.000Z");
        let instance = ProviderInstanceId::new("acp-test");
        let first = BoundAcpOwnedStore::new(instance.clone(), at.clone()).unwrap();
        let second = BoundAcpOwnedStore::new(instance, at).unwrap();
        assert_ne!(first.project(), second.project());
        assert_ne!(first.thread(), second.thread());
        let cwd = first.cwd().to_owned();
        assert_ne!(cwd, second.cwd());
        assert_eq!(cwd.metadata().unwrap().permissions().mode() & 0o077, 0);
        let db = first.store().connection();
        let row: (String, String, String, String) = db
            .query_row(
                "SELECT p.project_id,t.thread_id,t.provider_instance_id,p.workspace_root
             FROM projection_projects p JOIN orchestration_v2_projection_threads t
                  ON t.project_id=p.project_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            (
                first.project().to_string(),
                first.thread().to_string(),
                first.instance().to_string(),
                cwd.to_str().unwrap().to_owned()
            )
        );
        drop(first);
        assert!(!cwd.exists());
        assert!(second.cwd().exists());
    }
}
