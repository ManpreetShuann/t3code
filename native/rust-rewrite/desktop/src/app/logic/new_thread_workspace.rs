//! Where a new thread works, and the `orchestration.launchThread` request that starts it in a new
//! worktree, after `startThreadTurn`'s bootstrap in `packages/client-runtime/src/operations/commands.ts`.

use serde_json::{Value, json};

/// A new thread's workspace choice from the branch strip. `None` keeps the plain
/// `thread.create` path that starts in the project's checkout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Workspace {
    /// A new worktree cut from `base_ref`, from the remote branch when `start_from_origin`.
    NewWorktree { base_ref: String, start_from_origin: bool },
}

impl Workspace {
    /// The `workspaceStrategy` of `OrchestrationV2ThreadLaunchInput`.
    pub(crate) fn strategy(&self) -> Value {
        match self {
            Self::NewWorktree { base_ref, start_from_origin } => {
                let mut strategy = json!({"type": "worktree", "baseRef": base_ref});
                if *start_from_origin {
                    strategy["startFromOrigin"] = json!(true);
                }
                strategy
            }
        }
    }
}

pub(crate) struct Launch<'a> {
    pub(crate) command_id: &'a str,
    pub(crate) thread_id: &'a str,
    pub(crate) project_id: &'a str,
    pub(crate) title_seed: &'a str,
    pub(crate) model_selection: &'a Value,
    pub(crate) runtime_mode: &'a str,
    pub(crate) interaction_mode: &'a str,
    pub(crate) workspace: &'a Workspace,
    pub(crate) message_id: &'a str,
    pub(crate) text: &'a str,
    pub(crate) attachments: &'a [Value],
}

/// The `orchestration.launchThread` payload for a first message in a new worktree.
pub(crate) fn launch_payload(launch: &Launch<'_>) -> Value {
    json!({
        "commandId": launch.command_id,
        "creationSource": "web",
        "threadId": launch.thread_id,
        "projectId": launch.project_id,
        "title": launch.title_seed,
        "generateTitle": true,
        "modelSelection": launch.model_selection,
        "runtimeMode": launch.runtime_mode,
        "interactionMode": launch.interaction_mode,
        "workspaceStrategy": launch.workspace.strategy(),
        "initialMessage": {
            "messageId": launch.message_id,
            "text": launch.text,
            "attachments": launch.attachments,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_strategy_names_the_base_and_only_sets_origin_when_asked() {
        let local = Workspace::NewWorktree { base_ref: "main".into(), start_from_origin: false };
        assert_eq!(local.strategy(), json!({"type": "worktree", "baseRef": "main"}));
        let remote = Workspace::NewWorktree { base_ref: "origin/dev".into(), start_from_origin: true };
        assert_eq!(
            remote.strategy(),
            json!({"type": "worktree", "baseRef": "origin/dev", "startFromOrigin": true})
        );
    }

    #[test]
    fn the_launch_carries_the_first_message_and_a_generated_title() {
        let model = json!({"instanceId": "codex", "model": "gpt"});
        let workspace = Workspace::NewWorktree { base_ref: "main".into(), start_from_origin: false };
        let payload = launch_payload(&Launch {
            command_id: "c",
            thread_id: "t",
            project_id: "p",
            title_seed: "Fix it",
            model_selection: &model,
            runtime_mode: "approval-required",
            interaction_mode: "default",
            workspace: &workspace,
            message_id: "m",
            text: "Fix it now",
            attachments: &[],
        });
        assert_eq!(payload["generateTitle"], json!(true));
        assert_eq!(payload["workspaceStrategy"]["type"], "worktree");
        assert_eq!(payload["initialMessage"]["messageId"], "m");
        assert_eq!(payload["initialMessage"]["attachments"], json!([]));
        assert_eq!(payload["modelSelection"], model);
    }
}
