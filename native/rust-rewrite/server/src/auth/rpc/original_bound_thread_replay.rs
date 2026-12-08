//! Pure narrow original thread replay. The caller supplies a verified initial
//! thread frontier and already authorized, losslessly verified stored rows.
//! This module does not read storage, authenticate, or mount an RPC.

use std::io::{self, Write};

use serde::Deserialize;
use serde_json::{Value, json};

use super::chunk;
use crate::services::orch_engine::{event::StoredEvent, ids::ThreadId};

const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;
const MAX_REQUEST_BYTES: usize = 4 * 1024;
const MAX_ROWS: usize = 32;
const MAX_CHUNK_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ReplayError {
    Invalid,
    PendingAck,
    Capacity,
}

pub(super) struct ReplayInput {
    pub(super) request_id: Value,
    pub(super) thread: ThreadId,
    pub(super) after_sequence: u64,
    pub(super) completion_marker: bool,
}

#[derive(Deserialize)]
enum Request {
    Request,
}
#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.subscribeThread")]
    Thread,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    #[serde(rename = "_tag")]
    _request: Request,
    #[serde(rename = "tag")]
    _method: Method,
    id: Value,
    payload: Payload,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    thread_id: String,
    after_sequence: u64,
    #[serde(default, deserialize_with = "optional_bool")]
    request_completion_marker: Option<bool>,
}

fn optional_bool<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(decoder).map(Some)
}

/// Resume-only subset. No compacting, omission, arbitrary flags or a zero
/// frontier: verify that the supplied positive cursor actually belongs to
/// the exact authorized thread before constructing the replay.
pub(super) fn decode_replay_request(raw: &str) -> Result<ReplayInput, ReplayError> {
    if raw.len() > MAX_REQUEST_BYTES || !raw.trim_start().starts_with('{') {
        return Err(ReplayError::Invalid);
    }
    let frame: Frame = serde_json::from_str(raw).map_err(|_| ReplayError::Invalid)?;
    let payload = frame.payload;
    if !valid_request_id(&frame.id)
        || !safe_thread(payload.thread_id.as_str())
        || !safe_sequence(payload.after_sequence)
    {
        return Err(ReplayError::Invalid);
    }
    Ok(ReplayInput {
        request_id: frame.id,
        thread: ThreadId::new(payload.thread_id),
        after_sequence: payload.after_sequence,
        completion_marker: payload.request_completion_marker.unwrap_or(false),
    })
}

pub(super) struct ThreadReplay {
    id: Value,
    thread: ThreadId,
    acked: u64,
    synchronized: bool,
    pending: Option<Pending>,
}

struct Pending {
    last: u64,
    marker: bool,
}

impl ThreadReplay {
    pub(super) fn new(
        id: Value,
        thread: ThreadId,
        after_sequence: u64,
    ) -> Result<Self, ReplayError> {
        if !valid_request_id(&id) || !safe_thread(thread.as_str()) || !safe_sequence(after_sequence)
        {
            return Err(ReplayError::Invalid);
        }
        Ok(Self {
            id,
            thread,
            acked: after_sequence,
            synchronized: false,
            pending: None,
        })
    }

    pub(super) fn acked_sequence(&self) -> u64 {
        self.acked
    }

    /// Stages at most one Chunk. The caller must prove there are no omitted
    /// in-scope rows between acked_sequence() and the final supplied row.
    /// Global event sequence gaps can be genuine. A marker does not move
    /// the cursor and must only be requested at a proven catch-up boundary.
    pub(super) fn stage(
        &mut self,
        rows: &[StoredEvent],
        synchronized: bool,
    ) -> Result<Option<Value>, ReplayError> {
        if self.pending.is_some() {
            return Err(ReplayError::PendingAck);
        }
        if rows.len() > MAX_ROWS {
            return Err(ReplayError::Capacity);
        }
        if synchronized && self.synchronized {
            return Err(ReplayError::Invalid);
        }
        if rows.is_empty() && !synchronized {
            return Ok(None);
        }

        let mut budget = Budget(MAX_CHUNK_BYTES);
        let mut values = Vec::with_capacity(rows.len() + usize::from(synchronized));
        let mut last = self.acked;
        for row in rows {
            if row.sequence <= last
                || !safe_sequence(row.sequence)
                || row.event.thread_id() != &self.thread
                || !has_identity_wire_projection(row)
            {
                return Err(ReplayError::Invalid);
            }

            // Bound before cloning the full payload into the outbound batch.
            serde_json::to_writer(&mut budget, &row.event.payload)
                .map_err(|_| ReplayError::Capacity)?;
            values.push(json!({
                "kind":"event", "sequence":row.sequence, "event":row.event.to_wire(),
            }));
            last = row.sequence;
        }
        if synchronized {
            values.push(json!({"kind":"synchronized"}));
        }
        let reply = chunk(&self.id, values);
        serde_json::to_writer(Budget(MAX_CHUNK_BYTES), &reply)
            .map_err(|_| ReplayError::Capacity)?;
        self.pending = Some(Pending {
            last,
            marker: synchronized,
        });
        Ok(Some(reply))
    }

    pub(super) fn ack(&mut self, request_id: &Value) -> bool {
        if &self.id != request_id {
            return false;
        }
        let Some(pending) = self.pending.take() else {
            return false;
        };
        self.acked = pending.last;
        self.synchronized |= pending.marker;
        true
    }
}

fn safe_sequence(value: u64) -> bool {
    (1..=MAX_SAFE_SEQUENCE).contains(&value)
}

fn safe_thread(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.chars().any(char::is_control)
        && value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') == value
}

fn valid_request_id(id: &Value) -> bool {
    id.as_str()
        .is_some_and(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        || id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_SEQUENCE)
}

fn has_identity_wire_projection(row: &StoredEvent) -> bool {
    let payload = &row.event.payload;
    if !payload.is_object()
        || payload
            .get("threadId")
            .is_some_and(|thread| thread.as_str() != Some(row.event.thread_id().as_str()))
    {
        return false;
    }
    // The pinned WireProjection leaves these records unchanged. Other kinds
    // may require truncation/redaction or a different compatibility proof;
    // a refused row fails the entire chunk rather than moving past that row.
    match row.event.kind.as_str() {
        "thread.created"
        | "thread.metadata-updated"
        | "run.created"
        | "run.updated"
        | "run-attempt.created"
        | "run-attempt.updated"
        | "node.updated"
        | "provider-session.attached"
        | "provider-session.updated"
        | "provider-thread.updated"
        | "provider-turn.updated"
        | "checkpoint-scope.created"
        | "message.updated" => true,
        "turn-item.updated" => matches!(
            payload.get("type").and_then(Value::as_str),
            Some(
                "user_message"
                    | "assistant_message"
                    | "run_interrupt_request"
                    | "run_interrupt_result"
            )
        ),
        _ => false,
    }
}

struct Budget(usize);

impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("thread replay chunk exceeds its byte budget"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::{
        event::{DomainEvent, EventBase, EventKind},
        ids::{CommandId, EventId, NodeId, RunId, Timestamp},
    };

    const THREAD: &str = "dbe0b3cd-be6c-4dfb-a438-389e722de8b1";
    const AT: &str = "2026-12-08T01:00:00.000Z";

    fn assistant(thread: &str, sequence: u64) -> StoredEvent {
        let event = EventBase::server(
            EventId::new(format!("event-{sequence}")),
            ThreadId::new(thread),
            Timestamp::new(AT),
        )
        .with_run(RunId::new("run"))
        .with_node(NodeId::new("node"));
        StoredEvent {
            sequence,
            command_id: Some(CommandId::new("not-on-wire")),
            event: DomainEvent::new(
                event,
                EventKind::parse("turn-item.updated").unwrap(),
                json!({
                    "type":"assistant_message","id":"turn-item:message:reply","threadId":thread,
                    "runId":"run","nodeId":"node","providerThreadId":"provider-thread",
                    "providerTurnId":"provider-turn","nativeItemRef":null,"parentItemId":null,
                    "ordinal":2,"status":"completed","title":null,"startedAt":AT,
                    "completedAt":AT,"updatedAt":AT,"phase":"final_answer","text":"Literal café",
                    "messageId":"reply","attachments":[],"streaming":false
                }),
            ),
        }
    }

    #[test]
    fn exact_subscribe_resume_request_disallows_duplicate_or_unimplemented_fields() {
        let raw = r#"{"_tag":"Request","tag":"orchestration.subscribeThread","id":"watch","headers":[],"payload":{"threadId":"dbe0b3cd-be6c-4dfb-a438-389e722de8b1","afterSequence":17,"requestCompletionMarker":true}}"#;
        let input = decode_replay_request(raw).unwrap();
        assert_eq!(input.request_id, "watch");
        assert_eq!(input.thread.as_str(), THREAD);
        assert_eq!(input.after_sequence, 17);
        assert!(input.completion_marker);
        for invalid in [
            raw.replace("17", "0"),
            raw.replace("17", "9007199254740992"),
            raw.replace(r#""afterSequence":17,"#, ""),
            raw.replace(
                r#""afterSequence":17"#,
                r#""afterSequence":2,"afterSequence":17"#,
            ),
            raw.replace(
                r#""requestCompletionMarker":true"#,
                r#""requestCompletionMarker":null"#,
            ),
            raw.replace(r#""headers":[]"#, r#""headers":[],"cookie":"forged""#),
            raw.replace(
                r#""afterSequence":17"#,
                r#""acceptCompactIds":true,"afterSequence":17"#,
            ),
            raw.replace(r#""id":"watch""#, r#""id":"first","id":"watch""#),
        ] {
            assert!(decode_replay_request(&invalid).is_err());
        }
    }

    #[test]
    fn emits_exact_event_chunk_preserving_scope_payload_and_sequence_until_ack() {
        let id = json!("watch");
        let mut replay = ThreadReplay::new(id.clone(), ThreadId::new(THREAD), 5).unwrap();
        let item = assistant(THREAD, 8);
        let changed = replay
            .stage(std::slice::from_ref(&item), true)
            .unwrap()
            .unwrap();
        assert_eq!(
            changed,
            json!({"_tag":"Chunk","requestId":id,"values":[{
                "kind":"event","sequence":8,"event":{
                    "id":"event-8","threadId":THREAD,"type":"turn-item.updated",
                    "occurredAt":AT,"runId":"run","nodeId":"node","payload":item.event.payload,
                }
            },{"kind":"synchronized"}]})
        );
        assert_eq!(replay.acked_sequence(), 5);
        assert!(!replay.ack(&json!("other")));
        assert_eq!(
            replay.stage(&[assistant(THREAD, 9)], false),
            Err(ReplayError::PendingAck)
        );
        assert!(replay.ack(&id));
        assert!(!replay.ack(&id));
        assert_eq!(replay.acked_sequence(), 8);
        assert_eq!(replay.stage(&[], true), Err(ReplayError::Invalid));
        assert!(
            replay
                .stage(&[assistant(THREAD, 11)], false)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn bad_batch_is_atomic_and_marker_only_does_not_create_a_cursor() {
        let id = json!(12);
        let mut replay = ThreadReplay::new(id.clone(), ThreadId::new(THREAD), 3).unwrap();
        let known = assistant(THREAD, 6);
        for bad in [
            assistant("foreign", 8),
            assistant(THREAD, 6),
            assistant(THREAD, 4),
        ] {
            assert_eq!(
                replay.stage(&[known.clone(), bad], false),
                Err(ReplayError::Invalid)
            );
            assert_eq!(replay.acked_sequence(), 3);
            assert!(!replay.ack(&id));
        }
        let mut unsupported = assistant(THREAD, 8);
        unsupported.event.payload["type"] = json!("dynamic_tool");
        assert_eq!(
            replay.stage(&[known.clone(), unsupported], false),
            Err(ReplayError::Invalid)
        );
        let mut oversized = assistant(THREAD, 8);
        oversized.event.payload["text"] = json!("x".repeat(MAX_CHUNK_BYTES));
        assert_eq!(
            replay.stage(&[known, oversized], false),
            Err(ReplayError::Capacity)
        );
        let marker = replay.stage(&[], true).unwrap().unwrap();
        assert_eq!(marker["values"], json!([{"kind":"synchronized"}]));
        assert!(replay.ack(&id));
        assert_eq!(replay.acked_sequence(), 3);
    }
}
