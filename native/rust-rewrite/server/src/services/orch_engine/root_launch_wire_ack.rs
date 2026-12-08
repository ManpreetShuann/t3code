//! A private first-launch Start is acknowledged only after the injected ACP
//! peer has completed the exact prompt. The local Running frame alone cannot
//! move the ledger. Final message, provider completion and terminal outcome
//! remain undurable witnesses for the separate terminal transaction.
#[path = "root_launch_terminal_sqlite.rs"]
pub(in crate::services::orch_engine) mod terminal;

use super::*;
use crate::services::orch_engine::{
    event::StoredEvent,
    ids::ProviderTurnId,
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_provider_turn,
        normalize_completed_root_terminal, normalize_running_provider_turn,
    },
    project_running_provider_turn_sqlite::project_running_private_launch,
    provider_turn_sqlite::append_running_provider_turn,
    run_fence_sqlite::require_current_running_attempt,
    start_ack_sqlite::acknowledge_claimed_start_in,
};
use rusqlite::TransactionBehavior;

pub(in crate::services::orch_engine) struct ObservedPrivateRootLaunchStart {
    grant: ClaimedRootLaunchStart,
    peer: OpenedPrivateRootLaunchPeer,
    running: StoredEvent,
    // Exact order from the original owned subscription. No other observer
    // can swap these frames or build this witness from public AdapterEvent.
    tail: [AdapterEvent; 3],
}

impl ObservedPrivateRootLaunchStart {
    pub(in crate::services::orch_engine) fn into_settlement_parts(
        self,
    ) -> (
        ClaimedRootLaunchStart,
        OpenedPrivateRootLaunchPeer,
        StoredEvent,
        [AdapterEvent; 3],
    ) {
        (self.grant, self.peer, self.running, self.tail)
    }
}

impl PendingPrivateRootLaunchPrompt {
    pub(in crate::services::orch_engine) async fn observe_and_ack_private_root_fixture_start(
        mut self,
    ) -> Stored<ObservedPrivateRootLaunchStart> {
        // A missing, lagged, or unexpected frame consumes our sole grant.
        // Do not skip to a later turn or retry a possibly delivered prompt.
        let (running, tail) = tokio::time::timeout(Duration::from_secs(3), async {
            let running = self.frames.recv().await.map_err(|_| refused())?;
            let reply = self.frames.recv().await.map_err(|_| refused())?;
            let completed = self.frames.recv().await.map_err(|_| refused())?;
            let terminal = self.frames.recv().await.map_err(|_| refused())?;
            Ok::<_, StoreError>((running, [reply, completed, terminal]))
        })
        .await
        .map_err(|_| refused())??;

        let stored = self.persist_observed_start(&running, &tail, &mut IdAllocator::random())?;
        Ok(ObservedPrivateRootLaunchStart {
            grant: self.grant,
            peer: self.peer,
            running: stored,
            tail,
        })
    }

    pub(super) fn persist_observed_start(
        &self,
        running: &AdapterEvent,
        tail: &[AdapterEvent; 3],
        ids: &mut IdAllocator,
    ) -> Stored<StoredEvent> {
        let seed = &self.grant.released.seed.0;
        let tx =
            Transaction::new_unchecked(seed.store.connection(), TransactionBehavior::Immediate)?;
        let input = self.grant.read_running_prompt_in(&tx, &self.peer)?;
        let [user, _] = seed.preparing["turnItems"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let exact_items: bool = tx.query_row(
            "SELECT (SELECT count(*) FROM orchestration_v2_projection_turn_items)=2
             AND (SELECT count(*) FROM orchestration_v2_turn_item_positions)=2
             AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests)",
            [],
            |row| row.get(0),
        )?;
        if !exact_items {
            return Err(refused());
        }
        assert_projection(
            &tx,
            "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
             JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
             WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.ordinal=1000001
               AND i.status='completed' AND i.type='user_message'",
            seed.thread.as_str(),
            user,
        )?;
        let bound = &self.peer.binding;
        let turn = ProviderTurnId::new(format!("acp-text-turn:{}:1", input.attempt_id));
        let target = RunStartTarget {
            thread: &seed.thread,
            run: &seed.run,
            attempt: &input.attempt_id,
            root_node: &input.root_node_id,
            provider_thread: &seed.provider_thread,
            provider_session: &seed.provider_session,
            instance: &seed.instance,
            driver: "acp",
        };
        require_current_running_attempt(&tx, target.thread, target.run, target.attempt)?;
        let binding = || TextBinding {
            thread: target.thread,
            run: target.run,
            node: target.root_node,
            driver: target.driver,
            instance: target.instance,
            provider_thread: Some(target.provider_thread),
            provider_turn: Some(&turn),
        };
        let pending = || PendingNativeInputCounts {
            requests: 0,
            nodes: 0,
            turn_items: 0,
        };
        let update = || ProviderTurnUpdateScope {
            attempt: target.attempt,
            ordinal: 1,
            native_turn_id: None,
            native_thread_id: Some(bound.native_session()),
            pending: pending(),
        };
        let [reply, completed, terminal] = tail;
        for e in [running, completed] {
            if e.str_field("threadId") != Some(target.thread.as_str()) {
                return Err(refused());
            }
        }
        let started = bounded_time(running, "startedAt")?;
        let ended = bounded_time(completed, "completedAt")?;
        let now = Timestamp::now();
        if started > ended || ended > now {
            return Err(refused());
        }
        let mut stamp = |at| ProviderTurnEventStamp {
            event_id: ids.next_event_id(),
            raw_event_id: None,
            occurred_at: at,
        };
        let normalized_running = normalize_running_provider_turn(
            binding(),
            target.instance,
            running,
            update(),
            stamp(started.clone()),
        )
        .map_err(|_| refused())?;
        let normalized_completed = normalize_completed_provider_turn(
            binding(),
            target.instance,
            completed,
            update(),
            stamp(ended.clone()),
        )
        .map_err(|_| refused())?;
        let mut expected = normalized_running.payload.clone();
        expected["status"] = json!("completed");
        expected["completedAt"] = json!(ended);
        if normalized_completed.payload != expected
            || !normalize_completed_root_terminal(
                binding(),
                target.instance,
                terminal,
                1,
                pending(),
            )
            .map_err(|_| refused())?
            .is_empty()
        {
            return Err(refused());
        }
        let reply = normalize_assistant_text(
            binding(),
            target.instance,
            reply,
            ids.next_event_id(),
            None,
            ended.clone(),
        )
        .map_err(|_| refused())?;
        if reply.kind.as_str() != "message.updated"
            || reply.payload["id"] != format!("acp-text-reply:{turn}")
            || reply.payload["streaming"] != false
            || reply.payload["createdAt"].as_str() != Some(started.as_str())
            || reply.payload["updatedAt"].as_str() != Some(ended.as_str())
            || reply.payload["text"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.len() > 65_536)
        {
            return Err(refused());
        }

        let stored = append_running_provider_turn(&tx, &normalized_running)?;
        project_running_private_launch(&tx, bound, &target, &turn, std::slice::from_ref(&stored))?;
        acknowledge_claimed_start_in(&tx, &target, &self.grant.lease, &turn, &now)?;
        tx.commit()?;
        Ok(stored)
    }
}

fn bounded_time(event: &AdapterEvent, key: &str) -> Stored<Timestamp> {
    let value = event
        .field("providerTurn")
        .and_then(|row| row[key].as_str())
        .filter(|at| at.len() == 24)
        .ok_or_else(refused)?;
    let time: jiff::Timestamp = value.parse().map_err(|_| refused())?;
    if time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() != value {
        return Err(refused());
    }
    Ok(Timestamp::new(value))
}
