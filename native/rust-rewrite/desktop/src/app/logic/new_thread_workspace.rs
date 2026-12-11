//! Where a new thread works, and the `orchestration.launchThread` request that starts it in a new
//! worktree, after `startThreadTurn`'s bootstrap in `packages/client-runtime/src/operations/commands.ts`.

use serde_json::{Value, json};

/// A new thread's workspace choice from the branch strip. `None` keeps the plain
/// `thread.create` path that starts in the project's checkout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Workspace {
    /// The project's own checkout, launched with its first message in one call.
    Root { branch: Option<String> },
    /// A new worktree cut from `base_ref`, from the remote branch when `start_from_origin`.
    NewWorktree { base_ref: String, start_from_origin: bool },
    /// A checkout that exists already, such as the worktree prepared for a pull request.
    ExistingWorktree { path: String, branch: Option<String> },
}

impl Workspace {
    /// The `workspaceStrategy` of `OrchestrationV2ThreadLaunchInput`.
    pub(crate) fn strategy(&self) -> Value {
        match self {
            Self::Root { branch } => {
                let mut strategy = json!({"type": "root"});
                if let Some(branch) = branch {
                    strategy["branch"] = json!(branch);
                }
                strategy
            }
            Self::NewWorktree { base_ref, start_from_origin } => {
                let mut strategy = json!({"type": "worktree", "baseRef": base_ref});
                if *start_from_origin {
                    strategy["startFromOrigin"] = json!(true);
                }
                strategy
            }
            Self::ExistingWorktree { path, branch } => {
                let mut strategy = json!({"type": "existing_worktree", "worktreePath": path});
                if let Some(branch) = branch {
                    strategy["branch"] = json!(branch);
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

/// How `git.preparePullRequestThread` leaves the pull request's branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PullRequestMode {
    Local,
    Worktree,
}

impl PullRequestMode {
    fn wire(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Worktree => "worktree",
        }
    }
}

pub(crate) fn prepare_pull_request_payload(cwd: &str, reference: &str, mode: PullRequestMode) -> Value {
    json!({"cwd": cwd, "reference": reference, "mode": mode.wire()})
}

pub(crate) fn resolve_pull_request_payload(cwd: &str, reference: &str) -> Value {
    json!({"cwd": cwd, "reference": reference})
}

/// A `GitResolvedPullRequest`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PullRequest {
    pub(crate) number: u64,
    pub(crate) title: String,
    pub(crate) head_branch: String,
    pub(crate) base_branch: String,
    pub(crate) state: String,
}

impl PullRequest {
    /// From a reply holding `pullRequest`, as `git.resolvePullRequest` and
    /// `git.preparePullRequestThread` both answer.
    pub(crate) fn from_reply(reply: &Value) -> Option<Self> {
        let pull = reply.get("pullRequest")?;
        let text = |name: &str| pull.get(name).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            number: pull.get("number")?.as_u64()?,
            title: text("title")?,
            head_branch: text("headBranch")?,
            base_branch: text("baseBranch")?,
            state: text("state")?,
        })
    }

    pub(crate) fn summary(&self) -> String {
        format!("#{} {}", self.number, self.title)
    }

    pub(crate) fn route(&self) -> String {
        format!("{} into {} ({})", self.head_branch, self.base_branch, self.state)
    }
}

/// What the worktree a pull request was prepared in means for the next thread.
pub(crate) fn prepared_workspace(reply: &Value) -> Option<Workspace> {
    let path = reply.get("worktreePath").and_then(Value::as_str)?;
    Some(Workspace::ExistingWorktree {
        path: path.to_owned(),
        branch: reply.get("branch").and_then(Value::as_str).map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_request_calls_and_replies_match_the_contract() {
        assert_eq!(
            prepare_pull_request_payload("/r", "12", PullRequestMode::Worktree),
            json!({"cwd": "/r", "reference": "12", "mode": "worktree"})
        );
        let reply = json!({
            "pullRequest": {"number": 12, "title": "Fix", "url": "u", "baseBranch": "main",
                            "headBranch": "fix", "state": "open"},
            "branch": "fix", "worktreePath": "/w/fix", "isOnPullRequestHead": true,
        });
        let pull = PullRequest::from_reply(&reply).unwrap();
        assert_eq!(pull.summary(), "#12 Fix");
        assert_eq!(pull.route(), "fix into main (open)");
        assert_eq!(
            prepared_workspace(&reply).unwrap().strategy(),
            json!({"type": "existing_worktree", "worktreePath": "/w/fix", "branch": "fix"})
        );
        assert_eq!(prepared_workspace(&json!({"branch": "fix", "worktreePath": null})), None);
        assert_eq!(PullRequest::from_reply(&json!({"pullRequest": {"number": 1}})), None);
    }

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
