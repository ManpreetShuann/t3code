//! Admit an explicitly owned ACP Stop without wire I/O.
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use super::{
    active_interrupt_claim_sqlite::{
        BOUND_SECOND_STOP_WORKER, BoundSecondInterruptScope, FirstInterruptReceipt,
        InterruptDeliveryClaim, require_claimed_bound_second_interrupt,
    },
    bound_acp_live_assistant_sqlite::{LiveAssistantWitness, require_existing_pair},
    bound_acp_start::BoundAcpStart,
    bound_acp_stop::{BoundAcpStopRoute, CheckedAcpStop, prepare_bound_acp_first_stop},
    command::{Origin, ServerCommand},
    command_replay_sqlite::read_early_thread_replay,
    decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
    decider::{DecideInput, RuntimePolicy},
    effect::EffectStatus,
    ids::{
        IdAllocator, NodeId, ProjectId, ProviderInstanceId, ProviderSessionId, ProviderThreadId,
        ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    ingest::TextBinding,
    outbox::{ClaimRequest, EffectRow},
    outbox_sqlite::SqliteOutbox,
    project_active_interrupt_sqlite::project_active_interrupt_request,
    projector,
    provider::{Adapted, InterruptInput, ProviderAdapter, ProviderSession},
    state::ThreadState,
    store::CommitInput,
    store_read_sqlite::decode_stored_event,
    store_sqlite::commit_single_thread,
    turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_acp_wire_interrupt},
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::{
        db::{Store, StoreError, Stored},
        events::{EventStore, ReadQuery},
    },
};

const MAX_HISTORY: usize = 64;
const MAX_RECORD: i64 = 512 * 1024;
const MAX_ORDINAL: u64 = 9_007_199_254_740_991;

struct OwnedRoute {
    project: ProjectId,
    thread: ThreadId,
    run: RunId,
    attempt: RunAttemptId,
    root: NodeId,
    instance: ProviderInstanceId,
    session: ProviderSessionId,
    provider_thread: ProviderThreadId,
    provider_turn: ProviderTurnId,
    native_session: String,
}

impl OwnedRoute {
    fn view(&self) -> BoundAcpStopRoute<'_> {
        BoundAcpStopRoute {
            thread: &self.thread,
            run: &self.run,
            attempt: &self.attempt,
            root: &self.root,
            instance: &self.instance,
            session: &self.session,
            provider_thread: &self.provider_thread,
            provider_turn: &self.provider_turn,
            native_session: &self.native_session,
        }
    }
}

#[must_use]
pub struct PreparedBoundAcpStop<'a> {
    checked: CheckedAcpStop<'a>,
    proof: ConfirmedBoundAcpStop<'a>,
}

impl<'a> PreparedBoundAcpStop<'a> {
    /// Wire success is not durable settlement. Consume this proof together
    /// with the independently validated terminal frame pair.
    pub async fn dispatch(self) -> Adapted<ConfirmedBoundAcpStop<'a>> {
        self.checked.dispatch().await?;
        Ok(self.proof)
    }
}

/// An opaque one-shot confirmation for the checked route and exact lease.
#[must_use]
pub struct ConfirmedBoundAcpStop<'a> {
    route: OwnedRoute,
    lease: EffectRow,
    worker_id: String,
    original_command: Option<super::ids::CommandId>,
    original_live_sequences: Option<(u64, u64)>,
    live: &'a dyn ProviderSession,
}

impl ConfirmedBoundAcpStop<'_> {
    pub fn route(&self) -> BoundAcpStopRoute<'_> {
        self.route.view()
    }
    pub fn claim(&self) -> InterruptDeliveryClaim<'_> {
        InterruptDeliveryClaim {
            effect: &self.lease.id,
            worker_id: &self.worker_id,
            claim_attempt_count: self.lease.attempt_count,
        }
    }
    pub fn project(&self) -> &ProjectId {
        &self.route.project
    }
    pub fn lease(&self) -> &EffectRow {
        &self.lease
    }
    pub fn live(&self) -> &dyn ProviderSession {
        self.live
    }
    pub(super) fn original_live_sequences(&self) -> Option<(u64, u64)> {
        self.original_live_sequences
    }
    pub(super) fn receipt(&self) -> FirstInterruptReceipt<'_> {
        self.original_command.as_ref().map_or(
            FirstInterruptReceipt::RunInterrupt,
            FirstInterruptReceipt::OriginalThreadStop,
        )
    }
}

/// The caller owns the paired Store/Outbox and serializes route replacement,
/// terminal ingestion, and Stop delivery. Existing commits are never replayed;
/// errors after commit leave durable unresolved work rather than retrying.
#[allow(clippy::too_many_arguments)]
pub async fn begin_bound_acp_stop<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    route: BoundAcpStopRoute<'_>,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    command: &ServerCommand,
    worker_id: &str,
    event_ids: &mut IdAllocator,
) -> Stored<PreparedBoundAcpStop<'a>> {
    begin_active_bound_stop(
        store, outbox, binding, route, adapter, live, command, worker_id, event_ids, false, None,
    )
    .await
}

/// Only the original dispatch owner can call this exact-root subset.
/// Persist the actual original command as thread.stop, never an alias.
#[allow(clippy::too_many_arguments)]
pub(super) async fn begin_original_thread_stop<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    route: BoundAcpStopRoute<'_>,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    command: &ServerCommand,
    worker_id: &str,
    event_ids: &mut IdAllocator,
) -> Stored<PreparedBoundAcpStop<'a>> {
    begin_active_bound_stop(
        store, outbox, binding, route, adapter, live, command, worker_id, event_ids, true, None,
    )
    .await
}

/// Admit original Stop only against this exact actor-held live pair.
#[allow(clippy::too_many_arguments)]
pub(super) async fn begin_original_live_thread_stop<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    route: BoundAcpStopRoute<'_>,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    command: &ServerCommand,
    worker_id: &str,
    event_ids: &mut IdAllocator,
    witness: &LiveAssistantWitness,
) -> Stored<PreparedBoundAcpStop<'a>> {
    begin_active_bound_stop(
        store,
        outbox,
        binding,
        route,
        adapter,
        live,
        command,
        worker_id,
        event_ids,
        true,
        Some(witness),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn begin_active_bound_stop<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    route: BoundAcpStopRoute<'_>,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    command: &ServerCommand,
    worker_id: &str,
    event_ids: &mut IdAllocator,
    original: bool,
    witness: Option<&LiveAssistantWitness>,
) -> Stored<PreparedBoundAcpStop<'a>> {
    if route.thread != binding.thread()
        || route.instance != binding.instance()
        || route.session != binding.session()
        || route.provider_thread != binding.provider_thread()
        || route.native_session != binding.native_session()
        || live.provider_session() != binding.ready()
        || adapter.instance_id() != route.instance
        || command.thread_id() != route.thread
        || if original {
            !bare_original_thread_stop(command)
        } else {
            command.type_tag() != "run.interrupt"
                || command.id_field::<RunId>("runId").as_ref().ok() != Some(route.run)
        }
        || worker_id.is_empty()
        || worker_id.len() > 256
        || worker_id.trim() != worker_id
        || worker_id.chars().any(char::is_control)
    {
        return Err(refused());
    }

    let caps = adapter.capabilities().await.map_err(|_| refused())?;
    let (state, ordinal, version) = load_active(store, binding)?;
    let [run] = state.runs.as_slice() else {
        return Err(refused());
    };
    let [attempt] = state.attempts.as_slice() else {
        return Err(refused());
    };
    let [node] = state.nodes.as_slice() else {
        return Err(refused());
    };
    let [thread] = state.provider_threads.as_slice() else {
        return Err(refused());
    };
    let [turn] = state.provider_turns.as_slice() else {
        return Err(refused());
    };
    if run["id"] != route.run.as_str()
        || run["ordinal"] != 1
        || run["activeAttemptId"] != route.attempt.as_str()
        || attempt["id"] != route.attempt.as_str()
        || attempt["nativeThreadId"] != route.native_session
        || node["id"] != route.root.as_str()
        || thread["nativeThreadRef"]["nativeId"] != route.native_session
        || turn["id"] != route.provider_turn.as_str()
        || turn["ordinal"] != 1
        || turn["nativeThreadRef"]["nativeId"] != route.native_session
    {
        return Err(refused());
    }
    prepare_bound_acp_wire_interrupt(
        BoundInterrupt {
            thread: route.thread,
            provider_thread: route.provider_thread,
            provider_turn: route.provider_turn,
            session_id: route.session,
            instance: route.instance,
            driver: "acp",
            attempt: route.attempt,
            root_node: route.root,
        },
        adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().ok_or_else(refused)?,
            provider_thread: thread,
            provider_turn: turn,
            live_session: live.provider_session(),
        },
    )
    .map_err(|_| refused())?;

    let at = Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    );
    // Only when all extra actions in pinned thread.stop are provably
    // unnecessary may we reuse the active interrupt signal/effect planner.
    // Its temporary input is not the persisted command or receipt.
    let internal = if original {
        require_original_stop_surface(&state, witness)?;
        Some(
            ServerCommand::decode_client(&json!({
                "type":"run.interrupt","commandId":command.command_id(),
                "threadId":route.thread,"runId":route.run,
            }))
            .map_err(|_| refused())?,
        )
    } else {
        None
    };
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: internal.as_ref().unwrap_or(command),
            now: at.clone(),
            ids: event_ids,
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: route.session.as_str(),
            supports_interrupt: caps["turns"]["supportsInterrupt"] == true,
            next_turn_item_ordinal: ordinal,
        },
    )
    .map_err(|_| refused())?;
    let [pending] = plan.effects.as_slice() else {
        return Err(refused());
    };
    let committed = commit_single_thread(
        store,
        CommitInput {
            command,
            accepted_at: at,
            events: &plan.events,
            effects: &plan.effects,
            cancel_unsettled: plan.cancel_unsettled.as_ref(),
        },
        |tx, events| {
            if next_ordinal(tx, route.thread)? != ordinal
                || current_stream_version(tx, route.thread)?
                    != version.checked_add(1).ok_or_else(refused)?
                || !has_project(tx, binding)?
            {
                return Err(refused());
            }
            if original {
                require_original_stop_indexed_surface(tx, binding, &route, witness)?;
            }
            project_active_interrupt_request(
                tx,
                &TextBinding {
                    thread: route.thread,
                    run: route.run,
                    node: route.root,
                    driver: "acp",
                    instance: route.instance,
                    provider_thread: Some(route.provider_thread),
                    provider_turn: Some(route.provider_turn),
                },
                route.attempt,
                events,
            )
        },
    )?;
    if !committed.result.committed {
        return Err(refused());
    }
    outbox.notify_committed();
    let lease = outbox
        .claim_scoped_interrupt(
            &ClaimRequest {
                worker_id: worker_id.to_owned(),
                exclude_restart_continuations: true,
                ..Default::default()
            },
            &pending.id,
            command.command_id(),
            route.thread,
        )
        .await
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    if lease.id != pending.id
        || &lease.command_id != command.command_id()
        || &lease.thread_id != route.thread
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || lease.lease_owner.as_deref() != Some(worker_id)
        || lease.request != pending.request
    {
        return Err(refused());
    }
    let owned = OwnedRoute {
        project: binding.project().clone(),
        thread: route.thread.clone(),
        run: route.run.clone(),
        attempt: route.attempt.clone(),
        root: route.root.clone(),
        instance: route.instance.clone(),
        session: route.session.clone(),
        provider_thread: route.provider_thread.clone(),
        provider_turn: route.provider_turn.clone(),
        native_session: route.native_session.to_owned(),
    };
    let proof = ConfirmedBoundAcpStop {
        route: owned,
        lease,
        worker_id: worker_id.to_owned(),
        original_command: original.then(|| command.command_id().clone()),
        original_live_sequences: witness.map(LiveAssistantWitness::sequences),
        live,
    };
    let checked = prepare_bound_acp_first_stop(
        store,
        &proof.claim(),
        proof.route(),
        adapter,
        live,
        proof.receipt(),
    )?;
    Ok(PreparedBoundAcpStop { checked, proof })
}

/// A second Stop lease and checked payload. This is not a wire confirmation.
#[must_use]
#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
pub(super) struct PreparedBoundSecondStop<'scope, 'a> {
    scope: &'scope BoundSecondInterruptScope<'a>,
    lease: EffectRow,
    payload: InterruptInput,
}

#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
impl<'scope, 'a> PreparedBoundSecondStop<'scope, 'a> {
    /// No transaction survives the wire operation. A rejected or ambiguous
    /// result leaves the claimed effect unresolved; never retry this value.
    pub(super) async fn dispatch(self) -> Stored<ConfirmedBoundSecondStop<'scope, 'a>> {
        require_second_stop_lease(self.scope, &self.lease)?;
        self.scope
            .live()
            .interrupt_turn(self.payload)
            .await
            .map_err(|_| refused())?;
        Ok(ConfirmedBoundSecondStop {
            scope: self.scope,
            lease: self.lease,
        })
    }
}

/// Minted only after the original retained ACP peer confirms the exact
/// ordinal-two interrupt. Cannot be substituted for a first-run proof.
#[must_use]
#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
pub(super) struct ConfirmedBoundSecondStop<'scope, 'a> {
    scope: &'scope BoundSecondInterruptScope<'a>,
    lease: EffectRow,
}

#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
impl<'scope, 'a> ConfirmedBoundSecondStop<'scope, 'a> {
    pub(super) fn scope(&self) -> &'scope BoundSecondInterruptScope<'a> {
        self.scope
    }

    pub(super) fn claim(&self) -> InterruptDeliveryClaim<'_> {
        second_stop_claim(&self.lease)
    }

    pub(super) fn claimed_at(&self) -> &Timestamp {
        &self.lease.updated_at
    }

    pub(super) fn live(&self) -> &'a dyn ProviderSession {
        self.scope.live()
    }
}

/// The serialized owner must first drain any buffered natural terminal and
/// supply the exact private scope minted before any Stop intent. Once this
/// admits or claims the effect, an error leaves it unresolved, not retryable.
#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
pub(super) async fn begin_bound_second_acp_stop<'scope, 'a>(
    outbox: &SqliteOutbox,
    scope: &'scope BoundSecondInterruptScope<'a>,
    adapter: &AcpProviderAdapter,
    command: &ServerCommand,
    event_ids: &mut IdAllocator,
) -> Stored<PreparedBoundSecondStop<'scope, 'a>> {
    let route = scope.root();
    let binding = scope.native();
    let live = scope.live();
    let store = scope.store();
    if command.command_id() != scope.command()
        || command.type_tag() != "run.interrupt"
        || command.thread_id() != route.thread
        || command.id_field::<RunId>("runId").as_ref().ok() != Some(route.run)
        || !matches!(command.opt_bool_field("holdQueue"), Ok(None | Some(false)))
        || !matches!(command.opt_str_field("reason"), Ok(None))
        || adapter.instance_id() != route.instance
        || live.provider_session() != binding.ready()
    {
        return Err(refused());
    }

    let caps = adapter.capabilities().await.map_err(|_| refused())?;
    let (state, ordinal, version) = load_active(store, binding)?;
    let (native_thread, provider_turn) = second_stop_records(&state, scope)?;
    let payload = prepare_bound_acp_wire_interrupt(
        BoundInterrupt {
            thread: route.thread,
            provider_thread: route.provider_thread,
            provider_turn: route.provider_turn,
            session_id: binding.session(),
            instance: route.instance,
            driver: "acp",
            attempt: route.attempt,
            root_node: route.root_node,
        },
        adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().ok_or_else(refused)?,
            provider_thread: native_thread,
            provider_turn,
            live_session: live.provider_session(),
        },
    )
    .map_err(|_| refused())?;

    let at = Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    );
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command,
            now: at.clone(),
            ids: event_ids,
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: binding.session().as_str(),
            supports_interrupt: caps["turns"]["supportsInterrupt"] == true,
            next_turn_item_ordinal: ordinal,
        },
    )
    .map_err(|_| refused())?;
    let [pending] = plan.effects.as_slice() else {
        return Err(refused());
    };
    if pending.id.as_str()
        != format!(
            "effect:{}:provider-turn.interrupt:{}",
            scope.command(),
            route.provider_turn
        )
    {
        return Err(refused());
    }
    let committed = commit_single_thread(
        store,
        CommitInput {
            command,
            accepted_at: at,
            events: &plan.events,
            effects: &plan.effects,
            cancel_unsettled: plan.cancel_unsettled.as_ref(),
        },
        |tx, events| {
            scope.require_original_genesis(tx)?;
            let occupied: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                   WHERE effect_id=?1 OR command_id=?2)",
                params![pending.id.as_str(), scope.command().as_str()],
                |row| row.get(0),
            )?;
            if occupied
                || next_ordinal(tx, route.thread)? != ordinal
                || current_stream_version(tx, route.thread)?
                    != version.checked_add(1).ok_or_else(refused)?
                || !has_project(tx, binding)?
            {
                return Err(refused());
            }
            project_active_interrupt_request(tx, &scope.binding(), route.attempt, events)
        },
    )?;
    if !committed.result.committed {
        return Err(refused());
    }
    outbox.notify_committed();
    let request = ClaimRequest {
        worker_id: BOUND_SECOND_STOP_WORKER.to_owned(),
        exclude_restart_continuations: true,
        ..Default::default()
    };
    let lease = if scope.selected_local_start().is_some() {
        let [signal] = committed.result.stored_events.as_slice() else {
            return Err(refused());
        };
        let accepted = signal.event.base.occurred_at.as_str();
        let sequence = i64::try_from(signal.sequence).map_err(|_| refused())?;
        let signal_payload = signal.event.payload.to_string();
        let request_payload = pending.request.to_wire().to_string();
        outbox.claim_scoped_interrupt_verified(
            store.connection(),
            &request,
            &pending.id,
            scope.command(),
            route.thread,
            0,
            |tx| {
                if scope.require_original_genesis(tx).is_err() {
                    return Ok(false);
                }
                // Bind the candidate to the exact just-committed signal,
                // its receipt and its original generation-zero wire intent.
                tx.query_row(
                    "SELECT EXISTS(
                       SELECT 1 FROM orchestration_v2_effect_outbox AS pending
                       JOIN orchestration_command_receipts AS receipt
                         ON receipt.command_id=pending.command_id
                       JOIN orchestration_events AS event ON event.sequence=receipt.result_sequence
                       WHERE pending.effect_id=?1 AND pending.command_id=?2 AND pending.thread_id=?3
                         AND pending.status='pending' AND pending.attempt_count=0
                         AND pending.lease_owner IS NULL AND pending.lease_expires_at IS NULL
                         AND pending.completed_at IS NULL AND pending.last_error IS NULL
                         AND pending.created_at=?4 AND pending.updated_at=?4 AND pending.available_at=?4
                         AND pending.payload_json=?5
                         AND receipt.status='accepted' AND receipt.error IS NULL
                         AND receipt.aggregate_kind='thread' AND receipt.aggregate_id=?3
                         AND receipt.command_type='run.interrupt' AND receipt.accepted_at=?4
                         AND receipt.result_sequence=?6
                         AND event.event_id=?7 AND event.command_id=?2 AND event.stream_id=?3
                         AND event.occurred_at=?4 AND event.payload_json=?8
                     )",
                    params![
                        pending.id.as_str(), scope.command().as_str(), route.thread.as_str(),
                        accepted, request_payload, sequence, signal.event.base.id.as_str(),
                        signal_payload,
                    ],
                    |row| row.get(0),
                )
            },
            |tx, leased| {
                Ok(leased.request == pending.request
                    && require_second_stop_lease_in(tx, scope, leased).is_ok())
            },
        )
    } else {
        outbox
            .claim_scoped_interrupt(&request, &pending.id, scope.command(), route.thread)
            .await
    }
    .map_err(|_| refused())?
    .ok_or_else(refused)?;
    if lease.id != pending.id
        || &lease.command_id != scope.command()
        || &lease.thread_id != route.thread
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || lease.lease_owner.as_deref() != Some(BOUND_SECOND_STOP_WORKER)
        || lease.request != pending.request
    {
        return Err(refused());
    }
    require_second_stop_lease(scope, &lease)?;
    Ok(PreparedBoundSecondStop {
        scope,
        lease,
        payload,
    })
}

fn second_stop_claim(lease: &EffectRow) -> InterruptDeliveryClaim<'_> {
    InterruptDeliveryClaim {
        effect: &lease.id,
        worker_id: BOUND_SECOND_STOP_WORKER,
        claim_attempt_count: lease.attempt_count,
    }
}

fn require_second_stop_lease(
    scope: &BoundSecondInterruptScope<'_>,
    lease: &EffectRow,
) -> Stored<()> {
    let tx = scope.store().connection().unchecked_transaction()?;
    require_second_stop_lease_in(&tx, scope, lease)?;
    tx.commit()?;
    Ok(())
}

fn require_second_stop_lease_in(
    tx: &Transaction<'_>,
    scope: &BoundSecondInterruptScope<'_>,
    lease: &EffectRow,
) -> Stored<()> {
    require_claimed_bound_second_interrupt(tx, &second_stop_claim(lease), scope)?;
    let exact: bool = if scope.selected_local_start().is_some() {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
               WHERE effect_id=?1 AND updated_at=?2 AND payload_json=?3
                 AND created_at=?4 AND available_at=?5)",
            params![
                lease.id.as_str(),
                lease.updated_at.as_str(),
                lease.request.to_wire().to_string(),
                lease.created_at.as_str(),
                lease.available_at.as_str(),
            ],
            |row| row.get(0),
        )?
    } else {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
               WHERE effect_id=?1 AND updated_at=?2)",
            params![lease.id.as_str(), lease.updated_at.as_str()],
            |row| row.get(0),
        )?
    };
    if !exact {
        return Err(refused());
    }
    Ok(())
}

fn second_stop_records<'a>(
    state: &'a ThreadState,
    scope: &BoundSecondInterruptScope<'_>,
) -> Stored<(&'a Value, &'a Value)> {
    let route = scope.root();
    let binding = scope.native();
    let current = state.run(route.run).ok_or_else(refused)?;
    let latest = state.latest_run().ok_or_else(refused)?;
    let [native] = state.provider_threads.as_slice() else {
        return Err(refused());
    };
    if current != latest
        || current["ordinal"] != 2
        || current["status"] != "running"
        || current["activeAttemptId"] != route.attempt.as_str()
        || current["rootNodeId"] != route.root_node.as_str()
        || state.runs.len() != 2
        || !state
            .runs
            .iter()
            .any(|row| row["ordinal"] == 1 && row["status"] == "completed")
        || state.attempts.len() != 2
        || !state.attempts.iter().any(|row| {
            row["id"] == route.attempt.as_str()
                && row["runId"] == route.run.as_str()
                && row["rootNodeId"] == route.root_node.as_str()
                && row["nativeThreadId"] == binding.native_session()
                && row["status"] == "running"
        })
        || state.nodes.len() != 2
        || !state.nodes.iter().any(|row| {
            row["id"] == route.root_node.as_str()
                && row["runId"] == route.run.as_str()
                && row["status"] == "running"
        })
        || native["providerSessionId"] != binding.session().as_str()
        || native["nativeThreadRef"]["nativeId"] != binding.native_session()
        || native["firstRunOrdinal"] != 1
        || native["lastRunOrdinal"] != 2
        || state.provider_turns.len() != 2
        || !state
            .provider_turns
            .iter()
            .any(|row| row["ordinal"] == 1 && row["status"] == "completed")
    {
        return Err(refused());
    }
    let turn = state
        .provider_turns
        .iter()
        .find(|turn| {
            turn["id"] == route.provider_turn.as_str()
                && turn["ordinal"] == 2
                && turn["status"] == "running"
                && turn["runAttemptId"] == route.attempt.as_str()
                && turn["nodeId"] == route.root_node.as_str()
                && turn["nativeThreadRef"] == native["nativeThreadRef"]
                && turn.get("nativeTurnRef") == Some(&Value::Null)
        })
        .ok_or_else(refused)?;
    Ok((native, turn))
}

/// The independently approved caller uses precisely the bare pinned command.
pub(super) fn bare_original_thread_stop(command: &ServerCommand) -> bool {
    command.origin() == Origin::Client
        && command.type_tag() == "thread.stop"
        // ServerCommand keeps the variant separately from the body.
        && command.body().len() == 2
        && ["commandId", "threadId"]
            .iter()
            .all(|key| command.body().contains_key(*key))
}

pub(super) fn require_original_thread_stop_surface(
    store: &Store,
    binding: &BoundAcpStart,
    route: BoundAcpStopRoute<'_>,
) -> Stored<()> {
    let (state, _, _) = load_active(store, binding)?;
    original_empty_surface(&state)?;
    let tx = store.connection().unchecked_transaction()?;
    require_original_stop_indexed_empty(&tx, binding, &route)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn require_original_live_thread_stop_surface(
    store: &Store,
    binding: &BoundAcpStart,
    route: BoundAcpStopRoute<'_>,
    witness: &LiveAssistantWitness,
) -> Stored<()> {
    let (state, _, _) = load_active(store, binding)?;
    require_original_stop_surface(&state, Some(witness))?;
    let tx = store.connection().unchecked_transaction()?;
    require_original_stop_indexed_surface(&tx, binding, &route, Some(witness))?;
    tx.commit()?;
    Ok(())
}

fn original_empty_surface(state: &ThreadState) -> Stored<()> {
    require_original_stop_surface(state, None)
}

fn require_original_stop_surface(
    state: &ThreadState,
    witness: Option<&LiveAssistantWitness>,
) -> Stored<()> {
    let exact_surface = if let Some(witness) = witness {
        witness.matches_running_surface(state)
    } else {
        matches!(state.messages.as_slice(), [message] if message["role"]=="user"
            && !message.get("delegatedCompletion").is_some_and(|v| !v.is_null()))
            && matches!(state.turn_items.as_slice(), [item] if item["type"]=="user_message")
    };
    let app = state.thread.as_ref().ok_or_else(refused)?;
    let one_run = state.runs.as_slice();
    if !matches!(one_run, [run] if run["status"]=="running" && run["ordinal"]==1
        && !run.get("delegatedCompletion").is_some_and(|v| !v.is_null())
        && !run.get("restartContinuationOfRunId").is_some_and(|v| !v.is_null()))
        || state.attempts.len() != 1
        || state.nodes.len() != 1
        || state.provider_threads.len() != 1
        || state.provider_turns.len() != 1
        || !state.subagents.is_empty()
        || !state.runtime_requests.is_empty()
        || !exact_surface
        || [
            "limitRecovery",
            "forkedFrom",
            "delegatedFrom",
            "activeWorktreeSetup",
        ]
        .iter()
        .any(|key| app.get(*key).is_some_and(|v| !v.is_null()))
        || app
            .get("pullRequests")
            .is_some_and(|v| v.as_array().is_none_or(|rows| !rows.is_empty()))
        || state.provider_threads.iter().any(|row| {
            row.get("pendingBackgroundTasks")
                .is_some_and(|v| v.as_array().is_none_or(|rows| !rows.is_empty()))
        })
    {
        return Err(refused());
    }
    Ok(())
}

fn require_original_stop_indexed_empty(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    route: &BoundAcpStopRoute<'_>,
) -> Stored<()> {
    require_original_stop_indexed_surface(tx, binding, route, None)
}

fn require_original_stop_indexed_surface(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    route: &BoundAcpStopRoute<'_>,
    witness: Option<&LiveAssistantWitness>,
) -> Stored<()> {
    if binding.thread() != route.thread || !has_project(tx, binding)? {
        return Err(refused());
    }
    if let Some(witness) = witness {
        require_existing_pair(
            tx,
            &TextBinding {
                thread: route.thread,
                run: route.run,
                node: route.root,
                driver: "acp",
                instance: route.instance,
                provider_thread: Some(route.provider_thread),
                provider_turn: Some(route.provider_turn),
            },
            witness,
        )?;
    }
    let safe: bool = tx.query_row(
        "SELECT
            (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 LIMIT 2))=1
            AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2 AND status='running')
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1)
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1)
            AND CASE WHEN ?5 THEN
                (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1)=2
                AND (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items
                     WHERE thread_id=?1 AND type='user_message')=1
                AND (SELECT COUNT(*) FROM orchestration_v2_projection_messages WHERE thread_id=?1)=2
                AND (SELECT COUNT(*) FROM orchestration_v2_projection_messages
                     WHERE thread_id=?1 AND role='user')=1
              ELSE
                NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type<>'user_message')
                AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role<>'user')
              END
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads p WHERE p.thread_id=?1
                AND CASE WHEN json_valid(p.payload_json) AND octet_length(p.payload_json)<=?4 THEN
                  json_type(p.payload_json,'$.pendingBackgroundTasks') IS NOT NULL
                  AND COALESCE(json_array_length(p.payload_json,'$.pendingBackgroundTasks')=0
                    AND json_type(p.payload_json,'$.pendingBackgroundTasks')='array',0)=0
                ELSE 1 END)
            AND EXISTS(SELECT 1 FROM orchestration_v2_projection_threads t
               WHERE t.thread_id=?1 AND t.project_id=?3 AND CASE
                 WHEN json_valid(t.payload_json) AND octet_length(t.payload_json)<=?4 THEN
                    json_extract(t.payload_json,'$.limitRecovery') IS NULL
                    AND json_extract(t.payload_json,'$.forkedFrom') IS NULL
                    AND json_extract(t.payload_json,'$.delegatedFrom') IS NULL
                    AND json_extract(t.payload_json,'$.activeWorktreeSetup') IS NULL
                    AND (json_type(t.payload_json,'$.pullRequests') IS NULL OR
                      (json_type(t.payload_json,'$.pullRequests')='array'
                       AND json_array_length(t.payload_json,'$.pullRequests')=0))
                 ELSE 0 END)",
        params![route.thread.as_str(), route.run.as_str(), binding.project().as_str(), MAX_RECORD, witness.is_some()],
        |row| row.get(0),
    )?;
    if !safe {
        return Err(refused());
    }
    Ok(())
}

/// Prove the original receipt and the exact accepted Stop signal/effect
/// together. An accepted receipt is not proof the peer honoured the Stop.
pub(super) fn read_original_thread_stop_sequence(
    store: &Store,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    run: &RunId,
    attempt: &RunAttemptId,
    root: &NodeId,
) -> Stored<u64> {
    if !bare_original_thread_stop(command) || command.thread_id() != binding.thread() {
        return Err(refused());
    }
    let tx = store.connection().unchecked_transaction()?;
    if !has_project(&tx, binding)? {
        return Err(refused());
    }
    let prior = read_early_thread_replay(store, command)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let [signal] = prior.stored_events.as_slice() else {
        return Err(refused());
    };
    let turn = format!("acp-text-turn:{attempt}:1");
    let event = &signal.event;
    if !(1..=MAX_ORDINAL).contains(&prior.sequence)
        || signal.sequence != prior.sequence
        || signal.command_id.as_ref() != Some(command.command_id())
        || event.kind.as_str() != "turn-item.updated"
        || event.thread_id() != binding.thread()
        || event.base.run_id.as_ref() != Some(run)
        || event.base.node_id.as_ref() != Some(root)
        || event.base.provider_instance_id.as_ref() != Some(binding.instance())
        || event.payload["type"] != "run_interrupt_request"
        || event.payload["status"] != "completed"
        || event.payload["message"] != "Stopped by user"
        || event.payload["threadId"] != binding.thread().as_str()
        || event.payload["runId"] != run.as_str()
        || event.payload["nodeId"] != root.as_str()
        || event.payload["providerThreadId"] != binding.provider_thread().as_str()
        || event.payload["providerTurnId"] != turn
    {
        return Err(refused());
    }
    let effect = format!(
        "effect:{}:provider-turn.interrupt:{turn}",
        command.command_id()
    );
    let request = json!({"type":"provider-turn.interrupt","providerSessionId":binding.session(),
                       "providerThreadId":binding.provider_thread(),"providerTurnId":turn})
    .to_string();
    let exact: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox stop
          JOIN orchestration_command_receipts receipt ON receipt.command_id=stop.command_id
          WHERE stop.effect_id=?1 AND stop.command_id=?2 AND stop.thread_id=?3
            AND stop.payload_json=?4 AND stop.created_at=?5
            AND receipt.aggregate_kind='thread' AND receipt.aggregate_id=?3
            AND receipt.command_type='thread.stop' AND receipt.status='accepted' AND receipt.error IS NULL
            AND receipt.accepted_at=?5 AND receipt.result_sequence=?6)",
        params![effect, command.command_id().as_str(), binding.thread().as_str(), request,
                event.base.occurred_at.as_str(), prior.sequence],
        |row| row.get(0),
    )?;
    if !exact {
        return Err(refused());
    }
    tx.commit()?;
    Ok(prior.sequence)
}

fn has_project(tx: &Transaction<'_>, binding: &BoundAcpStart) -> Stored<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND project_id=?2 AND archived_at IS NULL AND deleted_at IS NULL)",
        params![binding.thread().as_str(), binding.project().as_str()],
        |row| row.get(0),
    )?)
}

fn load_active(store: &Store, binding: &BoundAcpStart) -> Stored<(ThreadState, u64, u64)> {
    let tx = store.connection().unchecked_transaction()?;
    let thread = binding.thread().as_str();
    let (count, safe): (usize, usize) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(CASE
            WHEN application_event_version=2
                AND typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=?2
            THEN CASE WHEN json_valid(payload_json) AND json_valid(metadata_json)
                THEN CASE WHEN json_type(payload_json,'$.promptSequence') IS NULL THEN 1 ELSE 0 END
                ELSE 0 END
            ELSE 0 END),0)
         FROM (SELECT application_event_version,payload_json,metadata_json
            FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1
            ORDER BY stream_version LIMIT ?3)",
        params![thread, MAX_RECORD, MAX_HISTORY + 1],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count == 0 || count != safe || count > MAX_HISTORY {
        return Err(refused());
    }
    let events = EventStore::new(store)
        .read_agent_events(&ReadQuery {
            thread_id: Some(thread.to_owned()),
            limit: Some((MAX_HISTORY + 1) as i64),
            ..Default::default()
        })?
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| refused())?;
    if events.len() != count
        || events
            .iter()
            .any(|row| row.event.thread_id() != binding.thread())
    {
        return Err(refused());
    }
    let version = current_stream_version(&tx, binding.thread())?;
    let app: String = tx.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND project_id=?2 AND archived_at IS NULL AND deleted_at IS NULL
         AND typeof(payload_json)='text' AND octet_length(payload_json)<=?3",
        params![thread, binding.project().as_str(), MAX_RECORD],
        |row| row.get(0),
    )?;
    let mut state = projector::fold(events);
    state.thread = Some(serde_json::from_str::<Value>(&app).map_err(|_| refused())?);
    let next = next_ordinal(&tx, binding.thread())?;
    tx.commit()?;
    Ok((state, next, version))
}

fn current_stream_version(tx: &Transaction<'_>, thread: &ThreadId) -> Stored<u64> {
    Ok(tx.query_row(
        "SELECT COALESCE(MAX(stream_version),0) FROM orchestration_events
         WHERE aggregate_kind='thread' AND stream_id=?1",
        [thread.as_str()],
        |row| row.get(0),
    )?)
}

fn next_ordinal(tx: &Transaction<'_>, thread: &ThreadId) -> Stored<u64> {
    let max: u64 = tx.query_row(
        "SELECT COALESCE(MAX(ordinal),0) FROM (
            SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
            UNION ALL
            SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
        )",
        [thread.as_str()],
        |row| row.get(0),
    )?;
    max.checked_add(1)
        .filter(|next| *next <= MAX_ORDINAL)
        .ok_or_else(refused)
}

fn refused() -> StoreError {
    StoreError("bound ACP Stop preparation conflict".into())
}

#[cfg(test)]
mod original_stop_tests {
    use super::*;

    fn active() -> ThreadState {
        ThreadState {
            thread: Some(json!({"id":"generated-thread","forkedFrom":null,"pullRequests":[]})),
            runs: vec![json!({"id":"generated-run","ordinal":1,"status":"running"})],
            attempts: vec![json!({"id":"one-attempt"})],
            nodes: vec![json!({"id":"one-node"})],
            provider_threads: vec![json!({"id":"one-native-thread","pendingBackgroundTasks":[]})],
            provider_turns: vec![json!({"id":"one-turn"})],
            messages: vec![json!({"id":"one-message","role":"user"})],
            turn_items: vec![json!({"id":"one-item","type":"user_message"})],
            ..ThreadState::default()
        }
    }

    #[test]
    fn indexed_original_stop_guard_detects_a_queued_run_in_the_same_projection_store() {
        let project = ProjectId::new("fixture-project");
        let thread = ThreadId::new("fixture-thread");
        let instance = ProviderInstanceId::new("fixture-instance");
        let session = ProviderSessionId::new("fixture-session");
        let provider_thread = ProviderThreadId::new("fixture-provider-thread");
        let turn = ProviderTurnId::new("fixture-turn");
        let run = RunId::new("fixture-running");
        let attempt = RunAttemptId::new("fixture-attempt");
        let root = NodeId::new("fixture-root");
        let at = "2026-05-01T10:00:00.000Z";
        let ready = json!({"id":session,"driver":"acp","status":"ready","providerInstanceId":instance,
            "cwd":"/generated-fixture","lastError":null,"capabilities":{},"createdAt":at,"updatedAt":at});
        let idle = json!({"id":provider_thread,"driver":"acp","status":"idle","appThreadId":thread,
            "providerInstanceId":instance,"providerSessionId":session,"ownerNodeId":null,
            "firstRunOrdinal":null,"lastRunOrdinal":null,"nativeConversationHeadRef":null,
            "nativeThreadRef":{"driver":"acp","nativeId":"generated-peer","strength":"strong"},
            "forkedFrom":null,"contextUsage":null,"handoffIds":[],"createdAt":at,"updatedAt":at});
        let bound = BoundAcpStart::capture(
            &project,
            &thread,
            &session,
            &instance,
            std::path::Path::new("/generated-fixture"),
            &ready,
            &idle,
        )
        .unwrap();
        let route = BoundAcpStopRoute {
            thread: &thread,
            run: &run,
            attempt: &attempt,
            root: &root,
            instance: &instance,
            session: &session,
            provider_thread: &provider_thread,
            provider_turn: &turn,
            native_session: "generated-peer",
        };
        let store = Store::open_memory().unwrap();
        store.connection().execute(
            "INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
             VALUES(?1,?2,'Generated','fixture','approval-required','default',?3,?3,'{}')",
            params![thread.as_str(),project.as_str(),at],
        ).unwrap();
        let add_run = |id: &str, status: &str, ordinal: i64| {
            store
                .connection()
                .execute(
                    "INSERT INTO orchestration_v2_projection_runs
                    (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                 VALUES(?1,?2,?3,'fixture',?4,?5,'{}')",
                    params![id, thread.as_str(), ordinal, status, at],
                )
                .unwrap()
        };
        add_run(run.as_str(), "running", 1);
        let tx = store.connection().unchecked_transaction().unwrap();
        assert!(require_original_stop_indexed_empty(&tx, &bound, &route).is_ok());
        tx.commit().unwrap();
        add_run("fixture-queued", "queued", 2);
        let tx = store.connection().unchecked_transaction().unwrap();
        assert!(require_original_stop_indexed_empty(&tx, &bound, &route).is_err());
    }

    #[test]
    fn original_stop_requires_the_bare_command_and_provably_empty_queue_and_background() {
        let input =
            json!({"type":"thread.stop","commandId":"approved-stop","threadId":"generated-thread"});
        assert!(bare_original_thread_stop(
            &ServerCommand::decode_client(&input).unwrap()
        ));
        for (key, value) in [
            ("reason", json!("optional reasons are not implemented")),
            ("stopDelegatedTasks", json!(false)),
            ("runId", json!("a-client-cannot-select-the-run")),
        ] {
            let mut input = input.clone();
            input[key] = value;
            if let Ok(decoded) = ServerCommand::decode_client(&input) {
                assert!(!bare_original_thread_stop(&decoded));
            }
        }
        let clean = active();
        assert!(original_empty_surface(&clean).is_ok());
        let mut queued = clean.clone();
        queued
            .runs
            .push(json!({"id":"should-be-held","status":"queued"}));
        assert!(original_empty_surface(&queued).is_err());
        let mut background = clean.clone();
        background.provider_threads[0]["pendingBackgroundTasks"] = json!([{"id":"unsupported"}]);
        assert!(original_empty_surface(&background).is_err());
        let mut recovery = clean;
        recovery.thread.as_mut().unwrap()["limitRecovery"] = json!({"autoResume":true});
        assert!(original_empty_surface(&recovery).is_err());
    }
}
