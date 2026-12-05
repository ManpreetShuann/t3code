//! Bounded, data-only ACP over newline-delimited JSON-RPC 2.0.
//! The caller supplies the streams. This module cannot start an agent, run a
//! tool, answer a permission callback, or negotiate authentication.
use std::{fmt, io, time::Duration};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Number, Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME_BYTES: usize = 256 * 1024;
pub const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(10);
pub const FIRST_TYPED_REQUEST_ID: u64 = 1 << 30;
const INITIALIZE_FRAME_LIMIT: usize = 16;
const SESSION_NEW_TIMEOUT: Duration = Duration::from_secs(10);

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
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> AcpTransport<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            usable: true,
            generation: None,
            initialize_id: None,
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
        let mut frame = Vec::new();
        loop {
            let buf = self
                .reader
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
            self.reader.consume(len + usize::from(delimiter.is_some()));
            if delimiter.is_some() {
                let decoded = decode_frame(&frame)?;
                self.usable = true;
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
        if self.initialize_id.as_ref() == Some(&id)
            || !std::path::Path::new(cwd).is_absolute()
            || cwd.contains('\0')
            || cwd.len() > 16 * 1024
        {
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
        if result.is_err() {
            self.usable = false;
        }
        result
    }
}

/// Display/configuration metadata only; there is no runtime option application.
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

fn session_setup(result: Value, generation: ProtocolGeneration) -> TransportResult<SessionSetup> {
    let failure = TransportError::InvalidSessionResult;
    let session_id = result["sessionId"]
        .as_str()
        .filter(|value| !value.is_empty())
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
