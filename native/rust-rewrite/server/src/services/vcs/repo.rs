//! Repository reads and mutations behind `vcs.init`, `vcs.listRefs`, `vcs.createRef`,
//! `vcs.switchRef`, `vcs.pull` and the worktree methods. Each follows the pinned
//! `GitVcsDriverCore` command sequence; caches, checkout leases and the orchestration
//! checks around them are not ported.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::git::{
    GitCommandError, Output, RunFailure, checkout_failure_detail, display, fetch_failure_detail,
    git, is_non_repository_stderr, trim_ascii,
};
use crate::git_refs::{self, ListRefsQuery, RefKind, RefSnapshot, VcsRef};

const SHORT: Option<Duration> = Some(Duration::from_secs(5));

pub struct RepoPaths {
    pub common_dir: PathBuf,
    pub worktree_root: Option<PathBuf>,
    pub at_root: Option<bool>,
}

fn resolve_against(cwd: &Path, output: &str) -> PathBuf {
    let path = Path::new(output);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::fs::canonicalize(cwd)
            .unwrap_or_else(|_| cwd.to_path_buf())
            .join(path)
    };
    std::fs::canonicalize(&joined).unwrap_or(joined)
}

/// `resolveRepositoryPaths`: `None` for a missing folder or one outside any repository.
pub async fn repository_paths(cwd: &Path) -> Result<Option<RepoPaths>, GitCommandError> {
    if !cwd.is_dir() {
        return Ok(None);
    }
    let layout = git(
        "GitVcsDriver.resolveRepositoryPaths.layout",
        cwd,
        ["rev-parse", "--git-common-dir", "--show-toplevel"],
    )
    .timeout(SHORT)
    .run()
    .await?;
    let text = layout.text();
    let fields: Vec<&str> = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .split('\n')
        .collect();
    let (common_dir, worktree_root) =
        if layout.success() && fields.len() == 2 && fields.iter().all(|f| !f.is_empty()) {
            (
                resolve_against(cwd, fields[0]),
                Some(PathBuf::from(fields[1])),
            )
        } else {
            // A bare repository has no work tree, so --show-toplevel fails there.
            let common = git(
                "GitVcsDriver.resolveRepositoryPaths.commonDir",
                cwd,
                ["rev-parse", "--git-common-dir"],
            )
            .timeout(SHORT)
            .run()
            .await?;
            if !common.success() {
                if is_non_repository_stderr(&common.stderr) {
                    return Ok(None);
                }
                return Err(GitCommandError::exited(
                    "GitVcsDriver.resolveRepositoryPaths.commonDir",
                    cwd,
                    2,
                    &common,
                    "Failed to resolve the Git common directory.",
                ));
            }
            let output = common.text();
            (
                resolve_against(cwd, output.strip_suffix('\n').unwrap_or(&output)),
                None,
            )
        };
    let at_root = match (&worktree_root, std::fs::canonicalize(cwd)) {
        (Some(root), Ok(physical)) => Some(&physical == root),
        _ => None,
    };
    Ok(Some(RepoPaths {
        common_dir,
        worktree_root,
        at_root,
    }))
}

pub fn branch_name_from_head_ref(value: &str) -> Option<String> {
    trim_ascii(value)
        .strip_prefix("refs/heads/")
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

pub async fn current_branch(
    operation: &str,
    cwd: &Path,
) -> Result<Option<String>, GitCommandError> {
    let out = git(operation, cwd, ["symbolic-ref", "--quiet", "HEAD"])
        .timeout(SHORT)
        .run()
        .await?;
    Ok(out
        .success()
        .then(|| branch_name_from_head_ref(&out.text()))
        .flatten())
}

pub async fn read_config(cwd: &Path, key: &str) -> Result<Option<String>, GitCommandError> {
    let out = git(
        "GitVcsDriver.readConfigValue",
        cwd,
        ["config", "--get", key],
    )
    .run()
    .await?;
    let value = out.trimmed();
    Ok((out.success() && !value.is_empty()).then_some(value))
}

async fn write_config(cwd: &Path, key: &str, value: &str) -> Result<(), GitCommandError> {
    git("GitVcsDriver.writeConfigValue", cwd, ["config", key, value])
        .ok()
        .await
        .map(drop)
}

/// Remote names in Git's order.
pub async fn remote_names(cwd: &Path) -> Result<Vec<String>, GitCommandError> {
    let out = git("GitVcsDriver.listRemoteNames", cwd, ["remote"])
        .ok()
        .await?;
    Ok(out
        .text()
        .lines()
        .map(trim_ascii)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Longest remote names first, so `origin/team` wins over `origin` for `origin/team/x`.
fn by_length(names: &[String]) -> Vec<&str> {
    let mut sorted: Vec<&str> = names.iter().map(String::as_str).collect();
    sorted.sort_by_key(|name| std::cmp::Reverse(name.len()));
    sorted
}

/// `parseRemoteRefWithRemoteNames`: `(remote, branch)` for `remote/branch`.
pub fn split_remote_ref<'a>(name: &'a str, remotes: &[&'a str]) -> Option<(&'a str, &'a str)> {
    let name = trim_ascii(name);
    remotes.iter().find_map(|remote| {
        name.strip_prefix(remote)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|branch| !branch.is_empty())
            .map(|branch| (*remote, branch))
    })
}

async fn remote_default_branch(
    cwd: &Path,
    remote: &str,
) -> Result<Option<String>, GitCommandError> {
    let head = format!("refs/remotes/{remote}/HEAD");
    let out = git(
        "GitVcsDriver.resolveDefaultBranchName",
        cwd,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            "--symbolic-full-name",
            head.as_str(),
        ],
    )
    .timeout(SHORT)
    .run()
    .await?;
    let prefix = format!("refs/remotes/{remote}/");
    Ok(out
        .success()
        .then(|| {
            out.trimmed()
                .strip_prefix(&prefix)
                .filter(|name| !name.is_empty() && *name != "HEAD")
                .map(str::to_owned)
        })
        .flatten())
}

/// `resolvePrimaryDefaultBranchName`: origin's HEAD, else the first remote's when there is no origin.
pub async fn primary_default_branch(
    cwd: &Path,
    remotes: &[String],
) -> Result<Option<String>, GitCommandError> {
    if let Some(branch) = remote_default_branch(cwd, "origin").await? {
        return Ok(Some(branch));
    }
    match remotes.first() {
        Some(first) if !remotes.iter().any(|name| name == "origin") => {
            remote_default_branch(cwd, first).await
        }
        _ => Ok(None),
    }
}

/// `findPrimaryRemoteName`: origin when present, else the first remote.
pub fn primary_remote(remotes: &[String]) -> Option<&str> {
    remotes
        .iter()
        .find(|name| *name == "origin")
        .or_else(|| remotes.first())
        .map(String::as_str)
}

pub async fn ref_exists(cwd: &Path, full_ref: &str) -> Result<bool, GitCommandError> {
    Ok(git(
        "GitVcsDriver.refExists",
        cwd,
        ["show-ref", "--verify", "--quiet", full_ref],
    )
    .timeout(SHORT)
    .run()
    .await?
    .success())
}

fn refuse_option_like(
    operation: &str,
    cwd: &Path,
    name: Option<&str>,
) -> Result<(), GitCommandError> {
    match name {
        Some(name) if name != "-" && name.starts_with('-') => Err(GitCommandError::new(
            operation,
            "git",
            cwd,
            "Ref names cannot start with '-'.",
        )),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- vcs.init

/// `VcsProvisioningService.initRepository` with the git driver; failures are `VcsError` members.
pub async fn init(spawn_cwd: &Path, cwd: &Path, kind: Option<&str>) -> Result<(), Value> {
    match kind.unwrap_or("git") {
        "git" => {}
        "unknown" => {
            return Err(json!({
                "_tag": "VcsUnsupportedOperationError",
                "operation": "VcsProvisioningService.resolveRequestedKind",
                "kind": "unknown",
                "detail": "A concrete VCS driver kind is required for repository provisioning.",
            }));
        }
        other => {
            return Err(json!({
                "_tag": "VcsUnsupportedOperationError",
                "operation": "VcsDriverRegistry.get",
                "kind": other,
                "detail": format!("No {other} VCS driver is registered."),
            }));
        }
    }
    let operation = "GitVcsDriver.initRepository";
    let cwd_text = display(cwd);
    let base =
        json!({"operation": operation, "command": "git", "cwd": cwd_text, "argumentCount": 3});
    let with = |tag: &str, extra: Value| {
        let mut error = base.clone();
        error["_tag"] = json!(tag);
        if let (Some(error), Value::Object(extra)) = (error.as_object_mut(), extra) {
            error.extend(extra);
        }
        error
    };
    // `git -C <cwd>` from the server's own folder, as the original runs it.
    let out = git(
        operation,
        spawn_cwd,
        [
            Path::new("-C").as_os_str(),
            cwd.as_os_str(),
            "init".as_ref(),
        ],
    )
    .timeout(Some(Duration::from_secs(10)))
    .max_output(64 * 1024)
    .truncate()
    .run_raw()
    .await;
    match out {
        Ok(out) if out.success() => Ok(()),
        Ok(out) => {
            let lower = out.stderr.to_lowercase();
            let auth = [
                "authentication failed",
                "not logged in",
                "no oauth token",
                "unauthorized",
            ];
            let limited = [
                "api rate limit",
                "rate limit exceeded",
                "secondary rate limit",
                "too many requests",
                "http 429",
            ];
            let (kind, detail) = if auth.iter().any(|s| lower.contains(s)) {
                ("authentication", "Authentication failed.")
            } else if limited.iter().any(|s| lower.contains(s)) {
                ("rate-limited", "API rate limit exceeded.")
            } else {
                ("command-failed", "Process exited with a non-zero status.")
            };
            match out.code {
                None => Err(with("VcsProcessMissingExitCodeError", json!({}))),
                Some(code) => Err(with(
                    "VcsProcessExitError",
                    json!({
                        "exitCode": code,
                        "detail": detail,
                        "failureKind": kind,
                        "stderrLength": out.stderr.encode_utf16().count(),
                        "stderrTruncated": out.stderr_truncated,
                    }),
                )),
            }
        }
        Err(RunFailure::Timeout(limit)) => Err(with(
            "VcsProcessTimeoutError",
            json!({"timeoutMs": limit.as_millis() as u64}),
        )),
        Err(RunFailure::OutputLimit { max, observed }) => Err(with(
            "VcsProcessOutputLimitError",
            json!({"stream": "stdout", "maxBytes": max, "observedBytes": observed}),
        )),
        Err(RunFailure::Wait) => Err(with(
            "VcsProcessOutputReadError",
            json!({"stream": "exitCode", "cause": "Failed to read the exit code."}),
        )),
        Err(RunFailure::Spawn) => Err(with(
            "VcsProcessSpawnError",
            json!({"cause": "Failed to spawn git."}),
        )),
    }
}

// ---------------------------------------------------------------- vcs.listRefs

pub struct ListRefsInput {
    pub query: Option<String>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
    pub include_matching_remote_refs: bool,
    pub ref_kind: RefKind,
}

struct OwnedRef {
    name: String,
    remote_name: Option<String>,
    upstream_ref: Option<String>,
    is_default: bool,
    worktree_path: Option<String>,
    last_commit: i64,
}

/// `parseWorktreeBranchPaths`: branch -> checkout path, skipping prunable records.
fn worktree_branch_paths(stdout: &str) -> HashMap<String, String> {
    let mut paths = HashMap::new();
    for record in stdout.split("\0\0") {
        let mut path = None;
        let mut branch = None;
        let mut prunable = false;
        for field in record.split('\0') {
            if let Some(value) = field.strip_prefix("worktree ") {
                path = Some(value);
            } else if let Some(value) = field.strip_prefix("branch refs/heads/") {
                branch = Some(value);
            } else if field == "prunable" || field.starts_with("prunable ") {
                prunable = true;
            }
        }
        if let (Some(path), Some(branch), false) = (path, branch, prunable) {
            paths.insert(branch.to_owned(), path.to_owned());
        }
    }
    paths
}

pub async fn list_refs(cwd: &Path, input: ListRefsInput) -> Result<Value, GitCommandError> {
    let query = ListRefsQuery {
        query: input.query.as_deref(),
        cursor: input.cursor,
        limit: input.limit,
        include_matching_remote_refs: input.include_matching_remote_refs,
        ref_kind: input.ref_kind,
    };
    let page_error = |error: git_refs::ListRefsError| {
        GitCommandError::new("GitVcsDriver.listRefs", "git", cwd, error.to_string())
    };
    let Some(paths) = repository_paths(cwd).await? else {
        let page = git_refs::list_refs_page(None, query).map_err(page_error)?;
        return Ok(serde_json::to_value(page).expect("serializable"));
    };
    let (refs, remotes, worktrees, current) = tokio::try_join!(
        git(
            "GitVcsDriver.listRefs.snapshotRefs",
            cwd,
            [
                "for-each-ref",
                "--format=%(refname)%09%(committerdate:unix)%09%(symref)%09%(upstream)",
                "refs/heads",
                "refs/remotes",
            ],
        )
        .max_output(16 * 1024 * 1024)
        .fallback("Git ref snapshot enumeration failed.")
        .ok(),
        async {
            let out = git("GitVcsDriver.listRefs.remoteNames", cwd, ["remote"])
                .timeout(SHORT)
                .run()
                .await?;
            Ok(if out.success() {
                out.text()
                    .lines()
                    .map(trim_ascii)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect()
            } else {
                Vec::new()
            })
        },
        git(
            "GitVcsDriver.readWorktreeBranchPaths",
            cwd,
            ["worktree", "list", "--porcelain", "-z"],
        )
        .max_output(16 * 1024 * 1024)
        .run(),
        current_branch("GitVcsDriver.listRefs.currentBranch", cwd),
    )?;
    let remotes: Vec<String> = remotes;
    let worktrees = if worktrees.success() {
        worktree_branch_paths(&worktrees.text())
    } else {
        HashMap::new()
    };
    let origin_default = remote_default_branch(cwd, "origin").await?;
    let fallback_remote = match (&origin_default, remotes.first()) {
        (None, Some(first)) if !remotes.iter().any(|name| name == "origin") => Some(first.clone()),
        _ => None,
    };
    let default_branch = match &fallback_remote {
        Some(remote) => remote_default_branch(cwd, remote).await?,
        None => origin_default,
    };
    let default_remote = fallback_remote.as_deref().unwrap_or("origin");
    let sorted_remotes = by_length(&remotes);
    let mut locals = Vec::new();
    let mut remote_refs = Vec::new();
    let text = refs.text();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let mut fields = line.split('\t');
        let (Some(full), last, symref, upstream) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if full.is_empty() || symref.is_some_and(|target| !target.is_empty()) {
            continue;
        }
        let last_commit = last.and_then(|raw| raw.parse().ok()).unwrap_or(0);
        if let Some(name) = full.strip_prefix("refs/heads/") {
            locals.push(OwnedRef {
                name: name.to_owned(),
                remote_name: None,
                upstream_ref: upstream.filter(|u| !u.is_empty()).map(str::to_owned),
                is_default: default_branch.as_deref() == Some(name),
                worktree_path: worktrees.get(name).cloned(),
                last_commit,
            });
        } else if let Some(name) = full.strip_prefix("refs/remotes/") {
            let parsed = split_remote_ref(name, &sorted_remotes);
            remote_refs.push(OwnedRef {
                name: name.to_owned(),
                remote_name: parsed.map(|(remote, _)| remote.to_owned()),
                upstream_ref: None,
                is_default: default_branch
                    .as_deref()
                    .is_some_and(|default| parsed == Some((default_remote, default))),
                worktree_path: None,
                last_commit,
            });
        }
    }
    let by_recency = |a: &OwnedRef, b: &OwnedRef| {
        b.last_commit
            .cmp(&a.last_commit)
            .then_with(|| a.name.cmp(&b.name))
    };
    locals.sort_by(by_recency);
    remote_refs.sort_by(by_recency);
    fn view(row: &OwnedRef, is_remote: bool) -> VcsRef<'_> {
        VcsRef {
            name: &row.name,
            is_remote: Some(is_remote),
            remote_name: row.remote_name.as_deref(),
            upstream_ref: row.upstream_ref.as_deref(),
            current: false,
            is_default: row.is_default,
            worktree_path: row.worktree_path.as_deref(),
        }
    }
    let local_views: Vec<VcsRef<'_>> = locals.iter().map(|row| view(row, false)).collect();
    let remote_views: Vec<VcsRef<'_>> = remote_refs.iter().map(|row| view(row, true)).collect();
    let root = paths.worktree_root.as_deref().map(display);
    let page = git_refs::list_refs_page(
        Some(RefSnapshot {
            local_refs: &local_views,
            remote_refs: &remote_views,
            current_ref: current.as_deref(),
            worktree_root: root.as_deref(),
            is_at_repository_root: paths.at_root,
            has_primary_remote: !remotes.is_empty(),
        }),
        query,
    )
    .map_err(page_error)?;
    Ok(serde_json::to_value(page).expect("serializable"))
}

// ---------------------------------------------------------------- refs

fn tracking_branch_for(stdout: &str, upstream: &str) -> Option<String> {
    stdout.lines().find_map(|line| {
        let (name, tracked) = line.split_once('\t')?;
        (trim_ascii(tracked) == upstream && !name.is_empty()).then(|| name.to_owned())
    })
}

/// `switchRef`: a local branch, else a local branch already tracking the remote ref, else a new
/// tracking branch for it. The checkout ends with `--` so a stale ref never becomes a path checkout.
pub async fn switch_ref(cwd: &Path, ref_name: &str) -> Result<Value, GitCommandError> {
    let local_ref = format!("refs/heads/{ref_name}");
    let remote_ref = format!("refs/remotes/{ref_name}");
    let (local_exists, remote_exists) =
        tokio::try_join!(ref_exists(cwd, &local_ref), ref_exists(cwd, &remote_ref))?;
    let remote_only = remote_exists && !local_exists;
    let tracking = if remote_only {
        let out = git(
            "GitVcsDriver.switchRef.localTrackingBranch",
            cwd,
            [
                "for-each-ref",
                "--format=%(refname:lstrip=2)\t%(upstream)",
                "refs/heads",
            ],
        )
        .timeout(SHORT)
        .run()
        .await?;
        out.success()
            .then(|| tracking_branch_for(&out.text(), &remote_ref))
            .flatten()
    } else {
        None
    };
    let candidate = if remote_only && tracking.is_none() {
        let remotes = remote_names(cwd).await.unwrap_or_default();
        split_remote_ref(ref_name, &by_length(&remotes))
            .map(|(_, branch)| branch.to_owned())
            .or_else(|| {
                ref_name
                    .split_once('/')
                    .map(|(_, rest)| rest.to_owned())
                    .filter(|rest| !rest.is_empty())
            })
    } else {
        None
    };
    let candidate_exists = match &candidate {
        Some(name) => ref_exists(cwd, &format!("refs/heads/{name}")).await?,
        None => false,
    };
    let new_tracking = candidate.clone().filter(|_| !candidate_exists);
    let checkout: Vec<String> = if local_exists {
        vec!["checkout".into(), ref_name.into()]
    } else if let Some(name) = &new_tracking {
        vec!["checkout".into(), name.clone()]
    } else if let Some(name) = &tracking {
        vec!["checkout".into(), name.clone()]
    } else if remote_exists {
        match &candidate {
            Some(name) => vec![
                "checkout".into(),
                "--track".into(),
                "-b".into(),
                name.clone(),
                remote_ref.clone(),
            ],
            None => vec!["checkout".into(), "--track".into(), ref_name.into()],
        }
    } else {
        vec!["checkout".into(), ref_name.into()]
    };
    refuse_option_like(
        "GitVcsDriver.switchRef",
        cwd,
        checkout.last().map(String::as_str),
    )?;
    if let Some(name) = &new_tracking {
        git(
            "GitVcsDriver.switchRef.createTrackingBranch",
            cwd,
            [
                "branch",
                "--no-track",
                "--",
                name.as_str(),
                remote_ref.as_str(),
            ],
        )
        .fallback("git branch create failed")
        .ok()
        .await?;
        let upstream = format!("--set-upstream-to={remote_ref}");
        if let Err(error) = git(
            "GitVcsDriver.switchRef.trackRemote",
            cwd,
            ["branch", upstream.as_str(), "--", name.as_str()],
        )
        .ok()
        .await
        {
            // An untracked branch of this name would make every later switch to the remote detach.
            let branch_ref = format!("refs/heads/{name}");
            let _ = git(
                "GitVcsDriver.switchRef.removeUntrackedBranch",
                cwd,
                ["update-ref", "-d", branch_ref.as_str(), remote_ref.as_str()],
            )
            .run()
            .await;
            return Err(error);
        }
    }
    let mut args = checkout.clone();
    args.push("--".into());
    // Killing a checkout midway leaves a half-updated working tree, so it has no deadline.
    let command = git("GitVcsDriver.switchRef.checkout", cwd, &args).timeout(None);
    let out = command.run().await?;
    if !out.success() {
        return Err(GitCommandError::exited(
            "GitVcsDriver.switchRef.checkout",
            cwd,
            args.len(),
            &out,
            checkout_failure_detail(&out.stderr),
        ));
    }
    let current = git(
        "GitVcsDriver.switchRef.currentBranch",
        cwd,
        ["branch", "--show-current"],
    )
    .ok()
    .await?
    .trimmed();
    Ok(json!({ "refName": (!current.is_empty()).then_some(current) }))
}

pub async fn create_ref(
    cwd: &Path,
    ref_name: &str,
    switch: bool,
) -> Result<Value, GitCommandError> {
    git("GitVcsDriver.createRef", cwd, ["branch", "--", ref_name])
        .timeout(Some(Duration::from_secs(10)))
        .fallback("git branch create failed")
        .ok()
        .await?;
    if switch {
        switch_ref(cwd, ref_name).await?;
    }
    Ok(json!({ "refName": ref_name }))
}

// ---------------------------------------------------------------- vcs.pull

/// `readCurrentUpstreamRef`: `origin/main` style, or `None` without an upstream.
pub async fn current_upstream(
    cwd: &Path,
    branch: Option<&str>,
) -> Result<Option<String>, GitCommandError> {
    let spec = format!("{}@{{upstream}}", branch.unwrap_or(""));
    let out = git(
        "GitVcsDriver.resolveCurrentUpstream",
        cwd,
        ["rev-parse", "--symbolic-full-name", spec.as_str()],
    )
    .run()
    .await?;
    let full = out.trimmed();
    let short = full
        .strip_prefix("refs/remotes/")
        .or_else(|| full.strip_prefix("refs/heads/"))
        .unwrap_or(&full);
    Ok((!short.is_empty() && short != spec).then(|| short.to_owned()))
}

async fn head_sha(operation: &str, cwd: &Path) -> Result<String, GitCommandError> {
    Ok(git(operation, cwd, ["rev-parse", "HEAD"])
        .run()
        .await?
        .trimmed())
}

pub async fn pull(cwd: &Path, expected: Option<&str>) -> Result<Value, GitCommandError> {
    let (branch, mut upstream) = tokio::try_join!(
        current_branch("GitVcsDriver.pullCurrentBranch.branch", cwd),
        current_upstream(cwd, None),
    )?;
    let refuse = |detail: &str| {
        GitCommandError::new("GitVcsDriver.pullCurrentBranch", "git", cwd, detail)
            .with_argument_count(2)
    };
    let Some(branch) = branch else {
        return Err(refuse("Cannot pull from detached HEAD."));
    };
    if expected.is_some_and(|name| name != branch) {
        return Err(refuse(
            "The confirmed branch is no longer checked out. Refresh before pulling.",
        ));
    }
    // `@{upstream}` needs the tracking ref, which an unborn branch's first pull has not fetched.
    if upstream.is_none() {
        let head = git(
            "GitVcsDriver.pullCurrentBranch.head",
            cwd,
            ["rev-parse", "--verify", "--quiet", "HEAD"],
        )
        .run()
        .await?;
        if !head.success() {
            let remote = read_config(cwd, &format!("branch.{branch}.remote")).await?;
            let merge = read_config(cwd, &format!("branch.{branch}.merge")).await?;
            if let (Some(remote), Some(merge)) = (remote, merge) {
                let merge = merge
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&merge)
                    .to_owned();
                upstream = Some(if remote == "." {
                    merge
                } else {
                    format!("{remote}/{merge}")
                });
            }
        }
    }
    let Some(upstream) = upstream else {
        return Err(refuse(
            "Current branch has no upstream configured. Push with upstream first.",
        ));
    };
    let before = head_sha("GitVcsDriver.pullCurrentBranch.beforeSha", cwd).await?;
    // A deadline would kill git mid-checkout and strand a half-updated tree; the output only
    // matters for classification, so a large fast-forward's diffstat is truncated, not fatal.
    let args = ["pull", "--ff-only"];
    let out: Output = git("GitVcsDriver.pullCurrentBranch.pull", cwd, args)
        .timeout(None)
        .truncate()
        .run()
        .await?;
    if !out.success() {
        return Err(GitCommandError::exited(
            "GitVcsDriver.pullCurrentBranch.pull",
            cwd,
            args.len(),
            &out,
            fetch_failure_detail(&out.stderr).unwrap_or("git pull failed"),
        ));
    }
    let after = head_sha("GitVcsDriver.pullCurrentBranch.afterSha", cwd).await?;
    let status = if !before.is_empty() && before == after {
        "skipped_up_to_date"
    } else {
        "pulled"
    };
    Ok(json!({ "status": status, "refName": branch, "upstreamRef": upstream }))
}

// ---------------------------------------------------------------- worktrees

pub struct CreateWorktreeInput {
    pub ref_name: String,
    pub new_ref_name: Option<String>,
    pub base_ref_name: Option<String>,
}

/// `resolveBranchBase`: the full ref a base name resolves to, and its branch name.
async fn branch_base(
    cwd: &Path,
    ref_name: &str,
) -> Result<Option<(String, String)>, GitCommandError> {
    let out = git(
        "GitVcsDriver.resolveBranchName.resolveRef",
        cwd,
        [
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--end-of-options",
            ref_name,
        ],
    )
    .run()
    .await?;
    let remotes = remote_names(cwd).await.unwrap_or_default();
    if !out.success() {
        if is_non_repository_stderr(&out.stderr)
            || matches!(ref_name, "HEAD" | "@")
            || ref_name.starts_with("refs/")
        {
            return Ok(None);
        }
        let Some(remote) = primary_remote(&remotes) else {
            return Ok(None);
        };
        let full = format!("refs/remotes/{remote}/{ref_name}");
        return Ok(ref_exists(cwd, &full)
            .await?
            .then(|| (full, ref_name.to_owned())));
    }
    let full = out.trimmed();
    if let Some(branch) = full.strip_prefix("refs/heads/") {
        return Ok(Some((full.clone(), branch.to_owned())));
    }
    let Some(short) = full.strip_prefix("refs/remotes/") else {
        return Ok(None);
    };
    Ok(split_remote_ref(short, &by_length(&remotes))
        .map(|(_, branch)| (full.clone(), branch.to_owned())))
}

/// The original's stable folder for a branch: `<worktrees>/<repo>/<branch prefix>-<hash>`,
/// suffixed `-2`, `-3`... when a folder left by an earlier worktree is in the way.
pub fn managed_worktree_path(
    worktrees_dir: &Path,
    cwd: &Path,
    common_dir: &Path,
    branch: &str,
) -> PathBuf {
    let repo_name = cwd
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut identity = display(common_dir).into_bytes();
    identity.push(0);
    identity.extend_from_slice(branch.as_bytes());
    let hash = hex::encode(Sha256::digest(&identity));
    let mut prefix = String::new();
    for character in branch.replace('/', "-").chars() {
        if prefix.len() + character.len_utf8() > 23 {
            break;
        }
        prefix.push(character);
    }
    let base = worktrees_dir
        .join(repo_name)
        .join(format!("{prefix}-{}", &hash[..16]));
    let mut path = base.clone();
    let mut suffix = 2;
    while path.exists() {
        path = PathBuf::from(format!("{}-{suffix}", base.display()));
        suffix += 1;
    }
    path
}

pub async fn create_worktree(
    cwd: &Path,
    worktrees_dir: &Path,
    input: CreateWorktreeInput,
) -> Result<Value, GitCommandError> {
    let operation = "GitVcsDriver.createWorktree";
    refuse_option_like(operation, cwd, Some(&input.ref_name))?;
    refuse_option_like(operation, cwd, input.new_ref_name.as_deref())?;
    let prefix = git(
        "GitVcsDriver.createWorktree.checkRoot",
        cwd,
        ["rev-parse", "--show-prefix"],
    )
    .timeout(SHORT)
    .ok()
    .await?;
    // A tracked subfolder is a monorepo package; an untracked one only sits inside the repository.
    if !prefix.trimmed().is_empty()
        && !git(
            "GitVcsDriver.createWorktree.checkTracked",
            cwd,
            ["rev-parse", "--verify", "--quiet", "HEAD:./"],
        )
        .timeout(SHORT)
        .run()
        .await?
        .success()
    {
        let root = repository_paths(cwd)
            .await?
            .and_then(|paths| paths.worktree_root)
            .map_or_else(|| "an ancestor folder".to_owned(), |root| display(&root));
        return Err(GitCommandError::new(
            operation,
            "git worktree add",
            cwd,
            format!(
                "Cannot create a worktree from \"{}\" because it is not tracked by the Git repository at \"{root}\" that contains it. Add the repository root as a project to create a worktree of that repository, or run git init in the project folder to give it its own repository.",
                display(cwd)
            ),
        ));
    }
    let target = input
        .new_ref_name
        .clone()
        .unwrap_or_else(|| input.ref_name.clone());
    let common_dir = repository_paths(cwd)
        .await?
        .map(|paths| paths.common_dir)
        .ok_or_else(|| {
            GitCommandError::new(
                operation,
                "git worktree add",
                cwd,
                "git worktree add failed",
            )
        })?;
    let path = managed_worktree_path(worktrees_dir, cwd, &common_dir, &target);
    if let Some(new_ref) = &input.new_ref_name {
        git(
            "GitVcsDriver.createWorktree.createBranch",
            cwd,
            [
                "branch",
                "--no-track",
                "--",
                new_ref.as_str(),
                input.ref_name.as_str(),
            ],
        )
        .fallback("git branch failed")
        .ok()
        .await?;
        let start = git(
            "GitVcsDriver.createWorktree.createBranch.resolveStartPoint",
            cwd,
            ["rev-parse", "--symbolic-full-name", input.ref_name.as_str()],
        )
        .run()
        .await?;
        let start_ref = if start.success() {
            start.trimmed()
        } else {
            String::new()
        };
        if start_ref.starts_with("refs/remotes/") {
            let upstream = format!("--set-upstream-to={start_ref}");
            // The branch still works untracked; the original only logs this failure.
            let _ = git(
                "GitVcsDriver.createWorktree.createBranch.track",
                cwd,
                ["branch", upstream.as_str(), "--", new_ref.as_str()],
            )
            .ok()
            .await;
        }
    }
    let workers = read_config(cwd, "checkout.workers")
        .await?
        .unwrap_or_else(|| "0".to_owned());
    let base = match (&input.new_ref_name, &input.base_ref_name) {
        (Some(_), Some(base)) => branch_base(cwd, base).await.unwrap_or(None),
        _ => None,
    };
    let workers_arg = format!("checkout.workers={workers}");
    let checkout_ref = input.new_ref_name.as_deref().unwrap_or(&input.ref_name);
    let added = git(
        operation,
        cwd,
        [
            "-c".as_ref(),
            workers_arg.as_ref(),
            "worktree".as_ref(),
            "add".as_ref(),
            "--".as_ref(),
            path.as_os_str(),
            checkout_ref.as_ref(),
        ],
    )
    .timeout(None)
    .truncate()
    .fallback("git worktree add failed")
    .ok()
    .await;
    if let Err(error) = added {
        if let Some(new_ref) = &input.new_ref_name {
            // Recovery: a branch made only for this worktree must not outlive its failure.
            let _ = git(
                "GitVcsDriver.deleteLocalBranch",
                cwd,
                ["branch", "-D", "--", new_ref.as_str()],
            )
            .run()
            .await;
        }
        return Err(error);
    }
    if let (Some(new_ref), Some((base_ref, base_branch))) = (&input.new_ref_name, base) {
        // A failed base record only loses the review default; the original logs and continues.
        let _ = write_config(
            cwd,
            &format!("branch.{new_ref}.t3-merge-base"),
            &base_branch,
        )
        .await;
        if base_ref.starts_with("refs/remotes/") {
            let _ = write_config(
                cwd,
                &format!("branch.{new_ref}.t3-merge-base-ref"),
                &base_ref,
            )
            .await;
        }
    }
    Ok(json!({ "worktree": { "path": display(&path), "refName": target } }))
}

fn is_missing_worktree_stderr(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("is not a working tree") || lower.contains("cannot remove working tree")
}

pub async fn remove_worktree(
    cwd: &Path,
    target: &Path,
    force: bool,
) -> Result<(), GitCommandError> {
    // Deleting through a symlink would only unlink the alias and leave the checkout.
    let target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let mut args: Vec<&std::ffi::OsStr> = [
        // Git's untracked-file refusal honors status.showUntrackedFiles=no and would delete them.
        "-c",
        "status.showUntrackedFiles=normal",
        "worktree",
        "remove",
    ]
    .map(std::ffi::OsStr::new)
    .to_vec();
    if force {
        args.push("--force".as_ref());
    }
    args.push("--".as_ref());
    args.push(target.as_os_str());
    let command =
        git("GitVcsDriver.removeWorktree", cwd, &args).timeout(Some(Duration::from_secs(300)));
    let argument_count = command.argument_count();
    let out = command.run().await?;
    if out.success() {
        return Ok(());
    }
    // Threads share paths and outside Git can remove worktrees; already-gone removals are no-ops.
    if is_missing_worktree_stderr(&out.stderr) && !target.exists() {
        git("GitVcsDriver.pruneWorktrees", cwd, ["worktree", "prune"])
            .timeout(Some(Duration::from_secs(15)))
            .ok()
            .await?;
        return Ok(());
    }
    Err(GitCommandError::exited(
        "GitVcsDriver.removeWorktree",
        cwd,
        argument_count,
        &out,
        "git worktree remove failed",
    )
    .without_reason())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_paths_skip_prunable_records() {
        let stdout = "worktree /a\0HEAD 1\0branch refs/heads/main\0\0worktree /b\0HEAD 2\0branch refs/heads/gone\0prunable gitdir file points to non-existent location\0\0worktree /c\0HEAD 3\0detached\0\0";
        let paths = worktree_branch_paths(stdout);
        assert_eq!(paths.get("main").map(String::as_str), Some("/a"));
        assert!(!paths.contains_key("gone"));
        assert_eq!(paths.len(), 1);
    }

    #[test]
    fn remote_refs_split_on_the_longest_remote() {
        let remotes = vec!["origin".to_owned(), "origin/team".to_owned()];
        let sorted = by_length(&remotes);
        assert_eq!(
            split_remote_ref("origin/team/x", &sorted),
            Some(("origin/team", "x"))
        );
        assert_eq!(
            split_remote_ref("origin/main", &sorted),
            Some(("origin", "main"))
        );
        assert_eq!(split_remote_ref("origin/", &sorted), None);
    }

    #[test]
    fn managed_path_keeps_a_short_branch_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = managed_worktree_path(
            dir.path(),
            Path::new("/work/repo"),
            Path::new("/work/repo/.git"),
            "feature/a-very-long-branch-name-here",
        );
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let (prefix, hash) = name.rsplit_once('-').unwrap();
        assert_eq!(prefix, "feature-a-very-long-bra");
        assert_eq!(hash.len(), 16);
        assert_eq!(path.parent().unwrap(), dir.path().join("repo"));
        std::fs::create_dir_all(&path).unwrap();
        let next = managed_worktree_path(
            dir.path(),
            Path::new("/work/repo"),
            Path::new("/work/repo/.git"),
            "feature/a-very-long-branch-name-here",
        );
        assert_eq!(next, PathBuf::from(format!("{}-2", path.display())));
    }
}
