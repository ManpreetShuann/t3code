//! Original in-thread search request, restricted to the signed completed lane.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{RequestFrame, failure, success, valid_request_id, valid_scope_id};
use crate::services::orchestration::{decode, thread_find};

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.searchThread")]
    SearchThread,
}

pub(super) fn decode(raw: &str) -> Option<(Value, thread_find::Request)> {
    let frame: RequestFrame<Value, Method> = serde_json::from_str(raw).ok()?;
    let fields = frame.payload.as_object()?;
    if !valid_request_id(&frame.id)
        || !fields.keys().all(|key| {
            matches!(
                key.as_str(),
                "threadId" | "theme" | "skills" | "query" | "index" | "offset" | "start"
            )
        })
        || !fields
            .get("theme")
            .is_none_or(|value| matches!(value.as_str(), Some("dark" | "light")))
        || !fields
            .get("skills")
            .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
        || !fields.get("start").is_none_or(|value| {
            value.as_object().is_some_and(|anchor| {
                anchor.len() == 2
                    && anchor.contains_key("entryId")
                    && anchor.contains_key("occurrence")
            })
        })
        || !fields
            .get("threadId")
            .and_then(Value::as_str)
            .is_some_and(valid_scope_id)
    {
        return None;
    }
    let parsed = decode::search_thread(&frame.payload).ok()?;
    let bounded = |n: i64| (n.unsigned_abs() <= super::MAX_SEQUENCE).then_some(n);
    let to_index = |n| bounded(n).and_then(|n| usize::try_from(n).ok()).ok_or(());
    let offset = parsed
        .offset
        .map(|n| bounded(n).ok_or(()))
        .transpose()
        .ok()?;
    let start = parsed
        .start
        .map(|(id, n)| {
            if !valid_scope_id(&id) {
                return Err(());
            }
            Ok((id, to_index(n)?))
        })
        .transpose()
        .ok()?;
    Some((
        frame.id,
        thread_find::Request {
            thread_id: parsed.thread_id,
            query: parsed.query,
            index: parsed.index.map(to_index).transpose().ok()?,
            offset,
            start,
        },
    ))
}

pub(super) fn reply(id: &Value, result: Option<Value>) -> Value {
    match result {
        Some(value) => success(id, value),
        None => failure(
            id,
            json!({"_tag":"OrchestrationV2SearchThreadError", "cause":"Thread not found"}),
        ),
    }
}
