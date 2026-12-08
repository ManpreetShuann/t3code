//! Pure first-message launch intake for the private, already authenticated
//! client-create socket. No registration, admission, or provider activity.

use super::{
    ClientThreadCreateScope, LaunchMethod, LaunchModel, LaunchWorkspace, MAX_FRAME, RequestTag,
    ServerCommand, failure, present, valid_id,
};
use crate::services::orch_engine::{
    ids::MessageId, ordinary_text_dispatch::MAX_ORDINARY_TEXT_BYTES,
};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use uuid::{Uuid, Variant};

pub(super) struct FirstMessageLaunch {
    pub(super) request_id: Value,
    pub(super) create: ServerCommand,
    pub(super) message: MessageId,
    pub(super) text: String,
    pub(super) payload: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "_tag")]
    _kind: RequestTag,
    id: Value,
    #[serde(rename = "tag")]
    _method: LaunchMethod,
    payload: Payload,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    command_id: String,
    creation_source: Option<String>,
    thread_id: Option<String>,
    #[serde(default)]
    reuse_existing_thread: bool,
    project_id: String,
    title: String,
    #[serde(default)]
    generate_title: bool,
    model_selection: LaunchModel,
    runtime_mode: String,
    interaction_mode: String,
    workspace_strategy: LaunchWorkspace,
    initial_message: InitialMessage,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InitialMessage {
    message_id: Option<String>,
    text: String,
    #[serde(default, deserialize_with = "present")]
    context: bool,
    // Mandatory on the pinned original request. Reject every nonempty list,
    // including null/malformed entries, without attempting asset treatment.
    attachments: Vec<IgnoredAny>,
}

/// A successful decode only constructs the exact command and message for the
/// later trusted owner. It cannot admit anything. A well-formed but unoffered
/// launch gets an original typed failure; malformed/non-launch frames return
/// None. The empty-launch decoder must continue to refuse any initialMessage.
pub(super) fn decode_first_message_launch(
    raw: &str,
    scope: &ClientThreadCreateScope,
    client_allocated: bool,
) -> Option<Result<FirstMessageLaunch, Value>> {
    if raw.len() > MAX_FRAME || !raw.trim_start().starts_with('{') {
        return None;
    }
    let Request { id, payload, .. } = serde_json::from_str(raw).ok()?;
    if !valid_id(&id) || !identifier(&payload.command_id) || !identifier(&payload.project_id) {
        return None;
    }
    Some(match payload.check(scope, client_allocated) {
        None => Err(failure(
            &id,
            json!({
                "_tag": "OrchestrationV2ThreadLaunchError",
                "commandId": payload.command_id,
                "projectId": payload.project_id,
                "message": "Only the offered root launch with one plain first message is available.",
            }),
        )),
        Some((create, message)) => {
            // Preserve the strictly validated pre-normalization payload only.
            // The transport request ID and trace metadata can change on retry.
            let original = if client_allocated {
                Some(
                    serde_json::from_str::<Value>(raw)
                        .ok()?
                        .get("payload")?
                        .clone(),
                )
            } else {
                None
            };
            Ok(FirstMessageLaunch {
                request_id: id,
                create,
                message,
                text: payload.initial_message.text,
                payload: original,
            })
        }
    })
}

impl Payload {
    fn check(
        &self,
        scope: &ClientThreadCreateScope,
        client_allocated: bool,
    ) -> Option<(ServerCommand, MessageId)> {
        let instance = self
            .model_selection
            .instance_id
            .as_deref()
            .or(self.model_selection.provider.as_deref())?;
        let source = self.creation_source.as_deref().unwrap_or("web");
        let thread = self.thread_id.as_deref()?;
        let initial = &self.initial_message;
        let message_id = initial.message_id.as_deref()?;
        let trimmed = initial
            .text
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');

        let reserved = [
            scope.command.as_str(),
            scope.launch_command.as_str(),
            scope.project.as_str(),
            scope.thread.as_str(),
            scope.instance.as_str(),
        ];
        let command = self.command_id.as_str();
        let exact_ids = if client_allocated {
            [command, thread, message_id]
                .into_iter()
                .all(|id| canonical_v4(id) && !reserved.contains(&id))
                && command != thread
                && command != message_id
                && thread != message_id
                && self.model_selection.instance_id.as_deref() == Some(scope.instance.as_str())
                && self.model_selection.provider.is_none()
        } else {
            command == scope.launch_command.as_str()
                && thread == scope.thread.as_str()
                && canonical_uuid(message_id)
                && !reserved[..4].contains(&message_id)
        };

        if !exact_ids
            || self.project_id != scope.project.as_str()
            || self.reuse_existing_thread
            || self.generate_title
            || instance != scope.instance.as_str()
            || self.model_selection.model != scope.model
            || self.model_selection.options
            || self.runtime_mode != "approval-required"
            || !matches!(source, "web" | "mobile")
            || !matches!(self.interaction_mode.as_str(), "default" | "plan")
            || !matches!(
                self.workspace_strategy,
                LaunchWorkspace::Root { branch: false }
            )
            || initial.context
            || !initial.attachments.is_empty()
            || initial.text.len() > MAX_ORDINARY_TEXT_BYTES
            || trimmed.is_empty()
            || trimmed.starts_with('/')
            || initial
                .text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return None;
        }

        // The original launch request has no authored createdBy field. Like
        // the original service, derive user authorship from this admitted
        // scoped lane, never from a caller-provided actor field.
        let create = ServerCommand::decode_client(&json!({
            "type": "thread.create",
            "commandId": command,
            "projectId": scope.project,
            "threadId": thread,
            "title": self.title,
            "modelSelection": {"instanceId": instance, "model": self.model_selection.model},
            "createdBy": "user",
            "creationSource": source,
            "runtimeMode": self.runtime_mode,
            "interactionMode": self.interaction_mode,
            "branch": null,
            "worktreePath": null,
        }))
        .ok()?;
        Some((create, MessageId::new(message_id)))
    }
}

fn canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| id.hyphenated().to_string() == value)
}

fn canonical_v4(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| {
        id.get_version_num() == 4
            && id.get_variant() == Variant::RFC4122
            && id.hyphenated().to_string() == value
    })
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value == value.trim()
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateIntake;

    const MESSAGE: &str = "c31a3b28-5bc1-46c8-bf53-322abcbcfe35";
    const TEXT: &str = "  Keep original spacing.\nSecond line.  ";

    fn original(scope: &ClientThreadCreateScope) -> Value {
        json!({
            "_tag": "Request", "id": "client-1", "tag": "orchestration.launchThread", "headers": [],
            "payload": {
                "commandId": scope.launch_command, "creationSource": "web",
                "threadId": scope.thread, "projectId": scope.project, "title": "Private root",
                "generateTitle": false, "modelSelection": {"instanceId": scope.instance, "model": scope.model},
                "runtimeMode": "approval-required", "interactionMode": "default",
                "workspaceStrategy": {"type": "root"},
                "initialMessage": {"messageId": MESSAGE, "text": TEXT, "attachments": []},
            },
        })
    }

    #[test]
    fn pinned_private_first_message_launch_admits_only_exact_safe_wire() {
        let (intake, _actor) = ClientThreadCreateIntake::new().unwrap();
        let scope = intake.scope();
        let frame = original(scope);
        let bound = decode_first_message_launch(&frame.to_string(), scope, false)
            .unwrap()
            .unwrap();
        assert_eq!(bound.request_id, "client-1");
        assert_eq!(bound.create.command_id(), &scope.launch_command);
        assert_eq!(bound.create.thread_id(), &scope.thread);
        assert_eq!(bound.create.field("createdBy"), Some(&json!("user")));
        assert_eq!(bound.message.as_str(), MESSAGE);
        assert_eq!(bound.text, TEXT);
        assert!(bound.payload.is_none());

        for (pointer, value) in [
            ("/payload/commandId", json!(scope.command)),
            ("/payload/threadId", json!("some-other-thread")),
            ("/payload/projectId", json!("some-other-project")),
            ("/payload/creationSource", json!("mcp")),
            ("/payload/runtimeMode", json!("full-access")),
            ("/payload/modelSelection/model", json!("some-other-model")),
            ("/payload/generateTitle", json!(true)),
            (
                "/payload/workspaceStrategy",
                json!({"type":"root","branch":"main"}),
            ),
            ("/payload/initialMessage/attachments", json!([null])),
            ("/payload/initialMessage/messageId", json!(scope.thread)),
            ("/payload/initialMessage/text", json!("/action")),
            ("/payload/initialMessage/text", json!("\u{feff}\t  ")),
        ] {
            let mut changed = frame.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            let Some(Err(response)) =
                decode_first_message_launch(&changed.to_string(), scope, false)
            else {
                panic!("not refused: {pointer}");
            };
            assert_eq!(response["requestId"], "client-1");
            assert_eq!(response["exit"]["_tag"], "Failure");
            assert_eq!(
                response["exit"]["cause"][0]["error"]["_tag"],
                "OrchestrationV2ThreadLaunchError"
            );
        }

        let mut contextual = frame.clone();
        contextual["payload"]["initialMessage"]["context"] = Value::Null;
        assert!(matches!(
            decode_first_message_launch(&contextual.to_string(), scope, false),
            Some(Err(_))
        ));
        let mut missing_message_id = frame.clone();
        missing_message_id["payload"]["initialMessage"]
            .as_object_mut()
            .unwrap()
            .remove("messageId");
        assert!(matches!(
            decode_first_message_launch(&missing_message_id.to_string(), scope, false),
            Some(Err(_))
        ));

        let raw = frame.to_string();
        let duplicate = raw.replacen("\"text\":", "\"text\":\"first\",\"text\":", 1);
        assert!(decode_first_message_launch(&duplicate, scope, false).is_none());
        let mut spoofed_actor = frame.clone();
        spoofed_actor["payload"]["createdBy"] = json!("user");
        assert!(decode_first_message_launch(&spoofed_actor.to_string(), scope, false).is_none());
        let mut without = frame.clone();
        without["payload"]
            .as_object_mut()
            .unwrap()
            .remove("initialMessage");
        assert!(decode_first_message_launch(&without.to_string(), scope, false).is_none());
        assert!(
            decode_first_message_launch(&format!("{raw}{}", " ".repeat(MAX_FRAME)), scope, false)
                .is_none()
        );
    }

    #[test]
    fn client_allocated_root_launch_requires_distinct_scope_bound_canonical_ids() {
        const COMMAND: &str = "2d172cea-1bf7-437b-ae29-2b1e9ce5054a";
        const THREAD: &str = "86ad5101-8370-4d11-84c4-5554fc00a04e";
        let (intake, _actor) = ClientThreadCreateIntake::new().unwrap();
        let scope = intake.scope();
        let offered = original(scope);
        let mut frame = offered.clone();
        frame["payload"]["commandId"] = json!(COMMAND);
        frame["payload"]["threadId"] = json!(THREAD);

        let launch = decode_first_message_launch(&frame.to_string(), scope, true)
            .unwrap()
            .unwrap();
        assert_eq!(launch.create.command_id().as_str(), COMMAND);
        assert_eq!(launch.create.thread_id().as_str(), THREAD);
        assert_eq!(launch.message.as_str(), MESSAGE);
        assert_eq!(launch.text, TEXT);
        assert_eq!(launch.payload.as_ref(), Some(&frame["payload"]));
        assert!(matches!(
            decode_first_message_launch(&frame.to_string(), scope, false),
            Some(Err(_))
        ));
        assert!(matches!(
            decode_first_message_launch(&offered.to_string(), scope, true),
            Some(Err(_))
        ));

        for (pointer, value) in [
            ("/payload/commandId", json!(scope.command)),
            ("/payload/commandId", json!(scope.launch_command)),
            ("/payload/commandId", json!(scope.project)),
            ("/payload/commandId", json!(THREAD)),
            ("/payload/commandId", json!(COMMAND.to_uppercase())),
            ("/payload/threadId", json!(scope.thread)),
            (
                "/payload/threadId",
                json!("86ad5101-8370-5d11-84c4-5554fc00a04e"),
            ),
            (
                "/payload/threadId",
                json!("86ad5101-8370-4d11-74c4-5554fc00a04e"),
            ),
            ("/payload/initialMessage/messageId", json!(THREAD)),
            ("/payload/initialMessage/messageId", json!(COMMAND)),
            ("/payload/projectId", json!("foreign")),
            (
                "/payload/modelSelection",
                json!({"provider":scope.instance,"model":scope.model}),
            ),
            (
                "/payload/modelSelection",
                json!({"instanceId":scope.instance,"provider":"foreign","model":scope.model}),
            ),
            (
                "/payload/modelSelection",
                json!({"instanceId":scope.instance,"model":"foreign"}),
            ),
            ("/payload/generateTitle", json!(true)),
            ("/payload/runtimeMode", json!("full-access")),
            (
                "/payload/workspaceStrategy",
                json!({"type":"root","branch":null}),
            ),
            ("/payload/initialMessage/attachments", json!([null])),
        ] {
            let mut changed = frame.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(
                matches!(
                    decode_first_message_launch(&changed.to_string(), scope, true),
                    Some(Err(_))
                ),
                "not refused: {pointer}",
            );
        }
    }
}
