//! What a decider returns: the events to append and the effects to enqueue.
//!
//! `dispatchOnce`'s return type (`orchestration-v2/Orchestrator.ts` line
//! 17331). Nothing in a plan has reached disk, so a decider that builds one and
//! then refuses has changed nothing.

use super::effect::{CancelUnsettled, PendingEffect};
use super::errors::Rejection;
use super::event::DomainEvent;
use super::ids::RunId;

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Plan {
    pub events: Vec<DomainEvent>,
    pub effects: Vec<PendingEffect>,
    pub cancel_unsettled: Option<CancelUnsettled>,
    /// `updateDelegatedCompletionOnlyRunId`: the one run whose delegated
    /// completion this commit may touch, so a concurrent write to another run
    /// is left alone.
    pub update_delegated_completion_only_run_id: Option<RunId>,
}

impl Plan {
    /// A command the original accepts without writing anything. The commit
    /// path still records a receipt for it, so a replay of the same command id
    /// does not settle work that appeared since.
    pub fn accepted() -> Self {
        Self::default()
    }

    pub fn with_event(mut self, event: DomainEvent) -> Self {
        self.events.push(event);
        self
    }

    pub fn with_effect(mut self, effect: PendingEffect) -> Self {
        self.effects.push(effect);
        self
    }

    /// Whether the commit writes nothing but a receipt (`Orchestrator.ts`
    /// line 17537).
    pub fn is_receipt_only(&self) -> bool {
        self.events.is_empty() && self.effects.is_empty()
    }
}

/// A decider's answer. `Err` means nothing was committed.
pub type Decided = Result<Plan, Rejection>;
