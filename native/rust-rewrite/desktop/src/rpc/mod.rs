//! A generic Effect-RPC client for a server started with `--workspace-services`.
//!
//! One socket, any tag. `request` makes a call and `stream` subscribes, both
//! returning handles a GPUI view can await or poll; nothing here touches GPUI.
//! A reader thread owns the socket, answers each `Chunk` with the `Ack` the
//! server waits for, and ends every call that is still open when it closes.
//!
//! ```ignore
//! let client = Client::connect(server, &credential)?;      // off the UI thread
//! let settings = client.request("server.getSettings", json!({})).recv().await?;
//! let status = client.stream("subscribeVcsStatus", json!({"cwd": cwd}));
//! while let StreamEvent::Chunk(value) = status.next().await { /* … */ }
//! ```

mod auth;
mod frames;

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use async_channel::{Receiver, Sender, TrySendError};
use serde_json::Value;
use tungstenite::Message;

pub(crate) use auth::{Endpoint, Scopes, exchange_pairing, http_agent};
pub(crate) use frames::RpcError;

use frames::Incoming;

/// What a subscription delivers. `End` arrives exactly once, last.
// The streaming half of the client ships whole; the first screens only call.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum StreamEvent {
    Chunk(Value),
    End(Result<(), RpcError>),
}

#[allow(dead_code)] // Stream is built by `Client::stream`, which no screen calls yet.
enum Command {
    Request {
        id: u64,
        tag: String,
        payload: Value,
        reply: Sender<Result<Value, RpcError>>,
    },
    Stream {
        id: u64,
        tag: String,
        payload: Value,
        events: Sender<StreamEvent>,
    },
    Interrupt {
        id: u64,
    },
}

enum Pending {
    Call(Sender<Result<Value, RpcError>>),
    Stream(Sender<StreamEvent>),
}

impl Pending {
    fn finish(self, outcome: Result<Value, RpcError>) {
        match self {
            Self::Call(reply) => {
                let _ = reply.try_send(outcome);
            }
            Self::Stream(events) => {
                let _ = events.try_send(StreamEvent::End(outcome.map(|_| ())));
            }
        }
    }
}

/// A signed-in connection. Cloning is cheap; every clone shares one socket.
#[derive(Clone)]
pub(crate) struct Client {
    commands: Sender<Command>,
    next_id: Arc<AtomicU64>,
    scopes: Scopes,
}

impl Client {
    /// Sign in and open the socket. Blocking: call it from a background task.
    pub(crate) fn connect(server: SocketAddr, credential: &str) -> Result<Self, RpcError> {
        let (socket, scopes) = auth::connect(server, credential)?;
        Self::start(socket, scopes)
    }

    /// Open the socket with a persisted bearer session. Blocking.
    /// `RpcError::Unauthorized` means the session was revoked or expired.
    pub(crate) fn connect_bearer(endpoint: &Endpoint, bearer: &str) -> Result<Self, RpcError> {
        let (socket, scopes) = auth::connect_bearer(endpoint, bearer)?;
        Self::start(socket, scopes)
    }

    fn start(
        socket: tungstenite::WebSocket<std::net::TcpStream>,
        scopes: Scopes,
    ) -> Result<Self, RpcError> {
        let (commands, inbox) = async_channel::unbounded();
        thread::Builder::new()
            .name("t3-rpc".into())
            .spawn(move || run(socket, inbox))
            .map_err(|_| RpcError::Transport("Could not start the RPC reader.".into()))?;
        Ok(Self {
            commands,
            next_id: Arc::new(AtomicU64::new(1)),
            scopes,
        })
    }

    /// What the signed-in session is allowed to do.
    #[allow(dead_code)] // Read by the live tests until a screen hides what it cannot ask for.
    pub(crate) fn scopes(&self) -> &Scopes {
        &self.scopes
    }

    fn take_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Call one method. The handle resolves once, with the value or the error.
    pub(crate) fn request(&self, tag: &str, payload: Value) -> Call {
        let (reply, answered) = async_channel::bounded(1);
        let command = Command::Request {
            id: self.take_id(),
            tag: tag.to_owned(),
            payload,
            reply: reply.clone(),
        };
        if let Err(TrySendError::Closed(_)) = self.commands.try_send(command) {
            let _ = reply.try_send(Err(RpcError::Closed));
        }
        Call {
            answered,
            _alive: self.commands.clone(),
        }
    }

    /// Subscribe to a streaming method. Each chunk is acknowledged for you.
    #[allow(dead_code)] // Ships with the client; the first screens only call.
    pub(crate) fn stream(&self, tag: &str, payload: Value) -> Subscription {
        let id = self.take_id();
        let (events, arrivals) = async_channel::unbounded();
        let command = Command::Stream {
            id,
            tag: tag.to_owned(),
            payload,
            events: events.clone(),
        };
        if let Err(TrySendError::Closed(_)) = self.commands.try_send(command) {
            let _ = events.try_send(StreamEvent::End(Err(RpcError::Closed)));
        }
        Subscription {
            id,
            arrivals,
            commands: self.commands.clone(),
            interrupted: false,
        }
    }
}

/// One call's reply. Await it, or poll it from a render.
pub(crate) struct Call {
    answered: Receiver<Result<Value, RpcError>>,
    _alive: Sender<Command>,
}

impl Call {
    pub(crate) async fn recv(self) -> Result<Value, RpcError> {
        self.answered.recv().await.unwrap_or(Err(RpcError::Closed))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn recv_blocking(self) -> Result<Value, RpcError> {
        self.answered
            .recv_blocking()
            .unwrap_or(Err(RpcError::Closed))
    }

    /// The reply if it has arrived, without waiting.
    #[allow(dead_code)] // For a view that polls inside render instead of spawning.
    pub(crate) fn try_recv(&self) -> Option<Result<Value, RpcError>> {
        self.answered.try_recv().ok()
    }
}

/// One subscription. Dropping it interrupts the server's stream.
#[allow(dead_code)] // Ships with the client; the first screens only call.
pub(crate) struct Subscription {
    id: u64,
    arrivals: Receiver<StreamEvent>,
    commands: Sender<Command>,
    interrupted: bool,
}

#[allow(dead_code)] // Ships with the client; the first screens only call.
impl Subscription {
    pub(crate) async fn next(&self) -> StreamEvent {
        self.arrivals
            .recv()
            .await
            .unwrap_or(StreamEvent::End(Err(RpcError::Closed)))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn next_blocking(&self) -> StreamEvent {
        self.arrivals
            .recv_blocking()
            .unwrap_or(StreamEvent::End(Err(RpcError::Closed)))
    }

    #[allow(dead_code)] // For a view that polls inside render instead of spawning.
    pub(crate) fn try_next(&self) -> Option<StreamEvent> {
        self.arrivals.try_recv().ok()
    }

    /// Ask the server to end this stream. Its last event is `End`.
    pub(crate) fn interrupt(&mut self) {
        if !self.interrupted {
            self.interrupted = true;
            let _ = self.commands.try_send(Command::Interrupt { id: self.id });
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.interrupt();
    }
}

/// The reader thread: one socket, every call on it, until the client is gone.
fn run(mut socket: tungstenite::WebSocket<std::net::TcpStream>, inbox: Receiver<Command>) {
    let mut pending: HashMap<u64, Pending> = HashMap::new();
    let mut closing = false;
    loop {
        loop {
            match inbox.try_recv() {
                Ok(Command::Request {
                    id,
                    tag,
                    payload,
                    reply,
                }) => {
                    if send(&mut socket, frames::request(id, &tag, &payload)) {
                        pending.insert(id, Pending::Call(reply));
                    } else {
                        let _ = reply.try_send(Err(RpcError::Closed));
                        closing = true;
                    }
                }
                Ok(Command::Stream {
                    id,
                    tag,
                    payload,
                    events,
                }) => {
                    if send(&mut socket, frames::request(id, &tag, &payload)) {
                        pending.insert(id, Pending::Stream(events));
                    } else {
                        let _ = events.try_send(StreamEvent::End(Err(RpcError::Closed)));
                        closing = true;
                    }
                }
                Ok(Command::Interrupt { id }) => {
                    if !send(&mut socket, frames::interrupt(id)) {
                        closing = true;
                    }
                }
                // Every client went away, so nothing new can be asked for.
                Err(async_channel::TryRecvError::Closed) => closing = true,
                Err(async_channel::TryRecvError::Empty) => break,
            }
        }
        if closing && pending.is_empty() {
            break;
        }
        match socket.read() {
            Ok(Message::Text(text)) => match frames::incoming(&text) {
                Incoming::Chunk { id, values } => {
                    let keep = match pending.get(&id) {
                        Some(Pending::Stream(events)) => values
                            .into_iter()
                            .all(|value| events.try_send(StreamEvent::Chunk(value)).is_ok()),
                        // A one-shot call that streams anyway keeps its first value.
                        Some(Pending::Call(_)) => true,
                        None => false,
                    };
                    // Acknowledge even a chunk nobody reads, or the stream stalls.
                    if !send(&mut socket, frames::ack(id)) {
                        closing = true;
                    }
                    if !keep && let Some(call) = pending.remove(&id) {
                        call.finish(Err(RpcError::Closed));
                        let _ = send(&mut socket, frames::interrupt(id));
                    }
                }
                Incoming::Success { id, value } => {
                    if let Some(call) = pending.remove(&id) {
                        call.finish(Ok(value));
                    }
                }
                Incoming::Failure { id, error } => {
                    if let Some(call) = pending.remove(&id) {
                        call.finish(Err(error));
                    }
                }
                Incoming::Ignored => {}
            },
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
    close_inbox(&inbox);
    for (_, call) in pending.drain() {
        call.finish(Err(RpcError::Closed));
    }
    let _ = socket.close(None);
}

fn send(socket: &mut tungstenite::WebSocket<std::net::TcpStream>, text: String) -> bool {
    socket.send(Message::Text(text.into())).is_ok()
}

#[cfg(test)]
pub(crate) mod live;

// A request may arrive between the last inbox poll and a failed socket read.
// Close first so a racing sender either gets rejected or is drained here.
// Dropping the receiver alone leaves queued reply senders alive in the channel.
fn close_inbox(inbox: &Receiver<Command>) {
    inbox.close();
    while let Ok(command) = inbox.try_recv() {
        match command {
            Command::Request { reply, .. } => Pending::Call(reply),
            Command::Stream { events, .. } => Pending::Stream(events),
            Command::Interrupt { .. } => continue,
        }
        .finish(Err(RpcError::Closed));
    }
}

#[test]
fn disconnect_finishes_queued_calls_and_streams_and_rejects_new_ones() {
    let (commands, inbox) = async_channel::unbounded();
    let client = Client {
        commands,
        next_id: Arc::new(AtomicU64::new(1)),
        scopes: Scopes::default(),
    };
    let call = client.request("server.getSettings", Value::Null);
    let stream = client.stream("subscribeServerConfig", Value::Null);
    close_inbox(&inbox);
    assert!(matches!(call.try_recv(), Some(Err(RpcError::Closed))));
    assert!(matches!(
        stream.try_next(),
        Some(StreamEvent::End(Err(RpcError::Closed)))
    ));
    let late = client.request("server.getConfig", Value::Null);
    assert!(matches!(late.try_recv(), Some(Err(RpcError::Closed))));
}
