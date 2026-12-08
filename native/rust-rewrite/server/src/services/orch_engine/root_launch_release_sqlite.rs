//! Atomic release of an attested disposable launch. No provider owner receives
//! this store, and this seam does not dispatch or wake its isolated outbox.
#[path = "root_launch_start_fence.rs"]
pub(in crate::services::orch_engine) mod start_fence;
#[path = "root_launch_running_facts.rs"]
pub(in crate::services::orch_engine) mod running_facts;

use rusqlite::{Transaction, TransactionBehavior};

use super::*;
use crate::services::orch_engine::{
    ids::{CheckpointScopeId, EffectId, NodeId, RunAttemptId},
    outbox_sqlite::SqliteOutbox,
    root_launch_prepare::{RootLaunchPreparation, plan_root_launch_release},
    state::{ThreadState, record_id},
    store_sqlite::agent_event,
};

/// Retains ownership of the one disposable ledger. A future launch-specific
/// owner must validate the original launch and release receipts and the effect
/// before consuming it. It cannot be converted into an ordinary Start owner.
pub(in crate::services::orch_engine) struct ReleasedRootLaunch {
    seed: PreparingRootLaunchSeed,
    command: CommandId,
    sequence: u64,
    witness: ReleaseWitness,
}

struct ReleaseWitness {
    sequence: u64,
    occurred_at: Timestamp,
    effect: EffectId,
    payloads: [Value; 4],
}

/// Read-only witness borrowing the one already committed private release.
/// Neither the transport nor any other owner can fabricate one from IDs.
pub(crate) struct ReleasedRootLaunchWireIdentity<'a>(&'a ReleasedRootLaunch);

impl ReleasedRootLaunch {
    pub(in crate::services::orch_engine) fn wire_identity(
        &self,
    ) -> ReleasedRootLaunchWireIdentity<'_> {
        ReleasedRootLaunchWireIdentity(self)
    }
}

impl ReleasedRootLaunchWireIdentity<'_> {
    /// Call before opening an injected transport, and again at construction.
    pub(crate) fn matching_thread(
        &self,
        instance: &ProviderInstanceId,
        input: &crate::services::orch_engine::provider::OpenSessionInput,
        cwd: &str,
    ) -> Option<&ProviderThreadId> {
        let parts = &self.0.seed.0;
        let recorded_model = parts.preparing["thread"]["modelSelection"].as_object()?;
        let thread_key = parts.provider_thread.as_str();
        (parts.sequence < self.0.sequence
            && &parts.instance == instance
            && input.thread_id == parts.thread
            && input.provider_session_id == parts.provider_session
            && input.runtime_policy.is_empty()
            && input.rest.is_empty()
            && &input.model_selection == recorded_model
            && parts.cwd.to_str() == Some(cwd)
            && !thread_key.is_empty()
            && thread_key.len() <= 512
            && thread_key.trim() == thread_key
            && !thread_key.chars().any(char::is_control))
        .then_some(&parts.provider_thread)
    }
}

impl PreparingRootLaunchSeed {
    pub(in crate::services::orch_engine) fn release_private_root(
        self,
    ) -> Stored<ReleasedRootLaunch> {
        let command = CommandId::new(format!("{}:release", self.0.command));
        let scope = CheckpointScopeId::new(format!(
            "checkpoint-scope:thread:{}:name:root",
            super::super::part(self.0.thread.as_str())
        ));
        let witness = commit(&self.0, &command, &scope, &Timestamp::now())?;
        Ok(ReleasedRootLaunch {
            seed: self,
            command,
            sequence: witness.sequence,
            witness,
        })
    }
}

fn records(snapshot: &Value, field: &str) -> Stored<Vec<Value>> {
    snapshot[field].as_array().cloned().ok_or_else(refused)
}

fn id(row: &Value) -> Stored<&str> {
    record_id(row).ok_or_else(refused)
}

fn commit(
    seed: &PreparingRootLaunchParts,
    release: &CommandId,
    checkpoint: &CheckpointScopeId,
    now: &Timestamp,
) -> Stored<ReleaseWitness> {
    let tx = Transaction::new_unchecked(seed.store.connection(), TransactionBehavior::Immediate)?;
    let receipts = ReceiptStore::on_connection(&tx);
    let launch = receipts.get(seed.command.as_str())?.ok_or_else(refused)?;
    if launch.aggregate_kind != Aggregate::Thread
        || launch.aggregate_id != seed.thread.as_str()
        || launch.command_type != "thread.create"
        || launch.status != "accepted"
        || launch.error.is_some()
        || safe_sequence(launch.result_sequence)? != seed.sequence
        || receipts.get(release.as_str())?.is_some()
    {
        return Err(refused());
    }

    let p = &seed.preparing;
    let [node] = p["nodes"].as_array().ok_or_else(refused)?.as_slice() else {
        return Err(refused());
    };
    let [attempt] = p["attempts"].as_array().ok_or_else(refused)?.as_slice() else {
        return Err(refused());
    };
    let snapshot = ThreadState {
        thread: Some(p["thread"].clone()),
        runs: records(p, "runs")?,
        attempts: records(p, "attempts")?,
        nodes: records(p, "nodes")?,
        provider_threads: records(p, "providerThreads")?,
        messages: records(p, "messages")?,
        turn_items: records(p, "turnItems")?,
        updated_at: Timestamp::new(p["updatedAt"].as_str().ok_or_else(refused)?),
        ..Default::default()
    };
    fence(&tx, seed, &snapshot, launch.result_sequence)?;
    let root = NodeId::new(id(node)?);
    let attempt = RunAttemptId::new(id(attempt)?);
    let plan = plan_root_launch_release(
        &snapshot,
        &RootLaunchPreparation {
            project: &seed.project,
            thread: &seed.thread,
            launch: &seed.command,
            release,
            run: &seed.run,
            attempt: &attempt,
            root: &root,
            message: &seed.message,
            provider_thread: &seed.provider_thread,
            provider_session: &seed.provider_session,
            provider_instance: &seed.instance,
            checkpoint_scope: checkpoint,
            cwd: &seed.cwd,
        },
        now,
        &mut IdAllocator::random(),
    )
    .map_err(|_| refused())?;
    let appended = EventStore::append_in_transaction(
        &tx,
        Some(plan.command.command_id().as_str()),
        &plan.events.iter().map(agent_event).collect::<Vec<_>>(),
    )?;
    let [_, _, _, terminal] = appended.as_slice() else {
        return Err(refused());
    };
    let sequence = safe_sequence(terminal.sequence)?;
    let payloads = plan.events.map(|event| event.payload);
    let [checkpoint, node, preparation, run] = &payloads;
    let thread = seed.thread.as_str();
    let provider = seed.provider_thread.as_str();
    let run_id = seed.run.as_str();
    if tx.execute(
        "INSERT INTO orchestration_v2_projection_checkpoint_scopes
         (scope_id,thread_id,run_id,node_id,provider_thread_id,kind,ordinal_within_parent,
          advances_app_run_count,created_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,'root_run',0,1,?6,?7)",
        params![id(checkpoint)?, thread, run_id, root.as_str(), provider, now.as_str(), checkpoint.to_string()],
    )? != 1 || tx.execute(
        "UPDATE orchestration_v2_projection_nodes SET payload_json=?1,checkpoint_scope_id=?6
         WHERE node_id=?2 AND thread_id=?3 AND run_id=?4 AND provider_thread_id=?5 AND status='pending'
           AND checkpoint_scope_id IS NULL",
        params![node.to_string(), root.as_str(), thread, run_id, provider, id(checkpoint)?],
    )? != 1 || tx.execute(
        "UPDATE orchestration_v2_projection_turn_items
         SET status='completed',updated_at=?1,payload_json=?2
         WHERE turn_item_id=?3 AND thread_id=?4 AND run_id=?5 AND node_id=?6 AND provider_thread_id=?7
           AND ordinal=1000002 AND type='command_execution' AND status='running'",
        params![now.as_str(), preparation.to_string(), id(preparation)?, thread, run_id, root.as_str(), provider],
    )? != 1 || tx.execute(
        "UPDATE orchestration_v2_projection_runs SET status='starting',payload_json=?1
         WHERE run_id=?2 AND thread_id=?3 AND provider_thread_id=?4 AND status='preparing'",
        params![run.to_string(), run_id, thread, provider],
    )? != 1 {
        return Err(refused());
    }
    SqliteOutbox::enqueue_in(
        &tx,
        std::slice::from_ref(&plan.effect),
        now.as_str().parse().map_err(|_| refused())?,
    )?;
    if !receipts.insert_if_absent(&accepted(
        release,
        Aggregate::Thread,
        thread,
        "prepared-run.release",
        now.as_str().to_owned(),
        terminal.sequence,
    ))? {
        return Err(refused());
    }
    // enqueue_in is idempotent by design; do not accept an ignored insert.
    let inserted: bool = tx.query_row(
        "SELECT
           (SELECT COUNT(*) FROM orchestration_v2_effect_outbox)=1
           AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3 AND effect_type='provider-turn.start'
               AND status='pending' AND attempt_count=0 AND payload_json=?4)",
        params![plan.effect.id.as_str(), release.as_str(), thread, plan.effect.request.to_wire().to_string()],
        |row| row.get(0),
    )?;
    if !inserted {
        return Err(refused());
    }
    tx.commit()?;
    Ok(ReleaseWitness {
        sequence,
        occurred_at: now.clone(),
        effect: plan.effect.id,
        payloads,
    })
}

fn fence(
    tx: &Transaction<'_>,
    seed: &PreparingRootLaunchParts,
    snapshot: &ThreadState,
    sequence: i64,
) -> Stored<()> {
    let thread = seed.thread.as_str();
    let pristine: bool = tx.query_row(
        "SELECT
         (SELECT COUNT(*) FROM orchestration_events)=9
         AND (SELECT MAX(sequence) FROM orchestration_events)=?1
         AND (SELECT COUNT(*) FROM orchestration_command_receipts)=2
         AND (SELECT COUNT(*) FROM orchestration_events WHERE command_id=?2 AND aggregate_kind='thread'
             AND stream_id=?3 AND actor_kind='server' AND application_event_version=2)=8
         AND EXISTS(SELECT 1 FROM orchestration_events WHERE sequence=?1 AND command_id=?2 AND stream_id=?3
             AND stream_version=7 AND event_type='turn-item.updated')
         AND EXISTS (SELECT 1 FROM projection_projects
             WHERE project_id=?4 AND workspace_root=?5 AND archived_at IS NULL AND deleted_at IS NULL)
         AND (SELECT COUNT(*) FROM orchestration_v2_turn_item_positions)=2
         AND NOT EXISTS (
           SELECT 1 FROM orchestration_v2_effect_outbox
           UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
           UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_sessions
           UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
           UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns
           UNION ALL SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention'
         )",
        params![sequence, seed.command.as_str(), thread, seed.project.as_str(), seed.cwd.to_str().ok_or_else(refused)?],
        |row| row.get(0),
    )?;
    if !pristine {
        return Err(refused());
    }
    let verify = |sql: &str, rows: &[Value]| -> Stored<()> {
        for row in rows {
            let actual = tx.query_row(sql, params![id(row)?, thread], |r| r.get::<_, String>(0))?;
            if actual.len() > 65_536
                || serde_json::from_str::<Value>(&actual).map_err(|_| refused())? != *row
            {
                return Err(refused());
            }
        }
        Ok(())
    };
    verify(
        "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND thread_id=?2 AND archived_at IS NULL AND deleted_at IS NULL",
        std::slice::from_ref(snapshot.thread.as_ref().ok_or_else(refused)?),
    )?;
    verify(
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1 AND thread_id=?2 AND status='not_loaded'",
        &snapshot.provider_threads,
    )?;
    verify(
        "SELECT payload_json FROM orchestration_v2_projection_runs WHERE run_id=?1 AND thread_id=?2 AND status='preparing'",
        &snapshot.runs,
    )?;
    verify(
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts WHERE attempt_id=?1 AND thread_id=?2 AND status='pending'",
        &snapshot.attempts,
    )?;
    verify(
        "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE node_id=?1 AND thread_id=?2 AND status='pending'",
        &snapshot.nodes,
    )?;
    verify(
        "SELECT payload_json FROM orchestration_v2_projection_messages WHERE message_id=?1 AND thread_id=?2 AND role='user' AND streaming=0",
        &snapshot.messages,
    )?;
    verify(
        "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
            JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
            WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND (
                (i.ordinal=1000001 AND i.type='user_message' AND i.status='completed')
                OR (i.ordinal=1000002 AND i.type='command_execution' AND i.status='running')
            )",
        &snapshot.turn_items,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn seed() -> PreparingRootLaunchSeed {
        let owner = DormantShellOwner::new().unwrap();
        let thread = ThreadId::new(Uuid::new_v4().to_string());
        let command = CommandId::new(Uuid::new_v4().to_string());
        let message = MessageId::new(Uuid::new_v4().to_string());
        let create = ServerCommand::decode_client(&json!({
            "type":"thread.create","commandId":command,"threadId":thread,"projectId":owner.project_id(),
            "title":"Preparing root launch","createdBy":"user","creationSource":"web",
            "runtimeMode":"approval-required","interactionMode":"default","branch":null,
            "worktreePath":null,"modelSelection":{"instanceId":owner.provider_instance(),"model":owner.model()}
        })).unwrap();
        let text = "The bound first message";
        let admitted = owner
            .admit_private_root_launch(&thread, &command, &create, &message, text)
            .unwrap();
        owner
            .into_preparing_root_launch_seed(&create, &message, text, admitted.sequence)
            .unwrap()
    }

    #[test]
    fn released_root_wire_identity_keeps_the_preallocated_thread_and_rejects_drift() {
        use crate::services::orch_engine::provider::OpenSessionInput;

        let released = seed().release_private_root().unwrap();
        let parts = &released.seed.0;
        let proof = released.wire_identity();
        let mut input = OpenSessionInput {
            thread_id: parts.thread.clone(),
            provider_session_id: parts.provider_session.clone(),
            model_selection: parts.preparing["thread"]["modelSelection"]
                .as_object()
                .unwrap()
                .clone(),
            runtime_policy: Default::default(),
            rest: Default::default(),
        };
        let cwd = parts.cwd.to_str().unwrap();
        assert_eq!(
            proof.matching_thread(&parts.instance, &input, cwd),
            Some(&parts.provider_thread)
        );
        assert_ne!(
            parts.provider_thread.as_str(),
            format!("wire-acp:{}", parts.provider_session)
        );
        assert!(
            proof
                .matching_thread(&parts.instance, &input, "/another")
                .is_none()
        );
        input.provider_session_id = ProviderSessionId::new("another-session");
        assert!(
            proof
                .matching_thread(&parts.instance, &input, cwd)
                .is_none()
        );
        input.provider_session_id = parts.provider_session.clone();
        input
            .model_selection
            .insert("model".into(), json!("another-model"));
        assert!(
            proof
                .matching_thread(&parts.instance, &input, cwd)
                .is_none()
        );
    }

    #[test]
    fn private_release_atomically_records_four_facts_and_one_isolated_start_effect() {
        let seed = seed();
        let conn = seed.0.store.connection();
        let original = seed.0.sequence;
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_release BEFORE INSERT ON orchestration_v2_effect_outbox
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
        )
        .unwrap();
        let release = CommandId::new("rollback");
        let checkpoint = CheckpointScopeId::new("rollback-checkpoint");
        assert!(commit(&seed.0, &release, &checkpoint, &Timestamp::now()).is_err());
        let state: (u64, String, u64, u64) = conn
            .query_row(
                "SELECT (SELECT MAX(sequence) FROM orchestration_events),
               (SELECT status FROM orchestration_v2_projection_runs),
               (SELECT count(*) FROM orchestration_v2_projection_checkpoint_scopes),
               (SELECT count(*) FROM orchestration_v2_effect_outbox)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(state, (original, "preparing".into(), 0, 0));
        assert!(
            ReceiptStore::on_connection(conn)
                .get("rollback")
                .unwrap()
                .is_none()
        );
        conn.execute_batch("DROP TRIGGER fail_release").unwrap();
        let released = seed.release_private_root().unwrap();
        let conn = released.seed.0.store.connection();
        let release = ReceiptStore::on_connection(conn)
            .get(released.command.as_str())
            .unwrap()
            .unwrap();
        assert_eq!(release.command_type, "prepared-run.release");
        assert_eq!(
            safe_sequence(release.result_sequence).unwrap(),
            released.sequence
        );
        assert!(released.sequence > original);
        let stored: (u64, String, String, String, u64, String, String) = conn.query_row(
            "SELECT (SELECT count(*) FROM orchestration_events WHERE command_id=?1),
               (SELECT status FROM orchestration_v2_projection_runs),
               (SELECT status FROM orchestration_v2_projection_turn_items WHERE ordinal=1000002),
               (SELECT status FROM orchestration_v2_effect_outbox WHERE command_id=?1),
               (SELECT count(*) FROM orchestration_v2_turn_item_positions),
               (SELECT json_extract(payload_json,'$.workspacePreparation.type') FROM orchestration_v2_projection_runs),
               (SELECT checkpoint_scope_id FROM orchestration_v2_projection_nodes)",
            [released.command.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        ).unwrap();
        assert_eq!(
            stored,
            (
                4,
                "starting".into(),
                "completed".into(),
                "pending".into(),
                2,
                "root".into(),
                format!(
                    "checkpoint-scope:thread:{}:name:root",
                    released.seed.0.thread
                )
            )
        );
        assert!(
            commit(
                &released.seed.0,
                &released.command,
                &checkpoint,
                &Timestamp::now()
            )
            .is_err()
        );
    }
}
