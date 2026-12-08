//! Pure command-shape and identity admission for the ordinary text fixture.
//!
//! This does not authorize the actor, establish whether a thread is a root or
//! can start immediately, check uniqueness, or touch durable/provider state.
//! The raw-frame preflight adds only a scope check against an already trusted
//! connection context. Neither entry point checks live state or routes writes.

use std::fmt;

use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

use crate::services::{
    ServiceContext,
    orch_engine::{
        command::{Origin, ServerCommand},
        errors::{Decoded, Invalid},
        ids::{CommandId, MessageId, ThreadId},
    },
};

pub const MAX_ORDINARY_TEXT_BYTES: usize = 64 * 1024;

/// Bound raw input before asking the JSON decoder to materialize it. This is
/// the existing original-service WebSocket limit, not a new listener limit.
pub const MAX_ORDINARY_WIRE_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// The separately approved original-dispatch socket's much smaller bound.
pub(crate) const MAX_SIGNED_DISPATCH_WIRE_FRAME_BYTES: usize = 4 * 1024;

const OPERATE: &str = "orchestration:operate";
const MANAGE: &str = "providers:manage";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrdinaryWirePreflightError {
    InvalidFrame,
    MissingScope(&'static str),
    OutsideFixture,
}

/// The caller may inspect these admitted values, but this is not permission to
/// write. No raw frame, client headers or unrelated options survive preflight.
pub struct OrdinaryWirePreflight {
    request_id: Value,
    command_id: CommandId,
    thread_id: ThreadId,
    message_id: MessageId,
    text: String,
    source: OrdinaryTextSource,
}

impl fmt::Debug for OrdinaryWirePreflight {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OrdinaryWirePreflight { .. }")
    }
}

impl OrdinaryWirePreflight {
    pub fn request_id(&self) -> &Value {
        &self.request_id
    }

    pub fn command_id(&self) -> &CommandId {
        &self.command_id
    }

    pub fn thread_id(&self) -> &ThreadId {
        &self.thread_id
    }

    pub fn message_id(&self) -> &MessageId {
        &self.message_id
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn source(&self) -> OrdinaryTextSource {
        self.source
    }
}

#[derive(Deserialize)]
enum RequestKind {
    Request,
}

#[derive(Deserialize)]
enum RequestMethod {
    #[serde(rename = "orchestration.dispatchCommand")]
    DispatchCommand,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireRequestId {
    String(String),
    Signed(i64),
    Unsigned(u64),
}

impl WireRequestId {
    fn into_validated_value(self) -> Option<Value> {
        match self {
            Self::String(id)
                if !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control) =>
            {
                Some(id.into())
            }
            Self::String(_) => None,
            Self::Signed(id) => Some(id.into()),
            Self::Unsigned(id) => Some(id.into()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictRequest {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    id: WireRequestId,
    #[serde(rename = "tag")]
    _method: RequestMethod,
    payload: UniqueJson,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

/// Ordinary `Value` parsing collapses duplicate object keys. Reject them
/// before the outer scope check rather than letting an earlier key disappear
/// (particularly `text`, `attachments`, and the nested dispatch mode).
struct UniqueJson(Value);

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct JsonVisitor;

        impl<'de> Visitor<'de> for JsonVisitor {
            type Value = UniqueJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON without duplicate object keys")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueJson(value.into()))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(UniqueJson(Value::Null))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(UniqueJson(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(UniqueJson(Value::Array(values)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut values = Map::new();
                while let Some((key, UniqueJson(value))) = map.next_entry::<String, UniqueJson>()? {
                    if values.insert(key, value).is_some() {
                        return Err(A::Error::custom("duplicate command object key"));
                    }
                }
                Ok(UniqueJson(Value::Object(values)))
            }
        }

        deserializer.deserialize_any(JsonVisitor)
    }
}

/// Decode the original request envelope and its client command before using
/// scopes from the authenticated context. This dry-run seam does not register
/// the RPC, look up a thread, check uniqueness, or access storage/providers.
pub fn preflight_ordinary_wire_text(
    raw: &str,
    ctx: &ServiceContext,
    expected_thread: &ThreadId,
    expected_message: &MessageId,
) -> Result<OrdinaryWirePreflight, OrdinaryWirePreflightError> {
    use OrdinaryWirePreflightError::{InvalidFrame, MissingScope, OutsideFixture};

    let (request_id, command) = decode_original_request(raw, MAX_ORDINARY_WIRE_FRAME_BYTES)?;
    let logout_prompt = if command.type_tag() == "message.dispatch" {
        let body = command.body();
        let text = command.str_field("text").map_err(|_| InvalidFrame)?;
        let attachments = body["attachments"].as_array().ok_or(InvalidFrame)?;
        if command.str_field("messageId").is_err()
            || !matches!(
                body["createdBy"].as_str(),
                Some("user" | "agent" | "system")
            )
            || !matches!(
                body["creationSource"].as_str(),
                Some("web" | "mobile" | "mcp" | "provider" | "server")
            )
            || !typed_dispatch_mode(&body["dispatchMode"])
        {
            return Err(InvalidFrame);
        }
        attachments.is_empty()
            && text
                .trim_matches(js_edge_whitespace)
                .eq_ignore_ascii_case("/logout")
    } else {
        false
    };
    if !ctx.has_scope(OPERATE) {
        return Err(MissingScope(OPERATE));
    }
    if logout_prompt && !ctx.has_scope(MANAGE) {
        return Err(MissingScope(MANAGE));
    }
    let bound = bind_ordinary_text_dispatch(&command, expected_thread, expected_message)
        .map_err(|_| OutsideFixture)?;
    Ok(OrdinaryWirePreflight {
        request_id,
        command_id: bound.command_id().clone(),
        thread_id: bound.thread_id().clone(),
        message_id: bound.message_id().clone(),
        text: bound.text().to_owned(),
        source: bound.source(),
    })
}

fn decode_original_request(
    raw: &str,
    limit: usize,
) -> Result<(Value, ServerCommand), OrdinaryWirePreflightError> {
    use OrdinaryWirePreflightError::InvalidFrame;

    if raw.len() > limit || !raw.trim_start().starts_with('{') {
        return Err(InvalidFrame);
    }
    let frame: StrictRequest = serde_json::from_str(raw).map_err(|_| InvalidFrame)?;
    let request_id = frame.id.into_validated_value().ok_or(InvalidFrame)?;
    let command = ServerCommand::decode_client(&frame.payload.0).map_err(|_| InvalidFrame)?;
    Ok((request_id, command))
}

/// Strict framing only. The caller must independently verify the live
/// authorization, exact preissued scope, and supported command body.
pub(crate) fn decode_original_message_request(
    raw: &str,
) -> Result<(Value, ServerCommand), OrdinaryWirePreflightError> {
    let (id, command) = decode_original_request(raw, MAX_SIGNED_DISPATCH_WIRE_FRAME_BYTES)?;
    if command.type_tag() != "message.dispatch" {
        return Err(OrdinaryWirePreflightError::InvalidFrame);
    }
    Ok((id, command))
}

fn typed_dispatch_mode(value: &Value) -> bool {
    let Some(mode) = value.as_object() else {
        return false;
    };
    match mode.get("type").and_then(Value::as_str) {
        Some("start_immediately" | "queue_after_active") => mode.len() == 1,
        Some("steer_active" | "restart_active") => {
            mode.len() == 2 && mode.get("targetRunId").and_then(Value::as_str).is_some()
        }
        Some("defer_start") => {
            mode.len() == 1
                || (mode.len() == 2 && mode.get("workspaceStrategy").is_some_and(Value::is_object))
        }
        _ => false,
    }
}

// String.prototype.trim excludes Unicode NEL (U+0085) while including BOM.
// Keep this exact pinned privilege test separate from the narrower binder's
// deliberately conservative slash refusal.
fn js_edge_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
            | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
            | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

const REQUIRED: [&str; 8] = [
    "commandId",
    "threadId",
    "messageId",
    "createdBy",
    "creationSource",
    "text",
    "attachments",
    "dispatchMode",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrdinaryTextSource {
    Web,
    Mobile,
}

impl OrdinaryTextSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Mobile => "mobile",
        }
    }
}

/// Shape-checked evidence, not an authorization token. No unconstrained
/// request body or optional model, scheduling, or output fields are carried.
pub struct OrdinaryTextDispatch<'a> {
    command_id: &'a CommandId,
    thread: &'a ThreadId,
    message: MessageId,
    text: &'a str,
    source: OrdinaryTextSource,
}

impl OrdinaryTextDispatch<'_> {
    pub fn command_id(&self) -> &CommandId {
        self.command_id
    }

    pub fn thread_id(&self) -> &ThreadId {
        self.thread
    }

    pub fn message_id(&self) -> &MessageId {
        &self.message
    }

    pub fn text(&self) -> &str {
        self.text
    }

    pub fn source(&self) -> OrdinaryTextSource {
        self.source
    }
}

/// Admit only the required pinned fields of the literal start_immediately
/// branch, with no optional fields present even if they are null or false.
pub fn bind_ordinary_text_dispatch<'a>(
    command: &'a ServerCommand,
    expected_thread: &ThreadId,
    expected_message: &MessageId,
) -> Decoded<OrdinaryTextDispatch<'a>> {
    if command.type_tag() != "message.dispatch" || command.origin() != Origin::Client {
        return Err(refused());
    }
    let body = command.body();
    if body.len() != REQUIRED.len() || !REQUIRED.into_iter().all(|key| body.contains_key(key)) {
        return Err(refused());
    }
    let message_id = body["messageId"].as_str().ok_or_else(refused)?;
    if ![
        command.command_id().as_str(),
        expected_thread.as_str(),
        message_id,
    ]
    .into_iter()
    .all(canonical_id)
        || command.thread_id() != expected_thread
        || message_id != expected_message.as_str()
        || body["createdBy"].as_str() != Some("user")
        || !body["attachments"].as_array().is_some_and(Vec::is_empty)
        || !body["dispatchMode"].as_object().is_some_and(|mode| {
            mode.len() == 1 && mode.get("type").and_then(Value::as_str) == Some("start_immediately")
        })
    {
        return Err(refused());
    }
    let source = match body["creationSource"].as_str() {
        Some("web") => OrdinaryTextSource::Web,
        Some("mobile") => OrdinaryTextSource::Mobile,
        _ => return Err(refused()),
    };

    let text = body["text"].as_str().ok_or_else(refused)?;
    if text.len() > MAX_ORDINARY_TEXT_BYTES {
        return Err(refused());
    }
    // Match JS edge trimming for the common slash/recovery entry points,
    // including BOM before the slash, without changing the actual prompt.
    let inspected = text.trim_matches(edge_whitespace);
    if inspected.is_empty()
        || inspected.starts_with('/')
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(refused());
    }

    Ok(OrdinaryTextDispatch {
        command_id: command.command_id(),
        thread: command.thread_id(),
        message: expected_message.clone(),
        text,
        source,
    })
}

fn edge_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn canonical_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4_096
        && value.trim_matches(edge_whitespace) == value
        && !value.chars().any(char::is_control)
}

fn refused() -> Invalid {
    Invalid("message dispatch is outside the ordinary text fixture scope".into())
}
