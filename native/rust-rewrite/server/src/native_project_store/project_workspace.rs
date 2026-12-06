//! Explicit local directory associations for app-owned project metadata.
//! This module does not grant local Files access or authorize a provider cwd.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{ProjectStore, StoreError, safe_title_characters, valid_id};

const MAX_PATH_BYTES: usize = 4096;

/// The immutable Linux identity behind one explicit Git workspace approval.
/// Do not serialize it or use it to authorize provider execution.
#[cfg(target_os = "linux")]
pub(crate) struct LinkedWorkspaceIdentity {
    pub root: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[cfg(target_os = "linux")]
struct HeldDirectory {
    _handle: rustix::fd::OwnedFd,
    dev: u64,
    ino: u64,
}

type DiskIdentity = (u64, u64);
type StoredWorkspace = (String, Option<Vec<u8>>, Option<Vec<u8>>);

/// The Rust-side project-shell fields that are actually backed by this store.
/// Deliberately not serialized or debug-formatted; the path is private.
pub struct LinkedProjectShell {
    pub id: String,
    pub title: String,
    pub workspace_root: PathBuf,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

/// Exact project-only subset of the pinned OrchestrationV2ShellHttpSnapshot.
/// Contains absolute private roots. Serialize only behind an explicit
/// path-disclosure gate; do not insert this response into native catalog APIs.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectOnlyShellSnapshot {
    schema_version: u8,
    snapshot_sequence: u64,
    projects: Vec<WireProject>,
    threads: [(); 0],
    archived_threads: [(); 0],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireProject {
    id: String,
    title: String,
    workspace_root: String,
    default_model_selection: Option<()>,
    scripts: [(); 0],
    created_at: String,
    updated_at: String,
}

impl TryFrom<LinkedProjectShell> for WireProject {
    type Error = StoreError;

    fn try_from(link: LinkedProjectShell) -> Result<Self, Self::Error> {
        Ok(Self {
            id: link.id,
            title: link.title,
            workspace_root: link
                .workspace_root
                .into_os_string()
                .into_string()
                .map_err(|_| StoreError::Storage)?,
            default_model_selection: None,
            scripts: [],
            created_at: link
                .created_at
                .format(&Rfc3339)
                .map_err(|_| StoreError::Storage)?,
            updated_at: link
                .updated_at
                .format(&Rfc3339)
                .map_err(|_| StoreError::Storage)?,
        })
    }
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

        #[cfg(target_os = "linux")]
        let held = acquire_directory(&canonical)?;
        #[cfg(target_os = "linux")]
        let identity: Option<DiskIdentity> = Some((held.dev, held.ino));
        #[cfg(not(target_os = "linux"))]
        let identity: Option<DiskIdentity> = None;
        // On Linux the metadata-only descriptor stays alive through the commit.
        let device = identity.map(|(dev, _)| dev.to_be_bytes());
        let inode = identity.map(|(_, ino)| ino.to_be_bytes());

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_project(&tx, project_id)?;
        let existing = stored_workspace(&tx, project_id)?;
        if let Some((existing, dev, ino)) = existing {
            if existing != supplied {
                return Err(StoreError::Conflict);
            }
            match (decode_identity(dev, ino)?, identity) {
                (Some(old), Some(new)) if old == new => return Ok(()),
                (None, None) => return Ok(()),
                (None, Some(_)) => {
                    // Upgrade a legacy metadata-only row only on this explicit
                    // same-path offline link, never in a read or migration.
                    if tx.execute(
                        "UPDATE native_project_workspaces SET root_device = ?2, root_inode = ?3
                         WHERE project_id = ?1 AND root_device IS NULL AND root_inode IS NULL",
                        params![
                            project_id,
                            device.as_ref().map(|b| &b[..]),
                            inode.as_ref().map(|b| &b[..])
                        ],
                    )? != 1
                    {
                        return Err(StoreError::Conflict);
                    }
                }
                _ => return Err(StoreError::Conflict),
            }
        } else if tx.execute(
            "INSERT INTO native_project_workspaces
                (project_id, workspace_root, root_device, root_inode) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (workspace_root) DO NOTHING",
            params![
                project_id,
                supplied,
                device.as_ref().map(|b| &b[..]),
                inode.as_ref().map(|b| &b[..])
            ],
        )? != 1
        {
            return Err(StoreError::Conflict);
        }
        tx.commit()?;
        Ok(())
    }

    /// Pure offline preflight. An exact syntactically canonical path is
    /// required; the workspace is deliberately not stat'ed or resolved.
    pub fn validate_workspace_unlink_inputs(
        project_id: &str,
        expected_root: &Path,
    ) -> Result<(), StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        unlink_path_text(expected_root).map(|_| ())
    }

    /// Remove only the project's exact expected metadata association. A
    /// missing association on an existing project is already unlinked, but a
    /// different root is a conflict. No access to the named directory occurs.
    pub fn unlink_project_workspace(
        &self,
        project_id: &str,
        expected_root: &Path,
    ) -> Result<(), StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        let expected = unlink_path_text(expected_root)?;
        let mut conn = self.connect(true)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_project(&tx, project_id)?;
        // Match both columns in one write; a path bound to another project
        // cannot be removed by this request even after an idempotent retry.
        match tx.execute(
            "DELETE FROM native_project_workspaces WHERE project_id = ?1 AND workspace_root = ?2",
            params![project_id, expected],
        )? {
            1 => (),
            0 => {
                let has_binding: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM native_project_workspaces WHERE project_id = ?1)",
                    [project_id],
                    |row| row.get(0),
                )?;
                if has_binding {
                    return Err(StoreError::Conflict);
                }
            }
            _ => return Err(StoreError::Storage),
        }
        tx.commit()?;
        Ok(())
    }

    /// Return one verified identity to the separately gated Linux Git reader.
    /// No filesystem path is reopened here, and unverified legacy links fail
    /// closed until an explicit same-path offline link records their identity.
    #[cfg(target_os = "linux")]
    pub(crate) fn linked_workspace_identity(
        &self,
        project_id: &str,
    ) -> Result<LinkedWorkspaceIdentity, StoreError> {
        if !valid_id(project_id) {
            return Err(StoreError::Invalid);
        }
        let conn = self.connect(true)?;
        let (root, dev, ino) = stored_workspace(&conn, project_id)?.ok_or(StoreError::NotFound)?;
        let root = PathBuf::from(root);
        path_text(&root).map_err(|_| StoreError::Storage)?;
        let (dev, ino) = decode_identity(dev, ino)?.ok_or(StoreError::Conflict)?;
        Ok(LinkedWorkspaceIdentity { root, dev, ino })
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
        read_linked_project_shell(&self.connect(true)?, project_id)
    }

    /// All project rows, dates and sequence come from one SQLite snapshot.
    /// No rows are silently discarded: any thread or incomplete project
    /// requires capabilities not yet ported and makes the whole read fail.
    pub fn project_only_shell_snapshot(&self) -> Result<ProjectOnlyShellSnapshot, StoreError> {
        let mut conn = self.connect(true)?;
        let tx = conn.transaction()?;
        let metadata = Self::snapshot_rows(&tx)?;
        if metadata.projects.is_empty()
            || !metadata.threads.is_empty()
            || metadata.sequence > super::MAX_COMMANDS
            || metadata.sequence < metadata.projects.len() as u64
        {
            return Err(StoreError::Conflict);
        }
        let mut projects = Vec::with_capacity(metadata.projects.len());
        for project in metadata.projects {
            if !valid_id(&project.id) {
                return Err(StoreError::Storage);
            }
            let link = read_linked_project_shell(&tx, &project.id).map_err(|error| {
                if error == StoreError::NotFound {
                    StoreError::Conflict
                } else {
                    error
                }
            })?;
            projects.push(WireProject::try_from(link)?);
        }
        tx.commit()?;
        Ok(ProjectOnlyShellSnapshot {
            schema_version: 2,
            snapshot_sequence: metadata.sequence,
            projects,
            threads: [],
            archived_threads: [],
        })
    }
}

fn read_linked_project_shell(
    conn: &Connection,
    project_id: &str,
) -> Result<LinkedProjectShell, StoreError> {
    let (title, workspace, created, updated): (String, Option<String>, Option<i64>, Option<i64>) =
        conn.query_row(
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

fn stored_workspace(
    conn: &Connection,
    project_id: &str,
) -> Result<Option<StoredWorkspace>, StoreError> {
    conn.query_row(
        "SELECT workspace_root, root_device, root_inode
         FROM native_project_workspaces JOIN projects ON projects.id = native_project_workspaces.project_id
         WHERE native_project_workspaces.project_id = ?1",
        [project_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(StoreError::from)
}

fn decode_identity(
    dev: Option<Vec<u8>>,
    ino: Option<Vec<u8>>,
) -> Result<Option<DiskIdentity>, StoreError> {
    fn value(bytes: Vec<u8>) -> Result<u64, StoreError> {
        <[u8; 8]>::try_from(bytes)
            .map(u64::from_be_bytes)
            .map_err(|_| StoreError::Storage)
    }
    match (dev, ino) {
        (None, None) => Ok(None),
        (Some(dev), Some(ino)) => Ok(Some((value(dev)?, value(ino)?))),
        _ => Err(StoreError::Storage),
    }
}

#[cfg(target_os = "linux")]
fn acquire_directory(path: &Path) -> Result<HeldDirectory, StoreError> {
    use rustix::fs::{self, FileType, Mode, OFlags, ResolveFlags};
    let handle = fs::openat2(
        fs::CWD,
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )
    .map_err(|_| StoreError::Invalid)?;
    let stat = fs::fstat(&handle).map_err(|_| StoreError::Invalid)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return Err(StoreError::Invalid);
    }
    Ok(HeldDirectory {
        _handle: handle,
        dev: stat.st_dev,
        ino: stat.st_ino,
    })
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

fn unlink_path_text(path: &Path) -> Result<&str, StoreError> {
    let text = path_text(path)?;
    // Path's component iterator can hide repeated separators, trailing
    // separators and an interior ".". Rejoin those components and compare
    // OS strings, not Paths (Path equality normalizes these aliases too).
    let rebuilt = path.components().collect::<PathBuf>();
    if rebuilt.as_os_str() != path.as_os_str() {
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

pub(super) fn migrate_identity(conn: &Connection) -> Result<(), StoreError> {
    // Nullable because no read, migration, or timestamp can vouch for the
    // directory identity at a previous authorization. BLOB preserves u64.
    conn.execute_batch(
        "ALTER TABLE native_project_workspaces ADD COLUMN root_device BLOB
             CHECK (root_device IS NULL OR length(root_device) = 8);
         ALTER TABLE native_project_workspaces ADD COLUMN root_inode BLOB
             CHECK ((root_inode IS NULL AND root_device IS NULL)
                 OR (root_inode IS NOT NULL AND root_device IS NOT NULL AND length(root_inode) = 8));",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_identity_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    // Historical fixture downgrades also predate the pin table.
    super::thread_pin::remove_table_for_migration_test(conn)?;
    conn.execute_batch(
        "ALTER TABLE native_project_workspaces DROP COLUMN root_inode;
         ALTER TABLE native_project_workspaces DROP COLUMN root_device;",
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn remove_table_for_migration_test(conn: &Connection) -> Result<(), StoreError> {
    // Historical fixture downgrades also predate the pin table.
    super::thread_pin::remove_table_for_migration_test(conn)?;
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
    fn offline_unlink_matches_one_exact_root_without_touching_files_or_catalog() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "workspace");
        let other = make_dir(temporary.path(), "other");
        let sentinel = other.join("untouched.txt");
        fs::write(&sentinel, "generated").unwrap();

        let store = ProjectStore::open(&state).unwrap();
        let a = create_project(&store, "First");
        let b = create_project(&store, "Second");
        let before = store.snapshot_with_dates().unwrap();
        store.link_project_workspace(&a, &workspace).unwrap();
        store.link_project_workspace(&b, &other).unwrap();
        assert_eq!(
            store.unlink_project_workspace(&a, &other),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.unlink_project_workspace(&Uuid::new_v4().to_string(), &workspace),
            Err(StoreError::NotFound)
        );
        for invalid in [
            PathBuf::from("relative"),
            workspace.join("..").join("workspace"),
            workspace.parent().unwrap().join(".").join("workspace"),
            workspace.join(""),
        ] {
            assert_eq!(
                ProjectStore::validate_workspace_unlink_inputs(&a, &invalid),
                Err(StoreError::Invalid)
            );
            assert_eq!(
                store.unlink_project_workspace(&a, &invalid),
                Err(StoreError::Invalid)
            );
        }
        assert_eq!(store.project_shell(&a).unwrap().workspace_root, workspace);
        assert_eq!(store.project_shell(&b).unwrap().workspace_root, other);

        fs::remove_dir(&workspace).unwrap();
        assert_eq!(
            ProjectStore::validate_workspace_unlink_inputs(&a, &workspace),
            Ok(())
        );
        store.unlink_project_workspace(&a, &workspace).unwrap();
        assert!(!workspace.exists());
        store.unlink_project_workspace(&a, &workspace).unwrap();
        store.unlink_project_workspace(&a, &other).unwrap();
        assert!(matches!(store.project_shell(&a), Err(StoreError::NotFound)));
        assert_eq!(store.project_shell(&b).unwrap().workspace_root, other);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "generated");
        assert_eq!(store.snapshot_with_dates().unwrap(), before);

        // Stale operations cannot remove a new binding, and the exact path
        // can be reassigned only after its old owner's row was removed.
        fs::create_dir(&workspace).unwrap();
        store.unlink_project_workspace(&b, &other).unwrap();
        store.link_project_workspace(&b, &workspace).unwrap();
        assert_eq!(
            store.unlink_project_workspace(&b, &other),
            Err(StoreError::Conflict)
        );
        store.unlink_project_workspace(&a, &workspace).unwrap();
        assert_eq!(store.project_shell(&b).unwrap().workspace_root, workspace);
        assert_eq!(
            store.link_project_workspace(&a, &workspace),
            Err(StoreError::Conflict)
        );
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "generated");
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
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
        super::super::composer_draft::remove_table_for_migration_test(&conn).unwrap();
        super::super::composer_preferences::remove_table_for_migration_test(&conn).unwrap();
        super::super::appearance_preference::remove_table_for_migration_test(&conn).unwrap();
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

    #[test]
    fn project_only_wire_snapshot_contains_all_linked_projects_at_actual_sequence() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "work");
        let other = make_dir(temporary.path(), "other");
        let store = ProjectStore::open(&state).unwrap();
        assert!(matches!(
            store.project_only_shell_snapshot(),
            Err(StoreError::Conflict)
        ));
        let first = create_project(&store, "First");
        store.link_project_workspace(&first, &workspace).unwrap();
        let one = serde_json::to_value(store.project_only_shell_snapshot().unwrap()).unwrap();
        assert_eq!(one["snapshotSequence"], 1);
        assert_eq!(one["projects"].as_array().unwrap().len(), 1);
        let second = create_project(&store, "Second");
        assert!(matches!(
            store.project_only_shell_snapshot(),
            Err(StoreError::Conflict)
        ));
        store.link_project_workspace(&second, &other).unwrap();
        store
            .dispatch(Command::ProjectUpdate {
                command_id: Uuid::new_v4().to_string(),
                project_id: first.clone(),
                title: "First (edited)".into(),
            })
            .unwrap();
        let wire = serde_json::to_value(store.project_only_shell_snapshot().unwrap()).unwrap();
        let dates = store.snapshot_with_dates().unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "schemaVersion": 2,
                "snapshotSequence": 3,
                "projects": [
                    {
                        "id": first,
                        "title": "First (edited)",
                        "workspaceRoot": workspace.to_str().unwrap(),
                        "defaultModelSelection": null,
                        "scripts": [],
                        "createdAt": dates.projects_by_id[&first].created_at.unwrap().format(&Rfc3339).unwrap(),
                        "updatedAt": dates.projects_by_id[&first].updated_at.unwrap().format(&Rfc3339).unwrap(),
                    },
                    {
                        "id": second,
                        "title": "Second",
                        "workspaceRoot": other.to_str().unwrap(),
                        "defaultModelSelection": null,
                        "scripts": [],
                        "createdAt": dates.projects_by_id[&second].created_at.unwrap().format(&Rfc3339).unwrap(),
                        "updatedAt": dates.projects_by_id[&second].updated_at.unwrap().format(&Rfc3339).unwrap(),
                    },
                ],
                "threads": [],
                "archivedThreads": [],
            })
        );
        // A legacy unknown date poisons the complete snapshot, not just a row.
        let conn = store.connect(true).unwrap();
        conn.execute(
            "UPDATE projects SET created_at_ms = NULL WHERE id = ?1",
            [second],
        )
        .unwrap();
        assert!(matches!(
            store.project_only_shell_snapshot(),
            Err(StoreError::Conflict)
        ));
    }

    #[test]
    fn project_only_snapshot_fails_closed_for_active_or_archived_threads() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "work");
        let store = ProjectStore::open(&state).unwrap();
        let project_id = create_project(&store, "First");
        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        assert!(store.project_only_shell_snapshot().is_ok());
        let thread_id = Uuid::new_v4().to_string();
        store
            .dispatch(Command::ThreadCreate {
                command_id: Uuid::new_v4().to_string(),
                project_id,
                thread_id: thread_id.clone(),
                title: "Real thread metadata".into(),
            })
            .unwrap();
        assert!(matches!(
            store.project_only_shell_snapshot(),
            Err(StoreError::Conflict)
        ));
        store
            .dispatch(Command::ThreadArchive {
                command_id: Uuid::new_v4().to_string(),
                thread_id,
            })
            .unwrap();
        assert!(matches!(
            store.project_only_shell_snapshot(),
            Err(StoreError::Conflict)
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn replacement_directory_requires_explicit_exact_unlink_and_relink() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "workspace");
        let parent = workspace.parent().unwrap();
        let store = ProjectStore::open(&state).unwrap();
        let project_id = create_project(&store, "First");
        let before = store.snapshot_with_dates().unwrap();
        assert!(matches!(
            store.linked_workspace_identity(&project_id),
            Err(StoreError::NotFound)
        ));

        let first = acquire_directory(&workspace).unwrap();
        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        let stored = store.linked_workspace_identity(&project_id).unwrap();
        assert_eq!((stored.dev, stored.ino), (first.dev, first.ino));
        assert_eq!(stored.root, workspace);

        let moved = parent.join("moved");
        fs::rename(&workspace, &moved).unwrap();
        fs::create_dir(&workspace).unwrap();
        let replacement = acquire_directory(&workspace).unwrap();
        assert_ne!((first.dev, first.ino), (replacement.dev, replacement.ino));
        assert_eq!(
            store.link_project_workspace(&project_id, &workspace),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.link_project_workspace(&project_id, &moved),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            store.unlink_project_workspace(&project_id, &moved),
            Err(StoreError::Conflict)
        );
        let still_old = store.linked_workspace_identity(&project_id).unwrap();
        assert_eq!((still_old.dev, still_old.ino), (first.dev, first.ino));
        store
            .unlink_project_workspace(&project_id, &workspace)
            .unwrap();
        assert!(matches!(
            store.linked_workspace_identity(&project_id),
            Err(StoreError::NotFound)
        ));
        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        let now = store.linked_workspace_identity(&project_id).unwrap();
        assert_eq!((now.dev, now.ino), (replacement.dev, replacement.ino));
        assert_eq!(store.snapshot_with_dates().unwrap(), before);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn v10_migration_leaves_old_root_unverified_until_explicit_exact_link() {
        let temporary = tempfile::tempdir().unwrap();
        let state = make_dir(temporary.path(), "state");
        let workspace = make_dir(temporary.path(), "workspace");
        let store = ProjectStore::open(&state).unwrap();
        let project_id = create_project(&store, "Known");
        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        let prior = store.snapshot_with_dates().unwrap();
        let conn = store.connect(true).unwrap();
        remove_identity_for_migration_test(&conn).unwrap();
        conn.pragma_update(None, "user_version", super::super::COMPOSER_DRAFT_VERSION)
            .unwrap();
        drop(conn);
        drop(store);

        let store = ProjectStore::open(&state).unwrap();
        assert_eq!(
            store.project_shell(&project_id).unwrap().workspace_root,
            workspace
        );
        assert!(matches!(
            store.linked_workspace_identity(&project_id),
            Err(StoreError::Conflict)
        ));
        let wire = serde_json::to_value(store.project_only_shell_snapshot().unwrap()).unwrap();
        assert!(wire["projects"][0].get("rootDevice").is_none());
        assert!(wire["projects"][0].get("rootInode").is_none());
        let alias = workspace.parent().unwrap().join("alias");
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();
        assert!(matches!(
            acquire_directory(&alias),
            Err(StoreError::Invalid)
        ));
        assert!(matches!(
            store.link_project_workspace(&project_id, &alias),
            Err(StoreError::Invalid)
        ));
        assert!(matches!(
            store.linked_workspace_identity(&project_id),
            Err(StoreError::Conflict)
        ));

        store
            .link_project_workspace(&project_id, &workspace)
            .unwrap();
        let fresh = store.linked_workspace_identity(&project_id).unwrap();
        let observed = acquire_directory(&workspace).unwrap();
        assert_eq!((fresh.dev, fresh.ino), (observed.dev, observed.ino));
        assert_eq!(store.snapshot_with_dates().unwrap(), prior);
    }
}
