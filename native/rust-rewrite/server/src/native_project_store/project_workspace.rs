//! Explicit local directory associations for app-owned project metadata.
//! This module does not grant local Files access or authorize a provider cwd.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use time::OffsetDateTime;

use super::{ProjectStore, StoreError, safe_title_characters, valid_id};

const MAX_PATH_BYTES: usize = 4096;

/// The Rust-side project-shell fields that are actually backed by this store.
/// Deliberately not serialized or debug-formatted; the path is private.
pub struct LinkedProjectShell {
    pub id: String,
    pub title: String,
    pub workspace_root: PathBuf,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

impl ProjectStore {
    /// Preflight an offline request before opening (and possibly migrating) the
    /// app metadata database. This has no store-specific rights implications.
    pub fn validate_workspace_link_inputs(
        project_id: &str,
        workspace_root: &Path,
    ) -> Result<(), StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        canonical_workspace(workspace_root).map(|_| ())
    }

    /// Bind one existing canonical directory as explicit metadata. This method
    /// only inspects filesystem metadata and never opens file content. The
    /// mapping confers no authority to read, list, execute, or contact anything.
    pub fn link_project_workspace(
        &self,
        project_id: &str,
        workspace_root: &Path,
    ) -> Result<(), StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        let mut conn = self.connect(true)?;
        require_project(&conn, project_id)?;
        // Do not hold a SQLite transaction while the filesystem resolves paths.
        let canonical = canonical_workspace(workspace_root)?;
        let supplied = path_text(&canonical)?;
        let state = fs::canonicalize(self.file.parent().ok_or(StoreError::Storage)?)
            .map_err(|_| StoreError::Storage)?;
        if canonical.starts_with(&state) || state.starts_with(&canonical) {
            return Err(StoreError::Invalid);
        }

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_project(&tx, project_id)?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT workspace_root FROM native_project_workspaces WHERE project_id = ?1",
                [project_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(existing) = existing {
            return if existing == supplied {
                Ok(())
            } else {
                Err(StoreError::Conflict)
            };
        }
        if tx.execute(
            "INSERT INTO native_project_workspaces (project_id, workspace_root) VALUES (?1, ?2)
             ON CONFLICT (workspace_root) DO NOTHING",
            params![project_id, supplied],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        tx.commit()?;
        Ok(())
    }

    /// Return one explicit stored root to the separately gated local reader.
    /// Does not resolve/stat the workspace or return any unrelated project data.
    #[cfg(target_os = "linux")]
    pub(crate) fn linked_workspace_root(&self, project_id: &str) -> Result<PathBuf, StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        let conn = self.connect(true)?;
        let workspace = conn
            .query_row(
                "SELECT workspace_root FROM native_project_workspaces
                 JOIN projects ON projects.id = native_project_workspaces.project_id
                 WHERE native_project_workspaces.project_id = ?1",
                [project_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let workspace = PathBuf::from(workspace);
        path_text(&workspace).map_err(|_| StoreError::Storage)?;
        Ok(workspace)
    }

    /// Read the actual selected metadata only. Do not expose this over network
    /// routes without an explicit path-disclosure/rights boundary.
    ///
    /// A legacy record without an observed timestamp is not projected. This
    /// does not check current availability or grant access to the bound path.
    pub fn project_shell(&self, project_id: &str) -> Result<LinkedProjectShell, StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        let conn = self.connect(true)?;
        let (title, workspace, created, updated): (
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
        ) = conn
            .query_row(
                "SELECT projects.title, workspace_root, created_at_ms, updated_at_ms
                 FROM projects LEFT JOIN native_project_workspaces ON id = project_id
                 WHERE id = ?1",
                [project_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let workspace = PathBuf::from(workspace.ok_or(StoreError::NotFound)?);
        path_text(&workspace).map_err(|_| StoreError::Storage)?;
        if title.trim() != title
            || title.is_empty()
            || title.len() > super::MAX_TITLE_BYTES
            || !safe_title_characters(&title)
        {
            return Err(StoreError::Storage);
        }
        Ok(LinkedProjectShell {
            id: project_id.to_owned(),
            title,
            workspace_root: workspace,
            created_at: decode_time(created)?,
            updated_at: decode_time(updated)?,
        })
    }
}

fn canonical_workspace(workspace_root: &Path) -> Result<PathBuf, StoreError> {
    path_text(workspace_root)?;
    let canonical = fs::canonicalize(workspace_root).map_err(|_| StoreError::Invalid)?;
    if workspace_root.as_os_str() != canonical.as_os_str()
        || !fs::symlink_metadata(&canonical)
            .map_err(|_| StoreError::Invalid)?
            .is_dir()
    {
        return Err(StoreError::Invalid);
    }
    Ok(canonical)
}

fn require_project(conn: &Connection, project_id: &str) -> Result<(), StoreError> {
    let known: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
        [project_id],
        |row| row.get(0),
    )?;
    if !known {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

fn path_text(path: &Path) -> Result<&str, StoreError> {
    let text = path.to_str().ok_or(StoreError::Invalid)?;
    if !path.is_absolute()
        || path.parent().is_none()
        || text.len() > MAX_PATH_BYTES
        || text.trim() != text
        || !safe_title_characters(text)
        || text.starts_with("//")
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(StoreError::Invalid);
    }
    #[cfg(windows)]
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    ) {
        // Exclude UNC and device paths before any metadata access.
        return Err(StoreError::Invalid);
    }
    Ok(text)
}

fn decode_time(value: Option<i64>) -> Result<OffsetDateTime, StoreError> {
    let value = value.ok_or(StoreError::Conflict)?;
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(value) * 1_000_000)
        .map_err(|_| StoreError::Storage)
}

pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE native_project_workspaces (
            project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id),
            workspace_root TEXT NOT NULL UNIQUE
                CHECK (length(CAST(workspace_root AS BLOB)) BETWEEN 1 AND 4096)
        ) STRICT, WITHOUT ROWID;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch("DROP TABLE native_project_workspaces;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{
        super::{Command, PROVIDER_IDENTITY_VERSION},
        *,
    };

    fn create_project(store: &ProjectStore, title: &str) -> String {
        let project_id = Uuid::new_v4().to_string();
        store
            .dispatch(Command::ProjectCreate {
                command_id: Uuid::new_v4().to_string(),
                project_id: project_id.clone(),
                title: title.into(),
            })
            .unwrap();
        project_id
    }

    fn make_dir(base: &Path, name: &str) -> PathBuf {
        let path = base.join(name);
        fs::create_dir(&path).unwrap();
        fs::canonicalize(path).unwrap()
    }

    #[test]
    fn binds_once_privately_and_projects_only_observed_shell_fields() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "workspace");
        let other = make_dir(temporary.path(), "other");
        let store = ProjectStore::open(&state).unwrap();
        let a = create_project(&store, "First");
        let b = create_project(&store, "Second");
        let before = store.snapshot_with_dates().unwrap();
        assert_eq!(
            ProjectStore::validate_workspace_link_inputs(&a, &workspace),
            Ok(())
        );
        assert_eq!(
            ProjectStore::validate_workspace_link_inputs("invalid", &workspace),
            Err(StoreError::Invalid)
        );
        assert!(matches!(store.project_shell(&a), Err(StoreError::NotFound)));
        assert_eq!(
            store.link_project_workspace(&Uuid::new_v4().to_string(), Path::new("unknown")),
            Err(StoreError::NotFound)
        );
        store.link_project_workspace(&a, &workspace).unwrap();
        store.link_project_workspace(&a, &workspace).unwrap();
        assert_eq!(
            store.link_project_workspace(&a, &other),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.link_project_workspace(&b, &workspace),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
        assert!(
            serde_json::to_value(&before.metadata).unwrap()["projects"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row.get("workspaceRoot").is_none())
        );
        drop(store);

        let store = ProjectStore::open(&state).unwrap();
        store.link_project_workspace(&a, &workspace).unwrap();
        let shell = store.project_shell(&a).unwrap();
        assert_eq!(shell.id, a);
        assert_eq!(shell.title, "First");
        assert_eq!(shell.workspace_root, workspace);
        assert_eq!(Some(shell.created_at), before.projects_by_id[&a].created_at);
        assert_eq!(Some(shell.updated_at), before.projects_by_id[&a].updated_at);
    }

    #[test]
    fn rejects_noncanonical_or_state_adjacent_roots() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let child = make_dir(&state, "child");
        let good = make_dir(temporary.path(), "actual");
        let parent = good.parent().unwrap();
        let store = ProjectStore::open(&state).unwrap();
        let id = create_project(&store, "Known");
        let file = parent.join("not-directory");
        fs::write(&file, "generated").unwrap();
        let traversal = good.join("..").join("actual");
        let noncanonical = parent.join(".").join("actual");
        let bad = [
            Path::new("relative"),
            Path::new("/"),
            &state,
            &child,
            parent,
            &file,
            &traversal,
            &noncanonical,
            Path::new("bad\ncontrol"),
        ];
        for path in bad {
            assert_eq!(
                store.link_project_workspace(&id, path),
                Err(StoreError::Invalid)
            );
        }
        #[cfg(unix)]
        {
            let alias = parent.join("alias");
            std::os::unix::fs::symlink(&good, &alias).unwrap();
            assert_eq!(
                store.link_project_workspace(&id, &alias),
                Err(StoreError::Invalid)
            );
        }
        assert!(matches!(
            store.project_shell(&id),
            Err(StoreError::NotFound)
        ));
        store.link_project_workspace(&id, &good).unwrap();
    }

    #[test]
    fn v6_migration_does_not_infer_paths_or_backfill_legacy_times() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "workspace");
        let store = ProjectStore::open(&state).unwrap();
        let id = create_project(&store, "Legacy");
        let conn = store.connect(true).unwrap();
        conn.execute(
            "UPDATE projects SET created_at_ms = NULL, updated_at_ms = NULL",
            [],
        )
        .unwrap();
        remove_table_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", PROVIDER_IDENTITY_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(&state).unwrap();
        assert!(matches!(
            store.project_shell(&id),
            Err(StoreError::NotFound)
        ));
        store.link_project_workspace(&id, &workspace).unwrap();
        assert!(matches!(
            store.project_shell(&id),
            Err(StoreError::Conflict)
        ));
        let dates = store.snapshot_with_dates().unwrap();
        assert_eq!(dates.projects_by_id[&id].created_at, None);
        assert_eq!(dates.projects_by_id[&id].updated_at, None);
    }
}
