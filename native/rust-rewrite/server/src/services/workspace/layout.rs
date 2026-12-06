//! `workspace.layoutCommands`, `workspace.approveLayoutCommands` and `workspace.taskFolder`.
//!
//! An approval lets the server run a project's own shell command, so it is recorded by the hash
//! of the exact text: one changed character asks again. The two small tables the original keeps
//! in SQL live here as JSON files under `<state_dir>/workspace/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::paths::{display, lexical, real_location};
use super::t3file;

#[derive(Default, Deserialize, Serialize)]
struct Approvals {
    /// `<projectId>\u{1f}<kind>` to the approved text's hash, as the original's composite key.
    #[serde(default)]
    approved: BTreeMap<String, String>,
}

fn approvals_file(state_dir: &Path) -> PathBuf {
    state_dir.join("workspace").join("layout-approvals.json")
}

fn read_approvals(state_dir: &Path) -> Approvals {
    std::fs::read_to_string(approvals_file(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// `commandHash`: what an approval is of, so a file that changed since is not approved unseen.
pub fn command_hash(command: &str) -> String {
    hex::encode(Sha256::digest(command.as_bytes()))
}

fn key(project_id: &str, kind: &str) -> String {
    format!("{project_id}\u{1f}{kind}")
}

/// `LayoutCommandApprovals.isApproved`.
pub fn is_approved(state_dir: &Path, project_id: &str, kind: &str, command: &str) -> bool {
    read_approvals(state_dir)
        .approved
        .get(&key(project_id, kind))
        .is_some_and(|stored| *stored == command_hash(command))
}

/// `LayoutCommandApprovalWrites.set`: records the text the person was shown, or withdraws the
/// approval when `command` is null.
pub fn set_approval(
    state_dir: &Path,
    project_id: &str,
    kind: &str,
    command: Option<&str>,
) -> Result<(), String> {
    let mut approvals = read_approvals(state_dir);
    match command {
        None => {
            approvals.approved.remove(&key(project_id, kind));
        }
        Some(text) => {
            approvals
                .approved
                .insert(key(project_id, kind), command_hash(text));
        }
    }
    let file = approvals_file(state_dir);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create {}: {error}", display(parent)))?;
    }
    let text = serde_json::to_string_pretty(&approvals)
        .map_err(|error| format!("Could not serialize the approvals: {error}"))?;
    let temporary = file.with_extension("json.tmp");
    std::fs::write(&temporary, text + "\n")
        .map_err(|error| format!("Could not write the approvals: {error}"))?;
    std::fs::rename(&temporary, &file)
        .map_err(|error| format!("Could not replace the approvals: {error}"))
}

/// `TaskFolders.layoutCommands`: the project's commands as its `t3.json` holds them now, each
/// with whether a person has approved that exact text. Empty for a project that declares none.
pub fn layout_commands(state_dir: &Path, project_id: &str, project_root: &str) -> Vec<Value> {
    let Some(layout) =
        t3file::read(&lexical(Path::new(project_root))).and_then(|file| file.worktree_layout)
    else {
        return Vec::new();
    };
    [("create", Some(layout.create)), ("remove", layout.remove)]
        .into_iter()
        .filter_map(|(kind, command)| {
            let command = command?;
            Some(json!({
                "kind": kind,
                "approved": is_approved(state_dir, project_id, kind, &command),
                "command": command,
            }))
        })
        .collect()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFolderRow {
    pub root: String,
    pub project_id: String,
    pub project_root: String,
    pub anchor: String,
    pub project_path: String,
    pub project_is_worktree: bool,
    #[serde(default)]
    pub repositories: Vec<TaskFolderRepository>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFolderRepository {
    pub repository_path: String,
    pub worktree_path: String,
    pub name: String,
}

#[derive(Default, Deserialize, Serialize)]
struct TaskFolders {
    #[serde(default)]
    folders: Vec<TaskFolderRow>,
}

fn task_folders_file(state_dir: &Path) -> PathBuf {
    state_dir.join("workspace").join("task-folders.json")
}

/// Every path from `target` up to the filesystem root, as the original's `ancestors` builds them.
fn ancestors(target: &Path) -> Vec<PathBuf> {
    let mut out = vec![target.to_path_buf()];
    while let Some(parent) = out.last().and_then(|last| last.parent()) {
        if Some(parent) == out.last().map(PathBuf::as_path) {
            break;
        }
        out.push(parent.to_path_buf());
    }
    out
}

/// `TaskFolderStore.findContaining`: the task folder that is, or contains, `target`. Both
/// spellings are matched on both sides, since a folder reached through a symlink is stored as
/// named and as resolved and a caller may hold either. The longest root wins.
pub fn find_containing(state_dir: &Path, target: &str) -> Option<TaskFolderRow> {
    let target = Path::new(target);
    if !target.is_absolute() {
        return None;
    }
    let named = lexical(target);
    let mut candidates: Vec<String> = ancestors(&named)
        .into_iter()
        .chain(ancestors(&real_location(&named)))
        .map(|path| display(&path))
        .collect();
    candidates.dedup();
    let folders = std::fs::read_to_string(task_folders_file(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<TaskFolders>(&text).ok())
        .unwrap_or_default()
        .folders;
    folders
        .into_iter()
        .filter(|row| {
            let real = display(&real_location(Path::new(&row.root)));
            candidates.contains(&row.root) || candidates.contains(&real)
        })
        .max_by_key(|row| row.root.len())
}

/// A task folder as `WorkspaceTaskFolderResult` carries it.
pub fn to_task_folder(row: &TaskFolderRow) -> Value {
    json!({
        "root": row.root,
        "projectId": row.project_id,
        "projectRoot": row.project_root,
        "anchor": row.anchor,
        "projectPath": row.project_path,
        "projectIsWorktree": row.project_is_worktree,
        "repositories": row.repositories.iter().map(|repository| json!({
            "repositoryPath": repository.repository_path,
            "worktreePath": repository.worktree_path,
            "name": repository.name,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashing_distinguishes_one_changed_character() {
        assert_ne!(command_hash("make tree"), command_hash("make tree "));
        assert_eq!(command_hash(""), command_hash(""));
    }

    #[test]
    fn ancestors_reach_the_filesystem_root() {
        let found = ancestors(Path::new("/a/b/c"));
        assert_eq!(
            found,
            vec![
                PathBuf::from("/a/b/c"),
                PathBuf::from("/a/b"),
                PathBuf::from("/a"),
                PathBuf::from("/")
            ]
        );
    }

    #[test]
    fn a_relative_target_finds_nothing() {
        let root = tempfile::tempdir().expect("temp dir");
        assert!(find_containing(root.path(), "relative/path").is_none());
    }
}
