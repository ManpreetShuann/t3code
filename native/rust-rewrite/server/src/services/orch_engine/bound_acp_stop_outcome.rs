//! Atomic settlement of an exact bound ACP run after confirmed Stop.
//! A durable interrupt claim or command return alone is not terminal evidence.

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::Value;

use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    active_interrupt_ack_sqlite::{
        acknowledge_claimed_bound_second_interrupt_in, acknowledge_claimed_first_interrupt_in,
    },
    bound_acp_continuation_proof::BoundAcpContinuationInput,
    bound_acp_live_assistant_sqlite::{LiveAssistantWitness, close_interrupted_live_assistant_in},
    bound_acp_run_outcome::{
        require_bound_running, require_bound_running_with_existing_pair, require_bound_snapshot,
    },
    bound_acp_second_owner::SecondGenesis,
    bound_acp_start::BoundAcpStart,
    bound_acp_stop_begin::{ConfirmedBoundAcpStop, ConfirmedBoundSecondStop},
    completion_snapshot_sqlite::{
        load_bound_second_interrupted_snapshot, load_ordinary_interrupted_snapshot,
    },
    event::{DomainEvent, StoredEvent},
    ids::{IdAllocator, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_interrupted_bound_acp_continuation, normalize_interrupted_provider_turn,
        normalize_interrupted_root_terminal, normalize_running_bound_acp_continuation,
        normalize_running_provider_turn,
    },
    interrupt_result::InterruptResultBinding,
    provider::AdapterEvent,
    provider_turn_sqlite::persist_interrupted_provider_turn_in,
    run_completion::{
        RootCompletionScope, plan_bound_second_interrupted_root_run, plan_interrupted_root_run,
    },
    run_completion_sqlite::{write_bound_second_root_interruption_in, write_root_interruption_in},
};

/// Observations retained from the same route's own subscription. These are
/// not client inputs. A reply, channel lag, or other terminal disqualifies
/// this path; callers must retain exclusive ownership through settlement.
pub struct BoundAcpStopFrames<'a> {
    pub running: &'a AdapterEvent,
    pub provider: &'a AdapterEvent,
    pub terminal: &'a AdapterEvent,
}

/// Settle an independently observed, reusable interrupted terminal and
/// acknowledge the confirmed Stop generation together. Failure preserves
/// Running and its in-flight Stop claim, without redelivery or reply writes.
pub fn settle_bound_acp_interruption(
    store: &Store,
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    confirmed: ConfirmedBoundAcpStop<'_>,
    frames: BoundAcpStopFrames<'_>,
    acknowledged_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_first_interruption(
        store,
        start,
        scope,
        confirmed,
        frames,
        acknowledged_at,
        ids,
        None,
    )
}

/// Only a witnessed original Stop may close a previously committed prefix.
#[allow(clippy::too_many_arguments)]
pub(super) fn settle_bound_acp_live_interruption(
    store: &Store,
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    confirmed: ConfirmedBoundAcpStop<'_>,
    frames: BoundAcpStopFrames<'_>,
    acknowledged_at: &Timestamp,
    ids: &mut IdAllocator,
    witness: &LiveAssistantWitness,
) -> Stored<Vec<StoredEvent>> {
    settle_first_interruption(
        store,
        start,
        scope,
        confirmed,
        frames,
        acknowledged_at,
        ids,
        Some(witness),
    )
}

#[allow(clippy::too_many_arguments)]
fn settle_first_interruption(
    store: &Store,
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    confirmed: ConfirmedBoundAcpStop<'_>,
    frames: BoundAcpStopFrames<'_>,
    acknowledged_at: &Timestamp,
    ids: &mut IdAllocator,
    witness: Option<&LiveAssistantWitness>,
) -> Stored<Vec<StoredEvent>> {
    if confirmed.original_live_sequences() != witness.map(LiveAssistantWitness::sequences) {
        return Err(conflict());
    }
    let route = confirmed.route();
    let claim = confirmed.claim();
    if scope.driver != "acp"
        || scope.thread != start.thread()
        || scope.instance != start.instance()
        || scope.provider_thread != start.provider_thread()
        || scope.provider_turn.as_str() != format!("acp-text-turn:{}:1", scope.attempt)
        || scope.thread != route.thread
        || scope.run != route.run
        || scope.attempt != route.attempt
        || scope.root_node != route.root
        || scope.instance != route.instance
        || scope.provider_thread != route.provider_thread
        || scope.provider_turn != route.provider_turn
        || start.session() != route.session
        || start.native_session() != route.native_session
        || start.project() != confirmed.project()
        || confirmed.live().provider_session() != start.ready()
        || claim.claim_attempt_count != 1
    {
        return Err(conflict());
    }

    let binding = || TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    let pending = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let update = || ProviderTurnUpdateScope {
        attempt: scope.attempt,
        ordinal: 1,
        native_turn_id: None,
        native_thread_id: Some(start.native_session()),
        pending: pending(),
    };
    let running_row = frames.running.field("providerTurn").ok_or_else(conflict)?;
    let terminal_row = frames.provider.field("providerTurn").ok_or_else(conflict)?;
    let started = running_row["startedAt"].as_str().ok_or_else(conflict)?;
    let ended = terminal_row["completedAt"].as_str().ok_or_else(conflict)?;
    let completed_at = Timestamp::new(ended);
    if !ended
        .parse::<jiff::Timestamp>()
        .ok()
        .zip(acknowledged_at.as_str().parse::<jiff::Timestamp>().ok())
        .is_some_and(|(terminal, ack)| terminal <= ack)
        || [frames.running, frames.provider]
            .iter()
            .any(|event| event.str_field("threadId") != Some(scope.thread.as_str()))
        || frames.terminal.str_field("threadDisposition") != Some("reusable")
        || frames.terminal.body.contains_key("reason")
    {
        return Err(conflict());
    }
    let mut stamp = |now| ProviderTurnEventStamp {
        event_id: ids.next_event_id(),
        raw_event_id: None,
        occurred_at: Timestamp::new(now),
    };
    let running = normalize_running_provider_turn(
        binding(),
        scope.instance,
        frames.running,
        update(),
        stamp(started),
    )
    .map_err(|_| conflict())?;
    let provider = normalize_interrupted_provider_turn(
        binding(),
        scope.instance,
        frames.provider,
        update(),
        stamp(ended),
    )
    .map_err(|_| conflict())?;
    let mut expected = running.payload.clone();
    expected["status"] = Value::String("interrupted".into());
    expected["completedAt"] = Value::String(ended.into());
    if provider.payload != expected
        || !normalize_interrupted_root_terminal(
            binding(),
            scope.instance,
            frames.terminal,
            1,
            pending(),
        )
        .map_err(|_| conflict())?
        .is_empty()
    {
        return Err(conflict());
    }

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    if witness.is_some() {
        require_bound_running_with_existing_pair(&tx, start, scope, &running.payload)?;
    } else {
        require_bound_running(&tx, start, scope, &running.payload)?;
    }
    let claim_updated: String = tx
        .query_row(
            "SELECT updated_at FROM orchestration_v2_effect_outbox
         WHERE effect_id=?1 AND typeof(updated_at)='text' AND octet_length(updated_at)<=35",
            [claim.effect.as_str()],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if claim_updated != confirmed.lease().updated_at.as_str()
        || !claim_updated
            .parse::<jiff::Timestamp>()
            .ok()
            .zip(ended.parse::<jiff::Timestamp>().ok())
            .is_some_and(|(claimed, terminal)| claimed <= terminal)
    {
        return Err(conflict());
    }
    acknowledge_claimed_first_interrupt_in(
        &tx,
        &claim,
        &binding(),
        scope.attempt,
        start.session(),
        acknowledged_at,
        confirmed.receipt(),
    )?;
    let closed_pair = if let Some(witness) = witness {
        Some(close_interrupted_live_assistant_in(
            &tx,
            &binding(),
            witness,
            &completed_at,
            ids,
        )?)
    } else {
        None
    };
    let provider = persist_interrupted_provider_turn_in(&tx, &binding(), scope.attempt, &provider)?;
    let snapshot = load_ordinary_interrupted_snapshot(&tx, scope)?;
    require_bound_snapshot(&snapshot, start, &running.payload)?;
    let mut events = Vec::new();
    if let Some((messages, item)) = closed_pair {
        let [message] = messages.as_slice() else {
            return Err(conflict());
        };
        if snapshot.messages.len() != 2
            || snapshot
                .messages
                .iter()
                .filter(|row| row["role"] == "user")
                .count()
                != 1
            || !snapshot.messages.contains(&message.event.payload)
            || snapshot.turn_items.len() != 3
            || snapshot
                .turn_items
                .iter()
                .filter(|row| row["type"] == "user_message")
                .count()
                != 1
            || !snapshot.turn_items.contains(&item.event.payload)
        {
            return Err(conflict());
        }
        events.extend(messages);
        events.push(item);
    } else if !matches!(snapshot.messages.as_slice(), [prompt] if prompt["role"] == "user") {
        return Err(conflict());
    }
    let plan = plan_interrupted_root_run(
        &snapshot,
        *scope,
        scope.instance,
        frames.terminal,
        &completed_at,
        ids,
    )
    .map_err(|_| conflict())?;
    events.push(provider);
    events.extend(write_root_interruption_in(
        &tx,
        scope,
        &completed_at,
        &plan,
        InterruptResultBinding::Ordinary,
    )?);
    tx.commit()?;
    Ok(events)
}

/// Settle only the exact second turn held by the same serial owner. The
/// consumed confirmation comes from the checked second Stop wire dispatch;
/// the independent interrupted suffix remains necessary. Failure rolls back
/// the Stop ACK, provider terminal, root records, result item, and outbox.
#[allow(dead_code, reason = "no bound second Stop owner caller yet")]
pub(super) fn settle_bound_acp_second_interruption(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    confirmed: ConfirmedBoundSecondStop<'_, '_>,
    frames: BoundAcpStopFrames<'_>,
    acknowledged_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    let held = confirmed.scope();
    let scope = held.root();
    let start = held.native();
    let target = input.second.target;
    if !std::ptr::eq(start, input.binding)
        || !std::ptr::eq(confirmed.live(), input.live)
        || confirmed.live().provider_session() != start.ready()
        || input.second.project != start.project()
        || input.second.thread != scope.thread
        || input.second_command.thread_id() != scope.thread
        || input.second_command.command_id() == held.command()
        || target.run != scope.run
        || target.attempt != scope.attempt
        || target.root != scope.root_node
        || target.checkpoint_scope != scope.checkpoint_scope
        || target.provider_thread != scope.provider_thread
        || target.instance != scope.instance
        || input.second.prior_ordinal != 1
    {
        return Err(conflict());
    }
    let (running, provider, completed_at) =
        normalize_bound_second_stop_frames(start, &scope, &frames, ids)?;
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let observed_running: bool = tx
        .query_row(
            "SELECT EXISTS (
            SELECT 1 FROM orchestration_v2_projection_provider_turns
             WHERE provider_turn_id=?1 AND thread_id=?2 AND provider_thread_id=?3
               AND node_id=?4 AND run_attempt_id=?5 AND ordinal=2 AND status='running'
               AND started_at=?6 AND completed_at IS NULL AND payload_json=?7
         )",
            params![
                scope.provider_turn.as_str(),
                scope.thread.as_str(),
                scope.provider_thread.as_str(),
                scope.root_node.as_str(),
                scope.attempt.as_str(),
                running.base.occurred_at.as_str(),
                running.payload.to_string()
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if !observed_running {
        return Err(conflict());
    }
    let genesis = held.genesis();
    let selected = match (genesis, held.selected_local_start()) {
        (SecondGenesis::SelectedStoppable(witness), Some(local_start)) => {
            // The Start projection clock is not the provider Running time.
            // Reprove the enrolled app at its owner-retained local clock
            // under the same write lock, before the ACK or terminal writes.
            witness.verify_local_start_scope_in(&tx, start, local_start)?;
            Some(witness)
        }
        (SecondGenesis::SelectedStoppable(_) | SecondGenesis::Selected(_), _) | (_, Some(_)) => {
            return Err(conflict());
        }
        (_, None) => None,
    };
    // The acknowledgement rechecks Store/route/start/claim generation and
    // clock ordering while the exact projected provider turn is still Running.
    acknowledge_claimed_bound_second_interrupt_in(
        &tx,
        &confirmed.claim(),
        held,
        confirmed.claimed_at(),
        &completed_at,
        acknowledged_at,
    )?;
    let provider =
        persist_interrupted_provider_turn_in(&tx, &held.binding(), scope.attempt, &provider)?;
    let snapshot = load_bound_second_interrupted_snapshot(store, &tx, input, &scope, genesis)?;
    let plan = plan_bound_second_interrupted_root_run(
        &snapshot,
        scope,
        scope.instance,
        frames.terminal,
        &completed_at,
        ids,
        start,
    )
    .map_err(|_| conflict())?;
    let mut events = vec![provider];
    events.extend(write_bound_second_root_interruption_in(
        &tx,
        &scope,
        &completed_at,
        &plan,
        start,
    )?);
    if let Some(witness) = selected {
        // Recheck the selected enrollment, not the pre-root proof: root
        // settlement has now legitimately queued this turn's capture.
        witness.verify_completed_scope_in(&tx, start, completed_at.as_str())?;
    }
    tx.commit()?;
    Ok(events)
}

/// Verify the exact same-subscription ordinal-two interrupted suffix. The
/// Stop confirmation and still-held claim are proved by the writer, not this
/// normalizer. No reply or native tool frame is an input to this lane.
fn normalize_bound_second_stop_frames(
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    frames: &BoundAcpStopFrames<'_>,
    ids: &mut IdAllocator,
) -> Stored<(DomainEvent, DomainEvent, Timestamp)> {
    if scope.driver != "acp"
        || scope.thread != start.thread()
        || scope.instance != start.instance()
        || scope.provider_thread != start.provider_thread()
        || scope.provider_turn.as_str() != format!("acp-text-turn:{}:2", scope.attempt)
        || frames.terminal.str_field("threadDisposition") != Some("reusable")
        || frames.terminal.body.contains_key("reason")
    {
        return Err(conflict());
    }
    let bind = || TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    let pending = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let update = || ProviderTurnUpdateScope {
        attempt: scope.attempt,
        ordinal: 2,
        native_turn_id: None,
        native_thread_id: Some(start.native_session()),
        pending: pending(),
    };
    let running_row = frames.running.field("providerTurn").ok_or_else(conflict)?;
    let stopped_row = frames.provider.field("providerTurn").ok_or_else(conflict)?;
    let started = running_row["startedAt"].as_str().ok_or_else(conflict)?;
    let completed = stopped_row["completedAt"].as_str().ok_or_else(conflict)?;
    let mut stamp = |now| ProviderTurnEventStamp {
        event_id: ids.next_event_id(),
        raw_event_id: None,
        occurred_at: Timestamp::new(now),
    };
    let running = normalize_running_bound_acp_continuation(
        start,
        bind(),
        scope.instance,
        frames.running,
        update(),
        stamp(started),
    )
    .map_err(|_| conflict())?;
    let provider = normalize_interrupted_bound_acp_continuation(
        start,
        bind(),
        scope.instance,
        frames.provider,
        update(),
        stamp(completed),
    )
    .map_err(|_| conflict())?;
    let mut expected = running.payload.clone();
    expected["status"] = Value::String("interrupted".into());
    expected["completedAt"] = Value::String(completed.into());
    if provider.payload != expected
        || !normalize_interrupted_root_terminal(
            bind(),
            scope.instance,
            frames.terminal,
            2,
            pending(),
        )
        .map_err(|_| conflict())?
        .is_empty()
    {
        return Err(conflict());
    }
    Ok((running, provider, Timestamp::new(completed)))
}

fn conflict() -> StoreError {
    StoreError("bound ACP interruption does not match the confirmed Stop".into())
}

#[cfg(test)]
mod bound_second_suffix_tests {
    use super::*;
    use crate::services::orch_engine::ids::{
        CheckpointScopeId, NodeId, ProjectId, ProviderInstanceId, ProviderSessionId,
        ProviderTurnId, RunAttemptId, RunId, ThreadId,
    };
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn interrupted_suffix_requires_same_real_peer_without_a_rewritten_running_fact() {
        const START: &str = "2026-12-08T00:07:00.000Z";
        const END: &str = "2026-12-08T00:07:00.015Z";
        const DIR: &str = "/generated-private/workspace";
        let thread = ThreadId::new("bound-thread");
        let instance = ProviderInstanceId::new("bound-instance");
        let session = ProviderSessionId::new("bound-session");
        let native = json!({"driver":"acp","nativeId":"actual-peer-native","strength":"strong"});
        let bound = BoundAcpStart::capture(
            &ProjectId::new("bound-project"), &thread, &session, &instance, Path::new(DIR),
            &json!({"id":session,"driver":"acp","providerInstanceId":instance,"status":"ready",
                "cwd":DIR,"model":null,"capabilities":{},"createdAt":START,"updatedAt":START,"lastError":null}),
            &json!({"id":"bound-peer","driver":"acp","providerInstanceId":instance,"providerSessionId":session,
                "appThreadId":thread,"ownerNodeId":null,"nativeThreadRef":native,"nativeConversationHeadRef":null,
                "status":"idle","firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,
                "contextUsage":null,"createdAt":START,"updatedAt":START}),
        ).unwrap();
        let run = RunId::new("bound-second-run");
        let attempt = RunAttemptId::new("bound-second-attempt");
        let root = NodeId::new("bound-root");
        let checkpoint = CheckpointScopeId::new("bound-checkpoint");
        let turn = ProviderTurnId::new(format!("acp-text-turn:{attempt}:2"));
        let scope = RootCompletionScope {
            thread: &thread,
            run: &run,
            attempt: &attempt,
            root_node: &root,
            provider_thread: bound.provider_thread(),
            provider_turn: &turn,
            checkpoint_scope: &checkpoint,
            instance: &instance,
            driver: "acp",
        };
        let running = json!({"type":"provider_turn.updated","driver":"acp","threadId":thread,
            "providerTurn":{"id":turn,"providerThreadId":bound.provider_thread(),"nodeId":root,"runAttemptId":attempt,
                "nativeTurnRef":null,"nativeThreadRef":native,"ordinal":2,"status":"running","startedAt":START,"completedAt":null}});
        let mut stopped = running.clone();
        stopped["providerTurn"]["status"] = json!("interrupted");
        stopped["providerTurn"]["completedAt"] = json!(END);
        let terminal = json!({"type":"turn.terminal","driver":"acp","providerThreadId":bound.provider_thread(),
            "providerTurnId":turn,"runOrdinal":2,"status":"interrupted","failure":null,"threadDisposition":"reusable"});
        let normalize = |interrupted: &Value, root_terminal: &Value| {
            normalize_bound_second_stop_frames(
                &bound,
                &scope,
                &BoundAcpStopFrames {
                    running: &AdapterEvent::decode(&running).unwrap(),
                    provider: &AdapterEvent::decode(interrupted).unwrap(),
                    terminal: &AdapterEvent::decode(root_terminal).unwrap(),
                },
                &mut IdAllocator::random(),
            )
        };
        let (_, proof, observed) = normalize(&stopped, &terminal).unwrap();
        assert_eq!(observed.as_str(), END);
        assert_eq!(proof.payload, stopped["providerTurn"]);
        for (key, bad) in [
            ("ordinal", json!(1)),
            ("startedAt", json!("2026-12-08T00:07:00.007Z")),
            (
                "nativeThreadRef",
                json!({"driver":"acp","nativeId":"different-peer","strength":"strong"}),
            ),
            ("status", json!("completed")),
        ] {
            let mut crossed = stopped.clone();
            crossed["providerTurn"][key] = bad;
            assert!(normalize(&crossed, &terminal).is_err(), "{key}");
        }
        let mut unexpected_reason = terminal;
        unexpected_reason["reason"] = json!("anything else");
        assert!(normalize(&stopped, &unexpected_reason).is_err());
    }
}
