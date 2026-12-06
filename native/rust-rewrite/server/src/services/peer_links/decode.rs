//! Payload checks in the shape of the original Effect schemas in
//! `packages/contracts/src/peerLink.ts`. Keys a schema does not name are
//! dropped, as Effect's default `onExcessProperty: "ignore"` does.

use serde_json::{Map, Value};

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

/// `String.prototype.trim`, which also strips the byte-order mark that
/// Rust's `char::is_whitespace` leaves in place.
fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub fn object<'a>(value: &'a Value, path: &str) -> Decoded<&'a Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => invalid(path, "an object"),
    }
}

/// `Schema.Struct({})`: any object, extra keys ignored.
pub fn empty_struct(value: &Value) -> Decoded<()> {
    object(value, "").map(|_| ())
}

fn required<'a, T>(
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

/// A field that may be missing. `undefined` never reaches JSON, so a key
/// written as `null` is a decode failure, as it is in the original.
fn optional<'a, T>(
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

/// `TrimmedNonEmptyString`, which every entity id brands: trimmed on decode,
/// blank refused.
pub fn trimmed(value: &Value, path: &str) -> Decoded<String> {
    match value.as_str() {
        None => invalid(path, "a string"),
        Some(text) => {
            let trimmed = js_trim(text);
            if trimmed.is_empty() {
                return invalid(path, "a non-blank string");
            }
            Ok(trimmed.to_owned())
        }
    }
}

fn string(value: &Value, path: &str) -> Decoded<String> {
    value
        .as_str()
        .map_or_else(|| invalid(path, "a string"), |text| Ok(text.to_owned()))
}

fn literal(value: &Value, path: &str, allowed: &[&str]) -> Decoded<String> {
    match value.as_str() {
        Some(text) if allowed.contains(&text) => Ok(text.to_owned()),
        _ => invalid(path, &format!("one of {allowed:?}")),
    }
}

fn array<'a>(value: &'a Value, path: &str) -> Decoded<&'a Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => invalid(path, "an array"),
    }
}

fn trimmed_array(value: &Value, path: &str) -> Decoded<Vec<String>> {
    array(value, path)?
        .iter()
        .enumerate()
        .map(|(index, item)| trimmed(item, &format!("{path}[{index}]")))
        .collect()
}

/// `AuthMcpClientAccess`.
pub const ACCESS_LEVELS: &[&str] = &[
    "read-only",
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];

/// `PeerLinkCreateInput`.
#[derive(Debug, Clone)]
pub struct CreateInput {
    pub url: String,
    pub alternate_urls: Vec<String>,
    pub pairing_code: String,
    pub access: String,
    pub expected_environment_id: Option<String>,
    pub expected_label: Option<String>,
}

impl CreateInput {
    /// Every address the link may be made through, `url` first.
    pub fn urls(&self) -> Vec<String> {
        let mut urls = vec![self.url.clone()];
        urls.extend(self.alternate_urls.iter().cloned());
        urls
    }
}

pub fn create_input(payload: &Value) -> Decoded<CreateInput> {
    let map = object(payload, "")?;
    Ok(CreateInput {
        url: required(map, "", "url", trimmed)?,
        alternate_urls: optional(map, "", "alternateUrls", trimmed_array)?.unwrap_or_default(),
        pairing_code: required(map, "", "pairingCode", trimmed)?,
        access: required(map, "", "access", |value, path| {
            literal(value, path, ACCESS_LEVELS)
        })?,
        expected_environment_id: optional(map, "", "expectedEnvironmentId", trimmed)?,
        expected_label: optional(map, "", "expectedLabel", trimmed)?,
    })
}

/// `PeerLinkRemoveInput` and `PeerLinkClientPairingInput`, which share a shape.
pub fn environment_id(payload: &Value) -> Decoded<String> {
    required(object(payload, "")?, "", "environmentId", trimmed)
}

/// `PeerLinkLinkPairingInput`.
pub struct LinkPairingInput {
    pub environment_id: String,
    pub access: String,
}

pub fn link_pairing_input(payload: &Value) -> Decoded<LinkPairingInput> {
    let map = object(payload, "")?;
    Ok(LinkPairingInput {
        environment_id: required(map, "", "environmentId", trimmed)?,
        access: required(map, "", "access", |value, path| {
            literal(value, path, ACCESS_LEVELS)
        })?,
    })
}

/// `PeerLinkThreadInput`, with the extra field of each thread method.
pub struct ThreadInput {
    pub environment_id: String,
    pub thread_id: String,
    /// `threadHistoryPage`'s cursor, `threadItem`'s item id, or nothing.
    pub extra: Option<String>,
}

fn thread_input(payload: &Value, extra: Option<&str>) -> Decoded<ThreadInput> {
    let map = object(payload, "")?;
    let environment_id = required(map, "", "environmentId", trimmed)?;
    let thread_id = required(map, "", "threadId", trimmed)?;
    // Unused by the server; a client keys its cache on it.
    optional(map, "", "revision", string)?;
    Ok(ThreadInput {
        environment_id,
        thread_id,
        extra: match extra {
            None => None,
            Some(key) => Some(required(map, "", key, trimmed)?),
        },
    })
}

pub fn subscribe_thread(payload: &Value) -> Decoded<ThreadInput> {
    thread_input(payload, None)
}

pub fn thread_history_page(payload: &Value) -> Decoded<ThreadInput> {
    thread_input(payload, Some("cursor"))
}

pub fn thread_item(payload: &Value) -> Decoded<ThreadInput> {
    thread_input(payload, Some("itemId"))
}

/// One arm of `PeerLinkRequestAnswerInput`'s answer union.
#[derive(Debug, Clone)]
pub enum Answer {
    Link {
        environment_id: Option<String>,
        label: Option<String>,
        urls: Vec<String>,
        access: String,
        pairing_code: String,
    },
    UseExisting {
        environment_id: String,
    },
    Decline,
}

/// `PeerLinkRequestAnswerInput`.
pub struct AnswerInput {
    pub thread_id: String,
    pub turn_item_id: String,
    pub answer: Answer,
}

pub fn answer_input(payload: &Value) -> Decoded<AnswerInput> {
    let map = object(payload, "")?;
    let thread_id = required(map, "", "threadId", trimmed)?;
    let turn_item_id = required(map, "", "turnItemId", trimmed)?;
    let answer = required(map, "", "answer", |value, path| {
        let answer = object(value, path)?;
        let kind = required(answer, path, "type", |value, path| {
            literal(value, path, &["link", "use-existing", "decline"])
        })?;
        match kind.as_str() {
            "link" => {
                let urls = required(answer, path, "urls", trimmed_array)?;
                if urls.is_empty() {
                    return invalid(&at(path, "urls"), "at least one address");
                }
                Ok(Answer::Link {
                    environment_id: optional(answer, path, "environmentId", trimmed)?,
                    label: optional(answer, path, "label", trimmed)?,
                    urls,
                    access: required(answer, path, "access", |value, path| {
                        literal(value, path, ACCESS_LEVELS)
                    })?,
                    pairing_code: required(answer, path, "pairingCode", trimmed)?,
                })
            }
            "use-existing" => Ok(Answer::UseExisting {
                environment_id: required(answer, path, "environmentId", trimmed)?,
            }),
            _ => Ok(Answer::Decline),
        }
    })?;
    Ok(AnswerInput {
        thread_id,
        turn_item_id,
        answer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn create_input_trims_keeps_order_and_refuses_an_unknown_access() {
        let input = create_input(&json!({
            "url": " https://peer.ts.net ",
            "alternateUrls": ["https://peer-2.ts.net"],
            "pairingCode": " ABCDEFGH2345 ",
            "access": "full-access",
            "extra": true,
        }))
        .expect("the input decodes");
        assert_eq!(input.url, "https://peer.ts.net");
        assert_eq!(input.pairing_code, "ABCDEFGH2345");
        assert_eq!(
            input.urls(),
            vec!["https://peer.ts.net", "https://peer-2.ts.net"]
        );
        assert!(input.expected_environment_id.is_none());
        let refused = create_input(&json!({
            "url": "https://peer.ts.net",
            "pairingCode": "code",
            "access": "root",
        }))
        .expect_err("an unknown access is refused");
        assert!(refused.0.contains("access"), "{}", refused.0);
    }

    #[test]
    fn a_blank_id_and_a_null_option_are_refused() {
        assert!(environment_id(&json!({"environmentId": "  "})).is_err());
        assert!(environment_id(&json!({})).is_err());
        assert!(environment_id(&json!([])).is_err());
        assert!(
            create_input(&json!({
                "url": "https://peer.ts.net",
                "pairingCode": "code",
                "access": "auto",
                "expectedLabel": null,
            }))
            .is_err()
        );
    }

    #[test]
    fn an_answer_decodes_each_arm_and_needs_one_address_to_link() {
        let decline = answer_input(&json!({
            "threadId": "thread:1",
            "turnItemId": "turn-item:1",
            "answer": {"type": "decline"},
        }))
        .expect("a decline decodes");
        assert!(matches!(decline.answer, Answer::Decline));
        let linked = answer_input(&json!({
            "threadId": "thread:1",
            "turnItemId": "turn-item:1",
            "answer": {
                "type": "link",
                "urls": ["https://peer.ts.net"],
                "access": "read-only",
                "pairingCode": "code",
            },
        }))
        .expect("a link decodes");
        assert!(matches!(linked.answer, Answer::Link { .. }));
        assert!(
            answer_input(&json!({
                "threadId": "thread:1",
                "turnItemId": "turn-item:1",
                "answer": {"type": "link", "urls": [], "access": "auto", "pairingCode": "code"},
            }))
            .is_err()
        );
    }

    #[test]
    fn thread_methods_require_their_own_field() {
        assert!(
            subscribe_thread(&json!({"environmentId": "env:1", "threadId": "thread:1"})).is_ok()
        );
        assert!(
            thread_history_page(&json!({"environmentId": "env:1", "threadId": "thread:1"}))
                .is_err()
        );
        let item = thread_item(&json!({
            "environmentId": "env:1",
            "threadId": "thread:1",
            "itemId": "turn-item:1",
            "revision": "7",
        }))
        .expect("an item request decodes");
        assert_eq!(item.extra.as_deref(), Some("turn-item:1"));
        assert!(
            thread_item(&json!({
                "environmentId": "env:1",
                "threadId": "thread:1",
                "itemId": "turn-item:1",
                "revision": 7,
            }))
            .is_err()
        );
    }
}
