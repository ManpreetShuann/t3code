//! The command bodies the original web client sends, built field for field.
//!
//! Thread and message commands go through `orchestration.dispatchCommand`;
//! project changes go through `projects.mutate`, exactly as the original's
//! `packages/client-runtime/src/operations/commands.ts` does. A body is plain
//! JSON, so a test can compare it with the original's output.
//!
//! Source of each shape:
//! - `createThread`            -> `thread.create`
//! - `startThreadTurn`         -> `message.dispatch` (the existing-thread branch)
//! - `updateThreadMetadata`    -> `thread.metadata.update`
//! - `simpleThreadCommand`     -> `thread.archive`, `thread.unarchive`, `thread.settle`, `thread.pin`, `thread.unpin`
//! - `deleteThread`            -> `thread.delete`
//! - `mutateProject`           -> `projects.mutate` with `project.create`, `project.update`, `project.delete`
//! - `interruptThreadTurn`     -> `thread.stop` (servers that advertise `threadStop`)

use serde_json::{Map, Value, json};

use crate::app::logic::attachments::Delivery;
use uuid::Uuid;

pub(crate) const DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";
pub(crate) const MUTATE_PROJECT: &str = "projects.mutate";

/// The original names every command, message and thread with a UUID v4.
pub(crate) fn new_id() -> String {
    Uuid::new_v4().to_string()
}

/// The thread title the web client gives a thread before its first message.
pub(crate) const DEFAULT_THREAD_TITLE: &str = "New thread";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ThreadDefaults {
    pub(crate) model_selection: Value,
    pub(crate) runtime_mode: String,
    pub(crate) interaction_mode: String,
}

/// Pick the model a new thread starts on, in the order the web client's
/// settings resolve it: the project's own default, then the server's default
/// model selection, then the first ready provider's first model, and last the
/// server's own text-generation pick so a server with no provider list still
/// yields a well-formed selection.
pub(crate) fn resolve_thread_defaults(
    project_default: Option<&Value>,
    settings: &Value,
    config: &Value,
) -> Option<ThreadDefaults> {
    let usable = |value: &Value| {
        (value.get("instanceId").and_then(Value::as_str).is_some()
            && value.get("model").and_then(Value::as_str).is_some())
        .then(|| value.clone())
    };
    let from_provider = || {
        config
            .get("providers")?
            .as_array()?
            .iter()
            .filter(|provider| {
                provider.get("enabled").and_then(Value::as_bool) != Some(false)
                    && provider
                        .get("status")
                        .and_then(Value::as_str)
                        .is_none_or(|status| status == "ready")
            })
            .find_map(|provider| {
                let instance = provider.get("instanceId")?.as_str()?;
                let model = provider
                    .get("models")?
                    .as_array()?
                    .iter()
                    .find_map(|model| model.get("slug")?.as_str())?;
                Some(json!({"instanceId": instance, "model": model}))
            })
    };
    let model_selection = project_default
        .and_then(usable)
        .or_else(|| settings.get("defaultModelSelection").and_then(usable))
        .or_else(from_provider)
        .or_else(|| {
            settings
                .get("textGenerationModelSelection")
                .and_then(usable)
        })?;
    Some(ThreadDefaults {
        model_selection,
        runtime_mode: settings
            .get("defaultRuntimeMode")
            .and_then(Value::as_str)
            .unwrap_or("full-access")
            .to_owned(),
        interaction_mode: "default".to_owned(),
    })
}

/// `createThread`. The web composer's new-thread path sends no branch or worktree.
pub(crate) fn thread_create(
    command_id: &str,
    thread_id: &str,
    project_id: &str,
    title: &str,
    defaults: &ThreadDefaults,
) -> Value {
    json!({
        "type": "thread.create",
        "commandId": command_id,
        "createdBy": "user",
        "creationSource": "web",
        "threadId": thread_id,
        "projectId": project_id,
        "title": title,
        "modelSelection": defaults.model_selection,
        "runtimeMode": defaults.runtime_mode,
        "interactionMode": defaults.interaction_mode,
        "branch": null,
        "worktreePath": null,
    })
}

/// The first line of a first message, the way the web composer seeds a title.
pub(crate) fn title_seed(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let mut seed: String = line.chars().take(50).collect();
    if line.chars().count() > 50 {
        seed.push('…');
    }
    Some(seed)
}

/// `startThreadTurn` for an existing thread, dispatch mode `auto`: the send
/// starts immediately when the thread is idle and the server queues it
/// behind an active run.
pub(crate) fn message_dispatch(
    command_id: &str,
    thread_id: &str,
    message_id: &str,
    text: &str,
    title_seed: Option<&str>,
    model_selection: Option<&Value>,
) -> Value {
    message_dispatch_with(
        command_id,
        thread_id,
        message_id,
        text,
        title_seed,
        model_selection,
        &[],
        Delivery::Auto,
    )
}

/// `message.dispatch` with uploaded attachments and the chosen follow-up delivery.
pub(crate) fn message_dispatch_with(
    command_id: &str,
    thread_id: &str,
    message_id: &str,
    text: &str,
    title_seed: Option<&str>,
    model_selection: Option<&Value>,
    attachments: &[Value],
    delivery: Delivery,
) -> Value {
    let mut command = Map::new();
    command.insert("type".into(), json!("message.dispatch"));
    command.insert("commandId".into(), json!(command_id));
    command.insert("createdBy".into(), json!("user"));
    command.insert("creationSource".into(), json!("web"));
    command.insert("threadId".into(), json!(thread_id));
    command.insert("messageId".into(), json!(message_id));
    command.insert("text".into(), json!(text));
    command.insert("attachments".into(), json!(attachments));
    if let Some(seed) = title_seed {
        command.insert("titleSeed".into(), json!(seed));
    }
    if let Some(selection) = model_selection {
        command.insert("modelSelection".into(), selection.clone());
    }
    let (mode, intent) = delivery.wire();
    if let Some(intent) = intent {
        command.insert("deliveryIntent".into(), json!(intent));
    }
    command.insert("dispatchMode".into(), mode);
    Value::Object(command)
}

/// `updateThreadMetadata` with only a title.
pub(crate) fn thread_rename(command_id: &str, thread_id: &str, title: &str) -> Value {
    json!({
        "type": "thread.metadata.update",
        "commandId": command_id,
        "threadId": thread_id,
        "title": title,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ThreadAction {
    Archive,
    Unarchive,
    Settle,
    Pin,
    Unpin,
    Stop,
    MarkUnread,
}

impl ThreadAction {
    fn command_type(self) -> &'static str {
        match self {
            Self::Archive => "thread.archive",
            Self::Unarchive => "thread.unarchive",
            Self::Settle => "thread.settle",
            Self::Pin => "thread.pin",
            Self::Unpin => "thread.unpin",
            Self::Stop => "thread.stop",
            Self::MarkUnread => "thread.mark-unread",
        }
    }
}

/// `simpleThreadCommand` and the other commands that carry only a thread id.
pub(crate) fn thread_action(action: ThreadAction, command_id: &str, thread_id: &str) -> Value {
    json!({
        "type": action.command_type(),
        "commandId": command_id,
        "threadId": thread_id,
    })
}

/// `thread.snooze` with an ISO wake time.
pub(crate) fn thread_snooze(command_id: &str, thread_id: &str, snoozed_until: &str) -> Value {
    json!({
        "type": "thread.snooze",
        "commandId": command_id,
        "threadId": thread_id,
        "snoozedUntil": snoozed_until,
    })
}

/// `thread.unsnooze`; the contract requires the reason.
pub(crate) fn thread_unsnooze(command_id: &str, thread_id: &str) -> Value {
    json!({
        "type": "thread.unsnooze",
        "commandId": command_id,
        "threadId": thread_id,
        "reason": "user",
    })
}

/// `deleteThread`.
pub(crate) fn thread_delete(command_id: &str, thread_id: &str) -> Value {
    json!({
        "type": "thread.delete",
        "commandId": command_id,
        "threadId": thread_id,
    })
}

/// `createProject` with the fields the Add project dialog fills in.
pub(crate) fn project_create(
    command_id: &str,
    project_id: &str,
    title: &str,
    workspace_root: &str,
) -> Value {
    json!({
        "type": "project.create",
        "commandId": command_id,
        "projectId": project_id,
        "title": title,
        "workspaceRoot": workspace_root,
    })
}

/// `updateProject` with a new title.
pub(crate) fn project_rename(command_id: &str, project_id: &str, title: &str) -> Value {
    json!({
        "type": "project.update",
        "commandId": command_id,
        "projectId": project_id,
        "title": title,
    })
}

/// `deleteProject`: the project entry and its threads, never files on disk.
pub(crate) fn project_delete(command_id: &str, project_id: &str) -> Value {
    json!({"type": "project.delete", "commandId": command_id, "projectId": project_id})
}

/// `updateProject` with `pinned` or `archived`, the project menu's two toggles.
pub(crate) fn project_flag(command_id: &str, project_id: &str, flag: &str, on: bool) -> Value {
    json!({
        "type": "project.update",
        "commandId": command_id,
        "projectId": project_id,
        flag: on,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> ThreadDefaults {
        ThreadDefaults {
            model_selection: json!({"instanceId": "codex", "model": "gpt-5-codex"}),
            runtime_mode: "full-access".into(),
            interaction_mode: "default".into(),
        }
    }

    #[test]
    fn thread_create_is_the_original_s_body() {
        assert_eq!(
            thread_create("c", "t", "p", "New thread", &defaults()),
            json!({
                "type": "thread.create", "commandId": "c", "createdBy": "user",
                "creationSource": "web", "threadId": "t", "projectId": "p",
                "title": "New thread",
                "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
                "runtimeMode": "full-access", "interactionMode": "default",
                "branch": null, "worktreePath": null,
            })
        );
    }

    #[test]
    fn message_dispatch_carries_auto_delivery_and_only_the_optional_fields_given() {
        let selection = json!({"instanceId": "codex", "model": "m"});
        assert_eq!(
            message_dispatch("c", "t", "m", "hello", Some("hello"), Some(&selection)),
            json!({
                "type": "message.dispatch", "commandId": "c", "createdBy": "user",
                "creationSource": "web", "threadId": "t", "messageId": "m",
                "text": "hello", "attachments": [], "titleSeed": "hello",
                "modelSelection": selection, "deliveryIntent": "auto",
                "dispatchMode": {"type": "start_immediately"},
            })
        );
        let bare = message_dispatch("c", "t", "m", "again", None, None);
        assert!(bare.get("titleSeed").is_none() && bare.get("modelSelection").is_none());
    }

    #[test]
    fn simple_thread_commands_carry_only_their_ids() {
        for (action, name) in [
            (ThreadAction::Archive, "thread.archive"),
            (ThreadAction::Unarchive, "thread.unarchive"),
            (ThreadAction::Settle, "thread.settle"),
            (ThreadAction::Pin, "thread.pin"),
            (ThreadAction::Unpin, "thread.unpin"),
            (ThreadAction::Stop, "thread.stop"),
            (ThreadAction::MarkUnread, "thread.mark-unread"),
        ] {
            assert_eq!(
                thread_action(action, "c", "t"),
                json!({"type": name, "commandId": "c", "threadId": "t"})
            );
        }
        assert_eq!(
            thread_delete("c", "t"),
            json!({"type": "thread.delete", "commandId": "c", "threadId": "t"})
        );
        assert_eq!(
            thread_rename("c", "t", "New"),
            json!({"type": "thread.metadata.update", "commandId": "c", "threadId": "t", "title": "New"})
        );
    }

    #[test]
    fn project_mutations_carry_only_what_changed() {
        assert_eq!(
            project_create("c", "p", "App", "/work/app"),
            json!({"type": "project.create", "commandId": "c", "projectId": "p", "title": "App", "workspaceRoot": "/work/app"})
        );
        assert_eq!(project_delete("c", "p"), json!({"type": "project.delete", "commandId": "c", "projectId": "p"}));
        assert_eq!(
            project_flag("c", "p", "pinned", true),
            json!({"type": "project.update", "commandId": "c", "projectId": "p", "pinned": true})
        );
        assert_eq!(
            project_rename("c", "p", "Renamed"),
            json!({"type": "project.update", "commandId": "c", "projectId": "p", "title": "Renamed"})
        );
    }

    #[test]
    fn a_title_seed_is_the_first_non_empty_line_cut_at_fifty_characters() {
        assert_eq!(
            title_seed("\n  \n  Fix the build \nmore"),
            Some("Fix the build".into())
        );
        assert_eq!(title_seed("   "), None);
        let long = "x".repeat(60);
        let seed = title_seed(&long).unwrap();
        assert_eq!(seed.chars().count(), 51);
        assert!(seed.ends_with('…'));
    }

    #[test]
    fn the_model_for_a_new_thread_follows_the_settings_order() {
        let project = json!({"instanceId": "p", "model": "project-model"});
        let settings = json!({
            "defaultModelSelection": {"instanceId": "s", "model": "settings-model"},
            "textGenerationModelSelection": {"instanceId": "t", "model": "text-model"},
            "defaultRuntimeMode": "approval-required",
        });
        let config = json!({"providers": [
            {"instanceId": "off", "enabled": false, "models": [{"slug": "a"}]},
            {"instanceId": "down", "status": "error", "models": [{"slug": "b"}]},
            {"instanceId": "ok", "status": "ready", "models": [{"slug": "provider-model"}]},
        ]});
        let pick = |project: Option<&Value>, settings: &Value, config: &Value| {
            resolve_thread_defaults(project, settings, config)
                .unwrap()
                .model_selection["model"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(pick(Some(&project), &settings, &config), "project-model");
        assert_eq!(pick(None, &settings, &config), "settings-model");
        let no_default = json!({"defaultModelSelection": null, "textGenerationModelSelection": {"instanceId": "t", "model": "text-model"}});
        assert_eq!(pick(None, &no_default, &config), "provider-model");
        assert_eq!(
            pick(None, &no_default, &json!({"providers": []})),
            "text-model"
        );
        assert!(resolve_thread_defaults(None, &json!({}), &json!({})).is_none());
        assert_eq!(
            resolve_thread_defaults(None, &settings, &config)
                .unwrap()
                .runtime_mode,
            "approval-required"
        );
    }
}
