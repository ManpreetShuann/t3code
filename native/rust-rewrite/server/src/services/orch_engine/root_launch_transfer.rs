//! Consume a disposable dormant owner only after attesting its exact first
//! root launch. The seed opens no new connection and does not start a peer.

#[path = "root_launch_release_sqlite.rs"]
pub(in crate::services::orch_engine) mod release;
pub(crate) use release::ReleasedRootLaunchWireIdentity;

use super::{
    super::super::ids::{ProviderSessionId, ProviderThreadId},
    *,
};

pub(in crate::services::orch_engine) struct PreparingRootLaunchSeed(PreparingRootLaunchParts);

pub(in crate::services::orch_engine) struct PreparingRootLaunchParts {
    // Fields remain in ownership order: drop the SQLite connection before the
    // directory containing it. No live Store handle survives this move.
    pub store: Store,
    pub project: ProjectId,
    pub thread: ThreadId,
    pub command: CommandId,
    pub sequence: u64,
    preparing: Value,
    pub message: MessageId,
    pub run: RunId,
    pub provider_thread: ProviderThreadId,
    pub provider_session: ProviderSessionId,
    pub instance: ProviderInstanceId,
    pub project_command: CommandId,
    pub cwd: PathBuf,
    pub directory: tempfile::TempDir,
}

impl PreparingRootLaunchSeed {
    pub(in crate::services::orch_engine) fn into_parts(self) -> PreparingRootLaunchParts {
        self.0
    }
}

impl DormantShellOwner {
    /// The caller supplies the exact original verified command and scoped
    /// first message; no newly supplied path is ever opened.
    pub(in crate::services::orch_engine) fn into_preparing_root_launch_seed(
        self,
        create: &ServerCommand,
        message: &MessageId,
        text: &str,
        accepted_sequence: u64,
    ) -> Stored<PreparingRootLaunchSeed> {
        let checked = Create::checked(&self, create)?;
        let (admitted, provider_thread) = self.with_store(|store| {
            let tx = store.connection().unchecked_transaction()?;
            if !self.project_is_active(&tx)? {
                return Err(refused());
            }
            let receipt = ReceiptStore::on_connection(&tx)
                .get(create.command_id().as_str())?
                .ok_or_else(refused)?;
            let admitted = prove_replay(&tx, &self, create, &checked, message, text, &receipt)?;
            let pristine: bool = tx.query_row(
                "SELECT
                 (SELECT count(*) FROM orchestration_events)=9
                 AND (SELECT max(sequence) FROM orchestration_events)=?1
                 AND (SELECT count(*) FROM orchestration_command_receipts)=2
                 AND (SELECT count(*) FROM orchestration_v2_projection_threads)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_provider_threads)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_runs)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_run_attempts)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_nodes)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_messages)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_turn_items)=2
                 AND NOT EXISTS (
                   SELECT 1 FROM orchestration_v2_effect_outbox
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_sessions
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
                   UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns
                   UNION ALL SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention'
                 )",
                [receipt.result_sequence],
                |r| r.get(0),
            )?;
            if admitted.sequence != accepted_sequence || !pristine {
                return Err(refused());
            }
            // The exact receipt verifier already proved the indexed rows
            // and pinned position table in this same transaction.
            let [provider_thread] = admitted.projection["providerThreads"]
                .as_array()
                .ok_or_else(refused)?
                .as_slice()
            else {
                return Err(refused());
            };
            let provider_thread =
                ProviderThreadId::new(provider_thread["id"].as_str().ok_or_else(refused)?);
            tx.commit()?;
            Ok((admitted, provider_thread))
        })?;
        Ok(PreparingRootLaunchSeed(PreparingRootLaunchParts {
            store: self.store.into_inner().map_err(|_| refused())?,
            project: self.project,
            thread: create.thread_id().clone(),
            command: create.command_id().clone(),
            sequence: admitted.sequence,
            preparing: admitted.projection,
            message: message.clone(),
            run: admitted.run,
            provider_thread,
            provider_session: ProviderSessionId::new(admitted.provider_session_id),
            instance: self.instance,
            project_command: self.project_command,
            cwd: self.workspace,
            directory: self._directory,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preparing_root_launch_transfers_same_ledger_and_refuses_projection_drift() {
        for drift in [false, true] {
            let owner = DormantShellOwner::new().unwrap();
            let thread = ThreadId::new(Uuid::new_v4().to_string());
            let command = CommandId::new(Uuid::new_v4().to_string());
            let message = MessageId::new(Uuid::new_v4().to_string());
            let create = ServerCommand::decode_client(&json!({
                "type":"thread.create","commandId":command,"threadId":thread,"projectId":owner.project,
                "title":"Transfer preparing root launch","createdBy":"user","creationSource":"web",
                "runtimeMode":"approval-required","interactionMode":"default","branch":null,
                "worktreePath":null,"modelSelection":{"instanceId":owner.instance,"model":MODEL}
            })).unwrap();
            let text = "The exact persisted first message";
            let admitted = owner
                .admit_private_root_launch(&thread, &command, &create, &message, text)
                .unwrap();
            if drift {
                owner.with_store(|store| {
                    store.connection().execute(
                        "UPDATE orchestration_v2_projection_runs SET status='running' WHERE run_id=?1",
                        [admitted.run.as_str()],
                    )?;
                    Ok(())
                }).unwrap();
            }
            let transferred =
                owner.into_preparing_root_launch_seed(&create, &message, text, admitted.sequence);
            if drift {
                assert!(transferred.is_err());
                continue;
            }
            let parts = transferred.unwrap().into_parts();
            assert_eq!(parts.command, command);
            assert_eq!(parts.thread, thread);
            assert_eq!(parts.message, message);
            assert_eq!(parts.run, admitted.run);
            assert_eq!(parts.sequence, admitted.sequence);
            assert_eq!(
                parts.provider_session.as_str(),
                admitted.provider_session_id
            );
            let (native, session, status): (String, String, String) = parts.store.connection().query_row(
                "SELECT provider_thread_id, provider_session_id, status FROM orchestration_v2_projection_provider_threads",
                [],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
            ).unwrap();
            assert_eq!(parts.provider_thread.as_str(), native);
            assert_eq!(parts.provider_session.as_str(), session);
            assert_eq!(status, "not_loaded");
        }
    }
}
