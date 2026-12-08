//! Pure translation from the authenticated native-route input to the
//! existing single-thread ACP owner. This does not dispatch work.

use serde_json::json;
use sha2::{Digest, Sha256};

use super::{
    bound_acp_actor::BoundAcpOwnerSend,
    command::ServerCommand,
    ids::{CheckpointScopeId, CommandId, MessageId, NodeId, RunAttemptId, RunId, ThreadId},
    ordinary_text_dispatch::{MAX_ORDINARY_TEXT_BYTES, bind_ordinary_text_dispatch},
    provider::ModelSelection,
};
use crate::services::orchestration::db::{StoreError, Stored};

/// The route receives this from the provisioning side, not from HTTP.
/// The owner independently checks the configured model against live peer
/// confirmation before performing any Send.
pub struct BoundAcpHttpIntake {
    thread: ThreadId,
    model: ModelSelection,
}

impl BoundAcpHttpIntake {
    pub fn new(thread: ThreadId, model: ModelSelection) -> Self {
        Self { thread, model }
    }

    pub fn thread(&self) -> &ThreadId {
        &self.thread
    }

    pub fn send(&self, command: &CommandId, text: &str) -> Stored<BoundAcpOwnerSend> {
        validate_public_command(command)?;
        if text.len() > MAX_ORDINARY_TEXT_BYTES {
            return Err(refused());
        }
        let message = MessageId::new(self.internal_id("message", command));
        let decoded = ServerCommand::decode_client(&json!({
            "type": "message.dispatch",
            "commandId": command.as_str(),
            "threadId": self.thread.as_str(),
            "messageId": message.as_str(),
            "createdBy": "user",
            "creationSource": "web",
            "text": text,
            "attachments": [],
            "dispatchMode": {"type": "start_immediately"}
        }))
        .map_err(|_| refused())?;
        bind_ordinary_text_dispatch(&decoded, &self.thread, &message).map_err(|_| refused())?;
        Ok(BoundAcpOwnerSend {
            command: decoded,
            message,
            run: self.run_for(command)?,
            attempt: RunAttemptId::new(self.internal_id("attempt", command)),
            root: NodeId::new(self.internal_id("root", command)),
            checkpoint_scope: CheckpointScopeId::new(self.internal_id("checkpoint", command)),
            model: self.model.clone(),
        })
    }

    /// The candidate Run for a given Send; computing this does not imply
    /// the command was accepted or the Run exists.
    pub fn run_for(&self, send: &CommandId) -> Stored<RunId> {
        validate_public_command(send)?;
        Ok(RunId::new(self.internal_id("run", send)))
    }

    /// `current_run` must come from the route's trusted accepted-Send
    /// state, never from HTTP. The owner checks the exact current run again
    /// when consuming Stop.
    pub fn stop(&self, command: &CommandId, current_run: &RunId) -> Stored<ServerCommand> {
        validate_public_command(command)?;
        ServerCommand::decode_client(&json!({
            "type": "run.interrupt",
            "commandId": command.as_str(),
            "threadId": self.thread.as_str(),
            "runId": current_run.as_str()
        }))
        .map_err(|_| refused())
    }

    pub(super) fn internal_id(&self, kind: &str, command: &CommandId) -> String {
        let mut digest = Sha256::new();
        digest.update(b"t3-bound-acp-http-v1");
        for part in [kind, self.thread.as_str(), command.as_str()] {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }
        format!("bound-acp-{kind}-{:x}", digest.finalize())
    }
}

fn validate_public_command(command: &CommandId) -> Stored<()> {
    let id = command.as_str();
    if id.is_empty()
        || id.len() > 128
        || id.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') != id
        || id.chars().any(char::is_control)
    {
        return Err(refused());
    }
    Ok(())
}

fn refused() -> StoreError {
    StoreError("ACP HTTP command outside the isolated native intake".into())
}
