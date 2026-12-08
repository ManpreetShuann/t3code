//! Transactional intake for one narrowly scoped first ACP fixture send.
//! No provider work or caller-facing RPC is registered here.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    bound_acp_retained_provenance::persist_retained_bound_acp_send_in,
    bound_acp_selected_enrollment::SelectedEnrollmentProof,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    first_send::{FirstSendIds, plan_first_send, plan_first_send_in_cwd},
    first_send_pristine_sqlite::require_pristine_first_send,
    ids::{IdAllocator, MessageId, ProjectId, ThreadId, Timestamp},
    ordinary_text_dispatch::{OrdinaryTextDispatch, bind_ordinary_text_dispatch},
    project_first_send_prompt_sqlite::project_first_send_prompt_in_cwd,
    project_first_send_root_sqlite::project_first_send_root,
    store::{CommitInput, Committed},
    store_sqlite::{SqliteCommitted, commit_single_thread},
};

#[path = "first_send_outcome_sqlite.rs"]
mod outcome;
pub(super) use outcome::project_bound_send_outcome;
pub use outcome::{FirstSendOutcome, read_first_send_outcome, read_scoped_first_send_outcome};

pub struct FirstSendRequest<'a> {
    pub thread: &'a ThreadId,
    pub message: &'a MessageId,
    pub target: FirstSendIds<'a>,
    pub provider_template: &'a Value,
    pub model: &'a Map<String, Value>,
    pub accepted_at: &'a Timestamp,
}

/// Persist the user command receipt, starting events, projections and single
/// start effect together. A replay never creates another effect.
pub fn persist_first_send(
    store: &Store,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    persist_intake(store, None, None, None, command, request, event_ids)
}

/// Persist or recover an exact first send for an independently trusted
/// project selection. The current active thread ownership, scoped replay
/// and durable admission are checked in their respective SQLite
/// transactions. This is not an authentication or provider execution step.
pub fn persist_scoped_first_send(
    store: &Store,
    expected_project: &ProjectId,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    persist_intake(
        store,
        Some(expected_project),
        None,
        None,
        command,
        request,
        event_ids,
    )
}

/// Admit one first text turn using an independently chosen project and an
/// already-opened ACP handoff. Retain that exact transport for delivery.
/// This function does not acquire a transport or access the checkpoint path.
pub fn persist_scoped_bound_acp_first_send(
    store: &Store,
    expected_project: &ProjectId,
    bound: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    persist_scoped_bound_acp_first_send_with_enrollment(
        store,
        expected_project,
        bound,
        command,
        request,
        event_ids,
        None,
    )
}

pub(super) fn persist_scoped_bound_acp_first_send_with_enrollment(
    store: &Store,
    expected_project: &ProjectId,
    bound: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    event_ids: &mut IdAllocator,
    enrollment: Option<&SelectedEnrollmentProof>,
) -> Stored<SqliteCommitted> {
    let ready_at = bound.ready()["updatedAt"]
        .as_str()
        .and_then(|value| value.parse::<jiff::Timestamp>().ok())
        .ok_or_else(conflict)?;
    let accepted_at = request
        .accepted_at
        .as_str()
        .parse::<jiff::Timestamp>()
        .map_err(|_| conflict())?;
    if bound.project() != expected_project
        || bound.thread() != request.thread
        || bound.instance() != request.target.instance
        || bound.provider_thread() != request.target.provider_thread
        || request.provider_template != bound.idle()
        || request.provider_template["providerSessionId"].as_str() != Some(bound.session().as_str())
        || ready_at > accepted_at
    {
        return Err(conflict());
    }
    persist_intake(
        store,
        Some(expected_project),
        Some(bound),
        enrollment,
        command,
        request,
        event_ids,
    )
}

fn persist_intake(
    store: &Store,
    project: Option<&ProjectId>,
    bound: Option<&BoundAcpStart>,
    enrollment: Option<&SelectedEnrollmentProof>,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| conflict())?;
    if let Some(sequence) =
        check_intake_replay(store, project, bound, command, &dispatch, &request)?
    {
        if enrollment.is_some() {
            return Err(conflict());
        }
        return Ok(SqliteCommitted {
            result: Committed {
                committed: false,
                sequence,
                stored_events: Vec::new(),
            },
            cancelled_effect_ids: Vec::new(),
        });
    }

    let plan = match bound {
        Some(bound) => plan_first_send_in_cwd(
            &dispatch,
            request.target,
            bound.idle(),
            request.model,
            request.accepted_at,
            event_ids,
            bound.cwd(),
        ),
        None => plan_first_send(
            &dispatch,
            request.target,
            request.provider_template,
            request.model,
            request.accepted_at,
            event_ids,
        ),
    }
    .map_err(|_| conflict())?;
    let result = commit_single_thread(
        store,
        CommitInput {
            command,
            accepted_at: request.accepted_at.clone(),
            events: &plan.events,
            effects: &[plan.effect],
            cancel_unsettled: None,
        },
        |tx, events| {
            // The writer owns BEGIN IMMEDIATE. A project change after the
            // early read therefore rolls back the provisional receipt and
            // events together, before any projection or effect is visible.
            if let Some(project) = project {
                outcome::require_first_send_project_scope(
                    tx,
                    project,
                    request.thread,
                    request.target.instance,
                )?;
            }
            if let Some(bound) = bound {
                require_bound_ready_row(tx, bound)?;
            }
            require_pristine_first_send(tx, request.thread, request.target.instance)?;
            if events.len() != 7 {
                return Err(conflict());
            }
            if let Some(enrollment) = enrollment {
                enrollment.verify(
                    tx,
                    bound.ok_or_else(conflict)?,
                    Some((command.command_id(), events)),
                )?;
            }
            let (root_events, prompt_events) = events.split_at(4);
            project_first_send_root(tx, request.thread, root_events)?;
            project_first_send_prompt_in_cwd(
                tx,
                request.thread,
                prompt_events,
                bound
                    .map(BoundAcpStart::cwd)
                    .unwrap_or(super::first_send::FIXTURE_CWD),
            )?;
            if let Some(bound) = bound {
                persist_retained_bound_acp_send_in(tx, bound, command, &request)?;
            }
            Ok(())
        },
    )?;

    if !result.result.committed
        && (enrollment.is_some()
            || check_intake_replay(store, project, bound, command, &dispatch, &request)?
                != Some(result.result.sequence))
    {
        return Err(conflict());
    }
    Ok(result)
}

/// Return the durable acceptance cursor for the exact previously admitted
/// bound original command, not a Start ACK, live status, or terminal cursor.
pub(super) fn read_exact_bound_send_receipt(
    store: &Store,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<u64> {
    if request.thread != binding.thread()
        || request.target.instance != binding.instance()
        || request.target.provider_thread != binding.provider_thread()
        || request.provider_template != binding.idle()
    {
        return Err(conflict());
    }
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| conflict())?;
    check_intake_replay(
        store,
        Some(binding.project()),
        Some(binding),
        command,
        &dispatch,
        &request,
    )?
    .filter(|sequence| (1..=9_007_199_254_740_991).contains(sequence))
    .ok_or_else(conflict)
}

// Both the early receipt and the writer's duplicate branch must revalidate
// ownership and the exact request on one read snapshot. In the duplicate
// branch the writer only returned a sequence; it wrote no durable work.
fn check_intake_replay(
    store: &Store,
    project: Option<&ProjectId>,
    bound: Option<&BoundAcpStart>,
    command: &ServerCommand,
    dispatch: &OrdinaryTextDispatch<'_>,
    request: &FirstSendRequest<'_>,
) -> Stored<Option<u64>> {
    let Some(project) = project else {
        return checked_replay(store, command, dispatch, request);
    };
    let conn = store.connection();
    let tx = if conn.is_autocommit() {
        Some(conn.unchecked_transaction().map_err(|_| conflict())?)
    } else {
        None
    };
    outcome::require_first_send_project_scope(
        conn,
        project,
        request.thread,
        request.target.instance,
    )?;
    if let Some(bound) = bound {
        require_bound_ready_row(conn, bound)?;
    }
    let sequence = checked_replay_in_cwd(
        store,
        command,
        dispatch,
        request,
        bound.map(BoundAcpStart::cwd),
    )?;
    if let Some(tx) = tx {
        tx.commit().map_err(|_| conflict())?;
    }
    Ok(sequence)
}

fn require_bound_ready_row(conn: &Connection, bound: &BoundAcpStart) -> Stored<()> {
    let ready = bound.ready();
    let updated = ready["updatedAt"].as_str().ok_or_else(conflict)?;
    let model = ready.get("model").and_then(Value::as_str);
    let prior: String = conn
        .query_row(
            "SELECT session.payload_json
             FROM orchestration_v2_projection_provider_sessions AS session
             JOIN projection_projects AS project ON project.project_id=?1
             WHERE project.archived_at IS NULL AND project.deleted_at IS NULL
               AND session.provider_session_id=?2 AND session.thread_id=?3
               AND session.provider=?4 AND session.provider_instance_id=?4
               AND session.driver='acp' AND session.status='ready'
               AND session.updated_at=?5 AND session.model IS ?6
               AND typeof(session.payload_json)='text'
               AND octet_length(session.payload_json)<=65536
               AND NOT EXISTS (
                 SELECT 1 FROM orchestration_v2_projection_provider_sessions AS other
                   WHERE other.thread_id=?3 AND other.provider_session_id<>?2
                 UNION ALL
                 SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
                   WHERE (thread_id=?3 AND provider_session_id<>?2)
                      OR (provider_session_id=?2 AND thread_id<>?3)
               )",
            params![
                bound.project().as_str(),
                bound.session().as_str(),
                bound.thread().as_str(),
                bound.instance().as_str(),
                updated,
                model
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(conflict)?;
    if &serde_json::from_str::<Value>(&prior).map_err(|_| conflict())? != ready {
        return Err(conflict());
    }
    Ok(())
}

// The receipt schema does not fingerprint arbitrary request bodies. Check
// the bound stored fixture prompt, scope, provider binding and model before
// calling an accepted command a replay. No IDs are used on an ordinary retry.
fn checked_replay(
    store: &Store,
    command: &ServerCommand,
    dispatch: &OrdinaryTextDispatch<'_>,
    request: &FirstSendRequest<'_>,
) -> Stored<Option<u64>> {
    checked_replay_in_cwd(store, command, dispatch, request, None)
}

fn checked_replay_in_cwd(
    store: &Store,
    command: &ServerCommand,
    dispatch: &OrdinaryTextDispatch<'_>,
    request: &FirstSendRequest<'_>,
    expected_cwd: Option<&str>,
) -> Stored<Option<u64>> {
    let Some(previous) = read_early_thread_replay(store, command).map_err(|_| conflict())? else {
        return Ok(None);
    };
    let [provider, run, attempt, root, scope, message, item] = previous.stored_events.as_slice()
    else {
        return Err(conflict());
    };
    let events = [provider, run, attempt, root, scope, message, item];
    let tags = [
        "provider-thread.updated",
        "run.created",
        "run-attempt.created",
        "node.updated",
        "checkpoint-scope.created",
        "message.updated",
        "turn-item.updated",
    ];
    let target = &request.target;
    if events.iter().zip(tags).any(|(stored, tag)| {
        stored.event.kind.as_str() != tag
            || stored.event.base.provider_instance_id.as_ref() != Some(target.instance)
            || stored.command_id.as_ref() != Some(command.command_id())
    }) || provider.event.payload["id"] != target.provider_thread.as_str()
        || provider.event.payload["providerSessionId"]
            != request.provider_template["providerSessionId"]
        || run.event.payload["id"] != target.run.as_str()
        || run.event.payload["modelSelection"].as_object() != Some(request.model)
        || attempt.event.payload["id"] != target.attempt.as_str()
        || root.event.payload["id"] != target.root.as_str()
        || scope.event.payload["id"] != target.checkpoint_scope.as_str()
        || expected_cwd.is_some_and(|cwd| scope.event.payload["cwd"].as_str() != Some(cwd))
        || message.event.payload["id"] != dispatch.message_id().as_str()
        || message.event.payload["text"] != dispatch.text()
        || message.event.payload["creationSource"] != dispatch.source().as_str()
    {
        return Err(conflict());
    }
    Ok(Some(previous.sequence))
}

fn conflict() -> StoreError {
    StoreError("ordinary first send conflict".into())
}
