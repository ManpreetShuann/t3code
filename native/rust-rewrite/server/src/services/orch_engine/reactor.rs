//! A reactor turns a committed event into a follow-up command.
//!
//! The original runs these as Effect fibers: `PullRequestSyncReactor.ts`,
//! `PullRequestWatchReactor.ts`, `DelegatedTaskQuestionReactor.ts`,
//! `UsageLimitRecoveryWorker.ts`, `IdleCompaction.ts`,
//! `ProjectionMaintenance.ts`.
//!
//! The trait ships this wave; the six reactors do not. That is a recorded
//! refusal in `tasks/RUST-ORCH-PLAN.md` section 4, repeated in
//! `tasks/RUST-SWARM-ORCH-CORE.md`.
//!
//! A reactor reads the committed event and the aggregate as the fold left it,
//! never the live store, so it cannot race the writer. What it returns goes
//! back through the same decide-and-commit path as a client command, which is
//! what keeps a reaction idempotent: its command id is derived from the event
//! it reacted to, so the same event reacted to twice commits once.

use super::command::ServerCommand;
use super::event::StoredEvent;
use super::state::ThreadState;

pub trait Reactor: Send + Sync {
    fn name(&self) -> &'static str;

    /// The follow-up commands this event calls for. Each is a server-only
    /// command, built through `ServerCommand::decode_internal`, so a mistake
    /// in a reactor fails the same strict field check a client payload gets.
    fn react(&self, stored: &StoredEvent, state: &ThreadState) -> Vec<ServerCommand>;
}

/// Every reactor this build runs. Empty this wave.
pub fn reactors() -> Vec<Box<dyn Reactor>> {
    Vec::new()
}
