//! One local application owner for a single bound ACP first turn. The owner
//! has no authority to start a process, reach a network, or attach another peer.

use crate::acp_provider_adapter::BoundLiteralSource;
use std::{cell::Cell, future::Future, sync::Arc, time::Duration};

use rusqlite::params;
use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout, timeout_at},
};

use super::{
    bound_acp_begin::BoundAcpBeginRequest,
    bound_acp_continuation_proof::{BoundAcpContinuationInput, require_bound_predecessor_terminal},
    bound_acp_dispatch::{dispatch_bound_acp_turn, dispatch_bound_acp_turn_with_enrollment},
    bound_acp_finalize::{BoundAcpFinalizePoll, BoundAcpFinalizer},
    bound_acp_native_history::{
        BoundAcpNativeHistory, BoundAcpNativeHistoryScope, BoundAcpNativeTurn,
        read_bound_acp_native_history,
    },
    bound_acp_original_bounded::{BoundAcpOriginalBounded, read_bound_acp_original_bounded},
    bound_acp_original_dispatch::OriginalDispatchScope,
    bound_acp_original_history::{
        BoundAcpOriginalHistory, BoundAcpOriginalTwoTurnPage, read_bound_acp_original_history,
    },
    bound_acp_owned_store::{
        BoundAcpOwnedStore, BoundAcpRetainedArtifact, SelectedRetiredArtifact,
    },
    bound_acp_project_wire::bound_project_command_id,
    bound_acp_route_status::{
        BoundAcpRouteStatus, OwnedBoundAcpRouteStatus, read_bound_acp_route_status,
    },
    bound_acp_second_owner::{BoundAcpSecondRunning, SecondGenesis, start_bound_acp_second_send},
    bound_acp_selected_retained_snapshot::SelectedRetiredProof,
    bound_acp_start::BoundAcpStart,
    bound_acp_stop_begin::{
        bare_original_thread_stop, begin_bound_acp_stop, begin_original_live_thread_stop,
        begin_original_thread_stop, read_original_thread_stop_sequence,
        require_original_live_thread_stop_surface, require_original_thread_stop_surface,
    },
    bound_acp_two_turn_history::{
        BoundAcpTwoTurnHistory, read_bound_acp_two_turn_history,
        read_bound_acp_two_turn_original_history,
    },
    command::ServerCommand,
    continuation_sqlite::ContinuationRequest,
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendRequest, read_exact_bound_send_receipt},
    ids::{
        CheckpointScopeId, CommandId, IdAllocator, MessageId, NodeId, RunAttemptId, RunId,
        ThreadId, Timestamp,
    },
    provider::{ModelSelection, ProviderAdapter, ProviderSession},
};
#[cfg(unix)]
use super::{
    bound_acp_original_projects::{
        BoundAcpOriginalProjectSnapshot, read_bound_acp_original_projects,
    },
    dormant_shell_snapshot::DormantShellStream,
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};

const MAILBOX_LIMIT: usize = 8;
const SEND_WORKER: &str = "bound-local-start";
const STOP_WORKER: &str = "bound-local-stop";
const POLL_PERIOD: Duration = Duration::from_millis(25);
const RUN_LIMIT: Duration = Duration::from_secs(120);
const STOP_LIMIT: Duration = Duration::from_secs(12);
const RETIRE_LIMIT: Duration = Duration::from_secs(2);
const MAX_STRING_BYTES: usize = 128 * 1024;

pub struct BoundAcpOwnerSend {
    pub command: ServerCommand,
    pub message: MessageId,
    pub run: RunId,
    pub attempt: RunAttemptId,
    pub root: NodeId,
    pub checkpoint_scope: CheckpointScopeId,
    pub model: ModelSelection,
}

impl BoundAcpOwnerSend {
    fn begin(&self) -> BoundAcpBeginRequest<'_> {
        BoundAcpBeginRequest {
            command: &self.command,
            message: &self.message,
            run: &self.run,
            attempt: &self.attempt,
            root: &self.root,
            checkpoint_scope: &self.checkpoint_scope,
            model: &self.model,
            worker_id: SEND_WORKER,
        }
    }

    fn status_request<'a>(
        &'a self,
        binding: &'a BoundAcpStart,
        at: &'a Timestamp,
    ) -> FirstSendRequest<'a> {
        FirstSendRequest {
            thread: binding.thread(),
            message: &self.message,
            target: FirstSendIds {
                run: &self.run,
                attempt: &self.attempt,
                root: &self.root,
                provider_thread: binding.provider_thread(),
                checkpoint_scope: &self.checkpoint_scope,
                instance: binding.instance(),
            },
            provider_template: binding.idle(),
            model: &self.model,
            accepted_at: at,
        }
    }
}

pub(crate) type OriginalReplayPage = (Vec<super::event::StoredEvent>, bool);

type Reply = oneshot::Sender<Stored<BoundAcpRouteStatus>>;

pub enum BoundAcpTwoTurnRead {
    Unavailable,
    Completed(Box<BoundAcpTwoTurnHistory>),
}

pub enum BoundAcpOriginalHistoryRead {
    One(BoundAcpOriginalHistory),
    Two(Box<BoundAcpOriginalTwoTurnPage>),
}

enum Request {
    Send(Box<BoundAcpOwnerSend>, Reply),
    OriginalDispatch {
        send: Box<BoundAcpOwnerSend>,
        client_request: Option<Box<ServerCommand>>,
        respond: oneshot::Sender<Stored<u64>>,
    },
    Stop(ServerCommand, Reply),
    OriginalStop(ServerCommand, oneshot::Sender<Stored<u64>>),
    OriginalActivePreview(
        ThreadId,
        Option<CommandId>,
        oneshot::Sender<Stored<Option<String>>>,
    ),
    OriginalReplay(ThreadId, u64, oneshot::Sender<Stored<OriginalReplayPage>>),
    Status(CommandId, Reply),
    History(CommandId, oneshot::Sender<Stored<BoundAcpNativeHistory>>),
    OriginalHistory(oneshot::Sender<Stored<BoundAcpOriginalHistoryRead>>),
    OriginalBounded(oneshot::Sender<Stored<BoundAcpOriginalBounded>>),
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    OriginalPristineBounded(oneshot::Sender<Stored<Value>>),
    #[cfg(unix)]
    OriginalProjects(oneshot::Sender<Stored<BoundAcpOriginalProjectSnapshot>>),
    #[cfg(unix)]
    OriginalLabels(
        super::original_thread_labels::ThreadLabels,
        Vec<String>,
        oneshot::Sender<Stored<Value>>,
    ),
    #[cfg(unix)]
    OriginalCompletedTurnItem(ThreadId, String, oneshot::Sender<Stored<Option<Value>>>),
    #[cfg(unix)]
    OriginalThreadFamily(ThreadId, oneshot::Sender<Stored<Option<Value>>>),
    #[cfg(unix)]
    OriginalCompletedShell(oneshot::Sender<Stored<Option<Value>>>),
    #[cfg(unix)]
    OriginalCompletedShellReplay {
        after_sequence: Option<u64>,
        http_snapshot_fallback: bool,
        request_completion_marker: bool,
        respond: oneshot::Sender<Stored<Option<DormantShellStream>>>,
    },
    #[cfg(unix)]
    OriginalCompletedFind(
        crate::services::orchestration::thread_find::Request,
        oneshot::Sender<Stored<Option<Value>>>,
    ),
    #[cfg(unix)]
    OriginalCompletedFindStream(
        crate::services::orchestration::thread_find::Request,
        oneshot::Sender<Stored<Option<OriginalFindFrames>>>,
    ),
    #[cfg(unix)]
    OriginalSearchCompleted(
        crate::services::orchestration::decode::SearchThreads,
        oneshot::Sender<Stored<Option<Value>>>,
    ),
    TwoTurnHistory(oneshot::Sender<Stored<BoundAcpTwoTurnRead>>),
    SecondEligible(oneshot::Sender<Stored<bool>>),
}

/// Finite original Find stream values, both from one verified owner revision.
#[cfg(unix)]
pub(crate) struct OriginalFindFrames {
    pub(crate) provisional: Option<Value>,
    pub(crate) final_value: Value,
}

/// Clone the mailbox capability for local callers only. Neither the handle
/// nor its IDs are an authentication mechanism for an HTTP or IPC endpoint.
#[derive(Clone)]
pub struct BoundAcpOwner {
    tx: mpsc::Sender<Request>,
    thread: ThreadId,
    ordered_commands: Option<(CommandId, CommandId)>,
    ordered_second_stop_command: Option<CommandId>,
    selected_natural_only: bool,
    selected_second_stoppable: bool,
    original_dispatch: Option<OriginalDispatchScope>,
    original_stop: Option<CommandId>,
    original_literal: bool,
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    project: super::ids::ProjectId,
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    generated_client_send: bool,
}

impl BoundAcpOwner {
    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub(super) fn ordered_commands(&self) -> Option<(&CommandId, &CommandId)> {
        self.ordered_commands
            .as_ref()
            .map(|(first, second)| (first, second))
    }

    pub(super) fn ordered_second_stop_command(&self) -> Option<&CommandId> {
        self.ordered_second_stop_command.as_ref()
    }

    pub(super) fn selected_natural_only(&self) -> bool {
        self.selected_natural_only
    }

    pub(super) fn selected_second_stoppable(&self) -> bool {
        self.selected_second_stoppable
    }

    pub async fn send(&self, send: BoundAcpOwnerSend) -> Stored<BoundAcpRouteStatus> {
        if self.original_dispatch.is_some()
            || !bounded(send.command.body())
            || !bounded(&send.model)
            || [
                &send.message.as_str(),
                &send.run.as_str(),
                &send.attempt.as_str(),
                &send.root.as_str(),
                &send.checkpoint_scope.as_str(),
            ]
            .iter()
            .any(|id| id.len() > 512)
        {
            return Err(refused());
        }
        self.submit(|respond| Request::Send(Box::new(send), respond))
            .await
    }

    /// One explicitly approved original message command on a sealed generated
    /// event-root owner. The caller must authenticate and check operate scope
    /// before exposing this capability. Success proves only durable intake.
    pub async fn dispatch_original_message(&self, command: ServerCommand) -> Stored<u64> {
        let scope = self.original_dispatch.as_ref().ok_or_else(refused)?;
        if !bounded(command.body()) {
            return Err(refused());
        }
        let send = scope.bind(command)?;
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalDispatch {
                send: Box::new(send),
                client_request: None,
                respond,
            })
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Trusted local generated-text host only. Keeping this on a consumed
    /// owner handle leaves ordinary signed handles with exact preissued IDs.
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) fn with_generated_client_send(
        mut self,
        project: &super::ids::ProjectId,
    ) -> Stored<Self> {
        let scope = self.original_dispatch.as_ref().ok_or_else(refused)?;
        if self.project != *project
            || !self.original_literal
            || self.original_stop.is_some()
            || self.ordered_commands.is_some()
            || !scope.supports_generated_client_send(project)
        {
            return Err(refused());
        }
        self.generated_client_send = true;
        Ok(self)
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) fn generated_client_send_enabled(&self) -> bool {
        self.generated_client_send
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) fn admits_generated_client_message(&self, command: &ServerCommand) -> bool {
        self.generated_client_send
            && bounded(command.body())
            && self.original_dispatch.as_ref().is_some_and(|scope| {
                scope
                    .bind_generated_client_message(&self.project, command.clone())
                    .is_ok()
            })
    }

    /// This is not an authorization check for the socket. The transport
    /// still authenticates before calling the privately provisioned owner.
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) async fn dispatch_generated_client_message(
        &self,
        command: ServerCommand,
    ) -> Stored<u64> {
        if !self.generated_client_send || !bounded(command.body()) {
            return Err(refused());
        }
        let scope = self.original_dispatch.as_ref().ok_or_else(refused)?;
        let send = scope.bind_generated_client_message(&self.project, command.clone())?;
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalDispatch {
                send: Box::new(send),
                client_request: Some(Box::new(command)),
                respond,
            })
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Read one ephemeral prefix from the explicitly scoped signed owner.
    /// The caller must authenticate the socket and authorize this exact thread.
    /// This is a point-in-time display hint, never a replayable transcript item.
    pub(crate) fn original_literal_enabled(&self) -> bool {
        self.original_literal
    }

    pub(crate) async fn original_replay(
        &self,
        thread: &ThreadId,
        after_sequence: u64,
    ) -> Stored<OriginalReplayPage> {
        if !self.original_literal || thread != &self.thread {
            return Err(refused());
        }
        let (reply, response) = oneshot::channel();
        self.tx
            .send(Request::OriginalReplay(
                thread.clone(),
                after_sequence,
                reply,
            ))
            .await
            .map_err(|_| unresolved())?;
        response.await.map_err(|_| unresolved())?
    }

    pub async fn original_active_preview(&self, thread: &ThreadId) -> Stored<Option<String>> {
        let scope = self.original_dispatch.as_ref().ok_or_else(refused)?;
        if thread != &self.thread {
            return Err(refused());
        }
        let (respond, response) = oneshot::channel();
        let command = Some(scope.command.clone());
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        let command = if self.generated_client_send {
            None
        } else {
            command
        };
        self.tx
            .try_send(Request::OriginalActivePreview(
                thread.clone(),
                command,
                respond,
            ))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Accept the exact preissued original thread Stop while this generated
    /// owner has one interruptible active root and no remaining work to hold.
    /// The returned cursor proves accepted intent, not provider settlement.
    pub async fn stop_original_thread(&self, command: ServerCommand) -> Stored<u64> {
        if self.original_stop.as_ref() != Some(command.command_id())
            || command.thread_id() != &self.thread
            || !bare_original_thread_stop(&command)
            || !bounded(command.body())
        {
            return Err(refused());
        }
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalStop(command, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    pub async fn stop(&self, command: ServerCommand) -> Stored<BoundAcpRouteStatus> {
        if self.original_stop.is_some()
            || self.selected_natural_only
            || (self.selected_second_stoppable
                && self.ordered_second_stop_command.as_ref() != Some(command.command_id()))
            || !bounded(command.body())
        {
            return Err(refused());
        }
        self.submit(|respond| Request::Stop(command, respond)).await
    }

    pub async fn status(&self, command: &CommandId) -> Stored<BoundAcpRouteStatus> {
        if command.as_str().len() > 512 {
            return Err(refused());
        }
        self.submit(|respond| Request::Status(command.clone(), respond))
            .await
    }

    pub async fn history(&self, command: &CommandId) -> Stored<BoundAcpNativeHistory> {
        if command.as_str().len() > 512 {
            return Err(refused());
        }
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::History(command.clone(), respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Read original-contract history for this owner's one or two proved Sends.
    /// No caller-supplied scope, cursor, or alternate command is accepted.
    pub async fn original_history(&self) -> Stored<BoundAcpOriginalHistoryRead> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalHistory(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Read one original-contract bounded snapshot for the retained Send,
    /// without accepting an alternate command, thread, or projection scope.
    pub async fn original_bounded(&self) -> Stored<BoundAcpOriginalBounded> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalBounded(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(crate) async fn original_generated_pristine_bounded(&self) -> Stored<Value> {
        if !self.generated_client_send_enabled() {
            return Err(refused());
        }
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalPristineBounded(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(unix)]
    pub(crate) async fn original_projects(&self) -> Stored<BoundAcpOriginalProjectSnapshot> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalProjects(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(unix)]
    pub(crate) async fn original_labels(
        &self,
        kind: super::original_thread_labels::ThreadLabels,
        ids: Vec<String>,
    ) -> Stored<Value> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalLabels(kind, ids, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(unix)]
    pub(crate) async fn original_completed_turn_item(
        &self,
        thread: ThreadId,
        item_id: String,
    ) -> Stored<Option<Value>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalCompletedTurnItem(thread, item_id, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(unix)]
    pub(crate) async fn original_thread_family(&self, thread: ThreadId) -> Stored<Option<Value>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalThreadFamily(thread, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Read the actual current shell for this completed local one-turn owner.
    /// An authenticated phased caller must still fence the session around this.
    #[cfg(unix)]
    pub(crate) async fn original_completed_shell(&self) -> Stored<Option<Value>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalCompletedShell(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Ask the same completed owner for bounded shell replay from its durable
    /// store. The authenticated caller still fences the session and timeout.
    #[cfg(unix)]
    pub(crate) async fn original_completed_shell_replay(
        &self,
        after_sequence: Option<u64>,
        http_snapshot_fallback: bool,
        request_completion_marker: bool,
    ) -> Stored<Option<DormantShellStream>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalCompletedShellReplay {
                after_sequence,
                http_snapshot_fallback,
                request_completion_marker,
                respond,
            })
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(unix)]
    pub(crate) async fn original_completed_find(
        &self,
        request: crate::services::orchestration::thread_find::Request,
    ) -> Stored<Option<Value>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalCompletedFind(request, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// Freeze Find against the retained completed turn in the current owner store.
    /// The transport remains responsible for the live authenticated session.
    #[cfg(unix)]
    pub(crate) async fn original_completed_find_stream(
        &self,
        request: crate::services::orchestration::thread_find::Request,
    ) -> Stored<Option<OriginalFindFrames>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalCompletedFindStream(request, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    #[cfg(unix)]
    pub(crate) async fn original_search_completed(
        &self,
        request: crate::services::orchestration::decode::SearchThreads,
    ) -> Stored<Option<Value>> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::OriginalSearchCompleted(request, respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    pub async fn two_turn_history(&self) -> Stored<BoundAcpTwoTurnRead> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::TwoTurnHistory(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    /// True is evidence that this owner may attempt its reserved second
    /// slot now. It is not a health check or a promise the peer will accept.
    pub async fn second_send_eligible(&self) -> Stored<bool> {
        let (respond, response) = oneshot::channel();
        self.tx
            .try_send(Request::SecondEligible(respond))
            .map_err(|_| refused())?;
        response.await.map_err(|_| unresolved())?
    }

    async fn submit(&self, make: impl FnOnce(Reply) -> Request) -> Stored<BoundAcpRouteStatus> {
        let (respond, response) = oneshot::channel();
        self.tx.try_send(make(respond)).map_err(|_| refused())?;
        // Dropping a response waiter does not cancel work already admitted.
        response.await.map_err(|_| unresolved())?
    }
}

/// The paired temporary Store/outbox and live peer are kept alive by the
/// returned future. Drive it on a Tokio LocalSet or join it directly; SQLite
/// is not Sync. No database transaction is kept across any provider await.
pub fn new_bound_acp_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    let (owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    Ok((owner, async move {
        let (owned, _, _, _) = run(owned, &binding, &adapter, live.as_ref(), rx, None, false).await;
        drop(live);
        drop(adapter);
        drop(owned);
    }))
}

struct TwoSlots {
    first: CommandId,
    second: CommandId,
    second_stop: Option<CommandId>,
    selected_natural_only: bool,
    selected_second_stoppable: bool,
    #[cfg(unix)]
    event_shell: Option<super::bound_acp_event_shell_reopen::EventShellGenesis>,
}

impl TwoSlots {
    fn selected(&self) -> bool {
        self.selected_natural_only || self.selected_second_stoppable
    }

    fn genesis<'a>(&'a self, owned: &'a BoundAcpOwnedStore) -> Stored<SecondGenesis<'a>> {
        if self.selected_natural_only {
            return owned
                .selected_enrollment()
                .map(SecondGenesis::Selected)
                .ok_or_else(refused);
        }
        if self.selected_second_stoppable {
            return owned
                .selected_enrollment()
                .map(SecondGenesis::SelectedStoppable)
                .ok_or_else(refused);
        }
        #[cfg(unix)]
        if let Some(witness) = &self.event_shell {
            return Ok(SecondGenesis::EventShell(witness));
        }
        Ok(SecondGenesis::native())
    }
}

/// Explicit private two-slot owner with immutable ordered command IDs and
/// one held peer. Never combine with retained or default application mode.
pub fn new_two_slot_bound_acp_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    first_command: CommandId,
    second_command: CommandId,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    new_two_slot_bound_acp_owner_inner(
        owned,
        binding,
        adapter,
        live,
        TwoSlots {
            first: first_command,
            second: second_command,
            second_stop: None,
            selected_natural_only: false,
            selected_second_stoppable: false,
            #[cfg(unix)]
            event_shell: None,
        },
    )
}

/// Separate opt-in synthetic owner with a distinct trusted internal command
/// for stopping only the exact second turn. The default two-slot owner
/// still refuses this operation.
pub(super) fn new_two_slot_stoppable_bound_acp_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    first_command: CommandId,
    second_command: CommandId,
    second_stop_command: CommandId,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    new_two_slot_bound_acp_owner_inner(
        owned,
        binding,
        adapter,
        live,
        TwoSlots {
            first: first_command,
            second: second_command,
            second_stop: Some(second_stop_command),
            selected_natural_only: false,
            selected_second_stoppable: false,
            #[cfg(unix)]
            event_shell: None,
        },
    )
}

#[cfg(unix)]
pub(super) fn new_generated_event_shell_two_slot_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    first: CommandId,
    second: CommandId,
    second_stop: Option<CommandId>,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    let witness = owned.capture_event_shell_genesis(&binding)?;
    new_two_slot_bound_acp_owner_inner(
        owned,
        binding,
        adapter,
        live,
        TwoSlots {
            first,
            second,
            second_stop,
            selected_natural_only: false,
            selected_second_stoppable: false,
            event_shell: Some(witness),
        },
    )
}

/// Only the one-use selected disposable app handoff may use this owner.
pub(super) fn new_selected_natural_two_slot_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    first: CommandId,
    second: CommandId,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    owned.selected_enrollment().ok_or_else(refused)?.verify(
        owned.store().connection(),
        &binding,
        None,
    )?;
    new_two_slot_bound_acp_owner_inner(
        owned,
        binding,
        adapter,
        live,
        TwoSlots {
            first,
            second,
            second_stop: None,
            selected_natural_only: true,
            selected_second_stoppable: false,
            #[cfg(unix)]
            event_shell: None,
        },
    )
}

/// Only the selected disposable handoff with a preissued second Stop uses this owner.
pub(super) fn new_selected_second_stoppable_two_slot_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    first: CommandId,
    second: CommandId,
    second_stop: CommandId,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    owned.selected_enrollment().ok_or_else(refused)?.verify(
        owned.store().connection(),
        &binding,
        None,
    )?;
    new_two_slot_bound_acp_owner_inner(
        owned,
        binding,
        adapter,
        live,
        TwoSlots {
            first,
            second,
            second_stop: Some(second_stop),
            selected_natural_only: false,
            selected_second_stoppable: true,
            #[cfg(unix)]
            event_shell: None,
        },
    )
}

fn new_two_slot_bound_acp_owner_inner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    slots: TwoSlots,
) -> Stored<(BoundAcpOwner, impl Future<Output = ()>)> {
    #[cfg(unix)]
    if slots.selected() && slots.event_shell.is_some() {
        return Err(refused());
    }
    if owned.retention_enrolled()
        || owned.selected_enrollment().is_some() != slots.selected()
        || (slots.selected_second_stoppable && slots.second_stop.is_none())
        || (slots.selected_natural_only && slots.second_stop.is_some())
        || slots.first == slots.second
        || bound_project_command_id(slots.first.as_str()).is_err()
        || bound_project_command_id(slots.second.as_str()).is_err()
        || slots.second_stop.as_ref().is_some_and(|stop| {
            stop == &slots.first
                || stop == &slots.second
                || bound_project_command_id(stop.as_str()).is_err()
        })
    {
        return Err(refused());
    }
    let (mut owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    owner.ordered_commands = Some((slots.first.clone(), slots.second.clone()));
    owner.ordered_second_stop_command = slots.second_stop.clone();
    owner.selected_natural_only = slots.selected_natural_only;
    owner.selected_second_stoppable = slots.selected_second_stoppable;
    Ok((owner, async move {
        let (owned, _, _, _) = run(
            owned,
            &binding,
            &adapter,
            live.as_ref(),
            rx,
            Some(slots),
            false,
        )
        .await;
        drop(live);
        drop(adapter);
        drop(owned);
    }))
}

/// Explicitly retire the privately enrolled artifact only after all mailbox
/// handles are gone, the exact Send is terminal (or never submitted), and the
/// local injected adapter/peer has gone away. This is not external process
/// supervision or permission to resume or replay the provider session.
pub(super) fn new_retained_bound_acp_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<BoundAcpRetainedArtifact>>,
)> {
    if !owned.retention_enrolled()
        || owned.selected_enrollment().is_some()
        || Arc::strong_count(&live) != 1
        || Arc::weak_count(&live) != 0
    {
        return Err(refused());
    }
    let (owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    Ok((owner, async move {
        let (owned, saved, _, _) =
            run(owned, &binding, &adapter, live.as_ref(), rx, None, false).await;
        let terminal = match saved {
            None => Ok(()),
            Some(send) => status(&owned, &binding, &send, None).and_then(|result| match result {
                BoundAcpRouteStatus::Completed { .. } | BoundAcpRouteStatus::Interrupted => Ok(()),
                _ => Err(unresolved()),
            }),
        };
        let ended = live.subscribe();
        drop(live);
        drop(adapter);
        // The receiver never owns a sender. The handle and local worker own
        // the senders, so neither can publish after Closed. This does not
        // attest to the lifecycle of an external peer supplied by the host.
        timeout(RETIRE_LIMIT, async {
            while !ended.is_closed() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .map_err(|_| unresolved())?;
        terminal?;
        owned.retire_clean()
    }))
}

/// Retire only a naturally completed selected one-Send owner. No
/// ordinary retained artifact or live transport survives this path.
pub(super) fn new_selected_retained_bound_acp_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<SelectedRetiredArtifact>>,
)> {
    if owned.selected_enrollment().is_none()
        || owned.retention_enrolled()
        || Arc::strong_count(&live) != 1
        || Arc::weak_count(&live) != 0
    {
        return Err(refused());
    }
    let (owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    Ok((owner, async move {
        let (owned, saved, completed_naturally, _) =
            run(owned, &binding, &adapter, live.as_ref(), rx, None, true).await;
        let candidate: Stored<SelectedRetiredProof> = (|| {
            let send = saved.ok_or_else(unresolved)?;
            if !completed_naturally
                || !matches!(
                    status(&owned, &binding, &send, None)?,
                    BoundAcpRouteStatus::Completed { .. }
                )
            {
                return Err(unresolved());
            }
            let accepted = first_accepted_at(owned.store().connection(), &binding, &send)?;
            Ok(SelectedRetiredProof::new(binding, *send, accepted))
        })();
        let ended = live.subscribe();
        drop(live);
        drop(adapter);
        timeout(RETIRE_LIMIT, async {
            while !ended.is_closed() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .map_err(|_| unresolved())?;
        owned.retire_selected(candidate?)
    }))
}

/// A distinct generated Event Shell retirement path. Preserve the actual
/// authored genesis and permit no writable continuation after actor shutdown.
#[cfg(unix)]
pub(super) fn new_event_shell_reopen_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    peer_eof: oneshot::Receiver<()>,
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript>>,
)> {
    new_event_shell_reopen_owner_inner(owned, binding, adapter, live, peer_eof, (None, None, None))
}

/// Opt in to the original dispatch intake on a verified generated dormant
/// root. No ordinary owner, socket route or selected native lane gets this
/// authority. The authenticated supervisor preissues the sole command ID.
#[cfg(unix)]
pub fn new_original_dispatch_event_shell_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    peer_eof: oneshot::Receiver<()>,
    approved: (CommandId, ModelSelection),
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript>>,
)> {
    let scope = OriginalDispatchScope::new(
        approved.0,
        binding.thread().clone(),
        binding.instance(),
        approved.1,
    )?;
    new_event_shell_reopen_owner_inner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (Some(scope), None, None),
    )
}

/// Opt in to exactly one bare original thread.stop in addition to the one
/// original Send. No default or HTTP capability is enabled here. A stopped
/// owner does not yet produce a natural-completion retirement artifact.
#[cfg(unix)]
pub fn new_original_dispatch_stoppable_event_shell_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    peer_eof: oneshot::Receiver<()>,
    approved: (CommandId, CommandId, ModelSelection),
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript>>,
)> {
    let (scope, stop) = original_stoppable_scope(&binding, approved)?;
    new_event_shell_reopen_owner_inner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (Some(scope), Some(stop), None),
    )
}

#[cfg(unix)]
fn original_stoppable_scope(
    binding: &BoundAcpStart,
    approved: (CommandId, CommandId, ModelSelection),
) -> Stored<(OriginalDispatchScope, CommandId)> {
    let (send, stop, model) = approved;
    let stop_id = stop.as_str();
    if send == stop
        || stop_id.is_empty()
        || stop_id.len() > 128
        || stop_id.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') != stop_id
        || stop_id.chars().any(char::is_control)
    {
        return Err(refused());
    }
    let scope =
        OriginalDispatchScope::new(send, binding.thread().clone(), binding.instance(), model)?;
    Ok((scope, stop))
}

/// Explicit interruption-only retirement. Existing natural reopen owners do
/// not mint this proof. The trusted in-process supervisor owns peer EOF and
/// sends it only after observing transport closure.
#[cfg(unix)]
pub fn new_original_dispatch_stopped_event_shell_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    peer_eof: oneshot::Receiver<()>,
    approved: (CommandId, CommandId, ModelSelection),
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<super::bound_acp_stopped_reopen_proof::StoppedReopenProof>>,
)> {
    let expected_send = approved.0.clone();
    let (scope, expected_stop) = original_stoppable_scope(&binding, approved)?;
    if owned.selected_enrollment().is_some()
        || owned.retention_enrolled()
        || Arc::strong_count(&live) != 1
        || Arc::weak_count(&live) != 0
    {
        return Err(refused());
    }
    let genesis = owned.capture_event_shell_genesis(&binding)?;
    let (mut owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    owner.original_dispatch = Some(scope);
    owner.original_stop = Some(expected_stop.clone());
    Ok((owner, async move {
        let (owned, saved, naturally_completed, stopped) =
            run(owned, &binding, &adapter, live.as_ref(), rx, None, true).await;
        let witness: Stored<_> = (|| {
            let send = saved.ok_or_else(unresolved)?;
            let stop = stopped.ok_or_else(unresolved)?;
            if naturally_completed
                || send.command.command_id() != &expected_send
                || stop.command_id() != &expected_stop
                || !matches!(
                    first_history(&owned, &binding, &send)?,
                    BoundAcpNativeHistory::Interrupted
                )
            {
                return Err(unresolved());
            }
            let accepted_at = first_accepted_at(owned.store().connection(), &binding, &send)?;
            Ok((send, stop, accepted_at))
        })();
        let ended = live.subscribe();
        drop(live);
        drop(adapter);
        timeout(RETIRE_LIMIT, async {
            while !ended.is_closed() {
                sleep(Duration::from_millis(5)).await;
            }
            peer_eof.await.map_err(|_| unresolved())
        })
        .await
        .map_err(|_| unresolved())??;
        let (send, stop, accepted_at) = witness?;
        owned.reopen_stopped_event_shell(genesis, &binding, &send, &accepted_at, &stop)
    }))
}

#[cfg(unix)]
pub(super) fn new_original_dispatch_literal_event_shell_owner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    peer_eof: oneshot::Receiver<()>,
    approved: (
        CommandId,
        ModelSelection,
        Option<CommandId>,
        BoundLiteralSource,
    ),
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript>>,
)> {
    let (command, model, stop, source) = approved;
    let (scope, stop) = if let Some(stop) = stop {
        let (scope, stop) = original_stoppable_scope(&binding, (command, stop, model))?;
        (scope, Some(stop))
    } else {
        (
            OriginalDispatchScope::new(
                command,
                binding.thread().clone(),
                binding.instance(),
                model,
            )?,
            None,
        )
    };
    new_event_shell_reopen_owner_inner(
        owned,
        binding,
        adapter,
        live,
        peer_eof,
        (Some(scope), stop, Some(source)),
    )
}

fn new_event_shell_reopen_owner_inner(
    owned: BoundAcpOwnedStore,
    binding: BoundAcpStart,
    adapter: AcpProviderAdapter,
    live: Arc<dyn ProviderSession>,
    peer_eof: oneshot::Receiver<()>,
    original: (
        Option<OriginalDispatchScope>,
        Option<CommandId>,
        Option<BoundLiteralSource>,
    ),
) -> Stored<(
    BoundAcpOwner,
    impl Future<Output = Stored<super::bound_acp_event_shell_reopen::EventShellReopenedTranscript>>,
)> {
    if owned.selected_enrollment().is_some()
        || owned.retention_enrolled()
        || Arc::strong_count(&live) != 1
        || Arc::weak_count(&live) != 0
    {
        return Err(refused());
    }
    let genesis = owned.capture_event_shell_genesis(&binding)?;
    let (mut owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    let (dispatch, stop, source) = original;
    owner.original_dispatch = dispatch;
    owner.original_stop = stop;
    owner.original_literal = source.is_some();
    Ok((owner, async move {
        let (owned, saved, naturally_completed, _) = run_inner(
            owned,
            &binding,
            &adapter,
            live.as_ref(),
            rx,
            None,
            (true, source.as_ref()),
        )
        .await;
        let witness: Stored<_> = (|| {
            let send = saved.ok_or_else(unresolved)?;
            if !naturally_completed
                || !matches!(
                    status(&owned, &binding, &send, None)?,
                    BoundAcpRouteStatus::Completed { .. }
                )
            {
                return Err(unresolved());
            }
            let accepted_at = first_accepted_at(owned.store().connection(), &binding, &send)?;
            let BoundAcpNativeHistory::Completed(before) = first_history(&owned, &binding, &send)?
            else {
                return Err(unresolved());
            };
            if before.ordinal != 1 || &before.command_id != send.command.command_id() {
                return Err(unresolved());
            }
            Ok((send, accepted_at, before))
        })();
        let ended = live.subscribe();
        drop(live);
        drop(adapter);
        // Adapter broadcast closure proves only local task release. The
        // separate trusted synthetic peer must also observe its own EOF.
        timeout(RETIRE_LIMIT, async {
            while !ended.is_closed() {
                sleep(Duration::from_millis(5)).await;
            }
            peer_eof.await.map_err(|_| unresolved())
        })
        .await
        .map_err(|_| unresolved())??;

        let (send, accepted_at, before) = witness?;
        let after = owned.reopen_event_shell(genesis, &binding, &send, &accepted_at)?;
        if &before != after.turn() {
            return Err(unresolved());
        }
        Ok(after)
    }))
}

fn owner_channel(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &dyn ProviderSession,
) -> Stored<(BoundAcpOwner, mpsc::Receiver<Request>)> {
    if owned.project() != binding.project()
        || owned.thread() != binding.thread()
        || owned.instance() != binding.instance()
        || owned.cwd().to_str() != Some(binding.cwd())
        || adapter.instance_id() != binding.instance()
        || adapter.driver() != "acp"
        || live.provider_session() != binding.ready()
    {
        return Err(refused());
    }
    let (tx, rx) = mpsc::channel(MAILBOX_LIMIT);
    let thread = binding.thread().clone();
    Ok((
        BoundAcpOwner {
            tx,
            thread,
            ordered_commands: None,
            ordered_second_stop_command: None,
            selected_natural_only: false,
            selected_second_stoppable: false,
            original_dispatch: None,
            original_stop: None,
            original_literal: false,
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            project: binding.project().clone(),
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            generated_client_send: false,
        },
        rx,
    ))
}

struct Active<'a> {
    pump: BoundAcpFinalizer<'a>,
    stopping: bool,
    deadline: Instant,
}

async fn run(
    owned: BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &dyn ProviderSession,
    rx: mpsc::Receiver<Request>,
    slots: Option<TwoSlots>,
    keep_terminal_for_retirement: bool,
) -> (
    BoundAcpOwnedStore,
    Option<Box<BoundAcpOwnerSend>>,
    bool,
    Option<ServerCommand>,
) {
    run_inner(
        owned,
        binding,
        adapter,
        live,
        rx,
        slots,
        (keep_terminal_for_retirement, None),
    )
    .await
}

async fn run_inner(
    owned: BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    adapter: &AcpProviderAdapter,
    live: &dyn ProviderSession,
    mut rx: mpsc::Receiver<Request>,
    slots: Option<TwoSlots>,
    (keep_terminal_for_retirement, source): (bool, Option<&BoundLiteralSource>),
) -> (
    BoundAcpOwnedStore,
    Option<Box<BoundAcpOwnerSend>>,
    bool,
    Option<ServerCommand>,
) {
    let mut saved: Option<Box<BoundAcpOwnerSend>> = None;
    let mut saved_client_request: Option<Box<ServerCommand>> = None;
    let mut saved_stop: Option<ServerCommand> = None;
    let mut second: Option<SecondSlot> = None;
    let mut active: Option<Active<'_>> = None;
    let mut naturally_completed = None;
    let mut ids = IdAllocator::random();
    let mut tick = interval(POLL_PERIOD);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        poll_first(
            &owned,
            &mut active,
            &mut naturally_completed,
            slots.is_some() || keep_terminal_for_retirement,
            &mut ids,
        );
        let next = tokio::select! {
            next = rx.recv() => next,
            _ = tick.tick(), if active.is_some() => continue,
        };
        match next {
            Some(Request::OriginalDispatch {
                send,
                client_request,
                respond,
            }) => {
                if slots.is_some()
                    || !keep_terminal_for_retirement
                    || owned.selected_enrollment().is_some()
                    || send.command.thread_id() != binding.thread()
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                if let Some(previous) = &saved {
                    let exact_client_retry =
                        saved_client_request.as_ref().map(|request| request.body())
                            == client_request.as_ref().map(|request| request.body());
                    let answer =
                        if exact_client_retry && previous.command.body() == send.command.body() {
                            original_dispatch_sequence(&owned, binding, previous)
                        } else {
                            Err(refused())
                        };
                    let _ = respond.send(answer);
                    continue;
                }

                if client_request.is_some()
                    && (respond.is_closed()
                        || !fresh_client_send_ids(owned.store().connection(), &send)
                            .unwrap_or(false))
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }

                // Consume the one authorized attempt, even if the delivery
                // outcome is uncertain. An RPC retry can read the receipt,
                // never reenter delivery or claim an abandoned Start.
                saved = Some(send);
                saved_client_request = client_request;
                let send = saved
                    .as_deref()
                    .expect("original dispatch admitted candidate");
                if let Ok(pump) = dispatch_bound_acp_turn(
                    owned.store(),
                    owned.outbox(),
                    binding,
                    adapter,
                    live,
                    send.begin(),
                    &mut ids,
                )
                .await
                .and_then(|running| match source {
                    Some(source) => BoundAcpFinalizer::new_with_live_assistant(running, source),
                    None => BoundAcpFinalizer::new(running),
                }) {
                    active = Some(Active {
                        pump,
                        stopping: false,
                        deadline: Instant::now() + RUN_LIMIT,
                    });
                }
                let _ = respond.send(original_dispatch_sequence(&owned, binding, send));
            }
            Some(Request::Send(send, respond)) => {
                if send.command.thread_id() != binding.thread() {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                if let Some(slots) = &slots
                    && send.command.command_id() == &slots.second
                {
                    let (Some(first), Some(completed), None) = (
                        saved.as_deref(),
                        naturally_completed.as_ref(),
                        second.as_ref(),
                    ) else {
                        let _ = respond.send(Err(refused()));
                        continue;
                    };
                    if !eligible(&owned, binding, first, completed, &slots.second).unwrap_or(false)
                    {
                        let _ = respond.send(Err(refused()));
                        continue;
                    }
                    let Ok(genesis) = slots.genesis(&owned) else {
                        let _ = respond.send(Err(refused()));
                        continue;
                    };
                    let mut held = SecondSlot {
                        send,
                        accepted_at: canonical_now(),
                        admitted: false,
                        outcome: SecondOutcome::Unconfirmed,
                    };
                    // The attempt is now consumed irrevocably in this owner;
                    // a missing HTTP response cannot authorize a repeat.
                    (held.admitted, held.outcome) = drive_second(
                        &owned,
                        adapter,
                        SecondAdmission {
                            completed,
                            first,
                            held: &held,
                            genesis,
                        },
                        slots.second_stop.as_ref(),
                        &mut rx,
                        &mut ids,
                        respond,
                    )
                    .await;
                    second = Some(held);
                    continue;
                }
                if saved.is_some()
                    || slots
                        .as_ref()
                        .is_some_and(|ids| send.command.command_id() != &ids.first)
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                // Keep the exact request even after a failed admission: this
                // owner never authorizes another Send or automatic repair.
                saved = Some(send);
                let Some(send) = &saved else { unreachable!() };
                let dispatched = if let Some(enrollment) = owned.selected_enrollment() {
                    dispatch_bound_acp_turn_with_enrollment(
                        owned.store(),
                        owned.outbox(),
                        binding,
                        adapter,
                        live,
                        send.begin(),
                        (&mut ids, Some(enrollment)),
                    )
                    .await
                } else {
                    dispatch_bound_acp_turn(
                        owned.store(),
                        owned.outbox(),
                        binding,
                        adapter,
                        live,
                        send.begin(),
                        &mut ids,
                    )
                    .await
                };
                match dispatched.and_then(BoundAcpFinalizer::new) {
                    Ok(pump) => {
                        active = Some(Active {
                            pump,
                            stopping: false,
                            deadline: Instant::now() + RUN_LIMIT,
                        });
                        let _ = respond.send(status(&owned, binding, send, active.as_mut()));
                    }
                    Err(error) => {
                        let _ = respond.send(Err(error));
                    }
                }
            }
            Some(Request::OriginalReplay(thread, after, respond)) => {
                let result = if source.is_some()
                    && slots.is_none()
                    && &thread == binding.thread()
                    && keep_terminal_for_retirement
                {
                    super::bound_acp_live_replay::read_owned_thread_replay(&owned, after)
                        .map(|page| (page.rows, page.caught_up))
                } else {
                    Err(refused())
                };
                let _ = respond.send(result);
            }
            Some(Request::OriginalActivePreview(thread, command, respond)) => {
                if slots.is_some()
                    || !keep_terminal_for_retirement
                    || owned.selected_enrollment().is_some()
                    || &thread != binding.thread()
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                // A terminal event already received must beat a preview read,
                // even if it arrived while the mailbox was waiting.
                poll_first(
                    &owned,
                    &mut active,
                    &mut naturally_completed,
                    true,
                    &mut ids,
                );
                let answer = match (saved.as_deref(), active.as_mut()) {
                    (Some(send), Some(current))
                        if command
                            .as_ref()
                            .map_or(saved_client_request.is_some(), |id| {
                                send.command.command_id() == id
                            })
                            && !current.stopping
                            && saved_stop.is_none() =>
                    {
                        match status(&owned, binding, send, Some(current)) {
                            Ok(BoundAcpRouteStatus::Running { prefix }) => Ok(prefix),
                            Ok(_) => Ok(None),
                            Err(error) => Err(error),
                        }
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(answer);
            }
            Some(Request::OriginalStop(command, respond)) => {
                let Some(send) = saved
                    .as_ref()
                    .filter(|_| slots.is_none() && keep_terminal_for_retirement)
                else {
                    let _ = respond.send(Err(refused()));
                    continue;
                };
                if let Some(previous) = &saved_stop {
                    let sequence = if previous.body() == command.body() {
                        read_original_thread_stop_sequence(
                            owned.store(),
                            binding,
                            previous,
                            &send.run,
                            &send.attempt,
                            &send.root,
                        )
                    } else {
                        Err(refused())
                    };
                    let _ = respond.send(sequence);
                    continue;
                }
                // If the natural terminal or any other loss of the active
                // root won, this constrained subset cannot issue Stop.
                poll_first(
                    &owned,
                    &mut active,
                    &mut naturally_completed,
                    true,
                    &mut ids,
                );
                let Some(current) = active.as_mut() else {
                    let _ = respond.send(Err(refused()));
                    continue;
                };
                let preflight = match current.pump.live_witness() {
                    Some(witness) => require_original_live_thread_stop_surface(
                        owned.store(),
                        binding,
                        current.pump.running().stop_route(),
                        witness,
                    ),
                    None => require_original_thread_stop_surface(
                        owned.store(),
                        binding,
                        current.pump.running().stop_route(),
                    ),
                };
                if current.stopping
                    || preflight.is_err()
                    || current.pump.mark_original_stopping().is_err()
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                current.stopping = true;
                saved_stop = Some(command);
                let stop = saved_stop.as_ref().expect("exact original Stop intent");
                let result = timeout(STOP_LIMIT, async {
                    let route = current.pump.running().stop_route();
                    let prepared = match current.pump.live_witness() {
                        Some(witness) => {
                            begin_original_live_thread_stop(
                                owned.store(),
                                owned.outbox(),
                                binding,
                                route,
                                adapter,
                                live,
                                stop,
                                STOP_WORKER,
                                &mut ids,
                                witness,
                            )
                            .await?
                        }
                        None => {
                            begin_original_thread_stop(
                                owned.store(),
                                owned.outbox(),
                                binding,
                                route,
                                adapter,
                                live,
                                stop,
                                STOP_WORKER,
                                &mut ids,
                            )
                            .await?
                        }
                    };
                    prepared.dispatch().await.map_err(|_| unresolved())
                })
                .await;
                let confirmed = match result {
                    Ok(Ok(proof)) => current.pump.confirm_stop(proof, canonical_now()).is_ok(),
                    _ => false,
                };
                if confirmed {
                    current.deadline = Instant::now() + STOP_LIMIT;
                } else {
                    current.pump.abandon();
                    active = None;
                }
                // Return original durable intent even if the independently
                // checked wire ACK/terminal is absent. A failed proof never
                // invokes another cancel, even on a caller retry.
                let _ = respond.send(read_original_thread_stop_sequence(
                    owned.store(),
                    binding,
                    stop,
                    &send.run,
                    &send.attempt,
                    &send.root,
                ));
            }
            Some(Request::Stop(command, respond)) => {
                if slots.as_ref().is_some_and(TwoSlots::selected) {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                // A preissued second-stop command can never fall through to
                // the first-run authority, even if relabeled with its run ID.
                if slots.as_ref().and_then(|slots| slots.second_stop.as_ref())
                    == Some(command.command_id())
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                let (Some(current), Some(send)) = (&mut active, &saved) else {
                    let _ = respond.send(Err(refused()));
                    continue;
                };
                if current.stopping
                    || command.type_tag() != "run.interrupt"
                    || command.thread_id() != binding.thread()
                    || command.id_field::<RunId>("runId").as_ref().ok() != Some(&send.run)
                    || !matches!(command.opt_bool_field("holdQueue"), Ok(None | Some(false)))
                    || !command.opt_str_field("reason").is_ok_and(|reason| {
                        reason.is_none_or(|text| {
                            text.len() <= 64 * 1024
                                && !text
                                    .chars()
                                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
                        })
                    })
                {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                // Poll again after dequeuing: the natural outcome may have
                // landed while the mailbox was waiting for an event.
                if poll_first(
                    &owned,
                    &mut active,
                    &mut naturally_completed,
                    slots.is_some() || keep_terminal_for_retirement,
                    &mut ids,
                ) {
                    let _ = respond.send(status(&owned, binding, send, None));
                    continue;
                }
                let Some(current) = &mut active else {
                    unreachable!()
                };
                if current.pump.mark_stopping().is_err() {
                    // A suffix is already in progress. Do not send Stop or
                    // discard the original terminal stream.
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                current.stopping = true;
                let stopped = timeout(STOP_LIMIT, async {
                    begin_bound_acp_stop(
                        owned.store(),
                        owned.outbox(),
                        binding,
                        current.pump.running().stop_route(),
                        adapter,
                        live,
                        &command,
                        STOP_WORKER,
                        &mut ids,
                    )
                    .await?
                    .dispatch()
                    .await
                    .map_err(|_| unresolved())
                })
                .await;
                let result = match stopped {
                    Ok(Ok(proof)) => current.pump.confirm_stop(proof, canonical_now()),
                    _ => Err(unresolved()),
                };
                if result.is_ok() {
                    current.deadline = Instant::now() + STOP_LIMIT;
                    let _ = respond.send(status(&owned, binding, send, Some(current)));
                } else {
                    current.pump.abandon();
                    active = None;
                    let _ = respond.send(result.map(|_| BoundAcpRouteStatus::Unconfirmed));
                }
            }
            Some(Request::Status(id, respond)) => {
                let answer = if let Some(held) = second
                    .as_ref()
                    .filter(|held| held.send.command.command_id() == &id)
                {
                    if held.outcome == SecondOutcome::Unconfirmed {
                        Ok(BoundAcpRouteStatus::Unconfirmed)
                    } else {
                        second_history(
                            &owned,
                            binding,
                            saved.as_deref(),
                            naturally_completed.as_ref(),
                            held,
                        )
                        .map(second_status)
                    }
                } else {
                    match &saved {
                        Some(send) if send.command.command_id() == &id => {
                            status(&owned, binding, send, active.as_mut())
                        }
                        _ => Ok(BoundAcpRouteStatus::Unknown),
                    }
                };
                let _ = respond.send(answer);
            }
            Some(Request::History(id, respond)) => {
                let answer = if let Some(held) = second
                    .as_ref()
                    .filter(|held| held.send.command.command_id() == &id)
                {
                    second_history(
                        &owned,
                        binding,
                        saved.as_deref(),
                        naturally_completed.as_ref(),
                        held,
                    )
                } else {
                    match &saved {
                        Some(send) if send.command.command_id() == &id => {
                            read_bound_acp_native_history(
                                owned.store(),
                                BoundAcpNativeHistoryScope {
                                    project: binding.project(),
                                    thread: binding.thread(),
                                    command: &id,
                                },
                                binding,
                                &send.command,
                                send.status_request(binding, &canonical_now()),
                            )
                        }
                        _ => Ok(BoundAcpNativeHistory::Absent),
                    }
                };
                let _ = respond.send(answer);
            }
            Some(Request::OriginalHistory(respond)) => {
                if owned.selected_enrollment().is_some() {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                if let Some(held) = &second {
                    let answer = match (saved.as_deref(), naturally_completed.as_ref()) {
                        (Some(first), Some(completed))
                            if held.outcome == SecondOutcome::Completed =>
                        {
                            read_pair(
                                &owned,
                                binding,
                                first,
                                completed,
                                held,
                                read_bound_acp_two_turn_original_history,
                            )
                            .map(|page| BoundAcpOriginalHistoryRead::Two(Box::new(page)))
                        }
                        _ => Err(refused()),
                    };
                    let _ = respond.send(answer);
                    continue;
                }
                let answer = match &saved {
                    Some(send) => read_bound_acp_original_history(
                        owned.store(),
                        BoundAcpNativeHistoryScope {
                            project: binding.project(),
                            thread: binding.thread(),
                            command: send.command.command_id(),
                        },
                        binding,
                        &send.command,
                        send.status_request(binding, &canonical_now()),
                    ),
                    None => Ok(BoundAcpOriginalHistory::Absent),
                };
                let _ = respond.send(answer.map(BoundAcpOriginalHistoryRead::One));
            }
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            Some(Request::OriginalPristineBounded(respond)) => {
                let answer = if !respond.is_closed()
                    && saved.is_none()
                    && saved_client_request.is_none()
                    && saved_stop.is_none()
                    && active.is_none()
                    && second.is_none()
                    && slots.is_none()
                    && keep_terminal_for_retirement
                    && source.is_some()
                    && owned.selected_enrollment().is_none()
                {
                    owned.read_pristine_event_shell_bounded(binding)
                } else {
                    Err(refused())
                };
                let _ = respond.send(answer);
            }
            Some(Request::OriginalBounded(respond)) => {
                if owned.selected_enrollment().is_some() {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                if second.is_some() {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                let answer = match &saved {
                    Some(send) => read_bound_acp_original_bounded(
                        owned.store(),
                        BoundAcpNativeHistoryScope {
                            project: binding.project(),
                            thread: binding.thread(),
                            command: send.command.command_id(),
                        },
                        binding,
                        &send.command,
                        send.status_request(binding, &canonical_now()),
                    ),
                    None => Ok(BoundAcpOriginalBounded::Absent),
                };
                let _ = respond.send(answer);
            }
            #[cfg(unix)]
            Some(Request::OriginalProjects(respond)) => {
                let answer = if owned.selected_enrollment().is_none() {
                    read_bound_acp_original_projects(&owned)
                } else {
                    Err(refused())
                };
                let _ = respond.send(answer);
            }
            #[cfg(unix)]
            Some(Request::OriginalLabels(kind, ids, respond)) => {
                let answer = if owned.selected_enrollment().is_none() {
                    kind.read(
                        owned.store().connection(),
                        owned.project(),
                        owned.thread(),
                        &ids,
                    )
                } else {
                    Err(refused())
                };
                let _ = respond.send(answer);
            }
            #[cfg(unix)]
            Some(Request::OriginalCompletedTurnItem(thread, item_id, respond)) => {
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::read_completed_turn_item(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                            &thread,
                            &item_id,
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            #[cfg(unix)]
            Some(Request::OriginalThreadFamily(thread, respond)) => {
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::read_completed_thread_family(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                            &thread,
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            #[cfg(unix)]
            Some(Request::OriginalCompletedShell(respond)) => {
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::read_completed_shell(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            #[cfg(unix)]
            Some(Request::OriginalCompletedShellReplay {
                after_sequence,
                http_snapshot_fallback,
                request_completion_marker,
                respond,
            }) => {
                if respond.is_closed() {
                    continue;
                }
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::read_completed_shell_replay(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                            after_sequence,
                            http_snapshot_fallback,
                            request_completion_marker,
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            #[cfg(unix)]
            Some(Request::OriginalCompletedFind(request, respond)) => {
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::find_completed_thread(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                            &request,
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            #[cfg(unix)]
            Some(Request::OriginalCompletedFindStream(request, respond)) => {
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::stream_find_completed_thread(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                            &request,
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            #[cfg(unix)]
            Some(Request::OriginalSearchCompleted(request, respond)) => {
                let result = match saved.as_deref() {
                    Some(send) if owned.selected_enrollment().is_none() && second.is_none() => {
                        super::bound_acp_original_shell::search_completed_threads(
                            &owned,
                            binding,
                            &send.command,
                            send.status_request(binding, &canonical_now()),
                            &request,
                        )
                    }
                    _ => Ok(None),
                };
                let _ = respond.send(result);
            }
            Some(Request::TwoTurnHistory(respond)) => {
                let answer = match (
                    saved.as_deref(),
                    naturally_completed.as_ref(),
                    second.as_ref(),
                ) {
                    (Some(first), Some(completed), Some(held))
                        if held.outcome == SecondOutcome::Completed =>
                    {
                        pair(&owned, binding, first, completed, held)
                            .map(|pair| BoundAcpTwoTurnRead::Completed(Box::new(pair)))
                    }
                    _ => Ok(BoundAcpTwoTurnRead::Unavailable),
                };
                let _ = respond.send(answer);
            }
            Some(Request::SecondEligible(respond)) => {
                let answer = match (
                    &slots,
                    saved.as_deref(),
                    naturally_completed.as_ref(),
                    second.as_ref(),
                ) {
                    (Some(slots), Some(first), Some(completed), None) => {
                        eligible(&owned, binding, first, completed, &slots.second)
                    }
                    _ => Ok(false),
                };
                let _ = respond.send(answer);
            }
            None => {
                if active.is_none() {
                    break;
                }
                // No new callers remain; continue observing this already
                // admitted turn until its exact terminal result or deadline.
                tick.tick().await;
            }
        }
    }
    let completed_naturally = naturally_completed.is_some();
    drop(naturally_completed);
    (owned, saved, completed_naturally, saved_stop)
}

struct SecondSlot {
    send: Box<BoundAcpOwnerSend>,
    accepted_at: Timestamp,
    admitted: bool,
    outcome: SecondOutcome,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SecondOutcome {
    Unconfirmed,
    Completed,
    Interrupted,
}

#[derive(Clone, Copy)]
enum SecondObservation<'a> {
    Unconfirmed,
    Running(Option<&'a str>),
    Stopping,
}

struct SecondAdmission<'a> {
    first: &'a BoundAcpOwnerSend,
    completed: &'a BoundAcpFinalizer<'a>,
    held: &'a SecondSlot,
    genesis: SecondGenesis<'a>,
}

impl<'a> SecondAdmission<'a> {
    fn input(
        &self,
        binding: &'a BoundAcpStart,
        first_at: &'a Timestamp,
    ) -> BoundAcpContinuationInput<'a> {
        let held = self.held;
        let next = &held.send;
        BoundAcpContinuationInput {
            binding,
            live: self.completed.running().live(),
            first_command: &self.first.command,
            first: self.first.status_request(binding, first_at),
            second_command: &next.command,
            second: ContinuationRequest {
                project: binding.project(),
                thread: binding.thread(),
                message: &next.message,
                target: FirstSendIds {
                    run: &next.run,
                    attempt: &next.attempt,
                    root: &next.root,
                    provider_thread: binding.provider_thread(),
                    checkpoint_scope: &next.checkpoint_scope,
                    instance: binding.instance(),
                },
                prior_run: &self.first.run,
                prior_ordinal: 1,
                model: &next.model,
                accepted_at: &held.accepted_at,
            },
        }
    }
}

fn poll_first<'a>(
    owned: &BoundAcpOwnedStore,
    active: &mut Option<Active<'a>>,
    completed: &mut Option<BoundAcpFinalizer<'a>>,
    keep_natural: bool,
    ids: &mut IdAllocator,
) -> bool {
    let Some(current) = active.as_mut() else {
        return false;
    };
    let natural = if Instant::now() < current.deadline {
        match current.pump.poll(owned.store(), ids) {
            Ok(BoundAcpFinalizePoll::Pending) => return false,
            Ok(BoundAcpFinalizePoll::Completed(_)) => !current.stopping,
            Ok(BoundAcpFinalizePoll::Interrupted(_)) | Err(_) => false,
        }
    } else {
        false
    };
    let mut pump = active.take().expect("active first pump").pump;
    if keep_natural && natural {
        *completed = Some(pump);
    } else {
        pump.abandon();
    }
    true
}

async fn drive_second(
    owned: &BoundAcpOwnedStore,
    adapter: &AcpProviderAdapter,
    launch: SecondAdmission<'_>,
    second_stop: Option<&CommandId>,
    inbox: &mut mpsc::Receiver<Request>,
    ids: &mut IdAllocator,
    respond: Reply,
) -> (bool, SecondOutcome) {
    let first = launch.first;
    let command = launch.held.send.command.command_id();
    let binding = launch.completed.running().binding();
    let predecessor = launch.completed.running();
    let Ok(first_at) = first_accepted_at(owned.store().connection(), binding, first) else {
        let _ = respond.send(Err(unresolved()));
        return (false, SecondOutcome::Unconfirmed);
    };
    let input = launch.input(binding, &first_at);
    let mut admission_reply = Some(respond);
    let start = {
        let operation = start_bound_acp_second_send(
            owned.store(),
            owned.outbox(),
            adapter,
            predecessor,
            (&input, launch.genesis),
            ids,
            || {
                if let Some(respond) = admission_reply.take() {
                    let _ = respond.send(Ok(BoundAcpRouteStatus::Unconfirmed));
                }
            },
        );
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                result = &mut operation => break result,
                request = inbox.recv() => match request {
                    Some(request) => {
                        answer_second_in_progress(
                            owned, binding, first, command, SecondObservation::Unconfirmed, request,
                        );
                    }
                    None => break operation.await,
                },
            }
        }
    };
    let admitted = admission_reply.is_none();
    if let Some(respond) = admission_reply {
        let _ = respond.send(Err(unresolved()));
    }
    let Ok(mut running) = start else {
        return (admitted, SecondOutcome::Unconfirmed);
    };

    // Keep the real ordinal-two receiver under the exclusive owner. Pending
    // startup remains unconfirmed and only this durable local Running
    // witness can supply active status or authorize an opted-in Stop.
    let mut tick = interval(POLL_PERIOD);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut receive = true;
    loop {
        match running.poll(owned.store(), ids) {
            Ok(true) => return (admitted, SecondOutcome::Completed),
            Ok(false) => {}
            Err(_) => return (admitted, SecondOutcome::Unconfirmed),
        }
        tokio::select! {
            biased;
            _ = tick.tick() => {}
            request = inbox.recv(), if receive => match request {
                Some(Request::Stop(stop, respond))
                    if second_stop.is_some_and(|expected| {
                        matches_second_stop(&stop, expected, &launch.held.send, binding)
                    }) =>
                {
                    // The natural suffix may have arrived while the request
                    // waited in the mailbox. A complete buffered reply wins;
                    // a partial suffix does not authorize Stop either.
                    match running.poll(owned.store(), ids) {
                        Ok(true) => {
                            let completed = pair(owned, binding, first, launch.completed, launch.held)
                                .map(|history| {
                                    let [_, turn] = history.turns;
                                    BoundAcpRouteStatus::Completed {
                                        reply: turn.reply,
                                        completed_at: turn.completed_at,
                                    }
                                });
                            let _ = respond.send(completed);
                            return (admitted, SecondOutcome::Completed);
                        }
                        Ok(false) if running.is_running() => {
                            let result = drive_second_stop(
                                owned, adapter, &launch, &mut running, inbox, ids, (stop, respond),
                            ).await;
                            return (admitted, result);
                        }
                        Ok(false) => {
                            let _ = respond.send(Err(refused()));
                        }
                        Err(_) => {
                            let _ = respond.send(Ok(BoundAcpRouteStatus::Unconfirmed));
                            return (admitted, SecondOutcome::Unconfirmed);
                        }
                    }
                }
                Some(request) => {
                    let observed = if running.is_running() {
                        SecondObservation::Running(running.selected_preview_prefix())
                    } else {
                        SecondObservation::Unconfirmed
                    };
                    answer_second_in_progress(owned, binding, first, command, observed, request);
                }
                // No new callers remain, but already admitted work still
                // drains through its own exact terminal or existing deadline.
                None => receive = false,
            },
        }
    }
}

fn matches_second_stop(
    stop: &ServerCommand,
    expected: &CommandId,
    send: &BoundAcpOwnerSend,
    binding: &BoundAcpStart,
) -> bool {
    stop.command_id() == expected
        && stop.thread_id() == binding.thread()
        && stop.type_tag() == "run.interrupt"
        && stop.id_field::<RunId>("runId").as_ref().ok() == Some(&send.run)
        && matches!(stop.opt_bool_field("holdQueue"), Ok(None | Some(false)))
        && matches!(stop.opt_str_field("reason"), Ok(None))
}

/// Once Stop starts, the same actor alone keeps the subscription and does
/// not permit another Stop or Send, even if delivery or settlement fails.
async fn drive_second_stop(
    owned: &BoundAcpOwnedStore,
    adapter: &AcpProviderAdapter,
    launch: &SecondAdmission<'_>,
    running: &mut BoundAcpSecondRunning<'_>,
    inbox: &mut mpsc::Receiver<Request>,
    ids: &mut IdAllocator,
    (command, respond): (ServerCommand, Reply),
) -> SecondOutcome {
    let binding = launch.completed.running().binding();
    let send_id = launch.held.send.command.command_id();
    let staged = Cell::new(false);
    let mut stop_reply = Some(respond);
    let stopped = {
        let deadline = (Instant::now() + STOP_LIMIT).min(running.deadline());
        let operation = timeout_at(
            deadline,
            running.stop(
                owned.store(),
                owned.outbox(),
                adapter,
                &command,
                ids,
                || {
                    staged.set(true);
                    if let Some(respond) = stop_reply.take() {
                        let _ = respond.send(Ok(BoundAcpRouteStatus::Stopping));
                    }
                },
            ),
        );
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                result = &mut operation => break matches!(result, Ok(Ok(()))),
                request = inbox.recv() => match request {
                    Some(request) => {
                        let observed = if staged.get() {
                            SecondObservation::Stopping
                        } else {
                            SecondObservation::Unconfirmed
                        };
                        answer_second_in_progress(
                            owned, binding, launch.first, send_id, observed, request,
                        );
                    }
                    None => break matches!(operation.await, Ok(Ok(()))),
                },
            }
        }
    };
    if let Some(respond) = stop_reply {
        let _ = respond.send(Ok(BoundAcpRouteStatus::Unconfirmed));
    }
    if stopped {
        SecondOutcome::Interrupted
    } else {
        SecondOutcome::Unconfirmed
    }
}

fn answer_second_in_progress(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
    command: &CommandId,
    observation: SecondObservation<'_>,
    request: Request,
) {
    match request {
        Request::Status(id, respond) => {
            let result = if &id == command {
                Ok(match observation {
                    SecondObservation::Unconfirmed => BoundAcpRouteStatus::Unconfirmed,
                    SecondObservation::Running(prefix) => BoundAcpRouteStatus::Running {
                        prefix: prefix.map(str::to_owned),
                    },
                    SecondObservation::Stopping => BoundAcpRouteStatus::Stopping,
                })
            } else if &id == first.command.command_id() {
                status(owned, binding, first, None)
            } else {
                Ok(BoundAcpRouteStatus::Unknown)
            };
            let _ = respond.send(result);
        }
        Request::History(id, respond) => {
            let result = if &id == command {
                Ok(BoundAcpNativeHistory::Pending)
            } else if &id == first.command.command_id() {
                first_history(owned, binding, first)
            } else {
                Ok(BoundAcpNativeHistory::Absent)
            };
            let _ = respond.send(result);
        }
        Request::TwoTurnHistory(respond) => {
            let _ = respond.send(Ok(BoundAcpTwoTurnRead::Unavailable));
        }
        Request::SecondEligible(respond) => {
            let _ = respond.send(Ok(false));
        }
        Request::Send(_, respond) | Request::Stop(_, respond) => {
            let _ = respond.send(Err(refused()));
        }
        Request::OriginalDispatch { respond, .. } => {
            let _ = respond.send(Err(refused()));
        }
        Request::OriginalStop(_, respond) => {
            let _ = respond.send(Err(refused()));
        }
        Request::OriginalReplay(_, _, respond) => {
            let _ = respond.send(Err(refused()));
        }
        Request::OriginalActivePreview(_, _, respond) => {
            let _ = respond.send(Err(refused()));
        }
        Request::OriginalHistory(respond) => {
            let _ = respond.send(Err(refused()));
        }
        #[cfg(unix)]
        Request::OriginalProjects(respond) => {
            let _ = respond.send(Err(refused()));
        }
        #[cfg(unix)]
        Request::OriginalLabels(_, _, respond) => {
            let _ = respond.send(Err(refused()));
        }
        #[cfg(unix)]
        Request::OriginalCompletedTurnItem(_, _, respond) => {
            let _ = respond.send(Ok(None));
        }
        #[cfg(unix)]
        Request::OriginalThreadFamily(_, respond) => {
            let _ = respond.send(Ok(None));
        }
        #[cfg(unix)]
        Request::OriginalCompletedShell(respond) => {
            // A second turn is in progress; no completed-only snapshot.
            let _ = respond.send(Ok(None));
        }
        #[cfg(unix)]
        Request::OriginalCompletedShellReplay { respond, .. } => {
            let _ = respond.send(Ok(None));
        }
        #[cfg(unix)]
        Request::OriginalCompletedFindStream(_, respond) => {
            let _ = respond.send(Ok(None));
        }
        #[cfg(unix)]
        Request::OriginalCompletedFind(_, respond)
        | Request::OriginalSearchCompleted(_, respond) => {
            let _ = respond.send(Ok(None));
        }
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        Request::OriginalPristineBounded(respond) => {
            let _ = respond.send(Err(refused()));
        }
        Request::OriginalBounded(respond) => {
            let _ = respond.send(Err(refused()));
        }
    }
}

fn eligible(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
    completed: &BoundAcpFinalizer<'_>,
    second: &CommandId,
) -> Stored<bool> {
    let store = owned.store();
    let held = completed.running();
    if held.command_id() != first.command.command_id() {
        return Ok(false);
    }
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| refused())?;
    let at = first_accepted_at(&tx, binding, first)?;
    let finished = require_bound_predecessor_terminal(
        store,
        &tx,
        binding,
        &first.command,
        &first.status_request(binding, &at),
        held.live(),
    )?;
    if let Some(selection) = owned.selected_enrollment() {
        selection.verify_completed_scope_in(&tx, binding, &finished)?;
    }
    let checkpoint = format!("effect:checkpoint.capture:{}", first.run);
    let start = format!(
        "effect:{}:provider-turn.start:{}",
        first.command.command_id(),
        first.run
    );
    let still_open: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads
             WHERE thread_id=?1 AND provider_thread_id=?2 AND provider_session_id=?3
               AND provider_instance_id=?4 AND driver='acp' AND status='idle'
               AND first_run_ordinal=1 AND last_run_ordinal=1 AND owner_node_id IS NULL
               AND updated_at=?5)
         AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE effect_id=?6 AND command_id=?7 AND thread_id=?1 AND effect_type='checkpoint.capture'
               AND status='pending' AND attempt_count=0 AND lease_owner IS NULL AND lease_expires_at IS NULL
               AND completed_at IS NULL AND last_error IS NULL AND created_at=?5 AND updated_at=?5
               AND available_at=?5 AND payload_json=?8)
         AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
              WHERE effect_id=?9 AND command_id=?10 AND thread_id=?1 AND effect_type='provider-turn.start'
                AND status='succeeded' AND attempt_count=1 AND lease_owner IS NULL AND lease_expires_at IS NULL
                AND completed_at=updated_at AND last_error IS NULL AND payload_json=?11)
         AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
             AND effect_id<>?6 AND status IN ('pending','running'))
         AND NOT EXISTS(SELECT 1 FROM orchestration_command_receipts WHERE command_id=?12
             UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE command_id=?12
             UNION ALL SELECT 1 FROM orchestration_events WHERE command_id=?12
             UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE command_id=?12
             UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1)
         AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 LIMIT 2))=1
         AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1 LIMIT 2))=1",
        params![binding.thread().as_str(),binding.provider_thread().as_str(),binding.session().as_str(),
            binding.instance().as_str(),finished,checkpoint,format!("command:{checkpoint}"),
            serde_json::json!({"type":"checkpoint.capture","runId":first.run,"scopeId":first.checkpoint_scope}).to_string(),
            start,first.command.command_id().as_str(),
            serde_json::json!({"type":"provider-turn.start","runId":first.run}).to_string(),
            second.as_str()],
        |row| row.get(0),
    ).map_err(|_| refused())?;
    tx.commit().map_err(|_| refused())?;
    Ok(still_open)
}

/// Runs inside the serialized bound owner, before recording the sole attempt.
/// An attacker-supplied ID can never borrow another receipt or journal row.
fn fresh_client_send_ids(
    connection: &rusqlite::Connection,
    send: &BoundAcpOwnerSend,
) -> Stored<bool> {
    Ok(connection.query_row(
        "SELECT NOT EXISTS(
           SELECT 1 FROM orchestration_command_receipts WHERE command_id IN (?1,?2)
           UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE command_id IN (?1,?2)
           UNION ALL SELECT 1 FROM orchestration_events WHERE command_id IN (?1,?2)
           UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE message_id IN (?1,?2)
        )",
        params![send.command.command_id().as_str(), send.message.as_str()],
        |row| row.get(0),
    )?)
}

fn original_dispatch_sequence(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    send: &BoundAcpOwnerSend,
) -> Stored<u64> {
    let store = owned.store();
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| refused())?;
    let accepted = first_accepted_at(&tx, binding, send)?;
    let sequence = read_exact_bound_send_receipt(
        store,
        binding,
        &send.command,
        send.status_request(binding, &accepted),
    )?;
    tx.commit().map_err(|_| refused())?;
    Ok(sequence)
}

fn first_accepted_at(
    connection: &rusqlite::Connection,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
) -> Stored<Timestamp> {
    let raw: String = connection
        .query_row(
            "SELECT accepted_at FROM orchestration_command_receipts
         WHERE command_id=?1 AND aggregate_kind='thread' AND aggregate_id=?2
           AND command_type='message.dispatch' AND status='accepted' AND error IS NULL
           AND result_sequence>0 AND typeof(accepted_at)='text' AND octet_length(accepted_at)=24",
            params![
                first.command.command_id().as_str(),
                binding.thread().as_str()
            ],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    if !raw
        .parse::<jiff::Timestamp>()
        .is_ok_and(|time| time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == raw)
    {
        return Err(refused());
    }
    Ok(Timestamp::new(raw))
}

fn first_history(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
) -> Stored<BoundAcpNativeHistory> {
    read_bound_acp_native_history(
        owned.store(),
        BoundAcpNativeHistoryScope {
            project: binding.project(),
            thread: binding.thread(),
            command: first.command.command_id(),
        },
        binding,
        &first.command,
        first.status_request(binding, &canonical_now()),
    )
}

fn pair(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
    completed: &BoundAcpFinalizer<'_>,
    held: &SecondSlot,
) -> Stored<BoundAcpTwoTurnHistory> {
    let pair = read_pair(
        owned,
        binding,
        first,
        completed,
        held,
        read_bound_acp_two_turn_history,
    )?;
    if let Some(selection) = owned.selected_enrollment() {
        selection.verify_completed_scope_in(
            owned.store().connection(),
            binding,
            &pair.turns[1].completed_at,
        )?;
    }
    Ok(pair)
}

fn read_pair<T>(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
    completed: &BoundAcpFinalizer<'_>,
    held: &SecondSlot,
    read: impl FnOnce(&Store, &BoundAcpContinuationInput<'_>) -> Stored<T>,
) -> Stored<T> {
    let launch = SecondAdmission {
        first,
        completed,
        held,
        genesis: SecondGenesis::native(),
    };
    let first_at = first_accepted_at(owned.store().connection(), binding, first)?;
    read(owned.store(), &launch.input(binding, &first_at))
}

fn second_history(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: Option<&BoundAcpOwnerSend>,
    completed: Option<&BoundAcpFinalizer<'_>>,
    held: &SecondSlot,
) -> Stored<BoundAcpNativeHistory> {
    if !held.admitted {
        return Err(unresolved());
    }
    match held.outcome {
        SecondOutcome::Unconfirmed => return Ok(BoundAcpNativeHistory::Pending),
        SecondOutcome::Interrupted => return Ok(BoundAcpNativeHistory::Interrupted),
        SecondOutcome::Completed => {}
    }
    let [_, second] = pair(
        owned,
        binding,
        first.ok_or_else(refused)?,
        completed.ok_or_else(refused)?,
        held,
    )?
    .turns;
    Ok(BoundAcpNativeHistory::Completed(BoundAcpNativeTurn {
        ordinal: second.ordinal,
        command_id: second.command_id,
        text: second.text,
        reply: second.reply,
        completed_at: second.completed_at,
    }))
}

fn second_status(history: BoundAcpNativeHistory) -> BoundAcpRouteStatus {
    match history {
        BoundAcpNativeHistory::Completed(turn) => BoundAcpRouteStatus::Completed {
            reply: turn.reply,
            completed_at: turn.completed_at,
        },
        BoundAcpNativeHistory::Interrupted => BoundAcpRouteStatus::Interrupted,
        BoundAcpNativeHistory::Absent | BoundAcpNativeHistory::Pending => {
            BoundAcpRouteStatus::Unconfirmed
        }
    }
}

fn status(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    send: &BoundAcpOwnerSend,
    active: Option<&mut Active<'_>>,
) -> Stored<BoundAcpRouteStatus> {
    // Export only the transient display hint, never an uncommitted reply.
    let evidence = active.map(|active| {
        let prefix = active.pump.preview_prefix().map(str::to_owned);
        (active, prefix)
    });
    let live = evidence
        .as_ref()
        .map(|(active, prefix)| OwnedBoundAcpRouteStatus {
            route: active.pump.running().stop_route(),
            command: active.pump.running().command_id(),
            stopping: active.stopping,
            prefix: prefix.as_deref(),
        });
    read_bound_acp_route_status(
        owned.store(),
        binding,
        &send.command,
        send.status_request(binding, &canonical_now()),
        live,
    )
}

fn bounded(map: &serde_json::Map<String, Value>) -> bool {
    fn value_ok(value: &Value, depth: u8, bytes: &mut usize, nodes: &mut usize) -> bool {
        if depth > 12 || *nodes == 0 {
            return false;
        }
        *nodes -= 1;
        match value {
            Value::String(text) => charge(bytes, text.len()),
            Value::Object(object) => map_ok(object, depth + 1, bytes, nodes),
            Value::Array(values) => values
                .iter()
                .all(|value| value_ok(value, depth + 1, bytes, nodes)),
            _ => true,
        }
    }
    fn charge(left: &mut usize, n: usize) -> bool {
        match left.checked_sub(n) {
            Some(rest) => {
                *left = rest;
                true
            }
            None => false,
        }
    }
    fn map_ok(
        map: &serde_json::Map<String, Value>,
        depth: u8,
        bytes: &mut usize,
        nodes: &mut usize,
    ) -> bool {
        map.iter()
            .all(|(key, value)| charge(bytes, key.len()) && value_ok(value, depth, bytes, nodes))
    }
    let mut bytes = MAX_STRING_BYTES;
    let mut nodes = 1024;
    map_ok(map, 0, &mut bytes, &mut nodes)
}

fn canonical_now() -> Timestamp {
    Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    )
}

fn refused() -> StoreError {
    StoreError("bound ACP owner refused request".into())
}
fn unresolved() -> StoreError {
    StoreError("bound ACP owner outcome is unresolved; do not retry".into())
}
