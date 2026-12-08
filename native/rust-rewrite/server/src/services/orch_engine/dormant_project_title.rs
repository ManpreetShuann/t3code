//! One title-only project update for the exact generated SQLite owner.
//! Immutable genesis, one mutation and matched receipt authorize the projection.
use rusqlite::{OptionalExtension, Transaction};

use super::{
    Aggregate, CommandId, DormantShellOwner, EventStore, IdAllocator, PROJECT_TITLE, ProjectEvent,
    ProjectId, ReceiptStore, Stored, TransactionBehavior, accepted, canonical_stamp,
    canonical_uuid, json, params, plain_title, read_verified_dormant_shell, refused, safe_sequence,
    timestamp,
};

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct EmptyProjectTitleUpdate {
    pub(crate) sequence: u64,
    pub(crate) project: serde_json::Value,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::services::orch_engine) struct VerifiedProjectTitleUpdate {
    pub(in crate::services::orch_engine) sequence: u64,
    pub(in crate::services::orch_engine) title: String,
    pub(in crate::services::orch_engine) updated_at: String,
    pub(in crate::services::orch_engine) command_id: String,
    pub(in crate::services::orch_engine) created_at: String,
}

const UPDATE: &str = "project.meta.update";
const UPDATED: &str = "project.meta-updated";

/// None means no rename; the caller still proves its own genesis or tombstone.
/// A renamed row is only usable if its current identity, metadata and title
/// match the admitted project, immutable genesis, update event and receipts.
pub(in crate::services::orch_engine) fn verified_project_title_update(
    tx: &Transaction<'_>,
    project: &str,
    workspace_root: &str,
    genesis_command: &str,
) -> Stored<Option<VerifiedProjectTitleUpdate>> {
    let (kind, custom): (Option<String>, i64) = tx.query_row(
        "SELECT (SELECT event_type FROM orchestration_events
                 WHERE aggregate_kind='project' AND stream_id=?1 AND stream_version=1),
                p.has_custom_title
         FROM projection_projects p WHERE p.project_id=?1",
        [project],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if custom == 0 && matches!(kind.as_deref(), None | Some("project.deleted")) {
        return Ok(None);
    }
    if custom != 1 || kind.as_deref() != Some(UPDATED) {
        return Err(refused());
    }
    type TitleFacts = (i64, String, String, String, String, String, String);
    let (sequence, command_id, title, created_at, updated_at, creation, update): TitleFacts = tx
        .query_row(
            "SELECT u.sequence,u.command_id,p.title,p.created_at,p.updated_at,
                    c.payload_json,u.payload_json
             FROM projection_projects p
             JOIN orchestration_command_receipts r ON r.command_id=?3
             JOIN orchestration_events c ON c.sequence=r.result_sequence
             JOIN orchestration_events u ON u.aggregate_kind='project'
               AND u.stream_id=p.project_id AND u.stream_version=1
             JOIN orchestration_command_receipts s ON s.command_id=u.command_id
             WHERE p.project_id=?1 AND p.workspace_root=?2
               AND p.archived_at IS NULL AND p.deleted_at IS NULL AND p.pinned_at IS NULL
               AND p.project_icon_json IS NULL AND p.favicon_path IS NULL
               AND p.default_model_selection_json IS NULL AND p.default_thread_env_mode IS NULL
               AND p.auto_pull=0 AND p.has_custom_title=1
               AND p.scripts_json='[]' AND p.tracked_folders_json='[]'
               AND p.created_at<=p.updated_at
               AND r.aggregate_kind='project' AND r.aggregate_id=?1
               AND r.command_type='project.create' AND r.status='accepted'
               AND r.error IS NULL AND r.accepted_at=p.created_at
               AND c.aggregate_kind='project' AND c.stream_id=?1 AND c.stream_version=0
               AND c.event_type='project.created' AND c.command_id=?3 AND c.correlation_id=?3
               AND c.causation_event_id IS NULL AND c.actor_kind='server'
               AND c.application_event_version=2 AND c.occurred_at=p.created_at
               AND c.metadata_json='{}' AND c.sequence>0 AND c.sequence<u.sequence
               AND u.event_type=?4 AND u.command_id=u.correlation_id
               AND u.causation_event_id IS NULL AND u.actor_kind='client'
               AND u.application_event_version=2 AND u.occurred_at=p.updated_at
               AND u.metadata_json='{}'
               AND s.aggregate_kind='project' AND s.aggregate_id=?1 AND s.command_type=?5
               AND s.status='accepted' AND s.error IS NULL AND s.accepted_at=p.updated_at
               AND s.result_sequence=u.sequence
               AND octet_length(p.title) BETWEEN 1 AND 160
               AND octet_length(c.payload_json)<=8192 AND octet_length(u.payload_json)<=8192
               AND (SELECT count(*) FROM projection_projects)=1
               AND (SELECT count(*) FROM orchestration_events WHERE aggregate_kind='project')=2
               AND (SELECT count(*) FROM orchestration_command_receipts
                     WHERE aggregate_kind='project')=2",
            params![project, workspace_root, genesis_command, UPDATED, UPDATE],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(refused)?;
    let exact_creation = json!({
        "projectId": project, "title": PROJECT_TITLE, "workspaceRoot": workspace_root,
        "defaultModelSelection": null, "faviconPath": null, "projectIcon": null,
        "scripts": [], "createdAt": created_at, "updatedAt": created_at
    }).to_string();
    let exact_update = json!({"projectId":project,"title":title,"updatedAt":updated_at}).to_string();
    if !canonical_uuid(&command_id)
        || [project, genesis_command].contains(&command_id.as_str())
        || !plain_title(&title)
        || title == PROJECT_TITLE
        || !canonical_stamp(&created_at)
        || !canonical_stamp(&updated_at)
        || creation != exact_creation
        || update != exact_update
    {
        return Err(refused());
    }
    Ok(Some(VerifiedProjectTitleUpdate {
        sequence: safe_sequence(sequence)?,
        title,
        updated_at,
        command_id,
        created_at,
    }))
}

impl DormantShellOwner {
    /// Authorizes a single generated empty-project rename. A settled replay
    /// is read-only and remains valid after intervening owned thread activity.
    pub(crate) fn dispatch_empty_project_title_update(
        &self,
        project: &ProjectId,
        command: &CommandId,
        title: &str,
    ) -> Stored<EmptyProjectTitleUpdate> {
        if project != &self.project
            || [
                project.as_str(),
                self.project_command.as_str(),
                self.instance.as_str(),
            ]
            .contains(&command.as_str())
            || !canonical_uuid(command.as_str())
            || !plain_title(title)
            || title == PROJECT_TITLE
        {
            return Err(refused());
        }
        let store = self.store.lock().map_err(|_| refused())?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
        let id = project.as_str();
        let root = self.workspace.to_str().ok_or_else(refused)?;
        let genesis = self.project_command.as_str();
        let receipts = ReceiptStore::on_connection(&tx);
        let present = verified_project_title_update(&tx, id, root, genesis)?;
        let settled = if let Some(existing) = present {
            if existing.command_id != command.as_str() || existing.title != title {
                return Err(refused());
            }
            existing
        } else {
            if receipts.get(command.as_str())?.is_some() || !self.project_is_active(&tx)? {
                return Err(refused());
            }
            read_verified_dormant_shell(&tx, self)?;
            let empty: bool = tx.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM projection_threads)
                    AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads)
                    AND NOT EXISTS(SELECT 1 FROM orchestration_v2_command_receipts)
                    AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox)
                    AND (SELECT count(*) FROM orchestration_events)=1
                    AND (SELECT count(*) FROM orchestration_command_receipts)=1",
                [],
                |row| row.get(0),
            )?;
            if !empty {
                return Err(refused());
            }
            let updated_at = timestamp();
            let event_id = IdAllocator::random().next_event_id();
            let sequence = EventStore::new(&store).append_project_event(&ProjectEvent {
                event_id: event_id.as_str(),
                aggregate_id: id,
                event_type: UPDATED,
                occurred_at: &updated_at,
                command_id: Some(command.as_str()),
                causation_event_id: None,
                correlation_id: Some(command.as_str()),
                payload: &json!({"projectId":id,"title":title,"updatedAt":updated_at}),
                metadata: &json!({}),
            })?;
            if tx.execute(
                "UPDATE projection_projects SET title=?2,updated_at=?3,has_custom_title=1
                 WHERE project_id=?1 AND deleted_at IS NULL AND has_custom_title=0
                   AND title=?4 AND updated_at<=?3",
                params![id, title, updated_at, PROJECT_TITLE],
            )? != 1
                || !receipts.insert_if_absent(&accepted(
                    command,
                    Aggregate::Project,
                    id,
                    UPDATE,
                    updated_at,
                    sequence,
                ))?
            {
                return Err(refused());
            }
            let verified =
                verified_project_title_update(&tx, id, root, genesis)?.ok_or_else(refused)?;
            if verified.sequence != safe_sequence(sequence)? {
                return Err(refused());
            }
            verified
        };
        let result = EmptyProjectTitleUpdate {
            sequence: settled.sequence,
            project: json!({
                "id":id,"title":settled.title,"workspaceRoot":root,
                "defaultModelSelection":null,"defaultThreadEnvMode":null,
                "repositoryIdentity":null,"faviconPath":null,"projectIcon":null,"autoPull":false,
                "scripts":[],"trackedFolders":[],"pinnedAt":null,"archivedAt":null,
                "createdAt":settled.created_at,"updatedAt":settled.updated_at,"deletedAt":null
            }),
        };
        tx.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn command() -> CommandId {
        CommandId::new(Uuid::new_v4().to_string())
    }

    #[test]
    fn title_only_project_update_replays_and_detects_durable_corruption() {
        let owner = DormantShellOwner::new().unwrap();
        let project = owner.project_id();
        let rename = command();
        for title in ["", PROJECT_TITLE, " padded", "title\u{202E}"] {
            assert!(
                owner
                    .dispatch_empty_project_title_update(project, &rename, title)
                    .is_err()
            );
        }
        let first = owner
            .dispatch_empty_project_title_update(project, &rename, "Updated developer project")
            .unwrap();
        assert_eq!(first.sequence, 2);
        assert_eq!(first.project["id"], project.as_str());
        assert_eq!(first.project["title"], "Updated developer project");
        assert_eq!(first.project["deletedAt"], serde_json::Value::Null);
        assert!(first.project.get("hasCustomTitle").is_none());
        assert_eq!(
            owner
                .dispatch_empty_project_title_update(project, &rename, "Updated developer project")
                .unwrap(),
            first,
        );
        assert!(
            owner
                .dispatch_empty_project_title_update(
                    project,
                    &command(),
                    "Updated developer project"
                )
                .is_err()
        );
        assert!(
            owner
                .dispatch_empty_project_title_update(project, &rename, "Changed replay")
                .is_err()
        );
        owner
            .with_store(|store| {
                let conn = store.connection();
                let genesis: String = conn.query_row(
                    "SELECT payload_json FROM orchestration_events WHERE stream_version=0",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&genesis).unwrap()["title"],
                    PROJECT_TITLE
                );
                conn.execute(
                    "UPDATE orchestration_events SET payload_json='{}' WHERE stream_version=1",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            owner
                .dispatch_empty_project_title_update(project, &rename, "Updated developer project")
                .is_err()
        );
    }

    #[test]
    fn projected_title_update_failure_does_not_commit_event_or_receipt() {
        let owner = DormantShellOwner::new().unwrap();
        owner
            .with_store(|store| {
                store.connection().execute_batch(
                    "CREATE TEMP TRIGGER reject_project_title_write BEFORE UPDATE OF title
                 ON projection_projects BEGIN SELECT RAISE(ABORT, 'reject title'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        assert!(
            owner
                .dispatch_empty_project_title_update(owner.project_id(), &command(), "Never saved")
                .is_err()
        );
        owner
            .with_store(|store| {
                let counts: (i64, i64, String) = store.connection().query_row(
                    "SELECT (SELECT count(*) FROM orchestration_events),
                        (SELECT count(*) FROM orchestration_command_receipts), title
                 FROM projection_projects",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
                assert_eq!(counts, (1, 1, PROJECT_TITLE.to_owned()));
                Ok(())
            })
            .unwrap();
    }
}
