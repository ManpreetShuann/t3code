//! One local application owner for a single bound ACP first turn. The owner
//! has no authority to start a process, reach a network, or attach another peer.

use std::{future::Future, sync::Arc, time::Duration};

use rusqlite::params;
use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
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
    bound_acp_original_history::{BoundAcpOriginalHistory, read_bound_acp_original_history},
    bound_acp_owned_store::{
        BoundAcpOwnedStore, BoundAcpRetainedArtifact, SelectedRetiredArtifact,
    },
    bound_acp_project_wire::bound_project_command_id,
    bound_acp_route_status::{
        BoundAcpRouteStatus, OwnedBoundAcpRouteStatus, read_bound_acp_route_status,
    },
    bound_acp_second_owner::start_bound_acp_second_send,
    bound_acp_selected_retained_snapshot::SelectedRetiredProof,
    bound_acp_start::BoundAcpStart,
    bound_acp_stop_begin::begin_bound_acp_stop,
    bound_acp_two_turn_history::{BoundAcpTwoTurnHistory, read_bound_acp_two_turn_history},
    command::ServerCommand,
    continuation_sqlite::ContinuationRequest,
    first_send::FirstSendIds,
    first_send_sqlite::FirstSendRequest,
    ids::{
        CheckpointScopeId, CommandId, IdAllocator, MessageId, NodeId, RunAttemptId, RunId,
        ThreadId, Timestamp,
    },
    provider::{ModelSelection, ProviderAdapter, ProviderSession},
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{StoreError, Stored},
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

type Reply = oneshot::Sender<Stored<BoundAcpRouteStatus>>;

pub enum BoundAcpTwoTurnRead {
    Unavailable,
    Completed(Box<BoundAcpTwoTurnHistory>),
}

enum Request {
    Send(Box<BoundAcpOwnerSend>, Reply),
    Stop(ServerCommand, Reply),
    Status(CommandId, Reply),
    History(CommandId, oneshot::Sender<Stored<BoundAcpNativeHistory>>),
    OriginalHistory(oneshot::Sender<Stored<BoundAcpOriginalHistory>>),
    OriginalBounded(oneshot::Sender<Stored<BoundAcpOriginalBounded>>),
    TwoTurnHistory(oneshot::Sender<Stored<BoundAcpTwoTurnRead>>),
    SecondEligible(oneshot::Sender<Stored<bool>>),
}

/// Clone the mailbox capability for local callers only. Neither the handle
/// nor its IDs are an authentication mechanism for an HTTP or IPC endpoint.
#[derive(Clone)]
pub struct BoundAcpOwner {
    tx: mpsc::Sender<Request>,
    thread: ThreadId,
    ordered_commands: Option<(CommandId, CommandId)>,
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

    pub async fn send(&self, send: BoundAcpOwnerSend) -> Stored<BoundAcpRouteStatus> {
        if !bounded(send.command.body())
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

    pub async fn stop(&self, command: ServerCommand) -> Stored<BoundAcpRouteStatus> {
        if !bounded(command.body()) {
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

    /// Read original-contract history for this owner's one retained send.
    /// No caller-supplied scope, cursor, or alternate command is accepted.
    pub async fn original_history(&self) -> Stored<BoundAcpOriginalHistory> {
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
        let (owned, _, _) = run(owned, &binding, &adapter, live.as_ref(), rx, None, false).await;
        drop(live);
        drop(adapter);
        drop(owned);
    }))
}

struct TwoSlots {
    first: CommandId,
    second: CommandId,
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
    if owned.retention_enrolled()
        || owned.selected_enrollment().is_some()
        || first_command == second_command
        || bound_project_command_id(first_command.as_str()).is_err()
        || bound_project_command_id(second_command.as_str()).is_err()
    {
        return Err(refused());
    }
    let (mut owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    owner.ordered_commands = Some((first_command.clone(), second_command.clone()));
    let slots = TwoSlots {
        first: first_command,
        second: second_command,
    };
    Ok((owner, async move {
        let (owned, _, _) = run(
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
        let (owned, saved, _) =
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
        let (owned, saved, completed_naturally) =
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
    mut rx: mpsc::Receiver<Request>,
    slots: Option<TwoSlots>,
    keep_terminal_for_retirement: bool,
) -> (BoundAcpOwnedStore, Option<Box<BoundAcpOwnerSend>>, bool) {
    let mut saved: Option<Box<BoundAcpOwnerSend>> = None;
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
                    let mut held = SecondSlot {
                        send,
                        accepted_at: canonical_now(),
                        admitted: false,
                        settled: false,
                    };
                    // The attempt is now consumed irrevocably in this owner;
                    // a missing HTTP response cannot authorize a repeat.
                    (held.admitted, held.settled) = drive_second(
                        &owned,
                        adapter,
                        SecondAdmission {
                            completed,
                            first,
                            held: &held,
                        },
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
            Some(Request::Stop(command, respond)) => {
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
                    if !held.settled {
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
                if second.is_some() {
                    let _ = respond.send(Err(refused()));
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
            Some(Request::TwoTurnHistory(respond)) => {
                let answer = match (
                    saved.as_deref(),
                    naturally_completed.as_ref(),
                    second.as_ref(),
                ) {
                    (Some(first), Some(completed), Some(held)) if held.settled => {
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
    (owned, saved, completed_naturally)
}

struct SecondSlot {
    send: Box<BoundAcpOwnerSend>,
    accepted_at: Timestamp,
    admitted: bool,
    settled: bool,
}

struct SecondAdmission<'a> {
    first: &'a BoundAcpOwnerSend,
    completed: &'a BoundAcpFinalizer<'a>,
    held: &'a SecondSlot,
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
    inbox: &mut mpsc::Receiver<Request>,
    ids: &mut IdAllocator,
    respond: Reply,
) -> (bool, bool) {
    let first = launch.first;
    let command = launch.held.send.command.command_id();
    let binding = launch.completed.running().binding();
    let predecessor = launch.completed.running();
    let Ok(first_at) = first_accepted_at(owned.store().connection(), binding, first) else {
        let _ = respond.send(Err(unresolved()));
        return (false, false);
    };
    let input = launch.input(binding, &first_at);
    let mut admission_reply = Some(respond);
    let start = {
        let operation = start_bound_acp_second_send(
            owned.store(),
            owned.outbox(),
            adapter,
            predecessor,
            &input,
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
                        answer_second_in_progress(owned, binding, first, command, false, request);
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
        return (admitted, false);
    };

    // Keep the real ordinal-two receiver under the exclusive owner. Pending
    // startup remains unconfirmed; only this durable local Running witness
    // can supply active status, and Stop is still unsupported for this slot.
    let mut tick = interval(POLL_PERIOD);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut receive = true;
    loop {
        match running.poll(owned.store(), ids) {
            Ok(true) => return (admitted, true),
            Ok(false) => {}
            Err(_) => return (admitted, false),
        }
        tokio::select! {
            biased;
            _ = tick.tick() => {}
            request = inbox.recv(), if receive => match request {
                Some(request) => {
                    answer_second_in_progress(
                        owned, binding, first, command, running.is_running(), request,
                    );
                }
                // No new callers remain, but already admitted work still
                // drains through its own exact terminal or existing deadline.
                None => receive = false,
            },
        }
    }
}

fn answer_second_in_progress(
    owned: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    first: &BoundAcpOwnerSend,
    command: &CommandId,
    running: bool,
    request: Request,
) {
    match request {
        Request::Status(id, respond) => {
            let result = if &id == command {
                Ok(if running {
                    BoundAcpRouteStatus::Running { prefix: None }
                } else {
                    BoundAcpRouteStatus::Unconfirmed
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
        Request::OriginalHistory(respond) => {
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
    let launch = SecondAdmission {
        first,
        completed,
        held,
    };
    let first_at = first_accepted_at(owned.store().connection(), binding, first)?;
    read_bound_acp_two_turn_history(owned.store(), &launch.input(binding, &first_at))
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
    if !held.settled {
        return Ok(BoundAcpNativeHistory::Pending);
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
        BoundAcpNativeHistory::Absent
        | BoundAcpNativeHistory::Pending
        | BoundAcpNativeHistory::Interrupted => BoundAcpRouteStatus::Unconfirmed,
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
