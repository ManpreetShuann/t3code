//! Typed refusal for the original browser's automatic generated-fixture visit.
//! The fixture's exact durable reopen proof cannot yet admit visit events.
//! No command, receipt, event, or read watermark is written by this module.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::{Uuid, Variant, Version};

const MAX_VISIT_FRAME: usize = 4096;
const MAX_WIRE_ID: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
enum RequestTag {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.dispatchCommand")]
    Dispatch,
}

#[derive(Deserialize)]
enum CommandTag {
    #[serde(rename = "thread.visit")]
    Visit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Visit {
    #[serde(rename = "type")]
    _kind: CommandTag,
    command_id: String,
    thread_id: String,
    visited_at: String,
    #[serde(rename = "opened")]
    _opened: Option<bool>,
    search_query: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedVisitRequest {
    #[serde(rename = "_tag")]
    _kind: RequestTag,
    id: Value,
    #[serde(rename = "tag")]
    _method: Method,
    payload: Visit,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl GeneratedVisitRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_VISIT_FRAME {
            return None;
        }
        let frame: Self = serde_json::from_str(raw).ok()?;
        let valid_id = frame.id.as_str().is_some_and(|text| {
            !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
        }) || frame
            .id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_WIRE_ID);
        let visit = &frame.payload;
        let canonical_time = visit.visited_at.len() == 24
            && visit.visited_at.parse::<jiff::Timestamp>().is_ok_and(|at| {
                at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == visit.visited_at
            });
        (valid_id
            && canonical_time
            && uuid_v4(&visit.command_id)
            && uuid_v4(&visit.thread_id)
            && visit.command_id != visit.thread_id
            && visit
                .search_query
                .as_ref()
                .is_none_or(|q| q.encode_utf16().count() <= 200))
        .then_some(frame)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    /// Caller must already prove exact live fixture scope and unused request ID.
    pub(in crate::auth) fn unavailable_exit(&self, verified_thread: &str) -> Option<Value> {
        (self.payload.thread_id == verified_thread).then(|| super::failure(self.id(), json!({
            "_tag": "OrchestrationDispatchCommandError",
            "message": "Thread visit persistence is not supported in this generated fixture."
        })))
    }
}

fn uuid_v4(text: &str) -> bool {
    text.len() == 36
        && Uuid::parse_str(text).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == text
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = "85f62803-f23f-4491-99d4-b1636db03d92";
    const COMMAND: &str = "1c8f1e9a-9b9f-4998-943f-2ddf616a5244";

    fn frame() -> Value {
        json!({"_tag":"Request","id":"3","tag":"orchestration.dispatchCommand","headers":[],
            "payload":{"type":"thread.visit","commandId":COMMAND,"threadId":THREAD,
                "visitedAt":"2026-12-09T01:36:38.107Z","opened":true}})
    }

    #[test]
    fn generated_visit_matches_only_exact_thread_and_returns_typed_failure() {
        let request = GeneratedVisitRequest::decode(&frame().to_string()).unwrap();
        assert_eq!(request.id(), "3");
        assert!(request.unavailable_exit(COMMAND).is_none());
        let response = request.unavailable_exit(THREAD).unwrap();
        assert_eq!(response["requestId"], "3");
        assert_eq!(
            response["exit"]["cause"][0]["error"]["_tag"],
            "OrchestrationDispatchCommandError"
        );
    }

    #[test]
    fn generated_visit_rejects_foreign_shape_ids_and_time() {
        for (key, value) in [
            ("type", json!("message.dispatch")),
            ("commandId", json!(THREAD)),
            ("threadId", json!("thread")),
            ("visitedAt", json!("yesterday")),
            ("searchQuery", json!("🙂".repeat(101))),
            ("extra", json!(true)),
        ] {
            let mut invalid = frame();
            invalid["payload"][key] = value;
            assert!(
                GeneratedVisitRequest::decode(&invalid.to_string()).is_none(),
                "{key}"
            );
        }
    }
}
