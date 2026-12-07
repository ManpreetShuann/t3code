//! Strict client for the app-owned project pin metadata route.

use std::{collections::HashSet, fmt};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::{Uuid, Variant, Version};

use super::{PreviewResult, Session, http_agent};
use crate::project_data::{INVALID_RECEIPT, MAX_RECEIPT_BYTES, MAX_REQUEST_BYTES, Receipt};

const PATH: &str = "/api/native-projects/project-pins";
const MAX_PINS: usize = 32;
const MAX_SEQUENCE: u64 = 4096;
const MAX_PIN_SNAPSHOT_BYTES: u64 = 4096;
const INVALID: &str = "The server returned invalid native project pins.";
const UNAVAILABLE: &str = "Native project pins are unavailable in this session.";
const UNCONFIRMED: &str = "Could not confirm the project pin change. Refresh before retrying.";

#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ProjectPinCommand {
    #[serde(rename = "project.update")]
    Update {
        command_id: String,
        project_id: String,
        pinned: bool,
    },
}

impl fmt::Debug for ProjectPinCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProjectPinCommand { .. }")
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectPinSnapshot {
    pub sequence: u64,
    pub pins: Vec<ProjectPinRow>,
}

impl fmt::Debug for ProjectPinSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProjectPinSnapshot { .. }")
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectPinRow {
    pub project_id: String,
    pub pinned_at: String,
}

impl fmt::Debug for ProjectPinRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProjectPinRow { .. }")
    }
}

impl ProjectPinCommand {
    fn encoded(&self) -> PreviewResult<Vec<u8>> {
        let Self::Update {
            command_id,
            project_id,
            ..
        } = self;
        if !valid_uuid(command_id) || !valid_uuid(project_id) {
            return Err("The native project pin command contains an invalid ID.");
        }
        serde_json::to_vec(self)
            .ok()
            .filter(|body| body.len() <= MAX_REQUEST_BYTES)
            .ok_or("The native project pin command is too large.")
    }
}

impl ProjectPinSnapshot {
    fn checked(self) -> PreviewResult<Self> {
        if self.pins.len() > MAX_PINS
            || self.sequence > MAX_SEQUENCE
            || self.pins.len() as u64 > self.sequence
        {
            return Err(INVALID);
        }
        let mut seen = HashSet::with_capacity(self.pins.len());
        if self.pins.iter().any(|row| {
            !valid_uuid(&row.project_id)
                || !seen.insert(row.project_id.as_str())
                || !valid_timestamp(&row.pinned_at)
        }) {
            return Err(INVALID);
        }
        // Wall clocks can move backward; server order is durable pin sequence,
        // not the timestamp. Keep the exact response ordering.
        Ok(self)
    }
}

fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn number(bytes: &[u8]) -> Option<u16> {
    bytes.iter().try_fold(0, |number, &digit| {
        digit
            .is_ascii_digit()
            .then(|| number * 10 + u16::from(digit - b'0'))
    })
}

fn valid_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !(20..=24).contains(&bytes.len())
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
            (1..=3).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit)
        }
        _ => false,
    }
}

fn read_json<T: DeserializeOwned>(
    mut response: ureq::http::Response<ureq::Body>,
    cap: u64,
    error: &'static str,
) -> PreviewResult<T> {
    let headers = response.headers();
    let mut types = headers.get_all("Content-Type").iter();
    if response.status().as_u16() != 200
        || !types
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        || types.next().is_some()
    {
        return Err(error);
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(cap)
        .read_to_vec()
        .map_err(|_| error)?;
    serde_json::from_slice(&body).map_err(|_| error)
}

fn http_error(error: ureq::Error, writing: bool) -> &'static str {
    match error {
        ureq::Error::StatusCode(401 | 403) => "This session cannot access native project pins.",
        ureq::Error::StatusCode(404) => {
            "Native project pins or the selected project are unavailable."
        }
        ureq::Error::StatusCode(409) if writing => {
            "The project pin command conflicts. Refresh before retrying."
        }
        ureq::Error::StatusCode(400 | 413) => "The server rejected the project pin request.",
        _ if writing => UNCONFIRMED,
        _ => "Could not load native project pins.",
    }
}

impl Session {
    pub fn can_edit_project_pins(&self) -> bool {
        self.can_edit_projects() && !self.can_chat_projects()
    }

    fn project_pin_origin(&self) -> PreviewResult<String> {
        if !self.can_edit_project_pins() {
            return Err(UNAVAILABLE);
        }
        self.project_origin()
    }

    pub fn project_pins(&self) -> PreviewResult<ProjectPinSnapshot> {
        let origin = self.project_pin_origin()?;
        let response = http_agent()
            .get(format!("{origin}{PATH}"))
            .header("Origin", &origin)
            .header("Cookie", &self.cookie)
            .call()
            .map_err(|error| http_error(error, false))?;
        let pins: ProjectPinSnapshot = read_json(response, MAX_PIN_SNAPSHOT_BYTES, INVALID)?;
        pins.checked()
    }

    /// Send once; an explicit caller retry uses the identical UUID and body.
    pub fn dispatch_project_pin(&self, command: &ProjectPinCommand) -> PreviewResult<Receipt> {
        let origin = self.project_pin_origin()?;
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

    const PROJECT: &str = "3a70db81-4494-43ba-bfd1-af1682976262";
    const COMMAND: &str = "3a70db81-4494-43ba-bfd1-af1682976263";

    #[test]
    fn command_wire_has_only_the_narrow_project_update_fields() {
        for pinned in [true, false] {
            let command = ProjectPinCommand::Update {
                command_id: COMMAND.into(),
                project_id: PROJECT.into(),
                pinned,
            };
            let body = serde_json::from_slice::<Value>(&command.encoded().unwrap()).unwrap();
            assert_eq!(
                body,
                json!({
                    "type":"project.update",
                    "commandId":COMMAND,
                    "projectId":PROJECT,
                    "pinned":pinned
                })
            );
            assert_eq!(
                command.encoded().unwrap(),
                command.clone().encoded().unwrap()
            );
        }
        for (command_id, project_id) in [
            (COMMAND.to_uppercase(), PROJECT.into()),
            (
                COMMAND.into(),
                "3a70db81-4494-13ba-bfd1-af1682976262".into(),
            ),
            ("../project".into(), PROJECT.into()),
        ] {
            assert!(
                ProjectPinCommand::Update {
                    command_id,
                    project_id,
                    pinned: true,
                }
                .encoded()
                .is_err()
            );
        }
    }

    #[test]
    fn projection_keeps_server_order_and_rejects_ambiguous_rows() {
        let row = |id: &str, at: &str| json!({"projectId":id,"pinnedAt":at});
        let first = row(PROJECT, "2024-02-29T12:30:05.012Z");
        let second = row(COMMAND, "2026-12-06T00:25:10Z");
        let read = |value| {
            serde_json::from_value::<ProjectPinSnapshot>(value)
                .map_err(|_| INVALID)
                .and_then(ProjectPinSnapshot::checked)
        };
        let valid = read(json!({"sequence":9,"pins":[first.clone(),second.clone()]})).unwrap();
        assert_eq!(valid.pins[0].project_id, PROJECT);
        assert_eq!(valid.pins[1].project_id, COMMAND);
        assert!(read(json!({"sequence":0,"pins":[]})).is_ok());
        assert!(read(json!({"sequence":0,"pins":[first.clone()]})).is_err());
        assert!(read(json!({"sequence":4097,"pins":[]})).is_err());
        assert!(read(json!({"sequence":9,"pins":[first.clone(),first.clone()]})).is_err());
        assert!(read(json!({"sequence":9,"pins":[{"projectId":PROJECT}]})).is_err());
        assert!(
            read(
                json!({"sequence":9,"pins":[row(&PROJECT.to_uppercase(),"2026-01-01T00:00:00Z")]})
            )
            .is_err()
        );
        let mut unexpected = second;
        unexpected["orderKey"] = json!(null);
        assert!(read(json!({"sequence":9,"pins":[unexpected]})).is_err());
    }

    #[test]
    fn exactly_the_maximum_pin_rows_fit_in_the_bounded_http_snapshot() {
        let pins: Vec<_> = (0..=MAX_PINS)
            .map(|suffix| {
                // Canonical UUID variant/version with deterministic unique suffixes.
                let id = Uuid::from_u128((0x4000u128 << 64) | (0x8000u128 << 48) | suffix as u128);
                json!({"projectId":id.to_string(),"pinnedAt":"2026-12-07T09:01:04.123Z"})
            })
            .collect();
        let wire = serde_json::to_vec(&json!({"sequence":33,"pins":&pins[..MAX_PINS]})).unwrap();
        let response = ureq::http::Response::builder()
            .status(200)
            .header("Content-Type", "application/json")
            .body(ureq::Body::builder().data(wire))
            .unwrap();
        let projection: ProjectPinSnapshot =
            read_json(response, MAX_PIN_SNAPSHOT_BYTES, INVALID).unwrap();
        assert_eq!(projection.checked().unwrap().pins.len(), MAX_PINS);
        let overflow: ProjectPinSnapshot =
            serde_json::from_value(json!({"sequence":33,"pins":pins})).unwrap();
        assert_eq!(overflow.checked(), Err(INVALID));
        assert!(
            serde_json::from_str::<ProjectPinSnapshot>(r#"{"sequence":0,"sequence":1,"pins":[]}"#)
                .is_err()
        );
    }

    #[test]
    fn timestamps_are_real_utc_dates_at_millisecond_precision() {
        assert!(valid_timestamp("2024-02-29T12:30:05.1Z"));
        assert!(valid_timestamp("2000-02-29T00:00:00.023Z"));
        for invalid in [
            "2100-02-29T12:30:05Z",
            "2026-00-06T12:30:05Z",
            "2026-12-00T12:30:05Z",
            "2026-12-06T24:30:05Z",
            "2026-12-06T12:60:05Z",
            "2026-12-06T12:30:60Z",
            "2026-12-06T12:30:05.Z",
            "2026-12-06T12:30:05.0123Z",
            "2026-12-06T12:30:05+00:00",
        ] {
            assert!(!valid_timestamp(invalid), "{invalid}");
        }
    }

    #[test]
    fn decoding_requires_one_json_header_and_a_bounded_complete_body() {
        let response = |status, types: &[&str], body: String| {
            let mut builder = ureq::http::Response::builder().status(status);
            for mime in types {
                builder = builder.header("Content-Type", *mime);
            }
            builder.body(ureq::Body::builder().data(body)).unwrap()
        };
        let json = r#"{"sequence":1}"#;
        let decode = |status, types, body: String| {
            read_json::<Receipt>(
                response(status, types, body),
                MAX_RECEIPT_BYTES,
                INVALID_RECEIPT,
            )
            .and_then(Receipt::checked)
        };
        let content_type: &[&str] = &["application/json; charset=utf-8"];
        assert_eq!(
            decode(200u16, content_type, json.into()),
            Ok(Receipt { sequence: 1 })
        );
        assert!(decode(200u16, &[], json.into()).is_err());
        assert!(
            decode(
                200u16,
                &["application/json", "application/json"],
                json.into()
            )
            .is_err()
        );
        assert!(decode(201u16, content_type, json.into()).is_err());
        assert!(decode(200u16, content_type, format!("{json}{json}")).is_err());
        assert!(decode(200u16, content_type, format!("{json}{}", " ".repeat(256))).is_err());
        assert!(decode(200u16, content_type, r#"{"sequence":0}"#.into()).is_err());
    }

    #[test]
    fn guards_both_methods_before_network_use() {
        let mut session = Session {
            server: "127.0.0.1:1".parse().unwrap(),
            cookie: String::new(),
            writable: false,
            acp_drafts_writable: false,
            project_metadata_write: false,
            project_synthetic_chat: false,
            project_generated_composer: false,
            project_acp_drafts: false,
        };
        let command = ProjectPinCommand::Update {
            command_id: COMMAND.into(),
            project_id: PROJECT.into(),
            pinned: true,
        };
        assert_eq!(session.project_pins(), Err(UNAVAILABLE));
        session.project_metadata_write = true;
        session.project_synthetic_chat = true;
        assert_eq!(session.dispatch_project_pin(&command), Err(UNAVAILABLE));
        session.project_synthetic_chat = false;
        session.project_generated_composer = true;
        assert_eq!(session.project_pins(), Err(UNAVAILABLE));
        assert_eq!(session.dispatch_project_pin(&command), Err(UNAVAILABLE));
        session.project_generated_composer = false;
        assert!(session.can_edit_project_pins());
        session.server.set_port(0);
        assert!(session.project_pins().is_err());
    }
}
