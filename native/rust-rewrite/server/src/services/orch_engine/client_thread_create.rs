//! Keep a generated local shell dormant until the authorized client creates
//! its one preissued thread, then move exactly that ledger to the ACP owner.
//! This is not an auth check, RPC mount, runtime launcher, or Send admission.

#[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
#[path = "first_message_fixture_intake.rs"]
pub(crate) mod first_message_fixture_intake;

use serde_json::Value;
use uuid::Uuid;

use super::{
    bound_acp_app_handoff::OriginalDispatchStartupShell,
    bound_acp_original_projects::BoundAcpOriginalProjectSnapshot,
    bound_acp_owned_store::BoundAcpOwnedStore,
    command::{Origin, ServerCommand},
    dormant_shell_owner::{
        DormantShellOwner,
        dormant_project_delete::{EmptyProjectDelete, EmptyProjectDeleteError},
        dormant_project_title::EmptyProjectTitleUpdate,
    },
    dormant_shell_snapshot::{
        DormantShellStream, read_dormant_event_thread_projection, read_dormant_shell,
        read_dormant_shell_deltas, read_dormant_shell_stream,
    },
    ids::{CommandId, ProjectId, ProviderInstanceId, ThreadId},
};
use crate::services::orchestration::db::{StoreError, Stored};

/// Only the trusted, authenticated in-process supervisor owns this capability.
/// Never allocate another owner from a duplicate wire request.
pub(super) struct PendingClientThreadCreate {
    owner: DormantShellOwner,
    thread: ThreadId,
    create_command: CommandId,
    launch_command: CommandId,
    accepted: Option<(CommandId, u64)>,
}

pub struct ClientThreadHandoff {
    pub(super) startup_shell: OriginalDispatchStartupShell,
    pub(super) create_command: CommandId,
    pub(super) model: &'static str,
    pub(super) owned: BoundAcpOwnedStore,
    /// Actual original thread.created event sequence, NOT a Send receipt.
    pub(super) create_sequence: u64,
}

impl ClientThreadHandoff {
    /// Transfer the verified original SQLite owner and its actual Create
    /// receipt to an in-process supervisor. This is not a Send result.
    pub fn into_parts(self) -> (BoundAcpOwnedStore, u64) {
        (self.owned, self.create_sequence)
    }
}

impl PendingClientThreadCreate {
    pub(super) fn new() -> Stored<Self> {
        let owner = DormantShellOwner::new()?;
        let thread = ThreadId::new(Uuid::new_v4().to_string());
        let create_command = CommandId::new(Uuid::new_v4().to_string());
        let launch_command = CommandId::new(Uuid::new_v4().to_string());
        if thread.as_str() == owner.project_id().as_str()
            || create_command.as_str() == owner.project_id().as_str()
            || create_command.as_str() == thread.as_str()
            || launch_command.as_str() == thread.as_str()
            || launch_command.as_str() == owner.project_id().as_str()
            || launch_command == create_command
        {
            return Err(refused());
        }
        Ok(Self {
            owner,
            thread,
            create_command,
            launch_command,
            accepted: None,
        })
    }

    pub(super) fn project(&self) -> &ProjectId {
        self.owner.project_id()
    }

    pub(super) fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub(super) fn create_command(&self) -> &CommandId {
        &self.create_command
    }

    pub(super) fn launch_command(&self) -> &CommandId {
        &self.launch_command
    }

    pub(super) fn instance(&self) -> &ProviderInstanceId {
        self.owner.provider_instance()
    }

    pub(super) fn model(&self) -> &'static str {
        self.owner.model()
    }

    /// Canonical shell from the same ledger, before and after Create. The
    /// caller must authenticate before disclosing generated workspace paths.
    pub(super) fn snapshot(&self) -> Stored<Value> {
        read_dormant_shell(&self.owner)
    }

    pub(super) fn initial_shell_stream(
        &self,
        after_sequence: Option<u64>,
        http_snapshot_fallback: bool,
        request_completion_marker: bool,
    ) -> Stored<DormantShellStream> {
        read_dormant_shell_stream(
            &self.owner,
            after_sequence,
            http_snapshot_fallback,
            request_completion_marker,
        )
    }

    pub(super) fn shell_stream_deltas(&self, after_sequence: u64) -> Stored<DormantShellStream> {
        read_dormant_shell_deltas(&self.owner, after_sequence)
    }

    pub(super) fn original_projects(&self) -> Stored<BoundAcpOriginalProjectSnapshot> {
        self.owner.original_project_snapshot()
    }

    pub(super) fn original_labels(
        &self,
        kind: super::original_thread_labels::ThreadLabels,
        requested: &[String],
    ) -> Stored<Value> {
        self.owner.with_store(|store| {
            kind.read(store.connection(), self.project(), self.thread(), requested)
        })
    }

    /// Caller already proved its original operate authority; matching offered
    /// IDs is an additional capability fence, never a substitute for auth.
    /// Identical retries before transfer read the persisted receipt again.
    pub(super) fn admit(&mut self, command: &ServerCommand) -> Stored<u64> {
        self.admit_as(command, false)
    }

    fn admit_as(&mut self, command: &ServerCommand, launch: bool) -> Stored<u64> {
        let expected = if launch {
            &self.launch_command
        } else {
            &self.create_command
        };
        if command.origin() != Origin::Client
            || command.type_tag() != "thread.create"
            || command.command_id() != expected
            || command.thread_id() != &self.thread
            || command.body().get("projectId").and_then(Value::as_str)
                != Some(self.project().as_str())
        {
            return Err(refused());
        }

        if self.accepted.as_ref().is_some_and(|(id, _)| id != expected) {
            return Err(refused());
        }

        // Checks all ordinary create fields and makes event, projection, and
        // original receipt atomic. Its retry path compares the exact payload.
        let sequence = self.owner.dispatch_thread_create(command)?;
        if self
            .accepted
            .as_ref()
            .is_some_and(|(_, accepted)| *accepted != sequence)
        {
            return Err(refused());
        }
        self.accepted = Some((command.command_id().clone(), sequence));
        Ok(sequence)
    }

    /// Root launch without an initial message is only a Create write. Use its
    /// own offered ID so it cannot replay a dispatch receipt, and prove the
    /// projection from the same ledger while the owner is still serialized.
    pub(super) fn launch(&mut self, command: &ServerCommand) -> Stored<Value> {
        let resumed = self.accepted.is_some();
        self.admit_as(command, true)?;
        let projection = read_dormant_event_thread_projection(&self.owner, self.thread.as_str())?
            .ok_or_else(refused)?;
        Ok(serde_json::json!({
            "threadId": self.thread,
            "projection": projection,
            "resumed": resumed,
        }))
    }

    /// Calls the same ledger owner as Create/Launch, not the actor cache.
    pub(super) fn delete_project(
        &self,
        project: &ProjectId,
        command: &CommandId,
    ) -> Result<EmptyProjectDelete, EmptyProjectDeleteError> {
        if command == &self.create_command || command == &self.launch_command {
            return Err(EmptyProjectDeleteError::Refused);
        }
        self.owner.dispatch_empty_project_delete(project, command)
    }

    pub(super) fn update_project_title(
        &self,
        project: &ProjectId,
        command: &CommandId,
        title: &str,
    ) -> Stored<EmptyProjectTitleUpdate> {
        if project != self.project()
            || command == &self.create_command
            || command == &self.launch_command
        {
            return Err(refused());
        }
        self.owner
            .dispatch_empty_project_title_update(project, command, title)
    }

    pub(super) fn is_accepted(&self) -> bool {
        self.accepted.is_some()
    }

    /// Consumes the only dormant owner: no second writer, path supplied by
    /// the client, transport start, or second database connection is made.
    pub(super) fn handoff(self) -> Stored<ClientThreadHandoff> {
        let (create_command, create_sequence) = self.accepted.ok_or_else(refused)?;
        let startup_shell = OriginalDispatchStartupShell::capture(&self.owner, &self.thread)?;
        let model = self.owner.model();
        let seed = self.owner.into_bound_seed(&self.thread)?;
        let owned = BoundAcpOwnedStore::from_event_shell_seed(seed)?;
        Ok(ClientThreadHandoff {
            startup_shell,
            create_command,
            model,
            owned,
            create_sequence,
        })
    }
}

fn refused() -> StoreError {
    StoreError("Generated original thread creation is not available.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orchestration::{
        events::EventStore,
        receipts::{Aggregate, ReceiptStore},
    };
    use serde_json::json;

    fn command(scope: &PendingClientThreadCreate) -> Value {
        json!({
            "type":"thread.create", "commandId":scope.create_command(),
            "projectId":scope.project(), "threadId":scope.thread(), "title":"Client-created thread",
            "createdBy":"user", "creationSource":"web", "runtimeMode":"approval-required",
            "interactionMode":"default", "branch":null, "worktreePath":null,
            "modelSelection":{"instanceId":scope.instance(),"model":scope.model()},
        })
    }

    #[test]
    fn client_thread_create_reuses_receipt_and_moves_the_same_ledger() {
        let mut pending = PendingClientThreadCreate::new().unwrap();
        let project = pending.project().clone();
        let thread = pending.thread().clone();
        let command_id = pending.create_command().clone();
        let body = command(&pending);
        let initial = pending.snapshot().unwrap();
        assert_eq!(initial["projects"][0]["id"], project.as_str());
        assert_eq!(initial["threads"], json!([]));

        for field in ["threadId", "projectId", "commandId"] {
            let mut wrong = body.clone();
            wrong[field] = json!(Uuid::new_v4().to_string());
            assert!(
                pending
                    .admit(&ServerCommand::decode_client(&wrong).unwrap())
                    .is_err()
            );
        }
        assert_eq!(pending.snapshot().unwrap(), initial);
        let sequence = pending
            .admit(&ServerCommand::decode_client(&body).unwrap())
            .unwrap();
        assert_eq!(
            pending
                .admit(&ServerCommand::decode_client(&body).unwrap())
                .unwrap(),
            sequence
        );
        let mut conflicting = body.clone();
        conflicting["title"] = json!("Changed on retry");
        assert!(
            pending
                .admit(&ServerCommand::decode_client(&conflicting).unwrap())
                .is_err()
        );

        let created = pending.snapshot().unwrap();
        assert_eq!(created["snapshotSequence"], sequence);
        assert_eq!(created["threads"][0]["id"], thread.as_str());
        pending
            .owner
            .with_store(|store| {
                store.connection().execute_batch(
                    "CREATE TEMP TABLE client_create_same_connection (marker TEXT);
                 INSERT INTO client_create_same_connection VALUES ('owned');",
                )?;
                Ok(())
            })
            .unwrap();

        let handoff = pending.handoff().unwrap();
        assert_eq!(handoff.create_sequence, sequence);
        assert_eq!(handoff.owned.project(), &project);
        assert_eq!(handoff.owned.thread(), &thread);
        let store = handoff.owned.store();
        let probe: String = store
            .connection()
            .query_row(
                "SELECT marker FROM client_create_same_connection",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(probe, "owned");
        let receipt = ReceiptStore::new(store)
            .get(command_id.as_str())
            .unwrap()
            .unwrap();
        assert_eq!(receipt.aggregate_kind, Aggregate::Thread);
        assert_eq!(receipt.command_type, "thread.create");
        assert_eq!(receipt.result_sequence, i64::try_from(sequence).unwrap());
        assert_eq!(
            EventStore::new(store)
                .latest_application_sequence()
                .unwrap(),
            receipt.result_sequence
        );
    }

    #[test]
    fn client_thread_create_cannot_handoff_without_actual_admission() {
        assert!(PendingClientThreadCreate::new().unwrap().handoff().is_err());
    }
}
