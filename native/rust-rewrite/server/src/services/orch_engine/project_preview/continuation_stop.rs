//! Stop the exact second generated turn, without widening first-turn guards.

use super::super::{ids::ProjectId, state::record_id};
use super::{ActivePreviewTurn, PreviewError, PreviewSend, PreviewStore, continuation, stop};

pub(super) async fn stop(
    store: &PreviewStore,
    prior: &PreviewSend,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
) -> Result<(), PreviewError> {
    let project = ProjectId::new(send.project.to_string());
    let scope = continuation::scope(prior, send, &project);
    let (state, next_item) = stop::load_running_state(&store.db, send, true)?;
    if state.runs.len() != 2
        || state.provider_turns.len() != 2
        || state.run(scope.prior_run).is_none_or(|run| {
            run["ordinal"] != 1
                || !matches!(run["status"].as_str(), Some("completed" | "interrupted"))
        })
        || state.latest_run().is_none_or(|run| {
            record_id(run) != Some(scope.target.run.as_str())
                || run["ordinal"] != 2
                || run["status"] != "running"
        })
    {
        return Err(PreviewError::State);
    }
    stop::stop_with_state(store, send, active, state, next_item, Some(&scope)).await
}
