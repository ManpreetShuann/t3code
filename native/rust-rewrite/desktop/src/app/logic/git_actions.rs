//! The chat header's Git actions control: what the quick action and the menu
//! offer for a repository status, and the `git.runStackedAction` request and
//! its progress, from `components/GitActionsControl.logic.ts`.
//!
//! The original resolves its copy through translation messages; the English
//! sentences are written out here. Status arrives as `subscribeVcsStatus`
//! events (`snapshot`, `localUpdated`, `remoteUpdated`).

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Term {
    Pr,
    Mr,
    Cr,
}

impl Term {
    /// `changeRequestTerminologyFor`: GitLab says merge request, the known
    /// hosts say pull request and anything else a change request.
    pub(crate) fn for_provider(kind: Option<&str>) -> Self {
        match kind {
            Some("gitlab") => Self::Mr,
            Some("github" | "bitbucket" | "bitbucket-server" | "azure-devops" | "forgejo" | "gitcafe" | "cursor-origin" | "tanstack-source") => Self::Pr,
            _ => Self::Cr,
        }
    }

    pub(crate) fn short(self) -> &'static str {
        match self {
            Self::Pr => "PR",
            Self::Mr => "MR",
            Self::Cr => "change request",
        }
    }

    pub(crate) fn long(self) -> &'static str {
        match self {
            Self::Pr => "pull request",
            Self::Mr => "merge request",
            Self::Cr => "change request",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChangeRequest {
    pub(crate) number: u64,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) state: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ChangedFile {
    pub(crate) path: String,
    pub(crate) insertions: u64,
    pub(crate) deletions: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Status {
    pub(crate) has_primary_remote: bool,
    pub(crate) is_default_ref: bool,
    pub(crate) ref_name: Option<String>,
    pub(crate) has_changes: bool,
    pub(crate) files: Vec<ChangedFile>,
    pub(crate) has_upstream: bool,
    pub(crate) ahead: u64,
    pub(crate) behind: u64,
    pub(crate) ahead_of_default: Option<u64>,
    pub(crate) pr: Option<ChangeRequest>,
    pub(crate) provider: Option<String>,
}

/// The two halves the status stream updates separately.
#[derive(Clone, Debug, Default)]
pub(crate) struct Feed {
    local: Option<Value>,
    remote: Option<Value>,
}

impl Feed {
    pub(crate) fn apply(&mut self, event: &Value) {
        match event.get("_tag").and_then(Value::as_str) {
            Some("snapshot") => {
                self.local = event.get("local").cloned();
                self.remote = event.get("remote").filter(|remote| !remote.is_null()).cloned();
            }
            Some("localUpdated") => self.local = event.get("local").cloned(),
            Some("remoteUpdated") => self.remote = event.get("remote").filter(|remote| !remote.is_null()).cloned(),
            _ => {}
        }
    }

    /// None until the first local half arrives, or when the folder is not a repository.
    pub(crate) fn status(&self) -> Option<Status> {
        let local = self.local.as_ref().filter(|local| local.get("isRepo").and_then(Value::as_bool) != Some(false))?;
        let flag = |value: &Value, key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let count = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64);
        let remote = self.remote.as_ref().unwrap_or(&Value::Null);
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        let files = local
            .pointer("/workingTree/files")
            .and_then(Value::as_array)
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| {
                        Some(ChangedFile { path: text(file, "path")?, insertions: count(file, "insertions").unwrap_or(0), deletions: count(file, "deletions").unwrap_or(0) })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let pr = remote.get("pr").filter(|pr| pr.is_object()).and_then(|pr| {
            Some(ChangeRequest { number: count(pr, "number")?, title: text(pr, "title")?, url: text(pr, "url").unwrap_or_default(), state: text(pr, "state")? })
        });
        Some(Status {
            has_primary_remote: local.get("hasPrimaryRemote").and_then(Value::as_bool).unwrap_or(true),
            is_default_ref: flag(local, "isDefaultRef"),
            ref_name: text(local, "refName"),
            has_changes: flag(local, "hasWorkingTreeChanges"),
            files,
            has_upstream: flag(remote, "hasUpstream"),
            ahead: count(remote, "aheadCount").unwrap_or(0),
            behind: count(remote, "behindCount").unwrap_or(0),
            ahead_of_default: count(remote, "aheadOfDefaultCount"),
            pr,
            provider: local.pointer("/sourceControlProvider/kind").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

impl Status {
    fn term(&self) -> Term {
        Term::for_provider(self.provider.as_deref())
    }

    fn has_open_pr(&self) -> bool {
        self.pr.as_ref().is_some_and(|pr| pr.state == "open")
    }

    fn default_delta(&self) -> bool {
        self.ahead_of_default.unwrap_or(self.ahead) > 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Commit,
    Push,
    CreatePr,
    CommitPush,
    CommitPushPr,
}

impl Action {
    pub(crate) fn wire(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Push => "push",
            Self::CreatePr => "create_pr",
            Self::CommitPush => "commit_push",
            Self::CommitPushPr => "commit_push_pr",
        }
    }

    pub(crate) fn commits(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MenuItem {
    pub(crate) id: &'static str,
    pub(crate) label: String,
    pub(crate) disabled: bool,
    pub(crate) action: Action,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Quick {
    Run(Action),
    Pull,
    Publish,
    Hint(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QuickAction {
    pub(crate) label: String,
    pub(crate) disabled: bool,
    pub(crate) kind: Quick,
}

pub(crate) fn menu_items(status: Option<&Status>, busy: bool) -> Vec<MenuItem> {
    let Some(status) = status else { return Vec::new() };
    let has_branch = status.ref_name.is_some();
    let can_push_without_upstream = status.has_primary_remote && !status.has_upstream;
    let behind = status.behind > 0;
    let remote_ready = status.has_upstream || can_push_without_upstream;
    let commit = MenuItem { id: "commit", label: "Commit".into(), disabled: busy || !status.has_changes, action: Action::Commit };
    if !status.has_primary_remote {
        return vec![commit];
    }
    let push = MenuItem {
        id: "push",
        label: "Push".into(),
        disabled: busy || !has_branch || behind || status.ahead == 0 || !remote_ready,
        action: Action::Push,
    };
    if status.has_open_pr() {
        return vec![commit, push];
    }
    let pr = MenuItem {
        id: "pr",
        label: format!("Create {}", status.term().short()),
        disabled: busy || !has_branch || !status.default_delta() || behind || !remote_ready,
        action: Action::CreatePr,
    };
    vec![commit, push, pr]
}

/// `getMenuActionDisabledReason`.
pub(crate) fn disabled_reason(item: &MenuItem, status: Option<&Status>, busy: bool) -> Option<String> {
    if !item.disabled {
        return None;
    }
    if busy {
        return Some("Git action in progress.".into());
    }
    let status = status?;
    let long = status.term().long();
    let has_branch = status.ref_name.is_some();
    Some(match item.id {
        "commit" if !status.has_changes => "Worktree is clean. Make changes before committing.".into(),
        "commit" => "Commit is currently unavailable.".into(),
        "push" if !has_branch => "Detached HEAD: check out a branch before pushing.".into(),
        "push" if status.behind > 0 => "Branch is behind upstream. Pull/rebase before pushing.".into(),
        "push" if !status.has_upstream && !status.has_primary_remote => "Add an \"origin\" remote before pushing.".into(),
        "push" if status.ahead == 0 => "No local commits to push.".into(),
        "push" => "Push is currently unavailable.".into(),
        _ if !has_branch => format!("Detached HEAD: check out a branch before creating a {long}."),
        _ if !status.has_upstream && !status.has_primary_remote => format!("Add an \"origin\" remote before creating a {long}."),
        _ if !status.default_delta() => format!("No local commits to include in a {long}."),
        _ if status.behind > 0 => format!("Branch is behind upstream. Pull/rebase before creating a {long}."),
        _ => format!("Create {long} is currently unavailable."),
    })
}

/// `resolveQuickAction`: the one button the control shows.
pub(crate) fn quick_action(status: Option<&Status>, busy: bool) -> QuickAction {
    let hint = |label: &str, text: &str| QuickAction { label: label.into(), disabled: true, kind: Quick::Hint(text.into()) };
    let run = |label: String, action: Action| QuickAction { label, disabled: false, kind: Quick::Run(action) };
    if busy {
        return hint("Commit", "Git action in progress.");
    }
    let Some(status) = status else { return hint("Commit", "Git status is unavailable.") };
    let term = status.term();
    let (short, long) = (term.short(), term.long());
    let (ahead, behind) = (status.ahead > 0, status.behind > 0);
    let open_pr = status.has_open_pr();
    if status.ref_name.is_none() {
        return hint("Commit", &format!("Create and checkout a ref before pushing or opening a {long}."));
    }
    if status.has_changes {
        if behind || (!status.has_upstream && !status.has_primary_remote) {
            return run("Commit".into(), Action::Commit);
        }
        if open_pr || status.is_default_ref {
            return run("Commit & push".into(), Action::CommitPush);
        }
        return run(format!("Commit, push & {short}"), Action::CommitPushPr);
    }
    let push_or_pr = || {
        if open_pr || status.is_default_ref {
            run("Push".into(), Action::Push)
        } else {
            run(format!("Push & create {short}"), Action::CreatePr)
        }
    };
    if !status.has_upstream {
        if !status.has_primary_remote {
            return QuickAction { label: "Publish repository".into(), disabled: false, kind: Quick::Publish };
        }
        if !ahead {
            return if open_pr { hint("Commit", "Branch is up to date. No action needed.") } else { hint("Push", "No local commits to push.") };
        }
        return push_or_pr();
    }
    if ahead && behind {
        return hint("Sync ref", "Branch has diverged from upstream. Rebase/merge first.");
    }
    if behind {
        return QuickAction { label: "Pull".into(), disabled: false, kind: Quick::Pull };
    }
    if ahead {
        return push_or_pr();
    }
    if open_pr {
        return hint("Commit", "Branch is up to date. No action needed.");
    }
    if status.default_delta() && !status.is_default_ref {
        return run(format!("Create {short}"), Action::CreatePr);
    }
    hint("Commit", "Branch is up to date. No action needed.")
}

/// `requiresDefaultBranchConfirmation`: pushing from the default ref asks first.
pub(crate) fn needs_default_branch_confirmation(action: Action, is_default_ref: bool) -> bool {
    is_default_ref && matches!(action, Action::Push | Action::CreatePr | Action::CommitPush | Action::CommitPushPr)
}

pub(crate) struct DialogCopy {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) continue_label: String,
}

/// `resolveDefaultBranchActionDialogCopy`.
pub(crate) fn default_branch_copy(action: Action, branch: &str, includes_commit: bool, term: Term) -> DialogCopy {
    let (short, long) = (term.short(), term.long());
    let tail = "You can continue on this ref or create a feature ref and run the same action there.";
    match (action, includes_commit) {
        (Action::Push | Action::CommitPush, true) => DialogCopy {
            title: "Commit & push to default ref?".into(),
            description: format!("This action will commit and push changes on \"{branch}\". {tail}"),
            continue_label: format!("Commit & push to {branch}"),
        },
        (Action::Push | Action::CommitPush, false) => DialogCopy {
            title: "Push to default ref?".into(),
            description: format!("This action will push local commits on \"{branch}\". {tail}"),
            continue_label: format!("Push to {branch}"),
        },
        (_, true) => DialogCopy {
            title: format!("Commit, push & create {short} from default ref?"),
            description: format!("This action will commit, push, and create a {long} on \"{branch}\". {tail}"),
            continue_label: format!("Commit, push & create {short}"),
        },
        (_, false) => DialogCopy {
            title: format!("Push & create {short} from default ref?"),
            description: format!("This action will push local commits and create a {long} on \"{branch}\". {tail}"),
            continue_label: format!("Push & create {short}"),
        },
    }
}

/// `resolveFeatureBranchUnavailableReason`.
pub(crate) fn feature_branch_unavailable(action: Action, branch: &str, has_changes: bool) -> Option<String> {
    if !has_changes {
        return Some(format!("There are no changes to commit, so a feature branch can't be named. Create a branch yourself or continue on {branch}."));
    }
    matches!(action, Action::Push | Action::CreatePr).then(|| {
        format!("This action doesn't commit your changes, so a feature branch can't be named. Create a branch yourself or continue on {branch}.")
    })
}

pub(crate) struct Run<'a> {
    pub(crate) action_id: &'a str,
    pub(crate) cwd: &'a str,
    pub(crate) action: Action,
    pub(crate) commit_message: &'a str,
    pub(crate) feature_branch: bool,
    pub(crate) expected_branch: Option<&'a str>,
    pub(crate) file_paths: &'a [String],
    pub(crate) thread_id: Option<&'a str>,
    pub(crate) project_id: Option<&'a str>,
}

/// The `git.runStackedAction` payload; empty optional fields are left out.
pub(crate) fn run_request(run: &Run) -> (&'static str, Value) {
    let mut payload = json!({"actionId": run.action_id, "cwd": run.cwd, "action": run.action.wire()});
    let fields = payload.as_object_mut().expect("object");
    let message = run.commit_message.trim();
    if !message.is_empty() {
        fields.insert("commitMessage".into(), json!(message));
    }
    if run.feature_branch {
        fields.insert("featureBranch".into(), json!(true));
    }
    if let Some(branch) = run.expected_branch {
        fields.insert("expectedBranch".into(), json!(branch));
    }
    if !run.file_paths.is_empty() {
        fields.insert("filePaths".into(), json!(run.file_paths));
    }
    if let Some(thread) = run.thread_id {
        fields.insert("threadId".into(), json!(thread));
    }
    if let Some(project) = run.project_id {
        fields.insert("projectId".into(), json!(project));
    }
    ("git.runStackedAction", payload)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Progress {
    pub(crate) label: Option<String>,
    pub(crate) hook: Option<String>,
    pub(crate) last_output: Option<String>,
    pub(crate) done: Option<Outcome>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Finished { title: String, description: Option<String>, url: Option<String>, branch: Option<String> },
    Failed(String),
}

impl Progress {
    pub(crate) fn apply(&mut self, event: &Value) {
        let text = |key: &str| event.get(key).and_then(Value::as_str).map(str::to_owned);
        match event.get("kind").and_then(Value::as_str) {
            Some("phase_started") => {
                self.label = text("label");
                self.hook = None;
            }
            Some("hook_started") => self.hook = text("hookName"),
            Some("hook_output") => self.last_output = text("text").and_then(|text| text.lines().rev().find(|line| !line.trim().is_empty()).map(|line| line.trim().to_owned())),
            Some("hook_finished") => self.hook = None,
            Some("action_failed") => self.done = Some(Outcome::Failed(text("message").unwrap_or_else(|| "The action failed.".into()))),
            Some("action_finished") => {
                let result = event.get("result").unwrap_or(&Value::Null);
                let toast = result.get("toast").unwrap_or(&Value::Null);
                let cta_url = toast.pointer("/cta/url").and_then(Value::as_str).map(str::to_owned);
                self.done = Some(Outcome::Finished {
                    title: toast.get("title").and_then(Value::as_str).unwrap_or("Done").to_owned(),
                    description: toast.get("description").and_then(Value::as_str).map(str::to_owned),
                    url: cta_url.or_else(|| result.pointer("/pr/url").and_then(Value::as_str).map(str::to_owned)),
                    branch: (result.pointer("/branch/status").and_then(Value::as_str) == Some("created")).then(|| result.pointer("/branch/name").and_then(Value::as_str).map(str::to_owned)).flatten(),
                });
            }
            _ => {}
        }
    }

    /// `resolveGitActionProgressPresentation`: the status line while running.
    pub(crate) fn status_line(&self) -> String {
        match (&self.label, &self.hook) {
            (_, Some(hook)) => format!("Running {hook}\u{2026}"),
            (Some(label), None) if label != "Running source control action" => label.clone(),
            _ => "Starting source control action\u{2026}".into(),
        }
    }
}

pub(crate) fn pull_request() -> (&'static str, Value, &'static str) {
    ("vcs.pull", Value::Null, "Pulling latest changes\u{2026}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(edit: impl FnOnce(&mut Status)) -> Status {
        let mut status = Status { has_primary_remote: true, ref_name: Some("feature".into()), has_upstream: true, provider: Some("github".into()), ..Status::default() };
        edit(&mut status);
        status
    }

    fn quick(edit: impl FnOnce(&mut Status)) -> (String, bool) {
        let action = quick_action(Some(&status(edit)), false);
        (action.label, action.disabled)
    }

    #[test]
    fn the_feed_merges_local_and_remote_halves() {
        let mut feed = Feed::default();
        assert!(feed.status().is_none());
        feed.apply(&json!({"_tag": "snapshot", "local": {"isRepo": true, "hasPrimaryRemote": true, "isDefaultRef": false, "refName": "main", "hasWorkingTreeChanges": true,
            "workingTree": {"files": [{"path": "a.rs", "insertions": 2, "deletions": 1}], "insertions": 2, "deletions": 1}}, "remote": null}));
        let first = feed.status().unwrap();
        assert_eq!((first.ref_name.as_deref(), first.has_changes, first.files.len(), first.has_upstream), (Some("main"), true, 1, false));
        feed.apply(&json!({"_tag": "remoteUpdated", "remote": {"hasUpstream": true, "aheadCount": 2, "behindCount": 0, "aheadOfDefaultCount": 3,
            "pr": {"number": 7, "title": "T", "url": "u", "state": "open", "baseRef": "main", "headRef": "x"}}}));
        let second = feed.status().unwrap();
        assert_eq!((second.ahead, second.ahead_of_default, second.pr.as_ref().map(|pr| pr.number)), (2, Some(3), Some(7)));
        feed.apply(&json!({"_tag": "localUpdated", "local": {"isRepo": false}}));
        assert!(feed.status().is_none());
    }

    #[test]
    fn terminology_follows_the_host() {
        assert_eq!(Term::for_provider(Some("gitlab")).short(), "MR");
        assert_eq!(Term::for_provider(Some("github")).long(), "pull request");
        assert_eq!(Term::for_provider(None).short(), "change request");
    }

    #[test]
    fn the_quick_action_walks_the_original_decision_order() {
        assert_eq!(quick(|s| s.has_changes = true), ("Commit, push & PR".into(), false));
        assert_eq!(quick(|s| { s.has_changes = true; s.is_default_ref = true }), ("Commit & push".into(), false));
        assert_eq!(quick(|s| { s.has_changes = true; s.behind = 1 }), ("Commit".into(), false));
        assert_eq!(quick(|s| s.ahead = 1), ("Push & create PR".into(), false));
        assert_eq!(quick(|s| { s.ahead = 1; s.pr = Some(ChangeRequest { state: "open".into(), ..ChangeRequest::default() }) }), ("Push".into(), false));
        assert_eq!(quick(|s| s.behind = 2), ("Pull".into(), false));
        assert_eq!(quick(|s| { s.ahead = 1; s.behind = 1 }), ("Sync ref".into(), true));
        assert_eq!(quick(|s| s.ahead_of_default = Some(2)), ("Create PR".into(), false));
        assert_eq!(quick(|_| {}), ("Commit".into(), true));
        assert_eq!(quick(|s| { s.has_upstream = false; s.has_primary_remote = false }), ("Publish repository".into(), false));
        assert_eq!(quick(|s| s.has_upstream = false), ("Push".into(), true));
        assert_eq!(quick(|s| s.ref_name = None), ("Commit".into(), true));
        assert_eq!(quick_action(None, false).kind, Quick::Hint("Git status is unavailable.".into()));
        assert_eq!(quick_action(Some(&status(|_| {})), true).kind, Quick::Hint("Git action in progress.".into()));
    }

    #[test]
    fn the_menu_lists_commit_push_and_create() {
        let busy_free = |edit: fn(&mut Status)| menu_items(Some(&status(edit)), false).iter().map(|item| (item.id, item.disabled)).collect::<Vec<_>>();
        assert_eq!(busy_free(|s| { s.has_changes = true; s.ahead = 1; s.ahead_of_default = Some(1) }), [("commit", false), ("push", false), ("pr", false)]);
        assert_eq!(busy_free(|_| {}), [("commit", true), ("push", true), ("pr", true)]);
        assert_eq!(busy_free(|s| s.pr = Some(ChangeRequest { state: "open".into(), ..ChangeRequest::default() })).len(), 2);
        assert_eq!(busy_free(|s| s.has_primary_remote = false).len(), 1);
        assert!(menu_items(None, false).is_empty());
        assert!(menu_items(Some(&status(|s| { s.has_changes = true; s.ahead = 1 })), true).iter().all(|item| item.disabled));
        let labels: Vec<_> = menu_items(Some(&status(|s| s.provider = Some("gitlab".into()))), false).into_iter().map(|item| item.label).collect();
        assert_eq!(labels, ["Commit", "Push", "Create MR"]);
    }

    #[test]
    fn disabled_items_explain_themselves() {
        let clean = status(|_| {});
        let items = menu_items(Some(&clean), false);
        let reasons: Vec<_> = items.iter().map(|item| disabled_reason(item, Some(&clean), false).unwrap()).collect();
        assert_eq!(reasons, ["Worktree is clean. Make changes before committing.", "No local commits to push.", "No local commits to include in a pull request."]);
        assert_eq!(disabled_reason(&items[0], Some(&clean), true).as_deref(), Some("Git action in progress."));
        let behind = status(|s| { s.ahead = 1; s.behind = 1 });
        let items = menu_items(Some(&behind), false);
        assert_eq!(disabled_reason(&items[1], Some(&behind), false).as_deref(), Some("Branch is behind upstream. Pull/rebase before pushing."));
        let enabled = status(|s| s.has_changes = true);
        assert_eq!(disabled_reason(&menu_items(Some(&enabled), false)[0], Some(&enabled), false), None);
    }

    #[test]
    fn default_ref_confirmation_copy_matches() {
        assert!(needs_default_branch_confirmation(Action::CommitPush, true));
        assert!(!needs_default_branch_confirmation(Action::Commit, true));
        assert!(!needs_default_branch_confirmation(Action::Push, false));
        let copy = default_branch_copy(Action::CommitPushPr, "main", true, Term::Pr);
        assert_eq!(copy.title, "Commit, push & create PR from default ref?");
        assert!(copy.description.starts_with("This action will commit, push, and create a pull request on \"main\"."));
        assert_eq!(default_branch_copy(Action::Push, "main", false, Term::Pr).continue_label, "Push to main");
        assert_eq!(default_branch_copy(Action::CreatePr, "main", false, Term::Mr).title, "Push & create MR from default ref?");
        assert!(feature_branch_unavailable(Action::CommitPush, "main", false).unwrap().starts_with("There are no changes to commit"));
        assert!(feature_branch_unavailable(Action::Push, "main", true).unwrap().starts_with("This action doesn't commit"));
        assert_eq!(feature_branch_unavailable(Action::CommitPush, "main", true), None);
    }

    #[test]
    fn the_request_omits_empty_fields() {
        let paths = vec!["a.rs".to_owned()];
        let (tag, body) = run_request(&Run { action_id: "id", cwd: "/w", action: Action::CommitPush, commit_message: "  fix  ", feature_branch: true, expected_branch: Some("main"), file_paths: &paths, thread_id: Some("t"), project_id: None });
        assert_eq!(tag, "git.runStackedAction");
        assert_eq!(body, json!({"actionId": "id", "cwd": "/w", "action": "commit_push", "commitMessage": "fix", "featureBranch": true, "expectedBranch": "main", "filePaths": ["a.rs"], "threadId": "t"}));
        let (_, bare) = run_request(&Run { action_id: "id", cwd: "/w", action: Action::Push, commit_message: "", feature_branch: false, expected_branch: None, file_paths: &[], thread_id: None, project_id: None });
        assert_eq!(bare, json!({"actionId": "id", "cwd": "/w", "action": "push"}));
    }

    #[test]
    fn progress_events_fold_into_a_status_line_and_an_outcome() {
        let mut progress = Progress::default();
        assert_eq!(progress.status_line(), "Starting source control action\u{2026}");
        progress.apply(&json!({"kind": "phase_started", "phase": "commit", "label": "Committing\u{2026}"}));
        assert_eq!(progress.status_line(), "Committing\u{2026}");
        progress.apply(&json!({"kind": "hook_started", "hookName": "pre-commit"}));
        progress.apply(&json!({"kind": "hook_output", "hookName": "pre-commit", "stream": "stdout", "text": "lint ok\n\n"}));
        assert_eq!((progress.status_line().as_str(), progress.last_output.as_deref()), ("Running pre-commit\u{2026}", Some("lint ok")));
        progress.apply(&json!({"kind": "hook_finished", "hookName": "pre-commit", "exitCode": 0, "durationMs": 5}));
        assert_eq!(progress.status_line(), "Committing\u{2026}");
        progress.apply(&json!({"kind": "action_finished", "result": {"branch": {"status": "created", "name": "feat/x"}, "pr": {"status": "created", "url": "https://h/pr/1"},
            "toast": {"title": "Created PR #1", "description": "feat", "cta": {"kind": "open_pr", "label": "View PR", "url": "https://h/pr/1"}}}}));
        assert_eq!(progress.done, Some(Outcome::Finished { title: "Created PR #1".into(), description: Some("feat".into()), url: Some("https://h/pr/1".into()), branch: Some("feat/x".into()) }));
        let mut failed = Progress::default();
        failed.apply(&json!({"kind": "action_failed", "phase": "push", "message": "rejected"}));
        assert_eq!(failed.done, Some(Outcome::Failed("rejected".into())));
    }
}
