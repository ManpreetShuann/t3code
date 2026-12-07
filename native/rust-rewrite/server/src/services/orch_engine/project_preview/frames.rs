//! Bounded generated ACP-shaped frames for the isolated project preview.
//! Completion can be scripted up front; interruption must be generated only
//! after the caller actually receives an acknowledgement for this turn.

use serde_json::{Value, json};

use super::{PreviewError, PreviewFinish, PreviewSend, provider_turn_id};
use crate::services::orch_engine::{ids::Timestamp, provider::AdapterEvent};

pub(super) const SAMPLE_REPLY: &str = "Hello from the Rust preview.";

pub(super) fn script(
    send: &PreviewSend,
    mode: PreviewFinish,
    started_at: &Timestamp,
) -> Result<Vec<AdapterEvent>, PreviewError> {
    utc(started_at)?;
    let running = provider_observation(send, "running", started_at, None, 1)?;
    match mode {
        PreviewFinish::Stop => Ok(vec![running]),
        PreviewFinish::Complete => Ok(vec![
            running,
            assistant(send, started_at)?,
            provider_observation(send, "completed", started_at, Some(started_at), 1)?,
            terminal(send, "completed", 1)?,
        ]),
    }
}

pub(super) fn continuation_running(
    send: &PreviewSend,
    started_at: &Timestamp,
) -> Result<AdapterEvent, PreviewError> {
    utc(started_at)?;
    provider_observation(send, "running", started_at, None, 2)
}

/// The generated peer can observe interruption after delivery is acknowledged.
/// These are distinct from that acknowledgement and still require separately
/// scoped normalization and settlement by the caller.
pub(super) fn interrupted(
    send: &PreviewSend,
    started_at: &Timestamp,
    stopped_at: &Timestamp,
) -> Result<(AdapterEvent, AdapterEvent), PreviewError> {
    if utc(stopped_at)? < utc(started_at)? {
        return Err(PreviewError::State);
    }
    Ok((
        provider_observation(send, "interrupted", started_at, Some(stopped_at), 1)?,
        terminal(send, "interrupted", 1)?,
    ))
}

pub(super) fn continuation_completion(
    send: &PreviewSend,
    started_at: &Timestamp,
    completed_at: &Timestamp,
) -> Result<[AdapterEvent; 3], PreviewError> {
    if utc(completed_at)? < utc(started_at)? {
        return Err(PreviewError::State);
    }
    Ok([
        assistant(send, completed_at)?,
        provider_observation(send, "completed", started_at, Some(completed_at), 2)?,
        terminal(send, "completed", 2)?,
    ])
}

pub(super) fn continuation_interrupted(
    send: &PreviewSend,
    started_at: &Timestamp,
    stopped_at: &Timestamp,
) -> Result<(AdapterEvent, AdapterEvent), PreviewError> {
    if utc(stopped_at)? < utc(started_at)? {
        return Err(PreviewError::State);
    }
    Ok((
        provider_observation(send, "interrupted", started_at, Some(stopped_at), 2)?,
        terminal(send, "interrupted", 2)?,
    ))
}

fn assistant(send: &PreviewSend, at: &Timestamp) -> Result<AdapterEvent, PreviewError> {
    let target = send.target();
    frame(json!({
        "type": "message.updated",
        "driver": "acp",
        "message": {
            "id": format!("fixture-project:reply:{}", send.command_id().as_str()),
            "threadId": send.thread_id().as_str(),
            "runId": target.run.as_str(),
            "nodeId": target.root.as_str(),
            "role": "assistant",
            "text": SAMPLE_REPLY,
            "attachments": [],
            "streaming": false,
            "createdAt": at.as_str(),
            "updatedAt": at.as_str(),
        },
    }))
}

fn provider_observation(
    send: &PreviewSend,
    status: &'static str,
    started_at: &Timestamp,
    completed_at: Option<&Timestamp>,
    ordinal: u64,
) -> Result<AdapterEvent, PreviewError> {
    let target = send.target();
    let turn = provider_turn_id(send);
    frame(json!({
        "type": "provider_turn.updated",
        "driver": "acp",
        "threadId": send.thread_id().as_str(),
        "providerTurn": {
            "id": turn.as_str(),
            "providerThreadId": target.provider_thread.as_str(),
            "nodeId": target.root.as_str(),
            "runAttemptId": target.attempt.as_str(),
            "ordinal": ordinal,
            "startedAt": started_at.as_str(),
            "completedAt": completed_at.map(Timestamp::as_str),
            "nativeTurnRef": {"driver": "acp", "nativeId": turn.as_str(), "strength": "strong"},
            "nativeThreadRef": {"driver": "acp", "nativeId": send.thread_id().as_str(), "strength": "strong"},
            "status": status,
        },
    }))
}

fn terminal(
    send: &PreviewSend,
    status: &'static str,
    ordinal: i64,
) -> Result<AdapterEvent, PreviewError> {
    frame(json!({
        "type": "turn.terminal",
        "driver": "acp",
        "providerThreadId": send.target().provider_thread.as_str(),
        "providerTurnId": provider_turn_id(send).as_str(),
        "runOrdinal": ordinal,
        "status": status,
        "threadDisposition": "reusable",
        "failure": null,
    }))
}

fn frame(value: Value) -> Result<AdapterEvent, PreviewError> {
    AdapterEvent::decode(&value).map_err(|_| PreviewError::State)
}

fn utc(value: &Timestamp) -> Result<jiff::Timestamp, PreviewError> {
    let value = value.as_str();
    if !value.ends_with('Z') || value.len() > 35 {
        return Err(PreviewError::State);
    }
    value.parse().map_err(|_| PreviewError::State)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn completion_frames_are_bounded_and_stop_waits_for_a_separate_observation() {
        let send = PreviewSend::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            "Test prompt",
        )
        .unwrap();
        let start = Timestamp::new("2026-12-07T02:00:00.000Z");
        let stop = Timestamp::new("2026-12-07T02:00:01.000Z");
        let completion = script(&send, PreviewFinish::Complete, &start).unwrap();
        let stopping = script(&send, PreviewFinish::Stop, &start).unwrap();
        assert_eq!(completion.len(), 4);
        assert_eq!(stopping, completion[..1]);
        assert_eq!(
            completion[1].field("message").unwrap()["text"],
            SAMPLE_REPLY
        );
        assert_eq!(
            completion[2].field("providerTurn").unwrap()["status"],
            "completed"
        );
        let (observed, terminal) = interrupted(&send, &start, &stop).unwrap();
        let provider_turn = observed.field("providerTurn").unwrap();
        assert_eq!(provider_turn["status"], "interrupted");
        assert_eq!(provider_turn["completedAt"], stop.as_str());
        assert_eq!(
            terminal.field("providerTurnId").unwrap(),
            &provider_turn["id"]
        );
        assert!(interrupted(&send, &stop, &start).is_err());
    }
}
