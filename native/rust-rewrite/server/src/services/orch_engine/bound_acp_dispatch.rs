//! Owner-only dispatch for an already-open ACP peer. No route or process is opened.

use std::{path::Path, time::Duration};

use tokio::{sync::broadcast, time::timeout};

use super::{
    bound_acp_begin::{
        BoundAcpBeginRequest, begin_bound_acp_turn, begin_bound_acp_turn_with_enrollment,
    },
    bound_acp_selected_enrollment::SelectedEnrollmentProof,
    bound_acp_start::BoundAcpStart,
    bound_acp_stop::BoundAcpStopRoute,
    ids::{
        CheckpointScopeId, CommandId, IdAllocator, NodeId, ProviderTurnId, RunAttemptId, RunId,
        Timestamp,
    },
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_running_provider_turn,
    },
    outbox_sqlite::SqliteOutbox,
    provider::{AdapterEvent, ProviderSession},
    provider_turn_sqlite::persist_claimed_running_provider_turn,
    run_completion::RootCompletionScope,
    run_start_sqlite::RunStartTarget,
    start_ack_sqlite::acknowledge_claimed_start,
    start_claim_delivery_sqlite::StartDeliveryClaim,
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};

const FIRST_RUNNING_TIMEOUT: Duration = Duration::from_secs(5);

/// A locally admitted and durably running turn. This is not a remote
/// acceptance receipt, a restart token, or permission to dispatch again.
#[must_use]
pub struct BoundAcpRunning<'a> {
    binding: BoundAcpStart,
    live: &'a dyn ProviderSession,
    command: CommandId,
    run: RunId,
    attempt: RunAttemptId,
    root: NodeId,
    checkpoint_scope: CheckpointScopeId,
    provider_turn: ProviderTurnId,
    running: AdapterEvent,
    frames: broadcast::Receiver<AdapterEvent>,
}

impl BoundAcpRunning<'_> {
    pub fn binding(&self) -> &BoundAcpStart {
        &self.binding
    }

    pub fn scope(&self) -> RootCompletionScope<'_> {
        RootCompletionScope {
            thread: self.binding.thread(),
            run: &self.run,
            attempt: &self.attempt,
            root_node: &self.root,
            provider_thread: self.binding.provider_thread(),
            provider_turn: &self.provider_turn,
            checkpoint_scope: &self.checkpoint_scope,
            instance: self.binding.instance(),
            driver: "acp",
        }
    }

    pub fn stop_route(&self) -> BoundAcpStopRoute<'_> {
        BoundAcpStopRoute {
            thread: self.binding.thread(),
            run: &self.run,
            attempt: &self.attempt,
            root: &self.root,
            instance: self.binding.instance(),
            session: self.binding.session(),
            provider_thread: self.binding.provider_thread(),
            provider_turn: &self.provider_turn,
            native_session: self.binding.native_session(),
        }
    }

    pub fn command_id(&self) -> &CommandId {
        &self.command
    }

    pub fn live(&self) -> &dyn ProviderSession {
        self.live
    }

    pub fn running(&self) -> &AdapterEvent {
        &self.running
    }

    pub fn receiver(&mut self) -> &mut broadcast::Receiver<AdapterEvent> {
        &mut self.frames
    }
}

/// The supplied Store and Outbox must address the same isolated database.
/// The route owner must serialize replacement and delivery throughout this
/// operation and its subsequent use of the returned stream. On failure or
/// cancellation after admission, delivery may be ambiguous. Do not retry,
/// manufacture a result, or give this route to another owner.
pub async fn dispatch_bound_acp_turn<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    request: BoundAcpBeginRequest<'_>,
    ids: &mut IdAllocator,
) -> Stored<BoundAcpRunning<'a>> {
    dispatch_bound_acp_turn_with_enrollment(
        store,
        outbox,
        binding,
        adapter,
        live,
        request,
        (ids, None),
    )
    .await
}

pub(super) async fn dispatch_bound_acp_turn_with_enrollment<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    request: BoundAcpBeginRequest<'_>,
    context: (&mut IdAllocator, Option<&SelectedEnrollmentProof>),
) -> Stored<BoundAcpRunning<'a>> {
    let (ids, enrollment) = context;
    let owned_binding = BoundAcpStart::capture(
        binding.project(),
        binding.thread(),
        binding.session(),
        binding.instance(),
        Path::new(binding.cwd()),
        binding.ready(),
        binding.idle(),
    )?;
    let (command, run, attempt, root, checkpoint_scope) = (
        request.command.command_id().clone(),
        request.run.clone(),
        request.attempt.clone(),
        request.root.clone(),
        request.checkpoint_scope.clone(),
    );

    // Subscribe before staging the exact claim so there is no await between
    // the checked grant returned by begin and invoking the retained handle.
    let mut frames = live.subscribe();
    let prepared = if let Some(enrollment) = enrollment {
        begin_bound_acp_turn_with_enrollment(
            store,
            outbox,
            binding,
            adapter,
            live,
            request,
            (ids, Some(enrollment)),
        )
        .await?
    } else {
        begin_bound_acp_turn(store, outbox, binding, adapter, live, request, ids).await?
    };
    let (delivery, lease) = prepared.into_parts();
    let provider_turn = delivery.provider_turn().clone();
    let worker_id = lease.lease_owner.as_deref().ok_or_else(ambiguous)?;
    let running = timeout(FIRST_RUNNING_TIMEOUT, async {
        live.start_turn(delivery.into_turn_input())
            .await
            .map_err(|_| ambiguous())?;
        // Only the first local Running frame can establish ownership; a lag,
        // close, or unexpected frame is not a license to scan for another turn.
        frames.recv().await.map_err(|_| ambiguous())
    })
    .await
    .map_err(|_| ambiguous())??;

    let started_at = running
        .field("providerTurn")
        .and_then(|turn| turn["startedAt"].as_str())
        .filter(|at| at.len() == 24)
        .ok_or_else(ambiguous)?;
    let observed = Timestamp::new(started_at);
    let now = jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    if observed.as_str() > now.as_str() {
        return Err(ambiguous());
    }

    let fact = normalize_running_provider_turn(
        TextBinding {
            thread: binding.thread(),
            run: &run,
            node: &root,
            driver: "acp",
            instance: binding.instance(),
            provider_thread: Some(binding.provider_thread()),
            provider_turn: Some(&provider_turn),
        },
        binding.instance(),
        &running,
        ProviderTurnUpdateScope {
            attempt: &attempt,
            ordinal: 1,
            native_turn_id: None,
            native_thread_id: Some(binding.native_session()),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: ids.next_event_id(),
            raw_event_id: None,
            occurred_at: observed,
        },
    )
    .map_err(|_| ambiguous())?;
    let target = RunStartTarget {
        thread: binding.thread(),
        run: &run,
        attempt: &attempt,
        root_node: &root,
        provider_thread: binding.provider_thread(),
        provider_session: binding.session(),
        instance: binding.instance(),
        driver: "acp",
    };
    persist_claimed_running_provider_turn(
        store,
        &StartDeliveryClaim {
            effect: &lease.id,
            worker_id,
            claim_attempt_count: lease.attempt_count,
        },
        &target,
        &provider_turn,
        binding.native_session(),
        &fact,
    )
    .map_err(|_| ambiguous())?;
    acknowledge_claimed_start(store, &target, &lease, &provider_turn, &Timestamp::new(now))
        .map_err(|_| ambiguous())?;
    outbox.notify_committed();

    Ok(BoundAcpRunning {
        binding: owned_binding,
        live,
        command,
        run,
        attempt,
        root,
        checkpoint_scope,
        provider_turn,
        running,
        frames,
    })
}

fn ambiguous() -> StoreError {
    StoreError("bound ACP Send outcome is unresolved; do not retry".into())
}
