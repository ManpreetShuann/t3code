//! Status reads behind `vcs.refreshStatus`, `vcs.refreshBranch` and the two status streams:
//! the local part (`readStatusDetailsLocal`), the remote part (`readStatusDetailsRemote`)
//! and the checked-out branch. Remote counts compare against tracking refs already on disk;
//! nothing here fetches.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::git::{
    GitCommandError, display, git, is_non_repository_stderr, is_unborn_head_stderr, trim_ascii,
};
use super::repo::{
    branch_name_from_head_ref, current_branch, current_upstream, primary_default_branch,
    primary_remote, read_config, ref_exists, remote_names,
};
use crate::git_status::{self, LocalGitStatus, LocalStatusFacts};

const SHOWN_UNTRACKED: [&str; 6] = ["normal", "all", "true", "yes", "on", "1"];

pub fn not_repository_local() -> Value {
    serde_json::to_value(LocalGitStatus::not_repository()).expect("serializable")
}

/// `mergeGitStatusParts`, with the original's empty remote part when there is none.
pub fn merge(local: &Value, remote: Option<&Value>) -> Value {
    let mut merged = local.clone();
    let remote = remote.cloned().unwrap_or_else(|| {
        json!({"hasUpstream": false, "aheadCount": 0, "behindCount": 0, "aheadOfDefaultCount": 0, "pr": null})
    });
    if let (Some(merged), Value::Object(remote)) = (merged.as_object_mut(), remote) {
        merged.extend(remote);
    }
    merged
}

async fn numstat(cwd: &Path, reference: &str) -> Result<super::git::Output, GitCommandError> {
    git(
        "GitVcsDriver.statusDetails.numstat",
        cwd,
        ["diff-index", "-M", "--numstat", "-z", reference, "--"],
    )
    .max_output(crate::git_numstat::MAX_NUMSTAT_BYTES)
    .run()
    .await
}

pub async fn local_status(cwd: &Path) -> Result<Value, GitCommandError> {
    if !cwd.is_dir() {
        return Ok(not_repository_local());
    }
    let hidden = read_config(cwd, "status.showUntrackedFiles")
        .await
        .ok()
        .flatten()
        .is_some_and(|value| !SHOWN_UNTRACKED.contains(&value.to_lowercase().as_str()));
    let mut args = vec![
        "status",
        "--porcelain=2",
        "--branch",
        "-z",
        "--no-ahead-behind",
    ];
    if hidden {
        // Hidden untracked files could not be committed; `all` stays as configured.
        args.push("--untracked-files=normal");
    }
    let status = git("GitVcsDriver.statusDetails.status", cwd, &args)
        .max_output(git_status::MAX_STATUS_BYTES)
        .run()
        .await?;
    if !status.success() {
        if is_non_repository_stderr(&status.stderr) {
            return Ok(not_repository_local());
        }
        return Err(GitCommandError::exited(
            "GitVcsDriver.statusDetails.status",
            cwd,
            args.len(),
            &status,
            "Git command exited with a non-zero status.",
        ));
    }
    let remotes = remote_names(cwd).await.unwrap_or_default();
    let default_branch = if remotes.is_empty() {
        None
    } else {
        primary_default_branch(cwd, &remotes).await.unwrap_or(None)
    };
    let root = git(
        "GitVcsDriver.resolveRepositoryPaths.worktreeRoot",
        cwd,
        ["rev-parse", "--show-toplevel"],
    )
    .run()
    .await?;
    let root_text = root.text();
    let root_path = (root.success() && root_text.len() > 1).then(|| {
        root_text
            .strip_suffix('\n')
            .unwrap_or(&root_text)
            .to_owned()
    });
    let unreadable = |_| {
        GitCommandError::new(
            "GitVcsDriver.statusDetails.status",
            "git",
            cwd,
            "Git status output could not be read.",
        )
    };
    let parsed = git_status::parse_porcelain_v2(&status.stdout).map_err(unreadable)?;
    let output = if parsed.entries.is_empty() {
        None
    } else {
        let head = numstat(cwd, "HEAD").await?;
        let result = if !head.success() && is_unborn_head_stderr(&head.stderr) {
            numstat(cwd, &super::review::empty_tree(cwd).await?).await?
        } else {
            head
        };
        if !result.success() {
            return Err(GitCommandError::exited(
                "GitVcsDriver.statusDetails.numstat",
                cwd,
                6,
                &result,
                "git diff-index --numstat failed.",
            ));
        }
        Some(result.stdout)
    };
    let stats: Vec<_> = crate::git_numstat::parse_numstat(output.as_deref().unwrap_or_default())
        .map_err(|error| {
            GitCommandError::new(
                "GitVcsDriver.statusDetails.numstat",
                "git",
                cwd,
                error.to_string(),
            )
        })?
        .into_iter()
        .map(|row| git_status::DiffStat {
            path: row.path,
            insertions: row.insertions,
            deletions: row.deletions,
        })
        .collect();
    let local = git_status::project_local_git_status(
        &parsed,
        LocalStatusFacts {
            has_primary_remote: !remotes.is_empty(),
            default_ref: default_branch.as_deref(),
            root_path: root_path.as_deref(),
        },
        &stats,
    )
    .map_err(unreadable)?;
    Ok(serde_json::to_value(local).expect("serializable"))
}

/// `resolveBaseBranchForNoUpstream`: `(baseRef, comparisonRef)` for a branch without upstream.
pub async fn base_for_branch(
    cwd: &Path,
    branch: &str,
    allow_remote_of_current: bool,
) -> Result<Option<(String, String)>, GitCommandError> {
    if let Some(configured) =
        read_config(cwd, &format!("branch.{branch}.t3-merge-base-ref")).await?
        && (configured.starts_with("refs/heads/") || configured.starts_with("refs/remotes/"))
        && ref_exists(cwd, &configured).await?
    {
        let short = configured.trim_start_matches("refs/remotes/").to_owned();
        let base = if ref_exists(cwd, &format!("refs/heads/{short}")).await? {
            configured.clone()
        } else {
            short
        };
        return Ok(Some((base, configured)));
    }
    let configured = match read_config(cwd, &format!("branch.{branch}.t3-merge-base")).await? {
        Some(value) => Some(value),
        None => read_config(cwd, &format!("branch.{branch}.gh-merge-base")).await?,
    };
    let remotes = remote_names(cwd).await.unwrap_or_default();
    let primary = primary_remote(&remotes).map(str::to_owned);
    let primary_default = if primary.is_some() {
        primary_default_branch(cwd, &remotes).await.unwrap_or(None)
    } else {
        None
    };
    let candidates = [
        configured,
        primary_default,
        Some("main".into()),
        Some("master".into()),
    ];
    for candidate in candidates.into_iter().flatten() {
        let remote_prefix = primary
            .as_deref()
            .filter(|remote| *remote != "origin")
            .map(|remote| format!("{remote}/"));
        let name = candidate
            .strip_prefix("origin/")
            .or_else(|| {
                remote_prefix
                    .as_deref()
                    .and_then(|prefix| candidate.strip_prefix(prefix))
            })
            .unwrap_or(&candidate);
        if name.is_empty() {
            continue;
        }
        if name == branch {
            if !allow_remote_of_current {
                continue;
            }
            if let Some(tracked) = tracked_remote_base(cwd, branch).await? {
                return Ok(Some(tracked));
            }
        }
        if let Some(remote) = &primary {
            let full = format!("refs/remotes/{remote}/{name}");
            if ref_exists(cwd, &full).await? {
                return Ok(Some((format!("{remote}/{name}"), full)));
            }
        }
        if name != branch && ref_exists(cwd, &format!("refs/heads/{name}")).await? {
            return Ok(Some((name.to_owned(), format!("refs/heads/{name}"))));
        }
    }
    Ok(None)
}

async fn tracked_remote_base(
    cwd: &Path,
    branch: &str,
) -> Result<Option<(String, String)>, GitCommandError> {
    let spec = format!("{branch}@{{upstream}}");
    let out = git(
        "GitVcsDriver.resolveTrackedRemoteBaseRef",
        cwd,
        ["rev-parse", "--symbolic-full-name", spec.as_str()],
    )
    .run()
    .await?;
    let full = out.trimmed();
    Ok((out.success() && full.starts_with("refs/remotes/"))
        .then(|| (full["refs/remotes/".len()..].to_owned(), full.clone())))
}

async fn count_ahead_of_base(cwd: &Path, branch: &str, head: &str) -> u64 {
    let Ok(Some((_, comparison))) = base_for_branch(cwd, branch, false).await else {
        return 0;
    };
    let range = format!("{comparison}..{head}");
    let out = git(
        "GitVcsDriver.computeAheadCountAgainstBase",
        cwd,
        ["rev-list", "--count", "--end-of-options", range.as_str()],
    )
    .run()
    .await;
    out.ok()
        .filter(|out| out.success())
        .and_then(|out| out.trimmed().parse().ok())
        .unwrap_or(0)
}

/// The remote part, or `None` outside a repository.
pub async fn remote_status(cwd: &Path) -> Result<Option<Value>, GitCommandError> {
    if !cwd.is_dir() {
        return Ok(None);
    }
    let args = ["rev-parse", "--symbolic-full-name", "HEAD"];
    let head = git("GitVcsDriver.statusDetailsRemote.branch", cwd, args)
        .run()
        .await?;
    let (branch, head_ref) = if head.success() {
        (branch_name_from_head_ref(&head.text()), head.trimmed())
    } else if is_non_repository_stderr(&head.stderr) {
        return Ok(None);
    } else if is_unborn_head_stderr(&head.stderr) {
        (
            current_branch("GitVcsDriver.statusDetailsRemote.unbornBranch", cwd).await?,
            String::new(),
        )
    } else {
        return Err(GitCommandError::exited(
            "GitVcsDriver.statusDetailsRemote.branch",
            cwd,
            args.len(),
            &head,
            "Git branch lookup failed.",
        ));
    };
    let status_branch = branch
        .as_deref()
        .filter(|_| head_ref.starts_with("refs/heads/"));
    let upstream = current_upstream(cwd, status_branch).await?;
    let (mut ahead, mut behind) = (0u64, 0u64);
    if upstream.is_some() {
        let range = match status_branch {
            Some(name) => format!("{head_ref}...{name}@{{upstream}}"),
            None => "HEAD...@{upstream}".to_owned(),
        };
        let out = git(
            "GitVcsDriver.statusDetailsRemote.divergence",
            cwd,
            ["rev-list", "--left-right", "--count", range.as_str()],
        )
        .run()
        .await?;
        if out.success() {
            let text = out.trimmed();
            let mut counts = text.split_whitespace().map(|n| n.parse().unwrap_or(0));
            ahead = counts.next().unwrap_or(0);
            behind = counts.next().unwrap_or(0);
        }
    } else if let Some(name) = &branch {
        let head = if status_branch.is_some() {
            head_ref.as_str()
        } else {
            "HEAD"
        };
        ahead = count_ahead_of_base(cwd, name, head).await;
    }
    let remotes = remote_names(cwd).await.unwrap_or_default();
    let default_branch = if remotes.is_empty() {
        None
    } else {
        primary_default_branch(cwd, &remotes).await.unwrap_or(None)
    };
    let is_default = branch.as_deref().is_some_and(|name| match &default_branch {
        Some(default) => name == default,
        None => name == "main" || name == "master",
    });
    let ahead_of_default = match &branch {
        Some(name) if !is_default => {
            if upstream.is_none() {
                ahead
            } else {
                count_ahead_of_base(cwd, name, "HEAD").await
            }
        }
        _ => 0,
    };
    Ok(Some(json!({
        "hasUpstream": upstream.is_some(),
        "aheadCount": ahead,
        "behindCount": behind,
        "aheadOfDefaultCount": ahead_of_default,
        // Pull request lookup needs a forge provider, which the port does not have yet.
        "pr": null,
    })))
}

/// `{ refName, isRepo }`: a null branch is a detached HEAD or a checkout that is gone.
pub async fn branch_status(cwd: &Path) -> Result<Value, GitCommandError> {
    if !cwd.is_dir() {
        return Ok(json!({"refName": null, "isRepo": false}));
    }
    let branch = current_branch("VcsStatusBroadcaster.readHeadBranch", cwd).await?;
    let is_repo = branch.is_some()
        || git(
            "GitWorkflowService.repositoryRoot",
            cwd,
            ["rev-parse", "--git-dir"],
        )
        .run()
        .await?
        .success();
    Ok(json!({"refName": branch, "isRepo": is_repo}))
}

/// The refs and worktree paths a branch list shows, hashed so a client can keep its list.
pub async fn refs_digest(cwd: &Path) -> Option<String> {
    let refs = git(
        "GitVcsDriver.readRefSnapshot",
        cwd,
        [
            "for-each-ref",
            "--format=%(refname)%09%(objectname)%09%(upstream)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .max_output(16 * 1024 * 1024)
    .run()
    .await
    .ok()
    .filter(|out| out.success())?;
    let worktrees = git(
        "GitVcsDriver.readRefSnapshot.worktrees",
        cwd,
        ["worktree", "list", "--porcelain", "-z"],
    )
    .max_output(16 * 1024 * 1024)
    .run()
    .await
    .ok()
    .filter(|out| out.success())?;
    let mut hasher = Sha256::new();
    hasher.update(&refs.stdout);
    hasher.update([0]);
    hasher.update(&worktrees.stdout);
    Some(hex::encode(hasher.finalize())[..32].to_owned())
}

/// The files the original watches: HEAD and the index of `cwd`'s work tree.
pub async fn watched_paths(cwd: &Path) -> Option<Vec<PathBuf>> {
    let out = git(
        "VcsStatusBroadcaster.headPath",
        cwd,
        [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "HEAD",
            "--git-path",
            "index",
        ],
    )
    .timeout(Some(std::time::Duration::from_secs(5)))
    .run()
    .await
    .ok()
    .filter(|out| out.success())?;
    Some(
        out.text()
            .lines()
            .map(|line| PathBuf::from(trim_ascii(line)))
            .collect(),
    )
}

/// A cheap stand-in for the original's file watch: HEAD's target and the index's size and
/// modification time change on checkout, commit, reset and stage. Reads only small files.
pub fn fingerprint(paths: &[PathBuf]) -> String {
    let mut fingerprint = String::new();
    for path in paths {
        let meta = std::fs::metadata(path).ok();
        let len = meta.as_ref().map_or(0, std::fs::Metadata::len);
        let modified = meta
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos());
        let content = if len <= 4096 {
            String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
        } else {
            String::new()
        };
        fingerprint.push_str(&format!(
            "{}\0{len}\0{modified}\0{content}\0",
            display(path)
        ));
    }
    fingerprint
}
