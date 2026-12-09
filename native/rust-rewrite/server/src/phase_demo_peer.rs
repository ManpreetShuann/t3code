//! One-turn ACP V2 peers for explicitly opted-in Rust demos.
//! This peer only speaks over an injected in-memory duplex stream. It opens
//! no paths, processes, sockets, provider accounts, or credentials.

use std::{io, path::Path, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split},
    sync::oneshot,
    task::{JoinHandle, spawn_local},
    time::timeout,
};

use crate::acp_transport::{AcpTransport, Frame, RequestId};

pub(crate) const MODEL: &str = "inert-dormant-model";
pub(crate) const PROMPT: &str = "Send on the signed original socket.";
pub(crate) const REPLY: &str = "This reply belongs to the signed original command.";
pub(crate) const STOPPED_PREFIX: &str = "This provisional reply must be discarded after Stop.";

const SESSION: &str = "signed-original-dispatch-peer";
const HANDSHAKE: Duration = Duration::from_secs(5);
const WAIT_FOR_CLIENT: Duration = Duration::from_secs(90);
const MAX_FIXTURE_TEXT_BYTES: usize = 2 * 1024;

enum ReplyMode {
    Fixed,
    Stopped,
    Echo { generated_workspace: String },
}

impl ReplyMode {
    fn validate_workspace(&self, cwd: &str) -> bool {
        match self {
            Self::Echo {
                generated_workspace,
            } => cwd == generated_workspace,
            Self::Fixed | Self::Stopped => true,
        }
    }

    fn reply(&self, prompt: &Value) -> Option<(&'static str, String)> {
        match self {
            Self::Fixed | Self::Stopped
                if prompt
                    == &json!({
                        "sessionId": SESSION, "prompt": [{"type":"text","text":PROMPT}]
                    }) =>
            {
                Some(match self {
                    Self::Stopped => ("interrupted-fixture-prefix", STOPPED_PREFIX.to_owned()),
                    _ => ("authored-fixture-reply", REPLY.to_owned()),
                })
            }
            Self::Echo { .. } => {
                let text = fixture_text(prompt)?;
                Some(("authored-fixture-reply", format!("Synthetic echo: {text}")))
            }
            _ => None,
        }
    }
}

fn fixture_text(request: &Value) -> Option<&str> {
    let [content] = request.get("prompt")?.as_array()?.as_slice() else {
        return None;
    };
    let text = content.get("text")?.as_str()?;
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    (text.len() <= MAX_FIXTURE_TEXT_BYTES
        && !trimmed.is_empty()
        && !trimmed.starts_with('/')
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        && request
            == &json!({
                "sessionId":SESSION,"prompt":[{"type":"text","text":text}]
            }))
        .then_some(text)
}

type Wire = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

/// Constructed only after the in-process peer reaches its private activation gate.
pub(crate) struct ParkedNatural {
    alive: std::sync::Weak<()>,
    stream: DuplexStream,
    closed: oneshot::Receiver<()>,
    start: oneshot::Sender<()>,
    peer: JoinHandle<io::Result<()>>,
}

impl ParkedNatural {
    pub(crate) async fn start() -> io::Result<Self> {
        Self::start_for(ReplyMode::Fixed).await
    }

    /// Explicit developer-only mode. The trusted host must supply the exact
    /// workspace already admitted by its generated owner, never a client's
    /// requested CWD. The peer only compares the string; it opens no path.
    pub(crate) async fn start_generated_text(generated_workspace: String) -> io::Result<Self> {
        if generated_workspace.len() > 16 * 1024
            || generated_workspace.contains('\0')
            || !Path::new(&generated_workspace).is_absolute()
        {
            return Err(refused());
        }
        Self::start_for(ReplyMode::Echo {
            generated_workspace,
        })
        .await
    }

    async fn start_for(mode: ReplyMode) -> io::Result<Self> {
        let (stream, synthetic) = duplex(4096);
        let (eof, closed) = oneshot::channel();
        let (ready, announced) = oneshot::channel();
        let (start, activated) = oneshot::channel();
        let peer = spawn_local(async move {
            // This task is the sole strong owner both parked and active.
            let alive = std::sync::Arc::new(());
            ready
                .send(std::sync::Arc::downgrade(&alive))
                .map_err(|_| refused())?;
            // Dropping the host-side start gate retires a parked peer without
            // opening any ACP phase or consuming its handshake deadline.
            activated.await.map_err(|_| refused())?;
            let result = run_one(synthetic, eof, mode).await;
            drop(alive);
            result
        });
        let alive = timeout(HANDSHAKE, announced)
            .await
            .map_err(|_| io::ErrorKind::TimedOut)?
            .map_err(|_| refused())?;
        Ok(Self {
            alive,
            stream,
            closed,
            start,
            peer,
        })
    }

    pub(crate) fn readiness(&self) -> std::sync::Weak<()> {
        self.alive.clone()
    }

    pub(crate) async fn wait_for_exit(&mut self) {
        let _ = (&mut self.peer).await;
    }

    pub(crate) fn activate(
        self,
    ) -> io::Result<(
        DuplexStream,
        oneshot::Receiver<()>,
        JoinHandle<io::Result<()>>,
    )> {
        self.start.send(()).map_err(|_| refused())?;
        Ok((self.stream, self.closed, self.peer))
    }
}

pub(crate) async fn run(stream: DuplexStream, eof: oneshot::Sender<()>) -> io::Result<()> {
    run_one(stream, eof, ReplyMode::Fixed).await
}

pub(crate) async fn run_stopped(stream: DuplexStream, eof: oneshot::Sender<()>) -> io::Result<()> {
    run_one(stream, eof, ReplyMode::Stopped).await
}

async fn run_one(
    stream: DuplexStream,
    eof: oneshot::Sender<()>,
    mode: ReplyMode,
) -> io::Result<()> {
    let (reader, writer) = split(stream);
    let mut wire = AcpTransport::new(BufReader::new(reader), writer);

    let (init_id, init) = read_request(&mut wire, "initialize", HANDSHAKE).await?;
    let info = init
        .get("info")
        .and_then(Value::as_object)
        .ok_or_else(refused)?;
    if !["name", "version"].into_iter().all(|field| {
        info.get(field)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty() && s.len() <= 128)
    }) || init
        != json!({
            "protocolVersion": 2,
            "info": info,
            "capabilities": {},
            "clientInfo": info,
            "clientCapabilities": {}
        })
    {
        return Err(refused());
    }
    send(
        &mut wire,
        Frame::Success {
            id: init_id.clone(),
            result: json!({"protocolVersion":2,"info":{"name":"authored-fixture","version":"1"}}),
        },
    )
    .await?;

    let (session_id, request) = read_request(&mut wire, "session/new", HANDSHAKE).await?;
    let cwd = request
        .get("cwd")
        .and_then(Value::as_str)
        .ok_or_else(refused)?;
    if session_id == init_id
        || cwd.len() > 16 * 1024
        || cwd.contains('\0')
        || !Path::new(cwd).is_absolute()
        || !mode.validate_workspace(cwd)
        || request != json!({"cwd":cwd,"mcpServers":[]})
    {
        return Err(refused());
    }
    send(
        &mut wire,
        Frame::Success {
            id: session_id.clone(),
            result: json!({"sessionId":SESSION,"configOptions":[{
                "configId":"model","name":"Fixture model","category":"model",
                "type":"select","currentValue":MODEL,
                "options":[{"value":MODEL,"name":"Fixture model"}]
            }]}),
        },
    )
    .await?;

    let (prompt_id, request) = read_request(&mut wire, "session/prompt", WAIT_FOR_CLIENT).await?;
    if prompt_id == init_id || prompt_id == session_id {
        return Err(refused());
    }
    let (message_id, text) = mode.reply(&request).ok_or_else(refused)?;
    // The phased responder acknowledges prompt admission before emitting the
    // text and V2 terminal update. No second prompt is accepted.
    send(
        &mut wire,
        Frame::Success {
            id: prompt_id,
            result: json!({}),
        },
    )
    .await?;
    update(
        &mut wire,
        json!({"sessionUpdate":"agent_message_chunk","messageId":message_id,
            "content":{"type":"text","text":text}}),
    )
    .await?;

    let stop_reason = if matches!(mode, ReplyMode::Stopped) {
        // The provisional chunk is not a committed reply. Only the exact ACP
        // cancellation notification from the same session can end this turn.
        match read(&mut wire, WAIT_FOR_CLIENT).await? {
            Some(Frame::Notification { method, params })
                if method == "session/cancel" && params == Some(json!({"sessionId":SESSION})) => {}
            _ => return Err(refused()),
        }
        "cancelled"
    } else {
        "end_turn"
    };
    update(
        &mut wire,
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":stop_reason}),
    )
    .await?;
    if read(&mut wire, WAIT_FOR_CLIENT).await?.is_some() {
        return Err(refused());
    }
    // Only a clean EOF after the one exact turn can attest peer retirement.
    drop(wire);
    eof.send(()).map_err(|_| refused())
}

async fn read_request(
    wire: &mut Wire,
    expected: &str,
    limit: Duration,
) -> io::Result<(RequestId, Value)> {
    match read(wire, limit).await? {
        Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) if method == expected => Ok((id, params)),
        _ => Err(refused()),
    }
}

async fn read(wire: &mut Wire, limit: Duration) -> io::Result<Option<Frame>> {
    timeout(limit, wire.read_frame())
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())
}

async fn update(wire: &mut Wire, update: Value) -> io::Result<()> {
    send(
        wire,
        Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId":SESSION,"update":update})),
        },
    )
    .await
}

async fn send(wire: &mut Wire, frame: Frame) -> io::Result<()> {
    timeout(HANDSHAKE, wire.write_frame(&frame))
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())
}

fn refused() -> io::Error {
    io::Error::other("The in-process ACP demo did not complete its one authorized turn.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(text: &str) -> Value {
        json!({"sessionId":SESSION,"prompt":[{"type":"text","text":text}]})
    }

    #[test]
    fn generated_plain_text_echo_is_deterministic_and_pinned_to_workspace() {
        let mode = ReplyMode::Echo {
            generated_workspace: "/tmp/generated/workspace".into(),
        };
        assert!(mode.validate_workspace("/tmp/generated/workspace"));
        assert!(!mode.validate_workspace("/tmp/generated/other"));
        assert!(!mode.validate_workspace("/tmp/generated/workspace/../workspace"));
        let prompt = request(
            "  Two lines
Δ tide chart",
        );
        assert_eq!(
            mode.reply(&prompt),
            Some((
                "authored-fixture-reply",
                "Synthetic echo:   Two lines
Δ tide chart"
                    .into()
            ))
        );
        assert_eq!(mode.reply(&prompt), mode.reply(&prompt));
        assert!(
            !mode
                .reply(&request(&"a".repeat(MAX_FIXTURE_TEXT_BYTES)))
                .unwrap()
                .1
                .is_empty()
        );
        assert!(
            mode.reply(&request(&"é".repeat(MAX_FIXTURE_TEXT_BYTES / 2 + 1)))
                .is_none()
        );
    }

    #[test]
    fn generated_plain_text_rejects_unsupported_parts_and_metadata() {
        for bad_text in [
            "",
            " \u{feff}
",
            "  /plan later",
            "a\0b",
            "a\u{001b}b",
        ] {
            assert!(fixture_text(&request(bad_text)).is_none());
        }
        let mut metadata = request("hello");
        metadata["prompt"][0]["_meta"] = json!({"attachment":"no"});
        let mut extra_root = request("hello");
        extra_root["_meta"] = json!({});
        let mut foreign = request("hello");
        foreign["sessionId"] = json!("foreign");
        for malformed in [
            metadata,
            extra_root,
            foreign,
            json!({"sessionId":SESSION,"prompt":[{"type":"image","text":"hello"}]}),
            json!({"sessionId":SESSION,"prompt":[{"type":"text","text":"hello"},{"type":"text","text":"again"}]}),
        ] {
            assert!(fixture_text(&malformed).is_none());
        }
    }

    #[test]
    fn old_natural_and_stopped_modes_still_require_the_exact_prompt() {
        assert_eq!(
            ReplyMode::Fixed.reply(&request(PROMPT)),
            Some(("authored-fixture-reply", REPLY.into()))
        );
        assert_eq!(
            ReplyMode::Stopped.reply(&request(PROMPT)),
            Some(("interrupted-fixture-prefix", STOPPED_PREFIX.into()))
        );
        assert!(
            ReplyMode::Fixed
                .reply(&request("different prompt"))
                .is_none()
        );
        assert!(
            ReplyMode::Stopped
                .reply(&request("different prompt"))
                .is_none()
        );
    }
}
