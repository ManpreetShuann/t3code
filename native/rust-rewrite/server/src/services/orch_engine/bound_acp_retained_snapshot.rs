//! Provider-free recovery of one completed opt-in retained scratch run.
//! Returns an original-format snapshot only; never returns a sender, effect,
//! recovered peer, or a path that can be opened as a user workspace.

use rusqlite::Transaction;
use serde_json::{Value, json};

use super::{
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_original_bounded::{BoundAcpOriginalBounded, read_bound_acp_original_bounded_in},
    bound_acp_owned_store::BoundAcpRetainedArtifact,
    bound_acp_retained_provenance::read_retained_bound_acp_send,
    bound_acp_start::BoundAcpStart,
    first_send::FirstSendIds,
    first_send_sqlite::FirstSendRequest,
    ids::CommandId,
    search_stream::{FrozenThreadSearch, freeze_in},
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    thread_find::Request,
};

/// Process-local authority to search exactly one previously retained,
/// completed thread. No path, SQL handle or provider is given to the caller.
pub(crate) struct RetainedAuthoredSearch {
    artifact: BoundAcpRetainedArtifact,
    command: CommandId,
}

impl RetainedAuthoredSearch {
    pub(crate) fn new(artifact: BoundAcpRetainedArtifact, command: CommandId) -> Stored<Self> {
        read_retained_bound_acp_completed_snapshot(&artifact, &command)?;
        Ok(Self { artifact, command })
    }

    pub(crate) fn thread(&self) -> &str {
        self.artifact.thread().as_str()
    }

    /// Read one exact durable detail item for this same retained scope.
    /// The pinned detail projection leaves user/assistant message items
    /// unchanged. No viewer-generated IDs, cursor, or fresh peer are used.
    pub(crate) fn turn_item(&self, thread_id: &str, item_id: &str) -> Stored<Value> {
        if thread_id != self.thread() || !valid_detail_item_id(item_id) {
            return Err(conflict());
        }
        let store = self.artifact.open_readonly()?;
        let tx = store
            .connection()
            .unchecked_transaction()
            .map_err(|_| conflict())?;
        let mut snapshot = read_completed_in(&store, &tx, &self.artifact, &self.command)?;
        let items = snapshot
            .pointer_mut("/projection/turnItems")
            .ok_or_else(conflict)?
            .take();
        let detail = detail_from_verified_items(items, thread_id, item_id)?;
        tx.commit().map_err(|_| conflict())?;
        Ok(detail)
    }

    pub(crate) fn snapshot(&self, request: &Request) -> Stored<Option<FrozenThreadSearch>> {
        if request.thread_id != self.thread() {
            return Ok(None);
        }
        let store = self.artifact.open_readonly()?;
        let tx = store
            .connection()
            .unchecked_transaction()
            .map_err(|_| conflict())?;
        // No partial or mutable input. Prove the exact retained command,
        // completed pair and revision before reading Find's source rows.
        read_completed_in(&store, &tx, &self.artifact, &self.command)?;
        let frozen = freeze_in(&tx, request)?.ok_or_else(conflict)?;
        tx.commit().map_err(|_| conflict())?;
        Ok(Some(frozen))
    }
}

pub fn read_retained_bound_acp_completed_snapshot(
    artifact: &BoundAcpRetainedArtifact,
    expected: &CommandId,
) -> Stored<Value> {
    let store = artifact.open_readonly()?;
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    let snapshot = read_completed_in(&store, &tx, artifact, expected)?;
    tx.commit().map_err(|_| conflict())?;
    Ok(snapshot)
}

fn read_completed_in(
    store: &Store,
    tx: &Transaction<'_>,
    artifact: &BoundAcpRetainedArtifact,
    expected: &CommandId,
) -> Stored<Value> {
    let record = read_retained_bound_acp_send(tx, artifact.project(), artifact.thread())?;
    if &record.project != artifact.project()
        || &record.thread != artifact.thread()
        || &record.instance != artifact.instance()
        || record.command.command_id() != expected
        || record.command.thread_id() != artifact.thread()
        || artifact.cwd().to_str() != Some(record.cwd.as_str())
    {
        return Err(conflict());
    }
    let binding = BoundAcpStart::capture(
        artifact.project(),
        artifact.thread(),
        &record.session,
        artifact.instance(),
        artifact.cwd(),
        &record.ready,
        &record.idle,
    )?;
    if binding.provider_thread() != &record.provider_thread
        || binding.native_session() != record.native_session
    {
        return Err(conflict());
    }
    let request = FirstSendRequest {
        thread: artifact.thread(),
        message: &record.message,
        target: FirstSendIds {
            run: &record.run,
            attempt: &record.attempt,
            root: &record.root,
            provider_thread: binding.provider_thread(),
            checkpoint_scope: &record.checkpoint_scope,
            instance: artifact.instance(),
        },
        provider_template: binding.idle(),
        model: &record.model,
        accepted_at: &record.accepted_at,
    };
    let scope = BoundAcpNativeHistoryScope {
        project: artifact.project(),
        thread: artifact.thread(),
        command: expected,
    };
    let BoundAcpOriginalBounded::Completed(snapshot) =
        read_bound_acp_original_bounded_in(store, tx, scope, &binding, &record.command, request)?
    else {
        return Err(conflict());
    };
    Ok(*snapshot)
}

fn valid_detail_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 4096 && id.trim() == id && !id.chars().any(char::is_control)
}

fn detail_from_verified_items(items: Value, thread_id: &str, item_id: &str) -> Stored<Value> {
    let Value::Array(items) = items else {
        return Err(conflict());
    };
    let [user, assistant]: [Value; 2] = items.try_into().map_err(|_| conflict())?;
    let user_id = user["id"].as_str().ok_or_else(conflict)?;
    let assistant_id = assistant["id"].as_str().ok_or_else(conflict)?;
    if user["threadId"] != thread_id
        || assistant["threadId"] != thread_id
        || user["type"] != "user_message"
        || assistant["type"] != "assistant_message"
        || !valid_detail_item_id(user_id)
        || !valid_detail_item_id(assistant_id)
        || user_id == assistant_id
    {
        return Err(conflict());
    }
    Ok(json!({
        "item": if user_id == item_id {
            user
        } else if assistant_id == item_id {
            assistant
        } else {
            Value::Null
        }
    }))
}

fn conflict() -> StoreError {
    StoreError("retained ACP completed snapshot unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_detail_returns_the_original_payload_or_a_true_scoped_miss() {
        let user = json!({
            "id":"turn-item:message:user", "threadId":"retained", "type":"user_message",
            "text":"The original user payload"
        });
        let assistant = json!({
            "id":"turn-item:message:assistant", "threadId":"retained", "type":"assistant_message",
            "phase":"final_answer", "streaming":false, "text":"The original assistant payload"
        });
        let items = json!([user, assistant]);
        assert_eq!(
            detail_from_verified_items(items.clone(), "retained", "turn-item:message:user")
                .unwrap(),
            json!({"item":user})
        );
        assert_eq!(
            detail_from_verified_items(items.clone(), "retained", "turn-item:message:assistant")
                .unwrap(),
            json!({"item":assistant})
        );
        assert_eq!(
            detail_from_verified_items(items.clone(), "retained", "different-item").unwrap(),
            json!({"item":null})
        );
        assert!(detail_from_verified_items(items.clone(), "crossed", "different-item").is_err());

        let mut duplicate = items;
        duplicate[1]["id"] = user["id"].clone();
        assert!(detail_from_verified_items(duplicate, "retained", "different-item").is_err());
        assert!(detail_from_verified_items(json!([user]), "retained", "different-item").is_err());
        assert!(!valid_detail_item_id(" an-alias"));
        assert!(!valid_detail_item_id("has\ncontrol"));
        assert!(!valid_detail_item_id(&"x".repeat(4097)));
    }
}
