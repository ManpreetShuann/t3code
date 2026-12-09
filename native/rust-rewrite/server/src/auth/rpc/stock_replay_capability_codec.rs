//! Exact stock-browser replay request for the opt-in generated literal lane.
//! This normalizes capability advertisements only; it grants no authority,
//! validates no stored cursor, and never enables a compact response codec.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::{Uuid, Variant, Version};

const MAX_FRAME_BYTES: usize = 4 * 1024;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Deserialize, Serialize)]
enum Request {
    Request,
}

#[derive(Deserialize, Serialize)]
enum Method {
    #[serde(rename = "orchestration.subscribeThread")]
    SubscribeThread,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Envelope<P> {
    #[serde(rename = "_tag")]
    kind: Request,
    tag: Method,
    id: Value,
    payload: P,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sampled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Capabilities {
    thread_id: String,
    after_sequence: u64,
    request_completion_marker: bool,
    accept_bounded_snapshot: bool,
    accept_deferred_work: bool,
    accept_compact_turn_items: bool,
    accept_deduped_bodies: bool,
    accept_compact_ids: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Literal {
    thread_id: String,
    after_sequence: u64,
    request_completion_marker: bool,
}

/// Only call on an explicitly enabled generated-fixture connection. The
/// result MUST still pass the existing literal decoder, active-ID checks,
/// exact thread-owner gate and same-store cursor/replay verifier.
pub(super) fn normalize_generated_stock_replay(raw: &str) -> Option<String> {
    if raw.len() > MAX_FRAME_BYTES {
        return None;
    }
    let frame: Envelope<Capabilities> = serde_json::from_str(raw).ok()?;
    let p = frame.payload;
    let id_ok =
        frame.id.as_str().is_some_and(|id| {
            !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
        }) || frame
            .id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_INTEGER);
    let thread_ok = Uuid::parse_str(&p.thread_id).is_ok_and(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.hyphenated().to_string() == p.thread_id
    });
    if !(id_ok
        && thread_ok
        && (1..=MAX_SAFE_INTEGER).contains(&p.after_sequence)
        && p.request_completion_marker
        && p.accept_bounded_snapshot
        && p.accept_deferred_work
        && p.accept_compact_turn_items
        && p.accept_deduped_bodies
        && p.accept_compact_ids)
    {
        return None;
    }
    let normalized = Envelope {
        kind: frame.kind,
        tag: frame.tag,
        id: frame.id,
        payload: Literal {
            thread_id: p.thread_id,
            after_sequence: p.after_sequence,
            request_completion_marker: p.request_completion_marker,
        },
        headers: frame.headers,
        trace_id: frame.trace_id,
        span_id: frame.span_id,
        sampled: frame.sampled,
    };
    let wire = serde_json::to_string(&normalized).ok()?;
    (wire.len() <= MAX_FRAME_BYTES).then_some(wire)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THREAD: &str = "1c3ca9f4-dd33-4543-a75a-6d1e4dbcc9fc";
    const FLAGS: &[&str] = &[
        "requestCompletionMarker",
        "acceptBoundedSnapshot",
        "acceptDeferredWork",
        "acceptCompactTurnItems",
        "acceptDedupedBodies",
        "acceptCompactIds",
    ];

    fn stock() -> Value {
        json!({
            "_tag": "Request",
            "id": 16,
            "tag": "orchestration.subscribeThread",
            "payload": {
                "threadId": THREAD,
                "afterSequence": 2,
                "requestCompletionMarker": true,
                "acceptBoundedSnapshot": true,
                "acceptDeferredWork": true,
                "acceptCompactTurnItems": true,
                "acceptDedupedBodies": true,
                "acceptCompactIds": true
            },
            "headers": [["x-test","value"]],
            "traceId": "trace",
            "spanId": "span",
            "sampled": true
        })
    }

    #[test]
    fn generated_stock_replay_keeps_authoritative_fields() {
        let raw = stock();
        let normalized = normalize_generated_stock_replay(&raw.to_string()).unwrap();
        let parsed: Value = serde_json::from_str(&normalized).unwrap();
        let mut expected = raw;
        expected["payload"] =
            json!({"threadId": THREAD, "afterSequence": 2, "requestCompletionMarker": true});
        assert_eq!(parsed, expected);
    }

    #[test]
    fn generated_stock_replay_refuses_partial_malformed_and_unbounded_requests() {
        for flag in FLAGS {
            let mut missing = stock();
            missing["payload"].as_object_mut().unwrap().remove(*flag);
            assert!(normalize_generated_stock_replay(&missing.to_string()).is_none());
            for wrong in [Value::Null, Value::Bool(false), json!(1), json!("true")] {
                let mut malformed = stock();
                malformed["payload"][*flag] = wrong;
                assert!(normalize_generated_stock_replay(&malformed.to_string()).is_none());
            }
        }
        for cursor in [json!(0), json!(-1), json!(MAX_SAFE_INTEGER + 1), json!("2")] {
            let mut invalid = stock();
            invalid["payload"]["afterSequence"] = cursor;
            assert!(normalize_generated_stock_replay(&invalid.to_string()).is_none());
        }
        for thread in [
            "not-uuid".to_string(),
            THREAD.to_ascii_uppercase(),
            "00000000-0000-0000-0000-000000000000".to_string(),
        ] {
            let mut invalid = stock();
            invalid["payload"]["threadId"] = json!(thread);
            assert!(normalize_generated_stock_replay(&invalid.to_string()).is_none());
        }
        let mut unexpected = stock();
        unexpected["payload"]["forceCompactIds"] = json!(true);
        assert!(normalize_generated_stock_replay(&unexpected.to_string()).is_none());
        let duplicate = stock().to_string().replace(
            "\"acceptCompactIds\":true",
            "\"acceptCompactIds\":true,\"acceptCompactIds\":true",
        );
        assert!(normalize_generated_stock_replay(&duplicate).is_none());
        let mut oversized = stock();
        oversized["traceId"] = json!("x".repeat(MAX_FRAME_BYTES));
        assert!(normalize_generated_stock_replay(&oversized.to_string()).is_none());
    }
}
