//! Point-in-time bounded snapshot before the first Send on the exact generated
//! Event Shell. No provider calls, writes, cursor, or inferred history.

use std::path::Path;

use rusqlite::params;
use serde_json::{Value, json};

use super::{BoundAcpStart, EventShellGenesis, Store, Stored, refused};
use crate::services::orch_engine::dormant_shell_snapshot::require_pristine_surfaces;

impl EventShellGenesis {
    /// Only the sealed generated owner can supply the source store/root and
    /// binding. This is a complete empty history only if the verified birth
    /// row, both receipts, exact projection, and all work surfaces agree.
    pub(in crate::services::orch_engine) fn read_pristine_bounded(
        store: &Store,
        root: &Path,
        binding: &BoundAcpStart,
    ) -> Stored<Value> {
        let (_, response) =
            Self::capture_in_snapshot(store, root, binding, |tx, [project, birth], rename| {
                require_pristine_surfaces(tx)?;
                // Recheck the exact active project in this same transaction, even
                // when there was no optional title update to verify its projection.
                let creation: Value =
                    serde_json::from_str(&project.payload).map_err(|_| refused())?;
                let title = match rename {
                    Some(update) => update.title.as_str(),
                    None => creation["title"].as_str().ok_or_else(refused)?,
                };
                let updated_at = rename.map_or(project.at.as_str(), |update| &update.updated_at);
                let exact: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projection_projects
                  WHERE project_id=?1 AND workspace_root=?2 AND title=?3
                    AND created_at=?4 AND updated_at=?5 AND archived_at IS NULL
                    AND deleted_at IS NULL AND pinned_at IS NULL AND has_custom_title=?6
                    AND default_model_selection_json IS NULL AND default_thread_env_mode IS NULL
                    AND favicon_path IS NULL AND project_icon_json IS NULL AND auto_pull=0
                    AND scripts_json='[]' AND tracked_folders_json='[]')",
                    params![
                        binding.project().as_str(),
                        binding.cwd(),
                        title,
                        project.at,
                        updated_at,
                        rename.is_some(),
                    ],
                    |row| row.get(0),
                )?;
                if !exact {
                    return Err(refused());
                }
                let mut thread: Value =
                    serde_json::from_str(&birth.payload).map_err(|_| refused())?;
                let fields = thread.as_object_mut().ok_or_else(refused)?;
                let updated_at = fields
                    .get("updatedAt")
                    .filter(|at| at.as_str() == Some(birth.at.as_str()))
                    .cloned()
                    .ok_or_else(refused)?;
                // Internal state, not part of the pinned original AppThread DTO.
                fields.remove("snoozedAt");
                Ok(json!({
                    "snapshotSequence": birth.sequence,
                    "projection": {
                        "thread": thread,
                        "runs": [], "attempts": [], "nodes": [], "subagents": [],
                        "providerSessions": [], "providerThreads": [], "providerTurns": [],
                        "runtimeRequests": [], "messages": [], "plans": [], "turnItems": [],
                        "checkpointScopes": [], "checkpoints": [], "contextHandoffs": [],
                        "contextTransfers": [], "visibleTurnItems": [],
                        "updatedAt": updated_at
                    },
                    "historyCursor": null,
                    "hasMoreHistory": false,
                    "latestLocalTurnOrdinal": null
                }))
            })?;
        Ok(response)
    }
}
