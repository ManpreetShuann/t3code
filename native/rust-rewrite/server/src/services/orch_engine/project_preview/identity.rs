//! Stable identities for a generated project preview Send.

use serde_json::json;
use uuid::{Uuid, Variant, Version};

use super::{PREVIEW_INSTANCE, PreviewError};
use crate::services::orch_engine::{
    command::ServerCommand,
    first_send::FirstSendIds,
    ids::{
        CheckpointScopeId, CommandId, EffectId, MessageId, NodeId, ProviderInstanceId,
        ProviderSessionId, ProviderThreadId, RunAttemptId, RunId, ThreadId,
    },
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

const MAX_PROMPT_BYTES: usize = 512;

/// Validated, deterministic input to the ordinary first-send engine. This does
/// not grant access to a project; the disposable preview store checks that.
pub struct PreviewSend {
    pub(super) project: Uuid,
    pub(super) thread: ThreadId,
    pub(super) command: ServerCommand,
    pub(super) message: MessageId,
    prompt: String,
    pub(super) provider_session: ProviderSessionId,
    run: RunId,
    attempt: RunAttemptId,
    root: NodeId,
    provider_thread: ProviderThreadId,
    checkpoint_scope: CheckpointScopeId,
    instance: ProviderInstanceId,
    wire: bool,
}

impl PreviewSend {
    pub fn new(
        project: Uuid,
        thread: Uuid,
        command: Uuid,
        prompt: &str,
    ) -> Result<Self, PreviewError> {
        if ![project, thread, command].into_iter().all(is_random_uuid)
            || prompt.len() > MAX_PROMPT_BYTES
        {
            return Err(PreviewError::Invalid);
        }

        // The old project composer scopes command IDs to a thread; the new
        // engine's durable receipts key on the command ID globally.
        let scope = format!("{thread}:{command}");
        let thread_id = ThreadId::new(thread.to_string());
        let message = MessageId::new(format!("fixture-project:message:{scope}"));
        let command = ServerCommand::decode_client(&json!({
            "type": "message.dispatch",
            "commandId": format!("fixture-project:send:{scope}"),
            "threadId": thread_id.as_str(),
            "messageId": message.as_str(),
            "text": prompt,
            "createdBy": "user",
            "creationSource": "web",
            "attachments": [],
            "dispatchMode": {"type": "start_immediately"},
        }))
        .map_err(|_| PreviewError::Invalid)?;
        bind_ordinary_text_dispatch(&command, &thread_id, &message)
            .map_err(|_| PreviewError::Invalid)?;

        Ok(Self {
            project,
            thread: thread_id,
            command,
            message,
            prompt: prompt.to_owned(),
            provider_session: session_id(thread),
            run: RunId::new(format!("fixture-project:run:{scope}")),
            attempt: RunAttemptId::new(format!("fixture-project:attempt:{scope}")),
            root: NodeId::new(format!("fixture-project:root:{scope}")),
            provider_thread: ProviderThreadId::new(format!(
                "fixture-project:provider-thread:{thread}"
            )),
            checkpoint_scope: CheckpointScopeId::new(format!("fixture-project:checkpoint:{scope}")),
            instance: ProviderInstanceId::new(PREVIEW_INSTANCE),
            wire: false,
        })
    }

    pub(super) fn new_wire(
        project: Uuid,
        thread: Uuid,
        command: Uuid,
        prompt: &str,
    ) -> Result<Self, PreviewError> {
        let mut send = Self::new(project, thread, command, prompt)?;
        send.provider_thread =
            ProviderThreadId::new(format!("wire-acp:{}", send.provider_session.as_str()));
        send.wire = true;
        Ok(send)
    }

    pub(super) fn wire(&self) -> bool {
        self.wire
    }

    pub(super) fn wire_native_session_id(&self) -> String {
        format!("wire-preview-native:{}", self.thread_id().as_str())
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn thread_id(&self) -> &ThreadId {
        &self.thread
    }

    pub fn command_id(&self) -> &CommandId {
        self.command.command_id()
    }

    pub fn effect_id(&self) -> EffectId {
        EffectId::new(format!(
            "effect:{}:provider-turn.start:{}",
            self.command_id(),
            self.run
        ))
    }

    pub(super) fn target(&self) -> FirstSendIds<'_> {
        FirstSendIds {
            run: &self.run,
            attempt: &self.attempt,
            root: &self.root,
            provider_thread: &self.provider_thread,
            checkpoint_scope: &self.checkpoint_scope,
            instance: &self.instance,
        }
    }
}

pub(super) fn session_id(thread: Uuid) -> ProviderSessionId {
    ProviderSessionId::new(format!("fixture-project:provider-session:{thread}"))
}

pub(super) fn is_random_uuid(id: Uuid) -> bool {
    id.get_variant() == Variant::RFC4122 && id.get_version() == Some(Version::Random)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_retry_reuses_ids_and_other_thread_namespaces_the_same_command() {
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let command = Uuid::new_v4();
        let original = PreviewSend::new(project, thread, command, "first")
            .ok()
            .unwrap();
        let retry = PreviewSend::new(project, thread, command, "changed")
            .ok()
            .unwrap();
        let other = PreviewSend::new(project, Uuid::new_v4(), command, "first")
            .ok()
            .unwrap();
        assert_eq!(original.thread_id().as_str(), thread.to_string());
        assert_eq!(original.command_id(), retry.command_id());
        assert_eq!(original.effect_id(), retry.effect_id());
        assert_ne!(original.command_id(), other.command_id());
        assert_ne!(original.effect_id(), other.effect_id());
        assert_ne!(original.provider_session, other.provider_session);
    }

    #[test]
    fn rejects_invalid_scope_and_uses_prompt_byte_budget() {
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let command = Uuid::new_v4();
        assert!(PreviewSend::new(Uuid::nil(), thread, command, "text").is_err());
        assert!(PreviewSend::new(project, thread, command, "\u{feff} /help").is_err());
        assert!(PreviewSend::new(project, thread, command, "\0").is_err());
        assert!(PreviewSend::new(project, thread, command, &"é".repeat(256)).is_ok());
        assert!(PreviewSend::new(project, thread, command, &"é".repeat(257)).is_err());
    }
}
