//! Transaction seam for a planned ordinary root completion. It is not an RPC
//! or a worker: nothing executes the checkpoint effect or publishes events here.

use rusqlite::{Transaction, TransactionBehavior};

use super::super::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};
use super::checkpoint_intent::checkpoint_capture_effect;
use super::completion_snapshot_sqlite::{
    load_generated_second_completion_snapshot, load_generated_second_interrupted_snapshot,
    load_ordinary_completion_snapshot, load_ordinary_interrupted_snapshot,
};
use super::continuation_start_snapshot_sqlite::ContinuationStartScope;
use super::event::StoredEvent;
use super::ids::{
    CheckpointScopeId, IdAllocator, ProviderInstanceId, RunAttemptId, RunId, ThreadId, Timestamp,
};
use super::interrupt_result::{InterruptResultBinding, InterruptResultScope};
use super::outbox_sqlite::SqliteOutbox;
use super::project_interrupt_result_sqlite::{
    project_bound_second_interrupt_result, project_generated_second_interrupt_result,
    project_interrupt_result,
};
use super::project_run_completion_sqlite::{
    project_completed_root_run, project_interrupted_root_run,
};
use super::provider::AdapterEvent;
use super::run_completion::{
    CompletedRootRunPlan, InterruptedRootRunPlan, RootCompletionScope, plan_completed_root_run,
    plan_generated_second_interrupted_root_run, plan_interrupted_root_run,
};
use super::run_fence_sqlite::require_current_running_attempt;
use super::store_sqlite::agent_event;
use super::{
    active_interrupt_ack_sqlite::acknowledge_claimed_wire_second_interrupt_in,
    active_interrupt_claim_sqlite::InterruptDeliveryClaim,
    assistant_text_sqlite::persist_plain_assistant_text_in,
    completion_snapshot_sqlite::{
        load_wire_second_completion_snapshot, load_wire_second_interrupted_snapshot,
    },
    event::DomainEvent,
    ingest::TextBinding,
    project_interrupt_result_sqlite::project_wire_second_interrupt_result,
    provider_turn_sqlite::{
        persist_completed_provider_turn_in, persist_interrupted_provider_turn_in,
    },
    run_completion::plan_wire_second_interrupted_root_run,
};

pub struct CompletionTarget<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub checkpoint_scope: &'a CheckpointScopeId,
}

/// Rebuild the scoped ordinary-root plan from the live projection and settle
/// it under one immediate writer transaction, before any competing writer can
/// change the attempt or introduce disallowed work. Caller supplies a trusted
/// terminal binding, not an unvalidated client request. This seam has no live
/// RPC, provider, side-effect worker, or post-commit publication.
pub fn settle_ordinary_root_completion(
    store: &Store,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_root_completion(store, None, scope, source, terminal, completed_at, ids)
}

/// The second generated turn uses an exact history- and receipt-bound
/// snapshot. In particular, prior terminal rows do not weaken the original
/// ordinary-root scope or permit projecting someone else's terminal event.
pub(super) fn settle_generated_second_root_completion(
    store: &Store,
    continuation: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_root_completion(
        store,
        Some(continuation),
        scope,
        source,
        terminal,
        completed_at,
        ids,
    )
}

pub(super) struct WireCompletionFacts<'a> {
    pub(super) reply: &'a DomainEvent,
    pub(super) provider: &'a DomainEvent,
    pub(super) terminal: &'a AdapterEvent,
    pub(super) completed_at: &'a Timestamp,
}

/// Atomically persist the exact final ACP wire reply and provider fact and
/// settle the receipt-bound second root. A rejected snapshot or terminal
/// rolls back the entire suffix, leaving the prior Running turn unchanged.
pub(super) fn settle_wire_second_root_completion(
    store: &Store,
    continuation: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    facts: WireCompletionFacts<'_>,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    let completed = facts.completed_at.as_str();
    if source != scope.instance
        || scope.driver != "acp"
        || scope.provider_turn.as_str() != format!("acp-text-turn:{}:2", scope.attempt)
        || facts.reply.payload["id"] != format!("acp-text-reply:{}", scope.provider_turn)
        || facts.reply.payload["streaming"] != false
        || facts.reply.payload["text"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty())
        || facts.reply.base.occurred_at.as_str() != completed
        || facts.provider.base.occurred_at.as_str() != completed
        || facts.provider.payload["completedAt"] != completed
        || facts.provider.payload["ordinal"] != 2
        || facts.provider.payload.get("nativeTurnRef") != Some(&serde_json::Value::Null)
        || facts.reply.base.raw_event_id.is_some()
        || facts.provider.base.raw_event_id.is_some()
    {
        return Err(StoreError("invalid ACP wire completion suffix".into()));
    }
    let binding = TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, scope.thread, scope.run, scope.attempt)?;
    persist_plain_assistant_text_in(
        &tx,
        &binding,
        scope.attempt,
        std::slice::from_ref(facts.reply),
    )?;
    persist_completed_provider_turn_in(&tx, &binding, scope.attempt, facts.provider)?;
    let snapshot = load_wire_second_completion_snapshot(store, &tx, continuation, scope)?;
    let stored = settle_root_completion_in(
        &tx,
        &snapshot,
        scope,
        source,
        facts.terminal,
        facts.completed_at,
        ids,
    )?;
    tx.commit()?;
    Ok(stored)
}

fn settle_root_completion(
    store: &Store,
    continuation: Option<&ContinuationStartScope<'_>>,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, scope.thread, scope.run, scope.attempt)?;
    let snapshot = match continuation {
        Some(current) => load_generated_second_completion_snapshot(store, &tx, current, scope)?,
        None => load_ordinary_completion_snapshot(&tx, scope)?,
    };
    let stored =
        settle_root_completion_in(&tx, &snapshot, scope, source, terminal, completed_at, ids)?;
    tx.commit()?;
    Ok(stored)
}

pub(super) fn settle_root_completion_in(
    tx: &Transaction<'_>,
    snapshot: &super::state::ThreadState,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    let plan = plan_completed_root_run(snapshot, *scope, source, terminal, completed_at, ids)
        .map_err(|_| {
            StoreError("ordinary root completion is outside the supported settlement".into())
        })?;
    write_ordinary_root_completion_in(
        tx,
        CompletionTarget {
            thread: scope.thread,
            run: scope.run,
            attempt: scope.attempt,
            checkpoint_scope: scope.checkpoint_scope,
        },
        &plan,
        |tx, rows| project_completed_root_run(tx, scope, rows),
    )
}

/// Compose the ordinary-root event writer with its existing-row SQLite projection.
/// This entry point is intentionally not called by a live engine/service yet.
pub fn persist_ordinary_root_completion(
    store: &Store,
    scope: &RootCompletionScope<'_>,
    plan: &CompletedRootRunPlan,
) -> Stored<Vec<StoredEvent>> {
    write_ordinary_root_completion(
        store,
        CompletionTarget {
            thread: scope.thread,
            run: scope.run,
            attempt: scope.attempt,
            checkpoint_scope: scope.checkpoint_scope,
        },
        plan,
        |tx, rows| project_completed_root_run(tx, scope, rows),
    )
}

/// Appends the planned facts and pending checkpoint in one transaction, with
/// the caller's projection writer. Unlike command dispatch, provider completion
/// does not invent a command receipt or assign its checkpoint command ID to its
/// events. The current attempt and a completed projection are checked on this
/// same writer transaction. Publishing and waking the outbox are caller work
/// after success; neither happens here.
pub fn write_ordinary_root_completion(
    store: &Store,
    target: CompletionTarget<'_>,
    plan: &CompletedRootRunPlan,
    apply_projection: impl FnOnce(&Transaction<'_>, &[StoredEvent]) -> Stored<()>,
) -> Stored<Vec<StoredEvent>> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let stored = write_ordinary_root_completion_in(&tx, target, plan, apply_projection)?;
    tx.commit()?;
    Ok(stored)
}

pub(super) fn write_ordinary_root_completion_in(
    tx: &Transaction<'_>,
    target: CompletionTarget<'_>,
    plan: &CompletedRootRunPlan,
    apply_projection: impl FnOnce(&Transaction<'_>, &[StoredEvent]) -> Stored<()>,
) -> Stored<Vec<StoredEvent>> {
    let [attempt, run, node, provider] = &plan.events;
    let check_scope = |event: &super::event::DomainEvent| event.thread_id() == target.thread;
    if !plan.events.iter().all(check_scope)
        || [
            attempt.kind.as_str(),
            run.kind.as_str(),
            node.kind.as_str(),
            provider.kind.as_str(),
        ] != [
            "run-attempt.updated",
            "run.updated",
            "node.updated",
            "provider-thread.updated",
        ]
        || [attempt, run, node].iter().any(|event| {
            event.base.run_id.as_ref() != Some(target.run) || event.payload["status"] != "completed"
        })
        || attempt.payload["id"] != target.attempt.as_str()
        || run.payload["id"] != target.run.as_str()
        || run.payload["activeAttemptId"] != target.attempt.as_str()
        || node.payload["checkpointScopeId"] != target.checkpoint_scope.as_str()
        || provider.payload["status"] != "idle"
    {
        return Err(StoreError("invalid ordinary root completion plan".into()));
    }
    let effect = checkpoint_capture_effect(
        &plan.checkpoint,
        target.thread,
        target.run,
        target.checkpoint_scope,
    )
    .map_err(|_| StoreError("invalid root completion checkpoint intent".into()))?;
    let now = run
        .base
        .occurred_at
        .as_str()
        .parse::<jiff::Timestamp>()
        .map_err(|_| StoreError("invalid root completion timestamp".into()))?;

    require_current_running_attempt(tx, target.thread, target.run, target.attempt)?;
    let rows = plan.events.iter().map(agent_event).collect::<Vec<_>>();
    let rows = EventStore::append_in_transaction(tx, None, &rows)?;
    let stored = rows
        .iter()
        .zip(&plan.events)
        .map(|(row, domain)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
                .ok_or_else(|| StoreError("invalid root completion sequence".into()))?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event: domain.clone(),
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    apply_projection(tx, &stored)?;
    require_settled_attempt(tx, &target, "completed")?;
    SqliteOutbox::enqueue_in(tx, &[effect], now)?;
    Ok(stored)
}

fn require_settled_attempt(
    tx: &Transaction<'_>,
    target: &CompletionTarget<'_>,
    status: &str,
) -> Stored<()> {
    let matches: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_runs
            WHERE run_id = ?1 AND thread_id = ?2 AND status = ?4
              AND CASE WHEN typeof(payload_json) = 'text'
                            AND length(CAST(payload_json AS BLOB)) <= 524288
                            AND json_valid(payload_json)
                       THEN json_extract(payload_json, '$.status') = ?4
                            AND json_extract(payload_json, '$.activeAttemptId') = ?3
                            AND json_extract(payload_json, '$.id') = ?1
                            AND json_extract(payload_json, '$.threadId') = ?2
                       ELSE 0 END
        )",
        (
            target.run.as_str(),
            target.thread.as_str(),
            target.attempt.as_str(),
            status,
        ),
        |row| row.get(0),
    )?;
    if !matches {
        return Err(StoreError(
            "root completion projection did not settle the fenced attempt".into(),
        ));
    }
    Ok(())
}

/// Settle one verified reusable ACP root interruption and project the linked
/// Stop result in the same transaction as the terminal facts and checkpoint
/// intent. No Stop acknowledgement alone can enter this path. The supplied
/// event is from a trusted adapter binding, never a user command.
pub fn settle_ordinary_root_interruption(
    store: &Store,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_root_interruption(store, None, scope, source, terminal, completed_at, ids)
}

/// Settle only the receipt-bound second generated interruption. The
/// terminal observation, not the adapter's Stop acknowledgement, settles it.
pub(super) fn settle_generated_second_root_interruption(
    store: &Store,
    continuation: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_root_interruption(
        store,
        Some(continuation),
        scope,
        source,
        terminal,
        completed_at,
        ids,
    )
}

pub(super) struct WireInterruptionFacts<'a> {
    pub(super) provider: &'a DomainEvent,
    pub(super) terminal: &'a AdapterEvent,
    pub(super) completed_at: &'a Timestamp,
    pub(super) claim: &'a InterruptDeliveryClaim<'a>,
    pub(super) acknowledged_at: &'a Timestamp,
}

/// Atomically acknowledge only the exact process-bound, confirmed Stop and
/// settle the matching independently observed provider and root interruption.
/// A rejected suffix rolls back the ACK too; the effect is not requeued.
pub(super) fn settle_wire_second_root_interruption(
    store: &Store,
    continuation: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    facts: WireInterruptionFacts<'_>,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    let completed = facts.completed_at.as_str();
    let ordered = completed
        .parse::<jiff::Timestamp>()
        .ok()
        .zip(
            facts
                .acknowledged_at
                .as_str()
                .parse::<jiff::Timestamp>()
                .ok(),
        )
        .is_some_and(|(observed, acknowledged)| observed <= acknowledged);
    let result_binding = InterruptResultBinding::WireSecond;
    if source != scope.instance
        || !result_binding.matches_scope(scope)
        || !ordered
        || facts.provider.base.occurred_at.as_str() != completed
        || facts.provider.payload["completedAt"] != completed
        || facts.provider.payload["ordinal"] != 2
        || facts.provider.payload.get("nativeTurnRef") != Some(&serde_json::Value::Null)
        || facts.provider.base.raw_event_id.is_some()
    {
        return Err(StoreError("invalid ACP wire interruption suffix".into()));
    }
    let binding = TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, scope.thread, scope.run, scope.attempt)?;
    // The claim fence requires the turn to still be running. Do not release
    // it on a separate transaction before provider observation and settlement.
    acknowledge_claimed_wire_second_interrupt_in(
        &tx,
        facts.claim,
        &binding,
        scope.attempt,
        continuation.target.provider_session,
        facts.acknowledged_at,
    )?;
    persist_interrupted_provider_turn_in(&tx, &binding, scope.attempt, facts.provider)?;
    let snapshot = load_wire_second_interrupted_snapshot(store, &tx, continuation, scope)?;
    let plan = plan_wire_second_interrupted_root_run(
        &snapshot,
        *scope,
        source,
        facts.terminal,
        facts.completed_at,
        ids,
    )
    .map_err(|_| StoreError("ACP wire root interruption is outside supported settlement".into()))?;
    let stored = write_root_interruption_in(&tx, scope, facts.completed_at, &plan, result_binding)?;
    tx.commit()?;
    Ok(stored)
}

fn settle_root_interruption(
    store: &Store,
    continuation: Option<&ContinuationStartScope<'_>>,
    scope: &RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    require_current_running_attempt(&tx, scope.thread, scope.run, scope.attempt)?;
    let snapshot = match continuation {
        Some(current) => load_generated_second_interrupted_snapshot(store, &tx, current, scope)?,
        None => load_ordinary_interrupted_snapshot(&tx, scope)?,
    };
    let planner = if continuation.is_some() {
        plan_generated_second_interrupted_root_run
    } else {
        plan_interrupted_root_run
    };
    let plan = planner(&snapshot, *scope, source, terminal, completed_at, ids).map_err(|_| {
        StoreError("ordinary root interruption is outside the supported settlement".into())
    })?;
    let result_binding = if continuation.is_some() {
        InterruptResultBinding::GeneratedSecond
    } else {
        InterruptResultBinding::Ordinary
    };
    let stored = write_root_interruption_in(&tx, scope, completed_at, &plan, result_binding)?;
    tx.commit()?;
    Ok(stored)
}

pub(super) fn write_root_interruption_in(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    completed_at: &Timestamp,
    plan: &InterruptedRootRunPlan,
    result_binding: InterruptResultBinding,
) -> Stored<Vec<StoredEvent>> {
    write_root_interruption_for_scope_in(
        tx,
        scope,
        completed_at,
        plan,
        InterruptResultScope::Legacy(result_binding),
    )
}

/// Transaction-local bound-second writer. The caller must have validated
/// the interrupted observation and exact held Stop before building the plan.
pub(super) fn write_bound_second_root_interruption_in(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    completed_at: &Timestamp,
    plan: &InterruptedRootRunPlan,
    binding: &super::bound_acp_start::BoundAcpStart,
) -> Stored<Vec<StoredEvent>> {
    write_root_interruption_for_scope_in(
        tx,
        scope,
        completed_at,
        plan,
        InterruptResultScope::BoundSecond(binding),
    )
}

fn write_root_interruption_for_scope_in(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    completed_at: &Timestamp,
    plan: &InterruptedRootRunPlan,
    result_scope: InterruptResultScope<'_>,
) -> Stored<Vec<StoredEvent>> {
    // Preserve original append order; the four-row writer takes the same
    // order as its completed sibling, with the result projected separately.
    if plan.events.each_ref().map(|event| event.kind.as_str())
        != [
            "run-attempt.updated",
            "turn-item.updated",
            "run.updated",
            "node.updated",
            "provider-thread.updated",
        ]
        || !plan
            .events
            .iter()
            .all(|event| event.thread_id() == scope.thread)
    {
        return Err(StoreError("invalid ordinary root interruption plan".into()));
    }
    let effect = checkpoint_capture_effect(
        &plan.checkpoint,
        scope.thread,
        scope.run,
        scope.checkpoint_scope,
    )
    .map_err(|_| StoreError("invalid root interruption checkpoint intent".into()))?;
    let now = completed_at
        .as_str()
        .parse::<jiff::Timestamp>()
        .map_err(|_| StoreError("invalid root interruption timestamp".into()))?;
    let agent_events = plan.events.iter().map(agent_event).collect::<Vec<_>>();
    let rows = EventStore::append_in_transaction(tx, None, &agent_events)?;
    if rows.len() != plan.events.len() {
        return Err(StoreError("incomplete root interruption append".into()));
    }
    let stored = rows
        .iter()
        .zip(&plan.events)
        .map(|(row, event)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|n| (1..=9_007_199_254_740_991).contains(n))
                .ok_or_else(|| StoreError("invalid root interruption sequence".into()))?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event: event.clone(),
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    let core = [
        stored[0].clone(),
        stored[2].clone(),
        stored[3].clone(),
        stored[4].clone(),
    ];
    project_interrupted_root_run(tx, scope, &core)?;
    match result_scope {
        InterruptResultScope::Legacy(InterruptResultBinding::Ordinary) => {
            project_interrupt_result(tx, scope, &stored[1])?
        }
        InterruptResultScope::Legacy(InterruptResultBinding::GeneratedSecond) => {
            project_generated_second_interrupt_result(tx, scope, &stored[1])?;
        }
        InterruptResultScope::Legacy(InterruptResultBinding::WireSecond) => {
            project_wire_second_interrupt_result(tx, scope, &stored[1])?;
        }
        InterruptResultScope::BoundSecond(binding) => {
            project_bound_second_interrupt_result(tx, scope, &stored[1], binding)?;
        }
    }
    require_settled_attempt(
        tx,
        &CompletionTarget {
            thread: scope.thread,
            run: scope.run,
            attempt: scope.attempt,
            checkpoint_scope: scope.checkpoint_scope,
        },
        "interrupted",
    )?;
    SqliteOutbox::enqueue_in(tx, &[effect], now)?;
    Ok(stored)
}
