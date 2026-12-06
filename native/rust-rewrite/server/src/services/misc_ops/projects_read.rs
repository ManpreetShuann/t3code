//! The projects the scan needs, read-only.
//!
//! The original asks `ProjectStoreV2.listShells()`, which reads the
//! orchestration database. The projects this server keeps are the rows the
//! workspace family folds into `<state_dir>/workspace/projects.json`, so the
//! scan reads that file and takes only each live row's id and workspace root.
//! Nothing here writes: `agentSessions.scan` and `.import` only match a
//! candidate against the projects that already exist.

use std::{fs, path::Path};

use serde_json::Value;

pub struct Project {
    pub project_id: String,
    pub workspace_root: String,
}

/// Every project that has not been deleted, in file order. An unreadable file
/// reads as no projects, as a scan on a server with none does.
pub fn list(state_dir: &Path) -> Vec<Project> {
    let path = state_dir.join("workspace").join("projects.json");
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let rows = value
        .get("projects")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    rows.into_iter()
        .flatten()
        .filter(|row| row.get("deletedAt").is_none_or(Value::is_null))
        .filter_map(|row| {
            let project_id = row.get("projectId").and_then(Value::as_str)?;
            let workspace_root = row.get("workspaceRoot").and_then(Value::as_str)?;
            (!project_id.is_empty() && !workspace_root.is_empty()).then(|| Project {
                project_id: project_id.to_owned(),
                workspace_root: workspace_root.to_owned(),
            })
        })
        .collect()
}
