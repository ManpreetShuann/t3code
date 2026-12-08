//! The private first-launch owner settles only the terminal from its original
//! injected ACP subscription. No caller supplies a completion payload or path.
#[cfg(unix)]
#[path = "root_launch_completed_reopen.rs"]
mod completed_reopen;

use super::*;
use crate::services::orch_engine::{
    assistant_text_sqlite::persist_bound_acp_assistant_text_in,
    bound_acp_assistant_item::persist_bound_acp_assistant_item_in,
    bound_acp_run_outcome::{require_bound_running, require_bound_snapshot},
    completion_snapshot_sqlite::{LaunchTerminalEvidence, load_launched_completion_snapshot},
    project_run_completion_sqlite::project_completed_root_run,
    provider_turn_sqlite::persist_completed_provider_turn_in,
    run_completion::{RootCompletionScope, plan_completed_launched_root_run},
    run_completion_sqlite::{CompletionTarget, write_ordinary_root_completion_in},
};

/// Owns the settled disposable ledger, not a writable or runnable service.
pub(in crate::services::orch_engine) struct CompletedPrivateRootLaunch {
    grant: ClaimedRootLaunchStart,
    events: Vec<StoredEvent>,
    #[cfg(unix)]
    file: completed_reopen::PrivateRootLaunchFile,
    #[cfg(unix)]
    running: StoredEvent,
}

impl CompletedPrivateRootLaunch {
    pub(in crate::services::orch_engine) fn events(&self) -> &[StoredEvent] {
        &self.events
    }
}

impl ObservedPrivateRootLaunchStart {
    pub(in crate::services::orch_engine) fn settle_private_root_fixture_completion(
        self,
    ) -> Stored<CompletedPrivateRootLaunch> {
        #[cfg(unix)]
        let file = completed_reopen::PrivateRootLaunchFile::capture(&self.grant.released.seed.0)?;
        let events = self.persist_terminal_in_owned_store()?;
        // The live transport is not part of the completed witness. It cannot
        // be used for another prompt after this transition.
        drop(self.peer);
        Ok(CompletedPrivateRootLaunch {
            grant: self.grant,
            events,
            #[cfg(unix)]
            file,
            #[cfg(unix)]
            running: self.running,
        })
    }

    fn persist_terminal_in_owned_store(&self) -> Stored<Vec<StoredEvent>> {
        let launch = &self.grant.released;
        let seed = &launch.seed.0;
        let bound = self.peer.binding();
        let released_at = &launch.witness.occurred_at;
        let release = super::super::super::super::running_facts::exact_released_projection(
            launch,
            released_at,
        )?;
        let [attempt] = release.attempts.as_slice() else {
            return Err(refused());
        };
        let [node] = release.nodes.as_slice() else {
            return Err(refused());
        };
        let [user, _] = seed.preparing["turnItems"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let attempt = RunAttemptId::new(id(attempt)?);
        let root = NodeId::new(id(node)?);
        let turn = ProviderTurnId::new(format!("acp-text-turn:{attempt}:1"));
        let checkpoint = CheckpointScopeId::new(id(&launch.witness.payloads[0])?);
        let scope = RootCompletionScope {
            thread: &seed.thread,
            run: &seed.run,
            attempt: &attempt,
            root_node: &root,
            provider_thread: &seed.provider_thread,
            provider_turn: &turn,
            checkpoint_scope: &checkpoint,
            instance: &seed.instance,
            driver: "acp",
        };
        let binding = || TextBinding {
            thread: scope.thread,
            run: scope.run,
            node: scope.root_node,
            driver: scope.driver,
            instance: scope.instance,
            provider_thread: Some(scope.provider_thread),
            provider_turn: Some(scope.provider_turn),
        };
        let running = &self.running.event;
        let [reply, provider, terminal] = &self.tail;
        let ended = bounded_time(provider, "completedAt")?;
        let started = running.base.occurred_at.as_str();
        if running.kind.as_str() != "provider-turn.updated"
            || running.thread_id() != scope.thread
            || running.base.run_id.as_ref() != Some(scope.run)
            || running.base.node_id.as_ref() != Some(scope.root_node)
            || running.base.provider_instance_id.as_ref() != Some(scope.instance)
            || running.base.driver.as_deref() != Some(scope.driver)
            || running.base.raw_event_id.is_some()
            || running.payload["status"] != "running"
            || running.payload["ordinal"] != 1
            || running.payload["id"].as_str() != Some(turn.as_str())
            || running.payload["startedAt"].as_str() != Some(started)
            || self.running.command_id.is_some()
            || bound.thread() != scope.thread
            || bound.instance() != scope.instance
            || bound.provider_thread() != scope.provider_thread
            || bound.session() != &seed.provider_session
            || bound.project() != &seed.project
            || provider.str_field("threadId") != Some(scope.thread.as_str())
            || ended < running.base.occurred_at
        {
            return Err(refused());
        }

        let mut ids = IdAllocator::random();
        let completed = normalize_completed_provider_turn(
            binding(),
            scope.instance,
            provider,
            ProviderTurnUpdateScope {
                attempt: scope.attempt,
                ordinal: 1,
                native_turn_id: None,
                native_thread_id: Some(bound.native_session()),
                pending: PendingNativeInputCounts {
                    requests: 0,
                    nodes: 0,
                    turn_items: 0,
                },
            },
            ProviderTurnEventStamp {
                event_id: ids.next_event_id(),
                raw_event_id: None,
                occurred_at: ended.clone(),
            },
        )
        .map_err(|_| refused())?;
        let mut expected = running.payload.clone();
        expected["status"] = json!("completed");
        expected["completedAt"] = json!(ended);
        if completed.payload != expected {
            return Err(refused());
        }
        let mut reply = normalize_assistant_text(
            binding(),
            scope.instance,
            reply,
            ids.next_event_id(),
            None,
            ended.clone(),
        )
        .map_err(|_| refused())?;
        if reply.kind.as_str() != "message.updated"
            || reply.payload["id"] != format!("acp-text-reply:{turn}")
            || reply.payload["streaming"] != false
            || reply.payload["createdAt"].as_str() != Some(started)
            || reply.payload["updatedAt"].as_str() != Some(ended.as_str())
            || reply.payload["text"].as_str().is_none_or(|text| {
                text.trim().is_empty() || text.len() > 65_536 || text.contains('\0')
            })
        {
            return Err(refused());
        }
        let fields = reply.payload.as_object_mut().ok_or_else(refused)?;
        fields.insert("createdBy".into(), Value::from("agent"));
        fields.insert("creationSource".into(), Value::from("provider"));

        let tx =
            Transaction::new_unchecked(seed.store.connection(), TransactionBehavior::Immediate)?;
        self.require_ack_in(&tx, &ended)?;
        require_bound_running(&tx, bound, &scope, &running.payload)?;
        let mut events = persist_bound_acp_assistant_text_in(&tx, &binding(), &attempt, &reply)?;
        let item = persist_bound_acp_assistant_item_in(
            &tx,
            &binding(),
            &attempt,
            &reply,
            ids.next_event_id(),
        )?;
        if item.event.payload["ordinal"] != 1_000_003
            || tx.execute(
                "INSERT INTO orchestration_v2_turn_item_positions (thread_id,turn_item_id,ordinal)
                 VALUES (?1,?2,1000003)",
                params![scope.thread.as_str(), id(&item.event.payload)?],
            )? != 1
        {
            return Err(refused());
        }
        events.push(item);
        events.push(persist_completed_provider_turn_in(
            &tx,
            &binding(),
            &attempt,
            &completed,
        )?);
        let evidence = LaunchTerminalEvidence {
            launch: &seed.command,
            launch_sequence: i64::try_from(seed.sequence).map_err(|_| refused())?,
            release: &launch.command,
            release_sequence: i64::try_from(launch.sequence).map_err(|_| refused())?,
            user,
            preparation: &launch.witness.payloads[2],
            binding: bound,
        };
        let (snapshot, proof) = load_launched_completion_snapshot(&tx, &scope, &evidence)?;
        require_bound_snapshot(&snapshot, bound, &running.payload)?;
        let plan = plan_completed_launched_root_run(
            &snapshot,
            scope,
            scope.instance,
            terminal,
            &ended,
            &mut ids,
            &proof,
        )
        .map_err(|_| refused())?;
        let target = CompletionTarget {
            thread: scope.thread,
            run: scope.run,
            attempt: scope.attempt,
            checkpoint_scope: scope.checkpoint_scope,
        };
        events.extend(write_ordinary_root_completion_in(
            &tx,
            target,
            &plan,
            |tx, rows| project_completed_root_run(tx, &scope, rows),
        )?);
        let captured: bool = tx.query_row(
            "SELECT (SELECT count(*) FROM orchestration_v2_effect_outbox)=2
               AND EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox
                 WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3 AND effect_type='checkpoint.capture'
                   AND status='pending' AND attempt_count=0 AND lease_owner IS NULL AND completed_at IS NULL)",
            params![plan.checkpoint.id.as_str(), plan.checkpoint.command_id.as_str(), scope.thread.as_str()],
            |row| row.get(0),
        )?;
        if !captured {
            return Err(refused());
        }
        tx.commit()?;
        Ok(events)
    }

    fn require_ack_in(&self, tx: &Transaction<'_>, ended: &Timestamp) -> Stored<()> {
        let launch = &self.grant.released;
        let seed = &launch.seed.0;
        let lease = &self.grant.lease;
        let event = &self.running.event;
        if lease.attempt_count != 1
            || lease.id != launch.witness.effect
            || lease.command_id != launch.command
            || lease.thread_id != seed.thread
            || self.running.sequence <= launch.sequence
        {
            return Err(refused());
        }
        let (payload, ack): (String, String) = tx.query_row(
            "SELECT e.payload_json, o.completed_at FROM orchestration_events e
             JOIN orchestration_v2_effect_outbox o ON o.thread_id=e.stream_id
             WHERE e.sequence=?1 AND e.event_id=?2 AND e.stream_id=?3
               AND e.event_type='provider-turn.updated' AND e.stream_version=18
               AND e.aggregate_kind='thread' AND e.actor_kind='server'
               AND e.occurred_at=?4 AND e.command_id IS NULL AND e.correlation_id IS NULL
               AND e.causation_event_id IS NULL AND e.application_event_version=2
               AND octet_length(e.payload_json)<=131072
               AND o.effect_id=?5 AND o.command_id=?6 AND o.effect_type='provider-turn.start'
               AND o.payload_json=?7 AND o.status='succeeded' AND o.attempt_count=1
               AND o.lease_owner IS NULL AND o.lease_expires_at IS NULL AND o.last_error IS NULL
               AND o.completed_at=o.updated_at AND length(o.completed_at)=24
               AND (SELECT count(*) FROM orchestration_events)=20
               AND (SELECT count(*) FROM orchestration_command_receipts)=3
               AND (SELECT count(*) FROM orchestration_v2_effect_outbox)=1",
            params![
                i64::try_from(self.running.sequence).map_err(|_| refused())?,
                event.base.id.as_str(),
                seed.thread.as_str(),
                event.base.occurred_at.as_str(),
                lease.id.as_str(),
                launch.command.as_str(),
                lease.request.to_wire().to_string(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let at = ack.parse::<jiff::Timestamp>().map_err(|_| refused())?;
        if at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() != ack
            || ack.as_str() < lease.updated_at.as_str()
            || ack.as_str() < ended.as_str()
            || serde_json::from_str::<Value>(&payload).map_err(|_| refused())? != event.payload
        {
            return Err(refused());
        }
        Ok(())
    }
}

#[cfg(test)]
pub(in crate::services::orch_engine) fn check_private_terminal_fixture(
    observation: ObservedPrivateRootLaunchStart,
) {
    let conn = observation.grant.released.seed.0.store.connection();
    conn.execute_batch(
        "CREATE TEMP TRIGGER refuse_checkpoint_capture
           BEFORE INSERT ON orchestration_v2_effect_outbox WHEN NEW.effect_type='checkpoint.capture'
           BEGIN SELECT RAISE(ABORT,'late checkpoint refusal'); END",
    )
    .unwrap();
    // The same genuinely observed frames cannot commit a partial suffix.
    assert!(observation.persist_terminal_in_owned_store().is_err());
    let unchanged: bool = conn
        .query_row(
            "SELECT (SELECT count(*) FROM orchestration_events)=20
             AND (SELECT count(*) FROM orchestration_v2_effect_outbox)=1
             AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                  WHERE effect_type='provider-turn.start' AND status='succeeded' AND attempt_count=1)
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE status='running')
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE status='running')
             AND (SELECT count(*) FROM orchestration_v2_projection_messages)=1
             AND (SELECT count(*) FROM orchestration_v2_turn_item_positions)=2",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(unchanged);
    conn.execute_batch("DROP TRIGGER refuse_checkpoint_capture")
        .unwrap();
    let complete = observation
        .settle_private_root_fixture_completion()
        .unwrap();
    assert_eq!(complete.events().len(), 7);
    let conn = complete.grant.released.seed.0.store.connection();
    let committed: bool = conn
        .query_row(
            "SELECT (SELECT count(*) FROM orchestration_events)=27
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE status='completed')
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns
                  WHERE status='completed' AND ordinal=1)
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_messages
                  WHERE role='assistant' AND json_extract(payload_json,'$.text')='One actual fixture reply')
             AND (SELECT count(*) FROM orchestration_v2_turn_item_positions)=3
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
                  WHERE ordinal=1000002 AND type='command_execution' AND status='completed')
             AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
                  WHERE ordinal=1000003 AND type='assistant_message' AND status='completed')
             AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                  WHERE effect_type='checkpoint.capture' AND status='pending' AND attempt_count=0)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(committed);
    #[cfg(unix)]
    {
        let transcript = complete.reopen_private_completed_root().unwrap();
        assert_eq!(transcript[0][0]["role"], "user");
        assert_eq!(transcript[0][1]["text"], "One actual fixture reply");
        assert_eq!(transcript[1][0]["ordinal"], 1_000_001);
        assert_eq!(transcript[1][1]["ordinal"], 1_000_002);
        assert_eq!(transcript[1][2]["ordinal"], 1_000_003);
        assert_eq!(transcript[2]["status"], "completed");
        assert_eq!(
            transcript[3]["nativeThreadRef"]["nativeId"],
            "fixture-launch-prompt"
        );
    }
}
