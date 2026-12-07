//! Bounded owner for one private generated-project store and its live fake turns.

use std::{collections::HashMap, time::Duration};

use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, sleep_until},
};
use uuid::Uuid;

use super::{
    ActivePreviewTurn, PreviewError, PreviewFinish, PreviewSend, PreviewStore,
    identity::is_random_uuid,
};
use crate::services::orch_engine::first_send_sqlite::FirstSendOutcome;

const MAX_THREADS: usize = 8;
const QUEUE_CAPACITY: usize = 16;
const MAX_PROMPT_BYTES: usize = 512;
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const AUTO_COMPLETION_DELAY: Duration = Duration::from_secs(2);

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
}

impl PreviewActor {
    pub async fn new(project: Uuid, threads: Vec<Uuid>) -> Result<Self, PreviewError> {
        Self::launch(project, threads, false).await
    }

    /// Complete generated turns two seconds after first entering Running,
    /// unless this owner processes Stop first. Retry never moves a deadline.
    pub async fn with_auto_completion(
        project: Uuid,
        threads: Vec<Uuid>,
    ) -> Result<Self, PreviewError> {
        Self::launch(project, threads, true).await
    }

    async fn launch(
        project: Uuid,
        threads: Vec<Uuid>,
        auto_completion: bool,
    ) -> Result<Self, PreviewError> {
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
                    .and_then(|runtime| {
                        Ok((runtime, Worker::new(project, threads, auto_completion)?))
                    });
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

struct Worker {
    project: Uuid,
    store: PreviewStore,
    threads: HashMap<Uuid, Option<RunningTurn>>,
    auto_completion: bool,
}

struct RunningTurn {
    command: Uuid,
    active: ActivePreviewTurn,
    deadline: Option<Instant>,
}

impl Worker {
    fn new(project: Uuid, threads: Vec<Uuid>, auto_completion: bool) -> Result<Self, PreviewError> {
        let store = PreviewStore::new()?;
        let mut configured = HashMap::with_capacity(threads.len());
        for thread in threads {
            // Registration creates a thread and ready fixture session, not a
            // Send, receipt, or effect. No request can add threads afterward.
            let seed = PreviewSend::new(project, thread, Uuid::new_v4(), "Generated registration")?;
            store.register(&seed)?;
            configured.insert(thread, None);
        }
        Ok(Self {
            project,
            store,
            threads: configured,
            auto_completion,
        })
    }

    async fn serve(mut self, mut queue: mpsc::Receiver<Command>) {
        loop {
            // Never complete generated work after the last address leaves.
            if queue.is_closed() {
                break;
            }
            let next = if let Some((when, thread, command)) = self.next_deadline() {
                tokio::select! {
                    biased;
                    // An always-ready queue of read requests cannot stall a
                    // due terminal decision. The timer shares this owner.
                    () = sleep_until(when) => {
                        if !queue.is_closed() {
                            self.complete_due(thread, command).await;
                        }
                        continue;
                    }
                    next = queue.recv() => next,
                }
            } else {
                queue.recv().await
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
                _ => {}
            }
        }
    }

    fn next_deadline(&self) -> Option<(Instant, Uuid, Uuid)> {
        self.threads
            .iter()
            .filter_map(|(&thread, running)| {
                let running = running.as_ref()?;
                Some((running.deadline?, thread, running.command))
            })
            .min()
    }

    async fn complete_due(&mut self, thread: Uuid, command: Uuid) {
        let Some(running) = self.threads.get_mut(&thread).and_then(Option::as_mut) else {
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
                .as_ref()
                .is_some_and(|running| running.command == command)
        {
            *slot = None;
        }
    }

    async fn send(
        &mut self,
        thread: Uuid,
        command: Uuid,
        prompt: &str,
    ) -> Result<PreviewActorStatus, PreviewError> {
        let slot = self.threads.get_mut(&thread).ok_or(PreviewError::Invalid)?;
        let send = PreviewSend::new(self.project, thread, command, prompt)?;
        if !self.store.admit(&send)? {
            return self.status(thread, command);
        }
        if slot.is_some() {
            return Err(PreviewError::State);
        }
        match self.store.start_deferred_turn(&send).await {
            Ok(turn) => {
                *slot = Some(RunningTurn {
                    command,
                    active: turn,
                    deadline: self
                        .auto_completion
                        .then(|| Instant::now() + AUTO_COMPLETION_DELAY),
                });
                Ok(PreviewActorStatus::Running)
            }
            Err(_) => self.status(thread, command),
        }
    }

    fn status(&self, thread: Uuid, command: Uuid) -> Result<PreviewActorStatus, PreviewError> {
        if !is_random_uuid(command) {
            return Err(PreviewError::Invalid);
        }
        Ok(self
            .first(thread)?
            .filter(|turn| turn.command == command)
            .map_or(PreviewActorStatus::Missing, |turn| turn.status))
    }

    fn first(&self, thread: Uuid) -> Result<Option<PreviewActorTurn>, PreviewError> {
        let slot = self.threads.get(&thread).ok_or(PreviewError::Invalid)?;
        Ok(self
            .store
            .recover_first(self.project, thread)?
            .map(|(command, send, outcome)| PreviewActorTurn {
                command,
                prompt: send.prompt().to_owned(),
                status: outcome_status(
                    outcome,
                    slot.as_ref()
                        .is_some_and(|running| running.command == command),
                ),
            }))
    }

    async fn settle(
        &mut self,
        thread: Uuid,
        command: Uuid,
        mode: PreviewFinish,
    ) -> Result<PreviewActorStatus, PreviewError> {
        if !is_random_uuid(command) || !self.threads.contains_key(&thread) {
            return Err(PreviewError::Invalid);
        }
        let Some((stored_command, send, outcome)) =
            self.store.recover_first(self.project, thread)?
        else {
            return Ok(PreviewActorStatus::Missing);
        };
        if command != stored_command {
            return Ok(PreviewActorStatus::Missing);
        }
        let slot = self.threads.get_mut(&thread).ok_or(PreviewError::State)?;
        if outcome != FirstSendOutcome::Pending {
            return Ok(outcome_status(outcome, false));
        }
        if !slot
            .as_ref()
            .is_some_and(|running| running.command == command)
        {
            return Ok(PreviewActorStatus::Failed);
        }
        let running = slot.take().ok_or(PreviewError::State)?;
        match self
            .store
            .settle_deferred_turn(&send, running.active, mode)
            .await
        {
            Ok(outcome) => Ok(outcome_status(outcome, false)),
            Err(_) => self.status(thread, command),
        }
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
