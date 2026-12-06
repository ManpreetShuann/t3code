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

pub fn boolean(value: &Value, path: &str) -> Decoded<bool> {
    match value {
        Value::Bool(flag) => Ok(*flag),
        _ => invalid(path, "a boolean"),
    }
}

/// `OrchestrationGetTurnDiffInput`, and `OrchestrationGetFullThreadDiffInput`
/// with `from_turn_count` 0.
pub struct TurnDiff {
    pub thread_id: String,
    pub from_turn_count: i64,
    pub to_turn_count: i64,
    /// `ignoreWhitespace ?? true` is applied by the query, not the schema.
    pub ignore_whitespace: Option<bool>,
}

pub fn turn_diff(payload: &Value) -> Decoded<TurnDiff> {
    let map = object(payload, "")?;
    let range = TurnDiff {
        thread_id: required(map, "", "threadId", trimmed)?,
        from_turn_count: required(map, "", "fromTurnCount", non_negative_int)?,
        to_turn_count: required(map, "", "toTurnCount", non_negative_int)?,
        ignore_whitespace: optional(map, "", "ignoreWhitespace", boolean)?,
    };
    // `TurnCountRange`'s own filter.
    if range.from_turn_count > range.to_turn_count {
        return invalid("", "fromTurnCount less than or equal to toTurnCount");
    }
    Ok(range)
}

/// `OrchestrationGetFullThreadDiffInput`, which names only the range's end.
pub fn full_thread_diff(payload: &Value) -> Decoded<TurnDiff> {
    let map = object(payload, "")?;
    Ok(TurnDiff {
        thread_id: required(map, "", "threadId", trimmed)?,
        from_turn_count: 0,
        to_turn_count: required(map, "", "toTurnCount", non_negative_int)?,
        ignore_whitespace: optional(map, "", "ignoreWhitespace", boolean)?,
    })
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

/// `OrchestrationSearchThreadsInput`'s own query check, shared by both
/// searches: trimmed, and between 2 and `THREAD_SEARCH_QUERY_MAX_LENGTH`
/// characters. The bounds count UTF-16 units, as the original's checks do.
fn bounded_query(value: &Value, path: &str, minimum: usize) -> Decoded<String> {
    let text = js_trim(&string(value, path)?).to_owned();
    let length = text.encode_utf16().count();
    if length < minimum || length > 200 {
        return invalid(path, "a query of 2 to 200 characters");
    }
    Ok(text)
}

/// `OrchestrationV2SearchThreadsInput`.
pub struct SearchThreads {
    pub query: String,
    pub limit: Option<i64>,
    pub older_settled_before: Option<String>,
    pub project_ids: Option<Vec<String>>,
    pub titles_only: bool,
}

pub fn search_threads(payload: &Value) -> Decoded<SearchThreads> {
    let map = object(payload, "")?;
    Ok(SearchThreads {
        query: required(map, "", "query", |value, path| {
            bounded_query(value, path, 2)
        })?,
        limit: optional(map, "", "limit", |value, path| {
            bounded_int(value, path, 1, 50)
        })?,
        older_settled_before: optional(map, "", "olderSettledBefore", iso_date_time)?,
        project_ids: optional(map, "", "projectIds", id_array)?,
        // `environmentLabel` only reaches the title ranking this slice does
        // not port, and `skills`/`theme` only the renderer find approximates,
        // so neither is kept past the check that the payload is well formed.
        titles_only: optional(map, "", "titlesOnly", boolean)?.unwrap_or(false),
    })
}

/// `OrchestrationV2SearchThreadInput`.
pub struct SearchThread {
    pub thread_id: String,
    pub query: String,
    pub index: Option<i64>,
    pub offset: Option<i64>,
    pub start: Option<(String, i64)>,
}

pub fn search_thread(payload: &Value) -> Decoded<SearchThread> {
    let map = object(payload, "")?;
    let start = optional(map, "", "start", object)?;
    Ok(SearchThread {
        thread_id: required(map, "", "threadId", trimmed)?,
        // The in-thread query is `TrimmedNonEmptyString`, so one character is
        // enough here where the thread list wants two.
        query: required(map, "", "query", |value, path| {
            bounded_query(value, path, 1)
        })?,
        index: optional(map, "", "index", non_negative_int)?,
        offset: optional(map, "", "offset", int)?,
        start: match start {
            None => None,
            Some(start) => Some((
                required(start, "start", "entryId", trimmed)?,
                required(start, "start", "occurrence", non_negative_int)?,
            )),
        },
        // `theme` and `skills` are the renderer's, as above.
    })
}
