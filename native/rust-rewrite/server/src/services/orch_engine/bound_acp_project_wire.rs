//! Typed native project wire projection for an explicitly bound ACP owner.
//! These values neither authorize a route nor open or write to a provider.

use serde::{Deserialize, Deserializer, Serialize, de};
use uuid::{Uuid, Variant, Version};

use super::{
    bound_acp_native_history::{BoundAcpNativeHistory, BoundAcpNativeTurn},
    bound_acp_route_status::BoundAcpRouteStatus,
    ids::{CommandId, ThreadId},
};

pub const BOUND_PROJECT_MAX_SEND_BODY: usize = 2048;
const MAX_PROMPT_BYTES: usize = 512;
const MAX_REPLY_BYTES: usize = 1024;
const MAX_PREFIX_BYTES: usize = 512;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoundAcpProjectSend {
    #[serde(deserialize_with = "deserialize_command")]
    command_id: CommandId,
    #[serde(deserialize_with = "deserialize_prompt")]
    text: String,
}

impl BoundAcpProjectSend {
    pub fn command_id(&self) -> &CommandId {
        &self.command_id
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundAcpProjectWireError {
    InvalidId,
    InconsistentCompletion,
}

pub fn bound_project_thread_id(value: &str) -> Result<ThreadId, BoundAcpProjectWireError> {
    canonical_uuid(value)
        .then(|| ThreadId::new(value))
        .ok_or(BoundAcpProjectWireError::InvalidId)
}

pub fn bound_project_command_id(value: &str) -> Result<CommandId, BoundAcpProjectWireError> {
    canonical_uuid(value)
        .then(|| CommandId::new(value))
        .ok_or(BoundAcpProjectWireError::InvalidId)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BoundAcpProjectPhase {
    Unknown,
    Unconfirmed,
    Running,
    Stopping,
    Stopped,
    Completed,
    /// A committed reply exists but the native text contract cannot display it.
    /// This is terminal, not a failure or permission to resend.
    CompletedUnavailable,
}

#[derive(Serialize)]
pub struct BoundAcpProjectRun<'a> {
    pub phase: BoundAcpProjectPhase,
    text: &'a str,
    turn: Option<&'a BoundAcpNativeTurn>,
}

#[derive(Serialize)]
pub struct BoundAcpProjectHistory<'a> {
    pub phase: BoundAcpProjectPhase,
    turns: Vec<&'a BoundAcpNativeTurn>,
    before: Option<u64>,
}

/// The caller must supply independently scoped durable history to publish a
/// completion; a status reply alone doesn't prove its authored prompt.
pub fn project_bound_acp_run<'a>(
    command: &CommandId,
    status: &'a BoundAcpRouteStatus,
    history: Option<&'a BoundAcpNativeHistory>,
) -> Result<BoundAcpProjectRun<'a>, BoundAcpProjectWireError> {
    use BoundAcpProjectPhase as P;
    bound_project_command_id(command.as_str())?;
    let (phase, text, turn) = match status {
        BoundAcpRouteStatus::Unknown => (P::Unknown, "", None),
        BoundAcpRouteStatus::Unconfirmed => (P::Unconfirmed, "", None),
        BoundAcpRouteStatus::Stopping => (P::Stopping, "", None),
        BoundAcpRouteStatus::Interrupted => (P::Stopped, "", None),
        BoundAcpRouteStatus::Running { prefix } => (
            P::Running,
            prefix
                .as_deref()
                .filter(|value| {
                    (value.len() >= 48 || value.contains('\n'))
                        && valid_message(value, MAX_PREFIX_BYTES)
                })
                .unwrap_or(""),
            None,
        ),
        BoundAcpRouteStatus::Completed {
            reply,
            completed_at,
        } => {
            let Some(BoundAcpNativeHistory::Completed(turn)) = history else {
                return Err(BoundAcpProjectWireError::InconsistentCompletion);
            };
            if turn.reply != *reply || turn.completed_at != *completed_at {
                return Err(BoundAcpProjectWireError::InconsistentCompletion);
            }
            let (phase, turn) = project_completed(command, turn)?;
            (phase, turn.map_or("", |turn| turn.reply.as_str()), turn)
        }
    };
    Ok(BoundAcpProjectRun { phase, text, turn })
}

/// One exact authored pair at most. No live prefix is ever part of history.
pub fn project_bound_acp_history<'a>(
    command: &CommandId,
    history: &'a BoundAcpNativeHistory,
) -> Result<BoundAcpProjectHistory<'a>, BoundAcpProjectWireError> {
    use BoundAcpProjectPhase as P;
    bound_project_command_id(command.as_str())?;
    let (phase, turn) = match history {
        BoundAcpNativeHistory::Absent => (P::Unknown, None),
        BoundAcpNativeHistory::Pending => (P::Unconfirmed, None),
        BoundAcpNativeHistory::Interrupted => (P::Stopped, None),
        BoundAcpNativeHistory::Completed(turn) => project_completed(command, turn)?,
    };
    Ok(BoundAcpProjectHistory {
        phase,
        turns: turn.into_iter().collect(),
        before: None,
    })
}

fn project_completed<'a>(
    command: &CommandId,
    turn: &'a BoundAcpNativeTurn,
) -> Result<(BoundAcpProjectPhase, Option<&'a BoundAcpNativeTurn>), BoundAcpProjectWireError> {
    use BoundAcpProjectPhase as P;
    if &turn.command_id != command
        || turn.ordinal != 1
        || turn.completed_at.len() != 24
        || !turn
            .completed_at
            .parse::<jiff::Timestamp>()
            .is_ok_and(|at| at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == turn.completed_at)
        || !valid_message(&turn.text, MAX_PROMPT_BYTES)
    {
        return Err(BoundAcpProjectWireError::InconsistentCompletion);
    }
    if !valid_message(&turn.reply, MAX_REPLY_BYTES) {
        return Ok((P::CompletedUnavailable, None));
    }
    Ok((P::Completed, Some(turn)))
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn valid_message(value: &str, max: usize) -> bool {
    value.len() <= max && !value.trim().is_empty() && value.chars().all(|ch| {
        (!ch.is_control() || matches!(ch, '\n' | '\t'))
            && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

fn deserialize_command<'de, D: Deserializer<'de>>(deserializer: D) -> Result<CommandId, D::Error> {
    let id = String::deserialize(deserializer)?;
    bound_project_command_id(&id).map_err(|_| de::Error::custom("invalid bound command ID"))
}

fn deserialize_prompt<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    if !valid_message(&text, MAX_PROMPT_BYTES) {
        return Err(de::Error::custom("invalid bound prompt"));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, to_value};

    const CMD: &str = "417195bb-38c8-4659-8380-60f06db746a9";
    const AT: &str = "2026-12-07T00:00:01.000Z";

    #[test]
    fn strict_wire_send_accepts_no_configuration() {
        let send: BoundAcpProjectSend =
            serde_json::from_value(json!({"commandId":CMD,"text":"Exact prompt"})).unwrap();
        assert_eq!(send.command_id().as_str(), CMD);
        assert_eq!(send.text(), "Exact prompt");
        for value in [
            json!({"commandId":CMD,"text":"x","model":"alternate"}),
            json!({"commandId":CMD.to_uppercase(),"text":"x"}),
            json!({"commandId":CMD,"text":"a\u{202e}b"}),
            json!({"commandId":CMD,"text":"é".repeat(257)}),
        ] {
            assert!(serde_json::from_value::<BoundAcpProjectSend>(value).is_err());
        }
    }

    #[test]
    fn unconfirmed_and_stop_never_publish_a_turn_or_prefix() {
        let command = bound_project_command_id(CMD).unwrap();
        for (status, phase) in [
            (BoundAcpRouteStatus::Unconfirmed, "unconfirmed"),
            (BoundAcpRouteStatus::Stopping, "stopping"),
            (BoundAcpRouteStatus::Interrupted, "stopped"),
        ] {
            let snapshot = project_bound_acp_run(&command, &status, None).unwrap();
            assert_eq!(
                to_value(snapshot).unwrap(),
                json!({"phase":phase,"text":"","turn":null})
            );
        }
    }

    #[test]
    fn completion_requires_the_exact_history_and_is_never_truncated() {
        let command = bound_project_command_id(CMD).unwrap();
        let reply = "x".repeat(MAX_REPLY_BYTES + 1);
        let status = BoundAcpRouteStatus::Completed {
            reply: reply.clone(),
            completed_at: AT.into(),
        };
        assert!(project_bound_acp_run(&command, &status, None).is_err());
        let history = BoundAcpNativeHistory::Completed(BoundAcpNativeTurn {
            ordinal: 1,
            command_id: command.clone(),
            text: "prompt".into(),
            reply,
            completed_at: AT.into(),
        });
        assert_eq!(
            to_value(project_bound_acp_run(&command, &status, Some(&history)).unwrap()).unwrap(),
            json!({"phase":"completedUnavailable","text":"","turn":null})
        );
        assert_eq!(
            to_value(project_bound_acp_history(&command, &history).unwrap()).unwrap(),
            json!({"phase":"completedUnavailable","turns":[],"before":null})
        );
        assert!(
            project_bound_acp_history(&CommandId::new(Uuid::new_v4().to_string()), &history)
                .is_err()
        );
    }
}
