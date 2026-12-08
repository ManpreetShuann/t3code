//! Bounded framing for generated ClientCreate same-owner shell snapshots/replay.
//! This module does not authenticate, open a store, or create lifecycle facts.

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::{chunk, failure, success};
use crate::services::orch_engine::dormant_shell_snapshot::DormantShellStream;

const MAX_REQUEST_BYTES: usize = 4096;
const MAX_CHUNK_BYTES: usize = 128 * 1024;
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;

#[derive(Debug)]
pub(super) struct Input {
    pub(super) after_sequence: Option<u64>,
    pub(super) http_snapshot_fallback: bool,
    pub(super) request_completion_marker: bool,
}

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.subscribeShell")]
    Subscribe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "_tag")]
    _kind: Kind,
    id: Value,
    #[serde(rename = "tag")]
    _method: Method,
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
    #[serde(default, deserialize_with = "present")]
    after_sequence: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    http_snapshot_fallback: Option<bool>,
    #[serde(default)]
    request_completion_marker: bool,
    #[serde(default, deserialize_with = "present")]
    known_project_identities: Option<String>,
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(de: D) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

/// Accept the bounded stock identity hint, but never pass it to the replay
/// source or use it to suppress project identity data. A matching hint does
/// not authenticate a cursor. Projection-omission hints are not supported.
pub(super) fn decode(raw: &str) -> Option<(Value, Input)> {
    if raw.len() > MAX_REQUEST_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    let frame: Request = serde_json::from_str(raw).ok()?;
    let payload = frame.payload;
    if !valid_id(&frame.id)
        || payload
            .after_sequence
            .is_some_and(|value| value > MAX_SAFE_SEQUENCE)
        || payload.http_snapshot_fallback == Some(false)
        || payload
            .known_project_identities
            .as_ref()
            .is_some_and(|digest| {
                digest.is_empty() || digest.len() > 256 || digest.chars().any(char::is_control)
            })
    {
        return None;
    }
    Some((
        frame.id,
        Input {
            after_sequence: payload.after_sequence,
            http_snapshot_fallback: payload.http_snapshot_fallback.unwrap_or(false),
            request_completion_marker: payload.request_completion_marker,
        },
    ))
}

fn valid_id(id: &Value) -> bool {
    id.as_str()
        .is_some_and(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        || id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_SEQUENCE)
}

pub(super) struct Subscription {
    id: Value,
    cursor: u64,
    awaiting_ack: bool,
    finish_after_ack: bool,
}

impl Subscription {
    /// Verify coherent framing of an already owner-verified batch. Never
    /// manufacture a marker or mutate subscription state on rejected input.
    pub(super) fn start(
        id: Value,
        input: &Input,
        batch: DormantShellStream,
    ) -> Result<(Self, Option<Value>), ()> {
        if !valid_id(&id) || !(1..=MAX_SAFE_SEQUENCE).contains(&batch.head) {
            return Err(());
        }
        if batch.finish_after_ack {
            if !input.http_snapshot_fallback
                || input.after_sequence.is_none()
                || !matches!(batch.items.as_slice(), [item] if item == &json!({"kind":"snapshot-required"}))
            {
                return Err(());
            }
        } else {
            let items = if input.request_completion_marker {
                let (last, preceding) = batch.items.split_last().ok_or(())?;
                if last != &json!({"kind":"synchronized"}) {
                    return Err(());
                }
                preceding
            } else {
                batch.items.as_slice()
            };
            match items {
                [snapshot] if snapshot["kind"] == "snapshot" => {
                    if snapshot["snapshot"]["snapshotSequence"].as_u64() != Some(batch.head)
                        || (input.after_sequence.is_some() && input.http_snapshot_fallback)
                    {
                        return Err(());
                    }
                }
                items => verify_deltas(input.after_sequence.ok_or(())?, batch.head, items)?,
            }
        }
        let frame = bounded_chunk(&id, batch.items)?;
        Ok((
            Self {
                id,
                cursor: batch.head,
                awaiting_ack: frame.is_some(),
                finish_after_ack: batch.finish_after_ack,
            },
            frame,
        ))
    }

    pub(super) fn id(&self) -> &Value {
        &self.id
    }

    /// There is no polling credit until the outstanding chunk is acknowledged.
    pub(super) fn poll_cursor(&self) -> Option<u64> {
        (!self.awaiting_ack && !self.finish_after_ack).then_some(self.cursor)
    }

    pub(super) fn apply_live(&mut self, batch: DormantShellStream) -> Result<Option<Value>, ()> {
        if self.poll_cursor().is_none() || batch.finish_after_ack {
            return Err(());
        }
        verify_deltas(self.cursor, batch.head, &batch.items)?;
        let frame = bounded_chunk(&self.id, batch.items)?;
        self.cursor = batch.head;
        self.awaiting_ack = frame.is_some();
        Ok(frame)
    }
}

fn verify_deltas(cursor: u64, head: u64, items: &[Value]) -> Result<(), ()> {
    if !(1..=MAX_SAFE_SEQUENCE).contains(&cursor) || head > MAX_SAFE_SEQUENCE || head < cursor {
        return Err(());
    }
    let mut seen = cursor;
    for item in items {
        match item["kind"].as_str() {
            Some("project.updated" | "project.removed" | "thread.updated") => {}
            _ => return Err(()),
        }
        let sequence = item["sequence"].as_u64().ok_or(())?;
        if sequence <= seen || sequence > head {
            return Err(());
        }
        seen = sequence;
    }
    (seen == head).then_some(()).ok_or(())
}

fn bounded_chunk(id: &Value, items: Vec<Value>) -> Result<Option<Value>, ()> {
    if items.is_empty() {
        return Ok(None);
    }
    let frame = chunk(id, items);
    if serde_json::to_vec(&frame).map_err(|_| ())?.len() > MAX_CHUNK_BYTES {
        return Err(());
    }
    Ok(Some(frame))
}

pub(super) fn ack(stream: &mut Option<Subscription>, id: &Value) -> Option<Value> {
    let active = stream.as_mut().filter(|s| s.id() == id && s.awaiting_ack)?;
    if active.finish_after_ack {
        *stream = None;
        return Some(success(id, Value::Null));
    }
    active.awaiting_ack = false;
    None
}

pub(super) fn interrupt(stream: &mut Option<Subscription>, id: &Value) -> Option<Value> {
    if stream.as_ref().is_none_or(|s| s.id() != id) {
        return None;
    }
    *stream = None;
    Some(json!({"_tag":"Exit","requestId":id,
        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}}))
}

pub(super) fn unavailable(id: &Value) -> Value {
    failure(
        id,
        json!({"_tag":"OrchestrationV2GetShellSnapshotError",
               "message":"The generated project shell is unavailable."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(payload: &str) -> String {
        format!(
            r#"{{"_tag":"Request","tag":"orchestration.subscribeShell","id":"shell","headers":[],"payload":{payload}}}"#
        )
    }

    fn batch(head: u64, items: Vec<Value>, finish_after_ack: bool) -> DormantShellStream {
        DormantShellStream {
            head,
            items,
            finish_after_ack,
        }
    }

    #[test]
    fn generated_shell_bounded_cursor_accepts_only_typed_pinned_subset() {
        let (_, opts) = decode(&req(
            r#"{"afterSequence":11,"requestCompletionMarker":true,"httpSnapshotFallback":true,"knownProjectIdentities":"opaque-hint"}"#,
        )).unwrap();
        assert_eq!(opts.after_sequence, Some(11));
        assert!(opts.request_completion_marker && opts.http_snapshot_fallback);
        assert!(decode(&req("{}")).is_some());
        for payload in [
            r#"{"afterSequence":null}"#,
            r#"{"afterSequence":-1}"#,
            r#"{"afterSequence":9007199254740992}"#,
            r#"{"afterSequence":1,"afterSequence":2}"#,
            r#"{"requestCompletionMarker":null}"#,
            r#"{"httpSnapshotFallback":false}"#,
            r#"{"knownProjectIdentities":null}"#,
            r#"{"knownProjectIdentities":"\u0000"}"#,
            r#"{"omitSubagentThreads":true}"#,
        ] {
            assert!(decode(&req(payload)).is_none(), "{payload}");
        }
    }

    #[test]
    fn generated_shell_real_gaps_and_ack_are_strictly_correlated() {
        let (id, opts) = decode(&req(
            r#"{"afterSequence":1,"requestCompletionMarker":true}"#,
        ))
        .unwrap();
        let event = |sequence| json!({"kind":"project.updated","sequence":sequence});
        let marker = json!({"kind":"synchronized"});
        assert!(
            Subscription::start(id.clone(), &opts, batch(4, vec![marker.clone()], false)).is_err()
        );
        let (active, reply) = Subscription::start(
            id.clone(),
            &opts,
            batch(4, vec![event(3), event(4), marker], false),
        )
        .unwrap();
        assert_eq!(reply.unwrap()["values"].as_array().unwrap().len(), 3);
        let mut stream = Some(active);
        assert!(ack(&mut stream, &json!("wrong")).is_none());
        assert!(
            stream
                .as_mut()
                .unwrap()
                .apply_live(batch(7, vec![event(7)], false))
                .is_err()
        );
        assert!(ack(&mut stream, &id).is_none());
        let active = stream.as_mut().unwrap();
        assert_eq!(active.poll_cursor(), Some(4));
        assert!(active.apply_live(batch(7, vec![event(6)], false)).is_err());
        assert!(
            active
                .apply_live(batch(7, vec![event(6), event(6), event(7)], false))
                .is_err()
        );
        assert!(
            active
                .apply_live(batch(7, vec![event(7)], false))
                .unwrap()
                .is_some()
        );
        assert!(interrupt(&mut stream, &json!("wrong")).is_none());
        assert_eq!(
            interrupt(&mut stream, &id).unwrap()["exit"]["cause"][0]["_tag"],
            "Interrupt"
        );
        assert!(stream.is_none());
        assert_eq!(unavailable(&id)["requestId"], id);
    }

    #[test]
    fn generated_shell_snapshot_fallback_finishes_only_on_matching_ack() {
        let (id, opts) = decode(&req(
            r#"{"afterSequence":99,"httpSnapshotFallback":true,"requestCompletionMarker":true}"#,
        ))
        .unwrap();
        let (active, reply) = Subscription::start(
            id.clone(),
            &opts,
            batch(4, vec![json!({"kind":"snapshot-required"})], true),
        )
        .unwrap();
        assert_eq!(
            reply.unwrap()["values"],
            json!([{"kind":"snapshot-required"}])
        );
        let mut stream = Some(active);
        assert!(ack(&mut stream, &json!("wrong")).is_none());
        assert!(stream.as_ref().unwrap().poll_cursor().is_none());
        assert_eq!(ack(&mut stream, &id).unwrap()["exit"]["_tag"], "Success");
        assert!(stream.is_none());
    }

    #[test]
    fn generated_shell_snapshot_requires_exact_head_and_size_bound() {
        let (id, opts) = decode(&req("{}")).unwrap();
        let snapshot = |sequence, text: String| json!({"kind":"snapshot","snapshot":{"snapshotSequence":sequence,"note":text}});
        assert!(
            Subscription::start(
                id.clone(),
                &opts,
                batch(4, vec![snapshot(3, String::new())], false)
            )
            .is_err()
        );
        assert!(
            Subscription::start(
                id.clone(),
                &opts,
                batch(4, vec![snapshot(4, "x".repeat(MAX_CHUNK_BYTES))], false)
            )
            .is_err()
        );
        assert!(
            Subscription::start(id, &opts, batch(4, vec![snapshot(4, String::new())], false))
                .is_ok()
        );
    }
}
