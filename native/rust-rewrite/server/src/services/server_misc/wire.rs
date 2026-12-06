//! Wire shapes the original schemas encode: `Schema.Option`, `Schema.DateTimeUtc`
//! and the strict payload decoding every method in this family starts with.

use serde_json::{Map, Value, json};

/// `Schema.Option`: a tagged union, never a bare null.
pub fn option(value: Option<Value>) -> Value {
    match value {
        Some(value) => json!({ "_tag": "Some", "value": value }),
        None => json!({ "_tag": "None" }),
    }
}

/// `Date.prototype.toISOString` for epoch milliseconds, as `Schema.DateTimeUtc` encodes.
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

/// The payload of a method whose input is `Schema.Struct({})`: any object.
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

pub fn optional_trimmed_non_empty(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(_) => trimmed_non_empty(value, field).map(Some),
    }
}

pub fn max_length(text: &str, limit: usize, field: &str) -> Result<(), String> {
    if text.chars().count() > limit {
        return Err(format!("{field} must be at most {limit} characters"));
    }
    Ok(())
}

pub fn string(value: Option<&Value>, field: &str) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{field} must be a string"))
}

pub fn boolean(value: Option<&Value>, field: &str) -> Result<bool, String> {
    value
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{field} must be a boolean"))
}

/// `NonNegativeInt`: an integer, zero or above.
pub fn non_negative_int(value: Option<&Value>, field: &str) -> Result<i64, String> {
    let number = value
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{field} must be a number"))?;
    if number.fract() != 0.0 || number < 0.0 {
        return Err(format!("{field} must be a non-negative integer"));
    }
    Ok(number as i64)
}

pub fn number(value: Option<&Value>, field: &str) -> Result<f64, String> {
    value
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("{field} must be a number"))
}

pub fn optional_number(value: Option<&Value>, field: &str) -> Result<Option<f64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(_) => number(value, field).map(Some),
    }
}

pub fn literal(value: Option<&Value>, allowed: &[&str], field: &str) -> Result<String, String> {
    let text = string(value, field)?;
    if allowed.contains(&text.as_str()) {
        Ok(text)
    } else {
        Err(format!("{field} must be one of {}", allowed.join(", ")))
    }
}

pub fn array<'a>(value: Option<&'a Value>, field: &str) -> Result<&'a Vec<Value>, String> {
    value
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{field} must be an array"))
}

/// `ThreadId` and the other branded ids: a trimmed, non-empty string.
pub fn id(value: Option<&Value>, field: &str) -> Result<String, String> {
    trimmed_non_empty(value, field)
}

/// A float the original would encode through `JSON.stringify`, which writes an
/// integral float without a fraction. `serde_json` keeps the type, so a value
/// that is integral goes out as an integer to match.
pub fn float(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else if value.is_finite() {
        json!(value)
    } else {
        json!(0)
    }
}
