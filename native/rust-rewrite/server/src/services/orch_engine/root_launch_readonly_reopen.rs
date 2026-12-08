//! Physical retirement proof for an already transferred private launch. This
//! does not prove a terminal run by itself; the launch settlement reader must
//! prove the complete ledger on both connections.

use super::{
    DATABASE_FILE, FileIdentity, check_closed_file, close_and_read_same_file, directory_identities,
    identity, private_root, refused, store_path,
};
use crate::services::{
    orch_engine::{
        dormant_shell_owner::root_launch_admission::root_launch_transfer::PreparingRootLaunchParts,
        ids::{CommandId, ThreadId},
    },
    orchestration::{
        db::{Store, Stored},
        receipts::{Aggregate, ReceiptStore},
    },
};
use std::path::PathBuf;

/// A file witness minted from the sole private launch writer before terminal
/// settlement. It captures that writer's mount, inode and original receipt.
pub(in crate::services::orch_engine) struct PrivateRootLaunchFile {
    root: PathBuf,
    database: PathBuf,
    directories: [FileIdentity; 3],
    file: FileIdentity,
    launch: CommandId,
    thread: ThreadId,
    sequence: i64,
    accepted_at: String,
}

impl PrivateRootLaunchFile {
    pub(in crate::services::orch_engine) fn capture(
        parts: &PreparingRootLaunchParts,
    ) -> Stored<Self> {
        let root = parts
            .directory
            .path()
            .canonicalize()
            .map_err(|_| refused())?;
        let database = root.join("state").join(DATABASE_FILE);
        if parts.cwd != root.join("workspace")
            || !private_root(&root)
            || store_path(&parts.store).as_deref() != Some(database.as_path())
        {
            return Err(refused());
        }
        let sequence = i64::try_from(parts.sequence).map_err(|_| refused())?;
        if !(1..=9_007_199_254_740_991).contains(&sequence) {
            return Err(refused());
        }
        let result = Self {
            directories: directory_identities(&root)?,
            file: identity(&database, false)?,
            root,
            database,
            launch: parts.command.clone(),
            thread: parts.thread.clone(),
            sequence,
            accepted_at: Self::launch_receipt(
                &parts.store,
                &parts.command,
                &parts.thread,
                sequence,
            )?,
        };
        result.require_identity()?;
        Ok(result)
    }

    /// The verifier must read the exact launch/release, Start disposition,
    /// provider turn and all three positioned terminal items from the
    /// supplied Store, and return only inert data. The caller must first
    /// retire any provider, outbox, and other live handles. This consumes the
    /// only private launch Store and its temporary directory.
    pub(in crate::services::orch_engine) fn reopen_equal<T: PartialEq>(
        self,
        parts: PreparingRootLaunchParts,
        read: impl Fn(&Store) -> Stored<T>,
    ) -> Stored<T> {
        if parts.directory.path().canonicalize().ok().as_deref() != Some(self.root.as_path())
            || store_path(&parts.store).as_deref() != Some(self.database.as_path())
            || parts.cwd != self.root.join("workspace")
            || self.launch != parts.command
            || self.thread != parts.thread
            || i64::try_from(parts.sequence).ok() != Some(self.sequence)
        {
            return Err(refused());
        }
        self.require_identity()?;
        let verify = |store: &Store| {
            if Self::launch_receipt(store, &self.launch, &self.thread, self.sequence)?
                != self.accepted_at
            {
                return Err(refused());
            }
            read(store)
        };
        let previous = verify(&parts.store)?;
        close_and_read_same_file(
            parts.directory,
            parts.store,
            &self.database,
            || self.require_identity(),
            || {
                self.require_identity()?;
                check_closed_file(&self.database, &self.file)
            },
            |store| {
                let reopened = verify(store)?;
                if reopened != previous {
                    return Err(refused());
                }
                Ok(reopened)
            },
        )
    }

    fn require_identity(&self) -> Stored<()> {
        if !private_root(&self.root)
            || directory_identities(&self.root)? != self.directories
            || identity(&self.database, false)? != self.file
            || self.database.canonicalize().ok().as_deref() != Some(self.database.as_path())
        {
            return Err(refused());
        }
        Ok(())
    }

    fn launch_receipt(
        store: &Store,
        launch: &CommandId,
        thread: &ThreadId,
        sequence: i64,
    ) -> Stored<String> {
        let row = ReceiptStore::new(store)
            .get(launch.as_str())?
            .ok_or_else(refused)?;
        if row.command_id != launch.as_str()
            || row.aggregate_kind != Aggregate::Thread
            || row.aggregate_id != thread.as_str()
            || row.command_type != "thread.create"
            || row.result_sequence != sequence
            || row.status != "accepted"
            || row.error.is_some()
        {
            return Err(refused());
        }
        Ok(row.accepted_at)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::cell::Cell;
    use uuid::Uuid;

    use super::*;
    use crate::services::orch_engine::{
        command::ServerCommand, dormant_shell_owner::DormantShellOwner, ids::MessageId,
    };

    // Physical-only test on a real prepared launch, not a synthetic claim
    // that terminal completion already exists.
    fn prepared() -> PreparingRootLaunchParts {
        let owner = DormantShellOwner::new().unwrap();
        let thread = ThreadId::new(Uuid::new_v4().to_string());
        let launch = CommandId::new(Uuid::new_v4().to_string());
        let message = MessageId::new(Uuid::new_v4().to_string());
        let create = ServerCommand::decode_client(&json!({
            "type":"thread.create", "commandId":launch, "threadId":thread,
            "projectId":owner.project_id(), "title":"Private physical launch reopen",
            "createdBy":"user", "creationSource":"web", "runtimeMode":"approval-required",
            "interactionMode":"default", "branch":null, "worktreePath":null,
            "modelSelection":{"instanceId":owner.provider_instance(),"model":owner.model()}
        }))
        .unwrap();
        let text = "Persisted fixture prompt";
        let admitted = owner
            .admit_private_root_launch(&thread, &launch, &create, &message, text)
            .unwrap();
        owner
            .into_preparing_root_launch_seed(&create, &message, text, admitted.sequence)
            .unwrap()
            .into_parts()
    }

    #[test]
    fn private_launch_reopen_compares_same_file_readonly_and_refuses_drift() {
        let parts = prepared();
        let file = PrivateRootLaunchFile::capture(&parts).unwrap();
        let steps = Cell::new(0);
        let sql = |store: &Store| {
            let step = steps.get();
            steps.set(step + 1);
            if step == 1 {
                let db = store.connection();
                let query_only: i64 = db.pragma_query_value(None, "query_only", |r| r.get(0))?;
                assert_eq!(query_only, 1);
                assert!(
                    db.execute("DELETE FROM orchestration_command_receipts", [])
                        .is_err()
                );
            }
            Ok(store.connection().query_row(
                "SELECT count(*) FROM orchestration_v2_turn_item_positions",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        };
        assert_eq!(file.reopen_equal(parts, sql).unwrap(), 2);
        assert_eq!(steps.get(), 2);

        let parts = prepared();
        let file = PrivateRootLaunchFile::capture(&parts).unwrap();
        let steps = Cell::new(0);
        assert!(
            file.reopen_equal(parts, |_| {
                let value = steps.get();
                steps.set(value + 1);
                Ok(value)
            })
            .is_err()
        );
        assert_eq!(steps.get(), 2);

        let parts = prepared();
        let file = PrivateRootLaunchFile::capture(&parts).unwrap();
        parts
            .store
            .connection()
            .execute(
                "UPDATE orchestration_command_receipts SET result_sequence=1 WHERE command_id=?1",
                [parts.command.as_str()],
            )
            .unwrap();
        assert!(
            file.reopen_equal(parts, |_| -> Stored<()> {
                panic!("drift must refuse before reading")
            })
            .is_err()
        );
    }
}
