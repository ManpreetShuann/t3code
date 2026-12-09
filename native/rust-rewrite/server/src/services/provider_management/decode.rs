//! The schema pieces of packages/contracts these inputs use. Effect Schema
//! lengths count UTF-16 code units, and `TrimmedString` trims with
//! `String.prototype.trim` before any check runs.

use serde_json::{Map, Value};

pub enum Decoded<T> {
    Ok(T),
    Invalid(String),
    /// Decoded into a branch this family does not answer.
    Unowned,
}

/// JavaScript's `String#trim` set.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn js_length(value: &str) -> usize {
    value.encode_utf16().count()
}

pub fn object(payload: &Value) -> Result<&Map<String, Value>, String> {
    payload
        .as_object()
        .ok_or_else(|| "Expected an object".to_owned())
}

pub fn required<T>(
    fields: &Map<String, Value>,
    key: &str,
    decode: impl Fn(&Value) -> Result<T, String>,
) -> Result<T, String> {
    match fields.get(key) {
        Some(value) => decode(value).map_err(|message| format!("{message} at [\"{key}\"]")),
        None => Err(format!("Missing key at [\"{key}\"]")),
    }
}

/// `Schema.optionalKey` and `Schema.optional`: JSON carries no `undefined`.
pub fn optional<T>(
    fields: &Map<String, Value>,
    key: &str,
    decode: impl Fn(&Value) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match fields.get(key) {
        Some(value) => decode(value)
            .map(Some)
            .map_err(|message| format!("{message} at [\"{key}\"]")),
        None => Ok(None),
    }
}

pub fn plain_string(value: &Value) -> Result<String, String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "Expected string".to_owned())
}

pub fn string_max(value: &Value, max: usize) -> Result<String, String> {
    let text = plain_string(value)?;
    if js_length(&text) > max {
        return Err(format!("Expected a value with a length of at most {max}"));
    }
    Ok(text)
}

/// `TrimmedNonEmptyString`, with an optional `isMaxLength`.
pub fn trimmed_value(value: &Value, max: usize) -> Result<String, String> {
    let text = plain_string(value)?;
    let text = text.trim_matches(is_js_space);
    if text.is_empty() {
        return Err("Expected a non-blank string".to_owned());
    }
    if js_length(text) > max {
        return Err(format!("Expected a value with a length of at most {max}"));
    }
    Ok(text.to_owned())
}

pub fn trimmed(fields: &Map<String, Value>, key: &str, max: usize) -> Result<String, String> {
    required(fields, key, |value| trimmed_value(value, max))
}

pub fn nullable(value: &Value, max: usize) -> Result<Option<String>, String> {
    if value.is_null() {
        return Ok(None);
    }
    trimmed_value(value, max).map(Some)
}

pub fn literal(value: &Value, allowed: &[&str]) -> Result<String, String> {
    match value.as_str() {
        Some(text) if allowed.contains(&text) => Ok(text.to_owned()),
        _ => Err(format!("Expected one of {allowed:?}")),
    }
}

/// `ProviderInstanceId`: a trimmed slug of at most 64 characters.
pub fn instance_id(fields: &Map<String, Value>, key: &str) -> Result<String, String> {
    required(fields, key, |value| {
        let text = trimmed_value(value, 64)?;
        let mut chars = text.chars();
        let slug = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !slug {
            return Err("Expected a provider instance slug".to_owned());
        }
        Ok(text)
    })
}

/// `AcpRegistryAgentId`: a trimmed `^[a-z0-9][a-z0-9._-]*$` of at most 128.
pub fn agent_id(fields: &Map<String, Value>, key: &str) -> Result<String, String> {
    required(fields, key, |value| {
        let text = trimmed_value(value, 128)?;
        let mut chars = text.chars();
        let valid = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-_".contains(c));
        if !valid {
            return Err("Expected an ACP Registry agent id".to_owned());
        }
        Ok(text)
    })
}

/// `AcpRegistrySetProviderInput.headers`: keys are trimmed non-blank names of
/// at most 128, values strings of at most 8192.
pub fn headers(value: &Value) -> Result<(), String> {
    let headers = object(value)?;
    for (name, header) in headers {
        trimmed_value(&Value::String(name.clone()), 128)?;
        string_max(header, 8_192)?;
    }
    Ok(())
}
