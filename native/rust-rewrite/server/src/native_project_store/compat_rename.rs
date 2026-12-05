//! Strict title-only subset of pinned orchestration thread metadata updates.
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
}
