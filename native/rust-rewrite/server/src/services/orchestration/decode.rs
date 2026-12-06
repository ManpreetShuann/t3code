//! Payload checks in the shape of the original Effect schemas for the
//! `orchestration.*` read methods. Keys a schema does not name are dropped,
//! as Effect's decoding does.

use serde_json::{Map, Value};

use super::shell::JAVASCRIPT_TRIM_WHITESPACE;

/// Why a payload does not decode, with the path of the offending field.
#[derive(Debug)]
pub struct Invalid(pub String);

pub type Decoded<T> = Result<T, Invalid>;

fn invalid<T>(path: &str, expected: &str) -> Decoded<T> {
    Err(Invalid(format!("{path}: expected {expected}")))
}

fn at(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// `String.prototype.trim`, whose whitespace set is wider than Rust's.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(|character| JAVASCRIPT_TRIM_WHITESPACE.contains(character))
}

pub fn object<'a>(value: &'a Value, path: &str) -> Decoded<&'a Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => invalid(path, "an object"),
    }
}

/// A field that may be missing; JSON `null` is not "missing".
pub fn optional<'a, T>(
    map: &'a Map<String, Value>,
    path: &str,
    key: &str,
    decode: impl FnOnce(&'a Value, &str) -> Decoded<T>,
) -> Decoded<Option<T>> {
    match map.get(key) {
        None => Ok(None),
        Some(value) => decode(value, &at(path, key)).map(Some),
    }
}

pub fn required<'a, T>(
    map: &'a Map<String, Value>,
    path: &str,
    key: &str,
    decode: impl FnOnce(&'a Value, &str) -> Decoded<T>,
) -> Decoded<T> {
    match map.get(key) {
        None => Err(Invalid(format!("{}: is missing", at(path, key)))),
        Some(value) => decode(value, &at(path, key)),
    }
}

pub fn string(value: &Value, path: &str) -> Decoded<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        _ => invalid(path, "a string"),
    }
}

/// `TrimmedNonEmptyString`: trimmed on decode, blank refused.
pub fn trimmed(value: &Value, path: &str) -> Decoded<String> {
    let text = string(value, path)?;
    let trimmed = js_trim(&text);
    if trimmed.is_empty() {
        return invalid(path, "a non-blank string");
    }
    Ok(trimmed.to_owned())
}

/// `Schema.Int`: a safe integer, written as `5` or `5.0`.
pub fn int(value: &Value, path: &str) -> Decoded<i64> {
    const SAFE: f64 = 9_007_199_254_740_991.0;
    match value.as_f64() {
        Some(number) if number.fract() == 0.0 && number.abs() <= SAFE => Ok(number as i64),
        _ => invalid(path, "an integer"),
    }
}

/// `NonNegativeInt`.
pub fn non_negative_int(value: &Value, path: &str) -> Decoded<i64> {
    match int(value, path)? {
        number if number >= 0 => Ok(number),
        _ => invalid(path, "a non-negative integer"),
    }
}

pub fn bounded_int(value: &Value, path: &str, minimum: i64, maximum: i64) -> Decoded<i64> {
    match int(value, path)? {
        number if (minimum..=maximum).contains(&number) => Ok(number),
        _ => invalid(path, &format!("an integer between {minimum} and {maximum}")),
    }
}

pub fn array<'a>(value: &'a Value, path: &str) -> Decoded<&'a Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => invalid(path, "an array"),
    }
}

/// An array of `TrimmedNonEmptyString`-like ids.
pub fn id_array(value: &Value, path: &str) -> Decoded<Vec<String>> {
    array(value, path)?
        .iter()
        .enumerate()
        .map(|(index, item)| trimmed(item, &format!("{path}[{index}]")))
        .collect()
}

/// `IsoDateTime`, which the original decodes as a date-time it can parse.
/// Only the shape is checked here, because the value is compared as text.
pub fn iso_date_time(value: &Value, path: &str) -> Decoded<String> {
    let text = trimmed(value, path)?;
    let bytes = text.as_bytes();
    let shaped = bytes.len() >= 20
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[10] == b'T';
    if shaped {
        Ok(text)
    } else {
        invalid(path, "an ISO date-time")
    }
}

/// `{}`: an input schema with no fields.
pub fn empty(payload: &Value) -> Decoded<()> {
    object(payload, "")?;
    Ok(())
}

/// `Schema.Struct({ threadId })`, the input of several reads.
pub fn thread_id(payload: &Value) -> Decoded<String> {
    required(object(payload, "")?, "", "threadId", trimmed)
}

/// `OrchestrationV2GetThreadTitlesInput`.
pub fn thread_ids(payload: &Value) -> Decoded<Vec<String>> {
    required(object(payload, "")?, "", "threadIds", id_array)
}

/// `OrchestrationV2GetWorktreeThreadIdsInput`.
pub fn worktree_path(payload: &Value) -> Decoded<String> {
    required(object(payload, "")?, "", "worktreePath", trimmed)
}

/// `OrchestrationV2GetWorkflowScriptInput`.
pub struct WorkflowScript {
    pub thread_id: String,
    pub script_path: String,
}

pub fn workflow_script(payload: &Value) -> Decoded<WorkflowScript> {
    let map = object(payload, "")?;
    Ok(WorkflowScript {
        thread_id: required(map, "", "threadId", trimmed)?,
        script_path: required(map, "", "scriptPath", trimmed)?,
    })
}

/// `OrchestrationV2GetTurnItemInput`.
pub struct TurnItemRef {
    pub thread_id: String,
    pub item_id: String,
}

pub fn turn_item(payload: &Value) -> Decoded<TurnItemRef> {
    let map = object(payload, "")?;
    let item = TurnItemRef {
        thread_id: required(map, "", "threadId", trimmed)?,
        item_id: required(map, "", "itemId", trimmed)?,
    };
    optional(map, "", "revision", string)?;
    Ok(item)
}

/// `OrchestrationV2GetOlderSettledThreadsInput`.
pub struct OlderSettled {
    pub settled_at: String,
    pub thread_id: Option<String>,
    pub project_ids: Option<Vec<String>>,
    pub limit: i64,
}

pub fn older_settled(payload: &Value) -> Decoded<OlderSettled> {
    let map = object(payload, "")?;
    let before = required(map, "", "before", object)?;
    Ok(OlderSettled {
        settled_at: required(before, "before", "settledAt", iso_date_time)?,
        thread_id: optional(before, "before", "threadId", trimmed)?,
        project_ids: optional(map, "", "projectIds", id_array)?,
        limit: required(map, "", "limit", |value, path| {
            bounded_int(value, path, 0, 50)
        })?,
    })
}
