//! Connect to the opt-in synthetic thread using the real loopback transport.
use std::{
    io,
    net::{SocketAddr, TcpStream},
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{
    Message, WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};

const TIMEOUT: Duration = Duration::from_secs(3);
const RPC_ID: &str = "native-preview";
pub const MAX_DRAFT_BYTES: usize = 512;
const SEND_ID: &str = "native-send";
const THREAD_ID: &str = "launch-check-thread";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    pub sequence: u64,
    pub title: String,
    pub messages: Vec<TranscriptMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptMessage {
    id: String,
    pub author: &'static str,
    pub text: String,
}

const LIVE_ID: &str = "native-live";
const LIVE_POLL: Duration = Duration::from_millis(250);
const LIVE_IDLE: Duration = Duration::from_secs(4);

pub enum LiveUpdate {
    Connected(Transcript),
    Changed(Transcript),
    Reconnecting,
    Disconnected,
}

type PreviewResult<T> = Result<T, &'static str>;

#[derive(Deserialize)]
struct Permissions {
    authenticated: bool,
    scopes: Vec<String>,
    permissions: Vec<String>,
}

#[derive(Clone)]
pub struct Session {
    server: SocketAddr,
    cookie: String,
    writable: bool,
}

#[derive(Clone)]
pub struct Draft {
    id: String,
    pub text: String,
}

impl Draft {
    pub fn new(text: String) -> PreviewResult<Self> {
        if text.trim().is_empty() || text.len() > MAX_DRAFT_BYTES {
            return Err("Use a nonblank message no longer than 512 bytes.");
        }
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            text,
        })
    }
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .build()
        .into()
}

impl Session {
    pub fn login(server: SocketAddr, nonce: &str) -> PreviewResult<Self> {
        if !server.ip().is_loopback() || server.port() == 0 || !token(nonce) {
            return Err("Use a loopback server and a fresh test bootstrap credential.");
        }
        let agent = http_agent();
        let origin = format!("http://{server}");
        let mut session = agent
            .post(format!("{origin}/api/auth/browser-session"))
            .header("Origin", &origin)
            .send_json(json!({"credential": nonce}))
            .map_err(|_| "Test sign-in failed. Restart with a fresh bootstrap credential.")?;
        let cookie = session
            .headers()
            .get("Set-Cookie")
            .and_then(|header| header.to_str().ok())
            .and_then(|header| header.split(';').next())
            .filter(|cookie| valid_cookie(cookie))
            .ok_or("The test server did not issue its session cookie.")?
            .to_owned();
        let permissions: Permissions = session
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| "The test server returned an invalid session.")?;
        let has = |scope: &str| {
            permissions.scopes.iter().any(|entry| entry == scope)
                && permissions.permissions.iter().any(|entry| entry == scope)
        };
        if !permissions.authenticated || !has("orchestration:read") {
            return Err("The test session cannot read transcripts.");
        }
        Ok(Self {
            server,
            cookie,
            writable: has("orchestration:operate"),
        })
    }

    pub fn can_send(&self) -> bool {
        self.writable
    }

    fn socket(&self) -> PreviewResult<WebSocket<TcpStream>> {
        let server = self.server;
        let origin = format!("http://{server}");
        let agent = http_agent();
        let ticket: Ticket = agent
            .post(format!("{origin}/api/auth/websocket-ticket/rpc"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .send_empty()
            .map_err(|_| "The test server did not grant an RPC ticket.")?
            .body_mut()
            .with_config()
            .limit(4096)
            .read_json()
            .map_err(|_| "The RPC ticket response was invalid.")?;
        if !token(&ticket.ticket) {
            return Err("The RPC ticket response was invalid.");
        }
        let mut request = format!(
            "ws://{server}/ws?orchestrationProtocol=2&wsTicket={}",
            ticket.ticket
        )
        .into_client_request()
        .map_err(|_| "The test socket address was invalid.")?;
        request.headers_mut().insert(
            "Origin",
            origin
                .parse()
                .map_err(|_| "The test server origin was invalid.")?,
        );
        let socket = TcpStream::connect_timeout(&server, TIMEOUT)
            .and_then(|socket| {
                socket.set_read_timeout(Some(TIMEOUT))?;
                socket.set_write_timeout(Some(TIMEOUT))?;
                Ok::<_, io::Error>(socket)
            })
            .map_err(|_| "The test socket was unavailable.")?;
        let config = WebSocketConfig::default()
            .max_frame_size(Some(64 * 1024))
            .max_message_size(Some(64 * 1024));
        let (ws, _) = client_with_config(request, socket, Some(config))
            .map_err(|_| "The test socket rejected the RPC ticket.")?;
        Ok(ws)
    }

    pub fn watch(&self, initial: Transcript) -> PreviewResult<async_channel::Receiver<LiveUpdate>> {
        // Each window owns one receiver; dropping it stops the worker, including
        // during an idle socket read or on the next bounded connection timeout.
        let (tx, rx) = async_channel::bounded(4);
        let session = self.clone();
        thread::Builder::new()
            .name("native-test-live".into())
            .spawn(move || session.watch_loop(initial, tx))
            .map_err(|_| "Could not start live test updates.")?;
        Ok(rx)
    }

    fn watch_loop(&self, mut current: Transcript, updates: async_channel::Sender<LiveUpdate>) {
        let mut attempts = 0;
        while !updates.is_closed() {
            let connection_started = Instant::now();
            let mut synchronized = false;
            let result = self.watch_once(&mut current, &updates, &mut synchronized);
            if updates.is_closed() || result.is_ok() {
                break;
            }
            if synchronized && connection_started.elapsed() > TIMEOUT {
                attempts = 0;
            }
            if attempts == 3 {
                let _ = updates.send_blocking(LiveUpdate::Disconnected);
                break;
            }
            if updates.send_blocking(LiveUpdate::Reconnecting).is_err() {
                break;
            }
            // 0.5s, 1s, then 2s between failures; bail early when the window drops.
            let ticks = 2usize << attempts;
            attempts += 1;
            for _ in 0..ticks {
                if updates.is_closed() {
                    return;
                }
                thread::sleep(LIVE_POLL);
            }
        }
    }

    fn watch_once(
        &self,
        current: &mut Transcript,
        updates: &async_channel::Sender<LiveUpdate>,
        synchronized: &mut bool,
    ) -> PreviewResult<()> {
        let mut ws = self.socket()?;
        ws.get_mut()
            .set_read_timeout(Some(LIVE_POLL))
            .map_err(|_| "Could not set the live read timeout.")?;
        ws.send(message(json!({
            "_tag":"Request","id":LIVE_ID,"tag":"orchestration.subscribeThread",
            "payload":{
                "threadId":THREAD_ID,
                "afterSequence":current.sequence,
                "requestCompletionMarker":true,
            },
        })))
        .map_err(|_| "Could not subscribe to live test updates.")?;
        let started = Instant::now();
        let mut last_inbound = started;
        let mut ping = None;
        while !updates.is_closed() {
            if !*synchronized && started.elapsed() >= TIMEOUT {
                return Err("Live test updates did not synchronize.");
            }
            if ping.is_some_and(|time: Instant| time.elapsed() >= TIMEOUT) {
                return Err("Live test updates stopped responding.");
            }
            match ws.read() {
                Ok(Message::Text(raw)) => {
                    last_inbound = Instant::now();
                    let frame: Value = serde_json::from_str(raw.as_str())
                        .map_err(|_| "Invalid live test update.")?;
                    if frame["_tag"] == "Pong" {
                        ping = None;
                        continue;
                    }
                    if frame["_tag"] != "Chunk" || frame["requestId"] != LIVE_ID {
                        return Err("The server ended live test updates.");
                    }
                    let mut changed = false;
                    let mut ready = false;
                    for item in frame["values"]
                        .as_array()
                        .ok_or("Invalid live test update.")?
                    {
                        match item["kind"].as_str() {
                            Some("synchronized") => {
                                ready = !*synchronized;
                                *synchronized = true;
                            }
                            Some("snapshot") => {
                                // The original server may fall back to a full snapshot for a stale cursor.
                                *current = decode_snapshot(item)?;
                                changed = true;
                            }
                            Some("event") => changed |= current.apply(item)?,
                            _ => return Err("Invalid live test update."),
                        }
                    }
                    ws.send(message(json!({"_tag":"Ack","requestId":LIVE_ID})))
                        .map_err(|_| "Could not acknowledge a live test update.")?;
                    if *synchronized && (ready || changed) {
                        let update = if ready {
                            LiveUpdate::Connected(current.clone())
                        } else {
                            LiveUpdate::Changed(current.clone())
                        };
                        if updates.send_blocking(update).is_err() {
                            break;
                        }
                    }
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => {
                    ws.flush().map_err(|_| "The live test connection ended.")?;
                }
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    if ping.is_none() && last_inbound.elapsed() >= LIVE_IDLE {
                        ws.send(message(json!({"_tag":"Ping"})))
                            .map_err(|_| "The live test connection ended.")?;
                        ping = Some(Instant::now());
                    }
                }
                _ => return Err("The live test connection ended."),
            }
        }

        let _ = ws.send(message(
            json!({"_tag":"Interrupt","requestId":LIVE_ID,"interruptors":[]}),
        ));
        let _ = ws.close(None);
        Ok(())
    }

    pub fn send_and_read(&self, draft: &Draft) -> PreviewResult<Transcript> {
        if !self.can_send() {
            return Err(
                "This session is read-only. Start the server with --test-turn-submit to enable test sends.",
            );
        }
        let mut ws = self.socket()?;
        ws.send(message(json!({
            "_tag":"Request","id":SEND_ID,"tag":"orchestration.dispatchCommand",
            "payload":{
                "type":"message.dispatch","commandId":draft.id,
                "threadId":THREAD_ID,"messageId":format!("user-{}",draft.id),
                "text":draft.text,"createdBy":"user","creationSource":"web",
                "attachments":[],"dispatchMode":{"type":"start_immediately"}
            },
        })))
        .map_err(|_| "Could not send the test message. Retry to confirm.")?;
        let receipt = read_frame(&mut ws)?;
        if receipt["_tag"] != "Exit" || receipt["requestId"] != SEND_ID {
            return Err("Could not confirm the test message. Retry to confirm.");
        }
        if receipt["exit"]["_tag"] == "Failure" {
            return Err("The server rejected the test message. Edit it or try again.");
        }
        if receipt["exit"]["_tag"] != "Success"
            || receipt["exit"]["value"]["sequence"].as_u64().is_none()
        {
            return Err("Could not confirm the test message. Retry to confirm.");
        }
        let _ = ws.close(None);
        let snapshot = self.transcript().map_err(
            |_| "Message saved, but chat refresh failed. Retry to refresh without duplicating it.",
        )?;
        Ok(snapshot)
    }

    pub fn transcript(&self) -> PreviewResult<Transcript> {
        let mut ws = self.socket()?;
        ws.send(message(json!({
            "_tag":"Request","id":RPC_ID,"tag":"orchestration.subscribeThread",
            "payload":{"threadId":THREAD_ID},
        })))
        .map_err(|_| "Could not request the test transcript.")?;
        let snapshot = decode(&read_frame(&mut ws)?)?;
        for frame in [
            json!({"_tag":"Ack","requestId":RPC_ID}),
            json!({"_tag":"Interrupt","requestId":RPC_ID,"interruptors":[]}),
        ] {
            ws.send(message(frame))
                .map_err(|_| "The test socket disconnected.")?;
        }
        let _ = ws.close(None);
        Ok(snapshot)
    }
}

fn read_frame(ws: &mut WebSocket<TcpStream>) -> PreviewResult<Value> {
    for _ in 0..8 {
        match ws
            .read()
            .map_err(|_| "The test connection ended before a reply arrived.")?
        {
            Message::Text(frame) => {
                return serde_json::from_str(frame.as_str())
                    .map_err(|_| "The test server returned an invalid RPC frame.");
            }
            Message::Ping(_) | Message::Pong(_) => {
                ws.flush().map_err(|_| "The test socket disconnected.")?
            }
            _ => return Err("The test connection ended before a reply arrived."),
        }
    }
    Err("The test server did not send an RPC reply.")
}

fn message(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_cookie(value: &str) -> bool {
    value.split_once('=').is_some_and(|(name, secret)| {
        name.starts_with("t3_native_")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && token(secret)
    })
}

fn decode(frame: &Value) -> PreviewResult<Transcript> {
    let invalid = "The test server did not send a valid transcript snapshot.";
    if frame["_tag"] != "Chunk" || frame["requestId"] != RPC_ID {
        return Err(invalid);
    }
    decode_snapshot(&frame["values"][0])
}

fn decode_snapshot(item: &Value) -> PreviewResult<Transcript> {
    let invalid = "The test server did not send a valid transcript snapshot.";
    let thread = &item["projection"]["thread"];
    if item["kind"] != "snapshot" || thread["id"] != THREAD_ID {
        return Err(invalid);
    }
    let sequence = item["snapshotSequence"].as_u64().ok_or(invalid)?;
    let title = thread["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(invalid)?
        .to_owned();
    let mut messages = Vec::new();
    for row in item["projection"]["visibleTurnItems"]
        .as_array()
        .ok_or(invalid)?
    {
        if let Some(message) = decode_message(&row["item"])? {
            if messages
                .iter()
                .any(|prior: &TranscriptMessage| prior.id == message.id)
            {
                return Err(invalid);
            }
            messages.push(message);
        }
    }
    Ok(Transcript {
        sequence,
        title,
        messages,
    })
}

fn decode_message(item: &Value) -> PreviewResult<Option<TranscriptMessage>> {
    let invalid = "Invalid live transcript message.";
    let author = match item["type"].as_str() {
        Some("user_message") => "You",
        Some("assistant_message") => "Assistant",
        _ => return Ok(None),
    };
    let id = item["id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(invalid)?
        .to_owned();
    let text = item["text"].as_str().ok_or(invalid)?.to_owned();
    Ok(Some(TranscriptMessage { id, author, text }))
}

impl Transcript {
    fn apply(&mut self, envelope: &Value) -> PreviewResult<bool> {
        let invalid = "Invalid live test update sequence.";
        let sequence = envelope["sequence"].as_u64().ok_or(invalid)?;
        if sequence <= self.sequence {
            return Ok(false);
        }
        if Some(sequence) != self.sequence.checked_add(1) {
            return Err(invalid);
        }
        let event = &envelope["event"];
        if event["threadId"] != THREAD_ID {
            return Err("Received a live update for an unrelated thread.");
        }
        let mut changed = false;
        if event["type"] == "turn-item.updated"
            && let Some(message) = decode_message(&event["payload"])?
        {
            if let Some(old) = self.messages.iter_mut().find(|old| old.id == message.id) {
                changed = *old != message;
                *old = message;
            } else {
                self.messages.push(message);
                changed = true;
            }
        }
        self.sequence = sequence;
        Ok(changed)
    }

    pub fn read_if_current(&mut self, other: Self) -> bool {
        if other.sequence < self.sequence {
            return false;
        }
        let changed = *self != other;
        *self = other;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_mismatched_snapshot_and_malformed_assistant_item() {
        let mut frame = json!({"_tag":"Chunk","requestId":RPC_ID,"values":[{
            "kind":"snapshot","snapshotSequence":1,"projection":{
                "thread":{"id":THREAD_ID,"title":"Example"},
                "visibleTurnItems":[{"item":{"id":"first","type":"assistant_message","text":"Hello"}}],
            }
        }]});
        assert_eq!(
            decode(&frame).unwrap(),
            Transcript {
                sequence: 1,
                title: "Example".into(),
                messages: vec![TranscriptMessage {
                    id: "first".into(),
                    author: "Assistant",
                    text: "Hello".into()
                }]
            }
        );
        frame["values"][0]["projection"]["visibleTurnItems"][0]["item"]["text"] = json!(15);
        assert!(decode(&frame).is_err());
        frame["requestId"] = json!("another-request");
        assert!(decode(&frame).is_err());
    }

    #[test]
    fn live_replay_is_ordered_and_upserts_existing_rows() {
        let mut transcript = Transcript {
            sequence: 5,
            title: "Test".into(),
            messages: vec![],
        };
        let event = |sequence, text| {
            json!({
                "kind":"event","sequence":sequence,"event":{
                     "type":"turn-item.updated","threadId":THREAD_ID,
                     "payload":{"id":"one","type":"assistant_message","text":text},
                },
            })
        };
        assert!(transcript.apply(&event(7, "gap")).is_err());
        assert_eq!(transcript.sequence, 5);
        assert!(transcript.apply(&event(6, "first")).unwrap());
        assert!(!transcript.apply(&event(6, "duplicate")).unwrap());
        assert_eq!(transcript.messages[0].text, "first");
        let stale = transcript.clone();
        assert!(transcript.apply(&event(7, "updated")).unwrap());
        assert!(!transcript.read_if_current(stale));
        assert_eq!(transcript.messages.len(), 1);
        assert_eq!(transcript.messages[0].text, "updated");
    }

    #[test]
    fn test_client_cannot_forward_credentials_to_a_remote_address() {
        assert!(Session::login("192.0.2.1:443".parse().unwrap(), &"a".repeat(64)).is_err());
        assert!(!valid_cookie(&format!("auth={}", "a".repeat(64))));
        assert!(valid_cookie(&format!("t3_native_123={}", "a".repeat(64))));
        assert!(!valid_cookie("t3_native_123=malformed"));
    }
}
