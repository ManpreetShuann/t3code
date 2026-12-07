//! First-send preparation for an explicitly owned bound ACP session.
//! This runs local SQLite transactions only. It never launches, sends,
//! consumes provider frames, acknowledges a Start, or registers an RPC.

use std::time::Duration;

use serde_json::Map;

use super::{
    bound_acp_delivery::{BoundAcpDelivery, PreparedBoundAcpStart, prepare_bound_acp_delivery},
    bound_acp_model_policy::{BoundAcpModelPreference, authorize_first_model},
    bound_acp_selected_enrollment::SelectedEnrollmentProof,
    bound_acp_session_sqlite::{
        register_bound_acp_ready_session, register_bound_acp_ready_session_with_enrollment,
    },
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    effect::EffectStatus,
    first_send::FirstSendIds,
    first_send_sqlite::{
        FirstSendRequest, persist_scoped_bound_acp_first_send,
        persist_scoped_bound_acp_first_send_with_enrollment,
    },
    ids::{
        CheckpointScopeId, EffectId, IdAllocator, MessageId, NodeId, RunAttemptId, RunId, Timestamp,
    },
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    outbox::{ClaimRequest, EffectRow},
    outbox_sqlite::SqliteOutbox,
    provider::{ModelSelection, ProviderAdapter, ProviderSession, SelectionTransitionInput},
    run_start::{ResolvedRootStart, RootStartScope},
    run_start_sqlite::prepare_and_persist_claimed_bound_root_start,
    start_claim_delivery_sqlite::StartDeliveryClaim,
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};

/// Exact app-owned first-turn inputs, not values to resolve from RPC.
pub struct BoundAcpBeginRequest<'a> {
    pub command: &'a ServerCommand,
    pub message: &'a MessageId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root: &'a NodeId,
    pub checkpoint_scope: &'a CheckpointScopeId,
    pub model: &'a ModelSelection,
    pub worker_id: &'a str,
}

#[must_use]
pub struct BoundAcpPreparedTurn {
    delivery: BoundAcpDelivery,
    lease: EffectRow,
}

impl BoundAcpPreparedTurn {
    pub fn delivery(&self) -> &BoundAcpDelivery {
        &self.delivery
    }
    pub fn lease(&self) -> &EffectRow {
        &self.lease
    }
    pub fn into_parts(self) -> (BoundAcpDelivery, EffectRow) {
        (self.delivery, self.lease)
    }
}

/// Stage the already observed ready session and admit only a newly submitted
/// ordinary text prompt. The caller controls a disposable Store and its paired
/// outbox on the exact same database, owns the live transport, and serializes
/// this operation with replacement, cancel and dispatch for this thread.
///
/// Failures after local admission or claim leave durable unresolved work; this
/// method never retries, repairs, or reclaims a previous process-bound Start.
/// The requested model must match the peer's validated startup advertisement.
/// This does not change the model or substitute for the caller's approval policy.
pub async fn begin_bound_acp_turn(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &dyn ProviderSession,
    input: BoundAcpBeginRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<BoundAcpPreparedTurn> {
    begin_bound_acp_turn_with_enrollment(
        store,
        outbox,
        binding,
        adapter,
        live,
        input,
        (event_ids, None),
    )
    .await
}

pub(super) async fn begin_bound_acp_turn_with_enrollment(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &dyn ProviderSession,
    input: BoundAcpBeginRequest<'_>,
    context: (&mut IdAllocator, Option<&SelectedEnrollmentProof>),
) -> Stored<BoundAcpPreparedTurn> {
    let (event_ids, enrollment) = context;
    if adapter.driver() != "acp"
        || adapter.instance_id() != binding.instance()
        || live.provider_session() != binding.ready()
        || input.command.thread_id() != binding.thread()
        || !entity(input.worker_id, 256)
        || ![
            input.command.command_id().as_str(),
            input.message.as_str(),
            input.run.as_str(),
            input.attempt.as_str(),
            input.root.as_str(),
            input.checkpoint_scope.as_str(),
        ]
        .into_iter()
        .all(|id| entity(id, 512))
    {
        return Err(conflict());
    }
    let requested_model = input
        .model
        .get("model")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(conflict)?;
    authorize_first_model(
        BoundAcpModelPreference::Exact(requested_model),
        live.confirmed_startup_model(),
        true,
    )
    .map_err(|_| conflict())?;
    bind_ordinary_text_dispatch(input.command, binding.thread(), input.message)
        .map_err(|_| conflict())?;
    let selection = adapter
        .plan_selection_transition(SelectionTransitionInput {
            provider_thread: Some(binding.idle().clone()),
            previous: input.model.clone(),
            next: input.model.clone(),
            rest: Map::new(),
        })
        .await
        .map_err(|_| conflict())?;
    if selection
        .body
        .get("type")
        .and_then(serde_json::Value::as_str)
        != Some("apply_on_next_turn")
    {
        return Err(conflict());
    }

    let accepted_at = clock_at_or_after(&[
        binding.ready()["updatedAt"].as_str().ok_or_else(conflict)?,
        binding.idle()["updatedAt"].as_str().ok_or_else(conflict)?,
    ])
    .await?;
    let ids = FirstSendIds {
        run: input.run,
        attempt: input.attempt,
        root: input.root,
        provider_thread: binding.provider_thread(),
        checkpoint_scope: input.checkpoint_scope,
        instance: binding.instance(),
    };
    let request = || FirstSendRequest {
        thread: binding.thread(),
        message: input.message,
        target: ids,
        provider_template: binding.idle(),
        model: input.model,
        accepted_at: &accepted_at,
    };
    let committed = if let Some(enrollment) = enrollment {
        register_bound_acp_ready_session_with_enrollment(store, binding, Some(enrollment))?;
        persist_scoped_bound_acp_first_send_with_enrollment(
            store,
            binding.project(),
            binding,
            input.command,
            request(),
            event_ids,
            Some(enrollment),
        )?
    } else {
        register_bound_acp_ready_session(store, binding)?;
        persist_scoped_bound_acp_first_send(
            store,
            binding.project(),
            binding,
            input.command,
            request(),
            event_ids,
        )?
    };
    if !committed.result.committed {
        return Err(conflict());
    }
    outbox.notify_committed();

    let effect = EffectId::new(format!(
        "effect:{}:provider-turn.start:{}",
        input.command.command_id().as_str(),
        input.run.as_str(),
    ));
    let lease = outbox
        .claim_fresh_scoped_start(
            &ClaimRequest {
                worker_id: input.worker_id.to_owned(),
                exclude_restart_continuations: true,
                ..ClaimRequest::default()
            },
            &effect,
            input.command.command_id(),
            binding.thread(),
            input.run,
        )
        .await
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    if lease.id != effect
        || &lease.thread_id != binding.thread()
        || &lease.command_id != input.command.command_id()
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || lease.lease_owner.as_deref() != Some(input.worker_id)
    {
        return Err(conflict());
    }

    let started_at = clock_at_or_after(&[accepted_at.as_str(), lease.updated_at.as_str()]).await?;
    let claim = StartDeliveryClaim {
        effect: &lease.id,
        worker_id: input.worker_id,
        claim_attempt_count: lease.attempt_count,
    };
    prepare_and_persist_claimed_bound_root_start(
        store,
        &claim,
        RootStartScope {
            thread: binding.thread(),
            run: input.run,
            attempt: input.attempt,
            root_node: input.root,
            provider_thread: binding.provider_thread(),
            provider_session: binding.session(),
            checkpoint_scope: input.checkpoint_scope,
            instance: binding.instance(),
            driver: "acp",
            native_thread_id: binding.native_session(),
        },
        ResolvedRootStart {
            provider_session: binding.ready(),
            loaded_provider_thread: binding.idle(),
        },
        &started_at,
        event_ids,
    )?;

    let delivery = prepare_bound_acp_delivery(
        store,
        binding,
        PreparedBoundAcpStart {
            command: input.command,
            request: request(),
            lease: &lease,
        },
        adapter,
        live,
    )?;
    Ok(BoundAcpPreparedTurn { delivery, lease })
}

/// The call site uses milliseconds in its own events and does not backdate
/// them to an observed handshake. Wait only for the sub-ms rounding gap.
async fn clock_at_or_after(observed: &[&str]) -> Stored<Timestamp> {
    let latest = observed
        .iter()
        .try_fold(jiff::Timestamp::MIN, |acc, value| {
            value
                .parse::<jiff::Timestamp>()
                .map(|parsed| acc.max(parsed))
                .map_err(|_| conflict())
        })?;
    if latest > jiff::Timestamp::now() {
        return Err(conflict());
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let current = jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string();
            if current.parse::<jiff::Timestamp>().map_err(|_| conflict())? >= latest {
                return Ok(Timestamp::new(current));
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .map_err(|_| conflict())?
}

fn entity(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("bound ordinary ACP first-turn preparation conflict".into())
}
