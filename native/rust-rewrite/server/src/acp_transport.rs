//! Bounded, data-only ACP over newline-delimited JSON-RPC 2.0.
//! The caller supplies the streams. This module cannot start an agent, run a
//! tool, or negotiate authentication. Permission callbacks are refused in
//! the default and process paths; an internal fixture-only exchange cannot
//! authorize any actual action.
use std::{
    fmt,
    future::{Future, pending},
    io,
    time::Duration,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Number, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::fixture_acp_permission::{self, FixturePermissionDecision, PendingFixturePermission};

struct PromptControl<'a> {
    cancel_grace: Duration,
    fixture_permission: Option<PendingFixturePermission<'a>>,
    observers: PromptObservers<'a>,
}

impl PromptControl<'_> {
    fn without_permission(cancel_grace: Duration) -> Self {
        Self {
            cancel_grace,
            fixture_permission: None,
            observers: PromptObservers::default(),
        }
    }
}

#[derive(Default)]
pub(crate) struct PromptObservers<'a> {
    pub(crate) on_plan: Option<PlanObserver<'a>>,
    /// A quick, nonblocking observation of a correlated ACP v2 prompt
    /// acknowledgement. It is not terminal evidence or a durable receipt.
    pub(crate) on_ack: Option<&'a mut (dyn FnMut() + Send)>,
}

pub const MAX_FRAME_BYTES: usize = 256 * 1024;
pub const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(10);
pub const FIRST_TYPED_REQUEST_ID: u64 = 1 << 30;
const INITIALIZE_FRAME_LIMIT: usize = 16;
const SESSION_NEW_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_CLOSE_FRAME_LIMIT: usize = 16;
const SESSION_CLOSE_ID_BYTES: usize = 128;
const RESTORE_TIMEOUT: Duration = Duration::from_secs(10);
const RESTORE_FRAME_LIMIT: usize = 1024;
const RESTORE_REPLAY_BYTES: usize = 256 * 1024;
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const PROMPT_FRAME_LIMIT: usize = 4096;
const PROMPT_INPUT_BYTES: usize = 32 * 1024;
const PROMPT_OUTPUT_BYTES: usize = 1024 * 1024;
const SESSION_ID_BYTES: usize = 4096;
const PLAN_ID_BYTES: usize = 512;
const PLAN_MAX_ENTRIES: usize = 128;
const PLAN_STEP_BYTES: usize = 4096;
const PLAN_SNAPSHOT_BYTES: usize = 32 * 1024;
const PLAN_PROMPT_BYTES: usize = 128 * 1024;
const PLAN_PROMPT_LIMIT: usize = 64;

pub(crate) type PlanObserver<'a> = &'a mut (dyn FnMut(PlanUpdate) + Send);

/// Keep the legacy singleton separate from arbitrary native plan IDs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlanIdentity {
    Legacy,
    Native(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanStepStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanEntry {
    pub step: String,
    pub status: PlanStepStatus,
}

/// Data only. A file URI is an opaque label, not authority or a request to
/// open, resolve, or fetch anything. Markdown is raw text, not rendered HTML.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlanContent {
    Items(Vec<PlanEntry>),
    Markdown(String),
    FileUri(String),
    UnknownType(String),
    Removed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanUpdate {
    pub identity: PlanIdentity,
    pub content: PlanContent,
}

fn parse_plan(
    generation: ProtocolGeneration,
    method: &str,
    update: &Value,
) -> Option<(PlanUpdate, usize)> {
    // ACP V1's optional extension for native PlanIds is not advertised by
    // this transport. The standard V1 singleton has no plan identity.
    let (identity, body, kind) = match (generation, method) {
        (ProtocolGeneration::V1, "plan") => (PlanIdentity::Legacy, update, "items"),
        (ProtocolGeneration::V2, "plan_update") => {
            let body = &update["plan"];
            let identity = PlanIdentity::Native(plan_id(&body["planId"])?);
            (identity, body, body["type"].as_str()?)
        }
        (ProtocolGeneration::V2, "plan_removed") => (
            PlanIdentity::Native(plan_id(&update["planId"])?),
            update,
            // Not a file, markdown, or future content variant.
            "",
        ),
        _ => return None,
    };
    let mut remaining = PLAN_SNAPSHOT_BYTES;
    if let PlanIdentity::Native(id) = &identity {
        remaining = remaining.checked_sub(id.len())?;
    }
    let mut charge = |text: &str, limit| {
        if text.len() > limit || text.contains('\0') {
            return None;
        }
        remaining = remaining.checked_sub(text.len())?;
        Some(())
    };
    let content = match kind {
        "items" => {
            let entries = body["entries"].as_array()?;
            if entries.len() > PLAN_MAX_ENTRIES {
                return None;
            }
            let mut plan = Vec::with_capacity(entries.len());
            for (index, entry) in entries.iter().enumerate() {
                let raw = entry["content"].as_str()?;
                charge(raw, PLAN_STEP_BYTES)?;
                let status = match entry["status"].as_str()? {
                    "in_progress" | "inProgress" => PlanStepStatus::InProgress,
                    "completed" => PlanStepStatus::Completed,
                    "cancelled" if generation == ProtocolGeneration::V2 => {
                        PlanStepStatus::Cancelled
                    }
                    _ => PlanStepStatus::Pending,
                };
                // Drop a malformed snapshot atomically: silently removing a
                // row is unsafe for replace semantics. Keep the original
                // display fallback for a well-formed blank step.
                let step = if raw.trim().is_empty() {
                    let label = format!("Step {}", index + 1);
                    charge(&label, PLAN_STEP_BYTES)?;
                    label
                } else {
                    raw.trim().to_owned()
                };
                plan.push(PlanEntry { step, status });
            }
            PlanContent::Items(plan)
        }
        "markdown" => {
            let text = body["content"].as_str()?;
            charge(text, PLAN_SNAPSHOT_BYTES)?;
            PlanContent::Markdown(text.to_owned())
        }
        "file" => {
            let uri = body["uri"].as_str()?;
            charge(uri, PLAN_STEP_BYTES)?;
            PlanContent::FileUri(uri.to_owned())
        }
        "" if method == "plan_removed" => PlanContent::Removed,
        unknown if !unknown.is_empty() && !unknown.chars().any(char::is_control) => {
            charge(unknown, 128)?;
            PlanContent::UnknownType(unknown.to_owned())
        }
        _ => return None,
    };
    Some((
        PlanUpdate { identity, content },
        PLAN_SNAPSHOT_BYTES - remaining,
    ))
}

fn plan_id(raw: &Value) -> Option<String> {
    let raw = raw.as_str()?;
    if raw.len() > PLAN_ID_BYTES || raw.chars().any(char::is_control) {
        return None;
    }
    let id = raw.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(Number),
    String(String),
}

#[derive(Clone, PartialEq)]
pub enum Frame {
    Request {
        id: RequestId,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Success {
        id: RequestId,
        result: Value,
    },
    Failure {
        id: Option<RequestId>,
        error: RpcFailure,
    },
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct RpcFailure {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    Io(io::ErrorKind),
    FrameTooLarge,
    IncompleteFrame,
    InvalidEnvelope,
    UnexpectedInitializeFrame,
    InitializationRejected,
    UnsupportedProtocol,
    InvalidInitializeResult,
    InitializeTimedOut,
    SessionNotInitialized,
    AlreadyInitialized,
    InvalidSessionRequest,
    InvalidSessionResult,
    SessionCreationRejected,
    UnexpectedSessionFrame,
    SessionCreationTimedOut,
    RestoreCapabilityNotAdvertised,
    RestoreRejected,
    RestoreTimedOut,
    RestoreLimitReached,
    CloseCapabilityNotAdvertised,
    InvalidCloseRequest,
    InvalidCloseResult,
    UnexpectedCloseFrame,
    CloseRejected,
    CloseTimedOut,
    CloseLimitReached,
    InvalidPromptRequest,
    InvalidPromptResult,
    UnexpectedPromptFrame,
    PromptRejected,
    PromptTimedOut,
    CancelTimedOut,
    PromptLimitReached,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Neither remote error messages nor raw frames belong in error output.
        write!(f, "ACP transport: {self:?}")
    }
}

impl std::error::Error for TransportError {}

type TransportResult<T> = Result<T, TransportError>;

#[derive(Deserialize)]
struct Envelope {
    jsonrpc: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    method: Option<String>,
    #[serde(default, deserialize_with = "present")]
    params: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error: Option<RpcFailure>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Decode a single line excluding its LF delimiter. A CR before LF is okay.
pub fn decode_frame(bytes: &[u8]) -> TransportResult<Frame> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(TransportError::FrameTooLarge);
    }
    if bytes.contains(&b'\n') {
        return Err(TransportError::InvalidEnvelope);
    }
    let wire: Envelope =
        serde_json::from_slice(bytes).map_err(|_| TransportError::InvalidEnvelope)?;
    if wire.jsonrpc != "2.0" {
        return Err(TransportError::InvalidEnvelope);
    }
    let parse_id = |id| serde_json::from_value(id).map_err(|_| TransportError::InvalidEnvelope);
    match (wire.method, wire.id, wire.params, wire.result, wire.error) {
        (Some(method), id, params, None, None)
            if !method.is_empty()
                && params
                    .as_ref()
                    .is_none_or(|value| value.is_object() || value.is_array()) =>
        {
            match id {
                Some(id) => Ok(Frame::Request {
                    id: parse_id(id)?,
                    method,
                    params,
                }),
                None => Ok(Frame::Notification { method, params }),
            }
        }
        (None, Some(id), None, Some(result), None) => Ok(Frame::Success {
            id: parse_id(id)?,
            result,
        }),
        (None, Some(id), None, None, Some(error)) => Ok(Frame::Failure {
            id: if id.is_null() {
                None
            } else {
                Some(parse_id(id)?)
            },
            error,
        }),
        _ => Err(TransportError::InvalidEnvelope),
    }
}

/// Encode one line including its trailing LF. The sink stops at the byte cap.
pub fn encode_frame(frame: &Frame) -> TransportResult<Vec<u8>> {
    #[derive(Serialize)]
    struct Output<'a> {
        jsonrpc: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<Option<&'a RequestId>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        method: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        params: Option<&'a Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<&'a Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a RpcFailure>,
    }

    let mut output = Output {
        jsonrpc: "2.0",
        id: None,
        method: None,
        params: None,
        result: None,
        error: None,
    };
    match frame {
        Frame::Request { id, method, params } => {
            output.id = Some(Some(id));
            output.method = Some(method);
            output.params = params.as_ref();
        }
        Frame::Notification { method, params } => {
            output.method = Some(method);
            output.params = params.as_ref();
        }
        Frame::Success { id, result } => {
            output.id = Some(Some(id));
            output.result = Some(result);
        }
        Frame::Failure { id, error } => {
            output.id = Some(id.as_ref());
            output.error = Some(error);
        }
    }
    if output.method.is_some_and(str::is_empty)
        || output
            .params
            .is_some_and(|value| !value.is_object() && !value.is_array())
    {
        return Err(TransportError::InvalidEnvelope);
    }
    struct BoundedOutput {
        bytes: Vec<u8>,
        overflow: bool,
    }
    impl io::Write for BoundedOutput {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_FRAME_BYTES - self.bytes.len() {
                self.overflow = true;
                return Err(io::Error::other("ACP frame bounds"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut encoded = BoundedOutput {
        bytes: Vec::new(),
        overflow: false,
    };
    serde_json::to_writer(&mut encoded, &output).map_err(|_| {
        if encoded.overflow {
            TransportError::FrameTooLarge
        } else {
            TransportError::InvalidEnvelope
        }
    })?;
    encoded.bytes.push(b'\n');
    Ok(encoded.bytes)
}

pub struct AcpTransport<R, W> {
    reader: R,
    writer: W,
    usable: bool,
    generation: Option<ProtocolGeneration>,
    initialize_id: Option<RequestId>,
    capabilities: AgentCapabilities,
    latest_session: Option<(String, RequestId)>,
    last_prompt_id: Option<RequestId>,
    last_close_id: Option<RequestId>,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> AcpTransport<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            usable: true,
            generation: None,
            initialize_id: None,
            capabilities: AgentCapabilities::default(),
            latest_session: None,
            last_prompt_id: None,
            last_close_id: None,
        }
    }

    /// Treat a failed reading/writing operation as terminal. A canceled
    /// read/write future also leaves the stream unusable rather than
    /// accidentally resuming in the middle of a frame.
    pub async fn read_frame(&mut self) -> TransportResult<Option<Frame>> {
        if !self.usable {
            return Err(TransportError::IncompleteFrame);
        }
        self.usable = false;
        let result = Self::read_buffered(&mut self.reader, &mut Vec::new()).await;
        self.usable = matches!(&result, Ok(Some(_)));
        result
    }

    // A select may drop this future without losing consumed partial bytes.
    // fill_buf is cancellation-safe; every successful consume has already
    // appended the bytes to the caller-owned buffer.
    async fn read_buffered(reader: &mut R, frame: &mut Vec<u8>) -> TransportResult<Option<Frame>> {
        loop {
            let buf = reader
                .fill_buf()
                .await
                .map_err(|e| TransportError::Io(e.kind()))?;
            if buf.is_empty() {
                return if frame.is_empty() {
                    Ok(None)
                } else {
                    Err(TransportError::IncompleteFrame)
                };
            }
            let delimiter = buf.iter().position(|&byte| byte == b'\n');
            let len = delimiter.unwrap_or(buf.len());
            if len > MAX_FRAME_BYTES - frame.len() {
                return Err(TransportError::FrameTooLarge);
            }
            frame.extend_from_slice(&buf[..len]);
            reader.consume(len + usize::from(delimiter.is_some()));
            if delimiter.is_some() {
                let decoded = decode_frame(frame)?;
                frame.clear();
                return Ok(Some(decoded));
            }
        }
    }

    pub async fn write_frame(&mut self, frame: &Frame) -> TransportResult<()> {
        if !self.usable {
            return Err(TransportError::IncompleteFrame);
        }
        let bytes = encode_frame(frame)?;
        self.usable = false;
        self.writer
            .write_all(&bytes)
            .await
            .map_err(|e| TransportError::Io(e.kind()))?;
        self.writer
            .flush()
            .await
            .map_err(|e| TransportError::Io(e.kind()))?;
        self.usable = true;
        Ok(())
    }

    /// Offer both pinned envelope shapes, but advertise no callbacks or client
    /// capabilities yet. Notifications before the response are discarded,
    /// and requests from an agent are rejected without invoking handlers.
    pub async fn initialize(
        &mut self,
        id: RequestId,
        client: &ClientInfo,
    ) -> TransportResult<AgentMetadata> {
        if self.generation.is_some() {
            return Err(TransportError::AlreadyInitialized);
        }
        let result = tokio::time::timeout(INITIALIZE_TIMEOUT, async {
            self.write_frame(&initialize_request(id.clone(), client))
                .await?;
            for _ in 0..INITIALIZE_FRAME_LIMIT {
                match self.read_frame().await? {
                    Some(Frame::Success {
                        id: response_id,
                        result,
                    }) if response_id == id => {
                        return negotiate(result);
                    }
                    Some(Frame::Failure {
                        id: Some(response_id),
                        ..
                    }) if response_id == id => {
                        return Err(TransportError::InitializationRejected);
                    }
                    Some(Frame::Notification { .. }) => (),
                    _ => return Err(TransportError::UnexpectedInitializeFrame),
                }
            }
            Err(TransportError::UnexpectedInitializeFrame)
        })
        .await
        .unwrap_or(Err(TransportError::InitializeTimedOut));
        if let Ok(metadata) = &result {
            self.generation = Some(metadata.generation);
            self.initialize_id = Some(id);
            self.capabilities = metadata.capabilities.clone();
        } else {
            self.usable = false;
        }
        result
    }

    /// Create a session on a previously initialized stream. This slice
    /// supplies no MCP servers and never answers inbound requests.
    pub async fn new_session(&mut self, id: RequestId, cwd: &str) -> TransportResult<SessionSetup> {
        let generation = self
            .generation
            .ok_or(TransportError::SessionNotInitialized)?;
        if self.initialize_id.as_ref() == Some(&id) || !valid_session_cwd(cwd) {
            return Err(TransportError::InvalidSessionRequest);
        }
        let result = tokio::time::timeout(SESSION_NEW_TIMEOUT, async {
            self.write_frame(&Frame::Request {
                id: id.clone(),
                method: "session/new".into(),
                // Pinned v1 requires an array. Pinned v2 allows omission, but
                // the original client always maps and includes its array.
                params: Some(json!({"cwd":cwd,"mcpServers":[]})),
            })
            .await?;
            for _ in 0..INITIALIZE_FRAME_LIMIT {
                match self.read_frame().await? {
                    Some(Frame::Success {
                        id: response_id,
                        result,
                    }) if response_id == id => return session_setup(result, generation),
                    Some(Frame::Failure {
                        id: Some(response_id),
                        ..
                    }) if response_id == id => return Err(TransportError::SessionCreationRejected),
                    Some(Frame::Notification { .. }) => (),
                    _ => return Err(TransportError::UnexpectedSessionFrame),
                }
            }
            Err(TransportError::UnexpectedSessionFrame)
        })
        .await
        .unwrap_or(Err(TransportError::SessionCreationTimedOut));
        match &result {
            Ok(session) => self.latest_session = Some((session.session_id.clone(), id)),
            Err(_) => self.usable = false,
        }
        result
    }

    /// Adopt a known session through the pinned ACP setup exchange. No filesystem
    /// access or process start occurs here; the caller owns the streams and cwd.
    /// Loading retains only inert text chunks observed before the correlated
    /// response. This is not a complete history reconstruction.
    pub async fn restore_session(
        &mut self,
        id: RequestId,
        session_id: &str,
        cwd: &str,
        mode: RestoreMode,
    ) -> TransportResult<RestoredSession> {
        let generation = self
            .generation
            .ok_or(TransportError::SessionNotInitialized)?;
        if !valid_session_cwd(cwd)
            || !valid_session_id(session_id)
            || self.initialize_id.as_ref() == Some(&id)
            || self
                .latest_session
                .as_ref()
                .is_some_and(|(_, last)| last == &id)
        {
            return Err(TransportError::InvalidSessionRequest);
        }
        if !match mode {
            RestoreMode::Load => self.capabilities.load_session,
            RestoreMode::Resume => self.capabilities.session_resume,
        } {
            return Err(TransportError::RestoreCapabilityNotAdvertised);
        }
        let mut params = json!({"sessionId": session_id, "cwd": cwd, "mcpServers": []});
        let method = match (generation, mode) {
            (ProtocolGeneration::V1, RestoreMode::Load) => "session/load",
            (ProtocolGeneration::V2, RestoreMode::Load) => {
                params["replayFrom"] = json!({"type":"start"});
                "session/resume"
            }
            (_, RestoreMode::Resume) => "session/resume",
        };
        let result = tokio::time::timeout(RESTORE_TIMEOUT, async {
            self.write_frame(&Frame::Request {
                id: id.clone(),
                method: method.into(),
                params: Some(params),
            })
            .await?;
            let mut text_chunks = Vec::new();
            let mut bytes_left = RESTORE_REPLAY_BYTES;
            for _ in 0..RESTORE_FRAME_LIMIT {
                match self.read_frame().await? {
                    Some(Frame::Success {
                        id: reply_id,
                        mut result,
                    }) if reply_id == id => {
                        let result_object = result
                            .as_object_mut()
                            .ok_or(TransportError::InvalidSessionResult)?;
                        if result_object
                            .get("sessionId")
                            .is_some_and(|returned| returned.as_str() != Some(session_id))
                            || result_object
                                .get("_meta")
                                .is_some_and(|meta| !meta.is_null() && !meta.is_object())
                        {
                            return Err(TransportError::InvalidSessionResult);
                        }
                        // Both pinned setup replies omit sessionId for an existing
                        // session, unlike NewSessionResponse.
                        result_object.insert("sessionId".into(), json!(session_id));
                        return Ok(RestoredSession {
                            setup: session_setup(result, generation)?,
                            text_chunks,
                        });
                    }
                    Some(Frame::Failure {
                        id: Some(reply_id), ..
                    }) if reply_id == id => {
                        return Err(TransportError::RestoreRejected);
                    }
                    Some(Frame::Notification { method, params })
                        if mode == RestoreMode::Load && method == "session/update" =>
                    {
                        let params = params.ok_or(TransportError::UnexpectedSessionFrame)?;
                        let receiving = params["sessionId"]
                            .as_str()
                            .ok_or(TransportError::UnexpectedSessionFrame)?;
                        if receiving != session_id {
                            continue;
                        }
                        if let Some(chunk) =
                            replay_text(&params["update"], generation, &mut bytes_left)?
                        {
                            text_chunks.push(chunk);
                        }
                    }
                    Some(Frame::Notification { .. }) => (),
                    // The client advertises no capabilities and never answers
                    // permission, filesystem, terminal, or other callbacks.
                    _ => return Err(TransportError::UnexpectedSessionFrame),
                }
            }
            Err(TransportError::RestoreLimitReached)
        })
        .await
        .unwrap_or(Err(TransportError::RestoreTimedOut));
        match &result {
            Ok(restored) => self.latest_session = Some((restored.setup.session_id.clone(), id)),
            Err(_) => self.usable = false,
        }
        result
    }

    /// Close only this stream's current session, and only when the peer
    /// advertised Close during initialization. This is neither process cleanup
    /// nor prompt cancellation. The caller must serialize exchanges and choose
    /// a stream-wide fresh ID; we also fence the known setup and most recent
    /// prompt/close IDs (raw frames and earlier IDs belong to the caller).
    ///
    /// After a request has been sent, only a correlated, strict successful
    /// reply clears the binding. Any uncertain exchange poisons the stream
    /// rather than retrying against a possibly already closed session.
    pub async fn close_session(&mut self, id: RequestId, session_id: &str) -> TransportResult<()> {
        self.generation
            .ok_or(TransportError::SessionNotInitialized)?;
        if !self.usable {
            return Err(TransportError::IncompleteFrame);
        }
        if !self.capabilities.session_close {
            return Err(TransportError::CloseCapabilityNotAdvertised);
        }
        if !self
            .latest_session
            .as_ref()
            .is_some_and(|(active, setup)| active == session_id && setup != &id)
            || self.initialize_id.as_ref() == Some(&id)
            || self.last_prompt_id.as_ref() == Some(&id)
            || self.last_close_id.as_ref() == Some(&id)
            || matches!(&id, RequestId::String(value) if value.trim().is_empty()
                || value.len() > SESSION_CLOSE_ID_BYTES || value.chars().any(char::is_control))
            || matches!(&id, RequestId::Number(value) if !value.is_i64() && !value.is_u64())
        {
            return Err(TransportError::InvalidCloseRequest);
        }
        self.last_close_id = Some(id.clone());
        // Both frame operations mark the transport unusable while pending.
        // There are no other suspension points in this exchange, so dropping
        // this future while an acknowledgment is outstanding also fails closed.
        let result = tokio::time::timeout(SESSION_CLOSE_TIMEOUT, async {
            self.write_frame(&Frame::Request {
                id: id.clone(),
                method: "session/close".into(),
                params: Some(json!({"sessionId": session_id})),
            })
            .await?;
            for _ in 0..SESSION_CLOSE_FRAME_LIMIT {
                match self.read_frame().await? {
                    Some(Frame::Success {
                        id: response_id,
                        result,
                    }) if response_id == id => {
                        let result = result
                            .as_object()
                            .ok_or(TransportError::InvalidCloseResult)?;
                        return if result.iter().all(|(key, value)| {
                            key == "_meta" && (value.is_null() || value.is_object())
                        }) {
                            Ok(())
                        } else {
                            Err(TransportError::InvalidCloseResult)
                        };
                    }
                    Some(Frame::Failure {
                        id: Some(response_id),
                        ..
                    }) if response_id == id => return Err(TransportError::CloseRejected),
                    // Ignore only bounded updates for this exact session.
                    // Never invoke a callback or surface its untrusted body.
                    Some(Frame::Notification { method, params })
                        if method == "session/update"
                            && params
                                .as_ref()
                                .and_then(|params| params["sessionId"].as_str())
                                == Some(session_id)
                            && params
                                .as_ref()
                                .is_some_and(|params| params["update"].is_object()) => {}
                    _ => return Err(TransportError::UnexpectedCloseFrame),
                }
            }
            Err(TransportError::CloseLimitReached)
        })
        .await
        .unwrap_or(Err(TransportError::CloseTimedOut));
        match &result {
            Ok(()) => self.latest_session = None,
            Err(_) => self.usable = false,
        }
        result
    }

    /// Only used by the crate's text-only runner to adopt an already prepared
    /// transport. Calls using raw endpoints still own their request ID sequence.
    pub(crate) fn matches_text_session(
        &self,
        generation: ProtocolGeneration,
        session_id: &str,
        first_prompt_id: u64,
    ) -> bool {
        let earlier = |id: &RequestId| matches!(id, RequestId::Number(number) if number.as_u64().is_some_and(|value| value < first_prompt_id));
        self.usable
            && self.generation == Some(generation)
            && self.initialize_id.as_ref().is_some_and(earlier)
            && self
                .latest_session
                .as_ref()
                .is_some_and(|(session, id)| session == session_id && earlier(id))
    }

    /// Submit a text-only prompt to this stream's most recently set up session.
    /// Delivers each matching assistant text chunk in order (not tool calls,
    /// thoughts, attachments or message replacements). The callback must be
    /// quick and nonblocking. If the turn fails, emitted chunks are partial.
    /// ACP v1 completes with the request's response; v2 requires both a
    /// correlated acknowledgement and an idle update for the same session.
    pub async fn prompt_text(
        &mut self,
        id: RequestId,
        session_id: &str,
        text: &str,
        on_chunk: impl FnMut(&str, Option<&str>),
    ) -> TransportResult<PromptStopReason> {
        self.prompt_text_cancellable(id, session_id, text, pending(), on_chunk)
            .await
    }

    /// When the supplied signal resolves, send one notification for the
    /// active prompt. The signal is never polled after an observed terminal
    /// state; a crossing completion still returns the peer's actual outcome.
    /// Cancellation alone is not acknowledgement. Accept any final text and
    /// require the same terminal evidence as for an uncancelled prompt.
    /// Permission/tool callbacks remain unsupported.
    pub async fn prompt_text_cancellable(
        &mut self,
        id: RequestId,
        session_id: &str,
        text: &str,
        cancel: impl Future<Output = ()>,
        on_chunk: impl FnMut(&str, Option<&str>),
    ) -> TransportResult<PromptStopReason> {
        self.prompt_text_observing(
            id,
            session_id,
            text,
            cancel,
            on_chunk,
            PromptObservers::default(),
        )
        .await
    }

    pub(crate) async fn prompt_text_observing(
        &mut self,
        id: RequestId,
        session_id: &str,
        text: &str,
        cancel: impl Future<Output = ()>,
        mut on_chunk: impl FnMut(&str, Option<&str>),
        observers: PromptObservers<'_>,
    ) -> TransportResult<PromptStopReason> {
        let cancel = std::pin::pin!(cancel);
        let mut control = PromptControl::without_permission(CANCEL_GRACE);
        control.observers = observers;
        self.exchange_prompt(id, session_id, text, cancel, &mut on_chunk, control)
            .await
    }

    pub(crate) async fn prompt_text_fixture_permission(
        &mut self,
        id: RequestId,
        session_id: &str,
        text: &str,
        cancel: impl Future<Output = ()>,
        mut on_chunk: impl FnMut(&str, Option<&str>),
        decision: PendingFixturePermission<'_>,
    ) -> TransportResult<PromptStopReason> {
        let cancel = std::pin::pin!(cancel);
        self.exchange_prompt(
            id,
            session_id,
            text,
            cancel,
            &mut on_chunk,
            PromptControl {
                cancel_grace: CANCEL_GRACE,
                fixture_permission: Some(decision),
                observers: PromptObservers::default(),
            },
        )
        .await
    }

    async fn exchange_prompt(
        &mut self,
        id: RequestId,
        session_id: &str,
        text: &str,
        mut cancel: std::pin::Pin<&mut impl Future<Output = ()>>,
        on_chunk: &mut impl FnMut(&str, Option<&str>),
        mut control: PromptControl<'_>,
    ) -> TransportResult<PromptStopReason> {
        let generation = self
            .generation
            .ok_or(TransportError::SessionNotInitialized)?;
        if !self
            .latest_session
            .as_ref()
            .is_some_and(|(active, request_id)| active == session_id && request_id != &id)
            || self.initialize_id.as_ref() == Some(&id)
            || text.is_empty()
            || text.len() > PROMPT_INPUT_BYTES
            || (control.fixture_permission.is_some()
                && (generation != ProtocolGeneration::V2
                    || session_id != fixture_acp_permission::SESSION))
        {
            return Err(TransportError::InvalidPromptRequest);
        }
        self.last_prompt_id = Some(id.clone());
        let result = tokio::time::timeout(PROMPT_TIMEOUT, async {
            self.write_frame(&Frame::Request {
                id: id.clone(),
                method: "session/prompt".into(),
                params: Some(
                    json!({"sessionId":session_id, "prompt":[{"type":"text","text":text}]}),
                ),
            })
            .await?;
            let mut ack = false;
            let mut idle = None;
            let mut budget = PROMPT_OUTPUT_BYTES;
            let mut plan_budget = PLAN_PROMPT_BYTES;
            let mut plan_limit = PLAN_PROMPT_LIMIT;
            let mut cancel_deadline = None;
            let mut permission_cancelled = false;
            let mut remaining_frames = PROMPT_FRAME_LIMIT;
            let mut buffer = Vec::new();
            while remaining_frames > 0 {
                enum Event {
                    Incoming(TransportResult<Option<Frame>>),
                    Cancel,
                    CancelExpired,
                }
                self.usable = false;
                let event = tokio::select! {
                    frame = Self::read_buffered(&mut self.reader, &mut buffer) => Event::Incoming(frame),
                    () = cancel.as_mut(), if cancel_deadline.is_none() && idle.is_none() => Event::Cancel,
                    () = async {
                        if let Some(deadline) = cancel_deadline {
                            tokio::time::sleep_until(deadline).await;
                        } else {
                            pending::<()>().await;
                        }
                    } => Event::CancelExpired,
                };
                let frame = match event {
                    Event::Cancel => {
                        self.usable = true;
                        let deadline = tokio::time::Instant::now() + control.cancel_grace;
                        tokio::time::timeout_at(deadline, self.write_frame(&Frame::Notification {
                            method: "session/cancel".into(),
                            params: Some(json!({"sessionId": session_id})),
                        })).await.map_err(|_| TransportError::CancelTimedOut)??;
                        cancel_deadline = Some(deadline);
                        continue;
                    }
                    Event::CancelExpired => return Err(TransportError::CancelTimedOut),
                    Event::Incoming(frame) => frame?,
                };
                remaining_frames -= 1;
                self.usable = frame.is_some();
                match frame {
                    Some(Frame::Success {
                        id: response_id,
                        result,
                    }) if response_id == id && !ack => {
                        if !result.is_object() {
                            return Err(TransportError::InvalidPromptResult);
                        }
                        if generation == ProtocolGeneration::V1 {
                            return prompt_stop_reason(&result, generation);
                        }
                        if !result["_meta"].is_null() && !result["_meta"].is_object() {
                            return Err(TransportError::InvalidPromptResult);
                        }
                        ack = true;
                        if let Some(on_ack) = control.observers.on_ack.take() {
                            on_ack();
                        }
                    }
                    Some(Frame::Failure {
                        id: Some(response_id),
                        ..
                    }) if response_id == id && !ack => return Err(TransportError::PromptRejected),
                    Some(Frame::Notification { method, params }) if method == "session/update" => {
                        let params = params.ok_or(TransportError::UnexpectedPromptFrame)?;
                        let receiving_session = params["sessionId"]
                            .as_str()
                            .ok_or(TransportError::UnexpectedPromptFrame)?;
                        if receiving_session != session_id || idle.is_some() {
                            continue;
                        }
                        let update = &params["update"];
                        match update["sessionUpdate"].as_str() {
                            Some("agent_message_chunk") => {
                                let content = &update["content"];
                                let kind = content["type"]
                                    .as_str()
                                    .ok_or(TransportError::UnexpectedPromptFrame)?;
                                if kind != "text" {
                                    continue;
                                }
                                let text = content["text"]
                                    .as_str()
                                    .ok_or(TransportError::UnexpectedPromptFrame)?;
                                let message_id = match &update["messageId"] {
                                    Value::Null if generation == ProtocolGeneration::V1 => None,
                                    Value::String(id)
                                        if !id.is_empty() && id.len() <= SESSION_ID_BYTES =>
                                    {
                                        Some(id.as_str())
                                    }
                                    _ => return Err(TransportError::UnexpectedPromptFrame),
                                };
                                budget = budget
                                    .checked_sub(text.len())
                                    .ok_or(TransportError::PromptLimitReached)?;
                                on_chunk(text, message_id);
                            }
                            Some(kind @ ("plan" | "plan_update" | "plan_removed")) => {
                                if let Some(on_plan) = control.observers.on_plan.as_mut()
                                    && plan_limit > 0
                                    && let Some((plan, size)) = parse_plan(generation, kind, update)
                                {
                                    if let Some(remaining) = plan_budget.checked_sub(size) {
                                        plan_budget = remaining;
                                        plan_limit -= 1;
                                        on_plan(plan);
                                    } else {
                                        // Stop forwarding plan events only, so
                                        // a partial plan history never resumes
                                        // and assistant text is not starved.
                                        plan_limit = 0;
                                    }
                                }
                            }
                            Some("state_update")
                                if generation == ProtocolGeneration::V2
                                    && update["state"] == "idle" =>
                            {
                                if !update["error"].is_null() {
                                    // Do not surface arbitrary peer error text or data.
                                    return Err(TransportError::PromptRejected);
                                }
                                idle = Some(prompt_stop_reason(update, generation)?);
                            }
                            Some(_) => (),
                            None => return Err(TransportError::UnexpectedPromptFrame),
                        }
                    }
                    Some(Frame::Notification { .. }) => (),
                    Some(Frame::Request { id: callback_id, method, params })
                        if control.fixture_permission.is_some()
                            && ack
                            && idle.is_none()
                            && fixture_acp_permission::is_expected(
                                session_id, &id, &callback_id, &method, params.as_ref(),
                            ) =>
                    {
                        let decision = control.fixture_permission.take().expect("guarded fixture decision");
                        if cancel_deadline.is_some() {
                            // The fixture sees the already-sent session/cancel.
                            // Never run the UI future or send a selection now.
                            permission_cancelled = true;
                            continue;
                        }
                        let duration = fixture_acp_permission::DECISION_TIMEOUT;
                        let decision = tokio::select! {
                            biased;
                            () = cancel.as_mut() => FixturePermissionDecision::Cancelled,
                            () = tokio::time::sleep(duration) => FixturePermissionDecision::Cancelled,
                            // Our generated peer is waiting for this one response.
                            // Refuse out-of-sequence input or disconnect before
                            // polling an otherwise ready permission UI decision.
                            _ = Self::read_buffered(&mut self.reader, &mut buffer) => {
                                return Err(TransportError::UnexpectedPromptFrame);
                            }
                            choice = decision => choice,
                        };
                        if !buffer.is_empty() {
                            return Err(TransportError::UnexpectedPromptFrame);
                        }
                        if decision == FixturePermissionDecision::Cancelled {
                            // This correlated callback response is the cancellation.
                            // Do not poll a completed signal or send a second reply.
                            permission_cancelled = true;
                            cancel_deadline = Some(tokio::time::Instant::now() + control.cancel_grace);
                        }
                        tokio::time::timeout(
                            control.cancel_grace,
                            self.write_frame(&fixture_acp_permission::response(callback_id, decision)),
                        )
                        .await
                        .map_err(|_| TransportError::CancelTimedOut)??;
                    }
                    // Reject all other inbound requests, including any repeated
                    // permission callback and filesystem/terminal callbacks.
                    _ => return Err(TransportError::UnexpectedPromptFrame),
                }
                if ack && let Some(stop) = idle {
                    if (control.fixture_permission.is_some() || permission_cancelled)
                        && stop != PromptStopReason::Cancelled
                    {
                        return Err(TransportError::UnexpectedPromptFrame);
                    }
                    return Ok(stop);
                }
            }
            Err(TransportError::PromptLimitReached)
        })
        .await
        .unwrap_or(Err(TransportError::PromptTimedOut));
        if result.is_err() {
            self.usable = false;
        }
        result
    }
}

fn valid_session_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= SESSION_ID_BYTES && !value.contains('\0')
}

fn valid_session_cwd(value: &str) -> bool {
    std::path::Path::new(value).is_absolute() && !value.contains('\0') && value.len() <= 16 * 1024
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreMode {
    /// Reattach without requesting replay.
    Resume,
    /// Ask for replay from the beginning in the upstream protocol.
    Load,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayAuthor {
    User,
    Assistant,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReplayTextChunk {
    pub author: ReplayAuthor,
    pub message_id: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoredSession {
    pub setup: SessionSetup,
    /// Same-session plain text chunks received before the reply, not complete
    /// history. In particular message upserts, tools, plans and late replay
    /// are not projected here.
    pub text_chunks: Vec<ReplayTextChunk>,
}

fn replay_text(
    update: &Value,
    generation: ProtocolGeneration,
    bytes_left: &mut usize,
) -> TransportResult<Option<ReplayTextChunk>> {
    let error = TransportError::UnexpectedSessionFrame;
    let author = match update["sessionUpdate"].as_str().ok_or(error)? {
        "agent_message_chunk" => ReplayAuthor::Assistant,
        "user_message_chunk" => ReplayAuthor::User,
        _ => return Ok(None),
    };
    let content = &update["content"];
    if content["type"].as_str().ok_or(error)? != "text" {
        return Ok(None);
    }
    let message_id = match &update["messageId"] {
        Value::Null if generation == ProtocolGeneration::V1 => None,
        Value::String(value) if valid_session_id(value) => Some(value),
        _ => return Err(error),
    };
    let text = content["text"].as_str().ok_or(error)?;
    *bytes_left = bytes_left
        .checked_sub(text.len() + message_id.map_or(0, String::len))
        .ok_or(TransportError::RestoreLimitReached)?;
    Ok(Some(ReplayTextChunk {
        author,
        message_id: message_id.cloned(),
        text: text.into(),
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PromptStopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    /// Open-ended in v2. Do not surface arbitrary protocol extensions here.
    Other,
}

fn prompt_stop_reason(
    result: &Value,
    generation: ProtocolGeneration,
) -> TransportResult<PromptStopReason> {
    Ok(match &result["stopReason"] {
        Value::Null if generation == ProtocolGeneration::V2 => PromptStopReason::EndTurn,
        Value::String(reason) => match reason.as_str() {
            "end_turn" => PromptStopReason::EndTurn,
            "max_tokens" => PromptStopReason::MaxTokens,
            "max_turn_requests" => PromptStopReason::MaxTurnRequests,
            "refusal" => PromptStopReason::Refusal,
            "cancelled" => PromptStopReason::Cancelled,
            // The pinned provider adapter treats the v2 "error" extension
            // as a failed turn even when no structured error was supplied.
            "error" if generation == ProtocolGeneration::V2 => {
                return Err(TransportError::PromptRejected);
            }
            _ if generation == ProtocolGeneration::V2 => PromptStopReason::Other,
            _ => return Err(TransportError::InvalidPromptResult),
        },
        _ => return Err(TransportError::InvalidPromptResult),
    })
}

/// Display/configuration metadata with no production option application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSetup {
    pub session_id: String,
    pub legacy_modes: Option<LegacyModes>,
    pub config_options: Vec<SessionConfigOption>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LegacyModes {
    pub current_mode_id: String,
    pub available_modes: Vec<LegacyMode>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct LegacyMode {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionConfigOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub category: Option<String>,
    pub value: SessionConfigValue,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionConfigValue {
    Boolean(bool),
    Select {
        current: String,
        choices: Vec<SelectChoice>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SelectChoice {
    Item(ChoiceItem),
    Group {
        id: String,
        name: String,
        options: Vec<ChoiceItem>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct ChoiceItem {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

pub(crate) fn session_setup(
    result: Value,
    generation: ProtocolGeneration,
) -> TransportResult<SessionSetup> {
    let failure = TransportError::InvalidSessionResult;
    let session_id = result["sessionId"]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= SESSION_ID_BYTES)
        .ok_or(failure)?
        .to_owned();
    let legacy_modes = if generation == ProtocolGeneration::V1 {
        result
            .get("modes")
            .filter(|value| !value.is_null())
            .map(|value| LegacyModes::deserialize(value).map_err(|_| failure))
            .transpose()?
    } else {
        None
    };
    let mut config_options = Vec::new();
    if let Some(options) = result.get("configOptions")
        && !(options.is_null() && generation == ProtocolGeneration::V1)
    {
        for option in options.as_array().ok_or(failure)? {
            let kind = option["type"].as_str().ok_or(failure)?;
            // The pinned V2 decoder accepts and drops future option types.
            if !matches!(kind, "boolean" | "select") && generation == ProtocolGeneration::V2 {
                continue;
            }
            let id_key = if generation == ProtocolGeneration::V1 {
                "id"
            } else {
                "configId"
            };
            let group_key = if generation == ProtocolGeneration::V1 {
                "group"
            } else {
                "groupId"
            };
            let string = |value: &Value| value.as_str().map(str::to_owned).ok_or(failure);
            let optional_string = |value: &Value| {
                if value.is_null() {
                    Ok(None)
                } else {
                    string(value).map(Some)
                }
            };
            let value = match kind {
                "boolean" => {
                    SessionConfigValue::Boolean(option["currentValue"].as_bool().ok_or(failure)?)
                }
                "select" => {
                    let choices = option["options"].as_array().ok_or(failure)?;
                    let grouped = choices
                        .first()
                        .is_some_and(|choice| choice.get(group_key).is_some());
                    let choices = choices
                        .iter()
                        .map(|choice| {
                            if grouped {
                                Ok(SelectChoice::Group {
                                    id: string(&choice[group_key])?,
                                    name: string(&choice["name"])?,
                                    options: Vec::<ChoiceItem>::deserialize(&choice["options"])
                                        .map_err(|_| failure)?,
                                })
                            } else {
                                ChoiceItem::deserialize(choice)
                                    .map(SelectChoice::Item)
                                    .map_err(|_| failure)
                            }
                        })
                        .collect::<TransportResult<_>>()?;
                    SessionConfigValue::Select {
                        current: string(&option["currentValue"])?,
                        choices,
                    }
                }
                _ => return Err(failure),
            };
            config_options.push(SessionConfigOption {
                id: string(&option[id_key])?,
                name: string(&option["name"])?,
                description: optional_string(&option["description"])?,
                category: optional_string(&option["category"])?,
                value,
            });
        }
    }
    Ok(SessionSetup {
        session_id,
        legacy_modes,
        config_options,
    })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

pub fn initialize_request(id: RequestId, client: &ClientInfo) -> Frame {
    Frame::Request {
        id,
        method: "initialize".into(),
        params: Some(json!({
            "protocolVersion": 2,
            "info": client,
            "capabilities": {},
            "clientInfo": client,
            "clientCapabilities": {},
        })),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolGeneration {
    V1,
    V2,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentMetadata {
    pub generation: ProtocolGeneration,
    pub protocol_version: u16,
    pub info: Option<ClientInfo>,
    pub capabilities: AgentCapabilities,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgentCapabilities {
    pub load_session: bool,
    pub session_list: bool,
    pub session_resume: bool,
    pub session_close: bool,
    pub session_delete: bool,
    pub session_fork: bool,
    pub additional_directories: bool,
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
    pub mcp_stdio: bool,
    pub mcp_http: bool,
    pub mcp_sse: bool,
    pub mcp_acp: bool,
    pub providers: bool,
}

/// Known V1 response shapes can legitimately report version 2. Select the
/// generation by the shape as the original client does, while refusing future
/// versions this implementation has not been checked against.
pub fn negotiate(result: Value) -> TransportResult<AgentMetadata> {
    let result = as_object(&result)?;
    let version = result
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .ok_or(TransportError::InvalidInitializeResult)?;
    if !matches!(version, 1 | 2) {
        return Err(TransportError::UnsupportedProtocol);
    }
    let mut caps = AgentCapabilities::default();
    let (generation, info) = if let Some(info) = result.get("info") {
        let agent = parse_field(info)?;
        let capability = object_field(Some(result), "capabilities", false)?;
        let session = object_field(capability, "session", true)?;
        let prompt = object_field(session, "prompt", true)?;
        let mcp = object_field(session, "mcp", true)?;
        caps.load_session = session.is_some();
        caps.session_list = session.is_some();
        caps.session_resume = session.is_some();
        caps.session_close = session.is_some();
        caps.session_delete = object_field(session, "delete", true)?.is_some();
        caps.session_fork = object_field(session, "fork", true)?.is_some();
        caps.additional_directories =
            object_field(session, "additionalDirectories", true)?.is_some();
        caps.audio = object_field(prompt, "audio", true)?.is_some();
        caps.image = object_field(prompt, "image", true)?.is_some();
        caps.embedded_context = object_field(prompt, "embeddedContext", true)?.is_some();
        caps.mcp_stdio = object_field(mcp, "stdio", true)?.is_some();
        caps.mcp_http = object_field(mcp, "http", true)?.is_some();
        caps.mcp_acp = object_field(mcp, "acp", true)?.is_some();
        caps.providers = object_field(capability, "providers", true)?.is_some();
        (ProtocolGeneration::V2, Some(agent))
    } else {
        let capability = object_field(Some(result), "agentCapabilities", false)?;
        let session = object_field(capability, "sessionCapabilities", false)?;
        let prompt = object_field(capability, "promptCapabilities", false)?;
        let mcp = object_field(capability, "mcpCapabilities", false)?;
        caps.load_session = bool_field(capability, "loadSession")?;
        caps.session_list = object_field(session, "list", true)?.is_some();
        caps.session_resume = object_field(session, "resume", true)?.is_some();
        caps.session_close = object_field(session, "close", true)?.is_some();
        caps.session_delete = object_field(session, "delete", true)?.is_some();
        caps.session_fork = object_field(session, "fork", true)?.is_some();
        caps.additional_directories =
            object_field(session, "additionalDirectories", true)?.is_some();
        caps.image = bool_field(prompt, "image")?;
        caps.audio = bool_field(prompt, "audio")?;
        caps.embedded_context = bool_field(prompt, "embeddedContext")?;
        caps.mcp_http = bool_field(mcp, "http")?;
        caps.mcp_sse = bool_field(mcp, "sse")?;
        caps.mcp_acp = bool_field(mcp, "acp")?;
        caps.providers = object_field(capability, "providers", true)?.is_some();
        let info = result
            .get("agentInfo")
            .filter(|value| !value.is_null())
            .map(parse_field)
            .transpose()?;
        (ProtocolGeneration::V1, info)
    };
    Ok(AgentMetadata {
        generation,
        protocol_version: version as u16,
        info,
        capabilities: caps,
    })
}

fn parse_field<T: DeserializeOwned>(value: &Value) -> TransportResult<T> {
    T::deserialize(value).map_err(|_| TransportError::InvalidInitializeResult)
}

fn as_object(value: &Value) -> TransportResult<&Map<String, Value>> {
    value
        .as_object()
        .ok_or(TransportError::InvalidInitializeResult)
}

fn object_field<'a>(
    parent: Option<&'a Map<String, Value>>,
    key: &str,
    nullable: bool,
) -> TransportResult<Option<&'a Map<String, Value>>> {
    parent
        .and_then(|obj| obj.get(key))
        .filter(|v| !(nullable && v.is_null()))
        .map(as_object)
        .transpose()
}

fn bool_field(parent: Option<&Map<String, Value>>, key: &str) -> TransportResult<bool> {
    match parent.and_then(|obj| obj.get(key)) {
        None => Ok(false),
        Some(value) => value
            .as_bool()
            .ok_or(TransportError::InvalidInitializeResult),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{BufReader, duplex, split};

    fn client_info() -> ClientInfo {
        ClientInfo {
            name: "t3-code".into(),
            version: "0.1.0".into(),
            title: None,
        }
    }

    #[test]
    fn strictly_decodes_envelopes_and_preserves_id_types_and_result_null() {
        let numeric = RequestId::Number(1.into());
        assert!(matches!(
            decode_frame(br#"{"jsonrpc":"2.0","id":1,"result":null}"#),
            Ok(Frame::Success { id, result: Value::Null }) if id == numeric
        ));
        assert!(matches!(
            decode_frame(br#"{"jsonrpc":"2.0","id":"1","result":null}"#),
            Ok(Frame::Success { id: RequestId::String(id), .. }) if id == "1"
        ));
        assert!(matches!(
            decode_frame(br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"bad"}}"#),
            Ok(Frame::Failure { id: None, .. })
        ));
        for malformed in [
            r#"{"id":1,"method":"initialize"}"#,
            r#"{"jsonrpc":"1.0","id":1,"method":"initialize"}"#,
            r#"{"jsonrpc":"2.0","id":null,"method":"initialize"}"#,
            r#"{"jsonrpc":"2.0","id":1,"id":2,"result":null}"#,
            r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"code":-1,"message":"x"}}"#,
            r#"{"jsonrpc":"2.0","method":"notify","params":"not structured"}"#,
        ] {
            assert!(matches!(
                decode_frame(malformed.as_bytes()),
                Err(TransportError::InvalidEnvelope)
            ));
        }
    }

    #[tokio::test]
    async fn streaming_frame_bounds_fail_closed_and_accept_split_crlf() {
        let over = vec![b' '; MAX_FRAME_BYTES + 1];
        let mut transport = AcpTransport::new(BufReader::new(over.as_slice()), tokio::io::sink());
        assert!(matches!(
            transport.read_frame().await,
            Err(TransportError::FrameTooLarge)
        ));
        assert!(matches!(
            transport.read_frame().await,
            Err(TransportError::IncompleteFrame)
        ));
        let truncated = b"{".as_slice();
        let mut transport = AcpTransport::new(BufReader::new(truncated), tokio::io::sink());
        assert!(matches!(
            transport.read_frame().await,
            Err(TransportError::IncompleteFrame)
        ));

        let frame = Frame::Notification {
            method: "fixture/test".into(),
            params: Some(json!({"value":"🦀"})),
        };
        let mut encoded = encode_frame(&frame).unwrap();
        encoded.insert(encoded.len() - 1, b'\r');
        let reader = BufReader::with_capacity(2, encoded.as_slice());
        let mut transport = AcpTransport::new(reader, tokio::io::sink());
        assert!(
            transport
                .read_frame()
                .await
                .unwrap()
                .is_some_and(|value| value == frame)
        );
        assert!(transport.read_frame().await.unwrap().is_none());

        let oversized = Frame::Success {
            id: RequestId::Number(1.into()),
            result: Value::String("x".repeat(MAX_FRAME_BYTES)),
        };
        assert!(matches!(
            encode_frame(&oversized),
            Err(TransportError::FrameTooLarge)
        ));
    }

    #[tokio::test]
    async fn initializes_over_duplex_using_pinned_replay_shapes() {
        // Exact first records from the original acp_elicitation semantic replay.
        let records: Vec<Value> = include_str!("../fixtures/acp-initialize-replay.ndjson")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records[0]["protocol"], "acp.ndjson-jsonrpc");
        let id = RequestId::Number(FIRST_TYPED_REQUEST_ID.into());
        let (client, peer) = duplex(2048);
        let (read, write) = split(client);
        let mut transport = AcpTransport::new(BufReader::new(read), write);
        let simulated_peer = async {
            let (read, write) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(read), write);
            let Some(Frame::Request {
                id: received,
                method,
                params: Some(params),
            }) = peer.read_frame().await.unwrap()
            else {
                panic!("expected initialize request")
            };
            assert_eq!(received, id);
            assert_eq!(method, records[1]["frame"]["method"]);
            assert_eq!(
                params["protocolVersion"],
                records[1]["frame"]["params"]["protocolVersion"]
            );
            assert_eq!(params["info"], params["clientInfo"]);
            assert_eq!(params["capabilities"], json!({}));
            assert_eq!(params["clientCapabilities"], json!({}));
            peer.write_frame(&Frame::Success {
                id: received,
                result: records[2]["frame"]["result"].clone(),
            })
            .await
            .unwrap();
        };
        let info = client_info();
        let (metadata, ()) = tokio::join!(transport.initialize(id.clone(), &info), simulated_peer);
        let metadata = metadata.unwrap();
        assert_eq!(metadata.generation, ProtocolGeneration::V1);
        assert_eq!(metadata.protocol_version, 1);
        assert_eq!(metadata.info.unwrap().name, "generic-acp-replay");
        assert!(metadata.capabilities.load_session);
        assert!(metadata.capabilities.embedded_context);
        assert!(metadata.capabilities.mcp_http);
        assert!(metadata.capabilities.mcp_sse);
        assert!(!metadata.capabilities.image);
    }

    #[test]
    fn normalizes_v2_capabilities_and_accepts_v1_peer_reporting_two() {
        let v2 = negotiate(json!({
            "protocolVersion":2, "info":{"name":"fixture","version":"1"},
            "capabilities":{"session":{"prompt":{"image":{}, "audio":null},
                "mcp":{"acp":{},"stdio":{}},"fork":{}, "delete":{}},"providers":{}},
        }))
        .unwrap();
        assert_eq!(v2.generation, ProtocolGeneration::V2);
        assert!(v2.capabilities.image && !v2.capabilities.audio);
        assert!(v2.capabilities.mcp_acp && v2.capabilities.mcp_stdio);
        assert!(
            v2.capabilities.load_session
                && v2.capabilities.session_resume
                && v2.capabilities.session_fork
        );
        assert!(v2.capabilities.session_delete && v2.capabilities.providers);

        let legacy =
            negotiate(json!({"protocolVersion":2, "agentInfo":{"name":"fixture","version":"1"}}))
                .unwrap();
        assert_eq!(legacy.generation, ProtocolGeneration::V1);
        assert_eq!(legacy.protocol_version, 2);
        assert!(matches!(
            negotiate(json!({"protocolVersion":42})),
            Err(TransportError::UnsupportedProtocol)
        ));
        assert!(matches!(
            negotiate(
                json!({"protocolVersion":2,"info":{"name":"x","version":"1"},"capabilities":{"session":true}})
            ),
            Err(TransportError::InvalidInitializeResult)
        ));
    }

    #[tokio::test]
    async fn rejects_callbacks_mismatched_ids_and_redacts_peer_failure() {
        for (wire, expected) in [
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"session/request_permission","params":{}}"#,
                TransportError::UnexpectedInitializeFrame,
            ),
            (
                r#"{"jsonrpc":"2.0","id":"1","result":{"protocolVersion":1}}"#,
                TransportError::UnexpectedInitializeFrame,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1,"message":"PRIVATE_BODY"}}"#,
                TransportError::InitializationRejected,
            ),
        ] {
            let bytes = format!("{wire}\n");
            let mut transport =
                AcpTransport::new(BufReader::new(bytes.as_bytes()), tokio::io::sink());
            let error = transport
                .initialize(RequestId::Number(1.into()), &client_info())
                .await
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("PRIVATE_BODY"));
        }
    }

    fn fixture_workspace() -> &'static str {
        if cfg!(windows) {
            r"C:\fixture-workspace"
        } else {
            "/fixture-workspace"
        }
    }

    #[tokio::test]
    async fn creates_pinned_replay_session_after_correlated_initialization() {
        let records: Vec<Value> = include_str!("../fixtures/acp-session-new-replay.ndjson")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let init_id = RequestId::Number(FIRST_TYPED_REQUEST_ID.into());
        let session_id = RequestId::String("test-new-session".into());
        let (client, peer) = duplex(4096);
        let (read, write) = split(client);
        let mut transport = AcpTransport::new(BufReader::new(read), write);
        let simulated_peer = async {
            let (read, write) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(read), write);
            for (request, response, expected_id) in
                [(1, 2, init_id.clone()), (3, 4, session_id.clone())]
            {
                let Some(Frame::Request {
                    id,
                    method,
                    params: Some(params),
                }) = peer.read_frame().await.unwrap()
                else {
                    panic!("expected request")
                };
                assert_eq!(id, expected_id);
                assert_eq!(method, records[request]["frame"]["method"]);
                if request == 3 {
                    assert_eq!(records[request]["frame"]["params"]["cwd"], "<workspace>");
                    assert_eq!(params, json!({"cwd":fixture_workspace(),"mcpServers":[]}));
                }
                peer.write_frame(&Frame::Success {
                    id,
                    result: records[response]["frame"]["result"].clone(),
                })
                .await
                .unwrap();
            }
        };
        let client = async {
            assert_eq!(
                transport
                    .new_session(session_id.clone(), fixture_workspace())
                    .await
                    .unwrap_err(),
                TransportError::SessionNotInitialized
            );
            let info = client_info();
            transport.initialize(init_id.clone(), &info).await.unwrap();
            assert_eq!(
                transport
                    .initialize(init_id.clone(), &info)
                    .await
                    .unwrap_err(),
                TransportError::AlreadyInitialized
            );
            assert_eq!(
                transport
                    .new_session(session_id.clone(), "relative")
                    .await
                    .unwrap_err(),
                TransportError::InvalidSessionRequest
            );
            transport
                .new_session(session_id.clone(), fixture_workspace())
                .await
                .unwrap()
        };
        let (session, ()) = tokio::join!(client, simulated_peer);
        assert_eq!(
            session.session_id,
            records[4]["frame"]["result"]["sessionId"]
        );
        assert!(session.legacy_modes.is_none() && session.config_options.is_empty());
    }

    #[test]
    fn handles_session_generation_specific_capabilities() {
        let v1 = session_setup(
            json!({"sessionId":"one","configOptions":null,"modes":{
                "currentModeId":"default","availableModes":[{"id":"default","name":"Default"}],
            }}),
            ProtocolGeneration::V1,
        )
        .unwrap();
        assert_eq!(v1.legacy_modes.unwrap().current_mode_id, "default");
        let v2 = session_setup(
            json!({"sessionId":"two","configOptions":[{
                "configId":"toggle","name":"Toggle","type":"boolean","currentValue":false,
            },{
                "configId":"model","name":"Model","type":"select","currentValue":"x",
                "options":[{"groupId":"group","name":"Group","options":[{"value":"x","name":"X"}]}],
            },{
                "configId":"future","name":"Future","type":"future",
            }]}),
            ProtocolGeneration::V2,
        )
        .unwrap();
        assert_eq!(v2.config_options.len(), 2);
        assert_eq!(
            v2.config_options[0].value,
            SessionConfigValue::Boolean(false)
        );
        assert!(
            matches!(&v2.config_options[1].value, SessionConfigValue::Select { choices, .. }
            if matches!(&choices[..], [SelectChoice::Group {id, ..}] if id == "group"))
        );
        assert!(matches!(
            session_setup(
                json!({"sessionId":"x","configOptions":null}),
                ProtocolGeneration::V2
            ),
            Err(TransportError::InvalidSessionResult)
        ));
        assert!(matches!(
            session_setup(json!({"sessionId":42}), ProtocolGeneration::V1),
            Err(TransportError::InvalidSessionResult)
        ));
    }

    #[tokio::test]
    async fn rejects_mismatched_denied_callback_and_truncated_session_responses() {
        let init = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#;
        for (wire, expected) in [
            ("{", TransportError::IncompleteFrame),
            (
                "{\"jsonrpc\":\"2.0\",\"id\":\"2\",\"result\":{\"sessionId\":\"x\"}}\n",
                TransportError::UnexpectedSessionFrame,
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/request_permission\"}\n",
                TransportError::UnexpectedSessionFrame,
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-1,\"message\":\"PRIVATE_BODY\"}}\n",
                TransportError::SessionCreationRejected,
            ),
        ] {
            let bytes = format!("{init}\n{wire}");
            let mut transport =
                AcpTransport::new(BufReader::new(bytes.as_bytes()), tokio::io::sink());
            transport
                .initialize(RequestId::Number(1.into()), &client_info())
                .await
                .unwrap();
            let error = transport
                .new_session(RequestId::Number(2.into()), fixture_workspace())
                .await
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("PRIVATE_BODY"));
        }
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    use tokio::io::{BufReader, duplex, split};

    fn setup_input(version: u8) -> Vec<u8> {
        let init = if version == 1 {
            json!({"protocolVersion":1})
        } else {
            json!({"protocolVersion":2, "info":{"name":"fixture","version":"1"}})
        };
        format!(
            "{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"result":init}),
            json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"registry-replay-session-1"}}),
        )
        .into_bytes()
    }

    fn id(value: u64) -> RequestId {
        RequestId::Number(value.into())
    }

    fn info() -> ClientInfo {
        ClientInfo {
            name: "t3-code".into(),
            version: "0.1.0".into(),
            title: None,
        }
    }

    async fn setup<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
        transport: &mut AcpTransport<R, W>,
    ) -> String {
        transport.initialize(id(1), &info()).await.unwrap();
        let cwd = if cfg!(windows) {
            r"C:\fixture"
        } else {
            "/fixture"
        };
        transport.new_session(id(2), cwd).await.unwrap().session_id
    }

    fn notification(session: &str, update: Value) -> Frame {
        Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId":session,"update":update})),
        }
    }

    fn chunk(session: &str, message_id: &str, text: &str) -> Frame {
        notification(
            session,
            json!({
                "sessionUpdate":"agent_message_chunk",
                "messageId":message_id, "content":{"type":"text","text":text}
            }),
        )
    }

    async fn read_peer(reader: &mut (impl AsyncBufRead + Unpin)) -> Frame {
        let mut line = Vec::new();
        timeout_test(reader.read_until(b'\n', &mut line))
            .await
            .unwrap();
        decode_frame(line.strip_suffix(b"\n").unwrap()).unwrap()
    }

    async fn timeout_test<T>(f: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(2), f)
            .await
            .expect("test peer stalled")
    }

    fn close_setup_input(version: u8) -> Vec<u8> {
        let init = if version == 1 {
            json!({"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"close":{}}}})
        } else {
            json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"},
                "capabilities":{"session":{}}})
        };
        format!(
            "{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"result":init}),
            json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"registry-replay-session-1"}}),
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn close_is_exactly_one_correlated_request_in_both_protocol_generations() {
        const SESSION: &str = "registry-replay-session-1";
        for (version, result) in [(1, json!({})), (2, json!({"_meta":{"ignored":true}}))] {
            let (client, peer) = duplex(4096);
            let (reader, writer) = split(client);
            let mut transport = AcpTransport::new(BufReader::with_capacity(5, reader), writer);
            let (peer_read, mut peer_write) = split(peer);
            let mut incoming = BufReader::new(peer_read);
            let close_id = RequestId::String("fixture-close".into());
            let stub = async {
                peer_write
                    .write_all(&close_setup_input(version))
                    .await
                    .unwrap();
                for (name, expected) in [("initialize", 1), ("session/new", 2)] {
                    assert!(matches!(read_peer(&mut incoming).await,
                        Frame::Request {method, id: actual, ..} if method == name && actual == id(expected)));
                }
                assert!(matches!(
                    read_peer(&mut incoming).await,
                    Frame::Request { id, method, params }
                        if id == close_id && method == "session/close"
                            && params == Some(json!({"sessionId":SESSION}))
                ));
                // A same-session update is not completion.
                for frame in [
                    notification(SESSION, json!({"sessionUpdate":"fixture-ignored"})),
                    Frame::Success {
                        id: close_id.clone(),
                        result,
                    },
                ] {
                    peer_write
                        .write_all(&encode_frame(&frame).unwrap())
                        .await
                        .unwrap();
                }
                let mut extra = Vec::new();
                assert_eq!(
                    timeout_test(incoming.read_until(b'\n', &mut extra))
                        .await
                        .unwrap(),
                    0
                );
            };
            let client = async {
                assert_eq!(setup(&mut transport).await, SESSION);
                for (stale_id, wrong_session) in
                    [(id(1), SESSION), (id(2), SESSION), (id(3), "foreign")]
                {
                    assert_eq!(
                        transport.close_session(stale_id, wrong_session).await,
                        Err(TransportError::InvalidCloseRequest)
                    );
                }
                transport
                    .close_session(close_id.clone(), SESSION)
                    .await
                    .unwrap();
                assert!(transport.latest_session.is_none());
                assert!(transport.usable);
                assert_eq!(
                    transport.close_session(close_id.clone(), SESSION).await,
                    Err(TransportError::InvalidCloseRequest)
                );
                assert_eq!(
                    transport
                        .prompt_text(id(4), SESSION, "not sent", |_, _| {})
                        .await,
                    Err(TransportError::InvalidPromptRequest),
                );
                drop(transport);
            };
            tokio::join!(stub, client);
        }
    }

    #[tokio::test]
    async fn close_refusal_is_local_when_capability_or_requested_binding_is_wrong() {
        let input = setup_input(1);
        let mut unsupported = AcpTransport::new(BufReader::new(input.as_slice()), Vec::new());
        let session = setup(&mut unsupported).await;
        let before = unsupported.writer.len();
        assert_eq!(
            unsupported.close_session(id(3), &session).await,
            Err(TransportError::CloseCapabilityNotAdvertised)
        );
        assert_eq!(unsupported.writer.len(), before);
        assert!(unsupported.usable);

        let mut input = close_setup_input(1);
        let previous = Frame::Success {
            id: id(3),
            result: json!({"stopReason":"end_turn"}),
        };
        input.extend(encode_frame(&previous).unwrap());
        let mut supported = AcpTransport::new(BufReader::new(input.as_slice()), Vec::new());
        let session = setup(&mut supported).await;
        supported
            .prompt_text(id(3), &session, "fixture", |_, _| {})
            .await
            .unwrap();
        let before = supported.writer.len();
        for invalid in [
            id(3),
            RequestId::String(" ".into()),
            RequestId::String("x".repeat(129)),
        ] {
            assert_eq!(
                supported.close_session(invalid, &session).await,
                Err(TransportError::InvalidCloseRequest)
            );
        }
        assert_eq!(supported.writer.len(), before);
        assert!(supported.usable);
    }

    #[tokio::test]
    async fn ambiguous_close_preserves_binding_but_cannot_retry_or_answer_callbacks() {
        const SESSION: &str = "registry-replay-session-1";
        let cases = [
            (None, TransportError::UnexpectedCloseFrame),
            (
                Some(Frame::Success {
                    id: RequestId::String("3".into()),
                    result: json!({}),
                }),
                TransportError::UnexpectedCloseFrame,
            ),
            (
                Some(Frame::Success {
                    id: id(3),
                    result: Value::Null,
                }),
                TransportError::InvalidCloseResult,
            ),
            (
                Some(Frame::Success {
                    id: id(3),
                    result: json!({"_meta":false}),
                }),
                TransportError::InvalidCloseResult,
            ),
            (
                Some(Frame::Success {
                    id: id(3),
                    result: json!({"sessionId":SESSION}),
                }),
                TransportError::InvalidCloseResult,
            ),
            (
                Some(Frame::Failure {
                    id: Some(id(3)),
                    error: RpcFailure {
                        code: -1,
                        message: "PRIVATE_CLOSE_ERROR".into(),
                        data: None,
                    },
                }),
                TransportError::CloseRejected,
            ),
            (
                Some(notification("foreign", json!({}))),
                TransportError::UnexpectedCloseFrame,
            ),
            (
                Some(Frame::Request {
                    id: id(4),
                    method: "session/request_permission".into(),
                    params: Some(json!({})),
                }),
                TransportError::UnexpectedCloseFrame,
            ),
        ];
        for (frame, expected) in cases {
            let mut input = close_setup_input(2);
            if let Some(frame) = frame {
                input.extend(encode_frame(&frame).unwrap());
            }
            let mut transport = AcpTransport::new(BufReader::new(input.as_slice()), Vec::new());
            setup(&mut transport).await;
            let error = transport.close_session(id(3), SESSION).await.unwrap_err();
            assert_eq!(error, expected);
            assert!(!error.to_string().contains("PRIVATE_CLOSE_ERROR"));
            assert_eq!(transport.latest_session, Some((SESSION.into(), id(2))));
            assert_eq!(
                transport.close_session(id(4), SESSION).await,
                Err(TransportError::IncompleteFrame)
            );
            assert_eq!(
                transport
                    .writer
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count(),
                3
            );
        }
    }

    #[tokio::test]
    async fn dropped_close_future_cannot_retry_prompt_or_open_a_new_session() {
        const SESSION: &str = "registry-replay-session-1";
        let (client, peer) = duplex(4096);
        let (reader, writer) = split(client);
        let mut transport = AcpTransport::new(BufReader::new(reader), writer);
        let (peer_read, mut peer_write) = split(peer);
        let mut incoming = BufReader::new(peer_read);
        let (seen, close_received) = tokio::sync::oneshot::channel();
        let stub = async {
            peer_write.write_all(&close_setup_input(2)).await.unwrap();
            for expected in ["initialize", "session/new", "session/close"] {
                assert!(matches!(read_peer(&mut incoming).await,
                    Frame::Request {method, ..} if method == expected));
            }
            seen.send(()).unwrap();
            // Keep the transport open without acknowledging Close. Reject any
            // retry, prompt, or setup sent after the caller drops its future.
            let mut extra = Vec::new();
            assert_eq!(
                timeout_test(incoming.read_until(b'\n', &mut extra))
                    .await
                    .unwrap(),
                0
            );
        };
        let client = async {
            assert_eq!(setup(&mut transport).await, SESSION);
            tokio::select! {
                result = transport.close_session(id(3), SESSION) => {
                    panic!("never acknowledged the close: {result:?}");
                }
                seen = close_received => seen.unwrap(),
            }
            assert_eq!(transport.latest_session, Some((SESSION.into(), id(2))));
            assert_eq!(
                transport.close_session(id(4), SESSION).await,
                Err(TransportError::IncompleteFrame)
            );
            assert_eq!(
                transport
                    .prompt_text(id(5), SESSION, "not sent", |_, _| {})
                    .await,
                Err(TransportError::IncompleteFrame),
            );
            let cwd = if cfg!(windows) {
                r"C:\fixture"
            } else {
                "/fixture"
            };
            assert_eq!(
                transport.new_session(id(6), cwd).await.unwrap_err(),
                TransportError::IncompleteFrame,
            );
            drop(transport);
        };
        tokio::join!(stub, client);
    }

    #[test]
    fn plan_variants_preserve_only_bounded_inert_data() {
        let v2 = ProtocolGeneration::V2;
        for (wire, expected) in [
            (
                json!({"type":"file","uri":"file:///never-read.md","_meta":{"irrelevant":true}}),
                PlanContent::FileUri("file:///never-read.md".into()),
            ),
            (
                json!({"type":"markdown","content":"<script>Untrusted</script>"}),
                PlanContent::Markdown("<script>Untrusted</script>".into()),
            ),
            (
                json!({"type":"diagram","nodes":["discarded"]}),
                PlanContent::UnknownType("diagram".into()),
            ),
        ] {
            let mut wire = wire;
            wire["planId"] = json!(" p ");
            let (plan, size) = parse_plan(v2, "plan_update", &json!({"plan":wire})).unwrap();
            assert_eq!(plan.identity, PlanIdentity::Native("p".into()));
            assert_eq!(plan.content, expected);
            assert!(size > 1 && size < 128);
        }
        assert_eq!(
            parse_plan(v2, "plan_removed", &json!({"planId":"p"}))
                .unwrap()
                .0
                .content,
            PlanContent::Removed
        );
        for invalid in [
            json!({"type":"file","planId":" ","uri":"literal"}),
            json!({"type":"file","planId":"invalid\u{0000}","uri":"literal"}),
            json!({"type":"file","planId":"p","uri":true}),
            json!({"type":"markdown","planId":"p","content":"a".repeat(PLAN_SNAPSHOT_BYTES)}),
            json!({"type":"items","planId":"p","entries":[
                {"content":"valid","priority":"high","status":"in_progress"}, true
            ]}),
            json!({"type":"items","planId":"p","entries":
                vec![json!({"content":"rows","status":"pending"}); PLAN_MAX_ENTRIES + 1]
            }),
        ] {
            assert!(parse_plan(v2, "plan_update", &json!({"plan":invalid})).is_none());
        }
        assert!(parse_plan(v2, "plan", &json!({"entries":[]})).is_none());
        assert!(
            parse_plan(
                ProtocolGeneration::V1,
                "plan_removed",
                &json!({"planId":"p"})
            )
            .is_none()
        );
    }

    #[tokio::test]
    async fn exact_fixture_permission_remains_rejected_by_default() {
        let session = fixture_acp_permission::SESSION;
        let mut input = String::from_utf8(setup_input(2))
            .unwrap()
            .replace("registry-replay-session-1", session)
            .into_bytes();
        for frame in [
            Frame::Success {
                id: id(3),
                result: json!({}),
            },
            fixture_acp_permission::request(),
        ] {
            input.extend(encode_frame(&frame).unwrap());
        }
        let mut transport = AcpTransport::new(BufReader::new(input.as_slice()), Vec::new());
        assert_eq!(setup(&mut transport).await, session);
        assert_eq!(
            transport
                .prompt_text(id(3), session, "fixture", |_, _| {})
                .await,
            Err(TransportError::UnexpectedPromptFrame),
        );
        assert_eq!(
            transport
                .writer
                .iter()
                .filter(|byte| **byte == b'\n')
                .count(),
            3
        );
    }

    #[tokio::test]
    async fn fixture_permission_refuses_duplicate_arriving_before_manual_selection() {
        let session = fixture_acp_permission::SESSION;
        let mut input = String::from_utf8(setup_input(2))
            .unwrap()
            .replace("registry-replay-session-1", session)
            .into_bytes();
        for frame in [
            Frame::Success {
                id: id(3),
                result: json!({}),
            },
            fixture_acp_permission::request(),
            fixture_acp_permission::request(),
        ] {
            input.extend(encode_frame(&frame).unwrap());
        }
        let mut transport = AcpTransport::new(BufReader::new(input.as_slice()), Vec::new());
        assert_eq!(setup(&mut transport).await, session);
        let decision = std::pin::pin!(async { panic!("duplicate must not ask for a selection") });
        assert_eq!(
            transport
                .prompt_text_fixture_permission(
                    id(3),
                    session,
                    "fixture",
                    pending(),
                    |_, _| {},
                    decision
                )
                .await,
            Err(TransportError::UnexpectedPromptFrame),
        );
        assert_eq!(
            transport
                .writer
                .iter()
                .filter(|byte| **byte == b'\n')
                .count(),
            3
        );
    }

    #[tokio::test]
    async fn cancellation_is_one_ordered_notification_and_consumes_terminal_evidence() {
        const SESSION: &str = "registry-replay-session-1";
        // Both v2 terminal orderings are legal. A v1 provider can also
        // race cancellation with natural completion, which is not cancelled.
        for (version, ack_first, reason) in [
            (1, true, "cancelled"),
            (1, true, "end_turn"),
            (2, true, "cancelled"),
            (2, false, "cancelled"),
        ] {
            let (client, peer) = duplex(4096);
            let (reader, writer) = split(client);
            let mut transport = AcpTransport::new(BufReader::with_capacity(5, reader), writer);
            let (read_peer_stream, mut write_peer) = split(peer);
            let mut incoming = BufReader::new(read_peer_stream);
            let (signal, canceled) = tokio::sync::oneshot::channel();
            let peer = async {
                write_peer.write_all(&setup_input(version)).await.unwrap();
                for (expected, expected_id) in
                    [("initialize", 1), ("session/new", 2), ("session/prompt", 3)]
                {
                    assert!(matches!(read_peer(&mut incoming).await,
                        Frame::Request {method, id: actual, ..} if method == expected && actual == id(expected_id)));
                }

                if version == 2 && ack_first {
                    write_peer
                        .write_all(
                            &encode_frame(&Frame::Success {
                                id: id(3),
                                result: json!({}),
                            })
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                }

                // Cancel while an incoming text frame is split across reads.
                let bytes = encode_frame(&chunk(SESSION, "m", "last word")).unwrap();
                let middle = bytes.len() / 2;
                write_peer.write_all(&bytes[..middle]).await.unwrap();
                tokio::task::yield_now().await;
                signal.send(()).unwrap();
                assert!(
                    matches!(read_peer(&mut incoming).await, Frame::Notification {
                    method, params
                } if method == "session/cancel" && params == Some(json!({"sessionId": SESSION})))
                );
                write_peer.write_all(&bytes[middle..]).await.unwrap();

                let terminal = if version == 1 {
                    Frame::Success {
                        id: id(3),
                        result: json!({"stopReason":reason}),
                    }
                } else {
                    notification(
                        SESSION,
                        json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason}),
                    )
                };
                write_peer
                    .write_all(&encode_frame(&terminal).unwrap())
                    .await
                    .unwrap();
                if version == 2 && !ack_first {
                    write_peer
                        .write_all(
                            &encode_frame(&Frame::Success {
                                id: id(3),
                                result: json!({}),
                            })
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                }

                // The transport remains usable after explicit terminal
                // confirmation and the next frame is not a second cancel.
                assert!(matches!(read_peer(&mut incoming).await,
                    Frame::Request { method, id: actual, .. } if method == "session/new" && actual == id(4)));
                write_peer
                    .write_all(
                        &encode_frame(&Frame::Success {
                            id: id(4),
                            result: json!({"sessionId":"fresh"}),
                        })
                        .unwrap(),
                    )
                    .await
                    .unwrap();
            };
            let client = async {
                let session = setup(&mut transport).await;
                let mut chunks = Vec::new();
                let actual = transport
                    .prompt_text_cancellable(
                        id(3),
                        &session,
                        "stop soon",
                        async {
                            canceled.await.unwrap();
                        },
                        |text, _| chunks.push(text.to_owned()),
                    )
                    .await
                    .unwrap();
                let expect = if reason == "cancelled" {
                    PromptStopReason::Cancelled
                } else {
                    PromptStopReason::EndTurn
                };
                assert_eq!(actual, expect);
                assert_eq!(chunks, ["last word"]);
                let cwd = if cfg!(windows) {
                    r"C:\fixture"
                } else {
                    "/fixture"
                };
                assert_eq!(
                    transport.new_session(id(4), cwd).await.unwrap().session_id,
                    "fresh"
                );
            };
            timeout_test(async { tokio::join!(peer, client) }).await;
        }
    }

    #[tokio::test]
    async fn canceled_prompt_without_terminal_times_out_and_poison_transport() {
        let (client, peer) = duplex(4096);
        let (reader, writer) = split(client);
        let mut transport = AcpTransport::new(BufReader::new(reader), writer);
        let (peer_read, mut peer_write) = split(peer);
        let mut incoming = BufReader::new(peer_read);
        let (signal, canceled) = tokio::sync::oneshot::channel();
        let (finished, stop_waiting) = tokio::sync::oneshot::channel();
        let provider = async {
            peer_write.write_all(&setup_input(2)).await.unwrap();
            for _ in 0..3 {
                read_peer(&mut incoming).await;
            }
            signal.send(()).unwrap();
            assert!(matches!(read_peer(&mut incoming).await,
                Frame::Notification { method, .. } if method == "session/cancel"));
            // Acknowledging session/prompt does not confirm cancellation in v2.
            peer_write
                .write_all(
                    &encode_frame(&Frame::Success {
                        id: id(3),
                        result: json!({}),
                    })
                    .unwrap(),
                )
                .await
                .unwrap();
            stop_waiting.await.unwrap();
        };
        let app = async {
            let session = setup(&mut transport).await;
            let cancel = std::pin::pin!(async { canceled.await.unwrap() });
            assert_eq!(
                transport
                    .exchange_prompt(
                        id(3),
                        &session,
                        "stop",
                        cancel,
                        &mut |_, _| {},
                        PromptControl::without_permission(Duration::from_millis(75)),
                    )
                    .await,
                Err(TransportError::CancelTimedOut)
            );
            assert!(matches!(
                transport.read_frame().await,
                Err(TransportError::IncompleteFrame)
            ));
            finished.send(()).unwrap();
        };
        timeout_test(async { tokio::join!(provider, app) }).await;
    }

    #[tokio::test]
    async fn v1_replays_pinned_plain_text_and_correlated_stop() {
        // Taken verbatim from the original acp_elicitation semantic fixture,
        // after the user-input exchange (which this slice cannot perform).
        let mut records = include_str!("../fixtures/acp-prompt-v1-replay.ndjson")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let mut input = setup_input(1);
        let update = records.next().unwrap();
        let complete = records.next().unwrap();
        input.extend(
            encode_frame(&Frame::Notification {
                method: update["frame"]["method"].as_str().unwrap().into(),
                params: Some(update["frame"]["params"].clone()),
            })
            .unwrap(),
        );
        input.extend(
            encode_frame(&Frame::Success {
                id: id(3),
                result: complete["frame"]["result"].clone(),
            })
            .unwrap(),
        );
        let mut written = Vec::new();
        let mut t = AcpTransport::new(BufReader::with_capacity(3, &input[..]), &mut written);
        let session = setup(&mut t).await;
        for (request_id, session_id, text) in [
            (id(1), session.as_str(), "hello"),
            (id(2), session.as_str(), "hello"),
            (id(3), "unknown session", "hello"),
            (id(3), session.as_str(), ""),
            (
                id(3),
                session.as_str(),
                &"🚀".repeat(PROMPT_INPUT_BYTES / 4 + 1),
            ),
        ] {
            assert_eq!(
                t.prompt_text(request_id, session_id, text, |_, _| {}).await,
                Err(TransportError::InvalidPromptRequest)
            );
        }
        let mut chunks = Vec::new();
        let reason = t
            .prompt_text(id(3), &session, "plain\ntext 🦀", |text, id| {
                assert!(id.is_none());
                chunks.push(text.to_owned());
            })
            .await
            .unwrap();
        assert_eq!(reason, PromptStopReason::EndTurn);
        assert_eq!(chunks, ["plan questions fixture complete"]);
        let lines: Vec<_> = written
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(lines.len(), 3);
        let Some(Frame::Request {
            id: request_id,
            method,
            params,
        }) = lines.last().map(|line| decode_frame(line).unwrap())
        else {
            panic!("expected prompt request");
        };
        assert_eq!(request_id, id(3));
        assert_eq!(method, "session/prompt");
        assert_eq!(
            params,
            Some(json!({
                "sessionId":session,
                "prompt":[{"type":"text","text":"plain\ntext 🦀"}]
            }))
        );
    }

    #[tokio::test]
    async fn v2_waits_for_both_ack_and_idle_and_delivers_only_matching_chunks() {
        for ack_first in [true, false] {
            let mut input = setup_input(2);
            let session = "registry-replay-session-1";
            let ack = Frame::Success {
                id: id(3),
                result: json!({}),
            };
            let idle = notification(
                session,
                json!({
                    "sessionUpdate":"state_update", "state":"idle", "stopReason":"cancelled"
                }),
            );
            for frame in [
                chunk("different-session", "other", "ignore"),
                notification(
                    "different-session",
                    json!({"sessionUpdate":"state_update", "state":"idle"}),
                ),
                notification(
                    session,
                    json!({
                        "sessionUpdate":"agent_thought_chunk", "content":{"type":"text","text":"ignore"}
                    }),
                ),
                notification(
                    session,
                    json!({
                        "sessionUpdate":"agent_message_chunk", "content":{"type":"image"}
                    }),
                ),
                chunk(session, "m1", "first "),
                if ack_first {
                    ack.clone()
                } else {
                    chunk(session, "m2", "second")
                },
                if ack_first {
                    chunk(session, "m2", "second")
                } else {
                    idle.clone()
                },
                if ack_first { idle } else { ack },
            ] {
                input.extend(encode_frame(&frame).unwrap());
            }
            let mut t = AcpTransport::new(BufReader::new(input.as_slice()), tokio::io::sink());
            setup(&mut t).await;
            let mut chunks = Vec::new();
            let reason = t
                .prompt_text(id(3), session, "plain", |text, id| {
                    chunks.push((text.to_owned(), id.map(str::to_owned)));
                })
                .await
                .unwrap();
            assert_eq!(reason, PromptStopReason::Cancelled);
            assert_eq!(
                chunks,
                [
                    ("first ".into(), Some("m1".into())),
                    ("second".into(), Some("m2".into()))
                ]
            );
        }
    }

    #[tokio::test]
    async fn acknowledgement_observer_requires_one_valid_correlated_v2_success() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let session = "registry-replay-session-1";
        let success = |id, result| Frame::Success { id, result };
        let v2_success = || success(id(3), json!({}));
        let idle = || {
            notification(
                session,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            )
        };
        for (version, frames, expected, observed) in [
            (
                2,
                vec![v2_success(), idle()],
                Ok(PromptStopReason::EndTurn),
                1,
            ),
            (
                2,
                vec![idle(), v2_success()],
                Ok(PromptStopReason::EndTurn),
                1,
            ),
            (
                2,
                vec![v2_success(), v2_success()],
                Err(TransportError::UnexpectedPromptFrame),
                1,
            ),
            (
                2,
                vec![success(id(4), json!({}))],
                Err(TransportError::UnexpectedPromptFrame),
                0,
            ),
            (
                2,
                vec![success(id(3), json!({"_meta":"malformed"}))],
                Err(TransportError::InvalidPromptResult),
                0,
            ),
            (
                1,
                vec![success(id(3), json!({"stopReason":"end_turn"}))],
                Ok(PromptStopReason::EndTurn),
                0,
            ),
        ] {
            let mut input = setup_input(version);
            for frame in frames {
                input.extend(encode_frame(&frame).unwrap());
            }
            let mut transport =
                AcpTransport::new(BufReader::new(input.as_slice()), tokio::io::sink());
            setup(&mut transport).await;
            let count = AtomicUsize::new(0);
            let mut increment = || {
                count.fetch_add(1, Ordering::Relaxed);
            };
            let result = transport
                .prompt_text_observing(
                    id(3),
                    session,
                    "plain",
                    pending(),
                    |_, _| {},
                    PromptObservers {
                        on_plan: None,
                        on_ack: Some(&mut increment),
                    },
                )
                .await;
            assert_eq!(result, expected);
            assert_eq!(count.load(Ordering::Relaxed), observed);
        }
    }

    #[tokio::test]
    async fn emits_text_before_completion_over_a_live_duplex_stream() {
        let (client, peer) = duplex(4096);
        let (read, write) = split(client);
        let mut t = AcpTransport::new(BufReader::new(read), write);
        let (read, write) = split(peer);
        let mut peer = AcpTransport::new(BufReader::new(read), write);
        let (send, received) = tokio::sync::oneshot::channel();
        let client_task = async {
            let session = setup(&mut t).await;
            let mut send = Some(send);
            t.prompt_text(id(3), &session, "test", |text, _| {
                send.take().unwrap().send(text.to_owned()).unwrap();
            })
            .await
        };
        let peer_task = async {
            let session = "registry-replay-session-1";
            for (request_id, result) in [
                (id(1), json!({"protocolVersion":1})),
                (id(2), json!({"sessionId":session})),
            ] {
                assert!(
                    matches!(peer.read_frame().await.unwrap(), Some(Frame::Request { id, .. }) if id == request_id)
                );
                peer.write_frame(&Frame::Success {
                    id: request_id,
                    result,
                })
                .await
                .unwrap();
            }
            assert!(
                matches!(peer.read_frame().await.unwrap(), Some(Frame::Request { id: request_id, method, .. }) if request_id == id(3) && method == "session/prompt")
            );
            peer.write_frame(&chunk(session, "m1", "partial"))
                .await
                .unwrap();
            assert_eq!(received.await.unwrap(), "partial");
            peer.write_frame(&Frame::Success {
                id: id(3),
                result: json!({"stopReason":"max_tokens"}),
            })
            .await
            .unwrap();
        };
        let (reason, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(client_task, peer_task)
        })
        .await
        .unwrap();
        assert_eq!(reason.unwrap(), PromptStopReason::MaxTokens);
    }

    #[tokio::test]
    async fn rejects_callbacks_mismatches_incomplete_v2_and_redacts_failures() {
        for (wire, version, expected) in [
            (
                r#"{"jsonrpc":"2.0","id":4,"method":"session/request_permission","params":{}}"#,
                1,
                TransportError::UnexpectedPromptFrame,
            ),
            (
                r#"{"jsonrpc":"2.0","id":"3","result":{"stopReason":"end_turn"}}"#,
                1,
                TransportError::UnexpectedPromptFrame,
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"unknown"}}"#,
                1,
                TransportError::InvalidPromptResult,
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"result":{}}"#,
                2,
                TransportError::UnexpectedPromptFrame,
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"error":{"code":-1,"message":"PRIVATE_BODY"}}"#,
                1,
                TransportError::PromptRejected,
            ),
            (
                r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"registry-replay-session-1","update":{"sessionUpdate":"state_update","state":"idle","error":{"message":"PRIVATE_BODY"}}}}"#,
                2,
                TransportError::PromptRejected,
            ),
        ] {
            let mut input = setup_input(version);
            input.extend_from_slice(wire.as_bytes());
            input.push(b'\n');
            let mut written = Vec::new();
            let mut t = AcpTransport::new(BufReader::new(input.as_slice()), &mut written);
            let session = setup(&mut t).await;
            let err = t
                .prompt_text(id(3), &session, "hello", |_, _| panic!("unexpected output"))
                .await
                .unwrap_err();
            assert_eq!(err, expected);
            assert!(!err.to_string().contains("PRIVATE_BODY"));
            assert_eq!(
                t.prompt_text(id(5), &session, "hello", |_, _| {}).await,
                Err(TransportError::IncompleteFrame)
            );
            assert_eq!(written.iter().filter(|&&byte| byte == b'\n').count(), 3);
        }
    }

    #[tokio::test]
    async fn bounds_a_stream_of_small_or_large_notifications() {
        let session = "registry-replay-session-1";
        let large = encode_frame(&chunk(session, "m1", &"x".repeat(240 * 1024))).unwrap();
        let small =
            encode_frame(&notification(session, json!({"sessionUpdate":"future"}))).unwrap();
        for (frame, count, expected) in
            [(&large, 5, 4 * 240 * 1024), (&small, PROMPT_FRAME_LIMIT, 0)]
        {
            let mut input = setup_input(1);
            for _ in 0..count {
                input.extend(frame);
            }
            let mut t = AcpTransport::new(BufReader::new(input.as_slice()), tokio::io::sink());
            setup(&mut t).await;
            let mut seen = 0;
            assert_eq!(
                t.prompt_text(id(3), session, "hello", |text, _| seen += text.len())
                    .await,
                Err(TransportError::PromptLimitReached),
            );
            assert_eq!(seen, expected);
        }
    }

    fn restore_initialize(version: u8, supports: bool) -> Frame {
        let init = if version == 1 {
            json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": supports,
                    "sessionCapabilities": {"resume": if supports { json!({}) } else { Value::Null }},
                }
            })
        } else {
            json!({
                "protocolVersion": 2, "info":{"name":"fixture","version":"1"},
                "capabilities": if supports { json!({"session":{}}) } else { json!({}) },
            })
        };
        Frame::Success {
            id: id(1),
            result: init,
        }
    }

    fn restore_workspace() -> &'static str {
        if cfg!(windows) {
            r"C:\fixture"
        } else {
            "/fixture"
        }
    }

    #[tokio::test]
    async fn restores_correlated_sessions_with_exact_v1_and_v2_method_shapes() {
        const SESSION: &str = "fixture-resume-session";
        for (version, mode, method, cursor) in [
            (1, RestoreMode::Load, "session/load", None),
            (
                2,
                RestoreMode::Load,
                "session/resume",
                Some(json!({"type":"start"})),
            ),
            (1, RestoreMode::Resume, "session/resume", None),
            (2, RestoreMode::Resume, "session/resume", None),
        ] {
            let (client, peer) = duplex(4096);
            let (reader, writer) = split(client);
            let mut transport = AcpTransport::new(BufReader::new(reader), writer);
            let (peer_reader, mut peer_writer) = split(peer);
            let mut peer_reader = BufReader::new(peer_reader);
            let peer = async {
                assert!(
                    matches!(read_peer(&mut peer_reader).await, Frame::Request {method, ..} if method == "initialize")
                );
                peer_writer
                    .write_all(&encode_frame(&restore_initialize(version, true)).unwrap())
                    .await
                    .unwrap();
                let mut expected =
                    json!({"sessionId":SESSION,"cwd":restore_workspace(),"mcpServers":[]});
                if let Some(cursor) = cursor {
                    expected["replayFrom"] = cursor;
                }
                assert!(matches!(read_peer(&mut peer_reader).await,
                    Frame::Request {id: actual, method: name, params: Some(value)} if actual == id(2) && name == method && value == expected));
                let frames = [
                    chunk("wrong-session", "foreign", "not ours"),
                    notification(
                        SESSION,
                        json!({
                            "sessionUpdate":"user_message_chunk","messageId":"user",
                            "content":{"type":"text","text":"one"}
                        }),
                    ),
                    chunk(SESSION, "assistant", "two ✅"),
                    notification(SESSION, json!({"sessionUpdate":"plan_update","entries":[]})),
                    Frame::Success {
                        id: id(2),
                        result: json!({}),
                    },
                ];
                for frame in frames {
                    peer_writer
                        .write_all(&encode_frame(&frame).unwrap())
                        .await
                        .unwrap();
                }
                assert!(matches!(read_peer(&mut peer_reader).await,
                    Frame::Request {method, params: Some(value), ..} if method == "session/prompt" && value["sessionId"] == SESSION));
                if version == 2 {
                    peer_writer.write_all(&encode_frame(&notification(SESSION, json!({
                        "sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"
                    }))).unwrap()).await.unwrap();
                }
                let result = if version == 1 {
                    json!({"stopReason":"end_turn"})
                } else {
                    json!({})
                };
                peer_writer
                    .write_all(&encode_frame(&Frame::Success { id: id(3), result }).unwrap())
                    .await
                    .unwrap();
            };
            let client = async {
                transport.initialize(id(1), &info()).await.unwrap();
                let restored = transport
                    .restore_session(id(2), SESSION, restore_workspace(), mode)
                    .await
                    .unwrap();
                assert_eq!(restored.setup.session_id, SESSION);
                if mode == RestoreMode::Load {
                    assert_eq!(restored.text_chunks.len(), 2);
                    assert_eq!(restored.text_chunks[0].author, ReplayAuthor::User);
                    assert_eq!(restored.text_chunks[0].message_id.as_deref(), Some("user"));
                    assert_eq!(restored.text_chunks[1].author, ReplayAuthor::Assistant);
                    assert_eq!(restored.text_chunks[1].text, "two ✅");
                } else {
                    assert!(restored.text_chunks.is_empty());
                }
                assert_eq!(
                    transport
                        .prompt_text(id(3), SESSION, "next", |_, _| {})
                        .await,
                    Ok(PromptStopReason::EndTurn)
                );
            };
            timeout_test(async {
                tokio::join!(peer, client);
            })
            .await;
        }
    }

    #[tokio::test]
    async fn restore_gates_capability_workspace_and_id_before_writing() {
        let response = encode_frame(&restore_initialize(1, false)).unwrap();
        let mut t = AcpTransport::new(BufReader::new(response.as_slice()), Vec::new());
        assert_eq!(
            t.restore_session(id(2), "old", restore_workspace(), RestoreMode::Load)
                .await,
            Err(TransportError::SessionNotInitialized)
        );
        t.initialize(id(1), &info()).await.unwrap();
        let sent = t.writer.len();
        assert_eq!(
            t.restore_session(id(2), "old", "relative/cwd", RestoreMode::Load)
                .await,
            Err(TransportError::InvalidSessionRequest)
        );
        assert_eq!(
            t.restore_session(id(1), "old", restore_workspace(), RestoreMode::Load)
                .await,
            Err(TransportError::InvalidSessionRequest)
        );
        assert_eq!(
            t.restore_session(id(2), "bad\0id", restore_workspace(), RestoreMode::Resume)
                .await,
            Err(TransportError::InvalidSessionRequest)
        );
        for mode in [RestoreMode::Load, RestoreMode::Resume] {
            assert_eq!(
                t.restore_session(id(2), "old", restore_workspace(), mode)
                    .await,
                Err(TransportError::RestoreCapabilityNotAdvertised)
            );
        }
        assert_eq!(t.writer.len(), sent);
        assert!(t.usable);
    }

    #[tokio::test]
    async fn restore_rejects_unrelated_responses_bad_session_and_callbacks() {
        for (frame, want) in [
            (
                Frame::Success {
                    id: id(3),
                    result: json!({}),
                },
                TransportError::UnexpectedSessionFrame,
            ),
            (
                Frame::Success {
                    id: id(2),
                    result: json!({"sessionId":"someone-else"}),
                },
                TransportError::InvalidSessionResult,
            ),
            (
                Frame::Success {
                    id: id(2),
                    result: Value::Null,
                },
                TransportError::InvalidSessionResult,
            ),
            (
                Frame::Request {
                    id: id(11),
                    method: "session/request_permission".into(),
                    params: None,
                },
                TransportError::UnexpectedSessionFrame,
            ),
            (
                Frame::Failure {
                    id: Some(id(2)),
                    error: RpcFailure {
                        code: -1,
                        message: "PRIVATE_VALUE".into(),
                        data: None,
                    },
                },
                TransportError::RestoreRejected,
            ),
        ] {
            let input = [
                encode_frame(&restore_initialize(1, true)).unwrap(),
                encode_frame(&frame).unwrap(),
            ]
            .concat();
            let mut t = AcpTransport::new(BufReader::new(input.as_slice()), Vec::new());
            t.initialize(id(1), &info()).await.unwrap();
            let error = t
                .restore_session(id(2), "old", restore_workspace(), RestoreMode::Load)
                .await
                .unwrap_err();
            assert_eq!(error, want);
            assert!(!error.to_string().contains("PRIVATE_VALUE"));
            assert!(!t.usable);
        }
    }

    #[tokio::test]
    async fn restore_bounds_replay_frames_and_cumulative_bytes() {
        for frames in [
            vec![encode_frame(&chunk("old", "m", &"x".repeat(140_000))).unwrap(); 2],
            vec![
                encode_frame(&notification("old", json!({"sessionUpdate":"plan_update"}))).unwrap();
                RESTORE_FRAME_LIMIT
            ],
        ] {
            let mut input = encode_frame(&restore_initialize(2, true)).unwrap();
            for frame in frames {
                input.extend(frame);
            }
            let mut t = AcpTransport::new(BufReader::new(input.as_slice()), tokio::io::sink());
            t.initialize(id(1), &info()).await.unwrap();
            assert_eq!(
                t.restore_session(id(2), "old", restore_workspace(), RestoreMode::Load)
                    .await,
                Err(TransportError::RestoreLimitReached)
            );
        }
    }
}
