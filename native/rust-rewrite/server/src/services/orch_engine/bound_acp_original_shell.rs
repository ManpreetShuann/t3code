//! Live shell for the exact completed, local, non-forked phased ACP fixture.
use rusqlite::Transaction;
use serde_json::{Value, json};

#[path = "bound_acp_completed_shell_replay.rs"]
mod completed_shell_replay;
pub(super) use completed_shell_replay::read_completed_shell_replay;

use super::{
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_original_bounded::{BoundAcpOriginalBounded, read_bound_acp_original_bounded_in},
    bound_acp_original_projects::read_bound_acp_original_projects,
    bound_acp_owned_store::BoundAcpOwnedStore,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    dormant_shell_owner::dormant_project_title::verified_project_title_update,
    dormant_shell_snapshot::project_identity_digest,
    first_send_sqlite::FirstSendRequest,
    ids::ThreadId,
};
use crate::services::orchestration::{
    db::{StoreError, Stored},
    shell::{ShellQuery, read_shell_snapshot},
};

const MAX_SAFE_SEQUENCE: i64 = 9_007_199_254_740_991;

/// Load one persisted plain item in the same transaction as the completed
/// no-fork proof. The generic loader cannot widen the proved two-item timeline.
pub(super) fn read_completed_turn_item(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    thread_id: &ThreadId,
    item_id: &str,
) -> Stored<Option<Value>> {
    if thread_id != binding.thread() {
        return Ok(None);
    }
    let store = owner.store();
    let tx = store.connection().unchecked_transaction()?;
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: command.command_id(),
    };
    let BoundAcpOriginalBounded::Completed(bounded) =
        read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    let items = bounded["projection"]["visibleTurnItems"]
        .as_array()
        .ok_or_else(refused)?;
    let expected = items
        .iter()
        .find(|row| row["sourceItemId"].as_str() == Some(item_id));
    // The original lookup ignores revision and returns null only for a miss.
    let result =
        crate::services::orchestration::reads::turn_item(&tx, thread_id.as_str(), item_id)?;
    let actual = result.get("item").ok_or_else(refused)?;
    match expected {
        Some(row)
            if row["sourceThreadId"].as_str() == Some(thread_id.as_str())
                && row["item"].is_object()
                && actual == &row["item"] => {}
        None if actual.is_null() => {}
        _ => return Err(refused()),
    }
    tx.commit()?;
    Ok(Some(result))
}

/// Resolve actual family rows only for this proved completed, no-fork owner.
pub(super) fn read_completed_thread_family(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    thread_id: &ThreadId,
) -> Stored<Option<Value>> {
    if thread_id != binding.thread() {
        return Ok(None);
    }
    let store = owner.store();
    let tx = store.connection().unchecked_transaction()?;
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: command.command_id(),
    };
    let BoundAcpOriginalBounded::Completed(bounded) =
        read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    let sequence = bounded["snapshotSequence"]
        .as_i64()
        .filter(|n| (1..=MAX_SAFE_SEQUENCE).contains(n))
        .ok_or_else(refused)?;
    let thread = &bounded["projection"]["thread"];
    let id = thread_id.as_str();
    if thread["lineage"]["rootThreadId"].as_str() != Some(id)
        || !thread["lineage"]["parentThreadId"].is_null()
    {
        return Err(refused());
    }
    // Refuse a wider family before reading arbitrary related projections.
    let family_size: i64 = tx.query_row(
        "SELECT count(*) FROM (
            SELECT 1 FROM orchestration_v2_projection_threads
            WHERE CASE WHEN json_valid(payload_json)
                  THEN json_extract(payload_json, '$.lineage.rootThreadId') END = ?1
            LIMIT 2
        )",
        [id],
        |row| row.get(0),
    )?;
    if family_size != 1 {
        return Err(refused());
    }
    let family = crate::services::orchestration::reads::thread_family(&tx, id, sequence)?;
    let [row] = family["threads"].as_array().ok_or_else(refused)?.as_slice() else {
        return Err(refused());
    };
    if family["snapshotSequence"].as_i64() != Some(sequence)
        || row["id"].as_str() != Some(id)
        || row["projectId"].as_str() != Some(binding.project().as_str())
        || row["title"] != thread["title"]
        || row["creationSource"] != thread["creationSource"]
    {
        return Err(refused());
    }
    tx.commit()?;
    Ok(Some(family))
}

pub(super) fn read_completed_shell(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<Option<Value>> {
    let tx = owner.store().connection().unchecked_transaction()?;
    let shell = read_completed_shell_in(&tx, owner, binding, command, request)?;
    tx.commit()?;
    Ok(shell)
}

fn read_completed_shell_in(
    tx: &Transaction<'_>,
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<Option<Value>> {
    let store = owner.store();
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
        read_bound_acp_original_bounded_in(store, tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    let shell = read_shell_snapshot(
        tx,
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
    if p["id"].as_str() != Some(project) {
        return Err(refused());
    }
    let has_custom_title = match custom {
        0 => {
            let unexpected: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_events
                  WHERE aggregate_kind='project' AND stream_id=?1 AND event_type='project.meta-updated')",
                [project],
                |row| row.get(0),
            )?;
            if unexpected {
                return Err(refused());
            }
            false
        }
        1 => {
            let genesis: String = tx.query_row(
                "SELECT command_id FROM orchestration_events WHERE aggregate_kind='project'
                  AND stream_id=?1 AND stream_version=0 AND event_type='project.created'",
                [project],
                |row| row.get(0),
            )?;
            let update = verified_project_title_update(tx, project, binding.cwd(), &genesis)?
                .ok_or_else(refused)?;
            let birth: i64 = tx.query_row(
                "SELECT sequence FROM orchestration_events WHERE aggregate_kind='thread'
                  AND stream_id=?1 AND stream_version=0 AND event_type='thread.created'",
                [thread],
                |row| row.get(0),
            )?;
            if i64::try_from(update.sequence).map_err(|_| refused())? >= birth
                || p["title"].as_str() != Some(update.title.as_str())
                || p["updatedAt"].as_str() != Some(update.updated_at.as_str())
                || p["createdAt"].as_str() != Some(update.created_at.as_str())
            {
                return Err(refused());
            }
            true
        }
        _ => return Err(refused()),
    };
    let mut p = p.as_object().ok_or_else(refused)?.clone();
    p.remove("deletedAt");
    p.insert("hasCustomTitle".to_owned(), json!(has_custom_title));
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
    Ok(Some(value))
}

/// In-thread find, on the same read transaction as the completed no-fork
/// proof. The general search scanner must never receive an arbitrary owner.
pub(super) fn find_completed_thread(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    find: &crate::services::orchestration::thread_find::Request,
) -> Stored<Option<Value>> {
    use crate::services::orchestration::thread_find::{Found, search_thread};

    if find.thread_id != binding.thread().as_str() {
        return Ok(None);
    }
    let store = owner.store();
    let tx = store.connection().unchecked_transaction()?;
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: command.command_id(),
    };
    let BoundAcpOriginalBounded::Completed(bounded) =
        read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    let found = match search_thread(&tx, find)? {
        Found::Result(result) => {
            // In-thread search reports the audited thread revision, not the
            // global sequence; both are from this exact same read transaction.
            let sequence = result["snapshotSequence"].as_i64().ok_or_else(refused)?;
            let current = bounded["snapshotSequence"].as_i64().ok_or_else(refused)?;
            if !(1..=MAX_SAFE_SEQUENCE).contains(&sequence) || sequence > current {
                return Err(refused());
            }
            Some(result)
        }
        Found::NotFound => None,
    };
    tx.commit()?;
    Ok(found)
}

/// Freeze the bounded Find source in the same read transaction as the
/// completed-turn proof. The stream sees only the exact owned revision.
pub(super) fn stream_find_completed_thread(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    find: &crate::services::orchestration::thread_find::Request,
) -> Stored<Option<super::bound_acp_actor::OriginalFindFrames>> {
    use super::{bound_acp_actor::OriginalFindFrames, search_stream::freeze_in};

    if find.thread_id != binding.thread().as_str() {
        return Ok(None);
    }
    let store = owner.store();
    let tx = store.connection().unchecked_transaction()?;
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: command.command_id(),
    };
    let BoundAcpOriginalBounded::Completed(bounded) =
        read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    let current = bounded["snapshotSequence"]
        .as_i64()
        .filter(|n| (1..=MAX_SAFE_SEQUENCE).contains(n))
        .ok_or_else(refused)?;
    let frozen = freeze_in(&tx, find)?.ok_or_else(refused)?;
    tx.commit()?;

    let final_value = frozen.complete();
    // Like the pinned unary result, the thread revision may be behind the
    // verified overall snapshot, but never ahead. Both stream frames must
    // report the frozen thread revision, not the latest live sequence.
    let revision = final_value["snapshotSequence"]
        .as_i64()
        .filter(|n| (1..=current).contains(n))
        .ok_or_else(refused)?;
    let provisional = frozen.provisional();
    if provisional
        .as_ref()
        .is_some_and(|value| value["snapshotSequence"].as_i64() != Some(revision))
    {
        return Err(refused());
    }
    Ok(Some(OriginalFindFrames {
        provisional,
        final_value,
    }))
}

/// Project-wide search over only the exact owned completed timeline. Prove
/// row scope in the same transaction before the generic global query runs.
pub(super) fn search_completed_threads(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    query: &crate::services::orchestration::decode::SearchThreads,
) -> Stored<Option<Value>> {
    use crate::services::orchestration::thread_search::{Match, Request, search};

    let thread = binding.thread().as_str();
    let project = binding.project().as_str();
    if query.older_settled_before.is_some()
        || query
            .project_ids
            .as_deref()
            .is_some_and(|ids| !matches!(ids, [id] if id == project))
    {
        return Ok(None);
    }
    let store = owner.store();
    let tx = store.connection().unchecked_transaction()?;
    let scope = BoundAcpNativeHistoryScope {
        project: binding.project(),
        thread: binding.thread(),
        command: command.command_id(),
    };
    let BoundAcpOriginalBounded::Completed(_) =
        read_bound_acp_original_bounded_in(store, &tx, scope, binding, command, request)?
    else {
        return Ok(None);
    };
    // Refuse polluted catalogs and indexes before any project-wide scan. The
    // original FTS insert/update triggers run on the same accepted SQLite rows.
    let exact: bool = tx.query_row(
        "SELECT
          (SELECT count(*) FROM (SELECT 1 FROM projection_projects LIMIT 2)) = 1
          AND EXISTS (SELECT 1 FROM projection_projects WHERE project_id = ?1
                      AND deleted_at IS NULL)
          AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_threads LIMIT 2)) = 1
          AND EXISTS (SELECT 1 FROM orchestration_v2_projection_threads
                      WHERE thread_id = ?2 AND project_id = ?1
                        AND deleted_at IS NULL AND archived_at IS NULL)
          AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_messages LIMIT 3)) = 2
          AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_messages
                    WHERE thread_id = ?2 AND streaming = 0 LIMIT 3)) = 2
          AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_message_search LIMIT 3)) = 2
          AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_message_search fts
                    JOIN orchestration_v2_projection_messages m ON m.rowid = fts.rowid
                    WHERE m.thread_id = ?2 LIMIT 3)) = 2",
        rusqlite::params![project, thread],
        |row| row.get(0),
    )?;
    if !exact {
        return Err(refused());
    }
    let found = if query.titles_only {
        Vec::new()
    } else {
        let limit = usize::try_from(query.limit.unwrap_or(50))
            .ok()
            .filter(|limit| (1..=50).contains(limit))
            .ok_or_else(refused)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_millis()).ok())
            .ok_or_else(refused)?;
        search(
            &tx,
            &Request {
                query: query.query.clone(),
                limit,
                project_ids: Some(vec![project.to_owned()]),
                excluded_thread_ids: Vec::new(),
                picks: true,
            },
            now,
        )?
    };
    if found
        .iter()
        .any(|hit| hit.project_id != project || hit.thread_id != thread)
    {
        return Err(refused());
    }
    let matches = found.iter().map(Match::to_json).collect::<Vec<_>>();
    tx.commit()?;
    Ok(Some(json!({ "matches": matches })))
}

fn refused() -> StoreError {
    StoreError("private completed shell unavailable".into())
}
