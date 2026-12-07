//! Atomic settlement of the first bound ACP run after confirmed Stop.
//! A durable interrupt claim or command return alone is not terminal evidence.

use rusqlite::{Transaction, TransactionBehavior};
use serde_json::Value;

use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    active_interrupt_ack_sqlite::acknowledge_claimed_active_interrupt_in,
    bound_acp_run_outcome::{require_bound_running, require_bound_snapshot},
    bound_acp_start::BoundAcpStart,
    bound_acp_stop_begin::ConfirmedBoundAcpStop,
    completion_snapshot_sqlite::load_ordinary_interrupted_snapshot,
    event::StoredEvent,
    ids::{IdAllocator, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_interrupted_provider_turn, normalize_interrupted_root_terminal,
        normalize_running_provider_turn,
    },
    interrupt_result::InterruptResultBinding,
    provider::AdapterEvent,
    provider_turn_sqlite::persist_interrupted_provider_turn_in,
    run_completion::{RootCompletionScope, plan_interrupted_root_run},
    run_completion_sqlite::write_root_interruption_in,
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
    require_bound_running(&tx, start, scope, &running.payload)?;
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
    acknowledge_claimed_active_interrupt_in(
        &tx,
        &claim,
        &binding(),
        scope.attempt,
        start.session(),
        acknowledged_at,
    )?;
    let provider = persist_interrupted_provider_turn_in(&tx, &binding(), scope.attempt, &provider)?;
    let snapshot = load_ordinary_interrupted_snapshot(&tx, scope)?;
    require_bound_snapshot(&snapshot, start, &running.payload)?;
    if !matches!(snapshot.messages.as_slice(), [prompt] if prompt["role"] == "user") {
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
    let mut events = vec![provider];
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

fn conflict() -> StoreError {
    StoreError("bound ACP interruption does not match the confirmed Stop".into())
}
