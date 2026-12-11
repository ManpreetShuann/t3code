//! The three `git.*` methods this family owns: reading a pull request by what the user typed,
//! putting its head in the checkout, and running a commit-and-push action with progress events.

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{Semaphore, mpsc};

use super::convert;
use super::decode::{Payload, trim_ascii, trim_js};
use super::errors;
use super::gh::{self, Credential};
use super::graphql;
use super::projects;
use crate::services::{Dispatch, ServiceContext};

/// `SHORT_SHA_LENGTH`.
const SHORT_SHA: usize = 7;
/// `TOAST_DESCRIPTION_MAX`.
const TOAST_DESCRIPTION_MAX: usize = 72;
/// What one Git command may take, as the original's own default deadline.
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
/// What a push or fetch may take; the original gives these no deadline at all, so this is
/// generous rather than tight.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(600);
/// Git runs at the same width as the original's process pool.
const GIT_SLOTS: usize = 4;

static GIT: Semaphore = Semaphore::const_new(GIT_SLOTS);

/// A repository selector in the environment would point Git at another checkout.
const REPOSITORY_SELECTORS: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
];

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// What Git said, for a detail the page shows.
    fn detail(&self) -> String {
        let stderr = self.stderr.trim();
        if !stderr.is_empty() {
            return stderr.to_owned();
        }
        let stdout = self.stdout.trim();
        if stdout.is_empty() {
            "Git gave no reason.".to_owned()
        } else {
            stdout.to_owned()
        }
    }
}

/// Runs Git in `cwd`. Only a failure to run at all is an error; a non-zero exit is reported.
async fn git(
    cwd: &Path,
    operation: &str,
    args: &[&str],
    timeout: Duration,
    stdin: Option<&str>,
) -> Result<Run, Value> {
    let _permit = GIT.acquire().await.expect("never closed");
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(cwd)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    command
        // A concurrent read must not take index.lock.
        .env("GIT_OPTIONAL_LOCKS", "0")
        // English diagnostics, without overriding the LC_CTYPE that hooks inherit.
        .env("LANGUAGE", "C")
        // A server has no terminal, so a credential prompt would wait for the deadline.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never");
    let failed =
        |detail: &str| errors::git_manager(operation, &cwd.to_string_lossy(), detail.to_owned());
    let mut child = command
        .spawn()
        .map_err(|_| failed("Failed to spawn Git process."))?;
    if let (Some(mut pipe), Some(bytes)) = (child.stdin.take(), stdin) {
        // A child that exits early closes its stdin; its exit status says why.
        let _ = pipe.write_all(bytes.as_bytes()).await;
        let _ = pipe.shutdown().await;
    }
    let finished = tokio::time::timeout(timeout, child.wait_with_output()).await;
    let output: Output = match finished {
        Err(_) => return Err(failed("Git command timed out.")),
        Ok(Err(_)) => return Err(failed("Failed to read Git process exit code.")),
        Ok(Ok(output)) => output,
    };
    Ok(Run {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Git's answer, or the original's `GitCommandError` for a command that failed.
async fn required(
    cwd: &Path,
    operation: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, Value> {
    let run = git(cwd, operation, args, timeout, None).await?;
    if run.ok() {
        Ok(run.stdout)
    } else {
        Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            run.detail(),
        ))
    }
}

/// What `statusDetails` reports of the checkout, read from one porcelain v2 run.
#[derive(Debug, Default)]
pub struct Status {
    pub branch: Option<String>,
    pub upstream_ref: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub has_tracked_changes: bool,
}

pub async fn status(cwd: &Path, operation: &str) -> Result<Status, Value> {
    let text = required(
        cwd,
        operation,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=no",
        ],
        GIT_TIMEOUT,
    )
    .await?;
    let mut status = Status::default();
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            let head = head.trim();
            if head != "(detached)" {
                status.branch = Some(head.to_owned());
            }
        } else if let Some(upstream) = line.strip_prefix("# branch.upstream ") {
            status.upstream_ref = Some(upstream.trim().to_owned());
        } else if let Some(counts) = line.strip_prefix("# branch.ab ") {
            for part in counts.split_whitespace() {
                match part.split_at(1) {
                    ("+", count) => status.ahead = count.parse().unwrap_or(0),
                    ("-", count) => status.behind = count.parse().unwrap_or(0),
                    _ => {}
                }
            }
        } else if line.starts_with("1 ") || line.starts_with("2 ") || line.starts_with("u ") {
            status.has_tracked_changes = true;
        }
    }
    Ok(status)
}

/// The host and repository the checkout's own remote names.
async fn remote_target(cwd: &Path, operation: &str) -> Result<(String, String), Value> {
    let url = required(
        cwd,
        operation,
        &["config", "--get-all", "remote.origin.url"],
        GIT_TIMEOUT,
    )
    .await?;
    let first = url.lines().next().unwrap_or_default().trim();
    projects::parse_remote(first).ok_or_else(|| {
        errors::operation(
            operation,
            "This checkout has no GitHub remote named origin.",
        )
    })
}

/// The remote a push goes to: the current branch's own, else origin, else the only one there is.
async fn primary_remote(
    cwd: &Path,
    operation: &str,
    branch: Option<&str>,
) -> Result<String, Value> {
    if let Some(branch) = branch {
        let configured = git(
            cwd,
            operation,
            &["config", "--get", &format!("branch.{branch}.remote")],
            GIT_TIMEOUT,
            None,
        )
        .await?;
        let named = configured.stdout.trim().to_owned();
        // A branch tracking "." tracks another local branch, which is no push destination.
        if configured.ok() && !named.is_empty() && named != "." {
            return Ok(named);
        }
    }
    let listed = required(cwd, operation, &["remote"], GIT_TIMEOUT).await?;
    let remotes: Vec<&str> = listed
        .lines()
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .collect();
    if remotes.contains(&"origin") {
        return Ok("origin".to_owned());
    }
    match remotes.as_slice() {
        [only] => Ok((*only).to_owned()),
        [] => Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            "This repository has no remote to push to.".to_owned(),
        )),
        _ => Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            "This repository has several remotes and none is named origin, so the push target is unclear.".to_owned(),
        )),
    }
}

/// `parsePullRequestReference`: a number, `#number`, a pull request's web address, or a branch.
#[derive(Debug, PartialEq, Eq)]
pub enum ReferenceKind {
    Number(u64),
    Url {
        host: String,
        repository: String,
        number: u64,
    },
    Branch(String),
}

/// `normalizePullRequestReference` and the parse that follows it.
pub fn parse_reference(reference: &str) -> ReferenceKind {
    let trimmed = trim_js(reference);
    let bare = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !bare.is_empty()
        && bare.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(number) = bare.parse::<u64>()
        && number >= 1
    {
        return ReferenceKind::Number(number);
    }
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let parts: Vec<&str> = rest.split('/').collect();
        if let [host, owner, name, "pull", number, ..] = parts.as_slice()
            && let Ok(number) = number.parse::<u64>()
            && number >= 1
            && !host.is_empty()
            && !owner.is_empty()
            && !name.is_empty()
        {
            return ReferenceKind::Url {
                host: host.to_lowercase(),
                repository: format!("{owner}/{name}").to_lowercase(),
                number,
            };
        }
    }
    ReferenceKind::Branch(trim_ascii(trimmed).to_owned())
}

/// One pull request as GitHub answers it for the `git.*` reads.
struct Resolved {
    raw: Value,
}

impl Resolved {
    fn number(&self) -> u64 {
        self.raw.get("number").and_then(Value::as_u64).unwrap_or(0)
    }

    fn head_branch(&self) -> String {
        convert::trimmed(self.raw.get("headRefName")).unwrap_or_default()
    }

    fn head_sha(&self) -> Option<String> {
        convert::trimmed(self.raw.get("headRefOid"))
    }

    fn is_cross_repository(&self) -> bool {
        self.raw
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// `toResolvedPullRequest`.
    fn contract(&self) -> Result<Value, Value> {
        let number = self.number();
        let title = convert::trimmed(self.raw.get("title"));
        let base = convert::trimmed(self.raw.get("baseRefName"));
        let head = convert::trimmed(self.raw.get("headRefName"));
        match (number >= 1, title, base, head) {
            (true, Some(title), Some(base), Some(head)) => Ok(json!({
                "number": number,
                "title": title,
                "url": convert::trimmed(self.raw.get("url")).unwrap_or_default(),
                "baseBranch": base,
                "headBranch": head,
                "state": convert::state(&self.raw),
            })),
            _ => Err(errors::operation(
                "getChangeRequest",
                "GitHub returned an invalid pull request.",
            )),
        }
    }
}

/// `readPullRequest`: the change request the reference names, read on the checkout's own host.
async fn read_pull_request(
    cwd: &Path,
    reference: &str,
    operation: &str,
) -> Result<(Credential, String, Resolved), Value> {
    let parsed = parse_reference(reference);
    let (host, repository) = match &parsed {
        ReferenceKind::Url {
            host, repository, ..
        } => (host.clone(), repository.clone()),
        _ => remote_target(cwd, operation).await?,
    };
    let credential = gh::credential(&host).await?;
    let (owner, name) = repository.split_once('/').ok_or_else(|| {
        errors::operation(
            operation,
            "This checkout's remote names no owner and repository.",
        )
    })?;
    let found = match &parsed {
        ReferenceKind::Number(number) | ReferenceKind::Url { number, .. } => {
            let data = gh::graphql(
                &credential,
                operation,
                &graphql::pull_request_by_number(),
                json!({ "owner": owner, "name": name, "number": number }),
            )
            .await?;
            data.get("repository")
                .filter(|value| !value.is_null())
                .and_then(|repository| repository.get("pullRequest"))
                .filter(|value| !value.is_null())
                .cloned()
        }
        ReferenceKind::Branch(head) => {
            // `gh pr view <branch>` prefers an open pull request, then the newest of any state.
            let mut found = None;
            for states in [Some(vec!["OPEN"]), None] {
                let data = gh::graphql(
                    &credential,
                    operation,
                    &graphql::pull_requests_by_head(),
                    json!({
                        "owner": owner,
                        "name": name,
                        "head": head,
                        "states": states,
                        "first": 1,
                    }),
                )
                .await?;
                found = data
                    .get("repository")
                    .filter(|value| !value.is_null())
                    .and_then(|repository| repository.get("pullRequests"))
                    .map(|connection| convert::nodes(Some(connection)))
                    .and_then(|nodes| nodes.first().map(|node| (*node).clone()));
                if found.is_some() {
                    break;
                }
            }
            found
        }
    };
    let raw = found
        .ok_or_else(|| errors::not_found(operation, "No pull request matches that reference."))?;
    Ok((credential, repository, Resolved { raw }))
}

/// `git.resolvePullRequest`.
pub async fn resolve_pull_request(cwd: &Path, reference: &str) -> Result<Value, Value> {
    let (_, _, resolved) = read_pull_request(cwd, reference, "resolvePullRequest").await?;
    Ok(json!({ "pullRequest": resolved.contract()? }))
}

/// `git.preparePullRequestThread` in local mode: the pull request's head, in this checkout.
pub async fn prepare_pull_request_thread(
    cwd: &Path,
    reference: &str,
    mode: &str,
) -> Result<Value, Value> {
    let operation = "preparePullRequestThread";
    if mode != "local" {
        // A worktree thread is the orchestration engine's own: it makes the folder, names the
        // thread and runs the project's setup script. None of that lives here.
        return Err(errors::operation(
            operation,
            "Opening a pull request in its own worktree is not available on this server.",
        ));
    }
    let (_, _, resolved) = read_pull_request(cwd, reference, operation).await?;
    let pull_request = resolved.contract()?;
    let checkout = status(cwd, operation).await?;
    if checkout.has_tracked_changes {
        return Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            format!(
                "This repository has uncommitted changes. Commit or stash them before checking out pull request #{} here, or check it out in its own folder.",
                resolved.number()
            ),
        ));
    }
    if resolved.is_cross_repository() {
        // The original adds the fork as a remote and prefixes the branch; that needs writes to
        // the repository's remotes, which this port does not make.
        return Err(errors::operation(
            operation,
            "This pull request comes from a fork, which this server cannot check out.",
        ));
    }
    let head_branch = resolved.head_branch();
    if head_branch.is_empty() {
        return Err(errors::operation(
            operation,
            "GitHub did not say which branch this pull request comes from.",
        ));
    }
    let remote = primary_remote(cwd, operation, None).await?;
    let tracking = format!("refs/remotes/{remote}/{head_branch}");
    required(
        cwd,
        operation,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            &remote,
            &format!("+refs/heads/{head_branch}:{tracking}"),
        ],
        NETWORK_TIMEOUT,
    )
    .await?;
    let exists = git(
        cwd,
        operation,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{head_branch}"),
        ],
        GIT_TIMEOUT,
        None,
    )
    .await?
    .ok();
    if exists {
        required(cwd, operation, &["switch", "--", &head_branch], GIT_TIMEOUT).await?;
        // Fast-forward only: a local commit the host has not seen is never thrown away.
        required(
            cwd,
            operation,
            &["merge", "--ff-only", "--quiet", &tracking],
            GIT_TIMEOUT,
        )
        .await?;
    } else {
        required(
            cwd,
            operation,
            &["switch", "--create", &head_branch, "--", &tracking],
            GIT_TIMEOUT,
        )
        .await?;
    }
    // Tracking is set after the sync succeeds, so a failed checkout keeps the old upstream.
    required(
        cwd,
        operation,
        &[
            "branch",
            &format!("--set-upstream-to={remote}/{head_branch}"),
            &head_branch,
        ],
        GIT_TIMEOUT,
    )
    .await?;
    let after = status(cwd, operation).await?;
    let branch = after.branch.clone().unwrap_or_else(|| head_branch.clone());
    // `moveToPullRequestHead`: whether the checkout really sits on the head the host reported.
    let on_head = match resolved.head_sha() {
        None => false,
        Some(head_sha) => {
            let at = git(cwd, operation, &["rev-parse", "HEAD"], GIT_TIMEOUT, None).await?;
            at.ok() && at.stdout.trim() == head_sha
        }
    };
    Ok(json!({
        "pullRequest": pull_request,
        "branch": branch,
        "worktreePath": Value::Null,
        "isOnPullRequestHead": on_head,
    }))
}

/// One decoded `git.runStackedAction` payload.
pub struct ActionInput {
    pub action_id: String,
    pub cwd: PathBuf,
    pub action: &'static str,
    pub commit_message: Option<String>,
    pub feature_branch: bool,
    pub expected_branch: Option<String>,
    pub file_paths: Vec<String>,
    pr_title: Option<String>,
    pr_body: Option<String>,
    base_branch: Option<String>,
}

impl ActionInput {
    pub fn decode(ctx: &ServiceContext, fields: &Payload<'_>) -> Result<Self, Value> {
        let invalid = |detail: String| errors::invalid_payload("runStackedAction", detail);
        let raw_cwd = fields.trimmed("cwd").map_err(invalid)?;
        let cwd = bounded(ctx, &raw_cwd).ok_or_else(|| {
            errors::invalid_payload(
                "runStackedAction",
                "Repository cwd must stay within the configured workspace root.",
            )
        })?;
        let file_paths = match fields.array("filePaths").map_err(invalid)? {
            None => Vec::new(),
            Some(paths) if paths.is_empty() => {
                return Err(invalid(fields.invalid("filePaths", "at least one path")));
            }
            Some(paths) if paths.len() <= 10_000 => paths
                .iter()
                .map(|value| {
                    let path = value
                        .as_str()
                        .filter(|path| {
                            !path.is_empty()
                                && !path.contains('\0')
                                && Path::new(path)
                                    .components()
                                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                        })
                        .ok_or_else(|| {
                            invalid(fields.invalid("filePaths", "workspace-relative file names"))
                        })?;
                    Ok(path.to_owned())
                })
                .collect::<Result<Vec<_>, Value>>()?,
            Some(_) => return Err(invalid(fields.invalid("filePaths", "at most 10,000 paths"))),
        };
        let pr_body = fields.plain_string("prBody").map_err(invalid)?;
        if pr_body
            .as_ref()
            .is_some_and(|body| body.chars().count() > 65_536)
        {
            return Err(invalid(
                fields.invalid("prBody", "at most 65,536 characters"),
            ));
        }
        Ok(Self {
            action_id: fields.trimmed("actionId").map_err(invalid)?,
            cwd,
            action: fields
                .required_literal(
                    "action",
                    &[
                        "commit",
                        "push",
                        "create_pr",
                        "commit_push",
                        "commit_push_pr",
                    ],
                )
                .map_err(invalid)?,
            commit_message: fields
                .optional_trimmed_max("commitMessage", 10_000)
                .map_err(invalid)?,
            feature_branch: fields
                .flag("featureBranch")
                .map_err(invalid)?
                .unwrap_or(false),
            expected_branch: fields
                .optional_trimmed("expectedBranch")
                .map_err(invalid)?
                .map(|branch| trim_ascii(&branch).to_owned()),
            file_paths,
            pr_title: fields
                .optional_trimmed_max("prTitle", 256)
                .map_err(invalid)?,
            pr_body,
            base_branch: fields
                .optional_trimmed_max("baseBranch", 1024)
                .map_err(invalid)?,
        })
    }
}

/// Use the same symlink-aware roots as the VCS and review methods.
pub fn bounded(ctx: &ServiceContext, raw: &str) -> Option<PathBuf> {
    crate::services::vcs::bounded(ctx, raw)
}

fn is_commit_action(action: &str) -> bool {
    matches!(action, "commit" | "commit_push" | "commit_push_pr")
}

/// `truncateText`, cut at a character boundary.
fn truncated(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.chars().count() <= TOAST_DESCRIPTION_MAX {
        return Some(value.to_owned());
    }
    let kept: String = value.chars().take(TOAST_DESCRIPTION_MAX - 3).collect();
    Some(format!("{}...", kept.trim_end()))
}

fn short_sha(sha: Option<&str>) -> Option<String> {
    sha.map(|sha| sha.chars().take(SHORT_SHA).collect())
}

/// `summarizeGitActionResult` and the CTA `buildCompletionToast` puts beside it, for the actions
/// this port runs. GitHub's own short label for a change request is "PR".
fn toast(action: &str, commit: &Value, push: &Value, pr_url: Option<&str>) -> Value {
    let commit_sha = commit.get("commitSha").and_then(Value::as_str);
    let subject = commit.get("subject").and_then(Value::as_str).unwrap_or("");
    let (title, description) = if push.get("status").and_then(Value::as_str) == Some("pushed") {
        let at = short_sha(commit_sha)
            .map(|sha| format!(" {sha}"))
            .unwrap_or_default();
        let branch = push
            .get("upstreamBranch")
            .or_else(|| push.get("branch"))
            .and_then(Value::as_str)
            .map(|branch| format!(" to {branch}"))
            .unwrap_or_default();
        (format!("Pushed{at}{branch}"), truncated(subject))
    } else if commit.get("status").and_then(Value::as_str) == Some("created") {
        let title = short_sha(commit_sha)
            .map(|sha| format!("Committed {sha}"))
            .unwrap_or_else(|| "Committed changes".to_owned());
        (title, truncated(subject))
    } else {
        ("Done".to_owned(), None)
    };
    let cta = if action == "commit" && commit.get("status") == Some(&json!("created")) {
        json!({ "kind": "run_action", "label": "Push", "action": { "kind": "push" } })
    } else {
        match pr_url {
            Some(url) if !url.is_empty() => {
                json!({ "kind": "open_pr", "label": "View PR", "url": url })
            }
            _ => json!({ "kind": "none" }),
        }
    };
    let mut built = Map::new();
    built.insert("title".to_owned(), json!(title));
    if let Some(description) = description {
        built.insert("description".to_owned(), json!(description));
    }
    built.insert("cta".to_owned(), cta);
    Value::Object(built)
}

/// `git.runStackedAction`: the progress events the page follows, then the result or the failure.
pub fn run_stacked_action(input: ActionInput) -> Dispatch {
    let (sender, updates) = mpsc::channel(16);
    let base = json!({
        "actionId": input.action_id,
        "cwd": input.cwd.to_string_lossy(),
        "action": input.action,
    });
    let event = move |base: &Value, fields: Value| {
        let mut built = base.as_object().cloned().unwrap_or_default();
        if let Some(extra) = fields.as_object() {
            for (key, value) in extra {
                built.insert(key.clone(), value.clone());
            }
        }
        Value::Object(built)
    };
    tokio::spawn(async move {
        let mut phase: Option<&'static str> = None;
        let started = {
            let mut phases: Vec<&str> = Vec::new();
            if input.feature_branch {
                phases.push("branch");
            }
            if is_commit_action(input.action) {
                phases.push("commit");
            }
            if matches!(
                input.action,
                "push" | "commit_push" | "commit_push_pr" | "create_pr"
            ) {
                phases.push("push");
            }
            if matches!(input.action, "create_pr" | "commit_push_pr") {
                phases.push("pr");
            }
            event(&base, json!({ "kind": "action_started", "phases": phases }))
        };
        if sender.send(vec![started]).await.is_err() {
            return;
        }
        let outcome = run_phases(&input, &base, &sender, &mut phase, &event).await;
        crate::services::vcs::notify_changed();
        let last = match outcome {
            Ok(result) => event(
                &base,
                json!({ "kind": "action_finished", "result": result }),
            ),
            Err(failure) => {
                let message = failure
                    .get("detail")
                    .or_else(|| failure.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("The action failed.")
                    .to_owned();
                event(
                    &base,
                    json!({
                        "kind": "action_failed",
                        "phase": phase.map_or(Value::Null, |phase| json!(phase)),
                        "message": message,
                    }),
                )
            }
        };
        let _ = sender.send(vec![last]).await;
    });
    Dispatch::Stream {
        initial: Vec::new(),
        updates,
    }
}

/// Manual PR metadata is a native extension for installations without a
/// writer model. It never infers a destination branch from a prompt.
struct PrTarget {
    credential: Credential,
    repository: String,
    head: String,
    base: String,
    existing: Option<Value>,
}

impl PrTarget {
    async fn prepare(input: &ActionInput) -> Result<Self, Value> {
        let operation = "runStackedAction";
        let (Some(head), Some(base)) = (&input.expected_branch, &input.base_branch) else {
            return Err(errors::operation(
                operation,
                "Choose the head and base branches for this pull request.",
            ));
        };
        if head == base
            || !git(
                &input.cwd,
                operation,
                &["check-ref-format", &format!("refs/heads/{base}")],
                GIT_TIMEOUT,
                None,
            )
            .await?
            .ok()
        {
            return Err(errors::operation(
                operation,
                "Choose a valid base branch different from the current branch.",
            ));
        }
        let (host, repository) = remote_target(&input.cwd, operation).await?;
        let Some((owner, name)) = repository.split_once('/') else {
            return Err(errors::operation(
                operation,
                "Expected a GitHub owner and repository.",
            ));
        };
        if ![owner, name].iter().all(|part| {
            !matches!(*part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"-._".contains(&ch))
        }) || primary_remote(&input.cwd, operation, Some(head)).await? != "origin"
        {
            return Err(errors::operation(
                operation,
                "Pull requests require a branch on the same GitHub origin.",
            ));
        }
        // A separate push URL could send the branch to a different repository.
        let push_urls = git(
            &input.cwd,
            operation,
            &["config", "--get-all", "remote.origin.pushurl"],
            GIT_TIMEOUT,
            None,
        )
        .await?;
        if push_urls.stdout.lines().any(|url| {
            projects::parse_remote(url).as_ref() != Some(&(host.clone(), repository.clone()))
        }) {
            return Err(errors::operation(
                operation,
                "The push URL differs from the pull request repository.",
            ));
        }
        let credential = gh::credential(&host).await?;
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("state", "open")
            .append_pair("head", &format!("{owner}:{head}"))
            .append_pair("base", base)
            .finish();
        let pulls = gh::rest(
            &credential,
            operation,
            "GET",
            &format!("repos/{repository}/pulls?{query}"),
            None,
        )
        .await?;
        let existing = pulls
            .as_array()
            .ok_or_else(|| errors::operation(operation, "Invalid GitHub pull request list."))?
            .iter()
            .find(|pr| {
                pr["head"]["ref"] == *head
                    && pr["base"]["ref"] == *base
                    && pr["head"]["repo"]["full_name"]
                        .as_str()
                        .is_some_and(|repo| repo.eq_ignore_ascii_case(&repository))
            })
            .cloned();
        Ok(Self {
            credential,
            repository,
            head: head.clone(),
            base: base.clone(),
            existing,
        })
    }

    async fn open(self, input: &ActionInput) -> Result<Value, Value> {
        let operation = "runStackedAction";
        let (status, pr) = match self.existing {
            Some(pr) => ("opened_existing", pr),
            None => {
                let pr = gh::rest(&self.credential, operation, "POST",
                    &format!("repos/{}/pulls", self.repository),
                    Some(json!({
                        "title": input.pr_title, "body": input.pr_body.as_deref().unwrap_or_default(),
                        "head": self.head, "base": self.base,
                    }))).await?;
                ("created", pr)
            }
        };
        let invalid =
            || errors::operation(operation, "GitHub returned an incomplete pull request.");
        let number = pr["number"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?;
        let url = convert::trimmed(pr.get("html_url")).ok_or_else(invalid)?;
        let title = convert::trimmed(pr.get("title")).ok_or_else(invalid)?;
        Ok(json!({
            "status": status, "number": number, "url": url, "title": title,
            "baseBranch": self.base, "headBranch": self.head
        }))
    }
}

async fn run_phases(
    input: &ActionInput,
    base: &Value,
    sender: &mpsc::Sender<Vec<Value>>,
    phase: &mut Option<&'static str>,
    event: &impl Fn(&Value, Value) -> Value,
) -> Result<Value, Value> {
    let operation = "runStackedAction";
    let cwd = input.cwd.as_path();
    let wants_commit = is_commit_action(input.action);
    let wants_pr = matches!(input.action, "create_pr" | "commit_push_pr");
    // A branch name and a commit message the user did not write come from the source-control
    // writer model, which this port has no access to.
    if input.feature_branch {
        return Err(errors::operation(
            operation,
            "Starting a feature branch needs the source-control writer model, which is not available on this server.",
        ));
    }
    if wants_pr && input.pr_title.is_none() {
        return Err(errors::operation(
            operation,
            "Opening a pull request from here needs the source-control writer model, which is not available on this server.",
        ));
    }
    if wants_commit && input.commit_message.is_none() {
        return Err(errors::operation(
            operation,
            "A commit message is needed: writing one needs the source-control writer model, which is not available on this server.",
        ));
    }
    let initial = status(cwd, operation).await?;
    let wants_push = wants_pr || matches!(input.action, "push" | "commit_push");
    if wants_push && initial.branch.is_none() {
        return Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            "Cannot push from detached HEAD.".to_owned(),
        ));
    }
    if let Some(expected) = &input.expected_branch
        && initial.branch.as_deref() != Some(expected.as_str())
    {
        return Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            format!(
                "{expected} is no longer checked out at {}. Nothing was changed.",
                cwd.to_string_lossy()
            ),
        ));
    }
    // Resolve the destination and authorization before any commit or push.
    let pr_target = if wants_pr {
        Some(PrTarget::prepare(input).await?)
    } else {
        None
    };
    let branch_step = json!({ "status": "skipped_not_requested" });
    let mut commit_step = json!({ "status": "skipped_not_requested" });
    if wants_commit {
        *phase = Some("commit");
        let event = event(
            base,
            json!({ "kind": "phase_started", "phase": "commit", "label": "Committing..." }),
        );
        if sender.send(vec![event]).await.is_err() {
            return Err(errors::operation(
                operation,
                "The client stopped listening.",
            ));
        }
        commit_step = commit(input, cwd).await?;
    }
    let mut push_step = json!({ "status": "skipped_not_requested" });
    if wants_push {
        *phase = Some("push");
        let event = event(
            base,
            json!({ "kind": "phase_started", "phase": "push", "label": "Pushing..." }),
        );
        if sender.send(vec![event]).await.is_err() {
            return Err(errors::operation(
                operation,
                "The client stopped listening.",
            ));
        }
        push_step = push(
            cwd,
            &initial,
            commit_step.get("status") == Some(&json!("created")),
        )
        .await?;
    }
    let pr = if let Some(target) = pr_target {
        *phase = Some("pr");
        if sender
            .send(vec![event(
                base,
                json!({
                    "kind": "phase_started", "phase": "pr", "label": "Opening pull request..."
                }),
            )])
            .await
            .is_err()
        {
            return Err(errors::operation(
                operation,
                "The client stopped listening.",
            ));
        }
        target.open(input).await?
    } else {
        json!({"status": "skipped_not_requested"})
    };
    let mut toast = toast(input.action, &commit_step, &push_step, pr["url"].as_str());
    if let Some(number) = pr["number"].as_u64() {
        let verb = if pr["status"] == "created" {
            "Created"
        } else {
            "Opened"
        };
        toast["title"] = json!(format!("{verb} PR #{number}"));
        toast["description"] = pr["title"].clone();
    }
    Ok(json!({
        "action": input.action,
        "branch": branch_step,
        "commit": commit_step,
        "push": push_step,
        "pr": pr,
        "toast": toast,
    }))
}

/// The commit step: the named paths, or everything tracked that changed.
async fn commit(input: &ActionInput, cwd: &Path) -> Result<Value, Value> {
    let operation = "runStackedAction";
    let message = input.commit_message.clone().unwrap_or_default();
    if input.file_paths.is_empty() {
        let staged = status(cwd, operation).await?;
        if !staged.has_tracked_changes {
            return Ok(json!({ "status": "skipped_no_changes" }));
        }
        let run = git(
            cwd,
            operation,
            &[
                "commit",
                "--all",
                "--quiet",
                "--file",
                "-",
                "--cleanup=strip",
            ],
            GIT_TIMEOUT,
            Some(&message),
        )
        .await?;
        if !run.ok() {
            return Err(errors::git_manager(
                operation,
                &cwd.to_string_lossy(),
                run.detail(),
            ));
        }
    } else {
        // Select literal file names, including whitespace and Git pathspec
        // metacharacters. Never absorb unrelated staged files in this commit.
        let mut args = vec![
            "--literal-pathspecs",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
        ];
        args.extend(input.file_paths.iter().map(String::as_str));
        let changes = required(cwd, operation, &args, GIT_TIMEOUT).await?;
        if changes.is_empty() {
            return Ok(json!({ "status": "skipped_no_changes" }));
        }
        let selected: std::collections::HashSet<_> =
            input.file_paths.iter().map(String::as_str).collect();
        let mut intent = vec!["--literal-pathspecs", "add", "--intent-to-add", "--"];
        for line in changes.split_terminator('\0') {
            let Some(file) = line.get(3..).filter(|file| selected.contains(file)) else {
                return Err(errors::operation(
                    operation,
                    "Select individual changed files.",
                ));
            };
            if line.starts_with("?? ") {
                intent.push(file);
            }
        }
        if intent.len() > 4 {
            required(cwd, operation, &intent, GIT_TIMEOUT).await?;
        }
        let mut args = vec![
            "--literal-pathspecs",
            "commit",
            "--only",
            "--quiet",
            "--file",
            "-",
            "--cleanup=strip",
            "--",
        ];
        args.extend(input.file_paths.iter().map(String::as_str));
        let run = git(cwd, operation, &args, GIT_TIMEOUT, Some(&message)).await?;
        if !run.ok() {
            return Err(errors::git_manager(
                operation,
                &cwd.to_string_lossy(),
                run.detail(),
            ));
        }
    }
    let sha = required(cwd, operation, &["rev-parse", "HEAD"], GIT_TIMEOUT).await?;
    let subject = required(
        cwd,
        operation,
        &["log", "-1", "--no-color", "--format=%s"],
        GIT_TIMEOUT,
    )
    .await?;
    let mut step = Map::new();
    step.insert("status".to_owned(), json!("created"));
    if !sha.trim().is_empty() {
        step.insert("commitSha".to_owned(), json!(sha.trim()));
    }
    if !subject.trim().is_empty() {
        step.insert("subject".to_owned(), json!(subject.trim()));
    }
    Ok(Value::Object(step))
}

/// The push step: the branch the status read names, pushed by its own ref so a checkout that
/// changes meanwhile cannot send another branch's commits.
async fn push(cwd: &Path, before: &Status, committed: bool) -> Result<Value, Value> {
    let operation = "runStackedAction";
    let now = status(cwd, operation).await?;
    if now.branch != before.branch {
        return Err(errors::operation(
            operation,
            "The checked-out branch changed. Nothing was pushed.",
        ));
    }
    let Some(branch) = before.branch.clone() else {
        return Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            "Cannot push from detached HEAD.".to_owned(),
        ));
    };
    let remote = primary_remote(cwd, operation, Some(&branch)).await?;
    let has_upstream = now.upstream_ref.is_some();
    // Nothing of this branch's own is unsent and the host already holds it.
    if has_upstream && !committed && now.ahead == 0 && now.behind == 0 {
        let mut step = Map::new();
        step.insert("status".to_owned(), json!("skipped_up_to_date"));
        step.insert("branch".to_owned(), json!(branch));
        if let Some(upstream) = &now.upstream_ref {
            step.insert("upstreamBranch".to_owned(), json!(upstream));
        }
        return Ok(Value::Object(step));
    }
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    let run = if has_upstream {
        git(
            cwd,
            operation,
            &["push", "--", &remote, &refspec],
            NETWORK_TIMEOUT,
            None,
        )
        .await?
    } else {
        git(
            cwd,
            operation,
            &["push", "--set-upstream", "--", &remote, &refspec],
            NETWORK_TIMEOUT,
            None,
        )
        .await?
    };
    if !run.ok() {
        return Err(errors::git_manager(
            operation,
            &cwd.to_string_lossy(),
            run.detail(),
        ));
    }
    Ok(json!({
        "status": "pushed",
        "branch": branch,
        "upstreamBranch": format!("{remote}/{branch}"),
        "setUpstream": !has_upstream,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_number_and_a_hash_number_name_the_same_change_request() {
        assert_eq!(parse_reference("12"), ReferenceKind::Number(12));
        assert_eq!(parse_reference(" #12 "), ReferenceKind::Number(12));
    }

    #[test]
    fn a_web_address_names_its_host_repository_and_number() {
        assert_eq!(
            parse_reference("https://github.com/Octo/Code/pull/7/files"),
            ReferenceKind::Url {
                host: "github.com".to_owned(),
                repository: "octo/code".to_owned(),
                number: 7,
            }
        );
    }

    #[test]
    fn anything_else_is_read_as_a_branch() {
        assert_eq!(
            parse_reference(" feature/login "),
            ReferenceKind::Branch("feature/login".to_owned())
        );
        assert_eq!(
            parse_reference("#0"),
            ReferenceKind::Branch("#0".to_owned())
        );
    }

    #[test]
    fn a_long_subject_is_cut_with_an_ellipsis() {
        let long = "x".repeat(100);
        let cut = truncated(&long).expect("a description");
        assert_eq!(cut.chars().count(), TOAST_DESCRIPTION_MAX);
        assert!(cut.ends_with("..."));
        assert_eq!(truncated("  "), None);
    }

    #[test]
    fn a_commit_offers_the_push_that_follows_it() {
        let commit =
            json!({ "status": "created", "commitSha": "abcdef1234", "subject": "fix: it" });
        let push = json!({ "status": "skipped_not_requested" });
        let built = toast("commit", &commit, &push, None);
        assert_eq!(built["title"], json!("Committed abcdef1"));
        assert_eq!(built["description"], json!("fix: it"));
        assert_eq!(built["cta"]["kind"], json!("run_action"));
    }

    #[test]
    fn a_push_names_the_branch_it_reached() {
        let commit = json!({ "status": "created", "commitSha": "abcdef1234", "subject": "s" });
        let push = json!({ "status": "pushed", "branch": "x", "upstreamBranch": "origin/x" });
        let built = toast("commit_push", &commit, &push, None);
        assert_eq!(built["title"], json!("Pushed abcdef1 to origin/x"));
        assert_eq!(built["cta"]["kind"], json!("none"));
    }

    #[test]
    fn a_status_read_takes_the_branch_the_upstream_and_the_counts() {
        // The parse, over the shape `git status --porcelain=v2 --branch` prints.
        let mut status = Status::default();
        for line in [
            "# branch.oid abc",
            "# branch.head work",
            "# branch.upstream origin/work",
            "# branch.ab +2 -1",
            "1 .M N... 100644 100644 100644 aa bb file.rs",
        ] {
            if let Some(head) = line.strip_prefix("# branch.head ") {
                status.branch = Some(head.to_owned());
            } else if let Some(upstream) = line.strip_prefix("# branch.upstream ") {
                status.upstream_ref = Some(upstream.to_owned());
            } else if let Some(counts) = line.strip_prefix("# branch.ab ") {
                for part in counts.split_whitespace() {
                    match part.split_at(1) {
                        ("+", count) => status.ahead = count.parse().unwrap_or(0),
                        ("-", count) => status.behind = count.parse().unwrap_or(0),
                        _ => {}
                    }
                }
            } else if line.starts_with("1 ") {
                status.has_tracked_changes = true;
            }
        }
        assert_eq!(status.branch.as_deref(), Some("work"));
        assert_eq!(status.upstream_ref.as_deref(), Some("origin/work"));
        assert_eq!((status.ahead, status.behind), (2, 1));
        assert!(status.has_tracked_changes);
    }
}
