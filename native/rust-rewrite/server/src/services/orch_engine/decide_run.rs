//! Stop and interrupt decisions. Transport remains unclaimed while the
//! runtime-facing stop and settlement paths are incomplete.

#[path = "stop.rs"]
pub mod stop;

use serde_json::Value;

use super::super::{Dispatch, ServiceContext};
use super::decider::DecideInput;
use super::plan::{Decided, Plan};

/// The commands this slice decides, as `dispatch.rs` routes them.
///
/// Empty while the slice is a stub. `dispatch::command_path_ready` is the
/// union of the eight slices' lists, and the engine answers
/// `orchestration.dispatchCommand` only once that union covers every
/// command. So filling this in is the whole of this slice's wiring, and
/// nothing outside this file changes.
pub const OWNED_COMMANDS: &[&str] = &[];

/// The original `thread.stop` is a receipt-only no-op for a deleted thread.
/// Other stateful paths remain deliberately unclaimed.
pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    (input.command.type_tag() == "thread.stop"
        && input.state.thread_id().as_ref() == Some(input.command.thread_id())
        && input.state.deleted())
    .then(|| Ok(Plan::accepted()))
}

/// The RPC tags this slice answers. Empty while it is a stub, so
/// `orch_engine::owns` claims none of them and the existing lane keeps
/// answering. The slice's worker fills this in and implements [`handle`].
///
/// When ready: `&["orchestration.forceStopThread"]`.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}
