//! `provider-session.detach`: a thread lets go of one provider session.
//!
//! Ported from `Orchestrator.ts`'s `dispatchProviderSessionDetach`. The
//! session's runtime is released by the `provider-session.detach` effect, as
//! in the original.

use serde_json::{Map, Value, json};

use super::super::decider::DecideInput;
use super::super::effect::{EffectKind, EffectRequest, PendingEffect};
use super::super::errors::Rejection;
use super::super::ids::EffectId;
use super::super::plan::{Decided, Plan};
use super::super::state::{field, record_id};
use super::run_state::{At, by_id, push};

pub(crate) fn decide(mut input: DecideInput<'_>) -> Decided {
    let state = input.state;
    let command = input.command;
    if input.policy.dispatch_mode_limit.is_some() {
        return Err(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ));
    }
    if state.thread.is_none() {
        let thread_id = command.thread_id();
        return Err(Rejection::Projection {
            thread_id: thread_id.clone(),
        }
        .caused(format!(
            "No orchestration projection exists for thread {thread_id}."
        )));
    }
    let session_id = command
        .field("providerSessionId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // The thread's sessions are the ones bound to it.
    let Some(session) = by_id(&state.provider_sessions, session_id) else {
        return Err(Rejection::Dispatch {
            command_id: command.command_id().clone(),
            command_type: command.type_tag().to_owned(),
        }
        .caused(format!(
            "Provider session {session_id} does not belong to thread {}.",
            command.thread_id()
        )));
    };
    let reason = command.field("reason").and_then(Value::as_str);
    let now = input.now.clone();
    let mut payload = json!({"providerSessionId": record_id(session), "detachedAt": now});
    let mut request = Map::new();
    request.insert("providerSessionId".into(), json!(session_id));
    if let Some(reason) = reason {
        payload["reason"] = json!(reason);
        request.insert("detail".into(), json!(reason));
    }
    let at = At {
        driver: field(session, "driver"),
        instance: field(session, "providerInstanceId"),
        ..At::default()
    };
    let mut plan = Plan::accepted();
    push(
        &mut plan,
        &mut input,
        "provider-session.detached",
        at,
        payload,
    );
    plan.effects.push(PendingEffect {
        id: EffectId::new(format!(
            "effect:{}:provider-session.detach:{session_id}",
            command.command_id()
        )),
        command_id: command.command_id().clone(),
        thread_id: command.thread_id().clone(),
        request: EffectRequest::new(
            EffectKind::parse("provider-session.detach").expect("catalogued effect"),
            request,
        ),
        available_at: None,
    });
    Ok(plan)
}
