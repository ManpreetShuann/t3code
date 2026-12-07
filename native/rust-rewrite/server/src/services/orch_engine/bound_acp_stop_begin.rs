//! Admit an explicitly owned, ordinary first-run Stop without wire I/O.
use rusqlite::{Transaction, params};
use serde_json::Value;

use super::{
    active_interrupt_claim_sqlite::InterruptDeliveryClaim,
    bound_acp_start::BoundAcpStart,
    bound_acp_stop::{BoundAcpStopRoute, CheckedAcpStop, prepare_ordinary_bound_acp_stop},
    command::ServerCommand,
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
    provider::{Adapted, ProviderAdapter, ProviderSession},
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
    if route.thread != binding.thread()
        || route.instance != binding.instance()
        || route.session != binding.session()
        || route.provider_thread != binding.provider_thread()
        || route.native_session != binding.native_session()
        || live.provider_session() != binding.ready()
        || adapter.instance_id() != route.instance
        || command.thread_id() != route.thread
        || command.type_tag() != "run.interrupt"
        || command.id_field::<RunId>("runId").as_ref().ok() != Some(route.run)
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
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command,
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
        live,
    };
    let checked =
        prepare_ordinary_bound_acp_stop(store, &proof.claim(), proof.route(), adapter, live)?;
    Ok(PreparedBoundAcpStop { checked, proof })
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
