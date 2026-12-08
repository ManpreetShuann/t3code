//! Atomic private first-launch activation; never invokes a provider or ACKs
//! the Start lease. The caller must still own the exact observed ACP peer.

use super::*;
use crate::services::{
    orch_engine::{
        bound_acp_start::BoundAcpStart,
        event::StoredEvent,
        project_run_start_sqlite::project_started_root_run,
        project_session_binding_sqlite::{SessionBindingTarget, project_ready_session_binding},
        run_start_sqlite::write_ordinary_root_start_in,
    },
    orchestration::events::EventStore,
};

impl ClaimedRootLaunchStart {
    pub(in crate::services::orch_engine) fn persist_private_launch_running(
        &self,
        witnessed: &BoundAcpStart,
        confirmed_model: &str,
        started_at: &Timestamp,
    ) -> Stored<u64> {
        let sealed = &self.released;
        let seed = &sealed.seed.0;
        let tx =
            Transaction::new_unchecked(seed.store.connection(), TransactionBehavior::Immediate)?;
        sealed.verify_start_in(&tx, Some(&self.lease))?;

        // The same transaction proved every persisted projection equal to
        // these sealed release facts and checked their indexed identities.
        let released_at = &sealed.witness.occurred_at;
        let snapshot = super::super::running_facts::exact_released_projection(sealed, released_at)?;
        let [attempt] = snapshot.attempts.as_slice() else {
            return Err(refused());
        };
        let [node] = snapshot.nodes.as_slice() else {
            return Err(refused());
        };
        let attempt = RunAttemptId::new(id(attempt)?);
        let root = NodeId::new(id(node)?);
        let target = RunStartTarget {
            thread: &seed.thread,
            run: &seed.run,
            attempt: &attempt,
            root_node: &root,
            provider_thread: &seed.provider_thread,
            provider_session: &seed.provider_session,
            instance: &seed.instance,
            driver: "acp",
        };
        let facts = super::super::running_facts::plan_root_launch_running_facts(
            sealed,
            &snapshot,
            witnessed,
            confirmed_model,
            released_at,
            started_at,
            &mut IdAllocator::random(),
        )?;

        let ready = &facts.start[0].payload;
        let updated = ready["updatedAt"].as_str().ok_or_else(refused)?;
        let ready_json = serde_json::to_string(ready).map_err(|_| refused())?;
        // Identity and contents were checked against the sealed reservation
        // and observed peer. A duplicate row aborts rather than overwrites.
        if tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_sessions
              (provider_session_id,thread_id,provider,status,model,updated_at,payload_json,
               driver,provider_instance_id)
             VALUES (?1,?2,?3,'ready',?4,?5,?6,'acp',?3)",
            params![
                seed.provider_session.as_str(),
                seed.thread.as_str(),
                seed.instance.as_str(),
                ready["model"].as_str(),
                updated,
                ready_json
            ],
        )? != 1
        {
            return Err(refused());
        }

        let facts_written = write_ordinary_root_start_in(&tx, target, &facts.start, |tx, rows| {
            project_started_root_run(tx, &target, rows)
        })?;
        let rows = EventStore::append_in_transaction(&tx, None, &[agent_event(&facts.attachment)])?;
        let [attachment] = rows.as_slice() else {
            return Err(refused());
        };
        let sequence = safe_sequence(attachment.sequence)?;
        if facts_written.len() != 5
            || facts_written[0].sequence <= sealed.sequence
            || facts_written[4].sequence >= sequence
        {
            return Err(refused());
        }
        project_ready_session_binding(
            &tx,
            &SessionBindingTarget {
                thread: target.thread,
                session: target.provider_session,
                instance: target.instance,
                driver: target.driver,
            },
            &[StoredEvent {
                sequence,
                command_id: None,
                event: facts.attachment,
            }],
        )?;
        tx.commit()?;
        Ok(sequence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_running_write_rolls_back_and_preserves_claim_and_preparation() {
        let grant = super::super::super::tests::seed()
            .release_private_root()
            .unwrap()
            .claim_private_root_start()
            .await
            .unwrap();
        let seed = &grant.released.seed.0;
        let conn = seed.store.connection();
        let now = Timestamp::now();
        let model = seed.preparing["thread"]["modelSelection"]["model"]
            .as_str()
            .unwrap();
        let witnessed = BoundAcpStart::capture(
            &seed.project, &seed.thread, &seed.provider_session, &seed.instance, &seed.cwd,
            &json!({
                "id":seed.provider_session,"driver":"acp","providerInstanceId":seed.instance,
                "status":"ready","cwd":seed.cwd,"model":model,"capabilities":{},
                "createdAt":now,"updatedAt":now,"lastError":null
            }),
            &json!({
                "id":seed.provider_thread,"driver":"acp","providerInstanceId":seed.instance,
                "providerSessionId":seed.provider_session,"appThreadId":seed.thread,"ownerNodeId":null,
                "nativeThreadRef":{"driver":"acp","nativeId":"fixture-peer","strength":"strong"},
                "status":"idle","nativeConversationHeadRef":null,"firstRunOrdinal":null,
                "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,"contextUsage":null,
                "pendingBackgroundTasks":[],
                "createdAt":now,"updatedAt":now
            }),
        ).unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_launch_binding
             BEFORE INSERT ON orchestration_v2_projection_provider_session_bindings
             BEGIN SELECT RAISE(ABORT, 'fixture binding rollback'); END;",
        )
        .unwrap();
        assert!(
            grant
                .persist_private_launch_running(&witnessed, model, &now)
                .is_err()
        );
        grant.require_current_private_root_start().unwrap();
        conn.execute_batch("DROP TRIGGER fail_launch_binding;")
            .unwrap();

        let lease_owner = grant.lease.lease_owner.as_deref().unwrap();
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET lease_owner='fixture-drift'",
            [],
        )
        .unwrap();
        assert!(
            grant
                .persist_private_launch_running(&witnessed, model, &now)
                .is_err()
        );
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET lease_owner=?1",
            [lease_owner],
        )
        .unwrap();
        grant.require_current_private_root_start().unwrap();

        let terminal = grant
            .persist_private_launch_running(&witnessed, model, &now)
            .unwrap();
        assert_eq!(terminal, grant.released.sequence + 6);
        let exact: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
                 WHERE status='running' AND json_extract(payload_json,'$.workspacePreparation.type')='root')
              AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
                 WHERE ordinal=1000002 AND type='command_execution' AND status='completed')
              AND (SELECT COUNT(*) FROM orchestration_v2_projection_provider_session_bindings)=1
              AND (SELECT COUNT(*) FROM orchestration_command_receipts)=3
              AND (SELECT COUNT(*) FROM orchestration_v2_projection_provider_turns)=0
              AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                 WHERE status='running' AND attempt_count=1 AND lease_owner=?1)",
            [lease_owner], |r| r.get(0),
        ).unwrap();
        assert!(exact);
        assert!(
            grant
                .persist_private_launch_running(&witnessed, model, &now)
                .is_err()
        );
    }
}
