//! The one place a command's `type` chooses a decider.
//!
//! Stage A of `tasks/RUST-ORCH-PLAN.md` exists so that no Stage-B worker ever
//! edits a shared file. This is the file that would otherwise be shared: nine
//! slices, one `match`. So the match is written once, here, with every one of
//! the 80 commands already routed to the slice that owns it, and every slice
//! already present as a compiling stub. A Stage-B worker fills in its own
//! `decide_*.rs` and touches nothing else. The plan says as much: telling nine
//! workers to be careful with one `dispatch.rs` is an instruction, and
//! instructions are not concurrency control.
//!
//! [`ROUTING`] is a table rather than 80 `match` arms, and
//! `tests/orch_core.rs` asserts it covers `command::catalog()` exactly. A
//! command added to the contracts therefore fails a test that names it, rather
//! than falling through to a default arm.
//!
//! Every slice returns `None` while it is a stub, and [`decide`] passes that
//! `None` up, so `orch_engine::dispatch` answers nothing and the existing lane
//! keeps handling the command. That is what keeps the server's behaviour and
//! the existing test suite unchanged while the engine is being built.
//!
//! Where the plan's Stage-B section does not name a command, it is routed to
//! the slice that owns its neighbours. `tasks/RUST-SWARM-ORCH-CORE.md` lists
//! those 14 commands, so the plan can be corrected rather than guessed from
//! this table.

use super::decider::DecideInput;
use super::plan::Decided;
use super::{
    checkpoint, decide_message, decide_run, decide_thread, delegate, fork, guest, handoff,
};

/// Which Stage-B slice owns a command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slice {
    /// ORCH-THREAD
    DecideThread,
    /// ORCH-MESSAGE
    DecideMessage,
    /// ORCH-RUN
    DecideRun,
    /// ORCH-CHECKPOINT
    Checkpoint,
    /// ORCH-HANDOFF
    Handoff,
    /// ORCH-DELEGATE
    Delegate,
    /// ORCH-DELEGATE, in its own file
    Fork,
    /// ORCH-DELEGATE, in its own file
    Guest,
}

/// Every command, and the slice that decides it.
pub const ROUTING: &[(&str, Slice)] = &[
    // DecideThread
    ("thread.active.reorder", Slice::DecideThread),
    ("thread.archive", Slice::DecideThread),
    ("thread.auto-settle", Slice::DecideThread),
    ("thread.auto-settle.set", Slice::DecideThread),
    ("thread.delete", Slice::DecideThread),
    ("thread.group.set", Slice::DecideThread),
    ("thread.interaction-mode.set", Slice::DecideThread),
    ("thread.issue.link", Slice::DecideThread),
    ("thread.issue.unlink", Slice::DecideThread),
    ("thread.link-origin.adopt", Slice::DecideThread),
    ("thread.mark-unread", Slice::DecideThread),
    ("thread.metadata.update", Slice::DecideThread),
    ("thread.model-selection.set", Slice::DecideThread),
    ("thread.pin", Slice::DecideThread),
    ("thread.pin.reorder", Slice::DecideThread),
    ("thread.project.adopt-folder", Slice::DecideThread),
    ("thread.pull-request-link.sync", Slice::DecideThread),
    (
        "thread.pull-request-watch.checks-reopen",
        Slice::DecideThread,
    ),
    ("thread.pull-request-watch.sync", Slice::DecideThread),
    ("thread.pull-request.link", Slice::DecideThread),
    ("thread.pull-request.sync", Slice::DecideThread),
    ("thread.pull-request.unlink", Slice::DecideThread),
    ("thread.pull-request.watch", Slice::DecideThread),
    ("thread.runtime-mode.set", Slice::DecideThread),
    ("thread.settle", Slice::DecideThread),
    ("thread.snooze", Slice::DecideThread),
    ("thread.tag.set", Slice::DecideThread),
    ("thread.title.regeneration.complete", Slice::DecideThread),
    ("thread.tool-overrides.set", Slice::DecideThread),
    ("thread.unarchive", Slice::DecideThread),
    ("thread.unpin", Slice::DecideThread),
    ("thread.unsettle", Slice::DecideThread),
    ("thread.unsnooze", Slice::DecideThread),
    ("thread.visit", Slice::DecideThread),
    ("thread.workspace.move", Slice::DecideThread),
    // DecideMessage
    ("message.dispatch", Slice::DecideMessage),
    ("notification.delivery.accept", Slice::DecideMessage),
    ("prepared-run.fail", Slice::DecideMessage),
    ("prepared-run.progress", Slice::DecideMessage),
    ("prepared-run.release", Slice::DecideMessage),
    ("prepared-run.retry", Slice::DecideMessage),
    ("queue.resume", Slice::DecideMessage),
    ("queued-message.promote-to-steer", Slice::DecideMessage),
    ("queued-run.cancel", Slice::DecideMessage),
    ("queued-run.edit", Slice::DecideMessage),
    ("queued-run.reorder", Slice::DecideMessage),
    ("queued-run.start", Slice::DecideMessage),
    ("runtime-request.delivery.fail", Slice::DecideMessage),
    ("runtime-request.respond", Slice::DecideMessage),
    ("thread.create", Slice::DecideMessage),
    ("thread.user-input.dismiss", Slice::DecideMessage),
    // DecideRun
    ("run.interrupt", Slice::DecideRun),
    ("run.output.submit", Slice::DecideRun),
    ("subagent.stop", Slice::DecideRun),
    ("thread.background-work.settle", Slice::DecideRun),
    ("thread.interrupt.unresponsive", Slice::DecideRun),
    ("thread.stop", Slice::DecideRun),
    // Checkpoint
    ("checkpoint.rollback", Slice::Checkpoint),
    ("checkpoint.rollback.fail", Slice::Checkpoint),
    // Handoff
    ("provider-session.detach", Slice::Handoff),
    ("provider.switch", Slice::Handoff),
    ("thread.handoff.update", Slice::Handoff),
    // Delegate
    (
        "delegated_task.completion-delivery.acknowledge",
        Slice::Delegate,
    ),
    (
        "delegated_task.completion-delivery.dispose",
        Slice::Delegate,
    ),
    ("delegated_task.remote.complete", Slice::Delegate),
    ("delegated_task.remote.request", Slice::Delegate),
    ("delegated_task.remote.start", Slice::Delegate),
    ("delegated_task.remote.stop", Slice::Delegate),
    ("delegated_task.request", Slice::Delegate),
    ("delegated_task.wake-policy", Slice::Delegate),
    ("feedback_request.record", Slice::Delegate),
    ("handoff_request.record", Slice::Delegate),
    ("link_request.record", Slice::Delegate),
    ("secret_request.record", Slice::Delegate),
    ("thread.created.record", Slice::Delegate),
    // Fork
    ("thread.fork", Slice::Fork),
    ("thread.merge_back", Slice::Fork),
    // Guest
    ("thread.guest-message.dismiss", Slice::Guest),
    ("thread.guest-message.submit", Slice::Guest),
    ("thread.guest-share.close", Slice::Guest),
    ("thread.guest-share.open", Slice::Guest),
    ("thread.guest-share.redeem", Slice::Guest),
];

/// The slice that owns `tag`, or `None` for a `type` the contracts do not
/// declare. A declared command always has a row: the test proves it.
pub fn owner(tag: &str) -> Option<Slice> {
    ROUTING
        .iter()
        .find(|(command, _)| *command == tag)
        .map(|(_, slice)| *slice)
}

/// Whether every command in [`ROUTING`] has a decider behind it.
///
/// Each command slice declares its own `OWNED_COMMANDS`, empty while it is a
/// stub. This is the union, and `orch_engine::owns` reads it to decide whether
/// the engine may answer `orchestration.dispatchCommand` at all. The point is
/// that the answer flips on by itself once the last slice lands: no worker has
/// to edit a shared flag, and a half-built engine never claims the tag and
/// then fails to answer part of it.
pub fn command_path_ready() -> bool {
    const CLAIMED: &[&[&str]] = &[
        decide_thread::OWNED_COMMANDS,
        decide_message::OWNED_COMMANDS,
        decide_run::OWNED_COMMANDS,
        checkpoint::OWNED_COMMANDS,
        handoff::OWNED_COMMANDS,
        delegate::OWNED_COMMANDS,
        fork::OWNED_COMMANDS,
        guest::OWNED_COMMANDS,
    ];
    ROUTING
        .iter()
        .all(|(tag, _)| CLAIMED.iter().any(|claimed| claimed.contains(tag)))
}

/// Decides one command.
///
/// `None` means no slice carries this command out yet, which the caller turns
/// back into "the engine does not answer this", never into a refusal: a
/// refusal would change the server's behaviour before the engine can replace
/// it.
pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    match owner(input.command.type_tag())? {
        Slice::DecideThread => decide_thread::decide(input),
        Slice::DecideMessage => decide_message::decide(input),
        Slice::DecideRun => decide_run::decide(input),
        Slice::Checkpoint => checkpoint::decide(input),
        Slice::Handoff => handoff::decide(input),
        Slice::Delegate => delegate::decide(input),
        Slice::Fork => fork::decide(input),
        Slice::Guest => guest::decide(input),
    }
}
