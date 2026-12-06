//! The thread-lifecycle commands: archive, settle, snooze, pin, tags,
//! tool overrides, visits, metadata, the mode setters and the pull-request and
//! issue links.
//!
//! Stage-B stub, owned by ORCH-THREAD. ORCH-CORE wrote this file so that the
//! slice's worker edits nothing shared: the module is declared, the routing
//! already points here, and every signature compiles. Until the worker fills
//! it in, it answers nothing and the existing lane keeps the behaviour it has.

use super::decider::DecideInput;
use super::plan::Decided;

/// The commands this slice decides, as `dispatch.rs` routes them.
///
/// Empty while the slice is a stub. `dispatch::command_path_ready` is the
/// union of the eight slices' lists, and the engine answers
/// `orchestration.dispatchCommand` only once that union covers every
/// command. So filling this in is the whole of this slice's wiring, and
/// nothing outside this file changes.
pub const OWNED_COMMANDS: &[&str] = &[];

/// `None` while the slice is a stub, which keeps the engine silent on
/// this command and leaves the existing lane answering it.
pub fn decide(_input: DecideInput<'_>) -> Option<Decided> {
    None
}
