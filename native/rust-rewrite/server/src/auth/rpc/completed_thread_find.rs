//! Original in-thread search request, restricted to the signed completed lane.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use super::{RequestFrame, failure, success, valid_request_id, valid_scope_id};
use crate::services::orchestration::{decode, thread_find};

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.searchThread")]
    SearchThread,
}

#[derive(Deserialize)]
enum StreamMethod {
    #[serde(rename = "orchestration.searchThreadStream")]
    SearchThreadStream,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StreamInput {
    thread_id: String,
    query: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    theme: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    skills: Option<Vec<Value>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    index: Option<i64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    offset: Option<i64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    start: Option<StreamStart>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StreamStart {
    entry_id: String,
    occurrence: i64,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub(super) fn decode_stream(raw: &str) -> Option<(Value, thread_find::Request)> {
    let frame: RequestFrame<StreamInput, StreamMethod> = serde_json::from_str(raw).ok()?;
    let payload = serde_json::to_value(frame.payload).ok()?;
    decode_fields(frame.id, &payload)
}

pub(super) fn decode(raw: &str) -> Option<(Value, thread_find::Request)> {
    let frame: RequestFrame<Value, Method> = serde_json::from_str(raw).ok()?;
    decode_fields(frame.id, &frame.payload)
}

fn decode_fields(id: Value, payload: &Value) -> Option<(Value, thread_find::Request)> {
    let fields = payload.as_object()?;
    if !valid_request_id(&id)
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
    let parsed = decode::search_thread(payload).ok()?;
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
        id,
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
        None => search_error(id, "Thread not found"),
    }
}

pub(super) fn search_error(id: &Value, cause: &'static str) -> Value {
    failure(
        id,
        json!({"_tag":"OrchestrationV2SearchThreadError", "cause":cause}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_accepts_distinct_method_and_strictly_decodes_the_original_query() {
        let raw = r#"{"_tag":"Request","id":"find","tag":"orchestration.searchThreadStream","payload":{"threadId":"owned","query":"word","theme":"dark","skills":[],"index":0,"offset":-1,"start":{"entryId":"m-1","occurrence":1}}}"#;
        let (id, request) = decode_stream(raw).expect("original stream frame");
        assert_eq!(id, "find");
        assert_eq!(request.thread_id, "owned");
        assert_eq!(request.query, "word");
        assert_eq!(request.index, Some(0));
        assert_eq!(request.offset, Some(-1));
        assert_eq!(request.start, Some(("m-1".to_owned(), 1)));
        assert!(decode(raw).is_none());
        let unary = raw.replace(
            "orchestration.searchThreadStream",
            "orchestration.searchThread",
        );
        assert!(decode_stream(&unary).is_none());
        assert!(decode(&unary).is_some());
        for malformed in [
            raw.replace(
                r#""threadId":"owned""#,
                r#""threadId":"foreign","threadId":"owned""#,
            ),
            raw.replace(r#""theme":"dark""#, r#""theme":"bluer""#),
            raw.replace(r#""skills":[]"#, r#""skills":[{"name":"a"}]"#),
            raw.replace(r#""index":0"#, r#""index":null"#),
            raw.replace(r#""offset":-1"#, r#""offset":-9007199254740992"#),
            raw.replace(r#""occurrence":1"#, r#""occurrence":1,"occurrence":2"#),
            raw.replace(r#""entryId":"m-1""#, r#""entryId":"m-1","extra":true"#),
        ] {
            assert!(decode_stream(&malformed).is_none(), "{malformed}");
        }
    }
}
