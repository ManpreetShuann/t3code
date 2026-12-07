//! Strict authenticated pin projection for the standalone native catalog.

use std::{collections::HashSet, fmt};

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use uuid::{Uuid, Variant, Version};

use super::{PreviewResult, Session, http_agent};
use crate::project_data::{
    INVALID_RECEIPT, MAX_RECEIPT_BYTES, MAX_REQUEST_BYTES, MAX_SNAPSHOT_BYTES, Receipt,
    validate_title,
};

const PATH: &str = "/api/native-projects/thread-pins";
const MAX_PINS: usize = 256;
const MAX_SEQUENCE: u64 = 4096;
const MAX_ORDER_KEY_BYTES: usize = 128;
const INVALID: &str = "The server returned invalid native thread pins.";
const UNCONFIRMED: &str = "Could not confirm the thread pin change. Refresh before retrying.";

#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ThreadPinCommand {
    #[serde(rename = "thread.pin")]
    Pin {
        command_id: String,
        thread_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        order_key: Option<String>,
    },
    #[serde(rename = "thread.unpin")]
    Unpin {
        command_id: String,
        thread_id: String,
    },
    #[serde(rename = "native.thread.pin.move")]
    Move {
        command_id: String,
        project_id: String,
        thread_id: String,
        neighbor_thread_id: String,
        expected_sequence: u64,
    },
}

impl fmt::Debug for ThreadPinCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ThreadPinCommand { .. }")
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ThreadPinSnapshot {
    pub sequence: u64,
    pub pins: Vec<ThreadPinRow>,
}

impl fmt::Debug for ThreadPinSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ThreadPinSnapshot { .. }")
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadPinRow {
    pub thread_id: String,
    pub pinned_at: String,
    #[serde(deserialize_with = "required_nullable_order_key")]
    pub order_key: Option<String>,
    pub archived: bool,
}

impl fmt::Debug for ThreadPinRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ThreadPinRow { .. }")
    }
}

fn required_nullable_order_key<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn valid_order_key(key: &str, exactly_normalized: bool) -> bool {
    key.len() <= MAX_ORDER_KEY_BYTES
        && validate_title(key).is_ok_and(|trimmed| !exactly_normalized || trimmed == key)
}

impl ThreadPinCommand {
    fn encoded(&self) -> PreviewResult<Vec<u8>> {
        let (command, thread, key) = match self {
            Self::Pin {
                command_id,
                thread_id,
                order_key,
            } => (command_id, thread_id, order_key.as_deref()),
            Self::Unpin {
                command_id,
                thread_id,
            } => (command_id, thread_id, None),
            Self::Move {
                command_id,
                project_id,
                thread_id,
                neighbor_thread_id,
                expected_sequence,
            } => {
                if !valid_uuid(project_id)
                    || !valid_uuid(neighbor_thread_id)
                    || neighbor_thread_id == thread_id
                    || !(1..MAX_SEQUENCE).contains(expected_sequence)
                {
                    return Err("The native thread pin move target is invalid.");
                }
                (command_id, thread_id, None)
            }
        };
        if !valid_uuid(command) || !valid_uuid(thread) {
            return Err("The native thread pin command contains an invalid ID.");
        }
        if key.is_some_and(|key| !valid_order_key(key, false)) {
            return Err("The native thread pin order key is invalid.");
        }
        serde_json::to_vec(self)
            .ok()
            .filter(|bytes| bytes.len() <= MAX_REQUEST_BYTES)
            .ok_or("The native thread pin command is too large.")
    }
}

impl ThreadPinSnapshot {
    fn checked(self) -> PreviewResult<Self> {
        if self.pins.len() > MAX_PINS
            || self.sequence > MAX_SEQUENCE
            || self.pins.len() as u64 > self.sequence
        {
            return Err(INVALID);
        }
        let mut seen = HashSet::with_capacity(self.pins.len());
        let mut saw_archived = false;
        for pin in &self.pins {
            if !valid_uuid(&pin.thread_id)
                || !seen.insert(pin.thread_id.as_str())
                || !valid_pinned_timestamp(&pin.pinned_at)
                || (saw_archived && !pin.archived)
                || pin
                    .order_key
                    .as_deref()
                    .is_some_and(|key| !valid_order_key(key, true))
            {
                return Err(INVALID);
            }
            saw_archived |= pin.archived;
        }
        Ok(self)
    }
}

fn number(bytes: &[u8]) -> Option<u16> {
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0u16, |number, byte| number * 10 + u16::from(byte - b'0')),
    )
}

// The server observes UTC milliseconds and emits canonical RFC3339 (Z).
// Validate dates and times without introducing a desktop date dependency.
fn valid_pinned_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !(20..=30).contains(&bytes.len())
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return false;
    }
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        number(&bytes[..4]),
        number(&bytes[5..7]),
        number(&bytes[8..10]),
        number(&bytes[11..13]),
        number(&bytes[14..16]),
        number(&bytes[17..19]),
    ) else {
        return false;
    };
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => return false,
    };
    if !(1..=days).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    match &bytes[19..] {
        [b'Z'] => true,
        [b'.', digits @ .., b'Z'] => {
            (1..=9).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit)
        }
        _ => false,
    }
}

fn read_json<T: DeserializeOwned>(
    mut response: ureq::http::Response<ureq::Body>,
    cap: u64,
    error: &'static str,
) -> PreviewResult<T> {
    if response.status().as_u16() != 200
        || !response
            .headers()
            .get("Content-Type")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(error);
    }
    response
        .body_mut()
        .with_config()
        .limit(cap)
        .read_json()
        .map_err(|_| error)
}

fn http_error(error: ureq::Error, writing: bool) -> &'static str {
    match error {
        ureq::Error::StatusCode(401 | 403) => "This session cannot access native thread pins.",
        ureq::Error::StatusCode(404) => {
            "Native thread pins or the selected thread are unavailable."
        }
        ureq::Error::StatusCode(409) if writing => {
            "The thread is archived or its pin command conflicts. Refresh before retrying."
        }
        ureq::Error::StatusCode(400 | 413) => "The server rejected the thread pin request.",
        _ if writing => UNCONFIRMED,
        _ => "Could not load native thread pins.",
    }
}

impl Session {
    pub fn project_thread_pins(&self) -> PreviewResult<ThreadPinSnapshot> {
        let origin = self.project_origin()?;
        let response = http_agent()
            .get(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| http_error(error, false))?;
        let pins: ThreadPinSnapshot = read_json(response, MAX_SNAPSHOT_BYTES, INVALID)?;
        pins.checked()
    }

    /// Issue the command once. Caller-managed retries use the same command
    /// UUID and payload; the server verifies idempotence with its receipts.
    pub fn dispatch_thread_pin(&self, command: &ThreadPinCommand) -> PreviewResult<Receipt> {
        let origin = self.project_origin()?;
        let body = command.encoded()?;
        let response = http_agent()
            .post(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .header("Content-Type", "application/json")
            .send(&body[..])
            .map_err(|error| http_error(error, true))?;
        let receipt: Receipt = read_json(response, MAX_RECEIPT_BYTES, INVALID_RECEIPT)?;
        receipt.checked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const THREAD: &str = "3a70db81-4494-43ba-bfd1-af1682976262";
    const COMMAND: &str = "3a70db81-4494-43ba-bfd1-af1682976263";

    #[test]
    fn command_wire_preserves_uuid_and_exact_optional_order_key() {
        let pin = |key| ThreadPinCommand::Pin {
            command_id: COMMAND.into(),
            thread_id: THREAD.into(),
            order_key: key,
        };
        let plain = pin(None);
        let ordered = pin(Some("  café-order  ".into()));
        let unpin = ThreadPinCommand::Unpin {
            command_id: COMMAND.into(),
            thread_id: THREAD.into(),
        };
        let body = |command: &ThreadPinCommand| {
            serde_json::from_slice::<Value>(&command.encoded().unwrap()).unwrap()
        };
        assert_eq!(
            body(&plain),
            json!({"type":"thread.pin","commandId":COMMAND,"threadId":THREAD})
        );
        assert_eq!(body(&ordered)["orderKey"], "  café-order  ");
        assert_eq!(
            body(&unpin),
            json!({"type":"thread.unpin","commandId":COMMAND,"threadId":THREAD})
        );
        assert!(pin(Some(" ".into())).encoded().is_err());
        assert!(pin(Some("a\u{2066}b".into())).encoded().is_err());
        assert!(pin(Some("é".repeat(65))).encoded().is_err());
        assert!(
            ThreadPinCommand::Unpin {
                command_id: COMMAND.into(),
                thread_id: "../not-a-thread".into(),
            }
            .encoded()
            .is_err()
        );
    }

    #[test]
    fn move_wire_requires_distinct_thread_ids_and_nonterminal_sequence() {
        const PROJECT: &str = "3a70db81-4494-43ba-bfd1-af1682976264";
        const NEIGHBOR: &str = "3a70db81-4494-43ba-bfd1-af1682976265";
        let command = |neighbor: &str, sequence| ThreadPinCommand::Move {
            command_id: COMMAND.into(),
            project_id: PROJECT.into(),
            thread_id: THREAD.into(),
            neighbor_thread_id: neighbor.into(),
            expected_sequence: sequence,
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&command(NEIGHBOR, 8).encoded().unwrap()).unwrap(),
            json!({"type":"native.thread.pin.move", "commandId":COMMAND, "projectId":PROJECT,
                   "threadId":THREAD, "neighborThreadId":NEIGHBOR, "expectedSequence":8}),
        );
        assert!(command(THREAD, 8).encoded().is_err());
        assert!(command(NEIGHBOR, 0).encoded().is_err());
        assert!(command(NEIGHBOR, MAX_SEQUENCE).encoded().is_err());
    }

    #[test]
    fn pin_snapshot_bounds_timestamp_and_dormant_archived_rows() {
        let active = json!({"threadId":THREAD,"pinnedAt":"2024-02-29T12:30:05.12Z","orderKey":null,"archived":false});
        let archived = json!({"threadId":COMMAND,"pinnedAt":"2026-12-06T00:25:10Z","orderKey":"other-item","archived":true});
        let read = |value| {
            serde_json::from_value::<ThreadPinSnapshot>(value)
                .map_err(|_| INVALID)
                .and_then(ThreadPinSnapshot::checked)
        };
        let valid = read(json!({"sequence":6,"pins":[active.clone(),archived.clone()]})).unwrap();
        assert!(valid.pins[1].archived);
        assert!(read(json!({"sequence":0,"pins":[]})).is_ok());
        assert!(read(json!({"sequence":0,"pins":[active.clone()]})).is_err());
        assert!(read(json!({"sequence":4097,"pins":[]})).is_err());
        assert!(read(json!({"sequence":3,"pins":[active.clone(),active.clone()]})).is_err());
        assert!(read(json!({"sequence":3,"pins":[archived,active.clone()]})).is_err());
        for date in [
            "2023-02-29T12:30:05Z",
            "2026-00-06T12:30:05Z",
            "2026-12-00T12:30:05Z",
            "2026-12-06T24:30:05Z",
            "2026-12-06T12:60:05Z",
            "2026-12-06T12:30:05.Z",
            "2026-12-06T12:30:05",
        ] {
            assert!(!valid_pinned_timestamp(date));
        }
        let mut missing_key = active.clone();
        missing_key.as_object_mut().unwrap().remove("orderKey");
        assert!(read(json!({"sequence":3,"pins":[missing_key]})).is_err());
        let mut invalid_key = active;
        invalid_key["orderKey"] = json!(" hidden ");
        assert!(read(json!({"sequence":3,"pins":[invalid_key]})).is_err());
    }
}
