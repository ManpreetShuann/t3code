//! The decider seam: what every Stage-B command slice is handed, and what it
//! must return.
//!
//! A decider is pure. It gets the aggregate, the command, the clock reading and
//! an [`IdAllocator`]; it returns a [`Plan`] or a [`Rejection`]. No I/O, no
//! `Instant::now`, no `Uuid::new_v4`. That is what lets nine Stage-B workers
//! build in parallel and what lets each slice's test pin a full event sequence
//! for a seeded aggregate, which is the plan's own mitigation for risk 1.
//!
//! `tasks/RUST-ORCH-PLAN.md` section 1.4 sketched a `Decider` trait. A trait
//! buys nothing here: nothing stores a decider, nothing swaps one at runtime,
//! and `dispatch.rs` names each slice's function directly. A free function per
//! slice with this signature is the whole contract.

use super::command::ServerCommand;
use super::errors::RuntimeMode;
use super::ids::{IdAllocator, Timestamp};
use super::plan::Decided;
use super::state::ThreadState;

/// What the caller already knows about the policy the command runs under.
///
/// `RuntimePolicy.ts` and `DispatchModeLimit.ts`. The dispatch path reads these
/// once, under the thread's lock, and hands them down, so a decider never has
/// to look anything up.
#[derive(Clone, Default, Debug)]
pub struct RuntimePolicy {
    /// `maxRuntimeMode`: the most privileged mode this caller may set. `None`
    /// allows every mode (`isRuntimeModeAbove`).
    pub max_runtime_mode: Option<RuntimeMode>,
    /// The organization name the ceiling refusal quotes.
    pub organization: String,
    /// `DispatchModeLimit`: the mode this connection's own dispatches are
    /// capped at, which the original rechecks under the lock.
    pub dispatch_mode_limit: Option<RuntimeMode>,
    /// The scopes the connection holds, for the commands that need
    /// `providers:manage` on top of `orchestration:operate`
    /// (`auth/RpcAuthorization.ts` line 303).
    pub granted_scopes: Vec<String>,
    /// `ServerSettings.threadGroupsEnabled`: a thread created while the
    /// setting is off starts ungrouped.
    pub thread_groups_enabled: bool,
    /// The provider instance registry, for the commands that change a
    /// thread's provider (`providerAdapters.get` and `getMetadata`). Loaded
    /// only for those commands.
    pub provider_instances: crate::services::provider_instances::ProviderInstances,
    /// The thread's project's `workspaceRoot`, which `RuntimePolicy.resolve`
    /// gives a run's checkout when the thread has no worktree. `None` when the
    /// project is gone. Loaded only for `message.dispatch`.
    pub project_workspace_root: Option<String>,
    /// `thread.fork` and `thread.merge_back` key on their target thread but
    /// decide against their `sourceThreadId`'s aggregate too. Loaded, under
    /// the locks the original takes, only for those two commands, and for
    /// `thread.created.record`, which reads its `targetThreadId`'s.
    pub fork_source: Option<ThreadState>,
    /// `ProjectStoreV2.get` for the projects `thread.pull-request.sync` and
    /// `thread.project.adopt-folder` read. `get` leaves deleted projects
    /// out, so a missing or deleted project has no row.
    pub projects: Vec<ProjectRow>,
    /// `eventSink.latestSequence({ threadId })`, read under the thread's lock
    /// for `thread.pull-request.sync` only.
    pub thread_sequence: Option<u64>,
    /// `serverSettings.getSettings`, which a queued start reads to see that its
    /// provider instance is still enabled for the project. Loaded only for the
    /// commands that start a queued run.
    pub server_settings: Option<serde_json::Map<String, serde_json::Value>>,
    /// The queue drain that runs before a send has run and left nothing the
    /// send must wait for, so `message.dispatch` need not refuse a queue it
    /// could not start. Set by `execute`, never by a caller.
    pub queue_drain_settled: bool,
    /// Current ACP session and provider thread for the target app thread.
    pub acp_sessions: Vec<(String, String)>,
}

/// The fields of a `ProjectStoreV2` row a decider reads.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProjectRow {
    pub id: String,
    pub workspace_root: String,
    pub archived: bool,
}

impl RuntimePolicy {
    pub fn has_scope(&self, scope: &str) -> bool {
        self.granted_scopes.iter().any(|granted| granted == scope)
    }
}

/// Everything a decider reads.
pub struct DecideInput<'a> {
    pub state: &'a ThreadState,
    pub command: &'a ServerCommand,
    pub now: Timestamp,
    pub ids: &'a mut IdAllocator,
    pub policy: &'a RuntimePolicy,
}

impl DecideInput<'_> {
    /// A fresh event base for this command's thread at this command's time,
    /// which nearly every arm starts from.
    pub fn base(&mut self) -> super::event::EventBase {
        let id = self.ids.next_event_id();
        super::event::EventBase::server(id, self.command.thread_id().clone(), self.now.clone())
    }
}

/// The signature every Stage-B command slice exposes.
///
/// `None` means "not this slice's command", which is how `dispatch.rs` keeps
/// returning the existing behaviour for a command no slice implements yet.
pub type Decide = fn(DecideInput<'_>) -> Option<Decided>;
