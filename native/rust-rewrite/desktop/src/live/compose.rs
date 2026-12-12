//! Sending from the composer with the controls under it: model, runtime mode
//! and interaction mode.
//!
//! The original sends the chosen model with the turn (`startThreadTurn`'s
//! `modelSelection`) and changes the two modes with their own commands
//! (`setThreadRuntimeMode`, `setThreadInteractionMode`) before it, only when
//! they differ from what the thread already has. A new thread carries all
//! three in `thread.create`.

use gpui::{Context, Task};
use serde_json::{Value, json};

use crate::app::logic::{
    attachments::{Attachment, Delivery},
    composer_logic::{InteractionMode, RuntimeMode},
    model_picker::ModelSelection,
    new_thread_workspace::{Launch, Workspace, launch_payload},
};

use super::{
    Actions,
    commands::{self, DEFAULT_THREAD_TITLE, ThreadDefaults},
    store::LiveStore,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ComposeOptions {
    pub(crate) model: Option<ModelSelection>,
    pub(crate) runtime_mode: Option<RuntimeMode>,
    pub(crate) interaction_mode: Option<InteractionMode>,
    pub(crate) attachments: Vec<Attachment>,
    pub(crate) delivery: Delivery,
    pub(crate) fresh_context: bool,
    /// Where a new thread works when that is not the project's checkout.
    pub(crate) workspace: Option<Workspace>,
}

pub(crate) fn runtime_mode_set(command_id: &str, thread_id: &str, mode: RuntimeMode) -> Value {
    json!({
        "type": "thread.runtime-mode.set",
        "commandId": command_id,
        "threadId": thread_id,
        "runtimeMode": mode.wire(),
    })
}

pub(crate) fn interaction_mode_set(
    command_id: &str,
    thread_id: &str,
    mode: InteractionMode,
) -> Value {
    json!({
        "type": "thread.interaction-mode.set",
        "commandId": command_id,
        "threadId": thread_id,
        "interactionMode": mode.wire(),
    })
}

/// The mode commands a send needs ahead of the message: one for each choice
/// that differs from what the thread has now.
pub(crate) fn mode_commands(
    thread_id: &str,
    thread: &Value,
    options: &ComposeOptions,
) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(mode) = options.runtime_mode
        && thread.get("runtimeMode").and_then(Value::as_str) != Some(mode.wire())
    {
        out.push(runtime_mode_set(&commands::new_id(), thread_id, mode));
    }
    if let Some(mode) = options.interaction_mode
        && thread.get("interactionMode").and_then(Value::as_str) != Some(mode.wire())
    {
        out.push(interaction_mode_set(&commands::new_id(), thread_id, mode));
    }
    out
}

/// The defaults a new thread starts with, overridden by what the composer chose.
pub(crate) fn apply_to_defaults(defaults: ThreadDefaults, options: &ComposeOptions) -> ThreadDefaults {
    ThreadDefaults {
        model_selection: options
            .model
            .as_ref()
            .map(ModelSelection::to_json)
            .unwrap_or(defaults.model_selection),
        runtime_mode: options
            .runtime_mode
            .map(|mode| mode.wire().to_owned())
            .unwrap_or(defaults.runtime_mode),
        interaction_mode: options
            .interaction_mode
            .map(|mode| mode.wire().to_owned())
            .unwrap_or(defaults.interaction_mode),
    }
}

pub(crate) const ATTACHMENT_ONLY_PROMPT: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";

fn prompt_for_send(text: &str, has_files: bool) -> Result<&str, String> {
    match text.trim() {
        "" if has_files => Ok(ATTACHMENT_ONLY_PROMPT),
        "" => Err("Write a message first.".to_owned()),
        prompt => Ok(prompt),
    }
}

impl Actions {
    pub(crate) async fn send_composed(
        &self,
        thread_id: &str,
        thread: &Value,
        text: &str,
        first_message: bool,
        options: &ComposeOptions,
    ) -> Result<u64, String> {
        let title = text.trim();
        let text = prompt_for_send(text, !options.attachments.is_empty())?;
        let uploaded = self.upload_attachments(&options.attachments).await?;
        for command in mode_commands(thread_id, thread, options) {
            self.dispatch(command).await?;
        }
        let seed = first_message.then(|| commands::title_seed(title)).flatten();
        let selection = options.model.as_ref().map(ModelSelection::to_json);
        let mut command = commands::message_dispatch_with(
            &commands::new_id(),
            thread_id,
            &commands::new_id(),
            text,
            seed.as_deref(),
            selection.as_ref(),
            &uploaded,
            if options.fresh_context && options.delivery == Delivery::Steer {
                Delivery::Queue
            } else {
                options.delivery
            },
        );
        if options.fresh_context {
            command["freshContext"] = json!(true);
        }
        self.dispatch(command).await
    }

    // Fork the latest stable point before dispatching the side question. Upload
    // first so a failed attachment cannot leave an empty fork behind.
    async fn fork_side_chat(
        &self,
        source: &str,
        thread: &Value,
        prompt: &str,
        options: &ComposeOptions,
    ) -> Result<String, String> {
        let attachments = self.upload_attachments(&options.attachments).await?;
        let id = commands::new_id();
        self.dispatch(json!({
            "type": "thread.fork", "commandId": commands::new_id(),
            "createdBy": "user", "creationSource": "web",
            "sourceThreadId": source, "targetThreadId": id,
            "sourcePoint": {"type": "latest_stable"}, "sideChat": true,
            "title": commands::title_seed(prompt).unwrap_or_else(|| "Side chat".to_owned()),
        })).await?;
        if !prompt.is_empty() || !attachments.is_empty() {
            for command in mode_commands(&id, thread, options) {
                self.dispatch(command).await?;
            }
            let selection = options.model.as_ref().map(ModelSelection::to_json);
            let text = if prompt.is_empty() {
                ATTACHMENT_ONLY_PROMPT
            } else {
                prompt
            };
            self.dispatch(commands::message_dispatch_with(
                &commands::new_id(), &id, &commands::new_id(), text, None, selection.as_ref(),
                &attachments, Delivery::Auto,
            )).await?;
        }
        Ok(id)
    }

    pub(crate) async fn start_thread_composed(
        &self,
        project_id: &str,
        project_default: Option<&Value>,
        text: &str,
        options: &ComposeOptions,
    ) -> Result<String, String> {
        // Validate and upload before the single launch RPC. An upload
        // failure must not leave an empty thread in the sidebar.
        let title = text.trim();
        let text = prompt_for_send(text, !options.attachments.is_empty())?;
        let seed = commands::title_seed(title).unwrap_or_else(|| DEFAULT_THREAD_TITLE.to_owned());
        let uploaded = self.upload_attachments(&options.attachments).await?;
        let defaults = apply_to_defaults(self.thread_defaults(project_default).await?, options);
        let thread_id = commands::new_id();
        let root = Workspace::Root { branch: None };
        let workspace = options.workspace.as_ref().unwrap_or(&root);
        let payload = launch_payload(&Launch {
            command_id: &commands::new_id(),
            thread_id: &thread_id,
            project_id,
            title_seed: &seed,
            model_selection: &defaults.model_selection,
            runtime_mode: &defaults.runtime_mode,
            interaction_mode: &defaults.interaction_mode,
            workspace,
            message_id: &commands::new_id(),
            text,
            attachments: &uploaded,
        });
        self.client
            .request("orchestration.launchThread", payload)
            .recv()
            .await
            .map(|_| thread_id)
            .map_err(launch_failure)
    }
}

/// A launch error nests its reason (`cause.cause`); the innermost message says what went wrong.
pub(crate) fn deepest_message(error: &Value) -> Option<String> {
    let inner = match error.get("cause") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(cause) => deepest_message(cause),
        None => None,
    };
    inner.or_else(|| error.get("message").and_then(Value::as_str).map(str::to_owned))
}

fn launch_failure(error: crate::rpc::RpcError) -> String {
    match &error {
        crate::rpc::RpcError::Failed(value) => deepest_message(value).unwrap_or_else(|| error.message()),
        _ => error.message(),
    }
}

impl LiveStore {
    /// Run the commands of a sidebar drop in order, stopping at the first the server refuses.
    pub(crate) fn dispatch_in_order(
        &mut self,
        commands: Vec<Value>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Task::ready(Err("The server is not connected.".to_owned()));
        };
        cx.spawn(async move |this, cx| {
            let mut result = Ok(());
            for command in commands {
                if let Err(error) = actions.dispatch(command).await {
                    result = Err(error);
                    break;
                }
            }
            let _ = this.update(cx, |store, cx| store.finish(&result, cx));
            result
        })
    }

    /// The composer's Send in the open thread, with its controls.
    pub(crate) fn send_composed(
        &mut self,
        text: String,
        options: ComposeOptions,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let (Some(actions), Some(thread_id)) = (self.actions(), self.selected.clone()) else {
            return Task::ready(Err("The server is not connected.".to_owned()));
        };
        let entry = self.shell.thread(&thread_id);
        let thread = entry.map(|entry| entry.raw.clone()).unwrap_or(Value::Null);
        let first = self.thread.as_ref().is_none_or(|model| {
            model.rows().is_empty()
                && entry.is_none_or(|row| row.title == DEFAULT_THREAD_TITLE)
        });
        if let Some(prompt) = crate::app::logic::composer_logic::parse_side_chat_command(&text) {
            return cx.spawn(async move |this, cx| {
                let created = actions.fork_side_chat(&thread_id, &thread, &prompt, &options).await;
                let result = created.as_ref().map(|_| ()).map_err(Clone::clone);
                let _ = this.update(cx, |store, cx| {
                    if let Ok(id) = created && store.selected.as_ref() == Some(&thread_id) {
                        store.select_thread(id, cx);
                    }
                    store.finish(&result, cx);
                });
                result
            });
        }
        cx.spawn(async move |this, cx| {
            let result = actions
                .send_composed(&thread_id, &thread, &text, first, &options)
                .await
                .map(|_| ());
            let _ = this.update(cx, |store, cx| store.finish(&result, cx));
            result
        })
    }

    /// A new thread in `project_id` that starts with the composer's choices.
    pub(crate) fn new_thread_composed(
        &mut self,
        project_id: String,
        text: String,
        options: ComposeOptions,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let Some(actions) = self.actions() else {
            return Task::ready(Err("The server is not connected.".to_owned()));
        };
        let default = self
            .shell
            .project(&project_id)
            .and_then(|project| project.default_model_selection.clone());
        cx.spawn(async move |this, cx| {
            let created = actions
                .start_thread_composed(&project_id, default.as_ref(), &text, &options)
                .await;
            let result = created.as_ref().map(|_| ()).map_err(Clone::clone);
            let _ = this.update(cx, |store, cx| {
                if let Ok(id) = created {
                    store.select_thread(id, cx);
                }
                store.finish(&result, cx);
            });
            result
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_launch_error_reports_its_innermost_reason() {
        let error = json!({
            "message": "Failed to launch thread",
            "cause": {"message": "Thread launch c failed during prepare-worktree.", "cause": {"message": "git said no"}},
        });
        assert_eq!(super::deepest_message(&error).as_deref(), Some("git said no"));
        assert_eq!(super::deepest_message(&json!({"message": "plain"})).as_deref(), Some("plain"));
        let nested = json!({"message": "m", "cause": {"name": "X", "message": "x", "cause": "text"}});
        assert_eq!(super::deepest_message(&nested).as_deref(), Some("text"));
    }

    use super::*;

    fn options() -> ComposeOptions {
        ComposeOptions {
            model: Some(ModelSelection {
                instance_id: "codex".into(),
                model: "gpt-5".into(),
            }),
            runtime_mode: Some(RuntimeMode::FullAccess),
            interaction_mode: Some(InteractionMode::Plan),
            ..Default::default()
        }
    }

    #[test]
    fn the_mode_commands_are_the_originals() {
        assert_eq!(
            runtime_mode_set("c", "t", RuntimeMode::ApprovalRequired),
            json!({"type": "thread.runtime-mode.set", "commandId": "c", "threadId": "t",
                   "runtimeMode": "approval-required"})
        );
        assert_eq!(
            interaction_mode_set("c", "t", InteractionMode::Plan),
            json!({"type": "thread.interaction-mode.set", "commandId": "c", "threadId": "t",
                   "interactionMode": "plan"})
        );
    }

    #[test]
    fn a_send_changes_only_the_modes_that_differ_from_the_thread() {
        let thread = json!({"runtimeMode": "full-access", "interactionMode": "default"});
        let sent = mode_commands("t", &thread, &options());
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["type"], "thread.interaction-mode.set");
        let same = json!({"runtimeMode": "full-access", "interactionMode": "plan"});
        assert!(mode_commands("t", &same, &options()).is_empty());
        let unset = mode_commands("t", &Value::Null, &options());
        assert_eq!(unset.len(), 2);
        assert!(mode_commands("t", &Value::Null, &ComposeOptions::default()).is_empty());
    }

    #[test]
    fn a_new_thread_takes_the_composer_choices_over_the_defaults() {
        let defaults = ThreadDefaults {
            model_selection: json!({"instanceId": "claudeAgent", "model": "sonnet"}),
            runtime_mode: "approval-required".into(),
            interaction_mode: "default".into(),
        };
        let chosen = apply_to_defaults(defaults.clone(), &options());
        assert_eq!(
            chosen.model_selection,
            json!({"instanceId": "codex", "model": "gpt-5"})
        );
        assert_eq!(chosen.runtime_mode, "full-access");
        assert_eq!(chosen.interaction_mode, "plan");
        assert_eq!(apply_to_defaults(defaults.clone(), &ComposeOptions::default()), defaults);
    }
}

#[test]
fn attachment_only_dispatch_uses_the_shared_bootstrap_prompt() {
    assert!(prompt_for_send("  ", false).is_err());
    assert_eq!(prompt_for_send("  ", true).unwrap(), ATTACHMENT_ONLY_PROMPT);
    assert_eq!(prompt_for_send("  read this  ", true).unwrap(), "read this");
}
