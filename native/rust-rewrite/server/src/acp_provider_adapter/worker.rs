//! A bounded single owner for an already injected ACP stream. No connection,
//! process, filesystem, or agent configuration can be opened from this module.

use std::{
    collections::HashSet,
    future::pending,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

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
        provider::{Adapted, AdapterError, AdapterEvent, AdapterEventKind, TurnInput},
    },
};

use super::events::{MAX_OUTPUT_BYTES, TurnFrames};

mod fixture_plan;
mod literal_revisions;
use literal_revisions::LiteralRevisions;
pub(crate) use literal_revisions::{LiteralRevision, LiteralRevisionReader};
pub(super) mod progress;
use crate::acp_text_session::TextObservation;
use progress::Progress;
#[cfg(test)]
use progress::{ProgressReader, ProvisionalText};

const CONTROL_QUEUE: usize = 8;
const EVENT_CAPACITY: usize = 32;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(6);
const PREVIEW_TARGET_BYTES: usize = 48;
const PREVIEW_LIMIT_BYTES: usize = 512;

/// Fixed deadline profiles, selected by the trusted stream owner, never by
/// request fields or adapter messages. No profile changes the transport's
/// own limits or extends its cancellation grace.
#[derive(Clone, Copy)]
pub(super) struct RuntimeBudget {
    startup: Duration,
    prompt: Duration,
    control: Duration,
    broadcast_prefix: bool,
}

impl RuntimeBudget {
    pub(super) const FIXTURE: Self = Self {
        startup: STARTUP_TIMEOUT,
        prompt: PROMPT_TIMEOUT,
        control: CONTROL_TIMEOUT,
        broadcast_prefix: false,
    };
    pub(super) const BOUND_TRANSPORT: Self = Self {
        startup: Duration::from_secs(20),
        // ACP's bounded wire exchange caps a prompt at 60 seconds.
        prompt: Duration::from_secs(60),
        control: CONTROL_TIMEOUT,
        broadcast_prefix: true,
    };
}

pub(super) struct LaunchOptions {
    pub(super) progress: Option<Progress>,
    pub(super) allow_fixture_close: bool,
    pub(super) budget: RuntimeBudget,
}

type Reply = oneshot::Sender<Adapted<()>>;

enum Command {
    Start(Box<TurnInput>, Reply),
    Interrupt(ProviderTurnId, Reply),
    FixtureClose(String, Reply),
}

pub(super) struct WorkerHandle {
    queue: mpsc::Sender<Command>,
    events: broadcast::Sender<AdapterEvent>,
    abort: AbortHandle,
    native_session: String,
    confirmed_startup_model: Option<String>,
    allow_fixture_close: bool,
    control_timeout: Duration,
    #[cfg(test)]
    progress: Option<ProgressReader>,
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

    pub(super) fn confirmed_startup_model(&self) -> Option<&str> {
        self.confirmed_startup_model.as_deref()
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<AdapterEvent> {
        self.events.subscribe()
    }

    #[cfg(test)]
    fn provisional_text(&self) -> Option<ProvisionalText> {
        self.progress.as_ref()?.snapshot()
    }

    pub(super) async fn start_turn(&self, input: TurnInput) -> Adapted<()> {
        self.submit(|reply| Command::Start(Box::new(input), reply))
            .await
    }

    pub(super) async fn interrupt_turn(&self, id: ProviderTurnId) -> Adapted<()> {
        self.submit(|reply| Command::Interrupt(id, reply)).await
    }

    /// The actor only queues this after durable settlement. Keep the owning
    /// handle alive until the receipt resolves; ordinary Drop still aborts.
    pub(super) fn queue_fixture_close(
        &self,
        native_session: &str,
    ) -> Adapted<oneshot::Receiver<Adapted<()>>> {
        if !self.allow_fixture_close || native_session != self.native_session {
            return Err(close_rejected());
        }
        let (reply, receive) = oneshot::channel();
        self.queue
            .try_send(Command::FixtureClose(native_session.to_owned(), reply))
            .map_err(|_| unavailable())?;
        Ok(receive)
    }

    async fn submit(&self, build: impl FnOnce(Reply) -> Command) -> Adapted<()> {
        let (reply, receive) = oneshot::channel();
        self.queue
            .try_send(build(reply))
            .map_err(|_| unavailable())?;
        timeout(self.control_timeout, receive)
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?
    }
}

#[cfg(test)]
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
    let (progress, _) = progress::channel();
    launch_with_progress(reader, writer, client, cwd, expected, Some(progress), false).await
}

#[cfg(test)]
pub(super) async fn launch_with_progress<R, W>(
    reader: R,
    writer: W,
    client: &ClientInfo,
    cwd: &str,
    expected: ProtocolGeneration,
    progress: Option<Progress>,
    allow_fixture_close: bool,
) -> Adapted<WorkerHandle>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    launch_configured(
        reader,
        writer,
        client,
        cwd,
        expected,
        LaunchOptions {
            progress,
            allow_fixture_close,
            budget: RuntimeBudget::FIXTURE,
        },
    )
    .await
}

pub(super) async fn launch_configured<R, W>(
    reader: R,
    writer: W,
    client: &ClientInfo,
    cwd: &str,
    expected: ProtocolGeneration,
    options: LaunchOptions,
) -> Adapted<WorkerHandle>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    launch_inner(reader, writer, client, cwd, expected, options, None).await
}

/// Explicit generated-stream opt-in. Default worker launches never create
/// or expose these observations.
pub(super) async fn launch_with_literal_revisions<R, W>(
    reader: R,
    writer: W,
    client: &ClientInfo,
    cwd: &str,
    expected: ProtocolGeneration,
) -> Adapted<(WorkerHandle, LiteralRevisionReader)>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (source, revisions) = LiteralRevisions::open();
    let worker = launch_inner(
        reader,
        writer,
        client,
        cwd,
        expected,
        LaunchOptions {
            progress: None,
            allow_fixture_close: false,
            budget: RuntimeBudget::BOUND_TRANSPORT,
        },
        Some(source),
    )
    .await?;
    Ok((worker, revisions))
}

async fn launch_inner<R, W>(
    reader: R,
    writer: W,
    client: &ClientInfo,
    cwd: &str,
    expected: ProtocolGeneration,
    LaunchOptions {
        progress,
        allow_fixture_close,
        budget,
    }: LaunchOptions,
    literal: Option<LiteralRevisions>,
) -> Adapted<WorkerHandle>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let session = timeout(
        budget.startup,
        AcpTextSession::open_expected(reader, writer, client, cwd, expected, pending()),
    )
    .await
    .map_err(|_| AdapterError::new("AcpWireStartup", "ACP handshake exceeded its time limit."))?
    .map_err(|_| AdapterError::new("AcpWireStartup", "ACP handshake was refused."))?;
    let native_session = session.native_session_id().to_owned();
    let confirmed_startup_model = if budget.broadcast_prefix {
        session
            .confirmed_advertised_model()
            .map_err(|_| AdapterError::new("AcpWireStartup", "ACP model metadata was refused."))?
            .map(str::to_owned)
    } else {
        None
    };
    let (queue, receiver) = mpsc::channel(CONTROL_QUEUE);
    let (events, _) = broadcast::channel(EVENT_CAPACITY);
    #[cfg(test)]
    let progress_reader = progress.as_ref().map(Progress::test_reader);
    let task = tokio::spawn(own(
        session,
        receiver,
        events.clone(),
        progress,
        literal,
        allow_fixture_close,
        budget,
    ));
    Ok(WorkerHandle {
        queue,
        events,
        abort: task.abort_handle(),
        native_session,
        confirmed_startup_model,
        allow_fixture_close,
        control_timeout: budget.control,
        #[cfg(test)]
        progress: progress_reader,
    })
}

async fn own<R, W>(
    mut session: AcpTextSession<R, W>,
    mut commands: mpsc::Receiver<Command>,
    events: broadcast::Sender<AdapterEvent>,
    progress: Option<Progress>,
    literal: Option<LiteralRevisions>,
    allow_fixture_close: bool,
    budget: RuntimeBudget,
) where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let mut seen = HashSet::new();
    let mut seen_runs = HashSet::new();
    let mut previous_run_ordinal = 0;
    while let Some(command) = commands.recv().await {
        let (input, reply) = match command {
            Command::Start(input, reply) => (input, reply),
            Command::Interrupt(_, reply) => {
                let _ = reply.send(Err(inactive()));
                continue;
            }
            Command::FixtureClose(expected, reply) => {
                if !allow_fixture_close
                    || seen.is_empty()
                    || expected != session.native_session_id()
                {
                    let _ = reply.send(Err(close_rejected()));
                    continue;
                }
                // Returning to the idle loop means drive already published a
                // confirmed terminal. Retire on either close result: a failed
                // or ambiguous close is not a reusable live session.
                let result = session.close_fixture_idle(&expected).await.map_err(|_| {
                    AdapterError::new(
                        "AcpWireCloseUnconfirmed",
                        "ACP did not confirm fixture close.",
                    )
                });
                let _ = reply.send(result);
                return;
            }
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
        // Refuse to start if there is no in-process observer. Running and
        // the command reply below are local admission, before drive writes
        // session/prompt. Neither is a remote acceptance receipt.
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
        if let Some(progress) = &progress {
            progress.start(frames.id(), input.provider_turn_ordinal);
        }
        if !drive(
            &mut session,
            &mut commands,
            &events,
            &frames,
            prompt,
            DriveOptions {
                ordinal: input.provider_turn_ordinal,
                progress: progress.as_ref(),
                literal: literal.as_ref(),
                budget,
            },
        )
        .await
        {
            return;
        }
    }
}

struct DriveOptions<'a> {
    ordinal: i64,
    progress: Option<&'a Progress>,
    literal: Option<&'a LiteralRevisions>,
    budget: RuntimeBudget,
}

/// A diagnostic preview of the first correlated message of this exact
/// in-flight turn, not a partial message fact for the durable ingestor.
/// Each turn can publish at most one small copy, independently of settlement.
#[derive(Default)]
struct BoundPrefix {
    text: String,
    message_id: Option<String>,
    started: bool,
    retired: bool,
}

impl BoundPrefix {
    fn observe(&mut self, chunk: &str, message_id: Option<&str>) -> Option<String> {
        if self.retired {
            return None;
        }
        if self.started && self.message_id.as_deref() != message_id {
            self.retire();
            return None;
        }
        if !self.started {
            // The text session already validates message IDs. Keep an
            // independent small allocation bound for this observation.
            if message_id.is_some_and(|id| id.len() > 256) {
                self.retire();
                return None;
            }
            self.message_id = message_id.map(str::to_owned);
            self.started = true;
        }
        let mut line_break = false;
        for ch in chunk.chars().filter(|&ch| displayable_prefix_char(ch)) {
            if self.text.len() + ch.len_utf8() > PREVIEW_LIMIT_BYTES {
                break;
            }
            self.text.push(ch);
            line_break |= ch == '\n';
        }
        if !self.text.trim().is_empty() && (self.text.len() >= PREVIEW_TARGET_BYTES || line_break) {
            let text = std::mem::take(&mut self.text);
            self.retire();
            return Some(text);
        }
        if self.text.len() == PREVIEW_LIMIT_BYTES {
            self.retire();
        }
        None
    }

    fn retire(&mut self) {
        self.text.clear();
        self.message_id = None;
        self.retired = true;
    }
}

fn displayable_prefix_char(ch: char) -> bool {
    (!ch.is_control() || matches!(ch, '\n' | '\t'))
        && !matches!(
            ch,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod bound_prefix_tests {
    use super::*;

    #[test]
    fn one_coalesced_utf8_prefix_is_sanitized_and_bounded() {
        let mut prefix = BoundPrefix::default();
        assert!(prefix.observe("First", Some("same")).is_none());
        let text = prefix
            .observe(&format!("\x1b\u{202e}{}", "🦀".repeat(200)), Some("same"))
            .unwrap();
        assert!(text.starts_with("First🦀"));
        assert!(text.len() <= PREVIEW_LIMIT_BYTES);
        assert!(!text.contains('\x1b') && !text.contains('\u{202e}'));
        assert!(prefix.observe("Never emit again\n", Some("same")).is_none());
    }

    #[test]
    fn prefix_is_retired_if_message_identity_changes_or_correlation_is_invalidated() {
        let mut prefix = BoundPrefix::default();
        assert!(prefix.observe("First", Some("one")).is_none());
        assert!(prefix.observe("Second\n", Some("two")).is_none());
        assert!(prefix.observe("Cannot revive\n", Some("one")).is_none());

        let mut prefix = BoundPrefix::default();
        prefix.retire();
        assert!(prefix.observe("Late preview\n", None).is_none());
    }
}

async fn drive<R, W>(
    session: &mut AcpTextSession<R, W>,
    commands: &mut mpsc::Receiver<Command>,
    events: &broadcast::Sender<AdapterEvent>,
    frames: &TurnFrames,
    prompt: &str,
    DriveOptions {
        ordinal,
        progress,
        literal,
        budget,
    }: DriveOptions<'_>,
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
    let stopping = AtomicBool::new(false);
    let mut prefix = budget.broadcast_prefix.then(BoundPrefix::default);
    let mut revisions = literal.map(|source| source.start(frames.id(), ordinal));
    let outcome = {
        let stop_signal = async {
            if cancellation.await.is_err() {
                pending::<()>().await;
            }
        };
        let mut observe = |observation: TextObservation<'_>| match observation {
            TextObservation::Chunk(chunk, id) => {
                if !oversized && chunk.len() <= MAX_OUTPUT_BYTES.saturating_sub(text.len()) {
                    text.push_str(chunk);
                    if !stopping.load(Ordering::Relaxed)
                        && let Some(revisions) = revisions.as_mut()
                    {
                        revisions.observe(chunk, id);
                    }
                    if let Some(progress) = progress {
                        progress.append_observed(frames.id(), chunk, id);
                    }
                    if !stopping.load(Ordering::Relaxed)
                        && let Some(prefix) = prefix.as_mut()
                        && let Some(text) = prefix.observe(chunk, id)
                    {
                        // This namespace is never included in a durable
                        // assistant suffix. Consumers must match the exact
                        // turn and retire the hint on Stop or terminal.
                        let _ = events.send(AdapterEvent::new(
                            AdapterEventKind::BOUND_ACP_PREVIEW_PREFIX,
                            serde_json::Map::from_iter([
                                ("providerTurnId".into(), serde_json::json!(frames.id())),
                                ("providerTurnOrdinal".into(), serde_json::json!(ordinal)),
                                ("text".into(), serde_json::json!(text)),
                            ]),
                        ));
                    }
                } else {
                    oversized = true;
                    text.clear();
                    if let Some(revisions) = revisions.as_mut() {
                        revisions.retire();
                    }
                    if let Some(progress) = progress {
                        progress.retire(frames.id());
                    }
                    if let Some(prefix) = prefix.as_mut() {
                        prefix.retire();
                    }
                }
            }
            TextObservation::Invalidated => {
                if let Some(revisions) = revisions.as_mut() {
                    revisions.retire();
                }
                if let Some(progress) = progress {
                    progress.retire(frames.id());
                }
                if let Some(prefix) = prefix.as_mut() {
                    prefix.retire();
                }
            }
        };
        let on_ack = || {
            if let Some(progress) = progress {
                progress.acknowledge(frames.id(), ordinal);
            }
        };
        let wire = async {
            if let Some(progress) = progress.filter(|progress| progress.observes_plan()) {
                session
                    .run_text_with_plan_observations(
                        prompt,
                        stop_signal,
                        &mut observe,
                        |plan| progress.observe_plan(frames.id(), plan),
                        on_ack,
                    )
                    .await
            } else {
                session
                    .run_text_with_observations(prompt, stop_signal, &mut observe, on_ack)
                    .await
            }
        };
        let wire = timeout(budget.prompt, wire);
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
                                stopping.store(true, Ordering::Relaxed);
                                if let Some(source) = literal { source.clear(); }
                                if let Some(progress) = progress { progress.retire(frames.id()); }
                                stop = Some(reply);
                            }
                        } else {
                            let _ = reply.send(Err(inactive()));
                        }
                    }
                    Some(Command::Interrupt(..)) => {}
                    Some(Command::FixtureClose(_, reply)) => {
                        let _ = reply.send(Err(close_rejected()));
                    }
                    None => return false,
                }
            }
        }
    };
    drop(revisions);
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
    let natural = matches!(
        outcome,
        Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
    );
    let (published, terminal_success) = match frames.terminal(outcome, &text, &stamp()) {
        Ok(tail) => {
            let success = tail.last().is_some_and(|event| {
                event.kind.as_str() == "turn.terminal"
                    && event.field("status").and_then(serde_json::Value::as_str)
                        == Some(if stopped { "interrupted" } else { "completed" })
            });
            // Keep only already-visible staged progress across a successful
            // natural completion. Failed and interrupted turns clear before
            // any notification; the actor alone settles the durable result.
            if let Some(progress) = progress {
                progress.finish(frames.id(), natural && success && stop.is_none());
            }
            let published = tail.into_iter().all(|event| events.send(event).is_ok());
            if !published && let Some(progress) = progress {
                progress.retire(frames.id());
            }
            (published, success)
        }
        Err(_) => {
            if let Some(progress) = progress {
                progress.retire(frames.id());
            }
            (false, false)
        }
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

fn close_rejected() -> AdapterError {
    AdapterError::new(
        "AcpWireCloseState",
        "No matching idle ACP fixture session is available to close.",
    )
}

fn inactive() -> AdapterError {
    AdapterError::new(
        "AcpWireInactive",
        "No matching active ACP turn can be interrupted.",
    )
}

#[cfg(test)]
mod progress_observer_tests {
    use super::*;
    use crate::acp_transport::{AcpTransport, Frame, RequestId};
    use serde_json::{Value, json};
    use tokio::io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split};

    type ScriptPeer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

    async fn setup_peer(peer: DuplexStream, generation: ProtocolGeneration) -> ScriptPeer {
        let hello = match generation {
            ProtocolGeneration::V1 => json!({"protocolVersion":1}),
            ProtocolGeneration::V2 => json!({
                "protocolVersion":2,"info":{"name":"volatile-fixture","version":"1"},
            }),
        };
        let (read, write) = split(peer);
        let mut peer = AcpTransport::new(BufReader::new(read), write);
        for (name, result) in [
            ("initialize", hello),
            ("session/new", json!({"sessionId":"in-memory"})),
        ] {
            let Some(Frame::Request { id, method, .. }) = peer.read_frame().await.unwrap() else {
                panic!("fixture request missing");
            };
            assert_eq!(method, name);
            peer.write_frame(&Frame::Success { id, result })
                .await
                .unwrap();
        }
        peer
    }

    async fn launch_worker(stream: DuplexStream, generation: ProtocolGeneration) -> WorkerHandle {
        let (read, write) = split(stream);
        launch(
            BufReader::new(read),
            write,
            &ClientInfo {
                name: "volatile-test".to_owned(),
                version: "1".to_owned(),
                title: None,
            },
            "/fixture-not-executed",
            generation,
        )
        .await
        .unwrap()
    }

    async fn prompt(peer: &mut ScriptPeer) -> RequestId {
        let Some(Frame::Request { id, method, .. }) = peer.read_frame().await.unwrap() else {
            panic!("fixture prompt missing");
        };
        assert_eq!(method, "session/prompt");
        id
    }

    async fn update(peer: &mut ScriptPeer, update: Value) {
        peer.write_frame(&Frame::Notification {
            method: "session/update".to_owned(),
            params: Some(json!({"sessionId":"in-memory","update":update})),
        })
        .await
        .unwrap();
    }

    async fn chunk(peer: &mut ScriptPeer, text: &str, id: Option<&str>) {
        let mut data = json!({
            "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text},
        });
        if let Some(id) = id {
            data["messageId"] = json!(id);
        }
        update(peer, data).await;
    }

    fn turn(ordinal: i64) -> TurnInput {
        TurnInput {
            thread_id: "app-thread".into(),
            run_id: format!("app-run-{ordinal}").into(),
            run_ordinal: ordinal,
            provider_turn_ordinal: ordinal,
            attempt_id: format!("app-attempt-{ordinal}").into(),
            root_node_id: format!("app-root-{ordinal}").into(),
            app_thread: Value::Null,
            provider_thread: json!({
                "id":"provider-thread","appThreadId":"app-thread","driver":"acp",
                "nativeThreadRef":{"driver":"acp","nativeId":"in-memory","strength":"strong"},
            }),
            message: json!({"text":"fixture prompt"}),
            model_selection: Default::default(),
            runtime_policy: Default::default(),
            rest: Default::default(),
        }
    }

    async fn visible(handle: &WorkerHandle) -> ProvisionalText {
        timeout(Duration::from_secs(2), async {
            loop {
                if let Some(progress) = handle.provisional_text() {
                    break progress;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn terminal(
        events: &mut broadcast::Receiver<AdapterEvent>,
        bounded: Duration,
        status: &str,
        final_messages: usize,
    ) {
        timeout(bounded, async {
            let mut messages = 0;
            loop {
                let frame = events.recv().await.unwrap();
                match frame.kind.as_str() {
                    "turn.terminal" => {
                        assert_eq!(frame.str_field("status"), Some(status));
                        assert_eq!(messages, final_messages);
                        break;
                    }
                    "message.updated" => messages += 1,
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn fixture_close_rejects_premature_requests_and_retires_on_either_result() {
        for confirmed in [true, false] {
            timeout(Duration::from_secs(2), async {
                let (client, peer) = duplex(4096);
                let (release, held) = oneshot::channel();
                let scripted = tokio::spawn(async move {
                    let (read, write) = split(peer);
                    let mut peer = AcpTransport::new(BufReader::new(read), write);
                    let mut setup_ids = Vec::new();
                    for (expected, result) in [
                        ("initialize", json!({"protocolVersion":2,
                            "info":{"name":"close-fixture","version":"1"},
                            "capabilities":{"session":{}}})),
                        ("session/new", json!({"sessionId":"in-memory"})),
                    ] {
                        let Some(Frame::Request { id, method, .. }) =
                            peer.read_frame().await.unwrap()
                        else {
                            panic!("fixture setup missing");
                        };
                        assert_eq!(method, expected);
                        setup_ids.push(id.clone());
                        peer.write_frame(&Frame::Success { id, result }).await.unwrap();
                    }
                    let prompt_id = prompt(&mut peer).await;
                    held.await.unwrap();
                    peer.write_frame(&Frame::Success {
                        id: prompt_id.clone(),
                        result: json!({}),
                    })
                    .await
                    .unwrap();
                    chunk(&mut peer, "confirmed reply", Some("close-message")).await;
                    update(
                        &mut peer,
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                    )
                    .await;
                    let Some(Frame::Request { id, method, params }) =
                        peer.read_frame().await.unwrap()
                    else {
                        panic!("fixture close missing");
                    };
                    assert_ne!(id, prompt_id);
                    assert!(!setup_ids.contains(&id));
                    assert_eq!(method, "session/close");
                    assert_eq!(params, Some(json!({"sessionId":"in-memory"})));
                    let result = if confirmed { json!({}) } else { json!({"bad":true}) };
                    peer.write_frame(&Frame::Success { id, result }).await.unwrap();
                    assert!(peer.read_frame().await.unwrap().is_none());
                });
                let (read, write) = split(client);
                let handle = launch_with_progress(
                    BufReader::new(read),
                    write,
                    &ClientInfo {
                        name: "close-client".to_owned(),
                        version: "1".to_owned(),
                        title: None,
                    },
                    "/fixture-not-executed",
                    ProtocolGeneration::V2,
                    None,
                    true,
                )
                .await
                .unwrap();
                assert_eq!(
                    handle.queue_fixture_close("other").err(),
                    Some(close_rejected())
                );
                assert_eq!(
                    handle.queue_fixture_close("in-memory").unwrap().await.unwrap(),
                    Err(close_rejected())
                );
                let mut events = handle.subscribe();
                handle.start_turn(turn(1)).await.unwrap();
                // The peer cannot send a confirmed terminal until this test
                // releases it, so the worker must deny this while driving.
                assert_eq!(
                    handle.queue_fixture_close("in-memory").unwrap().await.unwrap(),
                    Err(close_rejected())
                );
                release.send(()).unwrap();
                terminal(&mut events, Duration::from_secs(1), "completed", 1).await;
                let result = handle.queue_fixture_close("in-memory").unwrap().await.unwrap();
                if confirmed {
                    assert_eq!(result, Ok(()));
                } else {
                    assert_eq!(result.unwrap_err().tag, "AcpWireCloseUnconfirmed");
                }
                handle.queue.closed().await;
                assert!(handle.queue_fixture_close("in-memory").is_err());
                assert!(handle.start_turn(turn(2)).await.is_err());
                scripted.await.unwrap();
            })
            .await
            .expect("fixture close test stalled");
        }
    }

    #[tokio::test]
    async fn staged_natural_terminal_holds_only_published_prefix_until_next_turn() {
        let generation = ProtocolGeneration::V2;
        let (client, peer) = duplex(4096);
        let (finish_first, before_first_terminal) = oneshot::channel();
        let (start_text, before_second_text) = oneshot::channel();
        let (observed_second_prompt, second_prompt_ready) = oneshot::channel();
        let (finish_second, before_second_terminal) = oneshot::channel();
        let scripted = tokio::spawn(async move {
            let mut peer = setup_peer(peer, generation).await;
            let id = prompt(&mut peer).await;
            peer.write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .unwrap();
            chunk(&mut peer, "first staged prefix", Some("first-id")).await;
            before_first_terminal.await.unwrap();
            chunk(&mut peer, " coalesced tail", Some("first-id")).await;
            update(
                &mut peer,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            )
            .await;

            let id = prompt(&mut peer).await;
            peer.write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .unwrap();
            observed_second_prompt.send(()).unwrap();
            before_second_text.await.unwrap();
            chunk(&mut peer, "second staged prefix", Some("second-id")).await;
            before_second_terminal.await.unwrap();
            update(
                &mut peer,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"invalid"}),
            )
            .await;
        });
        let (read, write) = split(client);
        let (progress, staged) = progress::fixture_channel();
        let handle = launch_with_progress(
            BufReader::new(read),
            write,
            &ClientInfo {
                name: "staged-terminal-test".to_owned(),
                version: "1".to_owned(),
                title: None,
            },
            "/fixture-not-executed",
            generation,
            Some(progress),
            false,
        )
        .await
        .unwrap();
        let mut events = handle.subscribe();
        let first = ProviderTurnId::new("acp-text-turn:app-attempt-1:1");
        let second = ProviderTurnId::new("acp-text-turn:app-attempt-2:2");

        handle.start_turn(turn(1)).await.unwrap();
        assert_eq!(visible(&handle).await.prefix, "first staged prefix");
        finish_first.send(()).unwrap();
        terminal(&mut events, Duration::from_secs(2), "completed", 1).await;
        assert_eq!(
            staged.snapshot(&first, 1, "first-id").as_deref(),
            Some("first staged prefix")
        );
        assert!(staged.snapshot(&first, 1, "sibling-id").is_none());

        handle.start_turn(turn(2)).await.unwrap();
        assert_eq!(
            events.recv().await.unwrap().kind.as_str(),
            "provider_turn.updated"
        );
        timeout(Duration::from_secs(2), second_prompt_ready)
            .await
            .unwrap()
            .unwrap();
        assert!(staged.snapshot(&first, 1, "first-id").is_none());
        start_text.send(()).unwrap();
        assert_eq!(visible(&handle).await.prefix, "second staged prefix");
        finish_second.send(()).unwrap();
        terminal(&mut events, Duration::from_secs(2), "failed", 0).await;
        assert!(staged.snapshot(&second, 2, "second-id").is_none());
        scripted.await.unwrap();
    }

    #[tokio::test]
    async fn stale_v2_correlation_clears_provisional_text_before_peer_releases_terminal() {
        let generation = ProtocolGeneration::V2;
        let (client, peer) = duplex(4096);
        let (invalidate, prefix_seen) = oneshot::channel();
        let (finish, cleared) = oneshot::channel();
        let scripted = tokio::spawn(async move {
            let mut peer = setup_peer(peer, generation).await;
            let id = prompt(&mut peer).await;
            peer.write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .unwrap();
            chunk(&mut peer, "first reply", Some("previous-id")).await;
            update(
                &mut peer,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            )
            .await;
            let id = prompt(&mut peer).await;
            peer.write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .unwrap();
            chunk(&mut peer, "second provisional", Some("candidate-id")).await;
            prefix_seen.await.unwrap();
            chunk(
                &mut peer,
                "do not publish old material",
                Some("previous-id"),
            )
            .await;
            chunk(
                &mut peer,
                "nor resume with the new ID",
                Some("candidate-id"),
            )
            .await;
            cleared.await.unwrap();
            update(
                &mut peer,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            )
            .await;
        });
        let handle = launch_worker(client, generation).await;
        let mut events = handle.subscribe();
        handle.start_turn(turn(1)).await.unwrap();
        terminal(&mut events, Duration::from_secs(2), "completed", 1).await;
        assert!(handle.provisional_text().is_none());
        handle.start_turn(turn(2)).await.unwrap();
        assert_eq!(
            events.recv().await.unwrap().kind.as_str(),
            "provider_turn.updated"
        );
        let progress = visible(&handle).await;
        assert_eq!(progress.turn.as_str(), "acp-text-turn:app-attempt-2:2");
        assert_eq!(progress.prefix, "second provisional");
        invalidate.send(()).unwrap();
        timeout(Duration::from_secs(2), async {
            while handle.provisional_text().is_some() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        finish.send(()).unwrap();
        terminal(&mut events, Duration::from_secs(2), "failed", 0).await;
        assert!(handle.provisional_text().is_none());
        scripted.await.unwrap();
    }

    #[tokio::test]
    async fn wire_prompt_timeout_clears_provisional_text_before_failed_event() {
        let generation = ProtocolGeneration::V1;
        let (client, peer) = duplex(4096);
        let (release, waiting) = oneshot::channel();
        let scripted = tokio::spawn(async move {
            let mut peer = setup_peer(peer, generation).await;
            let _id = prompt(&mut peer).await;
            chunk(&mut peer, "never completed", None).await;
            // Keep the pipe open rather than accidentally testing EOF.
            waiting.await.unwrap();
        });
        let handle = launch_worker(client, generation).await;
        let mut events = handle.subscribe();
        handle.start_turn(turn(1)).await.unwrap();
        assert_eq!(visible(&handle).await.prefix, "never completed");
        terminal(
            &mut events,
            PROMPT_TIMEOUT + Duration::from_secs(2),
            "failed",
            0,
        )
        .await;
        assert!(handle.provisional_text().is_none());
        release.send(()).unwrap();
        scripted.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_wire_terminal_clears_provisional_text_before_failed_event() {
        let (client, peer) = duplex(4096);
        let (release, ready) = oneshot::channel();
        let peer = tokio::spawn(async move {
            let (read, write) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(read), write);
            for (name, result) in [
                ("initialize", json!({"protocolVersion":1})),
                ("session/new", json!({"sessionId":"in-memory"})),
            ] {
                let Some(Frame::Request { id, method, .. }) = peer.read_frame().await.unwrap()
                else {
                    panic!("fixture request missing");
                };
                assert_eq!(method, name);
                peer.write_frame(&Frame::Success { id, result })
                    .await
                    .unwrap();
            }
            let Some(Frame::Request { id, method, .. }) = peer.read_frame().await.unwrap() else {
                panic!("fixture prompt missing");
            };
            assert_eq!(method, "session/prompt");
            peer.write_frame(&Frame::Notification {
                method: "session/update".to_owned(),
                params: Some(json!({
                    "sessionId":"in-memory",
                    "update":{
                        "sessionUpdate":"agent_message_chunk",
                        "content":{"type":"text","text":"provisional only"}
                    }
                })),
            })
            .await
            .unwrap();
            ready.await.unwrap();
            peer.write_frame(&Frame::Success {
                id,
                result: json!({"stopReason":"not-an-acp-terminal"}),
            })
            .await
            .unwrap();
        });
        let (read, write) = split(client);
        let handle = launch(
            BufReader::new(read),
            write,
            &ClientInfo {
                name: "volatile-test".to_owned(),
                version: "1".to_owned(),
                title: None,
            },
            "/fixture-not-executed",
            ProtocolGeneration::V1,
        )
        .await
        .unwrap();
        let mut events = handle.subscribe();
        handle
            .start_turn(TurnInput {
                thread_id: "app-thread".into(),
                run_id: "app-run".into(),
                run_ordinal: 1,
                provider_turn_ordinal: 1,
                attempt_id: "app-attempt".into(),
                root_node_id: "app-root".into(),
                app_thread: Value::Null,
                provider_thread: json!({
                    "id":"provider-thread","appThreadId":"app-thread","driver":"acp",
                    "nativeThreadRef":{"driver":"acp","nativeId":"in-memory","strength":"strong"},
                }),
                message: json!({"text":"fixture prompt"}),
                model_selection: Default::default(),
                runtime_policy: Default::default(),
                rest: Default::default(),
            })
            .await
            .unwrap();
        let visible = timeout(Duration::from_secs(2), async {
            loop {
                if let Some(progress) = handle.provisional_text() {
                    break progress;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(visible.turn.as_str(), "acp-text-turn:app-attempt:1");
        assert_eq!(visible.prefix, "provisional only");
        release.send(()).unwrap();
        timeout(Duration::from_secs(2), async {
            loop {
                let frame = events.recv().await.unwrap();
                assert_ne!(frame.kind.as_str(), "message.updated");
                if frame.kind.as_str() == "turn.terminal" {
                    assert_eq!(frame.str_field("status"), Some("failed"));
                    break;
                }
            }
        })
        .await
        .unwrap();
        assert!(handle.provisional_text().is_none());
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn worker_reads_a_copy_and_observer_is_cleared_when_publisher_retires() {
        let (progress, observed) = progress::channel();
        let detached = tokio::spawn(std::future::pending::<()>());
        let (queue, _) = mpsc::channel(CONTROL_QUEUE);
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let handle = WorkerHandle {
            queue,
            events,
            abort: detached.abort_handle(),
            native_session: "fixture".to_owned(),
            confirmed_startup_model: None,
            allow_fixture_close: false,
            control_timeout: RuntimeBudget::FIXTURE.control,
            progress: Some(observed),
        };
        let turn = ProviderTurnId::new("active-turn");
        progress.start(&turn, 1);
        progress.append(&turn, "data");
        let copy = handle.provisional_text().unwrap();
        progress.retire(&turn);
        assert!(handle.provisional_text().is_none());
        assert_eq!(copy.turn, turn);
        assert_eq!(copy.prefix, "data");
    }
}
