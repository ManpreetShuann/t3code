//! A bounded, sequential ACP text session over caller-owned streams.
//!
//! This does not start, contain or authenticate an agent. The caller is
//! responsible for provisioning trusted, ordered streams and a safe working
//! directory. Explicit option writes use only that caller-owned stream.
//! Inbound requests are rejected, not answered. Prompt output is limited to
//! plain assistant text chunks, not upserts, tools, filesystem, terminal,
//! prompt attachments or reasoning. A distinct opt-in observer can receive inert plan data.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::{Future, poll_fn},
    path::Path,
    task::Poll,
};

use tokio::io::{AsyncBufRead, AsyncWrite};

use crate::acp_option_update::OptionUpdateError;
use crate::acp_transport::{
    AcpTransport, ClientInfo, FIRST_TYPED_REQUEST_ID, PlanObserver, PlanUpdate, PromptObservers,
    PromptStopReason, ProtocolGeneration, ReplayAuthor, RequestId, RestoreMode, RestoredSession,
    SessionSetup, TransportError,
};

mod option_exchange;
pub use option_exchange::TextOptionOutcome;

pub const MAX_TEXT_INPUT_BYTES: usize = 32 * 1024;
pub const MAX_SESSION_TURNS: u64 = 256;
const MAX_ASSISTANT_MESSAGES: usize = 1024;
const MAX_ASSISTANT_ID_BYTES: usize = 64 * 1024;

/// Correlated, provisional text facts. Kept separate from terminal output.
pub(crate) enum TextObservation<'a> {
    Chunk(&'a str, Option<&'a str>),

    Invalidated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextSessionError {
    StartupCancelled,
    InvalidText,
    Closed,
    SessionLimit,
    AssistantMessageCorrelation,
    OptionMetadataUnavailable,
    InvalidMode,
    OptionWriteLimit,
    InvalidOption(OptionUpdateError),
    InvalidOptionSnapshot,
    UnexpectedOptionFrame,
    OptionWriteRejected,
    OptionWriteTimedOut,
    OptionWriteInterrupted,
    Transport(TransportError),
}

impl fmt::Display for TextSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never include the remote agent, cwd, session ID, raw frames or text.
        write!(f, "ACP text session: {self:?}")
    }
}

impl std::error::Error for TextSessionError {}

impl From<TransportError> for TextSessionError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextTurnOutcome {
    /// Cancellation was already ready, so no prompt was sent.
    NotStarted,
    /// The peer gave a terminal outcome before this client requested Stop.
    Finished(PromptStopReason),
    /// The client requested Stop and the ACP exchange confirmed cancellation.
    /// Does not certify containment of any external process.
    StopConfirmed,
    /// The peer gave a correlated non-cancelled terminal outcome after Stop.
    /// Neither a Stop success nor permission to save a supposedly stopped turn.
    TerminalAfterStopRequested(PromptStopReason),
}

/// Restore a caller-known ID only on the expected negotiated generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextRestoreRequest<'a> {
    pub cwd: &'a str,
    pub session_id: &'a str,
    pub mode: RestoreMode,
    pub expected_generation: ProtocolGeneration,
}

/// A single ACP session on one ordered stream, with at most one prompt
/// in flight. Use a new session after a failure, never try to resynchronize an
/// uncertain stream. The wire does not carry a per-prompt ID on text or idle
/// notifications: V1 has no text message IDs, and both generations require a
/// provider to respect the terminal ordering barrier between prompts.
pub struct AcpTextSession<R, W> {
    transport: Option<AcpTransport<R, W>>,
    session_id: String,
    generation: ProtocolGeneration,
    started_turns: u64,
    next_request_counter: u64,
    option_writes: u64,
    setup: Option<SessionSetup>,
    previous_ids: HashSet<String>,
    previous_id_bytes: usize,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> AcpTextSession<R, W> {
    pub async fn open(
        reader: R,
        writer: W,
        client: &ClientInfo,
        cwd: &str,
        cancel: impl Future<Output = ()>,
    ) -> Result<Self, TextSessionError> {
        if cwd.len() > 16 * 1024 || cwd.contains('\0') || !Path::new(cwd).is_absolute() {
            return Err(TransportError::InvalidSessionRequest.into());
        }
        let mut transport = AcpTransport::new(reader, writer);
        let (generation, setup) = tokio::select! {
            biased;
            () = cancel => return Err(TextSessionError::StartupCancelled),
            setup = async {
                let agent = transport.initialize(request_id(0), client).await?;
                let session = transport.new_session(request_id(1), cwd).await?;
                Ok::<_, TransportError>((agent.generation, session))
            } => setup?,
        };
        Self::adopt_setup(transport, generation, setup, 2)
    }

    /// Negotiate the caller's pinned ACP generation before opening a native
    /// session. A mismatched peer never receives the session/new request.
    pub(crate) async fn open_expected(
        reader: R,
        writer: W,
        client: &ClientInfo,
        cwd: &str,
        expected: ProtocolGeneration,
        cancel: impl Future<Output = ()>,
    ) -> Result<Self, TextSessionError> {
        if cwd.len() > 16 * 1024 || cwd.contains('\0') || !Path::new(cwd).is_absolute() {
            return Err(TransportError::InvalidSessionRequest.into());
        }
        let mut transport = AcpTransport::new(reader, writer);
        let mut cancel = std::pin::pin!(cancel);
        let initialized = tokio::select! {
            biased;
            () = cancel.as_mut() => return Err(TextSessionError::StartupCancelled),
            result = transport.initialize(request_id(0), client) => result?,
        };
        if initialized.generation != expected {
            return Err(TransportError::UnsupportedProtocol.into());
        }
        let setup = tokio::select! {
            biased;
            () = cancel.as_mut() => return Err(TextSessionError::StartupCancelled),
            result = transport.new_session(request_id(1), cwd) => result?,
        };
        Self::adopt_setup(transport, expected, setup, 2)
    }

    /// Correlated wire identity, separate from the orchestration session ID.
    pub(crate) fn native_session_id(&self) -> &str {
        &self.session_id
    }

    /// Consume an idle preview session after a proved terminal turn. Its
    /// owner must check durable settlement before requesting protocol close.
    /// An unsuccessful or dropped exchange never returns a reusable stream.
    pub(crate) async fn close_fixture_idle(
        mut self,
        expected_session: &str,
    ) -> Result<(), TextSessionError> {
        if self.session_id != expected_session || self.started_turns == 0 {
            return Err(TransportError::InvalidCloseRequest.into());
        }
        // The prompt path only restores this transport after a valid terminal
        // and validated text; failed or cancelled exchanges leave it absent.
        let mut transport = self.transport.take().ok_or(TextSessionError::Closed)?;
        transport
            .close_session(request_id(self.next_request_counter), expected_session)
            .await?;
        Ok(())
    }

    /// Resume or load an already-known session without spawning a process.
    /// Only the typed, bounded pre-reply text replay is returned, never passed
    /// to a subsequent prompt callback. V1 has no guaranteed message IDs;
    /// its post-response ordering still relies on the provider's wire barrier.
    pub async fn restore(
        reader: R,
        writer: W,
        client: &ClientInfo,
        request: TextRestoreRequest<'_>,
        cancel: impl Future<Output = ()>,
    ) -> Result<(Self, RestoredSession), TextSessionError> {
        let TextRestoreRequest {
            cwd,
            session_id,
            mode,
            expected_generation,
        } = request;
        if cwd.len() > 16 * 1024
            || cwd.contains('\0')
            || !Path::new(cwd).is_absolute()
            || session_id.is_empty()
            || session_id.contains('\0')
        {
            return Err(TransportError::InvalidSessionRequest.into());
        }
        let mut transport = AcpTransport::new(reader, writer);
        let mut cancel = std::pin::pin!(cancel);
        let initialized = tokio::select! {
            biased;
            () = cancel.as_mut() => return Err(TextSessionError::StartupCancelled),
            result = transport.initialize(request_id(0), client) => result?,
        };
        if initialized.generation != expected_generation {
            return Err(TransportError::UnsupportedProtocol.into());
        }
        // Recheck cancellation after initialization and before the first
        // restore write, not merely when the overall setup future is polled.
        let restored = tokio::select! {
            biased;
            () = cancel.as_mut() => return Err(TextSessionError::StartupCancelled),
            result = transport.restore_session(request_id(1), session_id, cwd, mode) => result?,
        };
        let session = Self::adopt_restored(transport, expected_generation, &restored, 2)?;
        Ok((session, restored))
    }

    /// Adopt a freshly negotiated configuration on the same trusted transport.
    /// The caller owns and supplies the next unused typed request offset.
    pub(crate) fn adopt_setup(
        transport: AcpTransport<R, W>,
        generation: ProtocolGeneration,
        setup: SessionSetup,
        next_request_counter: u64,
    ) -> Result<Self, TextSessionError> {
        let mut session = Self::adopt_initialized(
            transport,
            generation,
            setup.session_id.clone(),
            next_request_counter,
        )?;
        session.retain_option_snapshot(setup);
        Ok(session)
    }

    /// Adopt a correlated restore and its option metadata on the same transport.
    pub(crate) fn adopt_restored(
        transport: AcpTransport<R, W>,
        generation: ProtocolGeneration,
        restored: &RestoredSession,
        first_prompt_counter: u64,
    ) -> Result<Self, TextSessionError> {
        let mut session = Self::adopt_setup(
            transport,
            generation,
            restored.setup.clone(),
            first_prompt_counter,
        )?;
        if generation == ProtocolGeneration::V2 {
            session.seed_replayed_ids(restored)?;
        }
        Ok(session)
    }

    fn seed_replayed_ids(&mut self, restored: &RestoredSession) -> Result<(), TextSessionError> {
        let mut identities = HashMap::<&str, ReplayAuthor>::new();
        for chunk in &restored.text_chunks {
            let id = chunk
                .message_id
                .as_deref()
                .filter(|id| !id.is_empty() && !id.contains('\0'))
                .ok_or(TextSessionError::AssistantMessageCorrelation)?;
            if let Some(previous) = identities.insert(id, chunk.author) {
                if previous != chunk.author {
                    return Err(TextSessionError::AssistantMessageCorrelation);
                }
                continue;
            }
            let id_bytes = self
                .previous_id_bytes
                .checked_add(id.len())
                .filter(|bytes| *bytes <= MAX_ASSISTANT_ID_BYTES)
                .ok_or(TextSessionError::AssistantMessageCorrelation)?;
            if self.previous_ids.len() >= MAX_ASSISTANT_MESSAGES {
                return Err(TextSessionError::AssistantMessageCorrelation);
            }
            self.previous_id_bytes = id_bytes;
            self.previous_ids.insert(id.to_owned());
        }
        Ok(())
    }

    /// A trusted in-crate caller may adopt the same, fully prepared
    /// transport, using the next unused typed request offset after any
    /// separately completed option setup. Do not pass a busy transport.
    pub(crate) fn adopt_initialized(
        transport: AcpTransport<R, W>,
        generation: ProtocolGeneration,
        session_id: String,
        first_prompt_counter: u64,
    ) -> Result<Self, TextSessionError> {
        if first_prompt_counter > u64::from(u32::MAX)
            || !transport.matches_text_session(
                generation,
                &session_id,
                FIRST_TYPED_REQUEST_ID + first_prompt_counter,
            )
        {
            return Err(TransportError::InvalidSessionRequest.into());
        }
        Ok(Self {
            transport: Some(transport),
            session_id,
            generation,
            started_turns: 0,
            next_request_counter: first_prompt_counter,
            option_writes: 0,
            setup: None,
            previous_ids: HashSet::new(),
            previous_id_bytes: 0,
        })
    }

    pub fn generation(&self) -> ProtocolGeneration {
        self.generation
    }

    pub async fn run_text(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        mut on_chunk: impl FnMut(&str, Option<&str>),
    ) -> Result<TextTurnOutcome, TextSessionError> {
        self.run_text_observing(
            text,
            cancel,
            |observation| match observation {
                TextObservation::Chunk(text, id) => on_chunk(text, id),

                TextObservation::Invalidated => {}
            },
            None,
            None,
        )
        .await
    }

    /// Observe provisional text separately from the correlated v2 prompt
    /// acknowledgement. A later failure does not erase that wire fact.
    pub(crate) async fn run_text_with_observations(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        on_observation: impl FnMut(TextObservation<'_>),
        mut on_ack: impl FnMut() + Send,
    ) -> Result<TextTurnOutcome, TextSessionError> {
        self.run_text_observing(text, cancel, on_observation, None, Some(&mut on_ack))
            .await
    }

    /// Observe correlated text and typed plans together for an opted-in preview.
    /// Text and plans are provisional; the first text correlation
    /// invalidation retires both. Prompt acknowledgement is independent.
    pub(crate) async fn run_text_with_plan_observations(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        on_observation: impl FnMut(TextObservation<'_>),
        mut on_plan: impl FnMut(PlanUpdate) + Send,
        mut on_ack: impl FnMut() + Send,
    ) -> Result<TextTurnOutcome, TextSessionError> {
        self.run_text_observing(
            text,
            cancel,
            on_observation,
            Some(&mut on_plan),
            Some(&mut on_ack),
        )
        .await
    }

    /// Observe bounded snapshots from the active prompt in wire order,
    /// separately from assistant text. Updates are provisional if the
    /// exchange later fails. No plans are restored, persisted or opened.
    /// Callbacks must be quick, nonblocking, and treat all strings as data.
    pub async fn run_text_with_plan_updates(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        mut on_chunk: impl FnMut(&str, Option<&str>),
        mut on_plan: impl FnMut(PlanUpdate) + Send,
    ) -> Result<TextTurnOutcome, TextSessionError> {
        self.run_text_observing(
            text,
            cancel,
            |observation| match observation {
                TextObservation::Chunk(text, id) => on_chunk(text, id),

                TextObservation::Invalidated => {}
            },
            Some(&mut on_plan),
            None,
        )
        .await
    }

    async fn run_text_observing(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        mut on_observation: impl FnMut(TextObservation<'_>),
        mut on_plan: Option<PlanObserver<'_>>,
        mut on_ack: Option<&mut (dyn FnMut() + Send)>,
    ) -> Result<TextTurnOutcome, TextSessionError> {
        if self.transport.is_none() {
            return Err(TextSessionError::Closed);
        }
        if text.is_empty() || text.len() > MAX_TEXT_INPUT_BYTES {
            return Err(TextSessionError::InvalidText);
        }

        let mut cancel = std::pin::pin!(cancel);
        if poll_fn(|cx| Poll::Ready(cancel.as_mut().poll(cx).is_ready())).await {
            return Ok(TextTurnOutcome::NotStarted);
        }
        if self.started_turns >= MAX_SESSION_TURNS {
            self.transport = None;
            return Err(TextSessionError::SessionLimit);
        }
        // Moving the stream out before the exchange poisons it even if the
        // caller drops the run future or a consumer unwinds in its callback.
        let mut transport = self.transport.take().ok_or(TextSessionError::Closed)?;
        let id = request_id(self.next_request_counter);
        self.next_request_counter += 1;
        self.started_turns += 1;

        let mut stop_requested = false;
        let observed_stop = async {
            cancel.await;
            stop_requested = true;
        };
        let mut current_ids = HashSet::new();
        let mut id_bytes = self.previous_id_bytes;
        let invalid_message = std::sync::atomic::AtomicBool::new(false);
        let observe_plans = on_plan.is_some();
        let mut plan_sink = |plan| {
            if !invalid_message.load(std::sync::atomic::Ordering::Relaxed)
                && let Some(on_plan) = on_plan.as_mut()
            {
                on_plan(plan);
            }
        };
        let plan_observer = observe_plans.then_some(&mut plan_sink as PlanObserver<'_>);
        let observe_ack = on_ack.is_some();
        let mut ack_sink = || {
            if let Some(on_ack) = on_ack.as_mut() {
                on_ack();
            }
        };
        let ack_observer = observe_ack.then_some(&mut ack_sink as &mut (dyn FnMut() + Send));
        let reason = transport
            .prompt_text_observing(
                id,
                &self.session_id,
                text,
                observed_stop,
                |chunk, id| {
                    if invalid_message.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    if let Some(id) = id.filter(|id| !current_ids.contains(*id)) {
                        // ACP v2 message IDs are unique per message. Reject a
                        // restored or previous-turn ID without forwarding stale text, but
                        // allow multiple chunks with this turn's same ID.
                        let exceeds_budget = id_bytes + id.len() > MAX_ASSISTANT_ID_BYTES
                            || self.previous_ids.len() + current_ids.len()
                                >= MAX_ASSISTANT_MESSAGES;
                        if exceeds_budget || self.previous_ids.contains(id) {
                            invalid_message.store(true, std::sync::atomic::Ordering::Relaxed);

                            on_observation(TextObservation::Invalidated);
                            return;
                        }
                        id_bytes += id.len();
                        current_ids.insert(id.to_owned());
                    }
                    on_observation(TextObservation::Chunk(chunk, id));
                },
                PromptObservers {
                    on_plan: plan_observer,
                    on_ack: ack_observer,
                },
            )
            .await?;
        if invalid_message.into_inner() {
            return Err(TextSessionError::AssistantMessageCorrelation);
        }
        self.previous_ids.extend(current_ids);
        self.previous_id_bytes = id_bytes;
        self.transport = Some(transport);

        Ok(match (stop_requested, reason) {
            (false, reason) => TextTurnOutcome::Finished(reason),
            (true, PromptStopReason::Cancelled) => TextTurnOutcome::StopConfirmed,
            (true, reason) => TextTurnOutcome::TerminalAfterStopRequested(reason),
        })
    }
}

fn request_id(offset: u64) -> RequestId {
    RequestId::Number((FIRST_TYPED_REQUEST_ID + offset).into())
}

#[cfg(test)]
mod expected_protocol_tests;
#[cfg(test)]
mod tests;
