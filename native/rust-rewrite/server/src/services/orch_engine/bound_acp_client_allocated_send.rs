//! Binding for the one client-allocated Send on the explicitly generated
//! in-process text fixture. It grants no transport or database capability.

use serde_json::Value;
use uuid::{Uuid, Variant, Version};

use super::{
    BoundAcpOwnerSend, OriginalDispatchScope, ProviderInstanceId, ServerCommand, Stored, refused,
};
use crate::services::orch_engine::ids::ProjectId;

const SYNTHETIC_INSTANCE: &str = "dormant-shell-scratch";
const SYNTHETIC_MODEL: &str = "inert-dormant-model";
// Must not exceed the in-process text echo peer's cap.
const MAX_GENERATED_TEXT_BYTES: usize = 2 * 1024;

impl OriginalDispatchScope {
    pub(in crate::services::orch_engine) fn supports_generated_client_send(
        &self,
        project: &ProjectId,
    ) -> bool {
        let project = project.as_str();
        let thread = self.thread.as_str();
        project != thread
            && canonical_v4(project)
            && canonical_v4(thread)
            && self
                .model
                .get("instanceId")
                .and_then(serde_json::Value::as_str)
                == Some(SYNTHETIC_INSTANCE)
            && self.model.get("model").and_then(serde_json::Value::as_str) == Some(SYNTHETIC_MODEL)
    }

    pub(in crate::services::orch_engine) fn bind_generated_client_message(
        &self,
        project: &ProjectId,
        command: ServerCommand,
    ) -> Stored<BoundAcpOwnerSend> {
        let id = command.command_id();
        let message = command.str_field("messageId").map_err(|_| refused())?;
        let text = command.str_field("text").map_err(|_| refused())?;
        let reserved = [
            self.command.as_str(),
            self.thread.as_str(),
            project.as_str(),
        ];
        if !self.supports_generated_client_send(project)
            || command.thread_id() != &self.thread
            || id.as_str() == message
            || reserved.contains(&id.as_str())
            || reserved.contains(&message)
            || !canonical_v4(id.as_str())
            || !canonical_v4(message)
            || command.str_field("creationSource").ok() != Some("web")
            || text.len() > MAX_GENERATED_TEXT_BYTES
        {
            return Err(refused());
        }
        let id = id.clone();
        let command = plain_generated_command(command, &self.model)?;
        // Reuse the original positive input proof and deterministic internal
        // run/attempt/checkpoint derivation with just the validated command ID.
        Self::new(
            id.clone(),
            self.thread.clone(),
            &ProviderInstanceId::new(SYNTHETIC_INSTANCE),
            self.model.clone(),
        )?
        .bind(command)
    }
}

// Stock composer puts these hints on ordinary Send, even though this one
// existing-thread fixture never updates the title or changes the provider.
// Discard only validated stock hints before the shared minimal command binder;
// the actor separately remembers the full validated request on exact retry.
fn plain_generated_command(
    command: ServerCommand,
    model: &serde_json::Map<String, Value>,
) -> Stored<ServerCommand> {
    let body = command.body();
    let title = body.get("titleSeed");
    let selection = body.get("modelSelection");
    let intent = body.get("deliveryIntent");
    if title.is_none() && selection.is_none() && intent.is_none() {
        return Ok(command);
    }
    if !title.and_then(Value::as_str).is_some_and(|title| {
        !title.is_empty()
            && title.len() <= 512
            && title.trim() == title
            && !title.chars().any(char::is_control)
    }) || selection.and_then(Value::as_object) != Some(model)
        || intent.is_some_and(|intent| intent.as_str() != Some("auto"))
    {
        return Err(refused());
    }
    let mut payload = command.to_payload();
    let object = payload.as_object_mut().ok_or_else(refused)?;
    for hint in ["titleSeed", "modelSelection", "deliveryIntent"] {
        object.remove(hint);
    }
    ServerCommand::decode_client(&payload).map_err(|_| refused())
}

fn canonical_v4(raw: &str) -> bool {
    Uuid::parse_str(raw).is_ok_and(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.hyphenated().to_string() == raw
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::ids::{CommandId, ThreadId};
    use serde_json::json;

    #[test]
    fn one_generated_client_send_requires_distinct_canonical_local_ids() {
        let uuid = || Uuid::new_v4().hyphenated().to_string();
        let offered = uuid();
        let thread = uuid();
        let project = ProjectId::new(uuid());
        let command = uuid();
        let message = uuid();
        let scope = OriginalDispatchScope::new(
            CommandId::new(&offered),
            ThreadId::new(&thread),
            &ProviderInstanceId::new(SYNTHETIC_INSTANCE),
            json!({"instanceId":SYNTHETIC_INSTANCE,"model":SYNTHETIC_MODEL})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
        let body = json!({
            "type":"message.dispatch","commandId":command,"threadId":thread,"messageId":message,
            "createdBy":"user","creationSource":"web","text":"One bounded prompt",
            "attachments":[],"dispatchMode":{"type":"start_immediately"}
        });
        let bind = |data: serde_json::Value| {
            ServerCommand::decode_client(&data)
                .ok()
                .and_then(|data| scope.bind_generated_client_message(&project, data).ok())
        };
        let send = bind(body.clone()).unwrap();
        assert_eq!(send.command.to_payload(), body);
        assert_eq!(send.run, bind(body.clone()).unwrap().run);
        assert!(
            scope
                .bind(ServerCommand::decode_client(&body).unwrap())
                .is_err()
        );
        let mut stock = body.clone();
        stock["titleSeed"] = json!("One bounded prompt");
        stock["modelSelection"] = json!({"instanceId":SYNTHETIC_INSTANCE,"model":SYNTHETIC_MODEL});
        stock["deliveryIntent"] = json!("auto");
        assert_eq!(bind(stock.clone()).unwrap().command.to_payload(), body);
        for (key, value) in [
            ("titleSeed", json!("  ")),
            (
                "modelSelection",
                json!({"instanceId":SYNTHETIC_INSTANCE,"model":"another"}),
            ),
            ("deliveryIntent", json!("queue")),
            ("freshContext", json!(true)),
            ("creationSource", json!("mobile")),
        ] {
            let mut outside = stock.clone();
            outside[key] = value;
            assert!(bind(outside).is_none(), "accepted stock outlier {key}");
        }
        for (key, val) in [
            ("commandId", json!(offered)),
            ("commandId", json!(project.as_str())),
            (
                "commandId",
                body["commandId"].as_str().unwrap().to_uppercase().into(),
            ),
            ("messageId", body["commandId"].clone()),
            ("messageId", json!(thread)),
            ("messageId", json!(project.as_str())),
            ("text", json!("x".repeat(MAX_GENERATED_TEXT_BYTES + 1))),
            ("text", json!("/plan")),
            ("attachments", json!([{}])),
            ("threadId", json!(uuid())),
        ] {
            let mut bad = body.clone();
            bad[key] = val;
            assert!(bind(bad).is_none(), "accepted {key}");
        }
    }
}
