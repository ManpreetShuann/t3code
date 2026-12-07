//! Bounded private metadata DTOs. These values never name OS paths or
//! provider sessions, and do not represent the original project RPC.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::{Uuid, Variant, Version};

const MAX_PROJECTS: usize = 32;
const MAX_THREADS: usize = 256;
const MAX_COMMANDS: u64 = 4096;
const MAX_TITLE_BYTES: usize = 160;
pub const MAX_REQUEST_BYTES: usize = 1024;
pub const MAX_SNAPSHOT_BYTES: u64 = 128 * 1024;
pub const MAX_RECEIPT_BYTES: u64 = 256;
pub const API_PATH: &str = "/api/native-projects";
pub const DISPATCH_PATH: &str = "/api/native-projects/dispatch";
pub const SCOPE: &str = "native-projects:write";
pub const INVALID_SNAPSHOT: &str = "The server returned invalid native projects and threads.";
pub const INVALID_RECEIPT: &str = "The server returned an invalid native metadata receipt.";
const INVALID_ID: &str = "The native metadata command contains an invalid ID.";
const INVALID_TITLE: &str =
    "Use a title of 1–160 bytes without control or direction-override characters.";

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum Command {
    #[serde(rename = "project.create")]
    ProjectCreate {
        command_id: String,
        project_id: String,
        title: String,
    },
    #[serde(rename = "project.update")]
    ProjectUpdate {
        command_id: String,
        project_id: String,
        title: String,
    },
    #[serde(rename = "thread.create")]
    ThreadCreate {
        command_id: String,
        thread_id: String,
        project_id: String,
        title: String,
    },
    #[serde(rename = "thread.metadata.update")]
    ThreadUpdate {
        command_id: String,
        thread_id: String,
        title: String,
    },
    #[serde(rename = "thread.archive")]
    ThreadArchive {
        command_id: String,
        thread_id: String,
    },
    #[serde(rename = "thread.unarchive")]
    ThreadUnarchive {
        command_id: String,
        thread_id: String,
    },
}

impl Command {
    pub(crate) fn encoded(&self) -> Result<Vec<u8>, &'static str> {
        let (command, target, parent, title) = match self {
            Self::ProjectCreate {
                command_id,
                project_id,
                title,
            }
            | Self::ProjectUpdate {
                command_id,
                project_id,
                title,
            } => (command_id, project_id, None, Some(title)),
            Self::ThreadCreate {
                command_id,
                thread_id,
                project_id,
                title,
            } => (command_id, thread_id, Some(project_id), Some(title)),
            Self::ThreadUpdate {
                command_id,
                thread_id,
                title,
            } => (command_id, thread_id, None, Some(title)),
            Self::ThreadArchive {
                command_id,
                thread_id,
            }
            | Self::ThreadUnarchive {
                command_id,
                thread_id,
            } => (command_id, thread_id, None, None),
        };
        if !valid_id(command) || !valid_id(target) || parent.is_some_and(|id| !valid_id(id)) {
            return Err(INVALID_ID);
        }
        if let Some(title) = title {
            // Refuse an oversized original without copying it. This also keeps
            // the command UUID and payload invariant on a user-initiated retry.
            if title.len() > MAX_REQUEST_BYTES {
                return Err("The native metadata command is too large.");
            }
            validate_title(title)?;
        }
        serde_json::to_vec(self)
            .ok()
            .filter(|body| body.len() <= MAX_REQUEST_BYTES)
            .ok_or("The native metadata command is too large.")
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Project {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    #[serde(deserialize_with = "required_nullable_sequence")]
    pub archived_sequence: Option<u64>,
}

// A null is an explicit active thread. An omitted field may mean that the
// connected app is from another version and must not be treated as active.
fn required_nullable_sequence<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<u64>, D::Error> {
    Option::<u64>::deserialize(value)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub sequence: u64,
    pub projects: Vec<Project>,
    pub threads: Vec<Thread>,
}

impl Snapshot {
    pub(crate) fn checked(self) -> Result<Self, &'static str> {
        let rows = self.projects.len().saturating_add(self.threads.len());
        if self.projects.len() > MAX_PROJECTS
            || self.threads.len() > MAX_THREADS
            || self.sequence > MAX_COMMANDS
            || rows as u64 > self.sequence
            || (rows == 0) != (self.sequence == 0)
        {
            return Err(INVALID_SNAPSHOT);
        }
        let mut projects = HashSet::with_capacity(self.projects.len());
        for row in &self.projects {
            if !stored_row(&row.id, &row.title) || !projects.insert(row.id.as_str()) {
                return Err(INVALID_SNAPSHOT);
            }
        }
        let mut threads = HashSet::with_capacity(self.threads.len());
        for row in &self.threads {
            if !stored_row(&row.id, &row.title)
                || !projects.contains(row.project_id.as_str())
                || !threads.insert(row.id.as_str())
                || row
                    .archived_sequence
                    .is_some_and(|sequence| !(1..=self.sequence).contains(&sequence))
            {
                return Err(INVALID_SNAPSHOT);
            }
        }
        Ok(self)
    }

    /// Clipboard payload for an already selected, persisted thread. Callers
    /// must distinguish thread selection from project selection.
    pub(crate) fn clipboard_thread_id(&self, selected_thread_id: &str) -> Option<&str> {
        if !valid_id(selected_thread_id) || self.threads.len() > MAX_THREADS {
            return None;
        }
        let mut rows = self
            .threads
            .iter()
            .filter(|row| row.id == selected_thread_id);
        let row = rows.next()?;
        if rows.next().is_some() {
            return None;
        }
        Some(row.id.as_str())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub sequence: u64,
}

impl Receipt {
    pub(crate) fn checked(self) -> Result<Self, &'static str> {
        if (1..=MAX_COMMANDS).contains(&self.sequence) {
            Ok(self)
        } else {
            Err(INVALID_RECEIPT)
        }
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

fn stored_row(id: &str, title: &str) -> bool {
    valid_id(id) && validate_title(title) == Ok(title)
}

pub fn validate_title(raw: &str) -> Result<&str, &'static str> {
    if raw.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    }) {
        return Err(INVALID_TITLE);
    }
    let title = raw.trim();
    if title.is_empty() || title.len() > MAX_TITLE_BYTES {
        Err(INVALID_TITLE)
    } else {
        Ok(title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const PROJECT: &str = "3a70db81-4494-43ba-bfd1-af1682976261";
    const THREAD: &str = "3a70db81-4494-43ba-bfd1-af1682976262";
    const COMMAND: &str = "3a70db81-4494-43ba-bfd1-af1682976263";

    #[test]
    fn thread_clipboard_payload_uses_only_exact_unique_thread_identity() {
        let snapshot = serde_json::from_value::<Snapshot>(json!({
            "sequence":3,
            "projects":[{"id":PROJECT,"title":"Same title"}],
            "threads":[
                {"id":THREAD,"projectId":PROJECT,"title":"Same title","archivedSequence":null},
                {"id":COMMAND,"projectId":PROJECT,"title":"Same title","archivedSequence":3}
            ],
        }))
        .unwrap()
        .checked()
        .unwrap();
        assert_eq!(snapshot.clipboard_thread_id(THREAD), Some(THREAD));
        assert_eq!(snapshot.clipboard_thread_id(COMMAND), Some(COMMAND));
        for other in [
            PROJECT,
            "Same title",
            "",
            "3A70DB81-4494-43BA-BFD1-AF1682976262",
            "3a70db81-4494-43ba-bfd1-af1682976264",
        ] {
            assert_eq!(snapshot.clipboard_thread_id(other), None);
        }
        let mut ambiguous = snapshot.clone();
        ambiguous.threads.push(snapshot.threads[0].clone());
        assert_eq!(ambiguous.clipboard_thread_id(THREAD), None);
    }

    #[test]
    fn commands_preserve_the_private_wire_and_validate_before_network() {
        let command = Command::ThreadCreate {
            command_id: COMMAND.into(),
            thread_id: THREAD.into(),
            project_id: PROJECT.into(),
            title: " Emoji 🚀 ".into(),
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&command.encoded().unwrap()).unwrap(),
            json!({
                "type": "thread.create",
                "commandId": COMMAND,
                "threadId": THREAD,
                "projectId": PROJECT,
                "title": " Emoji 🚀 "
            })
        );
        let other = Command::ThreadUpdate {
            command_id: COMMAND.into(),
            thread_id: THREAD.into(),
            title: "Next".into(),
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&other.encoded().unwrap()).unwrap(),
            json!({"type":"thread.metadata.update","commandId":COMMAND,"threadId":THREAD,"title":"Next"})
        );
        for invalid in [
            "/etc/passwd",
            "3A70DB81-4494-43BA-BFD1-AF1682976261",
            "3a70db81-4494-13ba-bfd1-af1682976261",
        ] {
            let command = Command::ProjectCreate {
                project_id: invalid.into(),
                command_id: COMMAND.into(),
                title: "Valid".into(),
            };
            assert_eq!(command.encoded(), Err(INVALID_ID));
        }
        for title in [" ", "Read\nme", "\u{202e}Title", "\0", &"🚀".repeat(41)] {
            assert_eq!(validate_title(title), Err(INVALID_TITLE));
        }
        assert_eq!(validate_title(" Emoji 🚀 "), Ok("Emoji 🚀"));
    }

    #[test]
    fn archive_commands_have_no_title_or_other_fields_and_check_ids() {
        for (command, expected_type) in [
            (
                Command::ThreadArchive {
                    command_id: COMMAND.into(),
                    thread_id: THREAD.into(),
                },
                "thread.archive",
            ),
            (
                Command::ThreadUnarchive {
                    command_id: COMMAND.into(),
                    thread_id: THREAD.into(),
                },
                "thread.unarchive",
            ),
        ] {
            let wire = serde_json::from_slice::<Value>(&command.encoded().unwrap()).unwrap();
            assert_eq!(
                wire,
                json!({"type":expected_type,"commandId":COMMAND,"threadId":THREAD})
            );
        }
        assert_eq!(
            Command::ThreadArchive {
                command_id: COMMAND.into(),
                thread_id: "../wrong".into()
            }
            .encoded(),
            Err(INVALID_ID)
        );
        assert_eq!(
            Command::ThreadUnarchive {
                command_id: "/wrong".into(),
                thread_id: THREAD.into()
            }
            .encoded(),
            Err(INVALID_ID)
        );
    }

    #[test]
    fn archive_state_is_explicit_and_bounded_by_snapshot_sequence() {
        let mut wire = json!({
            "sequence": 9,
            "projects": [{"id": PROJECT, "title": "P"}],
            "threads": [{"id": THREAD, "projectId": PROJECT, "title":"T", "archivedSequence": 9}],
        });
        let decode = |wire: &Value| {
            serde_json::from_value::<Snapshot>(wire.clone())
                .unwrap()
                .checked()
        };
        assert_eq!(decode(&wire).unwrap().threads[0].archived_sequence, Some(9));
        wire["threads"][0]["archivedSequence"] = json!(null);
        assert_eq!(decode(&wire).unwrap().threads[0].archived_sequence, None);
        for value in [0, 10] {
            wire["threads"][0]["archivedSequence"] = json!(value);
            assert_eq!(decode(&wire), Err(INVALID_SNAPSHOT));
        }
        wire["threads"][0]
            .as_object_mut()
            .unwrap()
            .remove("archivedSequence");
        assert!(serde_json::from_value::<Snapshot>(wire).is_err());
    }

    #[test]
    fn snapshot_keeps_only_unique_metadata_with_a_present_parent() {
        let sample = json!({
            "sequence": 2,
            "projects": [{"id": PROJECT, "title": "P"}],
            "threads": [{"id": THREAD, "projectId": PROJECT, "title": "T", "archivedSequence": null}],
        });
        let snapshot = serde_json::from_value::<Snapshot>(sample.clone())
            .unwrap()
            .checked()
            .unwrap();
        assert_eq!(snapshot.threads[0].project_id, snapshot.projects[0].id);
        let mut orphan = sample.clone();
        orphan["threads"][0]["projectId"] = json!(COMMAND);
        let mut duplicate = sample.clone();
        let row = duplicate["projects"][0].clone();
        duplicate["projects"].as_array_mut().unwrap().push(row);
        duplicate["sequence"] = json!(3);
        let mut stale = sample.clone();
        stale["sequence"] = json!(1);
        let mut unclean = sample.clone();
        unclean["threads"][0]["title"] = json!(" T ");
        for malformed in [orphan, duplicate, stale, unclean] {
            assert_eq!(
                serde_json::from_value::<Snapshot>(malformed)
                    .unwrap()
                    .checked(),
                Err(INVALID_SNAPSHOT)
            );
        }
        let mut unexpected = sample;
        unexpected["projects"][0]["workspaceRoot"] = json!("/private");
        assert!(serde_json::from_value::<Snapshot>(unexpected).is_err());
        assert!(Receipt { sequence: 1 }.checked().is_ok());
        assert_eq!(Receipt { sequence: 0 }.checked(), Err(INVALID_RECEIPT));
        assert_eq!(Receipt { sequence: 4097 }.checked(), Err(INVALID_RECEIPT));
    }
}
