//! Pure, local-only subset of the pinned OTLP/JSON browser trace normalizer.
//! Emits canonical TraceRecords but deliberately does not retain general telemetry
//! attributes, scope strings, or arbitrary status messages (possible credentials).

use serde_json::{Map, Value, json};

pub(crate) const MAX_OTLP_JSON_BYTES: usize = 128 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const MAX_ITEMS: usize = 128;
const MAX_SPANS: usize = 128;
const MAX_RECORD_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TraceIngestError {
    Malformed,
    Limit,
}

use TraceIngestError::{Limit, Malformed};
type Decode<T> = Result<T, TraceIngestError>;
type Object = Map<String, Value>;

/// Decode the whole batch before handing any records to the caller. No failure
/// contains client input; this function never writes or forwards anything.
pub(crate) fn decode_otlp_trace_records(bytes: &[u8]) -> Decode<Vec<Value>> {
    if bytes.len() > MAX_OTLP_JSON_BYTES {
        return Err(Limit);
    }
    check_json_depth(bytes)?;
    let raw: Value = serde_json::from_slice(bytes).map_err(|_| Malformed)?;
    let root = object(&raw)?;
    let mut records = Vec::new();
    let mut output_bytes = 0;
    for resource in entries(root, "resourceSpans")? {
        let resource = object(resource)?;
        if let Some(metadata) = resource.get("resource") {
            attributes(object(metadata)?)?;
        }
        for scope in entries(resource, "scopeSpans")? {
            let scope = object(scope)?;
            if let Some(metadata) = scope.get("scope") {
                let metadata = object(metadata)?;
                optional_text(metadata, "name")?;
                optional_text(metadata, "version")?;
                attributes(metadata)?;
            }
            for span in entries(scope, "spans")? {
                if records.len() >= MAX_SPANS {
                    return Err(Limit);
                }
                let record = span_record(object(span)?)?;
                output_bytes += serde_json::to_vec(&record).map_err(|_| Malformed)?.len() + 1;
                if output_bytes > MAX_RECORD_BYTES {
                    return Err(Limit);
                }
                records.push(record);
            }
        }
    }
    Ok(records)
}

fn check_json_depth(bytes: &[u8]) -> Decode<()> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for &byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' | b'[' => {
                    depth += 1;
                    if depth > MAX_JSON_DEPTH {
                        return Err(Limit);
                    }
                }
                b'}' | b']' => depth = depth.checked_sub(1).ok_or(Malformed)?,
                _ => {}
            }
        }
    }
    Ok(())
}

fn object(value: &Value) -> Decode<&Object> {
    value.as_object().ok_or(Malformed)
}

fn entries<'a>(parent: &'a Object, key: &str) -> Decode<&'a [Value]> {
    let Some(value) = parent.get(key) else {
        return Ok(&[]);
    };
    let array = value.as_array().ok_or(Malformed)?;
    if array.len() > MAX_ITEMS {
        return Err(Limit);
    }
    Ok(array)
}

fn optional_text<'a>(parent: &'a Object, key: &str) -> Decode<Option<&'a str>> {
    parent
        .get(key)
        .map(|value| value.as_str().ok_or(Malformed))
        .transpose()
}

fn id(text: &str, digits: usize) -> Decode<&str> {
    if text.len() == digits
        && text.bytes().all(|byte| byte.is_ascii_hexdigit())
        && text.bytes().any(|byte| byte != b'0')
    {
        Ok(text)
    } else {
        Err(Malformed)
    }
}

fn required_id<'a>(parent: &'a Object, key: &str, digits: usize) -> Decode<&'a str> {
    id(optional_text(parent, key)?.ok_or(Malformed)?, digits)
}

fn timestamp(parent: &Object, key: &str) -> Decode<u64> {
    let value = parent.get(key).ok_or(Malformed)?;
    if let Some(text) = value.as_str() {
        if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
            return text.parse().map_err(|_| Malformed);
        }
        return Err(Malformed);
    }
    value.as_u64().ok_or(Malformed)
}

fn enum_value(parent: &Object, key: &str) -> Decode<u32> {
    parent
        .get(key)
        .map(|value| {
            value
                .as_u64()
                .and_then(|number| u32::try_from(number).ok())
                .ok_or(Malformed)
        })
        .transpose()
        .map(|value| value.unwrap_or(0))
}

fn structural_name(parent: &Object) -> Decode<&str> {
    let name = optional_text(parent, "name")?.ok_or(Malformed)?;
    if name.is_empty() {
        return Err(Malformed);
    }
    // Names are diagnostic operation labels, not URL paths or free text.
    if name.len() <= 128
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        Ok(name)
    } else {
        Ok("[redacted]")
    }
}

fn validate_any_value(value: &Value) -> Decode<()> {
    if value.is_null() {
        return Ok(());
    }
    let value = object(value)?;
    if value.len() > 1 {
        return Err(Malformed);
    }
    let Some((field, member)) = value.iter().next() else {
        return Ok(());
    };
    match field.as_str() {
        "stringValue" | "bytesValue" if member.is_string() => Ok(()),
        "boolValue" if member.is_boolean() => Ok(()),
        "intValue"
            if member.as_i64().is_some()
                || member
                    .as_str()
                    .is_some_and(|text| text.parse::<i64>().is_ok()) =>
        {
            Ok(())
        }
        "doubleValue"
            if member.is_number()
                || matches!(member.as_str(), Some("NaN" | "Infinity" | "-Infinity")) =>
        {
            Ok(())
        }
        "arrayValue" => {
            for value in entries(object(member)?, "values")? {
                validate_any_value(value)?;
            }
            Ok(())
        }
        "kvlistValue" => {
            attributes_at(object(member)?, "values")?;
            Ok(())
        }
        _ => Err(Malformed),
    }
}

fn attributes_at(parent: &Object, field: &str) -> Decode<bool> {
    let mut interrupted = false;
    for attribute in entries(parent, field)? {
        let attribute = object(attribute)?;
        let key = optional_text(attribute, "key")?.ok_or(Malformed)?;
        let value = attribute.get("value").unwrap_or(&Value::Null);
        validate_any_value(value)?;
        if key == "effect.fiber.interrupted" {
            interrupted = value.get("boolValue") == Some(&Value::Bool(true));
        }
    }
    Ok(interrupted)
}

fn attributes(parent: &Object) -> Decode<bool> {
    attributes_at(parent, "attributes")
}

fn span_record(span: &Object) -> Decode<Value> {
    let trace_id = required_id(span, "traceId", 32)?;
    let span_id = required_id(span, "spanId", 16)?;
    let parent_id = optional_text(span, "parentSpanId")?
        .filter(|value| !value.is_empty())
        .map(|value| id(value, 16))
        .transpose()?;
    let start = timestamp(span, "startTimeUnixNano")?;
    let end = timestamp(span, "endTimeUnixNano")?;
    let elapsed = end.checked_sub(start).ok_or(Malformed)?;
    let kind = match enum_value(span, "kind")? {
        2 => "server",
        3 => "client",
        4 => "producer",
        5 => "consumer",
        _ => "internal",
    };
    let interrupted = attributes(span)?;
    let status = match span.get("status") {
        Some(status) => {
            let status = object(status)?;
            let code = enum_value(status, "code")?;
            let message = optional_text(status, "message")?;
            if code == 1 && message == Some("Interrupted") {
                json!({"code": "1", "message": "Interrupted"})
            } else {
                json!({"code": code.to_string()})
            }
        }
        None => json!({"code": "0"}),
    };
    let mut events = Vec::new();
    for event in entries(span, "events")? {
        let event = object(event)?;
        attributes(event)?;
        events.push(json!({
            "name": structural_name(event)?,
            "timeUnixNano": timestamp(event, "timeUnixNano")?.to_string(),
            "attributes": {},
        }));
    }
    let mut links = Vec::new();
    for link in entries(span, "links")? {
        let link = object(link)?;
        attributes(link)?;
        links.push(json!({
            "traceId": required_id(link, "traceId", 32)?,
            "spanId": required_id(link, "spanId", 16)?,
            "attributes": {},
        }));
    }
    let mut record = json!({
        "type": "otlp-span",
        "name": structural_name(span)?,
        "traceId": trace_id,
        "spanId": span_id,
        "sampled": true,
        "kind": kind,
        "startTimeUnixNano": start.to_string(),
        "endTimeUnixNano": end.to_string(),
        "durationMs": elapsed as f64 / 1_000_000.0,
        "attributes": (if interrupted { json!({"effect.fiber.interrupted": true}) } else { json!({}) }),
        "resourceAttributes": {},
        "scope": { "attributes": {} },
        "events": events,
        "links": links,
        "status": status,
    });
    if let Some(parent_id) = parent_id {
        record["parentSpanId"] = json!(parent_id);
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACE: &str = "1234567890abcdef1234567890abcdef";
    const SPAN: &str = "1234567890abcdef";

    fn span() -> Value {
        json!({
            "traceId": TRACE, "spanId": SPAN, "name": "web.connectionStorage.saveQuery",
            "startTimeUnixNano": "1000000", "endTimeUnixNano": 3000000,
        })
    }

    fn batch(spans: Vec<Value>) -> Value {
        json!({"resourceSpans": [{}, {"scopeSpans": [{}, {"spans": spans}]}]})
    }

    fn decode(value: &Value) -> Decode<Vec<Value>> {
        decode_otlp_trace_records(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn canonical_records_and_omitted_protobuf_fields() {
        assert_eq!(decode(&json!({})).unwrap(), Vec::<Value>::new());
        let mut input = span();
        input["parentSpanId"] = json!("2222222222222222");
        input["kind"] = json!(3);
        input["status"] = json!({"code": 2});
        input["events"] = json!([{"name": "browser.ready", "timeUnixNano": "2000000"}]);
        input["links"] = json!([{"traceId": TRACE, "spanId": "3333333333333333"}]);
        assert_eq!(
            decode(&batch(vec![input])).unwrap(),
            [json!({
                "type": "otlp-span", "name": "web.connectionStorage.saveQuery",
                "traceId": TRACE, "spanId": SPAN, "parentSpanId": "2222222222222222",
                "sampled": true, "kind": "client",
                "startTimeUnixNano": "1000000", "endTimeUnixNano": "3000000",
                "durationMs": 2.0, "status": {"code": "2"},
                "events": [{"name": "browser.ready", "timeUnixNano": "2000000", "attributes": {}}],
                "links": [{"traceId": TRACE, "spanId": "3333333333333333", "attributes": {}}],
                "attributes": {}, "resourceAttributes": {}, "scope": {"attributes": {}},
            })]
        );
        let defaults = decode(&batch(vec![span()])).unwrap();
        assert_eq!(defaults[0]["kind"], "internal");
        assert_eq!(defaults[0]["status"]["code"], "0");
        assert!(defaults[0].get("parentSpanId").is_none());
    }

    #[test]
    fn does_not_persist_request_metadata_or_status_free_text() {
        let mut input = span();
        input["name"] = json!("https://example.test/?wsTicket=must-not-persist");
        input["attributes"] = json!([
            {"key": "interface.unknown", "value": {"arrayValue": {
                "values": [{"kvlistValue": {"values": [
                    {"key": "secrets", "value": {"stringValue": "must-not-persist"}}
                ]}}]
            }}},
            {"key": "effect.fiber.interrupted", "value": {"boolValue": true}}
        ]);
        input["status"] = json!({"code": 2, "message": "must-not-persist"});
        let mut batch = batch(vec![input]);
        batch["resourceSpans"][1]["scopeSpans"][1]["scope"] =
            json!({"name": "must-not-persist", "version": "must-not-persist"});
        let decoded = decode(&batch).unwrap();
        assert!(!decoded[0].to_string().contains("must-not-persist"));
        assert_eq!(decoded[0]["name"], "[redacted]");
        assert_eq!(decoded[0]["attributes"]["effect.fiber.interrupted"], true);
    }

    #[test]
    fn malformed_batches_are_not_partially_decoded() {
        assert_eq!(decode(&json!({"resourceSpans": {}})), Err(Malformed));
        assert_eq!(decode(&json!({"resourceSpans": null})), Err(Malformed));
        let mut invalid = span();
        invalid["endTimeUnixNano"] = json!("999999");
        assert_eq!(decode(&batch(vec![span(), invalid])), Err(Malformed));
        let mut invalid = span();
        invalid["spanId"] = json!("0000000000000000");
        assert_eq!(decode(&batch(vec![span(), invalid])), Err(Malformed));
        let mut invalid = span();
        invalid["attributes"] =
            json!([{"key": "k", "value": {"stringValue": "s", "boolValue": true}}]);
        assert_eq!(decode(&batch(vec![span(), invalid])), Err(Malformed));
    }

    #[test]
    fn bounds_body_depth_and_total_spans() {
        assert_eq!(
            decode_otlp_trace_records(&vec![b' '; MAX_OTLP_JSON_BYTES + 1]),
            Err(Limit)
        );
        let depth = MAX_JSON_DEPTH + 1;
        let deep = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(decode_otlp_trace_records(deep.as_bytes()), Err(Limit));
        assert_eq!(decode(&json!({"ignored": "[[[[\"[{"})).unwrap().len(), 0);

        let under = vec![span(); MAX_SPANS];
        assert_eq!(decode(&batch(under.clone())).unwrap().len(), MAX_SPANS);
        let over = json!({"resourceSpans": [{"scopeSpans": [
            {"spans": under}, {"spans": [span()]}
        ]}]});
        assert_eq!(decode(&over), Err(Limit));
    }
}
