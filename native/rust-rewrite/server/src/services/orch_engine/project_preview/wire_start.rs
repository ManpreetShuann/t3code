//! Durable startup for one explicitly selected, process-free ACP preview.
//! Both the in-memory wire peer and disposable SQLite store are private.
use std::{sync::Arc, time::Duration};

#[cfg(test)]
use super::super::provider::ProviderAdapter;
use serde_json::{Map, Value, json};
use tokio::{sync::broadcast, time::timeout};
use uuid::Uuid;

use crate::{
    acp_provider_adapter::{AcpProviderAdapter, FixtureProgressReader, WireSession},
    acp_transport::ProtocolGeneration,
    preview_wire_peer::{PreviewPromptLimit, open_preview_peer},
};

use super::super::{
    effect::EffectStatus,
    ids::{CommandId, EventId, IdAllocator, ProviderTurnId, ThreadId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_running_provider_turn,
    },
    outbox::Outbox,
    provider::{AdapterEvent, EnsureThreadInput, OpenSessionInput, ProviderSession},
    provider_turn_sqlite::persist_claimed_running_provider_turn,
    run_start::{ResolvedRootStart, RootStartScope},
    run_start_sqlite::{RunStartTarget, prepare_and_persist_claimed_ordinary_root_start},
    start_ack_sqlite::acknowledge_claimed_start,
    start_claim_delivery_sqlite::StartDeliveryClaim,
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
};
use super::{
    GENERATED_TURN_TIMEOUT, PREVIEW_MODEL, PreviewError, PreviewSend, PreviewStore, model, now,
    seed,
};

const WORKER: &str = "generated-project-wire-start";

pub(super) struct WireActive {
    pub(super) owner: Uuid,
    pub(super) thread: ThreadId,
    pub(super) command: CommandId,
    pub(super) adapter: AcpProviderAdapter,
    pub(super) session: Arc<WireSession>,
    pub(super) frames: broadcast::Receiver<AdapterEvent>,
    pub(super) provider_turn: ProviderTurnId,
    pub(super) native_session: String,
    pub(super) started_at: Timestamp,
    progress: Option<FixtureProgressReader>,
    pub(super) progress_ordinal: usize,
}

impl WireActive {
    /// Queue one exact close outside the actor's response deadline. Hold the
    /// session alive until the worker observes either acknowledgement or failure.
    /// Durable settlement never depends on this disposable transport cleanup.
    pub(super) fn retire_settled(self) {
        if let Ok(closed) = self.session.queue_fixture_close(&self.native_session) {
            let session = self.session;
            tokio::spawn(async move {
                let _ = closed.await;
                drop(session);
            });
        }
    }

    pub(super) fn provisional_text(&self) -> Option<String> {
        if !matches!(self.progress_ordinal, 1 | 2) {
            return None;
        }
        self.progress.as_ref()?.snapshot(
            &self.provider_turn,
            self.progress_ordinal as i64,
            crate::preview_wire_peer::staged_reply_id(self.progress_ordinal),
        )
    }

    pub(super) fn provisional_plan(&self) -> Option<Value> {
        if !matches!(self.progress_ordinal, 1 | 2) {
            return None;
        }
        self.progress
            .as_ref()?
            .plan(&self.provider_turn, self.progress_ordinal as i64)
    }

    /// The staged peer acknowledged this exact turn. This bit is in-memory
    /// only and is not evidence of a completed prompt or resumable session.
    pub(super) fn prompt_acknowledged(&self) -> bool {
        matches!(self.progress_ordinal, 1 | 2)
            && self.progress.as_ref().is_some_and(|reader| {
                reader.acknowledged(&self.provider_turn, self.progress_ordinal as i64)
            })
    }
}

/// The actor owns exact retries and at most one admitted turn per thread.
/// A published Running frame is accepted only after exact claimed startup.
pub(super) async fn start(
    store: &PreviewStore,
    send: &PreviewSend,
) -> Result<WireActive, PreviewError> {
    start_with_limit(store, send, PreviewPromptLimit::One).await
}

pub(super) async fn start_with_limit(
    store: &PreviewStore,
    send: &PreviewSend,
    limit: PreviewPromptLimit,
) -> Result<WireActive, PreviewError> {
    if !send.wire() {
        return Err(PreviewError::Invalid);
    }
    let native_session = send.wire_native_session_id();
    let adapter = match limit {
        PreviewPromptLimit::One => open_preview_peer(
            send.target().instance.clone(),
            PREVIEW_MODEL,
            ProtocolGeneration::V2,
            &native_session,
        ),
        PreviewPromptLimit::Two => crate::preview_wire_peer::open_preview_peer_with_limit(
            send.target().instance.clone(),
            PREVIEW_MODEL,
            ProtocolGeneration::V2,
            &native_session,
            limit,
        ),
    }
    .map_err(|_| PreviewError::State)?;
    timeout(
        GENERATED_TURN_TIMEOUT,
        start_inner(store, send, adapter, None),
    )
    .await
    .map_err(|_| PreviewError::State)?
}

pub(super) async fn start_stream(
    store: &PreviewStore,
    send: &PreviewSend,
) -> Result<WireActive, PreviewError> {
    if !send.wire() {
        return Err(PreviewError::Invalid);
    }
    let adapter = crate::preview_wire_peer::open_preview_peer_with_staged_limit(
        send.target().instance.clone(),
        PREVIEW_MODEL,
        ProtocolGeneration::V2,
        &send.wire_native_session_id(),
        PreviewPromptLimit::Two,
    )
    .map_err(|_| PreviewError::State)?;
    let (adapter, progress) = adapter.with_fixture_progress();
    timeout(
        GENERATED_TURN_TIMEOUT,
        start_inner(store, send, adapter, Some(progress)),
    )
    .await
    .map_err(|_| PreviewError::State)?
}

/// The explicitly enabled plan preview uses the same precise durable startup
/// as staged text, with a private volatile plan reader on the retained handle.
pub(super) async fn start_plan(
    store: &PreviewStore,
    send: &PreviewSend,
) -> Result<WireActive, PreviewError> {
    if !send.wire() {
        return Err(PreviewError::Invalid);
    }
    let adapter = crate::preview_wire_peer::open_preview_peer_with_plan_limit(
        send.target().instance.clone(),
        PREVIEW_MODEL,
        ProtocolGeneration::V2,
        &send.wire_native_session_id(),
        PreviewPromptLimit::Two,
    )
    .map_err(|_| PreviewError::State)?;
    let (adapter, progress) = adapter.with_fixture_plan();
    timeout(
        GENERATED_TURN_TIMEOUT,
        start_inner(store, send, adapter, Some(progress)),
    )
    .await
    .map_err(|_| PreviewError::State)?
}

/// Inject an already prepared, process-free held fixture in unit tests.
/// Handshake and durable identity checks are identical to the stock path.
#[cfg(test)]
pub(super) async fn start_with_adapter(
    store: &PreviewStore,
    send: &PreviewSend,
    adapter: AcpProviderAdapter,
) -> Result<WireActive, PreviewError> {
    if !send.wire() || adapter.instance_id() != send.target().instance || adapter.driver() != "acp"
    {
        return Err(PreviewError::Invalid);
    }
    timeout(
        GENERATED_TURN_TIMEOUT,
        start_inner(store, send, adapter, None),
    )
    .await
    .map_err(|_| PreviewError::State)?
}

async fn start_inner(
    store: &PreviewStore,
    send: &PreviewSend,
    adapter: AcpProviderAdapter,
    progress: Option<FixtureProgressReader>,
) -> Result<WireActive, PreviewError> {
    let target = send.target();
    let identity = RunStartTarget {
        thread: send.thread_id(),
        run: target.run,
        attempt: target.attempt,
        root_node: target.root,
        provider_thread: target.provider_thread,
        provider_session: &send.provider_session,
        instance: target.instance,
        driver: "acp",
    };
    let native_session = send.wire_native_session_id();
    let model = model();
    let session = adapter
        .open_fixture_session(OpenSessionInput {
            thread_id: identity.thread.clone(),
            provider_session_id: identity.provider_session.clone(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .map_err(|_| PreviewError::State)?;
    let idle = session
        .ensure_thread(EnsureThreadInput {
            thread_id: identity.thread.clone(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .map_err(|_| PreviewError::State)?;
    let ready = session.provider_session();
    if idle["nativeThreadRef"]
        != json!({"driver":"acp","nativeId":native_session,"strength":"strong"})
        || idle["id"] != identity.provider_thread.as_str()
    {
        return Err(PreviewError::State);
    }
    let seed_at =
        canonical_at_or_after(ready["updatedAt"].as_str().ok_or(PreviewError::State)?).await?;
    seed::seed_wire(&store.db, send, &seed_at, ready)?;
    seed::require_registered(&store.db, send)?;
    if !store.admit(send)? {
        return Err(PreviewError::Conflict);
    }
    let lease = store
        .claim_start(send, WORKER)
        .await?
        .ok_or(PreviewError::State)?;
    if lease.id != send.effect_id()
        || &lease.command_id != send.command_id()
        || &lease.thread_id != send.thread_id()
        || lease.status != EffectStatus::Running
        || lease.lease_owner.as_deref() != Some(WORKER)
        || lease.attempt_count != 1
        || lease.request.to_wire() != json!({"type":"provider-turn.start","runId":target.run})
    {
        return Err(PreviewError::State);
    }
    let claim = StartDeliveryClaim {
        effect: &lease.id,
        worker_id: WORKER,
        claim_attempt_count: lease.attempt_count,
    };
    let startup_at = now();
    let startup = prepare_and_persist_claimed_ordinary_root_start(
        &store.db,
        &claim,
        RootStartScope {
            thread: identity.thread,
            run: identity.run,
            attempt: identity.attempt,
            root_node: identity.root_node,
            provider_thread: identity.provider_thread,
            provider_session: identity.provider_session,
            checkpoint_scope: target.checkpoint_scope,
            instance: identity.instance,
            driver: identity.driver,
            native_thread_id: &native_session,
        },
        ResolvedRootStart {
            provider_session: ready,
            loaded_provider_thread: &idle,
        },
        &startup_at,
        &mut IdAllocator::random(),
    )
    .map_err(|_| PreviewError::State)?;
    let snapshot = super::start::check_delivery(store, send, &claim, &identity, &lease)?;
    if ready["capabilities"].as_object() != Some(&snapshot.capabilities)
        || snapshot.started_at != startup_at
        || startup.get(1).map(|row| &row.event.payload) != Some(&snapshot.active_provider)
    {
        return Err(PreviewError::State);
    }
    let mut bound_idle = idle;
    bound_idle["createdAt"] = snapshot.active_provider["createdAt"].clone();
    bound_idle["updatedAt"] = snapshot.active_provider["updatedAt"].clone();
    let turn = prepare_bound_text_turn(
        BoundTextTurn {
            thread: identity.thread,
            session_id: identity.provider_session,
            provider_thread: identity.provider_thread,
            instance: identity.instance,
            driver: identity.driver,
        },
        &adapter,
        session.as_ref(),
        TextTurnRequest {
            run: identity.run,
            attempt: identity.attempt,
            root_node: identity.root_node,
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            app_thread: &snapshot.app,
            provider_thread: &bound_idle,
            message: &snapshot.message,
            model_selection: &model,
        },
    )
    .map_err(|_| PreviewError::State)?;
    if turn.provider_thread != snapshot.active_provider {
        return Err(PreviewError::State);
    }
    // No SQLite transaction lives across a provider call.
    let mut frames = session.subscribe();
    session
        .start_turn(turn)
        .await
        .map_err(|_| PreviewError::State)?;
    let running = frames.recv().await.map_err(|_| PreviewError::State)?;
    let provider_turn = ProviderTurnId::new(format!("acp-text-turn:{}:1", target.attempt));
    let observed_turn = running.field("providerTurn").ok_or(PreviewError::State)?;
    let started_at = observed_turn["startedAt"]
        .as_str()
        .ok_or(PreviewError::State)?;
    if observed_turn.get("nativeTurnRef") != Some(&Value::Null) {
        return Err(PreviewError::State);
    }
    let started_at = Timestamp::new(started_at);
    let fact = normalize_running_provider_turn(
        TextBinding {
            thread: identity.thread,
            run: identity.run,
            node: identity.root_node,
            driver: identity.driver,
            instance: identity.instance,
            provider_thread: Some(identity.provider_thread),
            provider_turn: Some(&provider_turn),
        },
        identity.instance,
        &running,
        ProviderTurnUpdateScope {
            attempt: identity.attempt,
            ordinal: 1,
            native_turn_id: None,
            native_thread_id: Some(&native_session),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: EventId::new(format!("{provider_turn}:started")),
            raw_event_id: None,
            occurred_at: started_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    persist_claimed_running_provider_turn(
        &store.db,
        &claim,
        &identity,
        &provider_turn,
        &native_session,
        &fact,
    )
    .map_err(|_| PreviewError::State)?;
    acknowledge_claimed_start(&store.db, &identity, &lease, &provider_turn, &now())
        .map_err(|_| PreviewError::State)?;
    store.outbox.clear_cancellation(&lease.id).await;
    store.outbox.notify_committed();
    Ok(WireActive {
        owner: store.owner,
        thread: send.thread_id().clone(),
        command: send.command_id().clone(),
        adapter,
        session,
        frames,
        provider_turn,
        native_session,
        started_at,
        progress,
        progress_ordinal: 1,
    })
}

/// SQLite writes use canonical milliseconds; preserve the nanosecond
/// wire observation and choose a causal millisecond instant after it.
pub(super) async fn canonical_at_or_after(handshake: &str) -> Result<Timestamp, PreviewError> {
    let handshake = handshake
        .parse::<jiff::Timestamp>()
        .map_err(|_| PreviewError::State)?;
    loop {
        let candidate = now();
        if candidate
            .as_str()
            .parse::<jiff::Timestamp>()
            .map_err(|_| PreviewError::State)?
            >= handshake
        {
            return Ok(candidate);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}
