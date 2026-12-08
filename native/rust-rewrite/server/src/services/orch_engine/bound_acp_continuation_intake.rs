//! Stage exactly one second Send on an already-owned nonretained ACP peer.
//! This module records authority in the scoped DB; it never sends a frame,
//! resumes a peer, registers any route, or wakes the general outbox.

use rusqlite::{Transaction, TransactionBehavior, params};

use super::{
    bound_acp_continuation_checkpoint::{
        BoundAcpCheckpointPredecessor, cancel_bound_acp_predecessor_checkpoint_in,
    },
    bound_acp_continuation_proof::{BoundAcpContinuationPhase, prove_bound_acp_continuation},
    bound_acp_selected_enrollment::SelectedEnrollmentProof,
    continuation_plan::{ContinuationPredecessor, plan_continuation_in_cwd},
    continuation_sqlite::project_proved_continuation_root,
    ids::IdAllocator,
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    project_first_send_prompt_sqlite::project_first_send_prompt_in_cwd,
    store::CommitInput,
    store_sqlite::{SqliteCommitted, commit_single_thread},
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

pub use super::bound_acp_continuation_proof::BoundAcpContinuationInput;

/// Stage the exact second Start only after proving both the settled first
/// turn and the same still-owned peer. A replay cannot return delivery
/// authority. The isolated runtime must separately claim and re-prove Start.
pub fn admit_bound_acp_second_send(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    admit_continuation(store, input, ids, None)
}

/// Private preparation seam only. A selected owner is still prohibited from
/// dispatching a second prompt until it also has a checked settlement path.
#[allow(dead_code, reason = "selected second-run ownership is not enabled yet")]
pub(super) fn admit_selected_bound_acp_second_send(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    ids: &mut IdAllocator,
    enrollment: &SelectedEnrollmentProof,
) -> Stored<SqliteCommitted> {
    admit_continuation(store, input, ids, Some(enrollment))
}

fn admit_continuation(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    ids: &mut IdAllocator,
    selection: Option<&SelectedEnrollmentProof>,
) -> Stored<SqliteCommitted> {
    let request = &input.second;
    let command = input.second_command;
    let bound = input.binding;
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| refused())?;
    let read = Transaction::new_unchecked(store.connection(), TransactionBehavior::Deferred)?;
    let before =
        prove_bound_acp_continuation(store, &read, input, BoundAcpContinuationPhase::Fresh)?;
    if let Some(selection) = selection {
        selection.verify_completed_scope_in(&read, bound, before.completed_at.as_str())?;
    }
    read.commit()?;
    let plan = plan_continuation_in_cwd(
        &dispatch,
        request.target,
        ContinuationPredecessor {
            run: request.prior_run,
            ordinal: request.prior_ordinal,
            provider: &before.provider,
            item_ordinal: before.item_ordinal,
        },
        &before.model,
        request.accepted_at,
        ids,
        bound.cwd(),
    )
    .map_err(|_| refused())?;
    let effects = [plan.effect];
    let mut cancelled = None;
    let mut result = commit_single_thread(
        store,
        CommitInput {
            command,
            accepted_at: request.accepted_at.clone(),
            events: &plan.events,
            effects: &effects,
            cancel_unsettled: None,
        },
        |tx, events| {
            let current =
                prove_bound_acp_continuation(store, tx, input, BoundAcpContinuationPhase::Staged)?;
            if current != before || events.len() != 7 {
                return Err(refused());
            }
            if let Some(selection) = selection {
                selection.verify_completed_scope_in(tx, bound, current.completed_at.as_str())?;
            }
            let occupied: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                               WHERE effect_id=?1 OR command_id=?2)",
                params![effects[0].id.as_str(), command.command_id().as_str()],
                |row| row.get(0),
            )?;
            if occupied {
                return Err(refused());
            }
            let predecessor = input.first.target;
            let effect = cancel_bound_acp_predecessor_checkpoint_in(
                tx,
                bound,
                BoundAcpCheckpointPredecessor {
                    command: input.first_command.command_id(),
                    run: predecessor.run,
                    attempt: predecessor.attempt,
                    root: predecessor.root,
                    checkpoint: predecessor.checkpoint_scope,
                },
                command,
                events,
            )?;
            if effect != before.checkpoint {
                return Err(refused());
            }
            let (root, prompt) = events.split_at(4);
            project_proved_continuation_root(
                tx,
                request,
                request.prior_ordinal,
                &before.provider_raw,
                root,
            )?;
            project_first_send_prompt_in_cwd(tx, request.thread, prompt, bound.cwd())?;
            // The admission write changes the provider-run ordinal, not the
            // app-thread clock. Re-prove at the same exact completion time so
            // a later projection or trigger cannot invalidate the witness.
            if let Some(selection) = selection {
                selection.verify_completed_scope_in(tx, bound, current.completed_at.as_str())?;
            }
            cancelled = Some(effect);
            Ok(())
        },
    )?;
    if !result.result.committed {
        return Err(refused());
    }
    result.cancelled_effect_ids.extend(cancelled);
    Ok(result)
}

fn refused() -> StoreError {
    StoreError("bound ACP second Send admission conflict".into())
}
