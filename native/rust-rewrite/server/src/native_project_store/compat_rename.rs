//! Strict title and archive subset of pinned orchestration thread commands.
//! All authorization and socket encoding belong to the caller.

use serde::Deserialize;

use super::{Command, ProjectStore, Receipt, StoreError};

#[derive(Deserialize)]
enum RenameTag {
    #[serde(rename = "thread.metadata.update")]
    Update,
}

/// Only the title form of the pinned original dispatch command is supported.
/// A known-but-unsupported field is not equivalent to omission, even when null.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatThreadRename {
    #[serde(rename = "type")]
    _kind: RenameTag,
    command_id: String,
    thread_id: String,
    title: String,
}

impl CompatThreadRename {
    pub fn dispatch(self, store: &ProjectStore) -> Result<Receipt, StoreError> {
        store.dispatch(Command::ThreadUpdate {
            command_id: self.command_id,
            thread_id: self.thread_id,
            title: self.title,
        })
    }
}

#[derive(Deserialize)]
enum ArchiveTag {
    #[serde(rename = "thread.archive")]
    Archive,
    #[serde(rename = "thread.unarchive")]
    Unarchive,
}

/// Exact pinned archive/restore commands; they accept only a thread and
/// command identifier and carry no runtime, shell, or provider fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatThreadArchive {
    #[serde(rename = "type")]
    kind: ArchiveTag,
    command_id: String,
    thread_id: String,
}

impl CompatThreadArchive {
    pub fn dispatch(self, store: &ProjectStore) -> Result<Receipt, StoreError> {
        store.dispatch(match self.kind {
            ArchiveTag::Archive => Command::ThreadArchive {
                command_id: self.command_id,
                thread_id: self.thread_id,
            },
            ArchiveTag::Unarchive => Command::ThreadUnarchive {
                command_id: self.command_id,
                thread_id: self.thread_id,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;

    fn id() -> String {
        Uuid::new_v4().to_string()
    }

    fn request(command_id: &str, thread_id: &str, title: &str) -> Value {
        json!({
            "type": "thread.metadata.update",
            "commandId": command_id,
            "threadId": thread_id,
            "title": title,
        })
    }

    #[test]
    fn only_exact_flat_title_command_decodes() {
        let base = request(&id(), &id(), "Updated");
        assert!(serde_json::from_value::<CompatThreadRename>(base.clone()).is_ok());
        for field in [
            "branch",
            "worktreePath",
            "expectedBranch",
            "expectedWorktreePath",
            "regenerateTitle",
            "expectedEmpty",
            "continuation",
            "limitRecovery",
            "linkedPullRequest",
            "projectId",
            "command_id",
            "createdAt",
        ] {
            for value in [Value::Null, json!("unsupported")] {
                let mut input = base.clone();
                input[field] = value;
                assert!(serde_json::from_value::<CompatThreadRename>(input).is_err());
            }
        }
        for (field, value) in [
            ("type", json!("thread.rename")),
            ("title", Value::Null),
            ("threadId", json!(0)),
        ] {
            let mut input = base.clone();
            input[field] = value;
            assert!(serde_json::from_value::<CompatThreadRename>(input).is_err());
        }

        let mut no_title = base.clone();
        no_title.as_object_mut().unwrap().remove("title");
        assert!(serde_json::from_value::<CompatThreadRename>(no_title).is_err());
        assert!(serde_json::from_value::<CompatThreadRename>(json!({ "command": base })).is_err());
        let duplicate = format!(
            r#"{{"type":"thread.metadata.update","commandId":"{}","threadId":"{}","title":"one","title":"two"}}"#,
            id(),
            id()
        );
        assert!(serde_json::from_str::<CompatThreadRename>(&duplicate).is_err());
    }

    #[test]
    fn exact_existing_receipt_is_shared_and_catalog_relationships_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(dir.path()).unwrap();
        let project_id = id();
        let thread_id = id();
        let sibling = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project_id.clone(),
                title: "Project".into(),
            })
            .unwrap();
        for thread in [&thread_id, &sibling] {
            store
                .dispatch(Command::ThreadCreate {
                    command_id: id(),
                    project_id: project_id.clone(),
                    thread_id: thread.clone(),
                    title: "Original".into(),
                })
                .unwrap();
        }
        let before = store.snapshot_with_dates().unwrap();
        let command_id = id();
        let compat = serde_json::from_value::<CompatThreadRename>(request(
            &command_id,
            &thread_id,
            "  Renamed  ",
        ))
        .unwrap();
        let receipt = compat.dispatch(&store).unwrap();
        assert_eq!(
            serde_json::to_value(&receipt).unwrap(),
            json!({"sequence": 4})
        );
        let renamed = store.snapshot_with_dates().unwrap();
        assert_eq!(renamed.metadata.projects, before.metadata.projects);
        assert_eq!(renamed.projects_by_id, before.projects_by_id);
        let row = renamed
            .metadata
            .threads
            .iter()
            .find(|row| row.id == thread_id)
            .unwrap();
        assert_eq!(row.title, "Renamed");
        assert_eq!(row.project_id, project_id);
        assert_eq!(row.archived_sequence, None);
        assert_eq!(
            renamed.threads_by_id[&sibling],
            before.threads_by_id[&sibling]
        );
        assert_eq!(
            renamed.threads_by_id[&thread_id].metadata.created_at,
            before.threads_by_id[&thread_id].metadata.created_at
        );
        assert!(
            renamed.threads_by_id[&thread_id]
                .metadata
                .updated_at
                .is_some()
        );
        assert_eq!(store.chat_history(&thread_id, None).unwrap().turns.len(), 0);
        drop(store);

        let store = ProjectStore::open(dir.path()).unwrap();
        assert_eq!(
            store.dispatch(Command::ThreadUpdate {
                command_id: command_id.clone(),
                thread_id: thread_id.clone(),
                title: "Renamed".into(),
            }),
            Ok(receipt)
        );
        let duplicate = serde_json::from_value::<CompatThreadRename>(request(
            &command_id,
            &thread_id,
            "Conflicting content",
        ))
        .unwrap();
        assert_eq!(duplicate.dispatch(&store), Err(StoreError::Conflict));
        for invalid in ["\u{202e}hidden", "", &"A".repeat(161)] {
            let invalid =
                serde_json::from_value::<CompatThreadRename>(request(&id(), &thread_id, invalid))
                    .unwrap();
            assert_eq!(invalid.dispatch(&store), Err(StoreError::Invalid));
        }
        let absent =
            serde_json::from_value::<CompatThreadRename>(request(&id(), &id(), "Absent")).unwrap();
        assert_eq!(absent.dispatch(&store), Err(StoreError::NotFound));
        assert_eq!(store.snapshot_with_dates().unwrap(), renamed);
    }

    fn archive_request(kind: &str, command_id: &str, thread_id: &str) -> Value {
        json!({"type": kind, "commandId": command_id, "threadId": thread_id})
    }

    #[test]
    fn archive_requires_exact_fields_and_rejects_duplicate_and_extra_json() {
        let command = id();
        let thread = id();
        for kind in ["thread.archive", "thread.unarchive"] {
            let value = archive_request(kind, &command, &thread);
            assert!(serde_json::from_value::<CompatThreadArchive>(value.clone()).is_ok());
            for extra in [
                "title",
                "archive",
                "expectedEmpty",
                "provider",
                "workspaceRoot",
            ] {
                let mut unsupported = value.clone();
                unsupported[extra] = Value::Null;
                assert!(serde_json::from_value::<CompatThreadArchive>(unsupported).is_err());
            }
            for required in ["type", "commandId", "threadId"] {
                let mut invalid = value.clone();
                invalid[required] = Value::Null;
                assert!(serde_json::from_value::<CompatThreadArchive>(invalid).is_err());
                let mut omitted = value.clone();
                omitted.as_object_mut().unwrap().remove(required);
                assert!(serde_json::from_value::<CompatThreadArchive>(omitted).is_err());
                let duplicate = format!(
                    r#"{{"type":"{kind}","commandId":"{command}","threadId":"{thread}","{required}":"extra"}}"#
                );
                assert!(serde_json::from_str::<CompatThreadArchive>(&duplicate).is_err());
            }
        }
        for wrong in ["thread.restore", "thread.metadata.update", "thread.delete"] {
            assert!(
                serde_json::from_value::<CompatThreadArchive>(archive_request(
                    wrong, &command, &thread
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn archive_restore_replay_same_native_receipts_through_restart() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let project_id = id();
        let thread_id = id();
        store
            .dispatch(Command::ProjectCreate {
                command_id: id(),
                project_id: project_id.clone(),
                title: "Generated project".into(),
            })
            .unwrap();
        store
            .dispatch(Command::ThreadCreate {
                command_id: id(),
                thread_id: thread_id.clone(),
                project_id: project_id.clone(),
                title: "Generated thread".into(),
            })
            .unwrap();
        let archive_id = id();
        let restore_id = id();
        let decode = |kind: &str, command_id: &str| {
            serde_json::from_value::<CompatThreadArchive>(archive_request(
                kind, command_id, &thread_id,
            ))
            .unwrap()
        };
        let archive = decode("thread.archive", &archive_id)
            .dispatch(&store)
            .unwrap();
        assert_eq!(archive.sequence, 3);
        let archived = store.snapshot_with_dates().unwrap();
        assert_eq!(archived.metadata.threads[0].archived_sequence, Some(3));
        assert!(archived.threads_by_id[&thread_id].archived_at.is_some());
        assert_eq!(
            decode("thread.unarchive", &archive_id).dispatch(&store),
            Err(StoreError::Conflict)
        );
        assert_eq!(
            decode("thread.archive", &id()).dispatch(&store),
            Err(StoreError::Conflict)
        );
        assert_eq!(store.snapshot_with_dates().unwrap(), archived);
        drop(store);

        let store = ProjectStore::open(state.path()).unwrap();
        assert_eq!(
            store.dispatch(Command::ThreadArchive {
                command_id: archive_id.clone(),
                thread_id: thread_id.clone(),
            }),
            Ok(archive)
        );
        let restore = store
            .dispatch(Command::ThreadUnarchive {
                command_id: restore_id.clone(),
                thread_id: thread_id.clone(),
            })
            .unwrap();
        assert_eq!(restore.sequence, 4);
        assert_eq!(
            decode("thread.unarchive", &restore_id).dispatch(&store),
            Ok(restore)
        );
        let reopened = store.snapshot_with_dates().unwrap();
        assert_eq!(reopened.metadata.threads[0].project_id, project_id);
        assert_eq!(reopened.metadata.threads[0].title, "Generated thread");
        assert_eq!(reopened.metadata.threads[0].archived_sequence, None);
        assert!(reopened.threads_by_id[&thread_id].archived_at.is_none());
        // An archive replay after a real restore returns the old receipt
        // without re-archiving the currently active thread.
        assert_eq!(
            decode("thread.archive", &archive_id).dispatch(&store),
            Ok(Receipt { sequence: 3 })
        );
        assert_eq!(store.snapshot_with_dates().unwrap(), reopened);
    }
}
