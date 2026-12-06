//! The write path: receipt, events, effects, in one transaction.
//!
//! Ported from `dispatchCommandWithReceipt` (`orchestration-v2/
//! Orchestrator.ts` line 17393) and `replayCommandReceipt` (line 17342).
//!
//! The whole path is idempotent by construction, and that is the point rather
//! than a nicety: a client retries a dispatch after a dropped socket, and the
//! engine must not start a second turn. The receipt's `command_id` is the
//! idempotency key, inserted in the same transaction as the events, so a
//! second dispatch of one command id finds the receipt and replays it. Effects
//! carry the original's own deterministic id (`PendingEffect::deterministic`),
//! so a replay converges on one outbox row rather than a second one.

use super::command::ServerCommand;
use super::errors::Rejection;
use super::event::{EventQuery, StoredEvent};
use super::ids::Timestamp;
use super::plan::Plan;
use super::store::{CommitInput, ReceiptStatus, Store};

/// `OrchestratorV2DispatchResult`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DispatchResult {
    pub sequence: u64,
    pub stored_events: Vec<StoredEvent>,
    /// True when this command id had already been accepted, so nothing new
    /// was appended. Analytics skip a replay.
    pub replayed: bool,
}

/// Whether this command id has already been handled, and if so what to answer.
///
/// Call this before deciding: a previously rejected command is refused the
/// same way without the decider running again, and a command id reused for
/// another thread is a conflict rather than a replay.
pub async fn replay(
    store: &dyn Store,
    command: &ServerCommand,
) -> Result<Option<DispatchResult>, Rejection> {
    let receipt = store
        .receipt(command.command_id())
        .await
        .map_err(|_| dispatch_failed(command))?;
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if receipt.status == ReceiptStatus::Rejected {
        return Err(Rejection::CommandPreviouslyRejected {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
            detail: receipt
                .error
                .unwrap_or_else(|| "Previously rejected.".to_owned()),
        });
    }
    // A receipt only proves execution for the thread it was recorded against.
    if &receipt.thread_id != command.thread_id() {
        return Err(Rejection::CommandIdConflict {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
            receipt_thread_id: receipt.thread_id,
            command_thread_id: command.thread_id().clone(),
        });
    }
    let stored_events = store
        .read_events(&EventQuery {
            command_id: Some(command.command_id().clone()),
            ..EventQuery::default()
        })
        .await
        .map_err(|_| dispatch_failed(command))?;
    Ok(Some(DispatchResult {
        sequence: receipt.result_sequence,
        stored_events,
        replayed: true,
    }))
}

/// Commits one accepted plan.
///
/// A plan that writes nothing still records a receipt at the log's current
/// sequence (`Orchestrator.ts` line 17537): a settle that ended nothing has to
/// leave a receipt, or a replayed Stop would settle work that appeared since.
/// A receipt that turns out to be there already means another writer won the
/// race, and the answer is that receipt's replay.
pub async fn commit_command(
    store: &dyn Store,
    command: &ServerCommand,
    plan: Plan,
) -> Result<DispatchResult, Rejection> {
    // `acceptedAt` is the last event's own time, so a replay reads the same
    // instant the events carry rather than the moment of the retry.
    let accepted_at = plan
        .events
        .last()
        .map(|event| event.base.occurred_at.clone())
        .unwrap_or_else(Timestamp::now);
    let committed = store
        .commit(CommitInput {
            command,
            accepted_at,
            events: &plan.events,
            effects: &plan.effects,
            cancel_unsettled: plan.cancel_unsettled.as_ref(),
        })
        .await
        .map_err(|_| dispatch_failed(command))?;
    if !committed.committed {
        // Another dispatch of this command id got there first.
        return match replay(store, command).await? {
            Some(result) => Ok(result),
            None => Err(dispatch_failed(command)),
        };
    }
    Ok(DispatchResult {
        sequence: committed.sequence,
        stored_events: committed.stored_events,
        replayed: false,
    })
}

/// Records a refusal, so the same command id is refused the same way next
/// time instead of being decided again.
pub async fn record_rejection(
    store: &dyn Store,
    command: &ServerCommand,
    rejection: &Rejection,
) -> Result<(), Rejection> {
    store
        .reject(command, Timestamp::now(), &rejection.message())
        .await
        .map_err(|_| dispatch_failed(command))
}

fn dispatch_failed(command: &ServerCommand) -> Rejection {
    Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    }
}
