//! Transactional intake for one narrowly scoped first ACP fixture send.
//! No provider work or caller-facing RPC is registered here.

use serde_json::{Map, Value};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    first_send::{FirstSendIds, plan_first_send},
    first_send_pristine_sqlite::require_pristine_first_send,
    ids::{IdAllocator, MessageId, ProjectId, ThreadId, Timestamp},
    ordinary_text_dispatch::{OrdinaryTextDispatch, bind_ordinary_text_dispatch},
    project_first_send_prompt_sqlite::project_first_send_prompt,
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
    persist_intake(store, None, command, request, event_ids)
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
    persist_intake(store, Some(expected_project), command, request, event_ids)
}

fn persist_intake(
    store: &Store,
    project: Option<&ProjectId>,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| conflict())?;
    if let Some(sequence) = check_intake_replay(store, project, command, &dispatch, &request)? {
        return Ok(SqliteCommitted {
            result: Committed {
                committed: false,
                sequence,
                stored_events: Vec::new(),
            },
            cancelled_effect_ids: Vec::new(),
        });
    }

    let plan = plan_first_send(
        &dispatch,
        request.target,
        request.provider_template,
        request.model,
        request.accepted_at,
        event_ids,
    )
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
            require_pristine_first_send(tx, request.thread, request.target.instance)?;
            if events.len() != 7 {
                return Err(conflict());
            }
            let (root_events, prompt_events) = events.split_at(4);
            project_first_send_root(tx, request.thread, root_events)?;
            project_first_send_prompt(tx, request.thread, prompt_events)
        },
    )?;

    if !result.result.committed
        && check_intake_replay(store, project, command, &dispatch, &request)?
            != Some(result.result.sequence)
    {
        return Err(conflict());
    }
    Ok(result)
}

// Both the early receipt and the writer's duplicate branch must revalidate
// ownership and the exact request on one read snapshot. In the duplicate
// branch the writer only returned a sequence; it wrote no durable work.
fn check_intake_replay(
    store: &Store,
    project: Option<&ProjectId>,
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
    let sequence = checked_replay(store, command, dispatch, request)?;
    if let Some(tx) = tx {
        tx.commit().map_err(|_| conflict())?;
    }
    Ok(sequence)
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
