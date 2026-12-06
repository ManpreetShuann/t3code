//! Checks values against the JSON Schema documents generated from the pinned
//! Effect schemas (`Schema.toJsonSchemaDocument(Schema.toCodecJson(..))`).
//! Only the keywords those documents use are understood. Pattern checks and
//! decode-time trimming do not survive that conversion; callers trim the
//! fields they need.

use serde_json::{Map, Value};

/// The first mismatch, as `"<path>: <problem>"`.
pub fn check(schema: &Value, value: &Value) -> Result<(), String> {
    check_at(schema, value, "")
}

fn check_at(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(schema) = schema.as_object() else {
        return Ok(());
    };
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array)
        && !branches
            .iter()
            .any(|branch| check_at(branch, value, path).is_ok())
    {
        return Err(format!("{}: expected one of the allowed shapes", at(path)));
    }
    if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
        for part in parts {
            check_at(part, value, path)?;
        }
    }
    if let Some(expected) = schema.get("type").and_then(Value::as_str)
        && !has_type(value, expected)
    {
        return Err(format!("{}: expected {expected}", at(path)));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        return Err(format!(
            "{}: expected one of {}",
            at(path),
            Value::from(allowed.clone())
        ));
    }
    match value {
        Value::String(text) => {
            let length = text.encode_utf16().count() as f64;
            bound(schema, "minLength", |min| length >= min, path, "too short")?;
            bound(schema, "maxLength", |max| length <= max, path, "too long")?;
        }
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or(f64::NAN);
            bound(schema, "minimum", |min| number >= min, path, "too small")?;
            bound(schema, "maximum", |max| number <= max, path, "too large")?;
            bound(
                schema,
                "exclusiveMinimum",
                |min| number > min,
                path,
                "too small",
            )?;
            bound(
                schema,
                "exclusiveMaximum",
                |max| number < max,
                path,
                "too large",
            )?;
        }
        Value::Array(items) => {
            let count = items.len() as f64;
            bound(
                schema,
                "minItems",
                |min| count >= min,
                path,
                "too few items",
            )?;
            bound(
                schema,
                "maxItems",
                |max| count <= max,
                path,
                "too many items",
            )?;
            if let Some(item) = schema.get("items") {
                for (index, entry) in items.iter().enumerate() {
                    check_at(item, entry, &format!("{path}[{index}]"))?;
                }
            }
        }
        Value::Object(fields) => {
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                for key in required.iter().filter_map(Value::as_str) {
                    if !fields.contains_key(key) {
                        return Err(format!("{}: missing {key}", at(path)));
                    }
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            for (key, entry) in fields {
                let child = format!("{path}.{key}");
                match (
                    properties.and_then(|p| p.get(key)),
                    schema.get("additionalProperties"),
                ) {
                    (Some(property), _) => check_at(property, entry, &child)?,
                    (None, Some(rest @ Value::Object(_))) => check_at(rest, entry, &child)?,
                    _ => {}
                }
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
    Ok(())
}

fn at(path: &str) -> &str {
    if path.is_empty() {
        "value"
    } else {
        path.trim_start_matches('.')
    }
}

fn bound(
    schema: &Map<String, Value>,
    keyword: &str,
    holds: impl Fn(f64) -> bool,
    path: &str,
    problem: &str,
) -> Result<(), String> {
    match schema.get(keyword).and_then(Value::as_f64) {
        Some(limit) if !holds(limit) => Err(format!("{}: {problem}", at(path))),
        _ => Ok(()),
    }
}

fn has_type(value: &Value, expected: &str) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|n| n.fract() == 0.0),
        _ => true,
    }
}

/// `value` as Effect decodes it: struct fields the schema does not declare are
/// dropped. Records and `allOf` (keep-unknown) shapes keep every key. Call
/// only on a value that passed [`check`].
pub fn project(schema: &Value, value: &Value) -> Value {
    let Some(schema) = schema.as_object() else {
        return value.clone();
    };
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        return branches
            .iter()
            .find(|branch| check(branch, value).is_ok())
            .map_or_else(|| value.clone(), |branch| project(branch, value));
    }
    if schema.contains_key("allOf") {
        return value.clone();
    }
    match value {
        Value::Array(items) => match schema.get("items") {
            Some(item) => items.iter().map(|entry| project(item, entry)).collect(),
            None => value.clone(),
        },
        Value::Object(fields) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let rest = schema.get("additionalProperties");
            fields
                .iter()
                .filter_map(|(key, entry)| {
                    let projected = match (properties.and_then(|p| p.get(key)), rest) {
                        (Some(property), _) => project(property, entry),
                        (None, Some(rest @ Value::Object(_))) => project(rest, entry),
                        (None, _) if properties.is_none() => entry.clone(),
                        (None, _) => return None,
                    };
                    Some((key.clone(), projected))
                })
                .collect::<Map<_, _>>()
                .into()
        }
        _ => value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checks_the_generated_keywords() {
        let schema = json!({
            "type": "object",
            "properties": {
                "days": {"anyOf": [{"type": "integer", "minimum": 1, "maximum": 3650}, {"type": "null"}]},
                "mode": {"type": "string", "enum": ["off", "auto"]},
                "tags": {"type": "array", "items": {"type": "string", "maxLength": 2}, "maxItems": 2}
            },
            "required": ["mode"],
            "additionalProperties": true
        });
        assert!(
            check(
                &schema,
                &json!({"mode": "off", "days": null, "tags": ["ab"]})
            )
            .is_ok()
        );
        for bad in [
            json!({"days": 3}),
            json!({"mode": "on"}),
            json!({"mode": "off", "days": 0}),
            json!({"mode": "off", "days": 1.5}),
            json!({"mode": "off", "tags": ["abc"]}),
            json!({"mode": "off", "tags": ["a", "b", "c"]}),
            json!([]),
        ] {
            assert!(check(&schema, &bad).is_err(), "{bad}");
        }
        let projected = project(&schema, &json!({"mode": "off", "extra": 1}));
        assert_eq!(projected, json!({"mode": "off"}));
    }
}
