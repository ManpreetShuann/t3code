//! Last read-only fence before an ordinary first-send delivery.
//!
//! The caller supplies independently trusted project and already-owned lease
//! identities. Passing does not claim a lease, invoke a provider or authorize
//! a request; it proves the binding at this snapshot only. Recheck after
//! leaving the snapshot and before delivering the process-bound command.

use rusqlite::{OptionalExtension, Transaction, params};

use super::{
    command::ServerCommand,
    first_send_sqlite::{FirstSendOutcome, FirstSendRequest, read_scoped_first_send_outcome},
    ids::ProjectId,
    run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::{StartDeliveryClaim, require_claimed_ordinary_start_delivery},
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

pub fn require_scoped_first_send_delivery(
    store: &Store,
    project: &ProjectId,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    claim: &StartDeliveryClaim<'_>,
    target: &RunStartTarget<'_>,
) -> Stored<()> {
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    require_scoped_first_send_delivery_in(store, &tx, project, command, request, claim, target)?;
    tx.commit().map_err(|_| conflict())
}

/// Use the same snapshot as the caller's remaining delivery reads.
pub(super) fn require_scoped_first_send_delivery_in(
    store: &Store,
    tx: &Transaction<'_>,
    project: &ProjectId,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    claim: &StartDeliveryClaim<'_>,
    target: &RunStartTarget<'_>,
) -> Stored<()> {
    // The receipt reader reuses the transaction on Store's connection.
    // A caller cannot pair a receipt from one DB with a lease from another.
    if !std::ptr::eq(&**tx, store.connection()) {
        return Err(conflict());
    }

    let effect_run = claim
        .effect
        .as_str()
        .strip_prefix("effect:")
        .and_then(|effect| effect.strip_prefix(command.command_id().as_str()))
        .and_then(|effect| effect.strip_prefix(":provider-turn.start:"));
    if target.thread != request.thread
        || target.thread != command.thread_id()
        || target.run != request.target.run
        || target.attempt != request.target.attempt
        || target.root_node != request.target.root
        || target.provider_thread != request.target.provider_thread
        || target.instance != request.target.instance
        || target.driver != "acp"
        || request.provider_template["driver"] != "acp"
        || request.provider_template["providerSessionId"].as_str()
            != Some(target.provider_session.as_str())
        || effect_run != Some(target.run.as_str())
    {
        return Err(conflict());
    }

    if read_scoped_first_send_outcome(store, project, command, request).map_err(|_| conflict())?
        != Some(FirstSendOutcome::Pending)
    {
        return Err(conflict());
    }
    require_claimed_ordinary_start_delivery(tx, claim, target).map_err(|_| conflict())?;

    // The existing lease fence checks effect/request/run and ownership. Bind
    // the same indexed row to this receipt's command too, not just its run.
    tx.query_row(
        "SELECT 1 FROM orchestration_v2_effect_outbox
         WHERE effect_id=?1 AND command_id=?2",
        params![claim.effect.as_str(), command.command_id().as_str()],
        |_| Ok(()),
    )
    .optional()
    .map_err(|_| conflict())?
    .ok_or_else(conflict)
}

fn conflict() -> StoreError {
    StoreError("scoped first send delivery fence conflict".into())
}
