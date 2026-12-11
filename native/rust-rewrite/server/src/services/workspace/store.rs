//! The project store behind `projects.mutate` and `projects.createNew`.
//!
//! The original keeps projects as an event log with a receipt per command id, so a retry of the
//! same `commandId` replays the first outcome instead of planning again. That is the behaviour
//! ported here, over one JSON file at `<state_dir>/workspace/projects.json`; the event bodies
//! themselves are not kept, only the rows they fold into and the receipts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex as SyncMutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::folders::{self, TRACKED_FOLDERS_MAX, TrackedFolder};
use super::paths::{display, is_within_root, now_iso, real_path, resolve};
use super::projection;
use super::worktree_container;

/// One project row, as the original's `ProjectRow` holds it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRow {
    pub project_id: String,
    pub title: String,
    pub workspace_root: String,
    pub default_model_selection: Option<Value>,
    pub default_thread_env_mode: Option<String>,
    pub auto_pull: Option<bool>,
    pub favicon_path: Option<String>,
    pub project_icon: Option<Value>,
    #[serde(default)]
    pub scripts: Vec<Value>,
    #[serde(default)]
    pub tracked_folders: Vec<StoredFolder>,
    pub pinned_at: Option<String>,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredFolder {
    pub path: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovered: Option<bool>,
}

impl From<&TrackedFolder> for StoredFolder {
    fn from(folder: &TrackedFolder) -> Self {
        Self {
            path: folder.path.clone(),
            name: folder.name.clone(),
            discovered: folder.discovered.then_some(true),
        }
    }
}

impl From<&StoredFolder> for TrackedFolder {
    fn from(folder: &StoredFolder) -> Self {
        Self {
            path: folder.path.clone(),
            name: folder.name.clone(),
            discovered: folder.discovered == Some(true),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    project_id: String,
    command_type: String,
    /// `None` is the original's accepted receipt; `Some` carries the rejection it replays.
    rejection: Option<Rejection>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "_tag")]
// The variant names are the original's error tags, which go on the wire as written.
#[allow(clippy::enum_variant_names)]
enum Rejection {
    ProjectWorkspaceConflictError {
        #[serde(rename = "workspaceRoot")]
        workspace_root: String,
        #[serde(rename = "conflictingProjectId")]
        conflicting_project_id: String,
    },
    ProjectCommandMissingProjectError,
    ProjectCommandInvariantError {
        detail: String,
    },
}

#[derive(Default, Deserialize, Serialize)]
struct Contents {
    #[serde(default)]
    projects: Vec<ProjectRow>,
    #[serde(default)]
    receipts: BTreeMap<String, Receipt>,
}

/// What the store refuses, in the original's terms.
#[derive(Debug)]
pub enum ProjectError {
    /// `ProjectNotFoundError`.
    NotFound,
    /// `ProjectConflictError`: another active project already owns the folder.
    Conflict { conflicting_project_id: String },
    /// `ProjectInvalidError`: the change itself is wrong, and its detail reaches the user.
    Invalid { detail: String },
    /// `ProjectNotEmptyError`: a project with threads is not deleted without `force`.
    NotEmpty { project_id: String },
    /// `ProjectOperationError`: something failed, and the user is told nothing more.
    Operation { detail: String },
}

impl ProjectError {
    /// The message `projects.mutate` reports: a refused change and `ProjectNotEmptyError` speak
    /// for themselves, as `ws.ts` has it.
    pub fn mutation_message(&self) -> String {
        match self {
            Self::Invalid { detail } => detail.clone(),
            Self::NotEmpty { project_id } => format!("Project {project_id} is not empty."),
            _ => "Failed to mutate project.".to_owned(),
        }
    }

    /// The detail a caller may put in front of the user: a refused change, or a step that could
    /// not be carried out on the folder it was given.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Invalid { detail } | Self::Operation { detail } => Some(detail),
            _ => None,
        }
    }
}

/// One lock per state directory: the file is read, changed and written as one step, which is
/// what the original's project and workspace locks give each command.
static LOCKS: LazyLock<SyncMutex<BTreeMap<PathBuf, &'static tokio::sync::Mutex<()>>>> =
    LazyLock::new(|| SyncMutex::new(BTreeMap::new()));

fn lock_for(state_dir: &Path) -> &'static tokio::sync::Mutex<()> {
    let mut locks = LOCKS.lock().expect("project store locks");
    locks
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| Box::leak(Box::new(tokio::sync::Mutex::new(()))))
}

fn store_file(state_dir: &Path) -> PathBuf {
    state_dir.join("workspace").join("projects.json")
}

fn read_contents(state_dir: &Path) -> Contents {
    std::fs::read_to_string(store_file(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_contents(state_dir: &Path, contents: &Contents) -> Result<(), ProjectError> {
    let file = store_file(state_dir);
    let failed = |detail: String| ProjectError::Operation { detail };
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| failed(format!("Could not create {}: {error}", display(parent))))?;
    }
    let text = serde_json::to_string_pretty(contents)
        .map_err(|error| failed(format!("Could not serialize the project store: {error}")))?;
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, text + "\n")
        .map_err(|error| failed(format!("Could not write the project store: {error}")))?;
    std::fs::rename(&temporary, &file)
        .map_err(|error| failed(format!("Could not replace the project store: {error}")))
}

/// Every project row, deleted ones included, newest-written last.
pub async fn list(state_dir: &Path) -> Vec<ProjectRow> {
    let _guard = lock_for(state_dir).lock().await;
    read_contents(state_dir).projects
}

/// Read the exact project catalog used by mutations, without changing it or
/// treating an unreadable/corrupt file as an empty workspace.
pub(super) async fn snapshot(state_dir: &Path) -> Option<Value> {
    // Catalog and receipts are committed together. Bound the whole persisted
    // input, not just project rows; no receipt is included in the reply.
    const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;
    let _guard = lock_for(state_dir).lock().await;
    let file = store_file(state_dir);
    tokio::task::spawn_blocking(move || {
        use std::io::{ErrorKind, Read};

        let mut projects = match std::fs::File::open(file) {
            Ok(file) if file.metadata().ok()?.is_file() => {
                let mut bytes = Vec::new();
                file.take(MAX_CATALOG_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .ok()?;
                if bytes.len() as u64 > MAX_CATALOG_BYTES {
                    return None;
                }
                let raw: Value = serde_json::from_slice(&bytes).ok()?;
                // The normal writer always includes this field. A missing one
                // is not a valid empty catalog.
                raw.get("projects")?.as_array()?;
                let contents: Contents = serde_json::from_value(raw).ok()?;
                contents.projects
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            _ => return None,
        };
        projects.retain(|row| row.deleted_at.is_none());
        projects.sort_unstable_by(|a, b| {
            (&a.created_at, &a.project_id).cmp(&(&b.created_at, &b.project_id))
        });
        Some(json!({
            "projects": projects.iter().map(to_project).collect::<Vec<_>>(),
            "updatedAt": now_iso(),
        }))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(target_os = "linux")]
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum HttpThreadProjectError {
    Missing,
    Unavailable,
}

#[cfg(target_os = "linux")]
pub(super) async fn inspect_active_thread_project<T: Send + 'static>(
    state_dir: &Path,
    configured_root: &Path,
    inspect: impl FnOnce(String) -> T + Send + 'static,
) -> Result<T, HttpThreadProjectError> {
    use HttpThreadProjectError::{Missing, Unavailable};

    // Do not accumulate waiting requests behind a catalog writer. Moving the
    // guard into the job keeps it held even if the HTTP caller disconnects.
    let guard = lock_for(state_dir).try_lock().map_err(|_| Unavailable)?;
    let state_dir = state_dir.to_owned();
    let configured_root = configured_root.to_owned();
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        let result = read_thread_project_catalog(&state_dir, &configured_root)?;
        let Some(result) = result else {
            return Err(Missing);
        };
        let (catalog, file_id) = result;
        let mut candidates = catalog.projects.iter().filter(|row| {
            row.archived_at.is_none()
                && row.deleted_at.is_none()
                && Path::new(&row.workspace_root).as_os_str() == configured_root.as_os_str()
        });
        let chosen = candidates.next().ok_or(Missing)?;
        let project = &chosen.project_id;
        if candidates.next().is_some()
            || project.trim().is_empty()
            || project.trim() != project
            || project.len() > 256
            || project.chars().any(char::is_control)
            || catalog
                .projects
                .iter()
                .filter(|r| r.project_id == *project)
                .count()
                != 1
        {
            return Err(Unavailable);
        }

        let response = inspect(project.clone());
        // In-process updates are serialized; fail closed if a different
        // process atomically replaced this catalog or moved the directory.
        if file_id != thread_project_catalog_identity(&state_dir, &configured_root)? {
            return Err(Unavailable);
        }
        Ok(response)
    })
    .await
    .map_err(|_| Unavailable)?
}

#[cfg(target_os = "linux")]
type CatalogFileId = (u64, u64, i64, i64, i64, i64);

#[cfg(target_os = "linux")]
fn open_thread_project_catalog(
    state_dir: &Path,
    configured_root: &Path,
) -> Result<Option<(std::fs::File, CatalogFileId)>, HttpThreadProjectError> {
    use HttpThreadProjectError::Unavailable;
    use rustix::{
        fs::{self, AtFlags, FileType, Mode, OFlags, ResolveFlags},
        io::Errno,
    };

    // Use the identical canonical lock key supplied to the normal catalog
    // writer. Configuration, not URI or persisted path text, picks the root.
    for directory in [state_dir, configured_root] {
        if !directory.is_absolute()
            || directory.parent().is_none()
            || std::fs::canonicalize(directory)
                .map_err(|_| Unavailable)?
                .as_os_str()
                != directory.as_os_str()
        {
            return Err(Unavailable);
        }
    }
    let path_flags = ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let _configured = fs::openat2(
        fs::CWD,
        configured_root,
        directory_flags,
        Mode::empty(),
        path_flags,
    )
    .map_err(|_| Unavailable)?;
    let state = fs::openat2(
        fs::CWD,
        state_dir,
        directory_flags,
        Mode::empty(),
        path_flags,
    )
    .map_err(|_| Unavailable)?;
    let current_uid = rustix::process::geteuid().as_raw();
    let state_stat = fs::fstat(&state).map_err(|_| Unavailable)?;
    if state_stat.st_uid != current_uid || state_stat.st_mode & 0o022 != 0 {
        return Err(Unavailable);
    }
    let child_flags = path_flags | ResolveFlags::BENEATH | ResolveFlags::NO_XDEV;
    let workspace = match fs::openat2(
        &state,
        "workspace",
        directory_flags,
        Mode::empty(),
        child_flags,
    ) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(Unavailable),
    };
    let ws = fs::fstat(&workspace).map_err(|_| Unavailable)?;
    if ws.st_uid != current_uid || ws.st_mode & 0o022 != 0 {
        return Err(Unavailable);
    }
    let probe = match fs::statat(&workspace, "projects.json", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(Unavailable),
    };
    let regular = |stat: &fs::Stat| {
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
            && stat.st_uid == current_uid
            && stat.st_mode & 0o022 == 0
            && stat.st_nlink == 1
    };
    if !regular(&probe) {
        return Err(Unavailable);
    }
    let file = match fs::openat2(
        &workspace,
        "projects.json",
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        child_flags,
    ) {
        Ok(file) => file,
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(Unavailable),
    };
    let stat = fs::fstat(&file).map_err(|_| Unavailable)?;
    if !regular(&stat) || probe.st_dev != stat.st_dev || probe.st_ino != stat.st_ino {
        return Err(Unavailable);
    }
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::from(file);
    let metadata = file.metadata().map_err(|_| Unavailable)?;
    let file_id = (
        metadata.dev(),
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    );
    Ok(Some((file, file_id)))
}

#[cfg(target_os = "linux")]
fn thread_project_catalog_identity(
    state_dir: &Path,
    configured_root: &Path,
) -> Result<CatalogFileId, HttpThreadProjectError> {
    open_thread_project_catalog(state_dir, configured_root)?
        .map(|(_, file_id)| file_id)
        .ok_or(HttpThreadProjectError::Unavailable)
}

#[cfg(target_os = "linux")]
fn read_thread_project_catalog(
    state_dir: &Path,
    configured_root: &Path,
) -> Result<Option<(Contents, CatalogFileId)>, HttpThreadProjectError> {
    use HttpThreadProjectError::Unavailable;
    use std::io::Read;

    const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;
    let Some((file, file_id)) = open_thread_project_catalog(state_dir, configured_root)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MAX_CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Unavailable)?;
    if bytes.len() as u64 > MAX_CATALOG_BYTES {
        return Err(Unavailable);
    }
    let raw: Value = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
    if raw.get("projects").and_then(Value::as_array).is_none() {
        return Err(Unavailable);
    }
    let catalog = serde_json::from_value(raw).map_err(|_| Unavailable)?;
    Ok(Some((catalog, file_id)))
}

/// One row by id, including a deleted one.
pub async fn get(state_dir: &Path, project_id: &str) -> Option<ProjectRow> {
    let _guard = lock_for(state_dir).lock().await;
    read_contents(state_dir)
        .projects
        .into_iter()
        .find(|row| row.project_id == project_id)
}

/// `toProject`: the row as clients read it. `repositoryIdentity` is always null here, since no
/// enrichment service runs in this port.
pub fn to_project(row: &ProjectRow) -> Value {
    let mut project = json!({
        "id": row.project_id,
        "title": row.title,
        "workspaceRoot": row.workspace_root,
        "repositoryIdentity": Value::Null,
        "faviconPath": row.favicon_path.clone().map_or(Value::Null, Value::String),
        "projectIcon": row.project_icon.clone().unwrap_or(Value::Null),
        "defaultModelSelection": row.default_model_selection.clone().unwrap_or(Value::Null),
        "defaultThreadEnvMode": row.default_thread_env_mode.clone().map_or(Value::Null, Value::String),
        "scripts": row.scripts.clone(),
        "trackedFolders": row.tracked_folders.iter().map(|folder| {
            let mut entry = json!({"path": folder.path, "name": folder.name});
            if folder.discovered == Some(true) {
                entry["discovered"] = json!(true);
            }
            entry
        }).collect::<Vec<_>>(),
        "pinnedAt": row.pinned_at.clone().map_or(Value::Null, Value::String),
        "archivedAt": row.archived_at.clone().map_or(Value::Null, Value::String),
        "createdAt": row.created_at,
        "updatedAt": row.updated_at,
        "deletedAt": row.deleted_at.clone().map_or(Value::Null, Value::String),
    });
    if let Some(auto_pull) = row.auto_pull {
        project["autoPull"] = json!(auto_pull);
    }
    project
}

/// The fields a `project.create` command carries, already decoded.
pub struct CreateInput {
    pub command_id: String,
    pub project_id: String,
    pub title: String,
    pub workspace_root: String,
    pub create_workspace_root_if_missing: bool,
    pub default_model_selection: Option<Option<Value>>,
    pub scripts: Option<Vec<Value>>,
    pub tracked_folders: Option<Vec<TrackedFolder>>,
}

/// The fields a `project.update` command carries. An absent key is `None`; a key set to `null`
/// is `Some(None)`, which clears the stored value, as the original's `NullOr` fields do.
#[derive(Default)]
pub struct UpdateInput {
    pub command_id: String,
    pub project_id: String,
    pub title: Option<String>,
    pub workspace_root: Option<String>,
    pub default_model_selection: Option<Option<Value>>,
    pub auto_pull: Option<bool>,
    pub project_icon: Option<Option<Value>>,
    pub favicon_path: Option<Option<String>>,
    pub default_thread_env_mode: Option<Option<String>>,
    pub scripts: Option<Vec<Value>>,
    pub tracked_folders: Option<Vec<TrackedFolder>>,
    pub track_folders: Option<Vec<TrackedFolder>>,
    pub untrack_folders: Option<Vec<String>>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
}

/// `WorkspacePaths.normalizeWorkspaceRoot`: absolute, `~` expanded, and the folder must exist
/// and be a directory. Every failure is a `ProjectOperationError` to the caller.
fn normalize_workspace_root(
    base: &Path,
    workspace_root: &str,
    create_if_missing: bool,
) -> Result<String, ProjectError> {
    let normalized = resolve(base, workspace_root);
    let shown = display(&normalized);
    let mut info = std::fs::metadata(&normalized);
    if info.is_err() && create_if_missing {
        std::fs::create_dir_all(&normalized).map_err(|error| ProjectError::Operation {
            detail: format!("Failed to create workspace root: {shown}: {error}"),
        })?;
        info = std::fs::metadata(&normalized);
    }
    match info {
        Err(_) => Err(ProjectError::Operation {
            detail: format!("Workspace root does not exist: {shown}"),
        }),
        Ok(info) if !info.is_dir() => Err(ProjectError::Operation {
            detail: format!("Workspace root is not a directory: {shown}"),
        }),
        Ok(_) => Ok(shown),
    }
}

/// `normalizeTrackedFolders`: absolute paths only, never the project's own folder or one that
/// contains it, no duplicates by real path, at most the cap, and each newly added folder must be
/// a folder on this machine. The found repositories are merged back in afterwards.
fn normalize_tracked_folders(
    workspace_root: &str,
    folders: &[TrackedFolder],
    known: &[TrackedFolder],
) -> Result<Vec<TrackedFolder>, ProjectError> {
    let invalid = |detail: String| ProjectError::Invalid { detail };
    let root = Path::new(workspace_root);
    let real_root = real_path(root);
    let mut normalized: Vec<TrackedFolder> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for folder in folders.iter().filter(|folder| !folder.discovered) {
        if !Path::new(&folder.path).is_absolute() {
            return Err(invalid(format!(
                "Tracked folder '{}' must be an absolute path.",
                folder.path
            )));
        }
        let folder_path = super::paths::lexical(Path::new(&folder.path));
        let real = real_path(&folder_path);
        // Compared by what a symlink points at, so an alias cannot pass for another folder.
        if is_within_root(root, &folder_path) || is_within_root(&real_root, &real) {
            return Err(invalid(if folder_path == root || real == real_root {
                "The project's own folder is always part of it; track other folders.".to_owned()
            } else {
                format!(
                    "Tracked folder '{}' contains the project's own folder.",
                    display(&folder_path)
                )
            }));
        }
        if seen.contains(&real) {
            return Err(invalid(format!(
                "Tracked folder '{}' is listed twice.",
                display(&folder_path)
            )));
        }
        seen.push(real);
        normalized.push(TrackedFolder {
            path: display(&folder_path),
            name: folder.name.clone(),
            discovered: false,
        });
    }
    if normalized.len() > TRACKED_FOLDERS_MAX {
        return Err(invalid(format!(
            "A project tracks at most {TRACKED_FOLDERS_MAX} added folders; {} were given.",
            normalized.len()
        )));
    }
    // Only a folder being added has to be there: one already tracked may have gone missing since.
    for folder in &normalized {
        if known.iter().any(|existing| existing.path == folder.path) {
            continue;
        }
        if !std::fs::metadata(&folder.path).is_ok_and(|info| info.is_dir()) {
            return Err(invalid(format!(
                "'{}' is not a folder on this machine.",
                folder.path
            )));
        }
    }
    Ok(folders::merge(
        &folders::discover(workspace_root),
        &normalized,
    ))
}

fn active_owner(contents: &Contents, workspace_root: &str) -> Option<String> {
    contents
        .projects
        .iter()
        .find(|row| row.deleted_at.is_none() && row.workspace_root == workspace_root)
        .map(|row| row.project_id.clone())
}

/// Replays the stored receipt for `command_id`, or records `rejection` as the first outcome.
/// The first receipt determines the outcome, as the original's event sink does.
fn settle(
    contents: &mut Contents,
    command_id: &str,
    project_id: &str,
    command_type: &str,
    rejection: Option<Rejection>,
) -> Result<bool, ProjectError> {
    if let Some(receipt) = contents.receipts.get(command_id) {
        if receipt.project_id != project_id || receipt.command_type != command_type {
            return Err(ProjectError::Operation {
                detail: format!(
                    "Command {command_id} was already used by {} for {}.",
                    receipt.command_type, receipt.project_id
                ),
            });
        }
        return match receipt.rejection.clone() {
            None => Ok(false),
            Some(replayed) => Err(from_rejection(replayed)),
        };
    }
    contents.receipts.insert(
        command_id.to_owned(),
        Receipt {
            project_id: project_id.to_owned(),
            command_type: command_type.to_owned(),
            rejection: rejection.clone(),
        },
    );
    match rejection {
        None => Ok(true),
        Some(refused) => Err(from_rejection(refused)),
    }
}

fn from_rejection(rejection: Rejection) -> ProjectError {
    match rejection {
        Rejection::ProjectWorkspaceConflictError {
            conflicting_project_id,
            ..
        } => ProjectError::Conflict {
            conflicting_project_id,
        },
        Rejection::ProjectCommandMissingProjectError => ProjectError::NotFound,
        Rejection::ProjectCommandInvariantError { detail } => ProjectError::Invalid { detail },
    }
}

/// `ProjectService.create`: the catalog row, then the orchestration store's event and fold.
pub async fn create(
    state_dir: &Path,
    base: &Path,
    input: &CreateInput,
) -> Result<ProjectRow, ProjectError> {
    let row = create_in_catalog(state_dir, base, input).await?;
    projection::record_created(state_dir, input, &row)?;
    Ok(row)
}

async fn create_in_catalog(
    state_dir: &Path,
    base: &Path,
    input: &CreateInput,
) -> Result<ProjectRow, ProjectError> {
    let workspace_root = normalize_workspace_root(
        base,
        &input.workspace_root,
        input.create_workspace_root_if_missing,
    )?;
    if worktree_container::is_worktree_container(Path::new(&workspace_root)).await {
        return Err(ProjectError::Invalid {
            detail: format!(
                "{workspace_root} holds a repository's worktrees but is not a checkout itself. \
                 Add one of its worktrees as the project instead."
            ),
        });
    }
    let tracked = normalize_tracked_folders(
        &workspace_root,
        input.tracked_folders.as_deref().unwrap_or_default(),
        &[],
    )?;
    let _guard = lock_for(state_dir).lock().await;
    let mut contents = read_contents(state_dir);
    let existing = contents
        .projects
        .iter()
        .any(|row| row.project_id == input.project_id);
    let owner = active_owner(&contents, &workspace_root);
    let rejection = if existing {
        Some(Rejection::ProjectCommandInvariantError {
            detail: format!(
                "Project '{}' already exists and cannot be created twice.",
                input.project_id
            ),
        })
    } else {
        owner
            .filter(|owner| owner != &input.project_id)
            .map(
                |conflicting_project_id| Rejection::ProjectWorkspaceConflictError {
                    workspace_root: workspace_root.clone(),
                    conflicting_project_id,
                },
            )
    };
    let committed = match settle(
        &mut contents,
        &input.command_id,
        &input.project_id,
        "project.create",
        rejection,
    ) {
        Ok(committed) => committed,
        // The receipt is recorded whether or not the command was accepted.
        Err(refused) => {
            write_contents(state_dir, &contents)?;
            return Err(refused);
        }
    };
    if committed {
        let occurred_at = now_iso();
        contents.projects.push(ProjectRow {
            project_id: input.project_id.clone(),
            title: input.title.clone(),
            workspace_root,
            default_model_selection: input.default_model_selection.clone().flatten(),
            default_thread_env_mode: None,
            auto_pull: None,
            favicon_path: None,
            project_icon: None,
            scripts: input.scripts.clone().unwrap_or_default(),
            tracked_folders: tracked.iter().map(StoredFolder::from).collect(),
            pinned_at: None,
            archived_at: None,
            created_at: occurred_at.clone(),
            updated_at: occurred_at,
            deleted_at: None,
        });
    }
    write_contents(state_dir, &contents)?;
    read_committed(&contents, &input.project_id)
}

fn read_committed(contents: &Contents, project_id: &str) -> Result<ProjectRow, ProjectError> {
    contents
        .projects
        .iter()
        .find(|row| row.project_id == project_id)
        .cloned()
        .ok_or_else(|| ProjectError::Operation {
            detail: "The accepted project command did not produce a project row.".to_owned(),
        })
}

/// `ProjectService.update`: the catalog row, then the orchestration store's event and fold.
pub async fn update(
    state_dir: &Path,
    base: &Path,
    input: &UpdateInput,
) -> Result<ProjectRow, ProjectError> {
    let row = update_in_catalog(state_dir, base, input).await?;
    projection::record_updated(state_dir, input, &row)?;
    Ok(row)
}

async fn update_in_catalog(
    state_dir: &Path,
    base: &Path,
    input: &UpdateInput,
) -> Result<ProjectRow, ProjectError> {
    let previous = {
        let _guard = lock_for(state_dir).lock().await;
        read_contents(state_dir)
            .projects
            .into_iter()
            .find(|row| row.project_id == input.project_id)
    };
    let Some(previous) = previous else {
        return Err(ProjectError::NotFound);
    };
    let workspace_root = match input.workspace_root.as_deref() {
        None => previous.workspace_root.clone(),
        Some(requested) => normalize_workspace_root(base, requested, false)?,
    };
    if workspace_root != previous.workspace_root
        && worktree_container::is_worktree_container(Path::new(&workspace_root)).await
    {
        return Err(ProjectError::Invalid {
            detail: format!(
                "{workspace_root} holds a repository's worktrees but is not a checkout itself. \
                 Add one of its worktrees as the project instead."
            ),
        });
    }
    if let Some(scripts) = input.scripts.as_deref() {
        // Allow editing or removing persisted invalid script ids, while rejecting new invalid ids.
        let known: Vec<&str> = previous
            .scripts
            .iter()
            .filter_map(|script| script.get("id").and_then(Value::as_str))
            .collect();
        for script in scripts {
            let id = script.get("id").and_then(Value::as_str).unwrap_or_default();
            if !known.contains(&id) && !is_script_id(id) {
                return Err(ProjectError::Invalid {
                    detail: format!(
                        "Script IDs must be 1-{SCRIPT_ID_MAX} lowercase letters, digits or hyphens, \
                         starting with a letter or digit (got {} characters).",
                        id.chars().count()
                    ),
                });
            }
        }
    }
    if let Some(Some(icon)) = input.project_icon.as_ref()
        && icon.get("kind").and_then(Value::as_str) == Some("monogram")
    {
        let text = icon.get("text").and_then(Value::as_str).unwrap_or_default();
        // The original counts graphemes; characters are the closest bound available here.
        if text.chars().count() > 2 {
            return Err(ProjectError::Invalid {
                detail: "Project monograms must contain at most two characters.".to_owned(),
            });
        }
    }
    let current_tracked: Vec<TrackedFolder> = previous
        .tracked_folders
        .iter()
        .map(TrackedFolder::from)
        .collect();
    let untracked: Vec<PathBuf> = input
        .untrack_folders
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|entry| super::paths::lexical(Path::new(entry)))
        .collect();
    let tracking = input.track_folders.as_deref().unwrap_or_default();
    let folders_change = input.tracked_folders.is_some()
        || !untracked.is_empty()
        || !tracking.is_empty()
        || workspace_root != previous.workspace_root;
    let tracked = if folders_change {
        let listed = input
            .tracked_folders
            .clone()
            .unwrap_or_else(|| current_tracked.clone());
        let kept: Vec<TrackedFolder> = listed
            .into_iter()
            .filter(|folder| {
                !folder.discovered
                    && !untracked.contains(&super::paths::lexical(Path::new(&folder.path)))
            })
            .collect();
        let added: Vec<TrackedFolder> = kept
            .iter()
            .cloned()
            .chain(
                tracking
                    .iter()
                    .filter(|folder| {
                        !kept.iter().any(|entry| {
                            super::paths::lexical(Path::new(&entry.path))
                                == super::paths::lexical(Path::new(&folder.path))
                        })
                    })
                    .cloned(),
            )
            .collect();
        Some(normalize_tracked_folders(
            &workspace_root,
            &added,
            &current_tracked,
        )?)
    } else {
        None
    };
    let _guard = lock_for(state_dir).lock().await;
    let mut contents = read_contents(state_dir);
    let active = contents
        .projects
        .iter()
        .any(|row| row.project_id == input.project_id && row.deleted_at.is_none());
    let rejection = if !active {
        Some(Rejection::ProjectCommandMissingProjectError)
    } else if workspace_root != previous.workspace_root {
        active_owner(&contents, &workspace_root)
            .filter(|owner| owner != &input.project_id)
            .map(
                |conflicting_project_id| Rejection::ProjectWorkspaceConflictError {
                    workspace_root: workspace_root.clone(),
                    conflicting_project_id,
                },
            )
    } else {
        None
    };
    let committed = match settle(
        &mut contents,
        &input.command_id,
        &input.project_id,
        "project.meta.update",
        rejection,
    ) {
        Ok(committed) => committed,
        Err(refused) => {
            write_contents(state_dir, &contents)?;
            return Err(refused);
        }
    };
    if committed {
        let occurred_at = now_iso();
        let row = contents
            .projects
            .iter_mut()
            .find(|row| row.project_id == input.project_id)
            .ok_or(ProjectError::NotFound)?;
        if let Some(title) = input.title.clone() {
            row.title = title;
        }
        row.workspace_root = workspace_root;
        if let Some(selection) = input.default_model_selection.clone() {
            row.default_model_selection = selection;
        }
        if let Some(mode) = input.default_thread_env_mode.clone() {
            row.default_thread_env_mode = mode;
        }
        if let Some(auto_pull) = input.auto_pull {
            row.auto_pull = Some(auto_pull);
        }
        if let Some(favicon) = input.favicon_path.clone() {
            row.favicon_path = favicon;
        }
        if let Some(icon) = input.project_icon.clone() {
            row.project_icon = icon;
        }
        if let Some(scripts) = input.scripts.clone() {
            row.scripts = scripts;
        }
        if let Some(tracked) = tracked {
            row.tracked_folders = tracked.iter().map(StoredFolder::from).collect();
        }
        // Repeating a pin or archive keeps the original time.
        if let Some(pinned) = input.pinned {
            row.pinned_at =
                pinned.then(|| row.pinned_at.clone().unwrap_or_else(|| occurred_at.clone()));
        }
        if let Some(archived) = input.archived {
            row.archived_at = archived.then(|| {
                row.archived_at
                    .clone()
                    .unwrap_or_else(|| occurred_at.clone())
            });
        }
        row.updated_at = occurred_at;
    }
    write_contents(state_dir, &contents)?;
    read_committed(&contents, &input.project_id)
}

const SCRIPT_ID_MAX: usize = 48;

/// What `isScriptRunCommand` accepts for a new script: `[a-z0-9][a-z0-9-]*`, within the cap.
fn is_script_id(id: &str) -> bool {
    let mut letters = id.chars();
    let Some(first) = letters.next() else {
        return false;
    };
    id.len() <= SCRIPT_ID_MAX
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && letters.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// `ProjectService.delete`: the first delete of a project removes its threads when `force` is set
/// (`deleteChildThreads`) and refuses with `ProjectNotEmptyError` when it is not; the catalog row
/// and the orchestration store's event follow.
pub async fn delete(
    state_dir: &Path,
    command_id: &str,
    project_id: &str,
    force: bool,
) -> Result<ProjectRow, ProjectError> {
    let first_delete = get(state_dir, project_id)
        .await
        .is_some_and(|row| row.deleted_at.is_none());
    if first_delete {
        delete_child_threads(state_dir, command_id, project_id, force).await?;
    }
    let row = delete_in_catalog(state_dir, command_id, project_id).await?;
    projection::record_deleted(state_dir, command_id, &row)?;
    Ok(row)
}

async fn delete_child_threads(
    state_dir: &Path,
    command_id: &str,
    project_id: &str,
    force: bool,
) -> Result<(), ProjectError> {
    let threads = projection::live_threads(state_dir, project_id)?;
    if threads.is_empty() {
        return Ok(());
    }
    if !force {
        return Err(ProjectError::NotEmpty {
            project_id: project_id.to_owned(),
        });
    }
    projection::delete_threads(state_dir, command_id, &threads).await
}

async fn delete_in_catalog(
    state_dir: &Path,
    command_id: &str,
    project_id: &str,
) -> Result<ProjectRow, ProjectError> {
    let _guard = lock_for(state_dir).lock().await;
    let mut contents = read_contents(state_dir);
    let Some(existing) = contents
        .projects
        .iter()
        .find(|row| row.project_id == project_id)
        .cloned()
    else {
        return Err(ProjectError::NotFound);
    };
    let rejection = existing
        .deleted_at
        .is_some()
        .then_some(Rejection::ProjectCommandMissingProjectError);
    let committed = match settle(
        &mut contents,
        command_id,
        project_id,
        "project.delete",
        rejection,
    ) {
        Ok(committed) => committed,
        Err(refused) => {
            write_contents(state_dir, &contents)?;
            return Err(refused);
        }
    };
    if committed {
        let occurred_at = now_iso();
        if let Some(row) = contents
            .projects
            .iter_mut()
            .find(|row| row.project_id == project_id)
        {
            row.deleted_at = Some(occurred_at);
        }
    }
    write_contents(state_dir, &contents)?;
    read_committed(&contents, project_id)
}

#[cfg(all(test, target_os = "linux"))]
mod thread_project_guard_tests {
    use super::*;

    #[tokio::test]
    async fn http_thread_read_holds_active_owner_and_refuses_catalog_replacement() {
        let state = tempfile::tempdir().unwrap();
        let state = state.path().canonicalize().unwrap();
        let project = state.join("p");
        std::fs::create_dir(&project).unwrap();
        let mut catalog = Contents {
            projects: vec![ProjectRow {
                project_id: "owned".into(),
                workspace_root: project.to_str().unwrap().into(),
                ..ProjectRow::default()
            }],
            ..Contents::default()
        };
        write_contents(&state, &catalog).unwrap();

        let writer = lock_for(&state);
        let pending = writer.lock().await;
        assert_eq!(
            inspect_active_thread_project(&state, &project, |_| panic!("locked")).await,
            Err::<(), _>(HttpThreadProjectError::Unavailable),
        );
        drop(pending);
        assert_eq!(
            inspect_active_thread_project(&state, &project, move |id| {
                assert!(writer.try_lock().is_err());
                id
            })
            .await
            .unwrap(),
            "owned",
        );

        catalog.projects[0].deleted_at = Some("2026-12-09T00:00:00Z".into());
        let writer_path = state.clone();
        assert_eq!(
            inspect_active_thread_project(&state, &project, move |id| {
                // Simulate a separate process replacing the catalog on disk.
                // The normal in-process writer cannot enter this callback.
                write_contents(&writer_path, &catalog).unwrap();
                id
            })
            .await,
            Err(HttpThreadProjectError::Unavailable),
        );
        assert_eq!(
            inspect_active_thread_project(&state, &project, |_| panic!("tombstone")).await,
            Err::<(), _>(HttpThreadProjectError::Missing),
        );
    }

    #[tokio::test]
    async fn http_thread_read_refuses_symlink_and_ambiguous_owner() {
        let state = tempfile::tempdir().unwrap();
        let state = state.path().canonicalize().unwrap();
        let project = state.join("p");
        std::fs::create_dir(&project).unwrap();
        write_contents(
            &state,
            &Contents {
                projects: ["one", "two"]
                    .into_iter()
                    .map(|id| ProjectRow {
                        project_id: id.into(),
                        workspace_root: project.to_str().unwrap().into(),
                        ..ProjectRow::default()
                    })
                    .collect(),
                ..Contents::default()
            },
        )
        .unwrap();
        assert_eq!(
            inspect_active_thread_project(&state, &project, |_| panic!("ambiguous")).await,
            Err::<(), _>(HttpThreadProjectError::Unavailable),
        );
        let catalog = store_file(&state);
        let moved = state.join("unrelated.json");
        std::fs::rename(&catalog, &moved).unwrap();
        std::os::unix::fs::symlink(moved, catalog).unwrap();
        assert_eq!(
            inspect_active_thread_project(&state, &project, |_| panic!("symlink")).await,
            Err::<(), _>(HttpThreadProjectError::Unavailable),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_ids_must_start_with_a_letter_or_digit() {
        assert!(is_script_id("build-2"));
        assert!(is_script_id("2build"));
        assert!(!is_script_id("-build"));
        assert!(!is_script_id("Build"));
        assert!(!is_script_id(""));
        assert!(!is_script_id(&"a".repeat(49)));
    }

    #[test]
    fn mutation_messages_only_speak_for_refusals() {
        assert_eq!(
            ProjectError::Invalid {
                detail: "no".to_owned()
            }
            .mutation_message(),
            "no"
        );
        assert_eq!(
            ProjectError::Operation {
                detail: "disk".to_owned()
            }
            .mutation_message(),
            "Failed to mutate project."
        );
        assert_eq!(
            ProjectError::Operation {
                detail: "disk".to_owned()
            }
            .detail(),
            Some("disk")
        );
        assert_eq!(
            ProjectError::Conflict {
                conflicting_project_id: "other".to_owned()
            }
            .mutation_message(),
            "Failed to mutate project."
        );
    }
}
