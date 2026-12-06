//! Strict payload decoding for the family, and the wire shapes its replies
//! use. Each helper mirrors one base schema of packages/contracts/src, so a
//! payload the original's RPC layer would reject is rejected here too.

use serde_json::{Map, Value};

/// The payload of a method whose input is `Schema.Struct({})`.
pub fn empty_struct(payload: &Value) -> Result<(), String> {
    if payload.is_object() {
        Ok(())
    } else {
        Err("Expected an object".to_owned())
    }
}

pub fn object<'a>(payload: &'a Value, field: &str) -> Result<&'a Map<String, Value>, String> {
    payload
        .as_object()
        .ok_or_else(|| format!("{field} must be an object"))
}

/// `TrimmedNonEmptyString`: trimmed on the wire, so a padded value is refused.
pub fn trimmed_non_empty(value: Option<&Value>, field: &str) -> Result<String, String> {
    let text = value
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{field} must be a string"))?;
    if text.trim() != text || text.is_empty() {
        return Err(format!("{field} must be a trimmed, non-empty string"));
    }
    Ok(text.to_owned())
}

/// `Schema.optional`: absent or null takes the default.
pub fn optional_trimmed_non_empty(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(_) => trimmed_non_empty(value, field).map(Some),
    }
}

/// `TrimmedString`: any string, trimmed by the codec, so a padded value is refused.
pub fn trimmed(value: Option<&Value>, field: &str) -> Result<String, String> {
    let text = value
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{field} must be a string"))?;
    if text.trim() != text {
        return Err(format!("{field} must be a trimmed string"));
    }
    Ok(text.to_owned())
}

/// `ThreadId` and the other branded entity ids: a trimmed, non-empty string.
pub fn id(value: Option<&Value>, field: &str) -> Result<String, String> {
    trimmed_non_empty(value, field)
}

pub fn max_length(text: &str, limit: usize, field: &str) -> Result<(), String> {
    if text.chars().count() > limit {
        return Err(format!("{field} must be at most {limit} characters"));
    }
    Ok(())
}

/// A provider slug: `^[a-zA-Z][a-zA-Z0-9_-]*$`, at most 64 characters.
pub fn provider_slug(value: Option<&Value>, field: &str) -> Result<String, String> {
    let text = trimmed_non_empty(value, field)?;
    max_length(&text, 64, field)?;
    let mut characters = text.chars();
    let starts = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic());
    if !starts || !characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("{field} must be a provider slug"));
    }
    Ok(text)
}

pub fn boolean(value: Option<&Value>, field: &str) -> Result<bool, String> {
    value
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{field} must be a boolean"))
}

pub fn optional_boolean(value: Option<&Value>, field: &str) -> Result<Option<bool>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(_) => boolean(value, field).map(Some),
    }
}

/// `Schema.Int`: a number with no fraction.
pub fn integer(value: Option<&Value>, field: &str) -> Result<i64, String> {
    let number = value
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{field} must be a number"))?;
    if number.fract() != 0.0 {
        return Err(format!("{field} must be an integer"));
    }
    Ok(number as i64)
}

pub fn optional_integer(value: Option<&Value>, field: &str) -> Result<Option<i64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(_) => integer(value, field).map(Some),
    }
}

pub fn literal(value: Option<&Value>, allowed: &[&str], field: &str) -> Result<String, String> {
    let text = value
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{field} must be a string"))?;
    if allowed.contains(&text) {
        Ok(text.to_owned())
    } else {
        Err(format!("{field} must be one of {}", allowed.join(", ")))
    }
}

pub fn optional_literal(
    value: Option<&Value>,
    allowed: &[&str],
    field: &str,
) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(_) => literal(value, allowed, field).map(Some),
    }
}

/// `Date.prototype.toISOString` for epoch milliseconds, as `IsoDateTime` holds.
pub fn iso_millis(millis: i64) -> String {
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}
