//! Headless native acceptance for the dedicated synthetic search fixture.
//! This diagnostic has no caller-supplied query, thread, path, or provider.

#[path = "search_fixture_client.rs"]
mod client;
pub(crate) use client::{SearchEvent, SearchExit, SearchFixtureClient, checked_query};

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use t3_native_protocol::{
    AUTH_BROWSER_SESSION_PATH, Capabilities, ENVIRONMENT_PATH, EnvironmentDescriptor,
};
use tungstenite::{
    Message, WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};

const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BYTES: usize = 4 * 1024;
const TICKET_PATH: &str = "/api/auth/websocket-ticket/search-fixture";
const SOCKET_PATH: &str = "/ws/search-fixture";
const METHOD: &str = "orchestration.searchThreadStream";
const THREAD: &str = "c1d54c86-b620-448d-99cb-8d77e088c147";
const FIRST: &str = "02cbf2ae-e85f-4bef-9490-6ce04ebd0008";
const ANCHOR: &str = "f3a5ed18-6c93-4d5d-b4c8-d191808eef24";
const RUN: &str = "010fc028-b374-4eea-993e-197df746c2ca";

type Check<T> = Result<T, &'static str>;
type Socket = WebSocket<DeadlineStream>;

#[derive(Deserialize)]
struct Session {
    authenticated: bool,
    permissions: Vec<String>,
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(untagged)]
enum Id {
    Number(u64),
    Text(&'static str),
}

#[derive(Serialize)]
#[serde(tag = "_tag")]
enum Frame {
    Request {
        id: Id,
        tag: &'static str,
        payload: Search,
    },
    Ack {
        #[serde(rename = "requestId")]
        request_id: Id,
    },
    Interrupt {
        #[serde(rename = "requestId")]
        request_id: Id,
    },
    Ping,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Search {
    thread_id: &'static str,
    query: &'static str,
    start: Start,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Start {
    entry_id: &'static str,
    occurrence: u8,
}

/// Reapply the remaining time to every underlying I/O, including handshake
/// and each part of fragmented TCP reads. Slow bytes cannot renew the budget.
struct DeadlineStream {
    stream: TcpStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn remaining(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buffer)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.flush()
    }
}

fn hex_token(token: &str) -> bool {
    token.len() == 64
        && token.bytes().any(|b| b != b'0')
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct Fixture {
    server: SocketAddr,
    origin: String,
    agent: ureq::Agent,
    cookie: String,
}

impl Fixture {
    fn login(server: SocketAddr, credential: &str) -> Check<Self> {
        if !server.ip().is_loopback() || server.port() == 0 || !hex_token(credential) {
            return Err("Use a fresh disposable loopback search fixture and bootstrap credential.");
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(HTTP_TIMEOUT))
            .build()
            .into();
        let origin = format!("http://{server}");
        let descriptor: EnvironmentDescriptor = agent
            .get(format!("{origin}{ENVIRONMENT_PATH}"))
            .call()
            .map_err(|_| "The dedicated search fixture is unavailable.")?
            .body_mut()
            .with_config()
            .limit(MAX_BYTES as u64)
            .read_json()
            .map_err(|_| "The dedicated search fixture is unavailable.")?;
        if descriptor.label != "T3 search stream fixture"
            || descriptor.orchestration_protocol_version != Some(2)
            || descriptor.capabilities != Capabilities::default()
        {
            return Err("The dedicated search fixture is unavailable.");
        }
        // An ordinary server returns 404 here. Never use its bootstrap or
        // ordinary RPC routes as a fallback.
        match agent
            .post(format!("{origin}{TICKET_PATH}"))
            .header("Origin", &origin)
            .send_empty()
        {
            Err(ureq::Error::StatusCode(401)) => {}
            _ => return Err("The dedicated search fixture is unavailable."),
        }
        let mut response = agent
            .post(format!("{origin}{AUTH_BROWSER_SESSION_PATH}"))
            .header("Origin", &origin)
            .send_json(json!({"credential":credential}))
            .map_err(|_| "The search fixture refused bootstrap.")?;
        let cookie = response
            .headers()
            .get("Set-Cookie")
            .and_then(|header| header.to_str().ok())
            .and_then(|value| value.split(';').next())
            .filter(|cookie| cookie.len() <= 256)
            .ok_or("The search fixture did not return a session cookie.")?
            .to_owned();
        let session: Session = response
            .body_mut()
            .with_config()
            .limit(MAX_BYTES as u64)
            .read_json()
            .map_err(|_| "The search fixture returned an invalid session.")?;
        if !session.authenticated || session.permissions != ["orchestration:read"] {
            return Err("The search fixture did not provide a read-only session.");
        }
        Ok(Self {
            server,
            origin,
            agent,
            cookie,
        })
    }

    fn connect(&self) -> Check<Socket> {
        let ticket: Ticket = self
            .agent
            .post(format!("{}{TICKET_PATH}", self.origin))
            .header("Origin", &self.origin)
            .header("Cookie", &self.cookie)
            .send_empty()
            .map_err(|_| "The search fixture did not grant a socket ticket.")?
            .body_mut()
            .with_config()
            .limit(MAX_BYTES as u64)
            .read_json()
            .map_err(|_| "The search fixture returned an invalid socket ticket.")?;
        if !hex_token(&ticket.ticket) {
            return Err("The search fixture returned an invalid socket ticket.");
        }

        let mut upgrade = format!(
            "ws://{}{SOCKET_PATH}?orchestrationProtocol=2&wsTicket={}",
            self.server, ticket.ticket
        )
        .into_client_request()
        .map_err(|_| "The search fixture socket URL was invalid.")?;
        upgrade.headers_mut().insert(
            "Origin",
            self.origin
                .parse()
                .map_err(|_| "The search fixture origin was invalid.")?,
        );
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        let stream = TcpStream::connect_timeout(&self.server, SOCKET_TIMEOUT)
            .map_err(|_| "The search fixture socket was unavailable.")?;
        let config = WebSocketConfig::default()
            .max_frame_size(Some(MAX_BYTES))
            .max_message_size(Some(MAX_BYTES));
        let (socket, _) =
            client_with_config(upgrade, DeadlineStream { stream, deadline }, Some(config))
                .map_err(|_| "The search fixture refused the socket upgrade.")?;
        Ok(socket)
    }
}

fn send(socket: &mut Socket, frame: Frame) -> Check<()> {
    let text =
        serde_json::to_string(&frame).map_err(|_| "Could not encode a search fixture frame.")?;
    socket
        .send(Message::Text(text.into()))
        .map_err(|_| "Could not write a search fixture frame.")
}

fn expect_json(socket: &mut Socket, expected: Value) -> Check<()> {
    match socket.read() {
        Ok(Message::Text(text))
            if serde_json::from_str::<Value>(text.as_str()).ok().as_ref() == Some(&expected) =>
        {
            Ok(())
        }
        _ => Err("The search fixture returned an unexpected RPC frame."),
    }
}

fn expect_close(socket: &mut Socket) -> Check<()> {
    match socket.read() {
        Ok(Message::Close(None)) => {
            // tungstenite queues the RFC close response when it reads Close.
            let _ = socket.flush();
            Ok(())
        }
        _ => Err("The search fixture did not close cleanly after Exit."),
    }
}

fn start(socket: &mut Socket, id: Id, query: &'static str) -> Check<()> {
    send(
        socket,
        Frame::Request {
            id,
            tag: METHOD,
            payload: Search {
                thread_id: THREAD,
                query,
                start: Start {
                    entry_id: ANCHOR,
                    occurrence: 1,
                },
            },
        },
    )
}

fn provisional(socket: &mut Socket, id: Id) -> Check<()> {
    expect_json(
        socket,
        json!({"_tag":"Chunk","requestId":id,"values":[{
            "complete":false,"snapshotSequence":7,"totalMatches":1,"activeIndex":0,
            "match":{"entryId":ANCHOR,"runId":RUN,"occurrence":1}
        }]}),
    )
}

fn barrier(socket: &mut Socket) -> Check<()> {
    send(socket, Frame::Ping)?;
    expect_json(socket, json!({"_tag":"Pong"}))
}

fn finish(socket: &mut Socket, id: Id) -> Check<()> {
    barrier(socket)?;
    send(socket, Frame::Ack { request_id: id })?;
    expect_json(
        socket,
        json!({
            "_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":null}
        }),
    )?;
    expect_close(socket)
}

pub(crate) fn check(server: SocketAddr, credential: &str) -> Check<()> {
    let fixture = Fixture::login(server, credential)?;

    let mut socket = fixture.connect()?;
    let id = Id::Number(9);
    start(&mut socket, id, "résumé")?;
    provisional(&mut socket, id)?;
    // The string "9" must not grant credit for the integer 9. Ping is an
    // ordered barrier: any unexpectedly released frame would precede Pong.
    send(
        &mut socket,
        Frame::Ack {
            request_id: Id::Text("9"),
        },
    )?;
    barrier(&mut socket)?;
    send(&mut socket, Frame::Ack { request_id: id })?;
    expect_json(
        &mut socket,
        json!({"_tag":"Chunk","requestId":id,"values":[{
            "snapshotSequence":7,"totalMatches":3,"activeIndex":2,
            "match":{"entryId":ANCHOR,"runId":RUN,"occurrence":1},
            "navigation":[
                {"entryId":FIRST,"runId":RUN,"count":1,"startIndex":0},
                {"entryId":ANCHOR,"runId":RUN,"count":2,"startIndex":1}
            ]
        }]}),
    )?;
    finish(&mut socket, id)?;

    let mut socket = fixture.connect()?;
    let id = Id::Text("interrupt");
    start(&mut socket, id, "résumé")?;
    provisional(&mut socket, id)?;
    send(&mut socket, Frame::Interrupt { request_id: id })?;
    expect_json(
        &mut socket,
        json!({"_tag":"Exit","requestId":id,"exit":{
            "_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]
        }}),
    )?;
    expect_close(&mut socket)?;

    let mut socket = fixture.connect()?;
    let id = Id::Text("empty");
    start(&mut socket, id, "not in the fixture")?;
    expect_json(
        &mut socket,
        json!({"_tag":"Chunk","requestId":id,"values":[{
            "snapshotSequence":7,"totalMatches":0,"activeIndex":0,"match":null,"navigation":[]
        }]}),
    )?;
    finish(&mut socket, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_refuses_invalid_address_or_bootstrap_before_network() {
        for (address, credential) in [
            ("192.0.2.1:3000", "a".repeat(64)),
            ("127.0.0.1:0", "a".repeat(64)),
            ("127.0.0.1:3000", "A".repeat(64)),
            ("127.0.0.1:3000", "0".repeat(64)),
            ("127.0.0.1:3000", String::new()),
        ] {
            assert_eq!(
                check(address.parse().unwrap(), &credential),
                Err("Use a fresh disposable loopback search fixture and bootstrap credential.")
            );
        }
    }

    #[test]
    fn frame_encoding_keeps_integer_and_string_ids_distinct() {
        let value = |request_id| serde_json::to_value(Frame::Ack { request_id }).unwrap();
        assert_eq!(value(Id::Number(9)), json!({"_tag":"Ack","requestId":9}));
        assert_eq!(value(Id::Text("9")), json!({"_tag":"Ack","requestId":"9"}));
    }
}
