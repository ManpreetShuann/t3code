//! A bounded, sequential text-only ACP session over caller-owned streams.
//!
//! This does not start, contain, configure or authenticate an agent. The
//! caller is responsible for provisioning trusted, ordered streams and a safe
//! working directory. Inbound requests are rejected, not answered. The only
//! projected provider output is plain assistant text chunks, not upserts,
//! tools, filesystem, terminal, prompt attachments or reasoning.

use std::{
    collections::HashSet,
    fmt,
    future::{Future, poll_fn},
    path::Path,
    task::Poll,
};

use tokio::io::{AsyncBufRead, AsyncWrite};

use crate::acp_transport::{
    AcpTransport, ClientInfo, FIRST_TYPED_REQUEST_ID, PromptStopReason, ProtocolGeneration,
    RequestId, TransportError,
};

pub const MAX_TEXT_INPUT_BYTES: usize = 32 * 1024;
pub const MAX_SESSION_TURNS: u64 = 256;
const MAX_ASSISTANT_MESSAGES: usize = 1024;
const MAX_ASSISTANT_ID_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextSessionError {
    StartupCancelled,
    InvalidText,
    Closed,
    SessionLimit,
    AssistantMessageCorrelation,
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

/// A single fresh session on one ordered ACP stream, with at most one prompt
/// in flight. Use a new session after a failure, never try to resynchronize an
/// uncertain stream. The wire does not carry a per-prompt ID on text or idle
/// notifications: V1 has no text message IDs, and both generations require a
/// provider to respect the terminal ordering barrier between prompts.
pub struct AcpTextSession<R, W> {
    transport: Option<AcpTransport<R, W>>,
    session_id: String,
    generation: ProtocolGeneration,
    started_turns: u64,
    first_prompt_counter: u64,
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
        let (generation, session_id) = tokio::select! {
            biased;
            () = cancel => return Err(TextSessionError::StartupCancelled),
            setup = async {
                let agent = transport.initialize(request_id(0), client).await?;
                let session = transport.new_session(request_id(1), cwd).await?;
                Ok::<_, TransportError>((agent.generation, session.session_id))
            } => setup?,
        };
        Self::adopt_initialized(transport, generation, session_id, 2)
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
            first_prompt_counter,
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
        let id = request_id(self.first_prompt_counter + self.started_turns);
        self.started_turns += 1;

        let mut stop_requested = false;
        let observed_stop = async {
            cancel.await;
            stop_requested = true;
        };
        let mut current_ids = HashSet::new();
        let mut id_bytes = self.previous_id_bytes;
        let mut invalid_message = false;
        let reason = transport
            .prompt_text_cancellable(id, &self.session_id, text, observed_stop, |chunk, id| {
                if invalid_message {
                    return;
                }
                if let Some(id) = id.filter(|id| !current_ids.contains(*id)) {
                    // ACP v2 message IDs are unique per message. Reject a
                    // previous-turn ID without forwarding stale text, but
                    // allow multiple chunks with this turn's same ID.
                    let exceeds_budget = id_bytes + id.len() > MAX_ASSISTANT_ID_BYTES
                        || self.previous_ids.len() + current_ids.len() >= MAX_ASSISTANT_MESSAGES;
                    if exceeds_budget || self.previous_ids.contains(id) {
                        invalid_message = true;
                        return;
                    }
                    id_bytes += id.len();
                    current_ids.insert(id.to_owned());
                }
                on_chunk(chunk, id);
            })
            .await?;
        if invalid_message {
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
mod tests;
