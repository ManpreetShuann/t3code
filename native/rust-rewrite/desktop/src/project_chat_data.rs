//! Bounded wire data for the synthetic chat in an app-owned native thread.

use std::collections::HashSet;

use serde::{Deserialize, Deserializer, Serialize};
use uuid::{Uuid, Variant, Version};

pub const SCOPE: &str = "native-projects:synthetic-chat";
pub const MAX_MESSAGE_BYTES: usize = 512;
pub const MAX_REPLY_BYTES: usize = 1024;
pub const MAX_PAGE_BYTES: u64 = 32 * 1024;
pub(crate) const MAX_RUN_BYTES: u64 = 8 * 1024;
const MAX_REQUEST_BYTES: usize = 2048;
const PAGE_ROWS: usize = 8;
pub(crate) const MAX_ORDINAL: u64 = 64;
pub const INVALID_HISTORY: &str = "The server returned invalid synthetic chat history.";
pub(crate) const INVALID_RUN: &str = "The server returned an invalid synthetic run status.";
const INVALID_TEXT: &str =
    "Use a message of 1–512 bytes without control characters other than a line break or tab.";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectAcpProfile {
    #[default]
    CurrentNew,
    LegacyLoad,
    CurrentResume,
}

impl ProjectAcpProfile {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectAcpModel {
    #[default]
    Alternate,
    Baseline,
}

impl ProjectAcpModel {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectAcpMode {
    #[default]
    Selected,
    Standard,
}

impl ProjectAcpMode {
    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatRequest {
    pub command_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "ProjectAcpProfile::is_default")]
    pub profile: ProjectAcpProfile,
    #[serde(default, skip_serializing_if = "ProjectAcpModel::is_default")]
    pub model: ProjectAcpModel,
    #[serde(default, skip_serializing_if = "ProjectAcpMode::is_default")]
    pub mode: ProjectAcpMode,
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
        self.validate_page(requested_before)?;
        Ok(self)
    }

    fn validate_page(&self, requested_before: Option<u64>) -> Result<(), &'static str> {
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
            (None | Some(1), None) => Ok(()),
            (Some(first), Some(before))
                if first > 1 && first == before && self.turns.len() == PAGE_ROWS =>
            {
                Ok(())
            }
            _ => Err(INVALID_HISTORY),
        }
    }

    /// Verify an explicit cursor issued by the currently displayed history.
    /// A direct standalone read may return an empty page; an issued cursor
    /// promises the next older contiguous completed rows.
    pub(crate) fn check_prepend(
        &self,
        requested_before: u64,
        loaded: &[ChatTurn],
    ) -> Result<(), &'static str> {
        let total = self.turns.len().saturating_add(loaded.len());
        if !(2..=MAX_ORDINAL).contains(&requested_before)
            || total > MAX_ORDINAL as usize
            || loaded.first().map(|turn| turn.ordinal) != Some(requested_before)
            || self
                .turns
                .last()
                .and_then(|turn| turn.ordinal.checked_add(1))
                != Some(requested_before)
        {
            return Err(INVALID_HISTORY);
        }
        self.validate_page(Some(requested_before))?;
        let mut commands = HashSet::with_capacity(total);
        commands.extend(self.turns.iter().map(|turn| turn.command_id.as_str()));
        let mut previous = requested_before - 1;
        for turn in loaded {
            if !turn.valid()
                || previous.checked_add(1) != Some(turn.ordinal)
                || !commands.insert(turn.command_id.as_str())
            {
                return Err(INVALID_HISTORY);
            }
            previous = turn.ordinal;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatTurn {
    pub ordinal: u64,
    pub command_id: String,
    pub text: String,
    pub reply: String,
    #[serde(default, skip_serializing_if = "ProjectAcpProfile::is_default")]
    pub profile: ProjectAcpProfile,
    #[serde(default, skip_serializing_if = "ProjectAcpModel::is_default")]
    pub model: ProjectAcpModel,
    #[serde(default, skip_serializing_if = "ProjectAcpMode::is_default")]
    pub mode: ProjectAcpMode,
}

impl ChatTurn {
    fn valid(&self) -> bool {
        (1..=MAX_ORDINAL).contains(&self.ordinal)
            && valid_id(&self.command_id)
            && valid_message(&self.text, MAX_MESSAGE_BYTES)
            && valid_message(&self.reply, MAX_REPLY_BYTES)
    }

    pub fn matches_submission(&self, submitted: &ChatRequest) -> bool {
        self.valid()
            && self.command_id == submitted.command_id
            && self.text == submitted.text
            && self.profile == submitted.profile
            && self.model == submitted.model
            && self.mode == submitted.mode
    }
}

/// Check only completed rows freshly read from the exact active thread.
pub(crate) fn completion_in_loaded_history(turns: &[ChatTurn], request: &ChatRequest) -> bool {
    if turns.len() > MAX_ORDINAL as usize {
        return false;
    }
    let mut commands = HashSet::with_capacity(turns.len());
    let mut confirmed = false;
    for turn in turns {
        if !turn.valid() || !commands.insert(turn.command_id.as_str()) {
            return false;
        }
        if turn.command_id == request.command_id {
            if !turn.matches_submission(request) {
                return false;
            }
            confirmed = true;
        }
    }
    confirmed
}

pub(crate) fn thread_turns_path(thread_id: &str) -> Result<String, &'static str> {
    if valid_id(thread_id) {
        Ok(format!("/api/native-projects/threads/{thread_id}/turns"))
    } else {
        Err("The native thread ID is invalid.")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum RunPhase {
    Running,
    Stopping,
    Committing,
    Completed,
    Stopped,
    Failed,
}

pub const PERMISSION_LABEL: &str = "Show a generated preview message";
const INVALID_PERMISSION: &str = "The synthetic permission challenge is invalid.";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PermissionPrompt {
    pub challenge: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    Deny,
}

impl PermissionDecision {
    pub(crate) fn encoded(self, challenge: &str) -> Result<Vec<u8>, &'static str> {
        if !valid_id(challenge) {
            return Err(INVALID_PERMISSION);
        }
        #[derive(Serialize)]
        struct Decision<'a> {
            challenge: &'a str,
            decision: PermissionDecision,
        }
        serde_json::to_vec(&Decision {
            challenge,
            decision: self,
        })
        .map_err(|_| INVALID_PERMISSION)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PlanStepStatus {
    Pending,
    Running,
    Completed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlanStep {
    pub(crate) text: String,
    pub(crate) status: PlanStepStatus,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunPlan {
    pub(crate) revision: u64,
    pub(crate) steps: Vec<PlanStep>,
}

impl RunPlan {
    fn valid(&self) -> bool {
        self.revision > 0
            && (1..=8).contains(&self.steps.len())
            && self.steps.iter().all(|step| {
                valid_message(&step.text, 256)
                    && step.text.trim() == step.text
                    && !step.text.chars().any(char::is_control)
            })
            && self.steps.iter().map(|step| step.text.len()).sum::<usize>() <= 1024
    }
}

fn optional_plan<'de, D: Deserializer<'de>>(value: D) -> Result<Option<RunPlan>, D::Error> {
    RunPlan::deserialize(value).map(Some)
}

fn present_acknowledgement<'de, D: Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    if bool::deserialize(value)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom(
            "expected a positive preview acknowledgement",
        ))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RunSnapshot {
    pub phase: RunPhase,
    pub text: String,
    #[serde(deserialize_with = "required_nullable_turn")]
    pub turn: Option<ChatTurn>,
    #[serde(default)]
    pub permission: Option<PermissionPrompt>,
    #[serde(default, deserialize_with = "optional_plan")]
    pub(crate) plan: Option<RunPlan>,
    /// Volatile exact-turn observation, not proof of a saved or completed reply.
    #[serde(
        rename = "providerAcknowledged",
        default,
        deserialize_with = "present_acknowledgement"
    )]
    pub(crate) provider_acknowledged: bool,
}

fn required_nullable_turn<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<ChatTurn>, D::Error> {
    Option::<ChatTurn>::deserialize(value)
}

impl RunSnapshot {
    pub(crate) fn checked(
        self,
        command_id: &str,
        submitted: Option<&ChatRequest>,
    ) -> Result<Self, &'static str> {
        if !valid_id(command_id) || !valid_literal(&self.text, MAX_REPLY_BYTES) {
            return Err(INVALID_RUN);
        }
        // A stopped or failed run has no authoritative assistant message.
        if matches!(self.phase, RunPhase::Stopped | RunPhase::Failed) && !self.text.is_empty() {
            return Err(INVALID_RUN);
        }
        if self.permission.as_ref().is_some_and(|prompt| {
            self.phase != RunPhase::Running
                || !valid_id(&prompt.challenge)
                || prompt.label != PERMISSION_LABEL
        }) {
            return Err(INVALID_RUN);
        }
        if self.plan.as_ref().is_some_and(|plan| {
            self.phase != RunPhase::Running || self.permission.is_some() || !plan.valid()
        }) {
            return Err(INVALID_RUN);
        }
        if self.provider_acknowledged
            && (self.phase != RunPhase::Running || self.permission.is_some())
        {
            return Err(INVALID_RUN);
        }
        match (&self.phase, &self.turn) {
            (RunPhase::Completed, Some(turn))
                if turn.valid()
                    && turn.command_id == command_id
                    && turn.reply == self.text
                    && submitted.is_none_or(|request| turn.matches_submission(request)) =>
            {
                Ok(self)
            }
            (RunPhase::Completed, _) | (_, Some(_)) => Err(INVALID_RUN),
            (_, None) => Ok(self),
        }
    }
}

pub(crate) fn thread_runs_path(thread_id: &str) -> Result<String, &'static str> {
    if valid_id(thread_id) {
        Ok(format!("/api/native-projects/threads/{thread_id}/runs"))
    } else {
        Err("The native thread ID is invalid.")
    }
}

pub(crate) fn run_path(
    thread_id: &str,
    command_id: &str,
    stop: bool,
) -> Result<String, &'static str> {
    let collection = thread_runs_path(thread_id)?;
    if !valid_id(command_id) {
        return Err("The synthetic chat command ID is invalid.");
    }
    let suffix = if stop { "/stop" } else { "" };
    Ok(format!("{collection}/{command_id}{suffix}"))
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
    !value.trim().is_empty() && valid_literal(value, max_bytes)
}

fn valid_literal(value: &str, max_bytes: usize) -> bool {
    value.len() <= max_bytes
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

    #[test]
    fn loaded_history_confirms_only_the_exact_unambiguous_submission() {
        let mut saved = turn(2);
        saved.profile = ProjectAcpProfile::CurrentResume;
        saved.model = ProjectAcpModel::Baseline;
        saved.mode = ProjectAcpMode::Standard;
        let request = ChatRequest {
            command_id: saved.command_id.clone(),
            text: saved.text.clone(),
            profile: saved.profile,
            model: saved.model,
            mode: saved.mode,
        };
        let before = turn(1);
        assert!(completion_in_loaded_history(
            &[before.clone(), saved.clone()],
            &request
        ));
        assert!(!completion_in_loaded_history(&[], &request));
        assert!(!completion_in_loaded_history(
            std::slice::from_ref(&before),
            &request
        ));
        for mismatch in [
            ChatRequest {
                command_id: before.command_id.clone(),
                ..request.clone()
            },
            ChatRequest {
                text: request.text.trim_end().to_owned(),
                ..request.clone()
            },
            ChatRequest {
                profile: ProjectAcpProfile::LegacyLoad,
                ..request.clone()
            },
            ChatRequest {
                model: ProjectAcpModel::Alternate,
                ..request.clone()
            },
            ChatRequest {
                mode: ProjectAcpMode::Selected,
                ..request.clone()
            },
        ] {
            assert!(!completion_in_loaded_history(
                std::slice::from_ref(&saved),
                &mismatch
            ));
        }
        let identical_duplicate = ChatTurn {
            ordinal: 3,
            ..saved.clone()
        };
        let contradictory_duplicate = ChatTurn {
            ordinal: 3,
            text: "contradiction".into(),
            ..saved.clone()
        };
        let unrelated_duplicate = ChatTurn {
            ordinal: 3,
            ..before.clone()
        };
        for turns in [
            vec![saved.clone(), identical_duplicate],
            vec![saved.clone(), contradictory_duplicate],
            vec![before, saved.clone(), unrelated_duplicate],
        ] {
            assert!(!completion_in_loaded_history(&turns, &request));
        }
        let malformed = ChatTurn {
            reply: " ".into(),
            ..saved
        };
        assert!(!completion_in_loaded_history(&[malformed], &request));
    }

    #[test]
    fn prepend_requires_an_adjacent_page_with_unique_committed_identities() {
        let loaded: Vec<_> = (9..=16).map(turn).collect();
        let first = ChatPage {
            turns: (1..=8).map(turn).collect(),
            before: None,
        };
        assert_eq!(first.check_prepend(9, &loaded), Ok(()));
        let middle = ChatPage {
            turns: loaded.clone(),
            before: Some(9),
        };
        let newest: Vec<_> = (17..=24).map(turn).collect();
        assert_eq!(middle.check_prepend(17, &newest), Ok(()));
        assert_eq!(first.check_prepend(8, &loaded), Err(INVALID_HISTORY));
        assert_eq!(first.check_prepend(9, &[]), Err(INVALID_HISTORY));
        let empty = ChatPage {
            turns: Vec::new(),
            before: None,
        };
        assert!(empty.clone().checked(Some(9)).is_ok());
        assert_eq!(empty.check_prepend(9, &loaded), Err(INVALID_HISTORY));
        let mut gap = first.clone();
        gap.turns.pop();
        assert!(gap.clone().checked(Some(9)).is_ok());
        assert_eq!(gap.check_prepend(9, &loaded), Err(INVALID_HISTORY));
        let mut repeated = first.clone();
        repeated.turns[3].command_id = loaded[6].command_id.clone();
        assert!(repeated.clone().checked(Some(9)).is_ok());
        assert_eq!(repeated.check_prepend(9, &loaded), Err(INVALID_HISTORY));
        let mut corrupted = loaded.clone();
        corrupted[3].ordinal += 1;
        assert_eq!(first.check_prepend(9, &corrupted), Err(INVALID_HISTORY));
        let too_many = vec![turn(9); MAX_ORDINAL as usize];
        assert_eq!(first.check_prepend(9, &too_many), Err(INVALID_HISTORY));
    }

    #[test]
    fn running_plans_are_strict_bounded_and_optional() {
        let base = json!({"phase": "running", "text": "", "turn": null});
        let check = |plan: Value, phase: &str| {
            let mut wire = base.clone();
            wire["phase"] = json!(phase);
            wire["plan"] = plan;
            serde_json::from_value::<RunSnapshot>(wire)
                .map_err(|_| INVALID_RUN)
                .and_then(|snapshot| snapshot.checked(COMMAND, None))
        };
        let step = json!({"text": "Verify 📋", "status": "running"});
        let accepted = json!({"revision": 1, "steps": [step.clone()]});
        assert!(check(accepted.clone(), "running").unwrap().plan.is_some());
        let mut conflicting = base.clone();
        conflicting["plan"] = accepted.clone();
        conflicting["permission"] = json!({"challenge": COMMAND, "label": PERMISSION_LABEL});
        assert!(
            serde_json::from_value::<RunSnapshot>(conflicting)
                .unwrap()
                .checked(COMMAND, None)
                .is_err()
        );
        for phase in ["stopping", "committing", "stopped", "failed"] {
            assert!(check(accepted.clone(), phase).is_err());
        }
        for plan in [
            Value::Null,
            json!({"revision": 0, "steps": [step.clone()]}),
            json!({"revision": 1, "steps": []}),
            json!({"revision": 1, "steps": vec![step.clone(); 9]}),
            json!({"revision": 1, "steps": [{"text": "😃".repeat(65), "status": "pending"}]}),
            json!({"revision": 1, "steps": vec![json!({"text": "x".repeat(256), "status": "completed"}); 5]}),
            json!({"revision": 1, "steps": [{"text": " x", "status": "running"}]}),
            json!({"revision": 1, "steps": [{"text": "x ", "status": "running"}]}),
            json!({"revision": 1, "steps": [{"text": "x\ny", "status": "running"}]}),
            json!({"revision": 1, "steps": [{"text": "x\ty", "status": "running"}]}),
            json!({"revision": 1, "steps": [{"text": "", "status": "running"}]}),
            json!({"revision": 1, "steps": [{"text": "hidden\u{202e}", "status": "pending"}]}),
            json!({"revision": 1, "steps": [{"text": "x", "status": "inProgress"}]}),
            json!({"revision": 1, "steps": [{"text": "x", "status": "pending", "uri": "file:/no"}]}),
            json!({"revision": 1, "steps": [step], "hidden": true}),
        ] {
            assert!(check(plan, "running").is_err());
        }
        assert!(
            serde_json::from_value::<RunSnapshot>(base)
                .unwrap()
                .checked(COMMAND, None)
                .unwrap()
                .plan
                .is_none()
        );
    }

    #[test]
    fn wire_preview_acknowledgement_is_optional_and_running_only() {
        let check = |wire: Value| {
            serde_json::from_value::<RunSnapshot>(wire)
                .map_err(|_| INVALID_RUN)
                .and_then(|snapshot| snapshot.checked(COMMAND, None))
        };
        let mut wire = json!({"phase":"running","text":"partial","turn":null});
        assert!(!check(wire.clone()).unwrap().provider_acknowledged);
        for invalid in [Value::Null, json!(false), json!("true"), json!(1)] {
            wire["providerAcknowledged"] = invalid;
            assert_eq!(check(wire.clone()), Err(INVALID_RUN));
        }
        wire["providerAcknowledged"] = json!(true);
        assert!(check(wire.clone()).unwrap().provider_acknowledged);
        wire["permission"] = json!({"challenge": COMMAND, "label": PERMISSION_LABEL});
        assert_eq!(check(wire), Err(INVALID_RUN));
        for phase in ["stopping", "committing", "failed", "stopped"] {
            assert_eq!(
                check(json!({"phase":phase,"text":"","turn":null,"providerAcknowledged":true})),
                Err(INVALID_RUN)
            );
        }
        let mut saved = turn(1);
        saved.command_id = COMMAND.into();
        let mut terminal = json!({"phase":"completed","text":saved.reply.clone(),"turn":saved});
        assert!(check(terminal.clone()).is_ok());
        terminal["providerAcknowledged"] = json!(true);
        assert_eq!(check(terminal), Err(INVALID_RUN));
    }

    const COMMAND: &str = "3a70db81-4494-43ba-bfd1-af1682976263";
    const THREAD: &str = "3a70db81-4494-43ba-bfd1-af1682976262";

    fn turn(ordinal: u64) -> ChatTurn {
        ChatTurn {
            ordinal,
            command_id: format!("3a70db81-4494-43ba-bfd1-{ordinal:012}"),
            text: "Line\n\t🚀 ".into(),
            reply: "Synthetic response.".into(),
            profile: ProjectAcpProfile::default(),
            model: ProjectAcpModel::default(),
            mode: ProjectAcpMode::default(),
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
            profile: ProjectAcpProfile::default(),
            model: ProjectAcpModel::default(),
            mode: ProjectAcpMode::default(),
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
    fn project_acp_choices_keep_the_legacy_default_wire_and_reject_wrong_shapes() {
        let old = json!({"commandId": COMMAND, "text": "sample"});
        let request: ChatRequest = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(request.profile, ProjectAcpProfile::CurrentNew);
        assert_eq!(request.model, ProjectAcpModel::Alternate);
        assert_eq!(request.mode, ProjectAcpMode::Selected);
        assert_eq!(
            serde_json::from_slice::<Value>(&request.encoded().unwrap()).unwrap(),
            old
        );
        let requested = ChatRequest {
            profile: ProjectAcpProfile::LegacyLoad,
            model: ProjectAcpModel::Baseline,
            ..request.clone()
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&requested.encoded().unwrap()).unwrap(),
            json!({"commandId": COMMAND, "text": "sample", "profile": "legacy-load", "model": "baseline"})
        );
        let old_turn = json!({
            "ordinal":1,"commandId":COMMAND,"text":"sample","reply":"synthetic"
        });
        let turn: ChatTurn = serde_json::from_value(old_turn.clone()).unwrap();
        assert!(turn.matches_submission(&request));
        assert!(!turn.matches_submission(&requested));
        assert_eq!(serde_json::to_value(&turn).unwrap(), old_turn);
        let newer = json!({
            "ordinal":1,"commandId":COMMAND,"text":"sample","reply":"synthetic",
            "profile":"current-resume","model":"baseline"
        });
        let turn = serde_json::from_value::<ChatTurn>(newer.clone()).unwrap();
        assert_eq!(turn.profile, ProjectAcpProfile::CurrentResume);
        assert_eq!(turn.model, ProjectAcpModel::Baseline);
        assert_eq!(serde_json::to_value(&turn).unwrap(), newer);
        assert!(
            serde_json::from_value::<ChatRequest>(json!({
                "commandId": COMMAND, "text": "sample", "profile": "custom"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<ChatTurn>(json!({
                "ordinal":1,"commandId":COMMAND,"text":"sample","reply":"synthetic","config":{}
            }))
            .is_err()
        );
    }

    #[test]
    fn alternate_mode_is_explicit_and_binds_the_exact_receipt() {
        let request: ChatRequest = serde_json::from_value(json!({
            "commandId": COMMAND, "text": "sample", "mode": "standard"
        }))
        .unwrap();
        assert_eq!(request.mode, ProjectAcpMode::Standard);
        assert_eq!(
            serde_json::from_slice::<Value>(&request.encoded().unwrap()).unwrap()["mode"],
            "standard",
        );
        let mut receipt = json!({
            "ordinal":1, "commandId":COMMAND, "text":"sample", "reply":"synthetic"
        });
        let old: ChatTurn = serde_json::from_value(receipt.clone()).unwrap();
        assert!(!old.matches_submission(&request));
        receipt["mode"] = json!("standard");
        let exact: ChatTurn = serde_json::from_value(receipt.clone()).unwrap();
        assert!(exact.matches_submission(&request));
        assert_eq!(serde_json::to_value(exact).unwrap(), receipt);
        receipt["mode"] = json!("custom");
        assert!(serde_json::from_value::<ChatTurn>(receipt).is_err());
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
    fn fixture_permission_wire_is_exact_and_scoped_to_running() {
        let prompt = json!({"challenge": COMMAND, "label": PERMISSION_LABEL});
        for phase in ["running", "stopping", "committing", "stopped", "failed"] {
            let wire = json!({"phase":phase,"text":"","turn":null,"permission":prompt});
            let snapshot = serde_json::from_value::<RunSnapshot>(wire).unwrap();
            assert_eq!(snapshot.checked(COMMAND, None).is_ok(), phase == "running");
        }
        for prompt in [
            json!({"challenge": "malformed", "label": PERMISSION_LABEL}),
            json!({"challenge": COMMAND, "label": "Open private files"}),
        ] {
            let wire = json!({"phase":"running","text":"","turn":null,"permission":prompt});
            let snapshot = serde_json::from_value::<RunSnapshot>(wire).unwrap();
            assert_eq!(snapshot.checked(COMMAND, None), Err(INVALID_RUN));
        }
        let extra = json!({"phase":"running","text":"","turn":null,"permission":{
            "challenge": COMMAND, "label": PERMISSION_LABEL, "rawInput":"/file"
        }});
        assert!(serde_json::from_value::<RunSnapshot>(extra).is_err());
        for (decision, value) in [
            (PermissionDecision::AllowOnce, "allow_once"),
            (PermissionDecision::Deny, "deny"),
        ] {
            let body = decision.encoded(COMMAND).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"challenge": COMMAND, "decision": value})
            );
            assert!(decision.encoded("../other").is_err());
        }
    }

    #[test]
    fn run_paths_accept_only_canonical_ids() {
        assert_eq!(
            thread_runs_path(THREAD).unwrap(),
            format!("/api/native-projects/threads/{THREAD}/runs")
        );
        assert_eq!(
            run_path(THREAD, COMMAND, false).unwrap(),
            format!("/api/native-projects/threads/{THREAD}/runs/{COMMAND}")
        );
        assert_eq!(
            run_path(THREAD, COMMAND, true).unwrap(),
            format!("/api/native-projects/threads/{THREAD}/runs/{COMMAND}/stop")
        );
        assert!(run_path(THREAD, "../wrong", true).is_err());
        assert!(run_path("wrong?x=1", COMMAND, false).is_err());
    }

    #[test]
    fn run_status_requires_exact_fields_phase_and_matching_terminal_commit() {
        let row = turn(10);
        let mut value = json!({
            "phase":"completed","text": row.reply,
            "turn": {
                "ordinal": row.ordinal, "commandId": row.command_id,
                "text": row.text, "reply": row.reply
            }
        });
        let snapshot = serde_json::from_value::<RunSnapshot>(value.clone()).unwrap();
        assert_eq!(snapshot.phase, RunPhase::Completed);
        let request = ChatRequest {
            command_id: row.command_id.clone(),
            text: row.text.clone(),
            profile: row.profile,
            model: row.model,
            mode: row.mode,
        };
        assert!(
            snapshot
                .clone()
                .checked(&row.command_id, Some(&request))
                .is_ok()
        );
        for mismatch in [
            ChatRequest {
                text: "not my submission".into(),
                ..request.clone()
            },
            ChatRequest {
                profile: ProjectAcpProfile::CurrentResume,
                ..request.clone()
            },
            ChatRequest {
                model: ProjectAcpModel::Baseline,
                ..request.clone()
            },
            ChatRequest {
                mode: ProjectAcpMode::Standard,
                ..request
            },
        ] {
            assert!(
                snapshot
                    .clone()
                    .checked(&row.command_id, Some(&mismatch))
                    .is_err()
            );
        }
        assert!(snapshot.checked(COMMAND, None).is_err());
        value["text"] = json!("different");
        assert!(
            serde_json::from_value::<RunSnapshot>(value.clone())
                .unwrap()
                .checked(&row.command_id, None)
                .is_err()
        );
        value["phase"] = json!("stopped");
        assert!(
            serde_json::from_value::<RunSnapshot>(value)
                .unwrap()
                .checked(&row.command_id, None)
                .is_err()
        );

        for phase in ["stopped", "failed"] {
            let clean = json!({"phase":phase,"text":"","turn":null});
            assert!(
                serde_json::from_value::<RunSnapshot>(clean)
                    .unwrap()
                    .checked(COMMAND, None)
                    .is_ok()
            );
            for stale in ["uncommitted prefix", " \n\t"] {
                let wire = json!({"phase":phase,"text":stale,"turn":null});
                assert_eq!(
                    serde_json::from_value::<RunSnapshot>(wire)
                        .unwrap()
                        .checked(COMMAND, None),
                    Err(INVALID_RUN)
                );
            }
        }
        for phase in ["running", "stopping", "committing"] {
            let wire = json!({"phase":phase,"text":" \n\t","turn":null});
            assert!(
                serde_json::from_value::<RunSnapshot>(wire)
                    .unwrap()
                    .checked(COMMAND, None)
                    .is_ok()
            );
        }
        assert!(
            serde_json::from_value::<RunSnapshot>(json!({"phase":"running","text":""})).is_err()
        );
        assert!(
            serde_json::from_value::<RunSnapshot>(json!({"phase":"unknown","text":"","turn":null}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<RunSnapshot>(
                json!({"phase":"running","text":"","turn":null,"extra":1})
            )
            .is_err()
        );
        for invalid in ["\u{202e}", "\0", &"x".repeat(1025)] {
            let wire = json!({"phase":"running","text":invalid,"turn":null});
            assert!(
                serde_json::from_value::<RunSnapshot>(wire)
                    .unwrap()
                    .checked(COMMAND, None)
                    .is_err()
            );
        }
    }

    #[test]
    fn confirmations_cannot_apply_to_another_request() {
        let value = turn(1);
        let request = ChatRequest {
            text: value.text.clone(),
            command_id: value.command_id.clone(),
            profile: value.profile,
            model: value.model,
            mode: value.mode,
        };
        assert!(value.matches_submission(&request));
        assert!(
            !ChatTurn {
                command_id: COMMAND.into(),
                ..value.clone()
            }
            .matches_submission(&request)
        );
        assert!(
            !ChatTurn {
                text: "different".into(),
                ..value.clone()
            }
            .matches_submission(&request)
        );
        assert!(
            !ChatTurn {
                ordinal: MAX_ORDINAL + 1,
                ..value.clone()
            }
            .matches_submission(&request)
        );
        assert!(
            !ChatTurn {
                reply: "x".repeat(1025),
                ..value
            }
            .matches_submission(&request)
        );
    }
}
