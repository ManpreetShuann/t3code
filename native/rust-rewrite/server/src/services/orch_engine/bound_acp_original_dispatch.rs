//! Pure translation of one preissued original Client command. The caller
//! must establish operate permission outside this module; no route, paths,
//! database, or provider availability are resolved from this request.

use super::{
    bound_acp_actor::BoundAcpOwnerSend,
    bound_acp_http_intake::BoundAcpHttpIntake,
    command::ServerCommand,
    ids::{
        CheckpointScopeId, CommandId, MessageId, NodeId, ProviderInstanceId, RunAttemptId, ThreadId,
    },
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    provider::ModelSelection,
};
use crate::services::orchestration::db::{StoreError, Stored};

#[cfg(all(
    target_os = "linux",
    any(test, feature = "private-first-message-fixture")
))]
#[path = "bound_acp_client_allocated_send.rs"]
mod client_allocated_send;

#[derive(Clone)]
pub(super) struct OriginalDispatchScope {
    pub(super) command: CommandId,
    thread: ThreadId,
    model: ModelSelection,
}

impl OriginalDispatchScope {
    pub(super) fn new(
        command: CommandId,
        thread: ThreadId,
        instance: &ProviderInstanceId,
        model: ModelSelection,
    ) -> Stored<Self> {
        if model.len() != 2
            || !canonical_id(command.as_str(), 128)
            || !canonical_id(thread.as_str(), 512)
            || model.get("instanceId").and_then(serde_json::Value::as_str)
                != Some(instance.as_str())
            || !model
                .get("model")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|model| canonical_id(model, 256))
        {
            return Err(refused());
        }
        Ok(Self {
            command,
            thread,
            model,
        })
    }

    pub(super) fn bind(&self, command: ServerCommand) -> Stored<BoundAcpOwnerSend> {
        if command.command_id() != &self.command || command.thread_id() != &self.thread {
            return Err(refused());
        }
        let raw = command.str_field("messageId").map_err(|_| refused())?;
        if !canonical_id(raw, 512) {
            return Err(refused());
        }
        let message = MessageId::new(raw);
        bind_ordinary_text_dispatch(&command, &self.thread, &message).map_err(|_| refused())?;
        let intake = BoundAcpHttpIntake::new(self.thread.clone(), self.model.clone());
        let id = command.command_id();
        Ok(BoundAcpOwnerSend {
            message,
            run: intake.run_for(id)?,
            attempt: RunAttemptId::new(intake.internal_id("attempt", id)),
            root: NodeId::new(intake.internal_id("root", id)),
            checkpoint_scope: CheckpointScopeId::new(intake.internal_id("checkpoint", id)),
            model: self.model.clone(),
            command,
        })
    }
}

fn canonical_id(id: &str, limit: usize) -> bool {
    !id.is_empty()
        && id.len() <= limit
        && !id.chars().any(char::is_control)
        && id.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') == id
}

fn refused() -> StoreError {
    StoreError("Original bound ACP dispatch is unavailable".to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const THREAD: &str = "generated-thread";
    const CMD: &str = "preissued-command";
    const MESSAGE: &str = "caller-message-id";

    fn command() -> Value {
        json!({
            "type":"message.dispatch","commandId":CMD,"threadId":THREAD,
            "messageId":MESSAGE,"createdBy":"user","creationSource":"web",
            "text":"Exact literal prompt.","attachments":[],
            "dispatchMode":{"type":"start_immediately"},
        })
    }

    #[test]
    fn scope_preserves_the_original_caller_message_id_and_literal_payload() {
        let scope = OriginalDispatchScope::new(
            CommandId::new(CMD),
            ThreadId::new(THREAD),
            &ProviderInstanceId::new("generated"),
            json!({"instanceId":"generated","model":"inert"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
        let input = command();
        let send = scope
            .bind(ServerCommand::decode_client(&input).unwrap())
            .unwrap();
        assert_eq!(send.message.as_str(), MESSAGE);
        assert_eq!(
            send.command.str_field("text").unwrap(),
            "Exact literal prompt."
        );
        assert_eq!(send.command.to_payload(), input);
        for (field, invalid) in [
            ("threadId", json!("wrong-thread")),
            ("commandId", json!("wrong-command")),
            ("text", json!("/logout")),
            ("attachments", json!([{}])),
            ("dispatchMode", json!({"type":"defer_start"})),
            ("messageId", json!("x".repeat(513))),
        ] {
            let mut changed = input.clone();
            changed[field] = invalid;
            if let Ok(decoded) = ServerCommand::decode_client(&changed) {
                assert!(scope.bind(decoded).is_err(), "accepted {field}");
            }
        }
    }
}
