//! Payload checks in the shape of the original Effect schemas: required and
//! optional keys, trimmed non-empty strings, literals and integers. Keys a
//! schema does not name are dropped, as Effect's decoding does.

use serde_json::{Map, Value};

use super::time::js_trim;

/// Why a payload does not decode, with the path of the offending field.
#[derive(Debug)]
pub struct Invalid(pub String);

pub type Decoded<T> = Result<T, Invalid>;

pub fn invalid<T>(path: &str, expected: &str) -> Decoded<T> {
    Err(Invalid(format!("{path}: expected {expected}")))
}

pub fn object<'a>(value: &'a Value, path: &str) -> Decoded<&'a Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => invalid(path, "an object"),
    }
}

fn at(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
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

/// `GitRefName`: only ASCII whitespace is trimmed.
pub fn git_ref(value: &Value, path: &str) -> Decoded<String> {
    let text = string(value, path)?;
    let trimmed = text.trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c));
    if trimmed.is_empty() {
        return invalid(path, "a non-blank string");
    }
    Ok(trimmed.to_owned())
}

pub fn boolean(value: &Value, path: &str) -> Decoded<bool> {
    value
        .as_bool()
        .map_or_else(|| invalid(path, "a boolean"), Ok)
}

/// `Schema.Int`: a safe integer, written as `60000` or `60000.0`.
pub fn int(value: &Value, path: &str) -> Decoded<i64> {
    const SAFE: f64 = 9_007_199_254_740_991.0;
    match value.as_f64() {
        Some(number) if number.fract() == 0.0 && number.abs() <= SAFE => Ok(number as i64),
        _ => invalid(path, "an integer"),
    }
}

pub fn literal<'a>(value: &Value, path: &str, allowed: &[&'a str]) -> Decoded<&'a str> {
    let text = value.as_str().unwrap_or_default();
    allowed
        .iter()
        .find(|candidate| **candidate == text && value.is_string())
        .copied()
        .map_or_else(|| invalid(path, &format!("one of {allowed:?}")), Ok)
}

pub fn array<'a>(value: &'a Value, path: &str) -> Decoded<&'a Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => invalid(path, "an array"),
    }
}

/// `Schema.NullOr(X)`.
pub fn null_or<T>(
    value: &Value,
    path: &str,
    decode: impl FnOnce(&Value, &str) -> Decoded<T>,
) -> Decoded<Option<T>> {
    if value.is_null() {
        Ok(None)
    } else {
        decode(value, path).map(Some)
    }
}
