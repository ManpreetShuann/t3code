//! Nonblocking event pump for one owned first ACP turn. Preparation and
//! control delivery are separate; never hold a database transaction across
//! a provider poll and never infer Stop from a bare terminal frame.

use tokio::sync::broadcast::error::TryRecvError;

use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    bound_acp_dispatch::BoundAcpRunning,
    bound_acp_progress_view::{BoundAcpProgressScope, BoundAcpProgressView},
    bound_acp_run_outcome::{BoundAcpCompletionFrames, settle_bound_acp_completion},
    bound_acp_stop_begin::ConfirmedBoundAcpStop,
    bound_acp_stop_outcome::{BoundAcpStopFrames, settle_bound_acp_interruption},
    event::StoredEvent,
    ids::{IdAllocator, ProviderTurnId, Timestamp},
    provider::{AdapterEvent, AdapterEventKind},
};

const MAX_FRAMES_PER_POLL: usize = 5;

#[must_use]
pub enum BoundAcpFinalizePoll {
    Pending,
    Completed(Vec<StoredEvent>),
    Interrupted(Vec<StoredEvent>),
}

/// Own the original route and subscription; a second subscriber cannot
/// recover a lost/lagged turn. The caller supplies scheduling/deadlines and
/// serializes authorized Stop and access to this pump.
pub struct BoundAcpFinalizer<'a> {
    running: BoundAcpRunning<'a>,
    turn: ProviderTurnId,
    phase: Phase,
    progress: BoundAcpProgressView,
    progress_seen: bool,
    frames: Vec<AdapterEvent>,
    proof: Option<(ConfirmedBoundAcpStop<'a>, Timestamp)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Stopping,
    Finished,
    Uncertain,
}

impl<'a> BoundAcpFinalizer<'a> {
    pub fn new(running: BoundAcpRunning<'a>) -> Stored<Self> {
        let turn = running.scope().provider_turn.clone();
        let progress = BoundAcpProgressView::new(BoundAcpProgressScope {
            provider_turn: &turn,
            ordinal: 1,
        })
        .ok_or_else(conflict)?;
        Ok(Self {
            running,
            turn,
            phase: Phase::Running,
            progress,
            progress_seen: false,
            frames: Vec::with_capacity(3),
            proof: None,
        })
    }

    pub fn running(&self) -> &BoundAcpRunning<'a> {
        &self.running
    }

    /// Check for a buffered natural outcome with poll *before* opening
    /// Stop intent. Once intent starts, a competing success is ambiguous and
    /// cannot be committed by this narrow owner.
    pub fn mark_stopping(&mut self) -> Stored<()> {
        if self.phase != Phase::Running || !self.frames.is_empty() {
            return Err(conflict());
        }
        self.progress.retire();
        self.phase = Phase::Stopping;
        Ok(())
    }

    pub fn confirm_stop(
        &mut self,
        confirmed: ConfirmedBoundAcpStop<'a>,
        acknowledged_at: Timestamp,
    ) -> Stored<()> {
        let expected = self.running.stop_route();
        let actual = confirmed.route();
        if self.phase != Phase::Stopping
            || self.proof.is_some()
            || !std::ptr::eq(self.running.live(), confirmed.live())
            || confirmed.project() != self.running.binding().project()
            || actual.thread != expected.thread
            || actual.run != expected.run
            || actual.attempt != expected.attempt
            || actual.root != expected.root
            || actual.instance != expected.instance
            || actual.session != expected.session
            || actual.provider_thread != expected.provider_thread
            || actual.provider_turn != expected.provider_turn
            || actual.native_session != expected.native_session
        {
            return Err(conflict());
        }
        self.proof = Some((confirmed, acknowledged_at));
        Ok(())
    }

    /// Display only. No durable message is produced from this prefix.
    pub fn preview_prefix(&mut self) -> Option<&str> {
        let scope = (self.phase == Phase::Running && self.frames.is_empty()).then_some(
            BoundAcpProgressScope {
                provider_turn: &self.turn,
                ordinal: 1,
            },
        );
        self.progress.visible(scope)
    }

    /// Call on deadline, lost ownership or failed/uncertain control delivery.
    /// Does not acknowledge, restart or replay any work.
    pub fn abandon(&mut self) {
        self.phase = Phase::Uncertain;
        self.progress.retire();
        self.frames.clear();
        self.proof = None;
    }

    /// Drain at most one prefix, one exact terminal suffix and the final
    /// emptiness check. Incomplete suffixes stay in memory only. A confirmed
    /// Stop can arrive before or after that suffix, through the separate
    /// confirm_stop method. This does not wait for frames or a Stop proof.
    pub fn poll(&mut self, store: &Store, ids: &mut IdAllocator) -> Stored<BoundAcpFinalizePoll> {
        let result = self.poll_inner(store, ids);
        if result.is_err() && self.phase != Phase::Finished {
            self.abandon();
        }
        result
    }

    fn poll_inner(&mut self, store: &Store, ids: &mut IdAllocator) -> Stored<BoundAcpFinalizePoll> {
        if !matches!(self.phase, Phase::Running | Phase::Stopping) {
            return Err(conflict());
        }
        for _ in 0..MAX_FRAMES_PER_POLL {
            match self.running.receiver().try_recv() {
                Ok(frame) => self.accept(frame)?,
                Err(TryRecvError::Empty) => return self.finish_if_ready(store, ids),
                Err(TryRecvError::Closed | TryRecvError::Lagged(_)) => return Err(conflict()),
            }
        }
        Err(conflict())
    }

    fn accept(&mut self, frame: AdapterEvent) -> Stored<()> {
        if frame.kind == AdapterEventKind::BOUND_ACP_PREVIEW_PREFIX {
            if self.progress_seen || !self.frames.is_empty() {
                return Err(conflict());
            }
            let scope = BoundAcpProgressScope {
                provider_turn: &self.turn,
                ordinal: 1,
            };
            let valid = if self.phase == Phase::Running {
                self.progress.observe(Some(scope), &frame)
            } else {
                // An already queued hint may be drained as Stop begins. It
                // must still belong to this route and is never displayed.
                BoundAcpProgressView::new(scope)
                    .is_some_and(|mut view| view.observe(Some(scope), &frame))
            };
            if !valid {
                return Err(conflict());
            }
            self.progress_seen = true;
            return Ok(());
        }
        self.progress.retire();
        let status = if self.phase == Phase::Stopping {
            "interrupted"
        } else {
            "completed"
        };
        let expected = match (self.phase, self.frames.len()) {
            (Phase::Running, 0) => "message.updated",
            (Phase::Running, 1) | (Phase::Stopping, 0) => "provider_turn.updated",
            (Phase::Running, 2) | (Phase::Stopping, 1) => "turn.terminal",
            _ => return Err(conflict()),
        };
        let scope = self.running.scope();
        if frame.kind.as_str() != expected {
            return Err(conflict());
        }
        // Reject unlikely/cross-owner input before buffering it. The
        // transaction seams independently validate every full record.
        let valid = match expected {
            "message.updated" => frame.field("message").is_some_and(|message| {
                message.as_object().is_some_and(|fields| fields.len() == 10)
                    && message["id"] == format!("acp-text-reply:{}", self.turn)
                    && message["threadId"].as_str() == Some(scope.thread.as_str())
                    && message["runId"].as_str() == Some(scope.run.as_str())
                    && message["nodeId"].as_str() == Some(scope.root_node.as_str())
                    && message["streaming"] == false
                    && message["text"]
                        .as_str()
                        .is_some_and(|text| text.len() <= 64 * 1024)
            }),
            "provider_turn.updated" => {
                frame.str_field("threadId") == Some(scope.thread.as_str())
                    && frame.field("providerTurn").is_some_and(|turn| {
                        turn["id"].as_str() == Some(self.turn.as_str())
                            && turn["nodeId"].as_str() == Some(scope.root_node.as_str())
                            && turn["runAttemptId"].as_str() == Some(scope.attempt.as_str())
                            && turn["nativeThreadRef"]["nativeId"].as_str()
                                == Some(self.running.binding().native_session())
                            && turn.get("nativeTurnRef") == Some(&serde_json::Value::Null)
                            && turn["status"] == status
                            && turn["ordinal"] == 1
                    })
            }
            "turn.terminal" => {
                frame.str_field("providerThreadId") == Some(scope.provider_thread.as_str())
                    && frame.str_field("providerTurnId") == Some(self.turn.as_str())
                    && frame.field("runOrdinal").and_then(|value| value.as_u64()) == Some(1)
                    && frame.str_field("status") == Some(status)
                    && frame.str_field("threadDisposition") == Some("reusable")
            }
            _ => false,
        };
        if !valid || frame.str_field("driver") != Some("acp") {
            return Err(conflict());
        }
        self.frames.push(frame);
        Ok(())
    }

    fn finish_if_ready(
        &mut self,
        store: &Store,
        ids: &mut IdAllocator,
    ) -> Stored<BoundAcpFinalizePoll> {
        let scope = self.running.scope();
        let result = match (self.phase, self.frames.as_slice()) {
            (Phase::Running, [reply, provider, terminal]) => {
                BoundAcpFinalizePoll::Completed(settle_bound_acp_completion(
                    store,
                    self.running.binding(),
                    self.running.live(),
                    &scope,
                    BoundAcpCompletionFrames {
                        running: self.running.running(),
                        reply,
                        provider,
                        terminal,
                    },
                    ids,
                )?)
            }
            (Phase::Stopping, [provider, terminal]) => {
                let Some((proof, acknowledged_at)) = self.proof.take() else {
                    return Ok(BoundAcpFinalizePoll::Pending);
                };
                BoundAcpFinalizePoll::Interrupted(settle_bound_acp_interruption(
                    store,
                    self.running.binding(),
                    &scope,
                    proof,
                    BoundAcpStopFrames {
                        running: self.running.running(),
                        provider,
                        terminal,
                    },
                    &acknowledged_at,
                    ids,
                )?)
            }
            _ => return Ok(BoundAcpFinalizePoll::Pending),
        };
        self.phase = Phase::Finished;
        self.frames.clear();
        Ok(result)
    }
}

fn conflict() -> StoreError {
    StoreError("bound ACP finalizer lost the exact terminal sequence".into())
}
