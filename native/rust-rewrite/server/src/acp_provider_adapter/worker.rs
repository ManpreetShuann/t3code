//! A bounded single owner for an already injected ACP stream. No connection,
//! process, filesystem, or agent configuration can be opened from this module.

use std::{collections::HashSet, future::pending, time::Duration};

use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    sync::{broadcast, mpsc, oneshot},
    task::AbortHandle,
    time::timeout,
};

use crate::{
    acp_text_session::{AcpTextSession, MAX_SESSION_TURNS, MAX_TEXT_INPUT_BYTES, TextTurnOutcome},
    acp_transport::{ClientInfo, PromptStopReason, ProtocolGeneration},
    services::orch_engine::{
        ids::{ProviderTurnId, Timestamp},
        provider::{Adapted, AdapterError, AdapterEvent, TurnInput},
    },
};

use super::events::{MAX_OUTPUT_BYTES, TurnFrames};

const CONTROL_QUEUE: usize = 8;
const EVENT_CAPACITY: usize = 32;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(6);

type Reply = oneshot::Sender<Adapted<()>>;

enum Command {
    Start(Box<TurnInput>, Reply),
    Interrupt(ProviderTurnId, Reply),
}

pub(super) struct WorkerHandle {
    queue: mpsc::Sender<Command>,
    events: broadcast::Sender<AdapterEvent>,
    abort: AbortHandle,
    native_session: String,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        // A dropped consumer leaves no prompt or injected pipe in the
        // background, even if its peer has stopped responding.
        self.abort.abort();
    }
}

impl WorkerHandle {
    pub(super) fn native_session_id(&self) -> &str {
        &self.native_session
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<AdapterEvent> {
        self.events.subscribe()
    }

    pub(super) async fn start_turn(&self, input: TurnInput) -> Adapted<()> {
        self.submit(|reply| Command::Start(Box::new(input), reply))
            .await
    }

    pub(super) async fn interrupt_turn(&self, id: ProviderTurnId) -> Adapted<()> {
        self.submit(|reply| Command::Interrupt(id, reply)).await
    }

    async fn submit(&self, build: impl FnOnce(Reply) -> Command) -> Adapted<()> {
        let (reply, receive) = oneshot::channel();
        self.queue
            .try_send(build(reply))
            .map_err(|_| unavailable())?;
        timeout(CONTROL_TIMEOUT, receive)
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?
    }
}

pub(super) async fn launch<R, W>(
    reader: R,
    writer: W,
    client: &ClientInfo,
    cwd: &str,
    expected: ProtocolGeneration,
) -> Adapted<WorkerHandle>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let session = timeout(
        STARTUP_TIMEOUT,
        AcpTextSession::open_expected(reader, writer, client, cwd, expected, pending()),
    )
    .await
    .map_err(|_| AdapterError::new("AcpWireStartup", "ACP handshake exceeded its time limit."))?
    .map_err(|_| AdapterError::new("AcpWireStartup", "ACP handshake was refused."))?;
    let native_session = session.native_session_id().to_owned();
    let (queue, receiver) = mpsc::channel(CONTROL_QUEUE);
    let (events, _) = broadcast::channel(EVENT_CAPACITY);
    let task = tokio::spawn(own(session, receiver, events.clone()));
    Ok(WorkerHandle {
        queue,
        events,
        abort: task.abort_handle(),
        native_session,
    })
}

async fn own<R, W>(
    mut session: AcpTextSession<R, W>,
    mut commands: mpsc::Receiver<Command>,
    events: broadcast::Sender<AdapterEvent>,
) where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let mut seen = HashSet::new();
    let mut seen_runs = HashSet::new();
    let mut previous_run_ordinal = 0;
    while let Some(command) = commands.recv().await {
        let Command::Start(input, reply) = command else {
            if let Command::Interrupt(_, reply) = command {
                let _ = reply.send(Err(inactive()));
            }
            continue;
        };
        if reply.is_closed() {
            continue;
        }
        let started = stamp();
        let Some(prompt) = input.message["text"]
            .as_str()
            .filter(|text| !text.is_empty() && text.len() <= MAX_TEXT_INPUT_BYTES)
        else {
            let _ = reply.send(Err(invalid()));
            continue;
        };
        if input.provider_thread["nativeThreadRef"]["nativeId"].as_str()
            != Some(session.native_session_id())
        {
            let _ = reply.send(Err(invalid()));
            continue;
        }
        let frames = match TurnFrames::new(&input, &started) {
            Ok(frames) => frames,
            Err(err) => {
                let _ = reply.send(Err(err));
                continue;
            }
        };
        if seen.len() >= MAX_SESSION_TURNS as usize
            || input.provider_turn_ordinal != seen.len() as i64 + 1
            || input.run_ordinal <= previous_run_ordinal
            || seen_runs.contains(&input.run_id)
            || seen.contains(frames.id())
        {
            let _ = reply.send(Err(invalid()));
            continue;
        }
        let running = match frames.running() {
            Ok(event) => event,
            Err(err) => {
                let _ = reply.send(Err(err));
                continue;
            }
        };
        // Refuse to start if there is no in-process observer. This local
        // admission frame does not claim that a remote prompt has finished.
        if events.send(running).is_err() {
            let _ = reply.send(Err(unavailable()));
            continue;
        }
        seen.insert(frames.id().clone());
        seen_runs.insert(input.run_id.clone());
        previous_run_ordinal = input.run_ordinal;
        if reply.send(Ok(())).is_err() {
            // The requester disappeared during admission. Do not issue its
            // prompt, nor accept another command on the ambiguous stream.
            return;
        }
        if !drive(&mut session, &mut commands, &events, &frames, prompt).await {
            return;
        }
    }
}

async fn drive<R, W>(
    session: &mut AcpTextSession<R, W>,
    commands: &mut mpsc::Receiver<Command>,
    events: &broadcast::Sender<AdapterEvent>,
    frames: &TurnFrames,
    prompt: &str,
) -> bool
where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let (cancel, cancellation) = oneshot::channel();
    let mut cancel = Some(cancel);
    let mut stop: Option<Reply> = None;
    let mut text = String::new();
    let mut oversized = false;
    let outcome = {
        let wire = session.run_text(
            prompt,
            async {
                if cancellation.await.is_err() {
                    pending::<()>().await;
                }
            },
            |chunk, _| {
                if !oversized && chunk.len() <= MAX_OUTPUT_BYTES.saturating_sub(text.len()) {
                    text.push_str(chunk);
                } else {
                    oversized = true;
                    text.clear();
                }
            },
        );
        let wire = timeout(PROMPT_TIMEOUT, wire);
        tokio::pin!(wire);
        loop {
            tokio::select! {
                biased;
                result = &mut wire => break result,
                command = commands.recv() => match command {
                    Some(Command::Start(_, reply)) => {
                        let _ = reply.send(Err(unavailable()));
                    }
                    Some(Command::Interrupt(id, reply)) if !reply.is_closed() => {
                        if frames.id() != &id || stop.is_some() {
                            let _ = reply.send(Err(inactive()));
                        } else if let Some(signal) = cancel.take() {
                            if signal.send(()).is_err() {
                                let _ = reply.send(Err(inactive()));
                            } else {
                                stop = Some(reply);
                            }
                        } else {
                            let _ = reply.send(Err(inactive()));
                        }
                    }
                    Some(Command::Interrupt(..)) => {}
                    None => return false,
                }
            }
        }
    };
    let outcome = match outcome {
        Ok(Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))) if oversized => {
            Err(crate::acp_text_session::TextSessionError::AssistantMessageCorrelation)
        }
        Ok(outcome) => outcome,
        Err(_) => Err(crate::acp_text_session::TextSessionError::Closed),
    };
    let stopped = matches!(outcome, Ok(TextTurnOutcome::StopConfirmed));
    let reusable = matches!(
        outcome,
        Ok(TextTurnOutcome::StopConfirmed | TextTurnOutcome::Finished(PromptStopReason::EndTurn))
    );
    let (published, terminal_success) = match frames.terminal(outcome, &text, &stamp()) {
        Ok(tail) => {
            let success = tail.last().is_some_and(|event| {
                event.kind.as_str() == "turn.terminal"
                    && event.field("status").and_then(serde_json::Value::as_str)
                        == Some(if stopped { "interrupted" } else { "completed" })
            });
            (
                tail.into_iter().all(|event| events.send(event).is_ok()),
                success,
            )
        }
        Err(_) => (false, false),
    };
    if let Some(reply) = stop {
        let result = if stopped && published && terminal_success {
            Ok(())
        } else {
            Err(AdapterError::new(
                "AcpWireStopUnconfirmed",
                "ACP did not confirm Stop for this turn.",
            ))
        };
        let _ = reply.send(result);
    }
    reusable && published && terminal_success
}

fn stamp() -> Timestamp {
    Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    )
}

fn unavailable() -> AdapterError {
    AdapterError::new("AcpWireBusy", "The ACP stream is busy or closed.")
}

fn invalid() -> AdapterError {
    AdapterError::new("AcpWireInput", "The ACP turn does not match this session.")
}

fn inactive() -> AdapterError {
    AdapterError::new(
        "AcpWireInactive",
        "No matching active ACP turn can be interrupted.",
    )
}
