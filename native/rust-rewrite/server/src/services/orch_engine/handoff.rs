//! `provider.switch`, `provider-session.detach`, `thread.handoff.update`
//! and the four `threadHandoff.*` RPCs.
//!
//! `thread.handoff.update` is `dispatchThreadHandoffUpdate`. Clearing or
//! failing a pending move then runs `startNextQueuedRun` after the commit,
//! which is not ported, so that case is refused as unported whenever the
//! queue could start (`canStartQueuedRun`).

use serde_json::{Value, json};

use super::super::{Dispatch, ServiceContext};
use super::decide_run::run_state::{At, by_id, is_active_run, push, status};
use super::decide_thread;
use super::decider::DecideInput;
use super::errors::Rejection;
use super::plan::{Decided, Plan};
use super::state::{ThreadState, field};

/// The commands this slice decides, as `dispatch.rs` routes them.
/// `dispatch::command_path_ready` is the union of the slices' lists.
pub const OWNED_COMMANDS: &[&str] = &[
    "provider.switch",
    "provider-session.detach",
    "thread.handoff.update",
];

/// `provider.switch` is a thread mutation in the original, so
/// `decide_thread` carries it out.
pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    match input.command.type_tag() {
        "provider.switch" => Some(decide_thread::decide_provider_switch(input)),
        "provider-session.detach" => Some(super::decide_run::decide_provider_session_detach(input)),
        "thread.handoff.update" => Some(handoff_update(input)),
        _ => None,
    }
}

fn refused(input: &DecideInput<'_>, cause: impl Into<String>) -> Rejection {
    Rejection::Dispatch {
        command_id: input.command.command_id().clone(),
        command_type: input.command.type_tag().to_owned(),
    }
    .caused(cause)
}

/// `dispatchThreadHandoffUpdate`.
fn handoff_update(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let state = input.state;
    let Some(thread) = state.thread.as_ref() else {
        let thread_id = command.thread_id();
        return Err(Rejection::Projection {
            thread_id: thread_id.clone(),
        }
        .caused(format!(
            "No orchestration projection exists for thread {thread_id}."
        )));
    };
    if thread.get("deletedAt") != Some(&Value::Null) {
        return Err(refused(
            &input,
            format!(
                "Thread {} is deleted.",
                field(thread, "id").unwrap_or_default()
            ),
        ));
    }
    let current = thread
        .get("handoff")
        .and_then(|handoff| field(handoff, "state"));
    let expected = command.body().get("expected").and_then(Value::as_str);
    if current != expected {
        return Err(refused(
            &input,
            match current {
                None => "This thread is not being moved.".to_owned(),
                Some(current) => format!(
                    "This thread's move is {current}, not {}.",
                    expected.unwrap_or("absent")
                ),
            },
        ));
    }
    let handoff = command
        .body()
        .get("handoff")
        .filter(|handoff| !handoff.is_null());
    let next = handoff.and_then(|handoff| field(handoff, "state"));
    if next == Some("departing")
        && state
            .runs
            .iter()
            .any(|run| is_active_run(run) || status(run) == Some("queued"))
    {
        return Err(refused(
            &input,
            "A thread moves only while no turn runs or waits on it.",
        ));
    }
    let now = json!(input.now);
    let mut plan = Plan::default();
    if let Some(request_id) = command.body().get("acceptRequestId") {
        let Some(handoff) = handoff.filter(|_| matches!(next, Some("pending" | "departing")))
        else {
            return Err(refused(
                &input,
                "A move request can only be accepted when starting a move.",
            ));
        };
        let request = request_id
            .as_str()
            .and_then(|id| by_id(&state.turn_items, id))
            .filter(|request| {
                field(request, "type") == Some("handoff_request")
                    && field(request, "handoffStatus") == Some("pending")
            });
        let Some(request) = request else {
            return Err(refused(
                &input,
                "This request to move the thread was already answered.",
            ));
        };
        let Some(run) = field(request, "runId").and_then(|id| by_id(&state.runs, id)) else {
            return Err(refused(&input, "The move request's run no longer exists."));
        };
        let mut answered = request.as_object().cloned().unwrap_or_default();
        answered.insert("handoffStatus".into(), json!("accepted"));
        answered.insert("status".into(), json!("completed"));
        answered.insert("completedAt".into(), now.clone());
        answered.insert("updatedAt".into(), now.clone());
        answered.insert(
            "acceptedEnvironmentId".into(),
            handoff.get("environmentId").cloned().unwrap_or(Value::Null),
        );
        answered.insert(
            "acceptedLabel".into(),
            handoff.get("label").cloned().unwrap_or(Value::Null),
        );
        push(
            &mut plan,
            &mut input,
            "turn-item.updated",
            At {
                run: field(run, "id"),
                node: field(request, "nodeId"),
                instance: field(run, "providerInstanceId"),
                ..At::default()
            },
            Value::Object(answered),
        );
    }
    let mut payload = thread.as_object().cloned().unwrap_or_default();
    payload.remove("handoff");
    if let Some(handoff) = handoff {
        payload.insert("handoff".into(), handoff.clone());
    }
    payload.insert("updatedAt".into(), now);
    push(
        &mut plan,
        &mut input,
        "thread.metadata-updated",
        At {
            instance: field(thread, "providerInstanceId"),
            ..At::default()
        },
        Value::Object(payload),
    );
    if expected == Some("pending")
        && next.is_none_or(|next| next == "failed")
        && can_start_queued_run(state, thread)
    {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    Ok(plan)
}

/// `projectionStore.canStartQueuedRun`, which gates the `startNextQueuedRun`
/// the original runs after this commit.
fn can_start_queued_run(state: &ThreadState, thread: &Value) -> bool {
    thread.get("archivedAt").is_none_or(Value::is_null)
        && thread.get("deletedAt").is_none_or(Value::is_null)
        && state.runs.iter().any(|run| {
            status(run) == Some("queued") && run.get("queueHeld") != Some(&Value::Bool(true))
        })
        && !state.runs.iter().any(is_active_run)
}

/// The RPC tags this slice answers. Empty while it is a stub, so
/// `orch_engine::owns` claims none of them and the existing lane keeps
/// answering. The slice's worker fills this in and implements [`handle`].
///
/// When ready: `&["threadHandoff.options", "threadHandoff.start", "threadHandoff.cancel", "threadHandoff.adopt"]`.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}
