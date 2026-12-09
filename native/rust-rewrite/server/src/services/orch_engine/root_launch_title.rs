//! Initial generated-title facts for a fresh, disposable root launch.
//!
//! This only plans events and the canonical outbox request. Admission and
//! settlement must append/project them in their respective SQLite transactions.
//! No generator is called, no lease or receipt is settled, and no provider-side
//! title sync is implied by constructing these facts.

use serde_json::{Value, json};

use crate::services::orch_engine::{
    effect::{EffectRequest, PendingEffect},
    errors::{Decoded, Invalid},
    ids::{CommandId, EventId, MessageId, ThreadId, Timestamp},
};
use crate::services::orchestration::events::AgentEvent;

const GENERATE: &str = "thread-title.generate";
const METADATA_UPDATED: &str = "thread.metadata-updated";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InitialTitle {
    Disabled,
    Generate(InitialTitleRequest),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InitialTitleRequest {
    command: CommandId,
    thread: ThreadId,
    message: MessageId,
    seed: String,
    started_at: Timestamp,
}

/// Only the first message of a newly created, unrenamed local root is served
/// by this slice. A named/reused/unsupported launch is not silently converted
/// into either another kind of generation or a no-title launch.
impl InitialTitle {
    pub(super) fn for_fresh_root(
        generate_title: bool,
        command: CommandId,
        thread: ThreadId,
        message: MessageId,
        title_seed: &str,
        started_at: Timestamp,
    ) -> Decoded<Self> {
        if !generate_title {
            return Ok(Self::Disabled);
        }
        if command.as_str().is_empty()
            || thread.as_str().is_empty()
            || message.as_str().is_empty()
            || !valid_title(title_seed)
            || timestamp(&started_at).is_none()
        {
            return Err(invalid());
        }
        Ok(Self::Generate(InitialTitleRequest {
            command,
            thread,
            message,
            seed: title_seed.to_owned(),
            started_at,
        }))
    }

    pub(super) fn title_seed(&self) -> Option<&str> {
        match self {
            Self::Disabled => None,
            Self::Generate(request) => Some(&request.seed),
        }
    }

    /// Call this on exact facts read back under the same transaction as the
    /// launch receipt proof. It rejects added, missing, and altered title
    /// requests; the caller still checks event sequence and storage provenance.
    pub(super) fn verify_admission(
        &self,
        created_thread: &Value,
        pending_payload: Option<&Value>,
        effects: &[PendingEffect],
    ) -> Decoded<()> {
        match self {
            Self::Disabled if pending_payload.is_none() && effects.is_empty() => Ok(()),
            Self::Generate(request) if effects.len() == 1 => {
                if pending_payload != Some(&request.pending_payload(created_thread)?)
                    || effects[0] != request.pending_effect()?
                {
                    return Err(invalid());
                }
                Ok(())
            }
            _ => Err(invalid()),
        }
    }
}

/// The executor supplies its actual outcome from an injected title generator.
/// Failure details are deliberately absent from the original initial
/// completion command (only manual regeneration sends an outcome).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InitialTitleOutcome<'a> {
    Generated(&'a str),
    Unchanged,
    Failed,
}

/// Write the command receipt, metadata event and projection together when
/// the worker holds the matching outbox lease. That fence lives in the caller.
pub(super) struct InitialTitleCompletion {
    pub(super) command_id: CommandId,
    pub(super) command: Value,
    pub(super) event: AgentEvent,
}

impl InitialTitleRequest {
    fn pending_marker(&self) -> Value {
        json!({"requestId": self.command, "startedAt": self.started_at})
    }

    pub(super) fn pending_effect(&self) -> Decoded<PendingEffect> {
        let request = EffectRequest::decode(&json!({
            "type": GENERATE,
            "kind": {"type": "initial", "messageId": self.message}
        }))?;
        Ok(PendingEffect::deterministic(
            self.command.clone(),
            self.thread.clone(),
            request,
        ))
    }

    pub(super) fn pending_event(
        &self,
        event_id: &EventId,
        created_thread: &Value,
    ) -> Decoded<AgentEvent> {
        self.metadata_event(
            event_id,
            &self.started_at,
            self.pending_payload(created_thread)?,
        )
    }

    fn pending_payload(&self, created_thread: &Value) -> Decoded<Value> {
        let mut payload = created_thread.clone();
        let fields = payload.as_object_mut().ok_or_else(invalid)?;
        if fields.get("id").and_then(Value::as_str) != Some(self.thread.as_str())
            || fields.get("title").and_then(Value::as_str) != Some(self.seed.as_str())
            || fields.get("createdAt").and_then(Value::as_str) != Some(self.started_at.as_str())
            || fields.get("forkedFrom") != Some(&Value::Null)
            || fields.get("deletedAt") != Some(&Value::Null)
            || created_thread["lineage"]["sideChat"] == Value::Bool(true)
            || fields
                .get("titleRenamed")
                .is_some_and(|flag| flag != &Value::Bool(false))
            || fields
                .get("titleRegeneration")
                .is_some_and(|state| !state.is_null())
            || fields
                .get("lastTitleRegeneration")
                .is_some_and(|state| !state.is_null())
        {
            return Err(invalid());
        }
        fields.insert("titleRegeneration".to_owned(), self.pending_marker());
        fields.insert("updatedAt".to_owned(), json!(self.started_at));
        Ok(payload)
    }

    /// A stale request is a no-op; callers must read current metadata from the
    /// transaction, never bind this to the launch-time projection alone.
    pub(super) fn completion(
        &self,
        event_id: &EventId,
        current: &Value,
        completed_at: &Timestamp,
        outcome: InitialTitleOutcome<'_>,
    ) -> Decoded<Option<InitialTitleCompletion>> {
        if current["id"].as_str() != Some(self.thread.as_str()) {
            return Err(invalid());
        }
        if current["titleRegeneration"]["requestId"].as_str() != Some(self.command.as_str()) {
            return Ok(None);
        }
        if current["titleRegeneration"] != self.pending_marker()
            || current.get("deletedAt") != Some(&Value::Null)
            || !matches!(
                timestamp(completed_at).zip(timestamp(&self.started_at)),
                Some((completed, started)) if completed >= started
            )
        {
            return Err(invalid());
        }

        let generated = match outcome {
            InitialTitleOutcome::Generated(raw) => {
                let title = trim_title(raw);
                if !valid_title(title) {
                    return Err(invalid());
                }
                (title != "New thread").then_some(title)
            }
            InitialTitleOutcome::Unchanged | InitialTitleOutcome::Failed => None,
        };
        let command_id = CommandId::new(format!("{}:title-complete", self.command));
        let mut command = json!({
            "type": "thread.title.regeneration.complete",
            "commandId": command_id,
            "threadId": self.thread,
            "requestId": self.command,
        });
        let mut payload = current.clone();
        payload["titleRegeneration"] = Value::Null;
        payload["updatedAt"] = json!(completed_at);
        if let Some(title) = generated {
            command["title"] = json!(title);
            payload["title"] = json!(title);
            payload["titleRenamed"] = json!(false);
        }
        Ok(Some(InitialTitleCompletion {
            command_id,
            command,
            event: self.metadata_event(event_id, completed_at, payload)?,
        }))
    }

    fn metadata_event(
        &self,
        event_id: &EventId,
        at: &Timestamp,
        payload: Value,
    ) -> Decoded<AgentEvent> {
        let instance = payload["providerInstanceId"]
            .as_str()
            .filter(|instance| !instance.is_empty())
            .ok_or_else(invalid)?
            .to_owned();
        if event_id.as_str().is_empty() {
            return Err(invalid());
        }
        Ok(AgentEvent {
            id: event_id.as_str().to_owned(),
            thread_id: self.thread.as_str().to_owned(),
            event_type: METADATA_UPDATED.to_owned(),
            occurred_at: at.as_str().to_owned(),
            payload,
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: Some(instance),
            raw_event_id: None,
        })
    }
}

fn trim_title(title: &str) -> &str {
    title.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn valid_title(title: &str) -> bool {
    !trim_title(title).is_empty() && !title.chars().any(char::is_control)
}

fn timestamp(value: &Timestamp) -> Option<jiff::Timestamp> {
    value.as_str().parse().ok()
}

fn invalid() -> Invalid {
    Invalid("invalid initial title facts for the disposable root launch".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started_at() -> Timestamp {
        Timestamp::new("2026-12-08T20:00:01.000Z")
    }

    fn plan(generate: bool, seed: &str) -> InitialTitle {
        InitialTitle::for_fresh_root(
            generate,
            CommandId::from("command:launch:title-generation"),
            ThreadId::from("thread:launch:title-generation"),
            MessageId::from("Generate my title:id"),
            seed,
            started_at(),
        )
        .unwrap()
    }

    fn root() -> Value {
        json!({
            "id": "thread:launch:title-generation",
            "title": "Generate my title",
            "providerInstanceId": "test",
            "forkedFrom": null,
            "deletedAt": null,
            "lineage": {"parentThreadId": null},
            "createdAt": started_at(),
            "updatedAt": started_at()
        })
    }

    #[test]
    fn root_launch_title_arms_exact_pinned_seed_and_initial_effect() {
        let plan = plan(true, "Generate my title");
        assert_eq!(plan.title_seed(), Some("Generate my title"));
        let InitialTitle::Generate(ref request) = plan else {
            panic!("expected generation");
        };
        let effect = request.pending_effect().unwrap();
        assert_eq!(
            effect.id.as_str(),
            "effect:command:launch:title-generation:thread-title.generate"
        );
        assert!(effect.request.kind.replay_safe());
        assert_eq!(
            effect.request.to_wire(),
            json!({
                "type": "thread-title.generate",
                "kind": {"type": "initial", "messageId": "Generate my title:id"}
            })
        );
        let event = request
            .pending_event(&EventId::from("pending"), &root())
            .unwrap();
        assert_eq!(event.event_type, "thread.metadata-updated");
        assert_eq!(event.provider_instance_id.as_deref(), Some("test"));
        assert_eq!(event.payload["title"], "Generate my title");
        assert_eq!(
            event.payload["titleRegeneration"],
            json!({"requestId": "command:launch:title-generation", "startedAt": started_at()})
        );
        assert!(
            !event
                .payload
                .as_object()
                .unwrap()
                .contains_key("lastTitleRegeneration")
        );
        plan.verify_admission(&root(), Some(&event.payload), std::slice::from_ref(&effect))
            .unwrap();
        assert!(
            plan.verify_admission(&root(), Some(&event.payload), &[])
                .is_err()
        );

        let mut wrong = effect.clone();
        wrong.request.arguments.insert(
            "kind".to_owned(),
            json!({"type":"initial","messageId":"foreign"}),
        );
        assert!(
            plan.verify_admission(&root(), Some(&event.payload), &[wrong])
                .is_err()
        );

        let mut corrupt = event.payload;
        corrupt["title"] = json!("different seed");
        assert!(
            plan.verify_admission(&root(), Some(&corrupt), &[effect])
                .is_err()
        );
    }

    #[test]
    fn root_launch_title_disabled_and_previously_named_are_not_coerced() {
        let disabled = plan(false, "Generate my title");
        assert_eq!(disabled.title_seed(), None);
        disabled.verify_admission(&root(), None, &[]).unwrap();
        let InitialTitle::Generate(request) = plan(true, "Generate my title") else {
            panic!("expected generation");
        };
        assert!(
            disabled
                .verify_admission(&root(), None, &[request.pending_effect().unwrap()])
                .is_err()
        );
        let mut named = root();
        named["titleRenamed"] = json!(true);
        assert!(
            request
                .pending_event(&EventId::from("pending"), &named)
                .is_err()
        );
    }

    #[test]
    fn root_launch_title_fences_completion_and_keeps_initial_outcome_private() {
        let InitialTitle::Generate(request) = plan(true, "Generate my title") else {
            panic!("expected generation");
        };
        let pending = request
            .pending_event(&EventId::from("pending"), &root())
            .unwrap();
        let at = Timestamp::new("2026-12-08T20:00:02.000Z");
        let id = EventId::from("completed");
        let completed = request
            .completion(
                &id,
                &pending.payload,
                &at,
                InitialTitleOutcome::Generated("Generated title"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            completed.command_id.as_str(),
            "command:launch:title-generation:title-complete"
        );
        assert_eq!(
            completed.command,
            json!({
                "type": "thread.title.regeneration.complete",
                "commandId": "command:launch:title-generation:title-complete",
                "threadId": "thread:launch:title-generation",
                "requestId": "command:launch:title-generation",
                "title": "Generated title"
            })
        );
        assert_eq!(completed.event.payload["title"], "Generated title");
        assert_eq!(completed.event.payload["titleRenamed"], false);
        assert_eq!(completed.event.payload["titleRegeneration"], Value::Null);
        assert_eq!(completed.event.payload["updatedAt"], json!(at));
        assert!(
            request
                .completion(
                    &id,
                    &completed.event.payload,
                    &at,
                    InitialTitleOutcome::Generated("Late result")
                )
                .unwrap()
                .is_none()
        );

        let mut superseded = pending.payload.clone();
        superseded["titleRegeneration"]["requestId"] = json!("another job");
        assert!(
            request
                .completion(&id, &superseded, &at, InitialTitleOutcome::Failed)
                .unwrap()
                .is_none()
        );
        for unchanged in [
            InitialTitleOutcome::Unchanged,
            InitialTitleOutcome::Failed,
            InitialTitleOutcome::Generated(" New thread "),
        ] {
            let result = request
                .completion(&id, &pending.payload, &at, unchanged)
                .unwrap()
                .unwrap();
            assert_eq!(result.event.payload["title"], "Generate my title");
            assert_eq!(result.event.payload["titleRegeneration"], Value::Null);
            assert!(result.command.get("outcome").is_none());
            assert!(result.command.get("title").is_none());
            assert!(result.event.payload.get("lastTitleRegeneration").is_none());
        }
    }
}
