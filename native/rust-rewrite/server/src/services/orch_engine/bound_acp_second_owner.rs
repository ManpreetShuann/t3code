//! Sequential, natural-only second Send for a trusted owner holding the
//! exact first in-memory ACP peer. No discovery, route, restart, Stop, or
//! general dispatch. Once admission is attempted, never retry this turn.

use std::time::Duration;

use tokio::{
    sync::broadcast::{Receiver, error::TryRecvError},
    time::{Instant, timeout_at},
};

use super::{
    bound_acp_continuation_intake::{BoundAcpContinuationInput, admit_bound_acp_second_send},
    bound_acp_continuation_outcome::settle_bound_acp_continuation_completion,
    bound_acp_continuation_prepare::{
        BoundAcpContinuationPreparation, prepare_bound_acp_continuation,
    },
    bound_acp_continuation_running::persist_bound_acp_continuation_running,
    bound_acp_continuation_start::prepare_bound_acp_continuation_start,
    bound_acp_dispatch::BoundAcpRunning,
    bound_acp_progress_view::{BoundAcpProgressScope, BoundAcpProgressView},
    bound_acp_run_outcome::BoundAcpCompletionFrames,
    bound_acp_start::BoundAcpStart,
    first_send_sqlite::FirstSendRequest,
    ids::{EffectId, IdAllocator, ProviderTurnId, Timestamp},
    ingest::ProviderTurnEventStamp,
    outbox::{ClaimRequest, EffectRow},
    outbox_sqlite::SqliteOutbox,
    provider::{AdapterEvent, AdapterEventKind},
    run_start_sqlite::RunStartTarget,
    start_ack_sqlite::acknowledge_claimed_start,
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};

// The bound peer's own prompt limit is 60 seconds. One absolute owner
// deadline includes admission, local start, observation, and settlement.
const SECOND_LIMIT: Duration = Duration::from_secs(70);
const SECOND_WORKER: &str = "bound-local-second-start";

/// The caller exclusively owns this slot, Store/outbox pair and retained
/// transport. An error after durable intake is unresolved, not permission
/// to retry, alter the lease, cancel the peer, or reassign the second slot.
pub(super) async fn start_bound_acp_second_send<'a>(
    store: &Store,
    outbox: &SqliteOutbox,
    adapter: &AcpProviderAdapter,
    predecessor: &'a BoundAcpRunning<'a>,
    input: &'a BoundAcpContinuationInput<'a>,
    ids: &mut IdAllocator,
    admitted: impl FnOnce(),
) -> Stored<BoundAcpSecondRunning<'a>> {
    let deadline = Instant::now() + SECOND_LIMIT;
    let old = predecessor.scope();
    let bound = predecessor.binding();
    let first = &input.first;
    let next = &input.second;
    let command = input.second_command;
    let live = predecessor.live();
    if !std::ptr::eq(live, input.live)
        || !same_binding(bound, input.binding)
        || input.first_command.command_id() != predecessor.command_id()
        || first.thread != old.thread
        || first.target.run != old.run
        || first.target.attempt != old.attempt
        || first.target.root != old.root_node
        || first.target.checkpoint_scope != old.checkpoint_scope
        || next.prior_run != old.run
        || next.prior_ordinal != 1
    {
        return Err(unresolved());
    }

    timeout_at(deadline, async {
        // Start uses a new ordinal-two subscription to this same held peer,
        // installed before any new claim or peer call. Do not scan for a
        // second Running when the first received frame is not the expected one.
        let mut frames = live.subscribe();
        admit_bound_acp_second_send(store, input, ids).map_err(|_| unresolved())?;
        // An admission observer can acknowledge durable intake immediately;
        // it must not treat this as delivery or block the owner.
        admitted();
        let target_ids = next.target;
        let effect = EffectId::new(format!(
            "effect:{}:provider-turn.start:{}",
            command.command_id(),
            target_ids.run
        ));
        let lease = outbox
            .claim_fresh_scoped_start(
                &ClaimRequest {
                    worker_id: SECOND_WORKER.into(),
                    exclude_restart_continuations: true,
                    ..ClaimRequest::default()
                },
                &effect,
                command.command_id(),
                bound.thread(),
                target_ids.run,
            )
            .await
            .map_err(|_| unresolved())?
            .ok_or_else(unresolved)?;
        prepare_bound_acp_continuation_start(store, input, &lease, &Timestamp::now(), ids)
            .map_err(|_| unresolved())?;
        let (peer, turn, provider_turn) =
            prepare_bound_acp_continuation(store, adapter, prepare(predecessor, input, &lease))
                .map_err(|_| unresolved())?
                .into_parts();
        if !std::ptr::eq(peer, live) || Instant::now() >= deadline {
            return Err(unresolved());
        }
        peer.start_turn(turn).await.map_err(|_| unresolved())?;
        let running = frames.recv().await.map_err(|_| unresolved())?;
        let now = Timestamp::now();
        let observed = running
            .field("providerTurn")
            .and_then(|turn| turn["startedAt"].as_str())
            .filter(|at| at.len() == 24 && at.ends_with('Z') && *at <= now.as_str())
            .ok_or_else(unresolved)?;
        if Instant::now() >= deadline {
            return Err(unresolved());
        }
        persist_bound_acp_continuation_running(
            store,
            adapter,
            &prepare(predecessor, input, &lease),
            &running,
            ProviderTurnEventStamp {
                event_id: ids.next_event_id(),
                raw_event_id: None,
                occurred_at: Timestamp::new(observed),
            },
        )
        .map_err(|_| unresolved())?;
        acknowledge_claimed_start(
            store,
            &RunStartTarget {
                thread: bound.thread(),
                run: target_ids.run,
                attempt: target_ids.attempt,
                root_node: target_ids.root,
                provider_thread: bound.provider_thread(),
                provider_session: bound.session(),
                instance: bound.instance(),
                driver: "acp",
            },
            &lease,
            &provider_turn,
            &Timestamp::now(),
        )
        .map_err(|_| unresolved())?;

        if Instant::now() >= deadline {
            return Err(unresolved());
        }
        Ok(BoundAcpSecondRunning {
            predecessor,
            input,
            lease,
            provider_turn,
            running,
            frames,
            deadline,
            progress_seen: false,
            suffix: Vec::with_capacity(3),
        })
    })
    .await
    .map_err(|_| unresolved())?
}

/// The serialized owner receives this exact original subscription only
/// after the matching ordinal-two Running frame and start ACK are durable.
/// It is local runtime evidence, not a remote acceptance receipt or a way
/// to reconstruct the turn from a persisted row.
#[must_use]
pub(super) struct BoundAcpSecondRunning<'a> {
    predecessor: &'a BoundAcpRunning<'a>,
    input: &'a BoundAcpContinuationInput<'a>,
    lease: EffectRow,
    provider_turn: ProviderTurnId,
    running: AdapterEvent,
    frames: Receiver<AdapterEvent>,
    deadline: Instant,
    progress_seen: bool,
    suffix: Vec<AdapterEvent>,
}

impl BoundAcpSecondRunning<'_> {
    pub(super) fn is_running(&self) -> bool {
        self.suffix.is_empty() && Instant::now() < self.deadline
    }

    /// Check at most one volatile prefix, the exact three-frame natural
    /// suffix and the final emptiness check. A partial suffix stays private:
    /// it is neither still Running nor an authoritative completed reply.
    pub(super) fn poll(&mut self, store: &Store, ids: &mut IdAllocator) -> Stored<bool> {
        if Instant::now() >= self.deadline {
            return Err(unresolved());
        }
        for _ in 0..5 {
            match self.frames.try_recv() {
                Ok(frame) => self.accept(frame)?,
                Err(TryRecvError::Empty) => return self.finish_if_ready(store, ids),
                Err(TryRecvError::Closed | TryRecvError::Lagged(_)) => return Err(unresolved()),
            }
        }
        Err(unresolved())
    }

    fn accept(&mut self, frame: AdapterEvent) -> Stored<()> {
        if frame.kind == AdapterEventKind::BOUND_ACP_PREVIEW_PREFIX {
            if self.progress_seen || !self.suffix.is_empty() {
                return Err(unresolved());
            }
            let scope = BoundAcpProgressScope {
                provider_turn: &self.provider_turn,
                ordinal: 2,
            };
            let mut view = BoundAcpProgressView::new(scope).ok_or_else(unresolved)?;
            if !view.observe(Some(scope), &frame) {
                return Err(unresolved());
            }
            self.progress_seen = true;
            return Ok(());
        }
        let expected = match self.suffix.len() {
            0 => "message.updated",
            1 => "provider_turn.updated",
            2 => "turn.terminal",
            _ => return Err(unresolved()),
        };
        if frame.kind.as_str() != expected {
            return Err(unresolved());
        }
        self.suffix.push(frame);
        Ok(())
    }

    fn finish_if_ready(&mut self, store: &Store, ids: &mut IdAllocator) -> Stored<bool> {
        let [reply, provider, terminal] = self.suffix.as_slice() else {
            return Ok(false);
        };
        if Instant::now() >= self.deadline {
            return Err(unresolved());
        }
        settle_bound_acp_continuation_completion(
            store,
            &prepare(self.predecessor, self.input, &self.lease),
            BoundAcpCompletionFrames {
                running: &self.running,
                reply,
                provider,
                terminal,
            },
            ids,
        )
        .map_err(|_| unresolved())?;
        Ok(true)
    }
}

fn prepare<'a>(
    predecessor: &'a BoundAcpRunning<'a>,
    input: &'a BoundAcpContinuationInput<'a>,
    lease: &'a EffectRow,
) -> BoundAcpContinuationPreparation<'a> {
    let first = &input.first;
    BoundAcpContinuationPreparation {
        predecessor,
        first_command: input.first_command,
        first: FirstSendRequest {
            thread: first.thread,
            message: first.message,
            target: first.target,
            provider_template: first.provider_template,
            model: first.model,
            accepted_at: first.accepted_at,
        },
        command: input.second_command,
        request: &input.second,
        lease,
    }
}

fn same_binding(left: &BoundAcpStart, right: &BoundAcpStart) -> bool {
    left.project() == right.project()
        && left.thread() == right.thread()
        && left.instance() == right.instance()
        && left.session() == right.session()
        && left.provider_thread() == right.provider_thread()
        && left.cwd() == right.cwd()
        && left.native_session() == right.native_session()
        && left.ready() == right.ready()
        && left.idle() == right.idle()
}

fn unresolved() -> StoreError {
    StoreError("bound ACP second Send outcome is unresolved; do not retry".into())
}
