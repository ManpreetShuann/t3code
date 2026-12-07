//! Bounded owner for one private generated-project store and its fixture turns.

use std::{collections::HashMap, future::pending, time::Duration};

use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};
use uuid::Uuid;

use super::{
    ActivePreviewTurn, PreviewError, PreviewFinish, PreviewSend, PreviewStore, acknowledgement,
    continuation_history::WireHistorySecond,
    identity::is_random_uuid,
    wire_continue_finish, wire_continue_start, wire_continue_stop, wire_finish,
    wire_start::{self, WireActive},
};
use crate::{
    native_project_store::ChatPage, preview_wire_peer::PreviewPromptLimit,
    services::orch_engine::first_send_sqlite::FirstSendOutcome,
};

const MAX_THREADS: usize = 8;
const QUEUE_CAPACITY: usize = 16;
const MAX_PROMPT_BYTES: usize = 512;
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const AUTO_COMPLETION_DELAY: Duration = Duration::from_secs(2);
const ACKNOWLEDGEMENT_PROBE_DELAY: Duration = Duration::from_millis(25);

/// Status inferred from durable outcome and, only for Running, an active handle
/// owned by this worker. Failed does not imply that a run was durably settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreviewActorStatus {
    Missing,
    Running,
    Failed,
    Completed { reply: String, completed_at: String },
    Interrupted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreviewActorTurn {
    pub command: Uuid,
    pub prompt: String,
    pub status: PreviewActorStatus,
}

/// Cloneable bounded address; the final dropped address lets the worker and
/// disposable database exit. This API does not authenticate external callers.
#[derive(Clone)]
pub struct PreviewActor {
    queue: mpsc::Sender<Command>,
    exited: watch::Receiver<bool>,
}

type Response<T> = oneshot::Sender<Result<T, PreviewError>>;
// The last value is a volatile peer acknowledgement of only the exact staged
// in-flight turn, never a delivery guarantee or a durable restart receipt.
pub(crate) type ProvisionalStatus = (PreviewActorStatus, Option<String>, Option<Value>, bool);

enum Command {
    Send {
        thread: Uuid,
        command: Uuid,
        prompt: String,
        reply: Response<PreviewActorStatus>,
    },
    Status {
        thread: Uuid,
        command: Uuid,
        reply: Response<PreviewActorStatus>,
    },
    StatusWithProvisional {
        thread: Uuid,
        command: Uuid,
        reply: Response<ProvisionalStatus>,
    },
    Settle {
        thread: Uuid,
        command: Uuid,
        mode: PreviewFinish,
        reply: Response<PreviewActorStatus>,
    },
    First {
        thread: Uuid,
        reply: Response<Option<PreviewActorTurn>>,
    },
    Turn {
        thread: Uuid,
        command: Uuid,
        reply: Response<Option<PreviewActorTurn>>,
    },
    History {
        thread: Uuid,
        before: Option<u64>,
        reply: Response<ChatPage>,
    },
    OriginalBoundedHistory {
        thread: Uuid,
        reply: Response<Option<Value>>,
    },
}

#[derive(Clone, Copy)]
enum Mode {
    Manual,
    Automatic,
    AutomaticTwoTurns,
    WirePreview,
    WireTwo,
    WireStream,
    WirePlan,
}

impl Mode {
    fn is_wire(self) -> bool {
        matches!(
            self,
            Self::WirePreview | Self::WireTwo | Self::WireStream | Self::WirePlan
        )
    }

    fn is_wire_two(self) -> bool {
        matches!(self, Self::WireTwo | Self::WireStream | Self::WirePlan)
    }

    fn observes_wire_acknowledgement(self) -> bool {
        matches!(self, Self::WireStream | Self::WirePlan)
    }

    fn first_ack_probe(self) -> Option<Instant> {
        self.observes_wire_acknowledgement()
            .then(|| Instant::now() + ACKNOWLEDGEMENT_PROBE_DELAY)
    }
}

impl PreviewActor {
    pub async fn new(project: Uuid, threads: Vec<Uuid>) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::Manual).await
    }

    /// Complete generated turns two seconds after first entering Running,
    /// unless this owner processes Stop first. Retry never moves a deadline.
    pub async fn with_auto_completion(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::Automatic).await
    }

    /// Run up to two generated turns per thread. Stopped turns consume a
    /// slot too; timers and replies still belong to the exact live command.
    pub async fn with_two_generated_turns(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::AutomaticTwoTurns).await
    }

    /// First-turn-only mode using an in-memory ACP peer, not a provider process.
    pub async fn with_wire_preview(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::WirePreview).await
    }

    /// Opt-in two-turn preview using one in-memory ACP session per thread.
    /// Terminal first turns can hand off only their exact still-owned session.
    pub async fn with_wire_two_preview(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::WireTwo).await
    }

    pub async fn with_wire_stream_preview(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::WireStream).await
    }

    pub async fn with_wire_plan_preview(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, Mode::WirePlan).await
    }

    async fn launch(project: Uuid, threads: Vec<Uuid>, mode: Mode) -> Result<Self, PreviewError> {
        if !(1..=MAX_THREADS).contains(&threads.len())
            || !is_random_uuid(project)
            || !threads.iter().copied().all(is_random_uuid)
            || threads
                .iter()
                .enumerate()
                .any(|(i, id)| threads[..i].contains(id))
        {
            return Err(PreviewError::Invalid);
        }
        let (queue, receiver) = mpsc::channel(QUEUE_CAPACITY);
        let (ready, result) = oneshot::channel();
        let (exited, exit_receipt) = watch::channel(false);
        std::thread::Builder::new()
            .name("t3-generated-composer".to_owned())
            .spawn(move || {
                let initialized = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .map_err(|_| PreviewError::State)
                    .and_then(|runtime| Ok((runtime, Worker::new(project, threads, mode)?)));
                match initialized {
                    Ok((runtime, worker)) => {
                        if ready.send(Ok(())).is_ok() {
                            runtime.block_on(worker.serve(receiver));
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
                // The worker/store and its temporary directory have dropped.
                let _ = exited.send(true);
            })
            .map_err(|_| PreviewError::State)?;
        receive(result).await?;
        Ok(Self {
            queue,
            exited: exit_receipt,
        })
    }

    /// Wait for the worker to release its database after all addresses drop.
    /// Keeping this receipt does not keep the actor address or worker alive.
    pub fn exit_receipt(&self) -> impl Future<Output = Result<(), PreviewError>> + use<> {
        let mut exited = self.exited.clone();
        async move {
            tokio::time::timeout(REPLY_TIMEOUT, exited.wait_for(|finished| *finished))
                .await
                .map_err(|_| PreviewError::State)?
                .map_err(|_| PreviewError::State)?;
            Ok(())
        }
    }

    pub async fn send(
        &self,
        thread: Uuid,
        command: Uuid,
        prompt: &str,
    ) -> Result<PreviewActorStatus, PreviewError> {
        if prompt.len() > MAX_PROMPT_BYTES {
            return Err(PreviewError::Invalid);
        }
        self.call(|reply| Command::Send {
            thread,
            command,
            prompt: prompt.to_owned(),
            reply,
        })
        .await
    }

    pub async fn status(
        &self,
        thread: Uuid,
        command: Uuid,
    ) -> Result<PreviewActorStatus, PreviewError> {
        self.call(|reply| Command::Status {
            thread,
            command,
            reply,
        })
        .await
    }

    pub(crate) async fn status_with_provisional(
        &self,
        thread: Uuid,
        command: Uuid,
    ) -> Result<ProvisionalStatus, PreviewError> {
        self.call(|reply| Command::StatusWithProvisional {
            thread,
            command,
            reply,
        })
        .await
    }

    pub async fn settle(
        &self,
        thread: Uuid,
        command: Uuid,
        mode: PreviewFinish,
    ) -> Result<PreviewActorStatus, PreviewError> {
        self.call(|reply| Command::Settle {
            thread,
            command,
            mode,
            reply,
        })
        .await
    }

    pub async fn first(&self, thread: Uuid) -> Result<Option<PreviewActorTurn>, PreviewError> {
        self.call(|reply| Command::First { thread, reply }).await
    }

    pub async fn turn(
        &self,
        thread: Uuid,
        command: Uuid,
    ) -> Result<Option<PreviewActorTurn>, PreviewError> {
        self.call(|reply| Command::Turn {
            thread,
            command,
            reply,
        })
        .await
    }

    pub async fn history(
        &self,
        thread: Uuid,
        before: Option<u64>,
    ) -> Result<ChatPage, PreviewError> {
        self.call(|reply| Command::History {
            thread,
            before,
            reply,
        })
        .await
    }

    /// This read uses the generated composer's own durable projection.
    /// The caller must separately authenticate and gate the compatibility lane.
    pub(crate) async fn original_bounded_history(
        &self,
        thread: Uuid,
    ) -> Result<Option<Value>, PreviewError> {
        self.call(|reply| Command::OriginalBoundedHistory { thread, reply })
            .await
    }

    async fn call<T>(
        &self,
        command: impl FnOnce(Response<T>) -> Command,
    ) -> Result<T, PreviewError> {
        let (reply, result) = oneshot::channel();
        self.queue
            .try_send(command(reply))
            .map_err(|_| PreviewError::State)?;
        receive(result).await
    }
}

async fn receive<T>(result: oneshot::Receiver<Result<T, PreviewError>>) -> Result<T, PreviewError> {
    tokio::time::timeout(REPLY_TIMEOUT, result)
        .await
        .map_err(|_| PreviewError::State)?
        .map_err(|_| PreviewError::State)?
}

async fn wait_optional(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => pending().await,
    }
}

struct Worker {
    project: Uuid,
    store: PreviewStore,
    threads: HashMap<Uuid, ThreadSlot>,
    mode: Mode,
}

#[derive(Default)]
struct ThreadSlot {
    running: Option<RunningTurn>,
    // Exactly one continuation identity, held only after durable admission.
    // The owning process also owns the disposable database.
    second: Option<(Uuid, PreviewSend)>,
    wire_first: Option<(Uuid, PreviewSend)>,
    wire_second: Option<(Uuid, PreviewSend)>,
    // A reusable, verified first turn has no timer. Its exact session is
    // transferred once, only after a fresh durable second admission.
    wire_reusable: Option<Box<WireActive>>,
    wire_start_failed: Option<Uuid>,
}

struct RunningTurn {
    command: Uuid,
    active: RunningPreview,
    deadline: Option<Instant>,
    ack_probe: Option<Instant>,
}

enum RunningPreview {
    Generated(Box<ActivePreviewTurn>),
    Wire(Box<WireActive>),
}

impl Worker {
    fn new(project: Uuid, threads: Vec<Uuid>, mode: Mode) -> Result<Self, PreviewError> {
        let store = PreviewStore::new()?;
        let mut configured = HashMap::with_capacity(threads.len());
        for thread in threads {
            // Registration creates a thread and ready fixture session, not a
            // Send, receipt, or effect. No request can add threads afterward.
            if !mode.is_wire() {
                let seed =
                    PreviewSend::new(project, thread, Uuid::new_v4(), "Generated registration")?;
                store.register(&seed)?;
            }
            configured.insert(thread, ThreadSlot::default());
        }
        Ok(Self {
            project,
            store,
            threads: configured,
            mode,
        })
    }

    async fn serve(mut self, mut queue: mpsc::Receiver<Command>) {
        loop {
            // Never complete generated work after the last address leaves.
            if queue.is_closed() {
                break;
            }
            let terminal = self.next_deadline();
            let ack_probe = self.next_ack_probe();
            let next = tokio::select! {
                biased;
                // An always-ready queue of read requests cannot stall a due
                // terminal decision. Acknowledgement never takes priority
                // over a due terminal decision.
                () = wait_optional(terminal.map(|(when, _, _)| when)) => {
                    if !queue.is_closed() && let Some((_, thread, command)) = terminal {
                        self.complete_due(thread, command).await;
                    }
                    continue;
                }
                () = wait_optional(ack_probe) => {
                    if !queue.is_closed() {
                        self.capture_staged_acknowledgements();
                    }
                    continue;
                }
                next = queue.recv() => next,
            };
            let Some(next) = next else { break };
            // A caller that timed out while queued must not start new work.
            // If it disconnected during delivery, durable exact retry can
            // still observe the outcome rather than submit a second effect.
            match next {
                Command::Send {
                    thread,
                    command,
                    prompt,
                    reply,
                } if !reply.is_closed() => {
                    let _ = reply.send(self.send(thread, command, &prompt).await);
                }
                Command::Status {
                    thread,
                    command,
                    reply,
                } if !reply.is_closed() => {
                    let _ = reply.send(self.status(thread, command));
                }
                Command::StatusWithProvisional {
                    thread,
                    command,
                    reply,
                } if !reply.is_closed() => {
                    let _ = reply.send(self.status_with_provisional(thread, command));
                }
                Command::Settle {
                    thread,
                    command,
                    mode,
                    reply,
                } if !reply.is_closed() => {
                    let _ = reply.send(self.settle(thread, command, mode).await);
                }
                Command::First { thread, reply } if !reply.is_closed() => {
                    let _ = reply.send(self.first(thread));
                }
                Command::Turn {
                    thread,
                    command,
                    reply,
                } if !reply.is_closed() => {
                    let _ = reply.send(self.turn(thread, command));
                }
                Command::History {
                    thread,
                    before,
                    reply,
                } if !reply.is_closed() => {
                    let _ = reply.send(self.history(thread, before));
                }
                Command::OriginalBoundedHistory { thread, reply } if !reply.is_closed() => {
                    let _ = reply.send(self.original_bounded_history(thread));
                }
                _ => {}
            }
        }
    }

    fn next_deadline(&self) -> Option<(Instant, Uuid, Uuid)> {
        self.threads
            .iter()
            .filter_map(|(&thread, running)| {
                let running = running.running.as_ref()?;
                Some((running.deadline?, thread, running.command))
            })
            .min()
    }

    fn next_ack_probe(&self) -> Option<Instant> {
        self.threads
            .values()
            .filter_map(|slot| slot.running.as_ref()?.ack_probe)
            .min()
    }

    fn capture_staged_acknowledgements(&mut self) {
        if self.mode.observes_wire_acknowledgement() {
            for slot in self.threads.values_mut() {
                let Some(running) = slot.running.as_mut() else {
                    continue;
                };
                let send = slot
                    .wire_first
                    .as_ref()
                    .into_iter()
                    .chain(slot.wire_second.as_ref())
                    .find_map(|(id, send)| (*id == running.command).then_some(send));
                capture_staged_acknowledgement(&self.store, running, send);
            }
        }
    }

    async fn complete_due(&mut self, thread: Uuid, command: Uuid) {
        let Some(running) = self
            .threads
            .get_mut(&thread)
            .and_then(|slot| slot.running.as_mut())
        else {
            return;
        };
        if running.command != command || running.deadline.is_none_or(|when| when > Instant::now()) {
            return;
        }
        // Disarm before attempting any reads or writes. Even a broken
        // durable snapshot must not leave a hot, expired timer behind.
        running.deadline = None;
        let _ = self.settle(thread, command, PreviewFinish::Complete).await;
        // If a read refused before consuming the turn, retire the handle
        // rather than report Running forever with no timer to finish it.
        if let Some(slot) = self.threads.get_mut(&thread)
            && slot
                .running
                .as_ref()
                .is_some_and(|running| running.command == command)
        {
            slot.running = None;
            if slot
                .wire_second
                .as_ref()
                .is_some_and(|(id, _)| *id == command)
            {
                slot.wire_start_failed = Some(command);
            }
        }
    }

    async fn send(
        &mut self,
        thread: Uuid,
        command: Uuid,
        prompt: &str,
    ) -> Result<PreviewActorStatus, PreviewError> {
        let slot = self.threads.get_mut(&thread).ok_or(PreviewError::Invalid)?;
        if self.mode.is_wire() {
            let next = PreviewSend::new_wire(self.project, thread, command, prompt)?;
            if let Some((prior, send)) = &slot.wire_first {
                if *prior == command {
                    if send.prompt() != prompt {
                        return Err(PreviewError::Conflict);
                    }
                    return wire_status(&self.store, slot, command, send);
                }
                if let Some((id, second)) = &slot.wire_second {
                    return if *id == command && second.prompt() == prompt {
                        wire_second_status(&self.store, slot, command, send, second)
                    } else {
                        Err(PreviewError::Conflict)
                    };
                }
                if slot.running.is_some() {
                    return Err(PreviewError::State);
                }
                if !self.mode.is_wire_two() {
                    return Err(PreviewError::Conflict);
                }
                let held = slot
                    .wire_reusable
                    .as_deref()
                    .ok_or(PreviewError::Conflict)?;
                if let Err(error) =
                    wire_continue_start::admit_next(&self.store, send, &next, held).await
                {
                    // A typed refusal did not consume the slot. On uncertain
                    // durable state drop the provider; never use SQLite to
                    // reconstruct or retry an ownership transfer.
                    if !matches!(error, PreviewError::Conflict | PreviewError::Invalid) {
                        slot.wire_reusable = None;
                    }
                    return Err(error);
                }
                slot.wire_second = Some((command, next));
                let (_, second) = slot.wire_second.as_ref().ok_or(PreviewError::State)?;
                let held = slot.wire_reusable.take().ok_or(PreviewError::State)?;
                return match wire_continue_start::deliver_admitted_next(
                    &self.store,
                    send,
                    second,
                    *held,
                )
                .await
                {
                    Ok(active) => {
                        slot.running = Some(RunningTurn {
                            command,
                            active: RunningPreview::Wire(Box::new(active)),
                            deadline: Some(Instant::now() + AUTO_COMPLETION_DELAY),
                            ack_probe: self.mode.first_ack_probe(),
                        });
                        Ok(PreviewActorStatus::Running)
                    }
                    Err(_) => {
                        slot.wire_start_failed = Some(command);
                        wire_second_status(&self.store, slot, command, send, second)
                    }
                };
            }
            let result = if matches!(self.mode, Mode::WireStream) {
                wire_start::start_stream(&self.store, &next).await
            } else if matches!(self.mode, Mode::WirePlan) {
                wire_start::start_plan(&self.store, &next).await
            } else if self.mode.is_wire_two() {
                wire_start::start_with_limit(&self.store, &next, PreviewPromptLimit::Two).await
            } else {
                wire_start::start(&self.store, &next).await
            };
            slot.wire_first = Some((command, next));
            return match result {
                Ok(active) => {
                    slot.running = Some(RunningTurn {
                        command,
                        active: RunningPreview::Wire(Box::new(active)),
                        deadline: Some(Instant::now() + AUTO_COMPLETION_DELAY),
                        ack_probe: self.mode.first_ack_probe(),
                    });
                    Ok(PreviewActorStatus::Running)
                }
                Err(PreviewError::Invalid) => {
                    slot.wire_first = None;
                    Err(PreviewError::Invalid)
                }
                Err(_) => {
                    slot.wire_start_failed = Some(command);
                    Ok(PreviewActorStatus::Failed)
                }
            };
        }
        let next = PreviewSend::new(self.project, thread, command, prompt)?;
        let deadline =
            || (!matches!(self.mode, Mode::Manual)).then(|| Instant::now() + AUTO_COMPLETION_DELAY);
        if matches!(self.mode, Mode::AutomaticTwoTurns)
            && let Some((first_id, first, first_outcome)) = self.store.recover_first_with_second(
                self.project,
                thread,
                slot.second.as_ref().map(|(_, send)| send),
            )?
        {
            if command == first_id {
                if first.prompt() != prompt {
                    return Err(PreviewError::Conflict);
                }
                return Ok(outcome_status(first_outcome, is_live(slot, command)));
            }
            if let Some((second_id, second)) = &slot.second {
                if command != *second_id || second.prompt() != prompt {
                    return Err(PreviewError::Conflict);
                }
                let outcome = self
                    .store
                    .continuation_outcome(&first, second)?
                    .ok_or(PreviewError::State)?;
                return Ok(outcome_status(outcome, is_live(slot, command)));
            }
            if first_outcome == FirstSendOutcome::Pending || slot.running.is_some() {
                return Err(PreviewError::State);
            }
            if !self.store.admit_generated_continuation(&first, &next)? {
                // Never install an identity from a non-committing admission
                // without confirming the exact stored receipt.
                let outcome = self
                    .store
                    .continuation_outcome(&first, &next)?
                    .ok_or(PreviewError::State)?;
                slot.second = Some((command, next));
                return Ok(outcome_status(outcome, false));
            }
            slot.second = Some((command, next));
            let (_, second) = slot.second.as_ref().ok_or(PreviewError::State)?;
            return match self
                .store
                .start_generated_continuation(&first, second)
                .await
            {
                Ok(active) => {
                    slot.running = Some(RunningTurn {
                        command,
                        active: RunningPreview::Generated(Box::new(active)),
                        deadline: deadline(),
                        ack_probe: None,
                    });
                    Ok(PreviewActorStatus::Running)
                }
                Err(_) => self.status(thread, command),
            };
        }
        if slot.second.is_some() {
            return Err(PreviewError::State);
        }
        if !self.store.admit(&next)? {
            return self.status(thread, command);
        }
        if slot.running.is_some() {
            return Err(PreviewError::State);
        }
        match self.store.start_deferred_turn(&next).await {
            Ok(active) => {
                slot.running = Some(RunningTurn {
                    command,
                    active: RunningPreview::Generated(Box::new(active)),
                    deadline: deadline(),
                    ack_probe: None,
                });
                Ok(PreviewActorStatus::Running)
            }
            Err(_) => self.status(thread, command),
        }
    }

    fn status(&self, thread: Uuid, command: Uuid) -> Result<PreviewActorStatus, PreviewError> {
        Ok(self
            .turn(thread, command)?
            .map_or(PreviewActorStatus::Missing, |turn| turn.status))
    }

    fn status_with_provisional(
        &self,
        thread: Uuid,
        command: Uuid,
    ) -> Result<ProvisionalStatus, PreviewError> {
        let status = self.status(thread, command)?;
        let (provisional, plan, acknowledged) = if status == PreviewActorStatus::Running
            && matches!(self.mode, Mode::WireStream | Mode::WirePlan)
        {
            self.threads
                .get(&thread)
                .and_then(|slot| slot.running.as_ref())
                .filter(|running| running.command == command)
                .and_then(|running| match &running.active {
                    RunningPreview::Wire(active) => Some(active),
                    RunningPreview::Generated(_) => None,
                })
                .map_or((None, None, false), |active| {
                    let plan = if matches!(self.mode, Mode::WirePlan) {
                        active.provisional_plan()
                    } else {
                        None
                    };
                    (
                        active.provisional_text(),
                        plan,
                        active.prompt_acknowledged(),
                    )
                })
        } else {
            (None, None, false)
        };
        Ok((status, provisional, plan, acknowledged))
    }

    fn turn(&self, thread: Uuid, command: Uuid) -> Result<Option<PreviewActorTurn>, PreviewError> {
        if !is_random_uuid(command) {
            return Err(PreviewError::Invalid);
        }
        let slot = self.threads.get(&thread).ok_or(PreviewError::Invalid)?;
        if self.mode.is_wire() {
            let Some((first_id, first)) = &slot.wire_first else {
                return Ok(None);
            };
            if *first_id == command {
                return Ok(Some(wire_turn(&self.store, slot, command, first)?));
            }
            if let Some((_, second)) = slot.wire_second.as_ref().filter(|(id, _)| *id == command) {
                return Ok(Some(PreviewActorTurn {
                    command,
                    prompt: second.prompt().to_owned(),
                    status: wire_second_status(&self.store, slot, command, first, second)?,
                }));
            }
            return Ok(None);
        }
        let Some((first_id, first, first_outcome)) = self.store.recover_first_with_second(
            self.project,
            thread,
            slot.second.as_ref().map(|(_, send)| send),
        )?
        else {
            if slot.second.is_some() {
                return Err(PreviewError::State);
            }
            return Ok(None);
        };
        if command == first_id {
            return Ok(Some(actor_turn(slot, command, &first, first_outcome)));
        }
        match &slot.second {
            Some((id, second)) if *id == command => {
                let outcome = self
                    .store
                    .continuation_outcome(&first, second)?
                    .ok_or(PreviewError::State)?;
                Ok(Some(actor_turn(slot, command, second, outcome)))
            }
            _ => Ok(None),
        }
    }

    fn first(&self, thread: Uuid) -> Result<Option<PreviewActorTurn>, PreviewError> {
        let slot = self.threads.get(&thread).ok_or(PreviewError::Invalid)?;
        if self.mode.is_wire() {
            return slot
                .wire_first
                .as_ref()
                .map(|(id, send)| wire_turn(&self.store, slot, *id, send))
                .transpose();
        }
        Ok(self
            .store
            .recover_first_with_second(
                self.project,
                thread,
                slot.second.as_ref().map(|(_, send)| send),
            )?
            .map(|(command, send, outcome)| actor_turn(slot, command, &send, outcome)))
    }

    fn original_bounded_history(&self, thread: Uuid) -> Result<Option<Value>, PreviewError> {
        if !matches!(self.mode, Mode::AutomaticTwoTurns) {
            return Err(PreviewError::Invalid);
        }
        if !self.threads.contains_key(&thread) {
            return Ok(None);
        }
        super::shared_projection::bounded(&self.store, self.project, thread)
    }

    fn history(&self, thread: Uuid, before: Option<u64>) -> Result<ChatPage, PreviewError> {
        if before.is_some_and(|value| !(1..=64).contains(&value)) {
            return Err(PreviewError::Invalid);
        }
        let slot = self.threads.get(&thread).ok_or(PreviewError::Invalid)?;
        if self.mode.is_wire() {
            if let Some((id, send)) = &slot.wire_first
                && slot.wire_start_failed != Some(*id)
            {
                return if self.mode.is_wire_two() {
                    let second = slot.wire_second.as_ref().map(|(command, next)| {
                        if slot.wire_start_failed == Some(*command) {
                            WireHistorySecond::Failed(next)
                        } else {
                            WireHistorySecond::Admitted(next)
                        }
                    });
                    self.store.wire_history(send, second, before)
                } else {
                    self.store.generated_history(send, None, before)
                };
            }
            return Ok(ChatPage {
                turns: Vec::new(),
                before: None,
            });
        }
        let Some((_, first, _)) = self.store.recover_first_with_second(
            self.project,
            thread,
            slot.second.as_ref().map(|(_, send)| send),
        )?
        else {
            if slot.second.is_some() {
                return Err(PreviewError::State);
            }
            return Ok(ChatPage {
                turns: Vec::new(),
                before: None,
            });
        };
        self.store
            .generated_history(&first, slot.second.as_ref().map(|(_, send)| send), before)
    }

    async fn settle(
        &mut self,
        thread: Uuid,
        command: Uuid,
        mode: PreviewFinish,
    ) -> Result<PreviewActorStatus, PreviewError> {
        if !is_random_uuid(command) {
            return Err(PreviewError::Invalid);
        }
        let slot = self.threads.get_mut(&thread).ok_or(PreviewError::Invalid)?;
        if self.mode.is_wire() {
            let Some((first_id, first)) = &slot.wire_first else {
                return Ok(PreviewActorStatus::Missing);
            };
            let second = slot
                .wire_second
                .as_ref()
                .filter(|(id, _)| *id == command)
                .map(|(_, send)| send);
            let current = if *first_id == command {
                wire_status(&self.store, slot, command, first)?
            } else if let Some(second) = second {
                wire_second_status(&self.store, slot, command, first, second)?
            } else {
                return Ok(PreviewActorStatus::Missing);
            };
            if current != PreviewActorStatus::Running {
                return Ok(current);
            }
            if self.mode.observes_wire_acknowledgement()
                && let Some(running) = slot.running.as_mut().filter(|run| run.command == command)
            {
                // Capture a receipt already observed by the peer worker
                // before Stop/settlement is allowed to retire that fact.
                capture_staged_acknowledgement(&self.store, running, Some(second.unwrap_or(first)));
            }
            let Some(RunningTurn {
                active: RunningPreview::Wire(mut active),
                ..
            }) = slot.running.take()
            else {
                return Err(PreviewError::State);
            };
            let result = match (second, mode) {
                (Some(second), PreviewFinish::Complete) => {
                    wire_continue_finish::complete_next(&self.store, first, second, &mut active)
                        .await
                }
                (Some(second), PreviewFinish::Stop) => {
                    wire_continue_stop::stop_next(&self.store, first, second, &mut active).await
                }
                (None, PreviewFinish::Complete) => {
                    wire_finish::complete(&self.store, first, &mut active).await
                }
                (None, PreviewFinish::Stop) => {
                    wire_finish::stop(&self.store, first, &mut active).await
                }
            };
            return match result {
                Ok(outcome) => {
                    // In particular complete_due retires Running below this
                    // call; a verified held session belongs in a separate slot.
                    if matches!(
                        &outcome,
                        FirstSendOutcome::Completed { .. } | FirstSendOutcome::Interrupted
                    ) {
                        if self.mode.is_wire_two() && second.is_none() {
                            slot.wire_reusable = Some(active);
                        } else {
                            active.retire_settled();
                        }
                    }
                    Ok(outcome_status(outcome, false))
                }
                Err(_) => {
                    if let Some(second) = second {
                        slot.wire_start_failed = Some(command);
                        wire_second_status(&self.store, slot, command, first, second)
                    } else {
                        wire_status(&self.store, slot, command, first)
                    }
                }
            };
        }
        let Some((first_id, first, first_outcome)) = self.store.recover_first_with_second(
            self.project,
            thread,
            slot.second.as_ref().map(|(_, send)| send),
        )?
        else {
            if slot.second.is_some() {
                return Err(PreviewError::State);
            }
            return Ok(PreviewActorStatus::Missing);
        };
        let second = slot
            .second
            .as_ref()
            .filter(|(id, _)| *id == command)
            .map(|(_, send)| send);
        let outcome = if command == first_id {
            first_outcome
        } else if let Some(second) = second {
            self.store
                .continuation_outcome(&first, second)?
                .ok_or(PreviewError::State)?
        } else {
            return Ok(PreviewActorStatus::Missing);
        };
        if outcome != FirstSendOutcome::Pending {
            return Ok(outcome_status(outcome, false));
        }
        if !is_live(slot, command) {
            return Ok(PreviewActorStatus::Failed);
        }
        let running = slot.running.take().ok_or(PreviewError::State)?;
        let RunningPreview::Generated(active) = running.active else {
            return Err(PreviewError::State);
        };
        let settled = match second {
            Some(second) => {
                self.store
                    .settle_generated_continuation(&first, second, *active, mode)
                    .await
            }
            None => self.store.settle_deferred_turn(&first, *active, mode).await,
        };
        match settled {
            Ok(outcome) => Ok(outcome_status(outcome, false)),
            Err(_) => self.status(thread, command),
        }
    }
}

fn capture_staged_acknowledgement(
    store: &PreviewStore,
    running: &mut RunningTurn,
    send: Option<&PreviewSend>,
) {
    if running.ack_probe.is_none() {
        return;
    }
    let (RunningPreview::Wire(active), Some(send)) = (&running.active, send) else {
        running.ack_probe = None;
        return;
    };
    if &active.command != send.command_id() || &active.thread != send.thread_id() {
        running.ack_probe = None;
        return;
    }
    if !active.prompt_acknowledged() {
        running.ack_probe = Some(Instant::now() + ACKNOWLEDGEMENT_PROBE_DELAY);
        return;
    }
    // Best-effort evidence, not a prerequisite for Stop or settlement. Even
    // failure disarms this exact run: it must never spin on an expired timer
    // or claim that an unrecorded acknowledgement was not delivered.
    running.ack_probe = None;
    let _ = acknowledgement::record(store, send, active);
}

fn wire_status(
    store: &PreviewStore,
    slot: &ThreadSlot,
    command: Uuid,
    send: &PreviewSend,
) -> Result<PreviewActorStatus, PreviewError> {
    if slot.wire_start_failed == Some(command) {
        return Ok(PreviewActorStatus::Failed);
    }
    store
        .outcome(send)?
        .map(|outcome| outcome_status(outcome, is_live(slot, command)))
        .ok_or(PreviewError::State)
}

fn wire_second_status(
    store: &PreviewStore,
    slot: &ThreadSlot,
    command: Uuid,
    first: &PreviewSend,
    second: &PreviewSend,
) -> Result<PreviewActorStatus, PreviewError> {
    match wire_continue_finish::outcome(store, first, second) {
        Ok(Some(outcome)) => Ok(outcome_status(outcome, is_live(slot, command))),
        Ok(None) | Err(_) if slot.wire_start_failed == Some(command) => {
            Ok(PreviewActorStatus::Failed)
        }
        Ok(None) => Err(PreviewError::State),
        Err(error) => Err(error),
    }
}

fn wire_turn(
    store: &PreviewStore,
    slot: &ThreadSlot,
    command: Uuid,
    send: &PreviewSend,
) -> Result<PreviewActorTurn, PreviewError> {
    Ok(PreviewActorTurn {
        command,
        prompt: send.prompt().to_owned(),
        status: wire_status(store, slot, command, send)?,
    })
}

fn is_live(slot: &ThreadSlot, command: Uuid) -> bool {
    slot.running
        .as_ref()
        .is_some_and(|running| running.command == command)
}

fn actor_turn(
    slot: &ThreadSlot,
    command: Uuid,
    send: &PreviewSend,
    outcome: FirstSendOutcome,
) -> PreviewActorTurn {
    PreviewActorTurn {
        command,
        prompt: send.prompt().to_owned(),
        status: outcome_status(outcome, is_live(slot, command)),
    }
}

fn outcome_status(outcome: FirstSendOutcome, live: bool) -> PreviewActorStatus {
    match outcome {
        FirstSendOutcome::Pending if live => PreviewActorStatus::Running,
        FirstSendOutcome::Pending => PreviewActorStatus::Failed,
        FirstSendOutcome::Completed {
            reply,
            completed_at,
        } => PreviewActorStatus::Completed {
            reply,
            completed_at,
        },
        FirstSendOutcome::Interrupted => PreviewActorStatus::Interrupted,
    }
}

#[cfg(test)]
mod shared_history_tests;
#[cfg(test)]
mod wire_tests;
