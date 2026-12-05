//! Bounded wire data for the synthetic chat in an app-owned native thread.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::{Uuid, Variant, Version};

pub const SCOPE: &str = "native-projects:synthetic-chat";
pub const MAX_MESSAGE_BYTES: usize = 512;
pub const MAX_REPLY_BYTES: usize = 1024;
pub const MAX_PAGE_BYTES: u64 = 32 * 1024;
pub const MAX_TURN_BYTES: u64 = 4 * 1024;
const MAX_REQUEST_BYTES: usize = 2048;
const PAGE_ROWS: usize = 8;
pub(crate) const MAX_ORDINAL: u64 = 64;
pub const INVALID_HISTORY: &str = "The server returned invalid synthetic chat history.";
pub const INVALID_TURN: &str = "The server did not confirm this synthetic chat turn.";
const INVALID_TEXT: &str =
    "Use a message of 1–512 bytes without control characters other than a line break or tab.";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequest {
    pub command_id: String,
    pub text: String,
}

impl ChatRequest {
    pub(crate) fn encoded(&self) -> Result<Vec<u8>, &'static str> {
        if !valid_id(&self.command_id) {
            return Err("The synthetic chat command ID is invalid.");
        }
        validate_text(&self.text)?;
        serde_json::to_vec(self)
            .ok()
            .filter(|bytes| bytes.len() <= MAX_REQUEST_BYTES)
            .ok_or("The synthetic chat request is too large.")
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChatPage {
    pub turns: Vec<ChatTurn>,
    #[serde(deserialize_with = "required_nullable_cursor")]
    pub before: Option<u64>,
}

// An explicit null marks the beginning of history; a missing cursor may
// indicate an incompatible server and must not silently end the list.
fn required_nullable_cursor<'de, D: Deserializer<'de>>(value: D) -> Result<Option<u64>, D::Error> {
    Option::<u64>::deserialize(value)
}

impl ChatPage {
    pub(crate) fn checked(self, requested_before: Option<u64>) -> Result<Self, &'static str> {
        if self.turns.len() > PAGE_ROWS {
            return Err(INVALID_HISTORY);
        }
        let mut commands = HashSet::with_capacity(self.turns.len());
        let mut previous: Option<u64> = None;
        for turn in &self.turns {
            if !turn.valid()
                || requested_before.is_some_and(|before| turn.ordinal >= before)
                || previous.is_some_and(|ordinal| ordinal.checked_add(1) != Some(turn.ordinal))
                || !commands.insert(turn.command_id.as_str())
            {
                return Err(INVALID_HISTORY);
            }
            previous = Some(turn.ordinal);
        }
        match (self.turns.first().map(|row| row.ordinal), self.before) {
            (None | Some(1), None) => Ok(self),
            (Some(first), Some(before))
                if first > 1 && first == before && self.turns.len() == PAGE_ROWS =>
            {
                Ok(self)
            }
            _ => Err(INVALID_HISTORY),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatTurn {
    pub ordinal: u64,
    pub command_id: String,
    pub text: String,
    pub reply: String,
}

impl ChatTurn {
    fn valid(&self) -> bool {
        (1..=MAX_ORDINAL).contains(&self.ordinal)
            && valid_id(&self.command_id)
            && valid_message(&self.text, MAX_MESSAGE_BYTES)
            && valid_message(&self.reply, MAX_REPLY_BYTES)
    }

    pub(crate) fn checked(self, request: &ChatRequest) -> Result<Self, &'static str> {
        if self.valid() && self.command_id == request.command_id && self.text == request.text {
            Ok(self)
        } else {
            Err(INVALID_TURN)
        }
    }
}

pub(crate) fn thread_turns_path(thread_id: &str) -> Result<String, &'static str> {
    if valid_id(thread_id) {
        Ok(format!("/api/native-projects/threads/{thread_id}/turns"))
    } else {
        Err("The native thread ID is invalid.")
    }
}

fn valid_id(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn valid_message(value: &str, max_bytes: usize) -> bool {
    value.len() <= max_bytes
        && !value.trim().is_empty()
        && !value.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\t'))
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
}

pub fn validate_text(value: &str) -> Result<(), &'static str> {
    valid_message(value, MAX_MESSAGE_BYTES)
        .then_some(())
        .ok_or(INVALID_TEXT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const COMMAND: &str = "3a70db81-4494-43ba-bfd1-af1682976263";
    const THREAD: &str = "3a70db81-4494-43ba-bfd1-af1682976262";

    fn turn(ordinal: u64) -> ChatTurn {
        ChatTurn {
            ordinal,
            command_id: format!("3a70db81-4494-43ba-bfd1-{ordinal:012}"),
            text: "Line\n\t🚀 ".into(),
            reply: "Synthetic response.".into(),
        }
    }

    #[test]
    fn only_exact_thread_ids_become_paths_and_commands_use_exact_wire() {
        assert_eq!(
            thread_turns_path(THREAD).unwrap(),
            format!("/api/native-projects/threads/{THREAD}/turns")
        );
        for invalid in [
            "3A70DB81-4494-43BA-BFD1-AF1682976262",
            "3a70db81-4494-43ba-dfd1-af1682976262",
            "3a70db81-4494-13ba-bfd1-af1682976262",
            "/",
            "../other",
            "abc?before=1",
        ] {
            assert!(thread_turns_path(invalid).is_err());
        }
        let request = ChatRequest {
            command_id: COMMAND.into(),
            text: " One\n\ttwo🚀 ".into(),
        };
        let wire: Value = serde_json::from_slice(&request.encoded().unwrap()).unwrap();
        assert_eq!(
            wire,
            json!({"commandId": COMMAND, "text": " One\n\ttwo🚀 "})
        );
        for invalid in ["\t ", "x\0", "a\r\nb", "x\u{202e}y", &"x".repeat(513)] {
            assert_eq!(validate_text(invalid), Err(INVALID_TEXT));
        }
        assert!(validate_text(&"🚀".repeat(128)).is_ok());
    }

    #[test]
    fn pages_are_ordered_complete_and_bound_to_the_requested_cursor() {
        let latest = ChatPage {
            turns: (9..=16).map(turn).collect(),
            before: Some(9),
        };
        assert!(latest.clone().checked(None).is_ok());
        assert!(latest.clone().checked(Some(17)).is_ok());
        assert!(latest.clone().checked(Some(16)).is_err());
        assert!(
            ChatPage {
                before: Some(10),
                ..latest.clone()
            }
            .checked(None)
            .is_err()
        );
        assert!(
            ChatPage {
                before: None,
                ..latest.clone()
            }
            .checked(None)
            .is_err()
        );
        let mut duplicate = latest.clone();
        duplicate.turns[1].command_id = duplicate.turns[0].command_id.clone();
        assert!(duplicate.checked(None).is_err());
        let mut gap = latest;
        gap.turns.remove(1);
        assert!(gap.checked(None).is_err());
        assert!(
            ChatPage {
                turns: (1..=8).map(turn).collect(),
                before: None,
            }
            .checked(Some(9))
            .is_ok()
        );
        assert!(serde_json::from_value::<ChatPage>(json!({"turns":[]})).is_err());
        assert!(
            serde_json::from_value::<ChatPage>(json!({"turns":[],"before":null}))
                .unwrap()
                .checked(None)
                .is_ok()
        );
    }

    #[test]
    fn confirmations_cannot_apply_to_another_request() {
        let value = turn(1);
        let request = ChatRequest {
            text: value.text.clone(),
            command_id: value.command_id.clone(),
        };
        assert!(value.clone().checked(&request).is_ok());
        assert!(
            ChatTurn {
                command_id: COMMAND.into(),
                ..value.clone()
            }
            .checked(&request)
            .is_err()
        );
        assert!(
            ChatTurn {
                text: "different".into(),
                ..value.clone()
            }
            .checked(&request)
            .is_err()
        );
        assert!(
            ChatTurn {
                ordinal: MAX_ORDINAL + 1,
                ..value.clone()
            }
            .checked(&request)
            .is_err()
        );
        assert!(
            ChatTurn {
                reply: "x".repeat(1025),
                ..value
            }
            .checked(&request)
            .is_err()
        );
    }
}
