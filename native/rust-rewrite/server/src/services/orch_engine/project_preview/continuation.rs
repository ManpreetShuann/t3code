//! The private generated backend's second turn. No HTTP handler calls this.
//! Runtime settlement is not enabled here: a Running observation does not
//! manufacture a durable outcome or make the public preview multi-turn.

use serde_json::Map;

use super::super::{
    continuation_outcome_sqlite::read_second_send_outcome,
    continuation_sqlite::{ContinuationRequest, persist_generated_continuation},
    continuation_start_project_sqlite::prepare_and_persist_claimed_continuation_start,
    continuation_start_snapshot_sqlite::{
        ContinuationStartPhase, ContinuationStartScope, ContinuationStartSnapshot,
        load_continuation_start_snapshot,
    },
    fake::FakeAdapter,
    first_send_sqlite::FirstSendOutcome,
    ids::{EventId, IdAllocator, ProjectId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_running_generated_continuation,
    },
    outbox::{ClaimRequest, EffectRow, Outbox},
    provider::OpenSessionInput,
    provider_turn_sqlite::persist_claimed_running_generated_continuation,
    run_start_sqlite::RunStartTarget,
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_generated_continuation_turn},
};
use super::{
    ActivePreviewTurn, GENERATED_TURN_TIMEOUT, PREVIEW_INSTANCE, PreviewError, PreviewFinish,
    PreviewSend, PreviewStore, complete, continuation_stop, frames, model, now, provider_turn_id,
    start::acknowledge_start,
};

const WORKER: &str = "generated-continuation-start";

impl PreviewStore {
    /// Admit the exact second turn on this isolated backend. The immediately
    /// prior fixture checkpoint is cancelled atomically as not executed.
    /// The normal composer does not enable this path yet.
    pub fn admit_generated_continuation(
        &self,
        prior: &PreviewSend,
        next: &PreviewSend,
    ) -> Result<bool, PreviewError> {
        ensure_pair(prior, next)?;
        let at = now();
        let project = ProjectId::new(next.project.to_string());
        let model = model();
        let result = persist_generated_continuation(
            &self.db,
            &next.command,
            request(prior, next, &project, &model, &at),
            &mut IdAllocator::random(),
        )
        .map_err(|_| PreviewError::State)?;
        if result.result.committed {
            self.outbox.notify_committed();
        }
        Ok(result.result.committed)
    }

    /// Read exactly this admitted second turn's durable state, not a live
    /// worker check. Running can still correctly project as Pending here.
    pub fn continuation_outcome(
        &self,
        prior: &PreviewSend,
        next: &PreviewSend,
    ) -> Result<Option<FirstSendOutcome>, PreviewError> {
        ensure_pair(prior, next)?;
        let at = now();
        let project = ProjectId::new(next.project.to_string());
        let model = model();
        read_second_send_outcome(
            &self.db,
            &next.command,
            &request(prior, next, &project, &model, &at),
        )
        .map_err(|_| PreviewError::State)
    }

    pub(super) async fn claim_continuation_start(
        &self,
        prior: &PreviewSend,
        next: &PreviewSend,
    ) -> Result<Option<EffectRow>, PreviewError> {
        if self.continuation_outcome(prior, next)? != Some(FirstSendOutcome::Pending) {
            return Ok(None);
        }
        self.outbox
            .claim_fresh_scoped_start(
                &ClaimRequest {
                    worker_id: WORKER.to_owned(),
                    exclude_restart_continuations: true,
                    ..Default::default()
                },
                &next.effect_id(),
                next.command_id(),
                next.thread_id(),
                next.target().run,
            )
            .await
            .map_err(|_| PreviewError::State)
    }

    pub(super) fn prepare_continuation_start(
        &self,
        prior: &PreviewSend,
        next: &PreviewSend,
        lease: &EffectRow,
    ) -> Result<(), PreviewError> {
        ensure_pair(prior, next)?;
        let project = ProjectId::new(next.project.to_string());
        prepare_and_persist_claimed_continuation_start(
            &self.db,
            &scope(prior, next, &project),
            lease,
            &now(),
            &mut IdAllocator::random(),
        )
        .map_err(|_| PreviewError::State)?;
        Ok(())
    }

    /// Starts only an admitted second turn and records the Running frame
    /// produced by the in-process adapter. No real provider is reachable.
    /// Normal desktop or HTTP routes do not call this fixture.
    pub async fn start_generated_continuation(
        &self,
        prior: &PreviewSend,
        next: &PreviewSend,
    ) -> Result<ActivePreviewTurn, PreviewError> {
        let lease = self
            .claim_continuation_start(prior, next)
            .await?
            .ok_or(PreviewError::State)?;
        self.prepare_continuation_start(prior, next, &lease)?;
        tokio::time::timeout(GENERATED_TURN_TIMEOUT, deliver(self, prior, next, &lease))
            .await
            .map_err(|_| PreviewError::State)?
    }

    /// Settle the exact second turn on the adapter handle that started it.
    /// This does not enable multi-turn in the normal composer.
    pub async fn settle_generated_continuation(
        &mut self,
        prior: &PreviewSend,
        next: &PreviewSend,
        mut active: ActivePreviewTurn,
        mode: PreviewFinish,
    ) -> Result<FirstSendOutcome, PreviewError> {
        ensure_pair(prior, next)?;
        if active.ordinal != 2
            || active.owner != self.owner
            || &active.thread != next.thread_id()
            || &active.command != next.command_id()
            || active.default_finish.is_some()
            || self.continuation_outcome(prior, next)? != Some(FirstSendOutcome::Pending)
        {
            return Err(PreviewError::State);
        }
        match mode {
            PreviewFinish::Complete => {
                let project = ProjectId::new(next.project.to_string());
                complete::complete_continuation(
                    self,
                    next,
                    &mut active,
                    &scope(prior, next, &project),
                )?;
            }
            PreviewFinish::Stop => {
                tokio::time::timeout(
                    GENERATED_TURN_TIMEOUT,
                    continuation_stop::stop(self, prior, next, &mut active),
                )
                .await
                .map_err(|_| PreviewError::State)??;
            }
        }
        match (mode, self.continuation_outcome(prior, next)?) {
            (PreviewFinish::Complete, Some(outcome @ FirstSendOutcome::Completed { .. }))
            | (PreviewFinish::Stop, Some(outcome @ FirstSendOutcome::Interrupted)) => Ok(outcome),
            _ => Err(PreviewError::State),
        }
    }
}

fn ensure_pair(prior: &PreviewSend, next: &PreviewSend) -> Result<(), PreviewError> {
    if prior.project != next.project
        || prior.thread_id() != next.thread_id()
        || prior.command_id() == next.command_id()
        || prior.provider_session != next.provider_session
    {
        return Err(PreviewError::Invalid);
    }
    Ok(())
}

fn request<'a>(
    prior: &'a PreviewSend,
    next: &'a PreviewSend,
    project: &'a ProjectId,
    model: &'a Map<String, serde_json::Value>,
    at: &'a Timestamp,
) -> ContinuationRequest<'a> {
    ContinuationRequest {
        project,
        thread: next.thread_id(),
        message: &next.message,
        target: next.target(),
        prior_run: prior.target().run,
        prior_ordinal: 1,
        model,
        accepted_at: at,
    }
}

pub(super) fn scope<'a>(
    prior: &'a PreviewSend,
    next: &'a PreviewSend,
    project: &'a ProjectId,
) -> ContinuationStartScope<'a> {
    let target = next.target();
    ContinuationStartScope {
        project,
        target: RunStartTarget {
            thread: next.thread_id(),
            run: target.run,
            attempt: target.attempt,
            root_node: target.root,
            provider_thread: target.provider_thread,
            provider_session: &next.provider_session,
            instance: target.instance,
            driver: "acp",
        },
        prior_run: prior.target().run,
        checkpoint_scope: target.checkpoint_scope,
        message: &next.message,
        command: &next.command,
    }
}

fn prepared(
    store: &PreviewStore,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
) -> Result<ContinuationStartSnapshot, PreviewError> {
    let tx = store
        .db
        .connection()
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    let result = load_continuation_start_snapshot(
        &store.db,
        &tx,
        scope,
        lease,
        ContinuationStartPhase::Prepared,
    )
    .map_err(|_| PreviewError::State)?;
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(result)
}

async fn deliver(
    store: &PreviewStore,
    prior: &PreviewSend,
    send: &PreviewSend,
    lease: &EffectRow,
) -> Result<ActivePreviewTurn, PreviewError> {
    let project = ProjectId::new(send.project.to_string());
    let scope = scope(prior, send, &project);
    let target = &scope.target;
    let snapshot = prepared(store, &scope, lease)?;
    let started_at = snapshot.started_at.as_ref().ok_or(PreviewError::State)?;
    let adapter = FakeAdapter::new(PREVIEW_INSTANCE, target.driver)
        .with_capabilities(snapshot.capabilities.clone())
        .with_script(vec![frames::continuation_running(send, started_at)?]);
    let model = model();
    let (session, feed) = adapter
        .open_with_feed(OpenSessionInput {
            thread_id: target.thread.clone(),
            provider_session_id: target.provider_session.clone(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .map_err(|_| PreviewError::State)?;
    if prepared(store, &scope, lease)? != snapshot {
        return Err(PreviewError::State);
    }
    let input = prepare_bound_generated_continuation_turn(
        BoundTextTurn {
            thread: target.thread,
            session_id: target.provider_session,
            provider_thread: target.provider_thread,
            instance: target.instance,
            driver: target.driver,
        },
        &adapter,
        session.as_ref(),
        TextTurnRequest {
            run: target.run,
            attempt: target.attempt,
            root_node: target.root_node,
            run_ordinal: 2,
            provider_turn_ordinal: 2,
            app_thread: &snapshot.app,
            provider_thread: &snapshot.provider,
            message: &snapshot.message,
            model_selection: &model,
        },
    )
    .map_err(|_| PreviewError::State)?;
    if input.provider_thread != snapshot.provider {
        return Err(PreviewError::State);
    }
    let mut received = session.subscribe();
    session
        .start_turn(input)
        .await
        .map_err(|_| PreviewError::State)?;
    let running = received.try_recv().map_err(|_| PreviewError::State)?;
    let turn = provider_turn_id(send);
    let fact = normalize_running_generated_continuation(
        TextBinding {
            thread: target.thread,
            run: target.run,
            node: target.root_node,
            driver: target.driver,
            instance: target.instance,
            provider_thread: Some(target.provider_thread),
            provider_turn: Some(&turn),
        },
        target.instance,
        &running,
        ProviderTurnUpdateScope {
            attempt: target.attempt,
            ordinal: 2,
            native_turn_id: Some(turn.as_str()),
            native_thread_id: Some(target.thread.as_str()),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: EventId::new(format!("{}:started", turn.as_str())),
            raw_event_id: None,
            occurred_at: started_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    persist_claimed_running_generated_continuation(&store.db, &scope, lease, &turn, &fact)
        .map_err(|_| PreviewError::State)?;
    acknowledge_start(
        store,
        target,
        lease,
        lease.lease_owner.as_deref().ok_or(PreviewError::State)?,
        turn.as_str(),
    )?;
    store.outbox.clear_cancellation(&lease.id).await;
    store.outbox.notify_committed();
    Ok(ActivePreviewTurn {
        owner: store.owner,
        thread: scope.target.thread.clone(),
        command: send.command_id().clone(),
        started_at: started_at.clone(),
        ordinal: 2,
        adapter,
        session,
        frames: received,
        feed,
        default_finish: None,
    })
}
