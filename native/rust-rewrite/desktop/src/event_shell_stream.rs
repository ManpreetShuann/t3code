//! Private read-only live event-shell client. Its single already signed-in
//! session mints one short ticket and may only subscribe to the exact shell.

use std::{
    io,
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};

use async_channel::{Receiver, Sender};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use super::{
    EventShellSnapshot, PreviewResult, Session, event_shell_data::EventShellReducer, message,
};

const REQUEST_ID: &str = "private-event-shell";
const MAX_WIRE_BYTES: usize = 128 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const READ_POLL: Duration = Duration::from_millis(150);
const IDLE_PING: Duration = Duration::from_secs(10);
const PING: &[u8] = b"event-shell";

/// Only fully verified projections are published to the reader. An
/// unexpected end is never upgraded into a successful synchronized tail.
pub(crate) enum EventShellUpdate {
    Synchronized(EventShellSnapshot),
    Changed(EventShellSnapshot),
    Disconnected,
}

/// Dropping the sole receiver revokes its worker, including while it is
/// waiting to deliver a frame. The worker interrupts at the next socket poll.
pub(crate) struct EventShellWatch(Receiver<EventShellUpdate>);

impl EventShellWatch {
    #[allow(dead_code, reason = "used by the isolated native sidebar")]
    pub(crate) async fn next(&self) -> EventShellUpdate {
        self.0
            .recv()
            .await
            .unwrap_or(EventShellUpdate::Disconnected)
    }

    #[allow(dead_code, reason = "used by the isolated headless smoke")]
    pub(crate) fn next_blocking(&self) -> EventShellUpdate {
        self.0
            .recv_blocking()
            .unwrap_or(EventShellUpdate::Disconnected)
    }
    pub(crate) fn next_before(&self, deadline: Instant) -> EventShellUpdate {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return EventShellUpdate::Disconnected;
            }
            match self.0.try_recv() {
                Ok(update) => return update,
                Err(async_channel::TryRecvError::Closed) => return EventShellUpdate::Disconnected,
                Err(async_channel::TryRecvError::Empty) => {
                    thread::sleep(remaining.min(Duration::from_millis(5)));
                }
            }
        }
    }
}

impl Drop for EventShellWatch {
    fn drop(&mut self) {
        self.0.close();
    }
}

pub(super) fn watch(
    session: Session,
    initial: EventShellSnapshot,
) -> PreviewResult<EventShellWatch> {
    let (updates, receiver) = async_channel::bounded(1);
    thread::Builder::new()
        .name("t3-event-shell".into())
        .spawn(move || {
            if !updates.is_closed() {
                let _ = run(&session, initial, &updates);
            }
            // If a verified update is still queued, let it arrive before EOF
            // rather than blocking teardown to publish this status. Receiver
            // exhaustion itself maps to Disconnected.
            let _ = updates.try_send(EventShellUpdate::Disconnected);
        })
        .map_err(|_| "Could not start disposable event-shell updates.")?;
    Ok(EventShellWatch(receiver))
}

fn subscribe(after_sequence: u64) -> Value {
    json!({
        "_tag":"Request",
        "id":REQUEST_ID,
        "tag":"orchestration.subscribeShell",
        "payload":{"afterSequence":after_sequence,"requestCompletionMarker":true}
    })
}

fn ack() -> Value {
    json!({"_tag":"Ack","requestId":REQUEST_ID})
}

fn interrupt() -> Value {
    json!({"_tag":"Interrupt","requestId":REQUEST_ID,"interruptors":[]})
}

fn run(
    session: &Session,
    initial: EventShellSnapshot,
    updates: &Sender<EventShellUpdate>,
) -> PreviewResult<()> {
    let mut socket = session.socket_with_limits(MAX_WIRE_BYTES, CONNECT_TIMEOUT)?;
    socket
        .get_mut()
        .set_read_timeout(Some(READ_POLL))
        .map_err(|_| "Could not poll the disposable event shell.")?;
    socket
        .get_mut()
        .set_write_timeout(Some(CONNECT_TIMEOUT))
        .map_err(|_| "Could not write to the disposable event shell.")?;
    if updates.is_closed() {
        let _ = socket.close(None);
        return Ok(());
    }

    let frontier = initial.sequence;
    let mut reducer = EventShellReducer::new(initial);
    socket
        .send(message(subscribe(frontier)))
        .map_err(|_| "Could not subscribe to the disposable event shell.")?;
    let result = tail(&mut socket, &mut reducer, updates);
    // This control carries only the exact request ID. No command, provider
    // payload or retry may be synthesized on shutdown.
    let _ = socket.send(message(interrupt()));
    let _ = socket.close(None);
    result
}

fn tail(
    socket: &mut WebSocket<TcpStream>,
    reducer: &mut EventShellReducer,
    updates: &Sender<EventShellUpdate>,
) -> PreviewResult<()> {
    let started = Instant::now();
    let mut last_inbound = started;
    let mut ping_at: Option<Instant> = None;
    let mut announced = false;
    while !updates.is_closed() {
        if !announced && started.elapsed() >= CONNECT_TIMEOUT {
            return Err("The disposable event shell did not synchronize.");
        }
        if ping_at.is_some_and(|when| when.elapsed() >= CONNECT_TIMEOUT) {
            return Err("The disposable event shell stopped responding.");
        }

        match socket.read() {
            Ok(Message::Text(raw)) => {
                last_inbound = Instant::now();
                let applied = reducer.apply_frame(raw.as_bytes(), REQUEST_ID)?;
                let update = if applied.synchronized && !announced {
                    announced = true;
                    Some(EventShellUpdate::Synchronized(applied.snapshot))
                } else if announced && applied.changed {
                    Some(EventShellUpdate::Changed(applied.snapshot))
                } else {
                    None
                };
                // A full queue backpressures the server by withholding ACK.
                // Dropping the receiver wakes a blocked send.
                if let Some(update) = update
                    && updates.send_blocking(update).is_err()
                {
                    return Ok(());
                }
                if updates.is_closed() {
                    return Ok(());
                }
                socket
                    .send(message(ack()))
                    .map_err(|_| "Could not acknowledge the verified shell update.")?;
            }
            Ok(Message::Pong(payload)) if payload.as_ref() == PING => {
                last_inbound = Instant::now();
                ping_at = None;
            }
            Ok(Message::Ping(_)) => {
                socket
                    .flush()
                    .map_err(|_| "The disposable event shell ended.")?;
            }
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if ping_at.is_none() && last_inbound.elapsed() >= IDLE_PING && !updates.is_closed()
                {
                    socket
                        .send(Message::Ping(PING.into()))
                        .map_err(|_| "The disposable event shell ended.")?;
                    ping_at = Some(Instant::now());
                }
            }
            _ => return Err("The disposable event shell ended or returned an unsupported frame."),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_shell_sends_only_one_scoped_request_and_its_matching_controls() {
        assert_eq!(
            subscribe(9),
            json!({"_tag":"Request","id":REQUEST_ID,"tag":"orchestration.subscribeShell",
                   "payload":{"afterSequence":9,"requestCompletionMarker":true}})
        );
        assert_eq!(ack(), json!({"_tag":"Ack","requestId":REQUEST_ID}));
        assert_eq!(
            interrupt(),
            json!({"_tag":"Interrupt","requestId":REQUEST_ID,"interruptors":[]})
        );
    }

    #[test]
    fn closing_the_window_revokes_the_only_receiver() {
        let (tx, rx) = async_channel::bounded(1);
        let watch = EventShellWatch(rx);
        drop(watch);
        assert!(tx.is_closed());
        assert!(tx.try_send(EventShellUpdate::Disconnected).is_err());
    }
}
