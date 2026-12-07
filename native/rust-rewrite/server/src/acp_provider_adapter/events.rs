//! Project only exact, bounded text-turn observations into engine events.
//!
//! Session identity is authenticated by the session owner. The remote ACP
//! session ID is not a native turn ID, and no capabilities, URLs, errors, or
//! arbitrary metadata from the peer are propagated here.

use serde_json::{Value, json};

use crate::{
    acp_text_session::{TextSessionError, TextTurnOutcome},
    acp_transport::PromptStopReason,
    services::orch_engine::{
        ids::{NodeId, ProviderThreadId, ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp},
        provider::{Adapted, AdapterError, AdapterEvent, TurnInput},
    },
};

const MAX_ORDINAL: i64 = 9_007_199_254_740_991;
pub(super) const MAX_OUTPUT_BYTES: usize = 64 * 1024;

pub(super) struct TurnFrames {
    thread: ThreadId,
    provider_thread: ProviderThreadId,
    turn: ProviderTurnId,
    run: RunId,
    attempt: RunAttemptId,
    root: NodeId,
    native_thread: String,
    run_ordinal: i64,
    turn_ordinal: i64,
    failure_ordinal: i64,
    started_at: Timestamp,
}

impl TurnFrames {
    pub(super) fn new(input: &TurnInput, started_at: &Timestamp) -> Adapted<Self> {
        let provider_thread = entity(&input.provider_thread["id"]).ok_or_else(invalid)?;
        let native_ref = &input.provider_thread["nativeThreadRef"];
        let native_thread = entity(&native_ref["nativeId"]).ok_or_else(invalid)?;
        if native_ref
            .as_object()
            .is_none_or(|fields| fields.len() != 3)
            || native_ref["driver"] != "acp"
            || native_ref["strength"] != "strong"
            || input.provider_thread["appThreadId"] != input.thread_id.as_str()
            || input.provider_thread["driver"] != "acp"
            || ![
                input.thread_id.as_str(),
                input.run_id.as_str(),
                input.attempt_id.as_str(),
                input.root_node_id.as_str(),
            ]
            .into_iter()
            .all(valid_id)
            || !(1..=MAX_ORDINAL).contains(&input.run_ordinal)
            || !(1..=MAX_ORDINAL).contains(&input.provider_turn_ordinal)
        {
            return Err(invalid());
        }
        time(started_at)?;
        let failure_ordinal = input
            .provider_turn_ordinal
            .checked_mul(100)
            .and_then(|n| n.checked_add(1))
            .filter(|n| *n <= MAX_ORDINAL)
            .ok_or_else(invalid)?;
        // ACP text prompts do not yield provider-native turn IDs. This is
        // an app-generated ID scoped to this attempt, not a rollback token.
        let turn = ProviderTurnId::new(format!(
            "acp-text-turn:{}:{}",
            input.attempt_id.as_str(),
            input.provider_turn_ordinal
        ));
        Ok(Self {
            thread: input.thread_id.clone(),
            provider_thread: ProviderThreadId::new(provider_thread),
            turn,
            run: input.run_id.clone(),
            attempt: input.attempt_id.clone(),
            root: input.root_node_id.clone(),
            native_thread: native_thread.to_owned(),
            run_ordinal: input.run_ordinal,
            turn_ordinal: input.provider_turn_ordinal,
            failure_ordinal,
            started_at: started_at.clone(),
        })
    }

    pub(super) fn id(&self) -> &ProviderTurnId {
        &self.turn
    }

    pub(super) fn running(&self) -> Adapted<AdapterEvent> {
        self.observation("running", None)
    }

    pub(super) fn terminal(
        &self,
        outcome: Result<TextTurnOutcome, TextSessionError>,
        text: &str,
        ended: &Timestamp,
    ) -> Adapted<Vec<AdapterEvent>> {
        if time(ended)? < time(&self.started_at)? {
            return Err(invalid());
        }
        match outcome {
            Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn)) if valid_text(text) => {
                let mut frames = Vec::with_capacity(3);
                if !text.is_empty() {
                    frames.push(frame(json!({
                        "type": "message.updated",
                        "driver": "acp",
                        "message": {
                            "id": format!("acp-text-reply:{}", self.turn.as_str()),
                            "threadId": self.thread,
                            "runId": self.run,
                            "nodeId": self.root,
                            "role": "assistant",
                            "text": text,
                            "attachments": [],
                            "streaming": false,
                            "createdAt": self.started_at,
                            "updatedAt": ended
                        }
                    }))?);
                }
                frames.push(self.observation("completed", Some(ended))?);
                frames.push(self.success("completed")?);
                Ok(frames)
            }
            Ok(TextTurnOutcome::StopConfirmed) => Ok(vec![
                self.observation("interrupted", Some(ended))?,
                self.success("interrupted")?,
            ]),
            Ok(TextTurnOutcome::TerminalAfterStopRequested(_)) => self.failure(
                "provider_error",
                "acp_stop_not_confirmed",
                "The ACP peer did not confirm Stop.",
            ),
            Ok(TextTurnOutcome::NotStarted) => self.failure(
                "provider_error",
                "acp_prompt_not_started",
                "The ACP prompt did not start.",
            ),
            Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn)) => self.failure(
                "validation_error",
                "acp_invalid_output",
                "The ACP response exceeded the supported text limits or contained invalid text.",
            ),
            Ok(TextTurnOutcome::Finished(_)) => self.failure(
                "provider_error",
                "acp_unsupported_terminal",
                "The ACP peer returned an unsupported terminal outcome.",
            ),
            Err(_) => self.failure(
                "transport_error",
                "acp_exchange_failed",
                "The ACP prompt exchange failed.",
            ),
        }
    }

    fn observation(
        &self,
        status: &'static str,
        ended: Option<&Timestamp>,
    ) -> Adapted<AdapterEvent> {
        frame(json!({
            "type": "provider_turn.updated",
            "driver": "acp",
            "threadId": self.thread,
            "providerTurn": {
                "id": self.turn,
                "providerThreadId": self.provider_thread,
                "nodeId": self.root,
                "runAttemptId": self.attempt,
                "nativeTurnRef": null,
                "nativeThreadRef": {
                    "driver": "acp",
                    "nativeId": self.native_thread,
                    "strength": "strong"
                },
                "ordinal": self.turn_ordinal,
                "status": status,
                "startedAt": self.started_at,
                "completedAt": ended,
            }
        }))
    }

    fn success(&self, status: &'static str) -> Adapted<AdapterEvent> {
        frame(json!({
            "type": "turn.terminal",
            "driver": "acp",
            "providerThreadId": self.provider_thread,
            "providerTurnId": self.turn,
            "runOrdinal": self.run_ordinal,
            "status": status,
            "failure": null,
            "threadDisposition": "reusable"
        }))
    }

    fn failure(
        &self,
        class: &'static str,
        code: &'static str,
        message: &'static str,
    ) -> Adapted<Vec<AdapterEvent>> {
        Ok(vec![frame(json!({
            "type": "turn.terminal",
            "driver": "acp",
            "providerThreadId": self.provider_thread,
            "providerTurnId": self.turn,
            "runOrdinal": self.run_ordinal,
            "failureItemOrdinal": self.failure_ordinal,
            "status": "failed",
            "failure": { "class": class, "code": code, "message": message, "retryable": false },
            "threadDisposition": "broken"
        }))?])
    }
}

fn frame(value: Value) -> Adapted<AdapterEvent> {
    AdapterEvent::decode(&value).map_err(|_| invalid())
}

fn time(timestamp: &Timestamp) -> Adapted<jiff::Timestamp> {
    let timestamp = timestamp.as_str();
    if timestamp.len() > 35 || !timestamp.ends_with('Z') {
        return Err(invalid());
    }
    timestamp.parse().map_err(|_| invalid())
}

fn entity(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| valid_id(id))
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn valid_text(value: &str) -> bool {
    value.len() <= MAX_OUTPUT_BYTES
        && !value.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\t'))
                || matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
}

fn invalid() -> AdapterError {
    AdapterError::new("ProviderAdapterTurnError", "Invalid ACP text-turn binding.")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-07T01:00:00.000Z";

    fn input() -> TurnInput {
        TurnInput {
            thread_id: "app-thread".into(),
            run_id: "app-run".into(),
            run_ordinal: 5,
            provider_turn_ordinal: 2,
            attempt_id: "app-attempt".into(),
            root_node_id: "app-root".into(),
            app_thread: Value::Null,
            provider_thread: json!({
                "id": "provider-thread",
                "appThreadId": "app-thread",
                "driver": "acp",
                "nativeThreadRef": {"driver":"acp", "nativeId":"wire-session", "strength":"strong"},
                "unprojectedField": "must not pass"
            }),
            message: Value::Null,
            model_selection: Default::default(),
            runtime_policy: Default::default(),
            rest: Default::default(),
        }
    }

    #[test]
    fn completed_text_is_bound_to_app_root_and_independent_wire_session() {
        let now = Timestamp::new(NOW);
        let frames = TurnFrames::new(&input(), &now).unwrap();
        let running = frames.running().unwrap();
        let turn = running.field("providerTurn").unwrap();
        assert_eq!(running.kind.as_str(), "provider_turn.updated");
        assert_eq!(turn["status"], "running");
        assert_eq!(turn["id"], frames.id().as_str());
        assert_eq!(turn["ordinal"], 2);
        assert_eq!(turn["nativeThreadRef"]["nativeId"], "wire-session");
        assert!(turn["nativeTurnRef"].is_null());
        assert!(turn.get("unprojectedField").is_none());
        assert_eq!(turn["completedAt"], Value::Null);

        let terminal = frames
            .terminal(
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn)),
                "reply\n",
                &now,
            )
            .unwrap();
        let msg = terminal[0].field("message").unwrap();
        assert_eq!(terminal[0].kind.as_str(), "message.updated");
        assert_eq!(msg["text"], "reply\n");
        assert_eq!(msg["runId"], "app-run");
        assert_eq!(msg["nodeId"], "app-root");
        assert_eq!(msg["streaming"], false);
        assert_eq!(
            terminal[1].field("providerTurn").unwrap()["status"],
            "completed"
        );
        assert_eq!(terminal[2].field("runOrdinal"), Some(&json!(5)));
        assert_eq!(terminal[2].str_field("status"), Some("completed"));
    }

    #[test]
    fn only_confirmed_stop_is_interrupted_and_only_terminal_success_exposes_text() {
        let now = Timestamp::new(NOW);
        let frames = TurnFrames::new(&input(), &now).unwrap();
        let confirmed = frames
            .terminal(Ok(TextTurnOutcome::StopConfirmed), "discard", &now)
            .unwrap();
        assert_eq!(confirmed.len(), 2);
        assert_eq!(
            confirmed[0].field("providerTurn").unwrap()["status"],
            "interrupted"
        );
        assert_eq!(confirmed[1].str_field("status"), Some("interrupted"));

        for (outcome, text, code) in [
            (
                Ok(TextTurnOutcome::TerminalAfterStopRequested(
                    PromptStopReason::EndTurn,
                )),
                "discard",
                "acp_stop_not_confirmed",
            ),
            (
                Ok(TextTurnOutcome::Finished(PromptStopReason::Cancelled)),
                "discard",
                "acp_unsupported_terminal",
            ),
            (
                Err(TextSessionError::Closed),
                "discard",
                "acp_exchange_failed",
            ),
            (
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn)),
                "hidden\u{202e}",
                "acp_invalid_output",
            ),
        ] {
            let events = frames.terminal(outcome, text, &now).unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].kind.as_str(), "turn.terminal");
            assert_eq!(events[0].str_field("status"), Some("failed"));
            assert_eq!(events[0].str_field("threadDisposition"), Some("broken"));
            assert_eq!(events[0].field("failure").unwrap()["code"], code);
        }
    }

    #[test]
    fn rejects_unscoped_binding_and_reversed_times() {
        let now = Timestamp::new(NOW);
        let mut wrong = input();
        wrong.provider_thread["nativeThreadRef"]["extra"] = json!(true);
        assert!(TurnFrames::new(&wrong, &now).is_err());
        let frames = TurnFrames::new(&input(), &now).unwrap();
        let prior = Timestamp::new("2026-12-07T00:59:59.999Z");
        assert!(
            frames
                .terminal(Ok(TextTurnOutcome::StopConfirmed), "", &prior)
                .is_err()
        );
    }
}
