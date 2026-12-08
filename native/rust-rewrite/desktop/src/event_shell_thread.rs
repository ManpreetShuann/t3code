//! One private, read-only thread projection RPC on an independent socket.
//! It cannot write, retry, reuse the active shell subscription, or ask for
//! an arbitrary method or a cursor.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;

use super::{
    EventShellThread, EventShellThreadProjection, PreviewResult, Session,
    event_shell_data::{canonical_project_id, decode_event_shell_thread_projection_exit},
    message,
};

const REQUEST_ID: &str = "private-event-shell-thread";
const MAX_WIRE_BYTES: usize = 128 * 1024;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_CONTROL_FRAMES: usize = 4;
const UNAVAILABLE: &str = "The requested disposable thread projection is unavailable.";

pub(super) fn open(
    session: &Session,
    project: &str,
    selected: &EventShellThread,
) -> PreviewResult<EventShellThreadProjection> {
    let request = projection_request(project, &selected.id)?;
    let mut socket = session
        .socket_with_limits(MAX_WIRE_BYTES, EXCHANGE_TIMEOUT)
        .map_err(|_| UNAVAILABLE)?;
    let exchange = (|| {
        let deadline = Instant::now() + EXCHANGE_TIMEOUT;
        socket.send(message(request)).map_err(|_| UNAVAILABLE)?;
        for controls in 0..=MAX_CONTROL_FRAMES {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(UNAVAILABLE);
            }
            // Follow one absolute exchange deadline, including in the event
            // that the limited number of WebSocket controls arrives.
            socket
                .get_mut()
                .set_read_timeout(Some(remaining))
                .map_err(|_| UNAVAILABLE)?;
            socket
                .get_mut()
                .set_write_timeout(Some(remaining))
                .map_err(|_| UNAVAILABLE)?;
            match socket.read().map_err(|_| UNAVAILABLE)? {
                Message::Text(frame)
                    if frame.len() <= MAX_WIRE_BYTES && Instant::now() < deadline =>
                {
                    return decode_event_shell_thread_projection_exit(
                        frame.as_bytes(),
                        REQUEST_ID,
                        project,
                        selected,
                    )
                    .map_err(|_| UNAVAILABLE);
                }
                Message::Ping(_) if controls < MAX_CONTROL_FRAMES => {
                    socket.flush().map_err(|_| UNAVAILABLE)?;
                }
                Message::Pong(_) if controls < MAX_CONTROL_FRAMES => {}
                _ => return Err(UNAVAILABLE),
            }
        }
        Err(UNAVAILABLE)
    })();
    let _ = socket.close(None);
    exchange
}

fn projection_request(project: &str, thread: &str) -> PreviewResult<Value> {
    if !canonical_project_id(project) || !canonical_project_id(thread) || project == thread {
        return Err(UNAVAILABLE);
    }
    Ok(json!({
        "_tag":"Request",
        "id":REQUEST_ID,
        "tag":"orchestration.getThreadProjection",
        "payload":{"threadId":thread}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "5acd037b-cdbb-444f-bd11-db1a52dc882a";
    const THREAD: &str = "dbe0b3cd-be6c-4dfb-a438-389e722de8b1";

    #[test]
    fn thread_open_sends_only_the_pinned_read_and_exact_uuid() {
        let request = projection_request(PROJECT, THREAD).unwrap();
        assert_eq!(
            request,
            json!({
                "_tag":"Request","id":REQUEST_ID,"tag":"orchestration.getThreadProjection",
                "payload":{"threadId":THREAD},
            })
        );
        for (project, thread) in [
            (PROJECT, PROJECT),
            (PROJECT, ""),
            (PROJECT, "../fixture"),
            (PROJECT, "DBE0B3CD-BE6C-4DFB-A438-389E722DE8B1"),
            ("not-a-project", THREAD),
        ] {
            assert_eq!(projection_request(project, thread), Err(UNAVAILABLE));
        }
    }
}
