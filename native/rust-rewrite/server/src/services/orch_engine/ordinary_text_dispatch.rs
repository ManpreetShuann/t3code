//! Pure command-shape and identity admission for the ordinary text fixture.
//!
//! This does not authorize the actor, establish whether a thread is a root or
//! can start immediately, check uniqueness, or touch durable/provider state.
//! A caller must bind IDs from its trusted scope and separately enforce those
//! state and authentication preconditions before making any writes or calls.

use serde_json::Value;

use crate::services::orch_engine::{
    command::{Origin, ServerCommand},
    errors::{Decoded, Invalid},
    ids::{CommandId, MessageId, ThreadId},
};

pub const MAX_ORDINARY_TEXT_BYTES: usize = 64 * 1024;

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
