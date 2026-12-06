//! Payload checks in the shape of the original Effect schemas the preview
//! methods use. Keys a schema does not name are dropped, as Effect's default
//! `onExcessProperty: "ignore"` does.

use serde_json::{Map, Value};

/// Why a payload does not decode, with the path of the offending field.
#[derive(Debug)]
pub struct Invalid(pub String);

pub type Decoded<T> = Result<T, Invalid>;

pub fn invalid<T>(path: &str, expected: &str) -> Decoded<T> {
    Err(Invalid(format!("{path}: expected {expected}")))
}

/// `String.prototype.trim`, which also strips the byte-order mark that
/// Rust's `char::is_whitespace` leaves in place.
pub fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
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

/// A trimmed non-blank string within `max` UTF-16 code units, which is how
/// `Schema.isMaxLength` counts a JavaScript string.
pub fn bounded(value: &Value, path: &str, max: usize) -> Decoded<String> {
    let text = trimmed(value, path)?;
    if text.encode_utf16().count() > max {
        return invalid(path, &format!("at most {max} characters"));
    }
    Ok(text)
}

/// A plain string within `max` code units, such as the contract's `Title`.
pub fn bounded_string(value: &Value, path: &str, max: usize) -> Decoded<String> {
    let text = string(value, path)?;
    if text.encode_utf16().count() > max {
        return invalid(path, &format!("at most {max} characters"));
    }
    Ok(text)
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

pub fn int_between(value: &Value, path: &str, min: i64, max: i64) -> Decoded<i64> {
    let number = int(value, path)?;
    if !(min..=max).contains(&number) {
        return invalid(path, &format!("an integer between {min} and {max}"));
    }
    Ok(number)
}

pub fn literal<'a>(value: &Value, path: &str, allowed: &[&'a str]) -> Decoded<&'a str> {
    let text = value.as_str().unwrap_or_default();
    allowed
        .iter()
        .find(|candidate| **candidate == text && value.is_string())
        .copied()
        .map_or_else(|| invalid(path, &format!("one of {allowed:?}")), Ok)
}

/// `Schema.Literals` over numbers, compared as JavaScript's `===` does.
pub fn number_literal(value: &Value, path: &str, allowed: &[f64]) -> Decoded<f64> {
    let number = value.as_f64();
    match number {
        Some(number) if allowed.contains(&number) => Ok(number),
        _ => invalid(path, &format!("one of {allowed:?}")),
    }
}

pub fn array<'a>(value: &'a Value, path: &str) -> Decoded<&'a Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => invalid(path, "an array"),
    }
}

/// An array within `max` items, decoded element by element.
pub fn bounded_array<'a, T>(
    value: &'a Value,
    path: &str,
    max: usize,
    decode: impl Fn(&'a Value, &str) -> Decoded<T>,
) -> Decoded<Vec<T>> {
    let items = array(value, path)?;
    if items.len() > max {
        return invalid(path, &format!("at most {max} items"));
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| decode(item, &format!("{path}[{index}]")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn trimming_matches_javascript() {
        assert_eq!(js_trim("\u{feff} value \n"), "value");
        assert_eq!(js_trim("\u{3000}value"), "value");
    }

    #[test]
    fn bounds_count_utf16_code_units() {
        // Two astral characters are four code units, over a limit of three.
        assert!(bounded(&json!("\u{1f600}\u{1f600}"), "url", 3).is_err());
        assert!(bounded(&json!("\u{1f600}\u{1f600}"), "url", 4).is_ok());
    }

    #[test]
    fn integers_accept_a_trailing_zero_fraction() {
        assert_eq!(int(&json!(60000.0), "n").unwrap(), 60000);
        assert!(int(&json!(1.5), "n").is_err());
    }

    #[test]
    fn number_literals_compare_exactly() {
        assert_eq!(number_literal(&json!(0.33), "z", &[0.33]).unwrap(), 0.33);
        assert!(number_literal(&json!(0.34), "z", &[0.33]).is_err());
        assert_eq!(number_literal(&json!(1), "z", &[1.0]).unwrap(), 1.0);
    }
}
