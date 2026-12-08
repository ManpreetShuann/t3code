//! A narrowly framed label lookup over either private owner's mailbox.
use serde::Deserialize;
use serde_json::{Value, json};

use super::{failure, success};
use crate::services::{
    orch_engine::original_thread_labels::ThreadLabels, orchestration::db::Stored,
};

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.getThreadTitles")]
    Titles,
    #[serde(rename = "orchestration.getThreadLinkMetadata")]
    Links,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    thread_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Frame {
    #[serde(rename = "_tag")]
    _kind: Kind,
    #[serde(rename = "tag")]
    method: Method,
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

pub(super) fn decode(raw: &str) -> Option<(Value, ThreadLabels, Vec<String>)> {
    let frame: Frame = serde_json::from_str(raw).ok()?;
    let ids = frame.payload.thread_ids;
    if ids.len() > 64
        || ids.iter().any(|id| {
            id.is_empty() || id.len() > 128 || id.trim() != id || id.chars().any(char::is_control)
        })
    {
        return None;
    }
    let kind = match frame.method {
        Method::Titles => ThreadLabels::Titles,
        Method::Links => ThreadLabels::Links,
    };
    Some((frame.id, kind, ids))
}

pub(super) fn reply(id: &Value, result: Stored<Value>) -> Value {
    match result {
        Ok(value) => success(id, value),
        Err(_) => failure(
            id,
            json!({
                "_tag":"OrchestrationV2GetShellSnapshotError",
                "message":"The private thread labels are unavailable.",
            }),
        ),
    }
}
