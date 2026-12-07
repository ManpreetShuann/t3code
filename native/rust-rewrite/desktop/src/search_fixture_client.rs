//! One read-only search against the fixed synthetic thread.
use std::{
    io,
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tungstenite::{Error as WsError, Message};

use crate::search_stream_view_state::{Hit, MAX_HITS, Snapshot};

use super::{
    ANCHOR, Check, FIRST, Fixture, Frame, Id, METHOD, RUN, Socket, THREAD, expect_close, send,
};

const REQUEST_ID: u64 = 31;
const SNAPSHOT: u64 = 7;
const QUERY_UNITS: usize = 200;
const READ_SLICE: Duration = Duration::from_millis(100);
const WRONG_FRAME: &str = "The search fixture returned an unexpected RPC frame.";
const IO_ERROR: &str = "The search fixture socket timed out or closed unexpectedly.";

pub(crate) struct SearchFixtureClient(Fixture);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SearchExit {
    Completed,
    Interrupted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SearchEvent {
    Provisional(Snapshot),
    Final(Snapshot),
    Exit(SearchExit),
}

#[derive(Deserialize)]
#[serde(tag = "_tag", deny_unknown_fields)]
enum Reply {
    Chunk {
        #[serde(rename = "requestId")]
        request_id: u64,
        values: [Snapshot; 1],
    },
    Exit {
        #[serde(rename = "requestId")]
        request_id: u64,
        exit: Value,
    },
}

impl SearchFixtureClient {
    pub(crate) fn login(server: SocketAddr, credential: &str) -> Check<Self> {
        Fixture::login(server, credential).map(Self)
    }

    pub(crate) fn search(
        &self,
        query: &str,
        cancel: &AtomicBool,
        mut publish: impl FnMut(SearchEvent),
    ) -> Check<SearchExit> {
        let query = checked_query(query)?;
        let cancelled = || cancel.load(Ordering::Acquire);
        if cancelled() {
            return Ok(SearchExit::Interrupted);
        }
        let mut socket = self.0.connect()?;
        if cancelled() {
            return Ok(SearchExit::Interrupted);
        }
        let request = json!({"_tag":"Request","id":REQUEST_ID,"tag":METHOD,"payload":{"threadId":THREAD,"query":query}});
        socket
            .send(Message::Text(request.to_string().into()))
            .map_err(|_| IO_ERROR)?;
        let mut provisional: Option<Hit> = None;
        let mut final_seen = false;
        let mut final_acked = false;
        let mut interrupt_sent = false;
        let id = Id::Number(REQUEST_ID);
        loop {
            if !final_acked && !interrupt_sent && cancelled() {
                send(&mut socket, Frame::Interrupt { request_id: id })?;
                interrupt_sent = true;
            }
            let Some(reply) = poll_reply(&mut socket)? else {
                continue;
            };
            match reply {
                Reply::Chunk {
                    request_id: REQUEST_ID,
                    values: [frame],
                } if !final_seen => {
                    let is_final = frame.complete != Some(false);
                    if is_final {
                        if !valid_final(&frame, provisional.as_ref()) {
                            return Err(WRONG_FRAME);
                        }
                        final_seen = true;
                        if !interrupt_sent && !cancelled() {
                            publish(SearchEvent::Final(frame));
                        }
                    } else {
                        if provisional.is_some() || !valid_provisional(&frame) {
                            return Err(WRONG_FRAME);
                        }
                        provisional = frame.hit.clone();
                        if !interrupt_sent && !cancelled() {
                            publish(SearchEvent::Provisional(frame));
                        }
                    }
                    if !interrupt_sent && !cancelled() {
                        send(&mut socket, Frame::Ack { request_id: id })?;
                        final_acked = is_final;
                    }
                }
                Reply::Exit {
                    request_id: REQUEST_ID,
                    exit,
                } => {
                    let outcome = if final_acked
                        && !interrupt_sent
                        && exit == json!({"_tag":"Success","value":null})
                    {
                        SearchExit::Completed
                    } else if interrupt_sent
                        && exit
                            == json!({"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]})
                    {
                        SearchExit::Interrupted
                    } else {
                        return Err(WRONG_FRAME);
                    };
                    expect_close(&mut socket)?;
                    publish(SearchEvent::Exit(outcome));
                    return Ok(outcome);
                }
                _ => return Err(WRONG_FRAME),
            }
        }
    }
}

pub(crate) fn checked_query(raw: &str) -> Check<&str> {
    let query = raw.trim();
    if raw.len() > 4 * QUERY_UNITS
        || query.is_empty()
        || raw.encode_utf16().take(QUERY_UNITS + 1).count() > QUERY_UNITS
        || raw.chars().any(|c| c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
    {
        return Err("Enter a single-line search of up to 200 characters.");
    }
    Ok(query)
}

fn poll_reply(socket: &mut Socket) -> Check<Option<Reply>> {
    let deadline = socket.get_ref().deadline;
    let now = Instant::now();
    if now >= deadline {
        return Err(IO_ERROR);
    }
    socket.get_mut().deadline = deadline.min(now + READ_SLICE);
    let result = socket.read();
    socket.get_mut().deadline = deadline;
    match result {
        Ok(Message::Text(text)) => serde_json::from_str(text.as_str())
            .map(Some)
            .map_err(|_| WRONG_FRAME),
        Err(WsError::Io(err))
            if matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Ok(None)
        }
        _ => Err(IO_ERROR),
    }
}

fn entry_rank(entry: &str) -> Option<usize> {
    match entry {
        FIRST => Some(0),
        ANCHOR => Some(1),
        _ => None,
    }
}

fn valid_provisional(frame: &Snapshot) -> bool {
    frame.complete == Some(false)
        && frame.snapshot_sequence == SNAPSHOT
        && frame.total_matches == 1
        && frame.active_index == 0
        && frame.navigation.is_none()
        && frame.hit.as_ref().is_some_and(|m| {
            m.run_id == RUN && m.occurrence == 0 && entry_rank(&m.entry_id).is_some()
        })
}

fn valid_final(frame: &Snapshot, provisional: Option<&Hit>) -> bool {
    if frame.complete.is_some()
        || frame.snapshot_sequence != SNAPSHOT
        || frame.total_matches > MAX_HITS
        || frame.active_index != 0
    {
        return false;
    }
    let Some(nav) = &frame.navigation else {
        return false;
    };
    if frame.total_matches == 0 {
        return nav.is_empty() && frame.hit.is_none() && provisional.is_none();
    }
    let Some(m) = frame.hit.as_ref() else {
        return false;
    };
    let Some(first) = nav.first() else {
        return false;
    };
    if nav.len() > 2
        || m.run_id != RUN
        || m.occurrence != 0
        || m.entry_id != first.entry_id
        || provisional != Some(m)
    {
        return false;
    }
    let mut sum = 0;
    let mut past_rank = None;
    for row in nav {
        let Some(rank) = entry_rank(&row.entry_id) else {
            return false;
        };
        if past_rank.is_some_and(|past| past >= rank)
            || row.run_id != RUN
            || row.start_index != sum
            || row.count == 0
            || row.count > MAX_HITS.saturating_sub(sum)
        {
            return false;
        }
        sum += row.count;
        past_rank = Some(rank);
    }
    sum == frame.total_matches
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_limits_and_exact_request_ids_are_typed() {
        assert_eq!(checked_query("  résumé  "), Ok("résumé"));
        assert!(checked_query(&"🦀".repeat(100)).is_ok());
        for bad in [&"🦀".repeat(101), "", "bad\u{202e}", "line\nbreak"] {
            assert!(checked_query(bad).is_err());
        }
        assert!(
            serde_json::from_value::<Reply>(json!({"_tag":"Exit","requestId":"31","exit":null}))
                .is_err()
        );
    }
}
