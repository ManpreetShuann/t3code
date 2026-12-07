//! Read one exact second generated Send without changing durable state.
//! This is not a history scan, transport authorization, or proof that an
//! adapter is currently running.

use serde_json::Value;

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    command::ServerCommand,
    continuation_proof_sqlite::require_generated_scope,
    continuation_sqlite::{ContinuationRequest, checked_replay},
    first_send_sqlite::{FirstSendOutcome, project_bound_send_outcome},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    project_preview::PREVIEW_MODEL,
};

/// Read a second generated Send by its fully bound command and identities.
/// The receipt and outcome are checked in one snapshot. In particular, a
/// newer run's reply or partial output cannot stand in for this Send.
pub fn read_second_send_outcome(
    store: &Store,
    command: &ServerCommand,
    request: &ContinuationRequest<'_>,
) -> Stored<Option<FirstSendOutcome>> {
    require_generated_scope(
        request.project.as_str(),
        request.thread,
        request.target.instance,
        request.target.provider_thread,
    )?;
    if request.prior_ordinal != 1
        || request.model.get("model").and_then(Value::as_str) != Some(PREVIEW_MODEL)
    {
        return Err(refused());
    }
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| refused())?;
    let tx = if store.connection().is_autocommit() {
        Some(
            store
                .connection()
                .unchecked_transaction()
                .map_err(|_| refused())?,
        )
    } else {
        None
    };
    let outcome = if checked_replay(store, command, &dispatch, request)?.is_some() {
        Some(project_bound_send_outcome(
            store,
            &dispatch,
            &request.target,
            request.model,
            2,
        )?)
    } else {
        None
    };
    if let Some(tx) = tx {
        tx.commit().map_err(|_| refused())?;
    }
    Ok(outcome)
}

fn refused() -> StoreError {
    StoreError("ordinary second send outcome is outside the generated scope".into())
}
