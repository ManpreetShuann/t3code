//! Live shell for the exact completed, local, non-forked phased ACP fixture.
use serde_json::{Value, json};

use super::{
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_original_bounded::{BoundAcpOriginalBounded, read_bound_acp_original_bounded_in},
    bound_acp_original_projects::read_bound_acp_original_projects,
    bound_acp_owned_store::BoundAcpOwnedStore,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    dormant_shell_snapshot::project_identity_digest,
    first_send_sqlite::FirstSendRequest,
};
use crate::services::orchestration::{
    db::{StoreError, Stored},
    shell::{ShellQuery, read_shell_snapshot},
};

const MAX_SAFE_SEQUENCE: i64 = 9_007_199_254_740_991;

pub(super) fn read_completed_shell(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<Option<Value>> {
    let store = owner.store();
    let tx = store.connection().unchecked_transaction()?;
    let thread = binding.thread().as_str();
    let project = binding.project().as_str();
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: command.command_id(),
    };
    // This proof requires the actual authored, completed timeline, a local
    // no-fork thread and its original provider binding. Do not feed an
    // unproved row into the generic shell reader's fork traversal.
    let BoundAcpOriginalBounded::Completed(bounded) =
        read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    let shell = read_shell_snapshot(
        &tx,
        &ShellQuery {
            project_id: Some(project.to_owned()),
            thread_id: Some(thread.to_owned()),
            ..ShellQuery::default()
        },
    )?;
    let [row] = shell.threads.as_slice() else {
        return Err(refused());
    };
    let projection = &bounded["projection"];
    let [run] = projection["runs"]
        .as_array()
        .ok_or_else(refused)?
        .as_slice()
    else {
        return Err(refused());
    };
    if !shell.archived_threads.is_empty()
        || !(1..=MAX_SAFE_SEQUENCE).contains(&shell.snapshot_sequence)
        || bounded["snapshotSequence"].as_i64() != Some(shell.snapshot_sequence)
        || row["id"].as_str() != Some(thread)
        || row["projectId"].as_str() != Some(project)
        || row["title"] != projection["thread"]["title"]
        || row["latestRunId"] != run["id"]
        || row["latestRunCompletedAt"] != run["completedAt"]
        || !row["activeRunId"].is_null()
        || row["visibleItemCount"].as_u64() != Some(2)
    {
        return Err(refused());
    }

    // This uses the *same connection and active transaction*. The existing
    // project reader rejects enrichment, deleted/archived rows and alternate
    // workspace ownership. The generated owner's custom-title bit is indexed
    // separately and is not part of the ProjectSnapshot DTO.
    let projects =
        serde_json::to_value(read_bound_acp_original_projects(owner)?).map_err(|_| refused())?;
    let [p] = projects["projects"]
        .as_array()
        .ok_or_else(refused)?
        .as_slice()
    else {
        return Err(refused());
    };
    let custom: i64 = tx.query_row(
        "SELECT has_custom_title FROM projection_projects WHERE project_id=?1",
        [project],
        |row| row.get(0),
    )?;
    if custom != 0 || p["id"].as_str() != Some(project) {
        return Err(refused());
    }
    let mut p = p.as_object().ok_or_else(refused)?.clone();
    p.remove("deletedAt");
    p.insert("hasCustomTitle".to_owned(), json!(false));
    for nullable in ["repositoryIdentity", "faviconPath", "projectIcon"] {
        p.insert(nullable.to_owned(), Value::Null);
    }
    let value = json!({
        "schemaVersion":2,
        "snapshotSequence":shell.snapshot_sequence,
        "projects":[p],
        "projectIdentities":project_identity_digest(project)?,
        "threads":shell.threads,
        "archivedThreads":shell.archived_threads,
    });
    tx.commit()?;
    Ok(Some(value))
}

fn refused() -> StoreError {
    StoreError("private completed shell unavailable".into())
}
