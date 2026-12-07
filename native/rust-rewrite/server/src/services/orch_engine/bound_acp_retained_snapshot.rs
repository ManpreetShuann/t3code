//! Provider-free recovery of one completed opt-in retained scratch run.
//! Returns an original-format snapshot only; never returns a sender, effect,
//! recovered peer, or a path that can be opened as a user workspace.

use serde_json::Value;

use super::{
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_original_bounded::{BoundAcpOriginalBounded, read_bound_acp_original_bounded_in},
    bound_acp_owned_store::BoundAcpRetainedArtifact,
    bound_acp_retained_provenance::read_retained_bound_acp_send,
    bound_acp_start::BoundAcpStart,
    first_send::FirstSendIds,
    first_send_sqlite::FirstSendRequest,
    ids::CommandId,
};
use crate::services::orchestration::db::{StoreError, Stored};

pub fn read_retained_bound_acp_completed_snapshot(
    artifact: &BoundAcpRetainedArtifact,
    expected: &CommandId,
) -> Stored<Value> {
    let store = artifact.open_readonly()?;
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    let record = read_retained_bound_acp_send(&tx, artifact.project(), artifact.thread())?;
    if &record.project != artifact.project()
        || &record.thread != artifact.thread()
        || &record.instance != artifact.instance()
        || record.command.command_id() != expected
        || record.command.thread_id() != artifact.thread()
        || artifact.cwd().to_str() != Some(record.cwd.as_str())
    {
        return Err(conflict());
    }
    let binding = BoundAcpStart::capture(
        artifact.project(),
        artifact.thread(),
        &record.session,
        artifact.instance(),
        artifact.cwd(),
        &record.ready,
        &record.idle,
    )?;
    if binding.provider_thread() != &record.provider_thread
        || binding.native_session() != record.native_session
    {
        return Err(conflict());
    }
    let request = FirstSendRequest {
        thread: artifact.thread(),
        message: &record.message,
        target: FirstSendIds {
            run: &record.run,
            attempt: &record.attempt,
            root: &record.root,
            provider_thread: binding.provider_thread(),
            checkpoint_scope: &record.checkpoint_scope,
            instance: artifact.instance(),
        },
        provider_template: binding.idle(),
        model: &record.model,
        accepted_at: &record.accepted_at,
    };
    let scope = BoundAcpNativeHistoryScope {
        project: artifact.project(),
        thread: artifact.thread(),
        command: expected,
    };
    let BoundAcpOriginalBounded::Completed(snapshot) =
        read_bound_acp_original_bounded_in(&store, &tx, scope, &binding, &record.command, request)?
    else {
        return Err(conflict());
    };
    tx.commit().map_err(|_| conflict())?;
    Ok(*snapshot)
}

fn conflict() -> StoreError {
    StoreError("retained ACP completed snapshot unavailable".into())
}
