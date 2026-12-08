//! Empty-project deletion on the same private SQLite owner as thread create.
//! This primitive never opens a path, reads a separate catalog, or cascades.
use rusqlite::Transaction;

use super::{
    Aggregate, CommandId, DormantShellOwner, EventStore, IdAllocator, ProjectEvent, ProjectId,
    Receipt, ReceiptStore, Stored, TransactionBehavior, accepted, canonical_stamp, canonical_uuid,
    json, params, read_verified_dormant_shell, safe_sequence, timestamp,
};

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct EmptyProjectDelete {
    pub(crate) sequence: u64,
    pub(crate) deleted_at: String,
    /// The original Project wire response, built only from the verified row
    /// and receipt inside their transaction. No live workspace enrichment.
    pub(crate) project: serde_json::Value,
    pub(crate) rename: Option<DeletedProjectRename>,
}

/// The exact historical title update, retained for ordered shell replay.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct DeletedProjectRename {
    pub(crate) sequence: u64,
    pub(crate) title: String,
    pub(crate) updated_at: String,
    pub(crate) created_at: String,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum EmptyProjectDeleteError {
    NotEmpty,
    Refused,
}

use EmptyProjectDeleteError::{NotEmpty, Refused};

impl DormantShellOwner {
    /// Call only from an explicitly authorized private mutation lane. The
    /// original committed command has no force bit. This slice never cascades,
    /// even if the incoming caller requested force.
    pub(crate) fn dispatch_empty_project_delete(
        &self,
        project: &ProjectId,
        command: &CommandId,
    ) -> Result<EmptyProjectDelete, EmptyProjectDeleteError> {
        if project != &self.project
            || command.as_str() == project.as_str()
            || !canonical_uuid(command.as_str())
        {
            return Err(Refused);
        }
        let store = self.store.lock().map_err(|_| Refused)?;
        let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)
            .map_err(|_| Refused)?;
        let id = project.as_str();
        let receipts = ReceiptStore::on_connection(&tx);
        if has_children(&tx, id)? {
            return Err(NotEmpty);
        }
        if let Some(receipt) = receipts.get(command.as_str()).map_err(|_| Refused)? {
            let (_, settled) = self.prove_delete(&tx, command, &receipt)?;
            tx.commit().map_err(|_| Refused)?;
            return Ok(settled);
        }

        if !self.project_is_active(&tx).map_err(|_| Refused)? {
            return Err(Refused);
        }
        read_verified_dormant_shell(&tx, self).map_err(|_| Refused)?;

        let deleted_at = timestamp();
        let event_id = IdAllocator::random().next_event_id();
        let sequence = EventStore::new(&store)
            .append_project_event(&ProjectEvent {
                event_id: event_id.as_str(),
                aggregate_id: id,
                event_type: "project.deleted",
                occurred_at: &deleted_at,
                command_id: Some(command.as_str()),
                causation_event_id: None,
                correlation_id: Some(command.as_str()),
                payload: &json!({"projectId": id, "deletedAt": deleted_at}),
                metadata: &json!({}),
            })
            .map_err(|_| Refused)?;
        if tx
            .execute(
                "UPDATE projection_projects SET deleted_at=?2,updated_at=?2
                 WHERE project_id=?1 AND deleted_at IS NULL AND updated_at<=?2",
                params![id, deleted_at],
            )
            .map_err(|_| Refused)?
            != 1
        {
            return Err(Refused);
        }
        let receipt = accepted(
            command,
            Aggregate::Project,
            id,
            "project.delete",
            deleted_at,
            sequence,
        );
        if !receipts.insert_if_absent(&receipt).map_err(|_| Refused)? {
            return Err(Refused);
        }
        let (_, settled) = self.prove_delete(&tx, command, &receipt)?;
        tx.commit().map_err(|_| Refused)?;
        Ok(settled)
    }

    /// Read the complete, owned tombstone in the caller's existing SQLite
    /// read transaction. None means the row still exists and is not deleted;
    /// missing or unexplained storage is never an empty project list.
    pub(in crate::services::orch_engine) fn verified_empty_project_tombstone(
        &self,
        tx: &Transaction<'_>,
    ) -> Stored<Option<(u64, EmptyProjectDelete)>> {
        let raw: Option<String> = tx.query_row(
            "SELECT deleted_at FROM projection_projects WHERE project_id=?1",
            [self.project.as_str()],
            |row| row.get(0),
        )?;
        if raw.is_none() {
            return Ok(None);
        }
        let command: String = tx.query_row(
            "SELECT command_id FROM orchestration_command_receipts
             WHERE aggregate_kind='project' AND aggregate_id=?1 AND command_type='project.delete'
               AND (SELECT count(*) FROM orchestration_command_receipts
                    WHERE aggregate_kind='project' AND aggregate_id=?1
                      AND command_type='project.delete')=1",
            [self.project.as_str()],
            |row| row.get(0),
        )?;
        if !canonical_uuid(&command)
            || command == self.project.as_str()
            || has_children(tx, self.project.as_str()).map_err(|_| super::refused())?
        {
            return Err(super::refused());
        }
        let command = CommandId::new(command);
        let receipt = ReceiptStore::on_connection(tx)
            .get(command.as_str())?
            .ok_or_else(super::refused)?;
        self.prove_delete(tx, &command, &receipt)
            .map(Some)
            .map_err(|_| super::refused())
    }

    // Both fresh settlement and replay prove both immutable event identities,
    // the only generated project row, the command receipts and the tombstone.
    fn prove_delete(
        &self,
        tx: &Transaction<'_>,
        command: &CommandId,
        receipt: &Receipt,
    ) -> Result<(u64, EmptyProjectDelete), EmptyProjectDeleteError> {
        let project = self.project.as_str();
        let stamp = receipt.accepted_at.as_str();
        if receipt.command_id != command.as_str()
            || receipt.aggregate_kind != Aggregate::Project
            || receipt.aggregate_id != project
            || receipt.command_type != "project.delete"
            || receipt.status != "accepted"
            || receipt.error.is_some()
            || !canonical_stamp(stamp)
        {
            return Err(Refused);
        }
        let sequence = safe_sequence(receipt.result_sequence).map_err(|_| Refused)?;
        let root = self.workspace.to_str().ok_or(Refused)?;
        let (creation_sequence, created, created_payload, deleted_payload, title, renamed): (
            i64, String, String, String, String, bool,
        ) = tx
            .query_row(
                "SELECT c.sequence, p.created_at, c.payload_json, d.payload_json,
                        p.title, p.has_custom_title=1
                 FROM projection_projects p
                 JOIN orchestration_command_receipts r ON r.command_id=?3
                 JOIN orchestration_events c ON c.sequence=r.result_sequence
                 JOIN orchestration_events d ON d.sequence=?6
                 WHERE p.project_id=?1 AND p.workspace_root=?2 AND octet_length(p.title)<=8192
                   AND ((p.has_custom_title=0 AND p.title=?7)
                        OR (p.has_custom_title=1 AND p.title<>?7))
                   AND p.archived_at IS NULL AND p.deleted_at=?5 AND p.updated_at=?5
                   AND p.pinned_at IS NULL AND p.project_icon_json IS NULL AND p.favicon_path IS NULL
                   AND p.default_model_selection_json IS NULL AND p.default_thread_env_mode IS NULL
                   AND p.auto_pull=0
                   AND p.scripts_json='[]' AND p.tracked_folders_json='[]'
                   AND p.created_at<=?5 AND r.accepted_at=p.created_at
                   AND r.aggregate_kind='project' AND r.aggregate_id=?1
                   AND r.command_type='project.create' AND r.status='accepted' AND r.error IS NULL
                   AND c.aggregate_kind='project' AND c.stream_id=?1 AND c.stream_version=0
                   AND c.event_type='project.created' AND c.command_id=?3 AND c.correlation_id=?3
                   AND c.causation_event_id IS NULL AND c.actor_kind='server'
                   AND c.application_event_version=2 AND c.occurred_at=p.created_at
                   AND c.metadata_json='{}' AND c.sequence>0 AND c.sequence<d.sequence
                   AND d.aggregate_kind='project' AND d.stream_id=?1 AND d.stream_version=1+p.has_custom_title
                   AND d.event_type='project.deleted' AND d.command_id=?4 AND d.correlation_id=?4
                   AND d.causation_event_id IS NULL AND d.actor_kind='client'
                   AND d.application_event_version=2 AND d.occurred_at=?5 AND d.metadata_json='{}'
                   AND octet_length(c.payload_json)<=8192 AND octet_length(d.payload_json)<=8192
                   AND (SELECT count(*) FROM projection_projects)=1
                   AND NOT EXISTS (SELECT 1 FROM projection_threads)
                   AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_threads)
                   AND (SELECT count(*) FROM orchestration_events)=2+p.has_custom_title
                   AND (SELECT count(*) FROM orchestration_command_receipts)=2+p.has_custom_title
                   AND NOT EXISTS (SELECT 1 FROM orchestration_v2_command_receipts)",
                params![
                    project,
                    root,
                    self.project_command.as_str(),
                    command.as_str(),
                    stamp,
                    receipt.result_sequence,
                    super::PROJECT_TITLE,
                ],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .map_err(|_| Refused)?;
        if !canonical_stamp(&created)
            || canonical_payload(&created_payload)?
                != json!({
                    "projectId": project, "title": super::PROJECT_TITLE, "workspaceRoot": root,
                    "defaultModelSelection": null, "faviconPath": null, "projectIcon": null,
                    "scripts": [], "createdAt": created, "updatedAt": created
                })
            || canonical_payload(&deleted_payload)?
                != json!({"projectId": project, "deletedAt": stamp})
        {
            return Err(Refused);
        }
        let rename = if renamed {
            Some(prove_deleted_rename(
                tx,
                project,
                &title,
                &created,
                stamp,
                creation_sequence,
                receipt.result_sequence,
            )?)
        } else {
            None
        };
        Ok((
            safe_sequence(creation_sequence).map_err(|_| Refused)?,
            EmptyProjectDelete {
                sequence,
                deleted_at: stamp.to_owned(),
                rename,
                project: json!({
                    "id": project,
                    "title": title,
                    "workspaceRoot": root,
                    "repositoryIdentity": null,
                    "faviconPath": null,
                    "projectIcon": null,
                    "defaultModelSelection": null,
                    "defaultThreadEnvMode": null,
                    "autoPull": false,
                    "scripts": [],
                    "trackedFolders": [],
                    "pinnedAt": null,
                    "archivedAt": null,
                    "createdAt": created,
                    "updatedAt": stamp,
                    "deletedAt": stamp
                }),
            },
        ))
    }
}

fn canonical_payload(raw: &str) -> Result<serde_json::Value, EmptyProjectDeleteError> {
    let value: serde_json::Value = serde_json::from_str(raw).map_err(|_| Refused)?;
    // The SQLite event proof needs canonical bytes, not just value equality.
    let canonical = serde_json::to_vec(&value).map_err(|_| Refused)?;
    if canonical.as_slice() != raw.as_bytes() {
        return Err(Refused);
    }
    Ok(value)
}

fn prove_deleted_rename(
    tx: &Transaction<'_>,
    project: &str,
    title: &str,
    created: &str,
    deleted: &str,
    created_sequence: i64,
    deleted_sequence: i64,
) -> Result<DeletedProjectRename, EmptyProjectDeleteError> {
    if !super::plain_title(title) || title == super::PROJECT_TITLE {
        return Err(Refused);
    }
    let (sequence, command, updated, payload): (i64, String, String, String) = tx
        .query_row(
            "SELECT e.sequence, e.command_id, e.occurred_at, e.payload_json
               FROM orchestration_events e
               JOIN orchestration_command_receipts r ON r.command_id=e.command_id
              WHERE e.aggregate_kind='project' AND e.stream_id=?1 AND e.stream_version=1
                AND e.event_type='project.meta-updated' AND e.actor_kind='client'
                AND e.application_event_version=2
                AND e.causation_event_id IS NULL AND e.correlation_id=e.command_id
                AND e.metadata_json='{}' AND octet_length(e.payload_json)<=8192
                AND e.sequence>?2 AND e.sequence<?3
                AND r.aggregate_kind='project' AND r.aggregate_id=?1
                AND r.command_type='project.meta.update' AND r.status='accepted' AND r.error IS NULL
                AND r.accepted_at=e.occurred_at AND r.result_sequence=e.sequence",
            params![project, created_sequence, deleted_sequence],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(|_| Refused)?;
    if !canonical_uuid(&command)
        || command == project
        || !canonical_stamp(&updated)
        || updated.as_str() < created
        || updated.as_str() > deleted
        || canonical_payload(&payload)?
            != json!({"projectId":project,"title":title,"updatedAt":updated})
    {
        return Err(Refused);
    }
    Ok(DeletedProjectRename {
        sequence: safe_sequence(sequence).map_err(|_| Refused)?,
        title: title.to_owned(),
        updated_at: updated,
        created_at: created.to_owned(),
    })
}

fn has_children(tx: &Transaction<'_>, project: &str) -> Result<bool, EmptyProjectDeleteError> {
    // Count archived children as well as active. This narrow scratch owner
    // has no supported thread-delete history, so even preexisting child
    // tombstones are not an empty pristine seed.
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE project_id=?1
                       UNION ALL SELECT 1 FROM projection_threads WHERE project_id=?1)",
        [project],
        |row| row.get(0),
    )
    .map_err(|_| Refused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn command() -> CommandId {
        CommandId::new(Uuid::new_v4().to_string())
    }

    #[test]
    fn removes_only_the_verified_empty_project_and_replays_the_same_receipt() {
        let owner = DormantShellOwner::new().unwrap();
        let id = owner.project_id();
        let cmd = command();
        let original_created_at: String = owner
            .store
            .lock()
            .unwrap()
            .connection()
            .query_row(
                "SELECT created_at FROM projection_projects WHERE project_id=?1",
                [id.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        let first = owner.dispatch_empty_project_delete(id, &cmd).unwrap();
        assert_eq!(
            first.project,
            json!({
                "id": id.as_str(),
                "title": super::super::PROJECT_TITLE,
                "workspaceRoot": owner.workspace.to_str().unwrap(),
                "repositoryIdentity": null,
                "faviconPath": null,
                "projectIcon": null,
                "defaultModelSelection": null,
                "defaultThreadEnvMode": null,
                "autoPull": false,
                "scripts": [],
                "trackedFolders": [],
                "pinnedAt": null,
                "archivedAt": null,
                "createdAt": original_created_at,
                "updatedAt": first.deleted_at,
                "deletedAt": first.deleted_at
            }),
        );
        assert_eq!(
            owner.dispatch_empty_project_delete(id, &cmd).unwrap(),
            first
        );
        assert_eq!(
            owner.dispatch_empty_project_delete(id, &command()),
            Err(Refused)
        );
        let foreign = ProjectId::new(Uuid::new_v4().to_string());
        assert_eq!(
            owner.dispatch_empty_project_delete(&foreign, &cmd),
            Err(Refused)
        );
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE orchestration_events SET payload_json='{}' WHERE sequence=?1",
                    [first.sequence],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(owner.dispatch_empty_project_delete(id, &cmd), Err(Refused));
    }

    #[test]
    fn removes_renamed_empty_project_and_replays_only_verified_history() {
        let owner = DormantShellOwner::new().unwrap();
        let id = owner.project_id();
        let rename_cmd = command();
        let delete_cmd = command();
        let title = "A renamed empty project";
        let renamed = owner
            .dispatch_empty_project_title_update(id, &rename_cmd, title)
            .unwrap();
        let deleted = owner
            .dispatch_empty_project_delete(id, &delete_cmd)
            .unwrap();
        assert_eq!(deleted.project["title"], title);
        assert_eq!(deleted.project["updatedAt"], deleted.deleted_at);
        let history = deleted.rename.as_ref().unwrap();
        assert_eq!(history.sequence, renamed.sequence);
        assert!(history.sequence < deleted.sequence);
        assert_eq!(history.title, title);
        assert_eq!(
            Some(history.updated_at.as_str()),
            renamed.project["updatedAt"].as_str()
        );
        assert_eq!(
            Some(history.created_at.as_str()),
            deleted.project["createdAt"].as_str()
        );
        assert_eq!(
            owner
                .dispatch_empty_project_delete(id, &delete_cmd)
                .unwrap(),
            deleted
        );
        assert_eq!(
            owner.dispatch_empty_project_delete(id, &rename_cmd),
            Err(Refused)
        );
        let (created_sequence, reopened) = owner
            .with_store(|store| {
                let tx = store.connection().unchecked_transaction()?;
                let proof = owner.verified_empty_project_tombstone(&tx)?;
                tx.commit()?;
                proof.ok_or_else(super::super::refused)
            })
            .unwrap();
        assert!(created_sequence < history.sequence);
        assert_eq!(reopened, deleted);
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE orchestration_command_receipts SET result_sequence=?2 WHERE command_id=?1",
                    params![rename_cmd.as_str(), deleted.sequence],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            owner.dispatch_empty_project_delete(id, &delete_cmd),
            Err(Refused)
        );
    }

    #[test]
    fn refuses_rename_corruption_without_writing_a_delete_receipt() {
        let owner = DormantShellOwner::new().unwrap();
        let id = owner.project_id();
        let delete_cmd = command();
        let renamed = owner
            .dispatch_empty_project_title_update(id, &command(), "Real project name")
            .unwrap();
        owner
            .with_store(|store| {
                store.connection().execute(
                    "UPDATE orchestration_events SET payload_json='{}' WHERE sequence=?1",
                    [renamed.sequence],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            owner.dispatch_empty_project_delete(id, &delete_cmd),
            Err(Refused)
        );
        owner
            .with_store(|store| {
                assert!(ReceiptStore::new(store).get(delete_cmd.as_str())?.is_none());
                let deleted: Option<String> = store.connection().query_row(
                    "SELECT deleted_at FROM projection_projects WHERE project_id=?1",
                    [id.as_str()],
                    |r| r.get(0),
                )?;
                assert!(deleted.is_none());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn refuses_archived_legacy_children_without_writing_a_receipt() {
        let owner = DormantShellOwner::new().unwrap();
        let id = owner.project_id();
        let cmd = command();
        owner
            .with_store(|store| {
                store.connection().execute(
                    "INSERT INTO projection_threads
                       (thread_id,project_id,title,created_at,updated_at,archived_at)
                     VALUES ('legacy',?1,'archived',?2,?2,?2)",
                    params![id.as_str(), timestamp()],
                )?;
                Ok(())
            })
            .unwrap();
        assert_eq!(owner.dispatch_empty_project_delete(id, &cmd), Err(NotEmpty));
        assert!(
            owner
                .with_store(|store| ReceiptStore::new(store).get(cmd.as_str()))
                .unwrap()
                .is_none()
        );
    }
}
