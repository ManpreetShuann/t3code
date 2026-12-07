//! One local application owner for a single bound ACP first turn. The owner
//! has no authority to start a process, reach a network, or attach another peer.

use std::{future::Future, sync::Arc, time::Duration};

use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};

use super::{
    bound_acp_begin::BoundAcpBeginRequest,
    bound_acp_dispatch::dispatch_bound_acp_turn,
    bound_acp_finalize::{BoundAcpFinalizePoll, BoundAcpFinalizer},
    bound_acp_native_history::{
        BoundAcpNativeHistory, BoundAcpNativeHistoryScope, read_bound_acp_native_history,
    },
    bound_acp_original_bounded::{BoundAcpOriginalBounded, read_bound_acp_original_bounded},
    bound_acp_original_history::{BoundAcpOriginalHistory, read_bound_acp_original_history},
    bound_acp_owned_store::{BoundAcpOwnedStore, BoundAcpRetainedArtifact},
    bound_acp_route_status::{
        BoundAcpRouteStatus, OwnedBoundAcpRouteStatus, read_bound_acp_route_status,
    },
    bound_acp_start::BoundAcpStart,
    bound_acp_stop_begin::begin_bound_acp_stop,
    command::ServerCommand,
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

enum Request {
    Send(Box<BoundAcpOwnerSend>, Reply),
    Stop(ServerCommand, Reply),
    Status(CommandId, Reply),
    History(CommandId, oneshot::Sender<Stored<BoundAcpNativeHistory>>),
    OriginalHistory(oneshot::Sender<Stored<BoundAcpOriginalHistory>>),
    OriginalBounded(oneshot::Sender<Stored<BoundAcpOriginalBounded>>),
}

/// Clone the mailbox capability for local callers only. Neither the handle
/// nor its IDs are an authentication mechanism for an HTTP or IPC endpoint.
#[derive(Clone)]
pub struct BoundAcpOwner {
    tx: mpsc::Sender<Request>,
    thread: ThreadId,
}

impl BoundAcpOwner {
    pub fn thread(&self) -> &ThreadId {
        &self.thread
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
        let (owned, _) = run(owned, &binding, &adapter, live.as_ref(), rx).await;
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
    if !owned.retention_enrolled() || Arc::strong_count(&live) != 1 || Arc::weak_count(&live) != 0 {
        return Err(refused());
    }
    let (owner, rx) = owner_channel(&owned, &binding, &adapter, live.as_ref())?;
    Ok((owner, async move {
        let (owned, saved) = run(owned, &binding, &adapter, live.as_ref(), rx).await;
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
    Ok((BoundAcpOwner { tx, thread }, rx))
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
) -> (BoundAcpOwnedStore, Option<Box<BoundAcpOwnerSend>>) {
    let mut saved: Option<Box<BoundAcpOwnerSend>> = None;
    let mut active: Option<Active<'_>> = None;
    let mut ids = IdAllocator::random();
    let mut tick = interval(POLL_PERIOD);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        if let Some(current) = &mut active
            && (Instant::now() >= current.deadline
                || !matches!(
                    current.pump.poll(owned.store(), &mut ids),
                    Ok(BoundAcpFinalizePoll::Pending)
                ))
        {
            current.pump.abandon();
            active = None;
        }
        let next = tokio::select! {
            next = rx.recv() => next,
            _ = tick.tick(), if active.is_some() => continue,
        };
        match next {
            Some(Request::Send(send, respond)) => {
                if saved.is_some() || send.command.thread_id() != binding.thread() {
                    let _ = respond.send(Err(refused()));
                    continue;
                }
                // Keep the exact request even after a failed admission: this
                // owner never authorizes another Send or automatic repair.
                saved = Some(send);
                let Some(send) = &saved else { unreachable!() };
                match dispatch_bound_acp_turn(
                    owned.store(),
                    owned.outbox(),
                    binding,
                    adapter,
                    live,
                    send.begin(),
                    &mut ids,
                )
                .await
                .and_then(BoundAcpFinalizer::new)
                {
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
                match current.pump.poll(owned.store(), &mut ids) {
                    Ok(BoundAcpFinalizePoll::Pending) => {}
                    _ => {
                        active = None;
                        let _ = respond.send(status(&owned, binding, send, None));
                        continue;
                    }
                }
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
                let answer = match &saved {
                    Some(send) if send.command.command_id() == &id => {
                        status(&owned, binding, send, active.as_mut())
                    }
                    _ => Ok(BoundAcpRouteStatus::Unknown),
                };
                let _ = respond.send(answer);
            }
            Some(Request::History(id, respond)) => {
                let answer = match &saved {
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
                };
                let _ = respond.send(answer);
            }
            Some(Request::OriginalHistory(respond)) => {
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
    (owned, saved)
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
