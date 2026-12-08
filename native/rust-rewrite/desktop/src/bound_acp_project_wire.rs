//! Strict decoder for the separately opted-in, exact-command bound ACP route.
//! This is not the fixture chat contract and neither outcome authorizes a resend.

use std::fmt;

use serde::{Deserialize, Deserializer};
use uuid::{Uuid, Variant, Version};

const INVALID: &str = "The server returned invalid bound ACP data.";
const MAX_BODY: usize = 8 * 1024;
const MAX_PROMPT: usize = 512;
const MAX_PREFIX: usize = 512;
const MAX_REPLY: usize = 1024;

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum BoundRun {
    Unknown,
    /// Durable or possibly dispatched, without a confirmed terminal result. Never replay.
    Unconfirmed,
    Running {
        prefix: String,
    },
    Stopping,
    Stopped,
    Completed(BoundTurn),
    /// A reply was persisted but cannot be presented. Terminal; never replay.
    CompletedUnavailable,
}

impl fmt::Debug for BoundRun {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Unconfirmed => "Unconfirmed",
            Self::Running { .. } => "Running",
            Self::Stopping => "Stopping",
            Self::Stopped => "Stopped",
            Self::Completed(_) => "Completed",
            Self::CompletedUnavailable => "CompletedUnavailable",
        })
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct BoundTurn {
    pub(crate) ordinal: u64,
    pub(crate) command_id: String,
    pub(crate) text: String,
    pub(crate) reply: String,
    pub(crate) completed_at: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Unknown,
    Unconfirmed,
    Running,
    Stopping,
    Stopped,
    Completed,
    CompletedUnavailable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunWire {
    phase: Phase,
    text: String,
    #[serde(deserialize_with = "required_turn")]
    turn: Option<BoundTurn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryWire {
    phase: Phase,
    turns: Vec<BoundTurn>,
    #[serde(rename = "before")]
    _before: (),
}

fn required_turn<'de, D: Deserializer<'de>>(value: D) -> Result<Option<BoundTurn>, D::Error> {
    Option::deserialize(value)
}

pub(crate) fn decode_bound_run(
    bytes: &[u8],
    command_id: &str,
    submitted: Option<&str>,
) -> Result<BoundRun, &'static str> {
    decode_bound_run_slot(bytes, command_id, submitted, 1)
}

pub(crate) fn decode_bound_run_slot(
    bytes: &[u8],
    command_id: &str,
    submitted: Option<&str>,
    ordinal: u64,
) -> Result<BoundRun, &'static str> {
    decode_bound_run_with_stop(bytes, command_id, submitted, ordinal, false)
}

pub(crate) fn decode_bound_run_with_stop(
    bytes: &[u8],
    command_id: &str,
    submitted: Option<&str>,
    ordinal: u64,
    allow_second_stop: bool,
) -> Result<BoundRun, &'static str> {
    check_slot(ordinal)?;
    check_read(bytes, command_id, submitted)?;
    let RunWire { phase, text, turn } = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    match (phase, turn) {
        (Phase::Completed, Some(turn)) if turn.reply == text => {
            completed(turn, command_id, submitted, ordinal)
        }
        (Phase::Running, None)
            if text.is_empty()
                || ((text.len() >= 48 || text.contains('\n'))
                    && valid_message(&text, MAX_PREFIX)) =>
        {
            Ok(BoundRun::Running { prefix: text })
        }
        (phase, None) if text.is_empty() => {
            read_only_phase(phase, ordinal == 1 || allow_second_stop)
        }
        _ => Err(INVALID),
    }
}

/// The bound endpoint is a single-command durable history check, not pagination.
pub(crate) fn decode_bound_history(
    bytes: &[u8],
    command_id: &str,
    submitted: Option<&str>,
) -> Result<BoundRun, &'static str> {
    decode_bound_history_slot(bytes, command_id, submitted, 1)
}

pub(crate) fn decode_bound_history_slot(
    bytes: &[u8],
    command_id: &str,
    submitted: Option<&str>,
    ordinal: u64,
) -> Result<BoundRun, &'static str> {
    decode_bound_history_with_stop(bytes, command_id, submitted, ordinal, false)
}

pub(crate) fn decode_bound_history_with_stop(
    bytes: &[u8],
    command_id: &str,
    submitted: Option<&str>,
    ordinal: u64,
    allow_second_stop: bool,
) -> Result<BoundRun, &'static str> {
    check_slot(ordinal)?;
    check_read(bytes, command_id, submitted)?;
    let HistoryWire {
        phase, mut turns, ..
    } = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    match (phase, turns.len()) {
        (Phase::Completed, 1) => {
            completed(turns.pop().ok_or(INVALID)?, command_id, submitted, ordinal)
        }
        (
            phase @ (Phase::Unknown
            | Phase::Unconfirmed
            | Phase::Stopped
            | Phase::CompletedUnavailable),
            0,
        ) => read_only_phase(phase, ordinal == 1 || allow_second_stop),
        _ => Err(INVALID),
    }
}

fn check_slot(ordinal: u64) -> Result<(), &'static str> {
    matches!(ordinal, 1 | 2).then_some(()).ok_or(INVALID)
}

fn read_only_phase(phase: Phase, stop_supported: bool) -> Result<BoundRun, &'static str> {
    match phase {
        Phase::Unknown => Ok(BoundRun::Unknown),
        Phase::Unconfirmed => Ok(BoundRun::Unconfirmed),
        Phase::Stopping if stop_supported => Ok(BoundRun::Stopping),
        Phase::Stopped if stop_supported => Ok(BoundRun::Stopped),
        Phase::CompletedUnavailable => Ok(BoundRun::CompletedUnavailable),
        Phase::Running | Phase::Completed | Phase::Stopping | Phase::Stopped => Err(INVALID),
    }
}

fn completed(
    turn: BoundTurn,
    command_id: &str,
    submitted: Option<&str>,
    ordinal: u64,
) -> Result<BoundRun, &'static str> {
    if turn.command_id != command_id
        || turn.ordinal != ordinal
        || !valid_message(&turn.text, MAX_PROMPT)
        || submitted.is_some_and(|text| turn.text != text)
        || !valid_message(&turn.reply, MAX_REPLY)
        || !canonical_timestamp(&turn.completed_at)
    {
        return Err(INVALID);
    }
    Ok(BoundRun::Completed(turn))
}

fn check_read(bytes: &[u8], command_id: &str, submitted: Option<&str>) -> Result<(), &'static str> {
    if bytes.len() > MAX_BODY
        || !canonical_id(command_id)
        || submitted.is_some_and(|value| !valid_message(value, MAX_PROMPT))
    {
        return Err(INVALID);
    }
    Ok(())
}

pub(crate) fn valid_command_id(value: &str) -> bool {
    canonical_id(value)
}

pub(crate) fn valid_prompt(value: &str) -> bool {
    let content = value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
    valid_message(value, MAX_PROMPT) && !content.is_empty() && !content.starts_with('/')
}

fn canonical_id(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn valid_message(value: &str, max: usize) -> bool {
    value.len() <= max
        && !value.trim().is_empty()
        && value.chars().all(|ch| {
            (!ch.is_control() || matches!(ch, '\n' | '\t'))
                && !matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn canonical_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !matches!(
        bytes,
        [
            _,
            _,
            _,
            _,
            b'-',
            _,
            _,
            b'-',
            _,
            _,
            b'T',
            _,
            _,
            b':',
            _,
            _,
            b':',
            _,
            _,
            b'.',
            _,
            _,
            _,
            b'Z'
        ]
    ) || !bytes
        .iter()
        .enumerate()
        .all(|(i, b)| matches!(i, 4 | 7 | 10 | 13 | 16 | 19 | 23) || b.is_ascii_digit())
    {
        return false;
    }
    let number = |start: usize, end: usize| {
        bytes[start..end]
            .iter()
            .fold(0_u32, |n, b| n * 10 + u32::from(*b - b'0'))
    };
    let year = number(0, 4);
    let last_day = match number(5, 7) {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    (1..=last_day).contains(&number(8, 10))
        && number(11, 13) < 24
        && number(14, 16) < 60
        && number(17, 19) < 60
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const COMMAND: &str = "417195bb-38c8-4659-8380-60f06db746a9";

    fn decode(value: Value) -> Result<BoundRun, &'static str> {
        decode_bound_run(&serde_json::to_vec(&value).unwrap(), COMMAND, Some("exact"))
    }

    #[test]
    fn preserves_ambiguous_and_persisted_but_unavailable_states() {
        for (phase, expected) in [
            ("unknown", BoundRun::Unknown),
            ("unconfirmed", BoundRun::Unconfirmed),
            ("completedUnavailable", BoundRun::CompletedUnavailable),
        ] {
            assert_eq!(
                decode(json!({"phase":phase,"text":"","turn":null})),
                Ok(expected.clone())
            );
            assert_eq!(
                decode_bound_history(
                    &serde_json::to_vec(&json!({"phase":phase,"turns":[],"before":null})).unwrap(),
                    COMMAND,
                    None
                ),
                Ok(expected)
            );
            assert!(decode(json!({"phase":phase,"text":"exposed","turn":null})).is_err());
            assert!(decode(json!({"phase":phase,"text":""})).is_err());
        }
        assert!(decode(json!({"phase":"failed","text":"","turn":null})).is_err());
        assert!(decode_bound_history(br#"{"phase":"unknown","turns":[]}"#, COMMAND, None).is_err());
        assert!(
            decode_bound_history(
                br#"{"phase":"unknown","turns":[],"before":1}"#,
                COMMAND,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn completes_only_the_exact_submitted_pair_and_never_adds_fixture_metadata() {
        let row = json!({
            "ordinal":1,"commandId":COMMAND,"text":"exact","reply":"done",
            "completedAt":"2028-02-29T12:00:00.001Z"
        });
        assert!(matches!(
            decode(json!({"phase":"completed","text":"done","turn":row})),
            Ok(BoundRun::Completed(_))
        ));
        for (key, value) in [
            ("text", json!("changed")),
            ("commandId", json!("417195bb-38c8-4659-8380-60f06db746a8")),
            ("ordinal", json!(2)),
            ("completedAt", json!("2027-02-29T12:00:00.001Z")),
            ("reply", json!("wrong")),
            ("profile", json!("current-new")),
        ] {
            let mut malformed = row.clone();
            malformed[key] = value;
            assert!(decode(json!({"phase":"completed","text":"done","turn":malformed})).is_err());
        }
        assert!(
            decode_bound_history(
                &serde_json::to_vec(
                    &json!({"phase":"completed","turns":[row.clone(),row],"before":null})
                )
                .unwrap(),
                COMMAND,
                None
            )
            .is_err()
        );
        assert!(matches!(
            decode(json!({"phase":"running","text":"line\nmore","turn":null})),
            Ok(BoundRun::Running { .. })
        ));
        assert!(decode(json!({"phase":"running","text":"short","turn":null})).is_err());
        assert!(decode(json!({"phase":"running","text":"line\n\u{202e}","turn":null})).is_err());
    }

    #[test]
    fn second_slot_requires_its_exact_command_ordinal_and_draft() {
        const SECOND: &str = "417195bb-38c8-4659-8380-60f06db746a8";
        let row = json!({
            "ordinal":2,"commandId":SECOND,"text":"second draft","reply":"done",
            "completedAt":"2028-02-29T12:00:00.001Z"
        });
        let status =
            serde_json::to_vec(&json!({"phase":"completed","text":"done","turn":row})).unwrap();
        let history =
            serde_json::to_vec(&json!({"phase":"completed","turns":[row],"before":null})).unwrap();
        for (decode_slot, bytes) in [
            (
                decode_bound_run_slot as fn(&[u8], &str, Option<&str>, u64) -> _,
                status.as_slice(),
            ),
            (decode_bound_history_slot, history.as_slice()),
        ] {
            assert!(matches!(
                decode_slot(bytes, SECOND, Some("second draft"), 2),
                Ok(BoundRun::Completed(turn)) if turn.ordinal == 2
            ));
            assert!(decode_slot(bytes, COMMAND, Some("second draft"), 2).is_err());
            assert!(decode_slot(bytes, SECOND, Some("Second draft"), 2).is_err());
            for invalid in [0, 1, 3] {
                assert!(decode_slot(bytes, SECOND, Some("second draft"), invalid).is_err());
            }
        }
        assert!(decode_bound_run(&status, SECOND, None).is_err());
        assert!(decode_bound_history(&history, SECOND, None).is_err());
        assert_eq!(
            decode_bound_run_slot(
                br#"{"phase":"completedUnavailable","text":"","turn":null}"#,
                SECOND,
                None,
                2
            ),
            Ok(BoundRun::CompletedUnavailable)
        );
        for phase in ["stopping", "stopped"] {
            let bytes = serde_json::to_vec(&json!({"phase":phase,"text":"","turn":null})).unwrap();
            assert!(decode_bound_run_slot(&bytes, SECOND, None, 2).is_err());
        }
    }
}
