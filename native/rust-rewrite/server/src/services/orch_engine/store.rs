//! The one seam between the engine and the persisted store.
//!
//! `services/orchestration` owns `statev2.sqlite`: the event log
//! (`orchestration/events.rs`), the command receipts
//! (`orchestration/receipts.rs`) and the projection tables
//! (`orchestration/projection.rs`). The engine does not edit any of it. It
//! declares what it needs here and a bridge satisfies it, which keeps either
//! side free to change its internals and makes a fake store a few lines in a
//! test.
//!
//! `BoxFut` rather than an `async_trait` dependency: `dyn Trait` is not
//! async-fn-compatible on rustc 1.97, and the engine takes no new crate, so
//! nine Stage-B workers cannot collide in `Cargo.toml`.

use std::future::Future;
use std::pin::Pin;

use tokio::sync::broadcast;

use super::command::ServerCommand;
use super::effect::{CancelUnsettled, PendingEffect};
use super::errors::StoreError;
use super::event::{DomainEvent, EventQuery, StoredEvent};
use super::ids::{CommandId, ThreadId, Timestamp};
use super::state::{StateFilter, ThreadState};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type Stored<T> = Result<T, StoreError>;

/// Whether a command was accepted or refused, as the receipt records it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReceiptStatus {
    Accepted,
    Rejected,
}

impl ReceiptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "rejected" => Self::Rejected,
            _ => Self::Accepted,
        }
    }
}

/// `CommandReceiptV2`: one command id's record of what it did.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CommandReceipt {
    pub command_id: CommandId,
    /// The aggregate the receipt was recorded against. A replay for another
    /// thread is `OrchestratorCommandIdConflictError`.
    pub thread_id: ThreadId,
    pub command_type: String,
    pub accepted_at: Timestamp,
    pub result_sequence: u64,
    pub status: ReceiptStatus,
    pub error: Option<String>,
}

/// One transaction's worth of writes.
pub struct CommitInput<'a> {
    pub command: &'a ServerCommand,
    pub accepted_at: Timestamp,
    pub events: &'a [DomainEvent],
    pub effects: &'a [PendingEffect],
    pub cancel_unsettled: Option<&'a CancelUnsettled>,
}

/// What the transaction wrote.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Committed {
    /// False when the receipt was already there, so nothing was appended.
    pub committed: bool,
    pub sequence: u64,
    pub stored_events: Vec<StoredEvent>,
}

/// What the engine needs from the store.
pub trait Store: Send + Sync {
    /// The thread aggregate, narrowed by `filter`.
    fn load_state<'a>(
        &'a self,
        thread: &'a ThreadId,
        filter: &'a StateFilter,
    ) -> BoxFut<'a, Stored<ThreadState>>;

    /// `latestSequence`: the log's high-water mark, for one thread or for the
    /// whole application stream.
    fn latest_sequence<'a>(&'a self, thread: Option<&'a ThreadId>) -> BoxFut<'a, Stored<u64>>;

    fn read_events<'a>(&'a self, query: &'a EventQuery) -> BoxFut<'a, Stored<Vec<StoredEvent>>>;

    fn receipt<'a>(&'a self, id: &'a CommandId) -> BoxFut<'a, Stored<Option<CommandReceipt>>>;

    /// Records a refusal, so a replayed command id is refused the same way
    /// instead of being decided again.
    fn reject<'a>(
        &'a self,
        command: &'a ServerCommand,
        accepted_at: Timestamp,
        detail: &'a str,
    ) -> BoxFut<'a, Stored<()>>;

    /// The one transactional write: the receipt, the events, the projection
    /// rows those events fold to, the effects, the cancellations. Either all
    /// of it lands or none does.
    fn commit<'a>(&'a self, input: CommitInput<'a>) -> BoxFut<'a, Stored<Committed>>;

    /// Every event this process commits, for the subscriptions to fan out.
    fn subscribe_committed(&self) -> broadcast::Receiver<std::sync::Arc<StoredEvent>>;

    /// `EventSink.writeWithEffects`: events no command raised (the queue drain
    /// starting the next run) appended, projected and queued with their effects
    /// in one transaction. A store that takes none refuses.
    fn write_system<'a>(
        &'a self,
        _thread: &'a ThreadId,
        _events: Vec<DomainEvent>,
        _effects: &'a [PendingEffect],
    ) -> BoxFut<'a, Stored<Vec<StoredEvent>>> {
        Box::pin(async { Err(StoreError("this store takes no system writes".into())) })
    }

    /// Whether the outbox holds `effect` pending or running
    /// (`EffectOutbox.get` with a `pending` or `running` status).
    fn effect_unsettled<'a>(&'a self, _effect: &'a str) -> BoxFut<'a, Stored<bool>> {
        Box::pin(async { Ok(false) })
    }
}
