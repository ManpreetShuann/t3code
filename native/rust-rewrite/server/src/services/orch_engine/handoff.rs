//! `provider.switch`, `provider-session.detach`, `thread.handoff.update`
//! and the four `threadHandoff.*` RPCs.
//!
//! Only `provider.switch` is decided here so far; the rest answer nothing and
//! the existing lane keeps the behaviour it has.

use serde_json::Value;

use super::super::{Dispatch, ServiceContext};
use super::decide_thread;
use super::decider::DecideInput;
use super::plan::Decided;

/// The commands this slice decides, as `dispatch.rs` routes them.
/// `dispatch::command_path_ready` is the union of the slices' lists.
pub const OWNED_COMMANDS: &[&str] = &["provider.switch", "provider-session.detach"];

/// `provider.switch` is a thread mutation in the original, so
/// `decide_thread` carries it out; `thread.handoff.update` is not ported.
pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    match input.command.type_tag() {
        "provider.switch" => Some(decide_thread::decide_provider_switch(input)),
        "provider-session.detach" => Some(super::decide_run::decide_provider_session_detach(input)),
        _ => None,
    }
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
