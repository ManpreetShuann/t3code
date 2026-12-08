//! Read-only subset of the pinned original ProjectSnapshot contract for one
//! explicitly owned scratch project. No scanning, enrichment or mutation.

#[cfg(unix)]
use rusqlite::Connection;
use rusqlite::params;
use serde::Serialize;

use super::{bound_acp_owned_store::BoundAcpOwnedStore, ids::Timestamp};
use crate::services::orchestration::db::{StoreError, Stored};

#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundAcpOriginalProjectSnapshot {
    projects: [OriginalProject; 1],
    updated_at: Timestamp,
}

#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginalProject {
    id: String,
    title: String,
    workspace_root: String,
    default_model_selection: Option<()>,
    default_thread_env_mode: Option<()>,
    auto_pull: bool,
    scripts: [(); 0],
    tracked_folders: [(); 0],
    pinned_at: Option<()>,
    archived_at: Option<()>,
    created_at: String,
    updated_at: String,
    deleted_at: Option<()>,
}

/// Match the bound project, thread, provider instance, and exact private cwd in
/// one statement. This deliberately refuses unimplemented nonempty metadata
/// rather than return an inaccurate empty representation.
pub fn read_bound_acp_original_projects(
    owner: &BoundAcpOwnedStore,
) -> Stored<BoundAcpOriginalProjectSnapshot> {
    let cwd = owner.cwd().to_str().ok_or_else(unavailable)?;
    let (title, workspace_root, created_at, updated_at): (String, String, String, String) = owner
        .store()
        .connection()
        .query_row(
            "SELECT p.title, p.workspace_root, p.created_at, p.updated_at
                 FROM projection_projects AS p
                 JOIN orchestration_v2_projection_threads AS t ON t.project_id=p.project_id
                 WHERE p.project_id=?1 AND t.thread_id=?2 AND t.provider_instance_id=?3
                   AND p.workspace_root=?4
                   AND p.archived_at IS NULL AND p.deleted_at IS NULL AND p.pinned_at IS NULL
                   AND t.archived_at IS NULL AND t.deleted_at IS NULL
                   AND p.default_model_selection_json IS NULL AND p.default_thread_env_mode IS NULL
                   AND p.project_icon_json IS NULL AND p.favicon_path IS NULL
                   AND p.scripts_json='[]' AND p.tracked_folders_json='[]' AND p.auto_pull=0
                   AND octet_length(p.title) BETWEEN 1 AND 256
                   AND octet_length(p.created_at)=24 AND octet_length(p.updated_at)=24",
            params![
                owner.project().as_str(),
                owner.thread().as_str(),
                owner.instance().as_str(),
                cwd
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|_| unavailable())?;
    project_snapshot(
        owner.project().as_str(),
        title,
        workspace_root,
        created_at,
        updated_at,
    )
}

/// The caller provides the dormant owner’s already verified project and cwd
/// and borrows its transaction. That owner legitimately has no thread yet.
#[cfg(unix)]
pub(super) fn read_dormant_original_project(
    db: &Connection,
    project: &str,
    cwd: &str,
) -> Stored<BoundAcpOriginalProjectSnapshot> {
    let (title, workspace_root, created_at, updated_at) = db
        .query_row(
            "SELECT title, workspace_root, created_at, updated_at
         FROM projection_projects WHERE project_id=?1 AND workspace_root=?2
           AND archived_at IS NULL AND deleted_at IS NULL AND pinned_at IS NULL
           AND default_model_selection_json IS NULL AND default_thread_env_mode IS NULL
           AND project_icon_json IS NULL AND favicon_path IS NULL
           AND scripts_json='[]' AND tracked_folders_json='[]' AND auto_pull=0
           AND octet_length(title) BETWEEN 1 AND 256
           AND octet_length(created_at)=24 AND octet_length(updated_at)=24",
            params![project, cwd],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|_| unavailable())?;
    project_snapshot(project, title, workspace_root, created_at, updated_at)
}

#[cfg(unix)]
impl BoundAcpOriginalProjectSnapshot {
    pub(crate) fn project_id(&self) -> &str {
        &self.projects[0].id
    }
}

fn project_snapshot(
    project: &str,
    title: String,
    workspace_root: String,
    created_at: String,
    updated_at: String,
) -> Stored<BoundAcpOriginalProjectSnapshot> {
    let created = canonical_time(&created_at).ok_or_else(unavailable)?;
    let updated = canonical_time(&updated_at).ok_or_else(unavailable)?;
    if updated < created || title.trim() != title || title.chars().any(char::is_control) {
        return Err(unavailable());
    }
    Ok(BoundAcpOriginalProjectSnapshot {
        projects: [OriginalProject {
            id: project.to_owned(),
            title,
            workspace_root,
            default_model_selection: None,
            default_thread_env_mode: None,
            auto_pull: false,
            scripts: [],
            tracked_folders: [],
            pinned_at: None,
            archived_at: None,
            created_at,
            updated_at,
            deleted_at: None,
        }],
        updated_at: Timestamp::now(),
    })
}

fn canonical_time(value: &str) -> Option<jiff::Timestamp> {
    let at = value.parse::<jiff::Timestamp>().ok()?;
    (at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value).then_some(at)
}

fn unavailable() -> StoreError {
    StoreError("ACP scratch project snapshot unavailable".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::services::orch_engine::ids::ProviderInstanceId;
    use serde_json::json;

    #[test]
    fn exact_private_project_only_and_no_fabricated_metadata() {
        let created = "2026-12-07T19:00:00.000Z";
        let owner =
            BoundAcpOwnedStore::new(ProviderInstanceId::new("acp-test"), Timestamp::new(created))
                .unwrap();
        let db = owner.store().connection();
        db.execute(
            "INSERT INTO projection_projects
                (project_id,title,workspace_root,scripts_json,created_at,updated_at)
             VALUES ('unrelated','Private other project','/not-this-scratch','[]',?1,?1)",
            [created],
        )
        .unwrap();
        let snapshot =
            serde_json::to_value(read_bound_acp_original_projects(&owner).unwrap()).unwrap();
        assert!(canonical_time(snapshot["updatedAt"].as_str().unwrap()).is_some());
        assert_eq!(
            snapshot["projects"],
            json!([{
                "id": owner.project().as_str(),
                "title": "ACP scratch project",
                "workspaceRoot": owner.cwd(),
                "defaultModelSelection": null,
                "defaultThreadEnvMode": null,
                "autoPull": false,
                "scripts": [],
                "trackedFolders": [],
                "pinnedAt": null,
                "archivedAt": null,
                "createdAt": created,
                "updatedAt": created,
                "deletedAt": null
            }])
        );

        let tx = db.unchecked_transaction().unwrap();
        tx.execute(
            "UPDATE projection_projects SET scripts_json='[{}]' WHERE project_id=?1",
            [owner.project().as_str()],
        )
        .unwrap();
        assert!(read_bound_acp_original_projects(&owner).is_err());
        tx.rollback().unwrap();
        db.execute(
            "UPDATE projection_projects SET workspace_root='/not-this-scratch' WHERE project_id=?1",
            [owner.project().as_str()],
        )
        .unwrap();
        assert!(read_bound_acp_original_projects(&owner).is_err());
    }
}
