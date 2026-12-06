//! `orchestration.getTurnDiff` and `orchestration.getFullThreadDiff`: the
//! patch between two of a thread's checkpoints, and the patches of the tracked
//! repositories it reaches.
//!
//! Ported from `checkpointing/CheckpointDiffQuery.ts`, with the Git it drives
//! from `GitVcsDriver`'s `diffCheckpoints` and `resolveTurnStart`. A
//! checkpoint is a commit under `refs/t3/orchestration-v2/checkpoints/...`
//! that the original's capture wrote, so every diff here is
//! `git diff <ref>^{commit} <ref>^{commit}` in the scope's folder.
//!
//! One gap, recorded in the task log: `listAuthoredPaths`, which drops what a
//! fetch or rebase brought into the range, is not ported, so a patch covers
//! every changed file. That is the original's own answer whenever HEAD did not
//! move across the range, and the answer its failure path gives otherwise, so
//! leaving it out can only keep a file in a patch, never drop one.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::checkpoints::{self, Checkpoint, Context, Scope};
use super::git::{Limit, git};

/// `CHECKPOINT_DIFF_MAX_OUTPUT_BYTES` of the original `VcsDriver`.
const MAX_OUTPUT_BYTES: usize = 10_000_000;
/// `CHECKPOINT_DIFF_TRUNCATED_MARKER` of the original contracts.
const TRUNCATED_MARKER: &str = "\n\n[truncated]";
/// `--src-prefix`/`--dst-prefix`: `PATCH_RENDER_PREFIX_ARGS` of the original.
const PATCH_PREFIX_ARGS: [&str; 2] = ["--src-prefix=a/", "--dst-prefix=b/"];

/// What a diff could not do. Every one of these becomes the method's single
/// typed error on the wire, as `ws.ts` maps them.
#[derive(Debug)]
pub struct DiffError(pub String);

/// `OrchestrationGetTurnDiffInput`, and `getFullThreadDiff`'s with
/// `from_turn_count` 0.
pub struct Range {
    pub thread_id: String,
    pub from_turn_count: i64,
    pub to_turn_count: i64,
    pub ignore_whitespace: bool,
}

/// One comparison, the original's `Comparison`. `fallbackFromToHead` is always
/// false here, so its fallback to HEAD never runs.
struct Comparison<'a> {
    cwd: &'a str,
    from: String,
    to: String,
    ignore_whitespace: bool,
    exclude_paths: Vec<String>,
}

/// `buildTurnDiffResult`: `repositories` is absent when the thread records no
/// tracked repository, and an array (possibly empty) when it does.
fn result(range: &Range, diff: String, repositories: Option<Vec<Value>>) -> Value {
    let mut fields = Map::new();
    fields.insert("threadId".to_owned(), json!(range.thread_id));
    fields.insert("fromTurnCount".to_owned(), json!(range.from_turn_count));
    fields.insert("toTurnCount".to_owned(), json!(range.to_turn_count));
    fields.insert("diff".to_owned(), json!(diff));
    if let Some(repositories) = repositories {
        fields.insert("repositories".to_owned(), Value::Array(repositories));
    }
    Value::Object(fields)
}

/// The empty patch an unchanged range answers, which the original gives before
/// it reads anything, so an unknown thread answers it too.
pub fn empty(thread_id: &str, turn_count: i64) -> Value {
    json!({
        "threadId": thread_id,
        "fromTurnCount": turn_count,
        "toTurnCount": turn_count,
        "diff": "",
    })
}

/// `CheckpointDiffQuery.getTurnDiff` once the checkpoint context is read. The
/// context is read before any Git runs, because a `rusqlite::Connection`
/// belongs to one thread.
pub fn turn_diff(range: &Range, context: &Context) -> Result<Value, DiffError> {
    let completed: Vec<&str> = context
        .runs
        .iter()
        .filter(|run| run.status == "completed")
        .map(|run| run.id.as_str())
        .collect();
    let has_repositories = context.has_repositories();
    // A thread folder that is not a Git repository records missing
    // checkpoints; its turns still exist, for the repositories inside it and
    // as an empty patch while none of them changed.
    let turn_checkpoints: Vec<&Checkpoint> = context
        .checkpoints
        .iter()
        .filter(|checkpoint| {
            (checkpoint.status == "ready" || checkpoint.status == "missing")
                && checkpoint.app_run_ordinal.is_some()
                && checkpoint
                    .run_id
                    .as_deref()
                    .is_some_and(|run| completed.contains(&run))
        })
        .collect();
    let max_turn_count = turn_checkpoints.iter().fold(0, |max: i64, checkpoint| {
        max.max(checkpoint.app_run_ordinal.unwrap_or(0))
    });
    if range.to_turn_count > max_turn_count {
        return Err(DiffError(format!(
            "turn {} is past the {max_turn_count} turns captured",
            range.to_turn_count
        )));
    }
    let to_checkpoint = turn_checkpoints
        .iter()
        .copied()
        .find(|checkpoint| checkpoint.app_run_ordinal == Some(range.to_turn_count))
        .ok_or_else(|| DiffError(format!("no checkpoint for turn {}", range.to_turn_count)))?;
    let to_scope = context
        .scope(&to_checkpoint.scope_id)
        .ok_or_else(|| DiffError("the checkpoint's scope is missing".to_owned()))?;

    let nested = if has_repositories {
        let mut scopes: Vec<(&str, &str)> = vec![(to_scope.id.as_str(), to_scope.cwd.as_str())];
        // A folder that became a repository after the range still belongs to
        // the thread's own patch.
        for scope in &context.scopes {
            if scope.repository_path.is_some()
                && context.checkpoints.iter().any(|checkpoint| {
                    checkpoint.scope_id == scope.id
                        && checkpoint.ordinal_within_scope <= range.to_turn_count
                })
            {
                scopes.push((scope.id.as_str(), scope.cwd.as_str()));
            }
        }
        Some(checkpoints::nested_scope_paths(&scopes))
    } else {
        None
    };

    if to_checkpoint.status == "missing" {
        return with_repositories(range, context, to_scope, nested.as_deref(), String::new());
    }

    // Capture compares against the preceding scope ordinal, even when that
    // checkpoint belongs to a stopped run or has no run.
    let parent = if range.from_turn_count == range.to_turn_count - 1 {
        context.checkpoints.iter().find(|checkpoint| {
            checkpoint.status == "ready"
                && checkpoint.scope_id == to_checkpoint.scope_id
                && checkpoint.ordinal_within_scope == to_checkpoint.ordinal_within_scope - 1
        })
    } else {
        None
    };
    let from_ref = if range.from_turn_count == 0 {
        context
            .scopes
            .iter()
            .find(|scope| scope.kind == "root_run")
            .map(|scope| checkpoints::ref_for_scope_ordinal(&scope.id, 0))
    } else {
        parent
            .or_else(|| {
                turn_checkpoints.iter().copied().find(|checkpoint| {
                    checkpoint.status == "ready"
                        && checkpoint.app_run_ordinal == Some(range.from_turn_count)
                })
            })
            .map(|checkpoint| checkpoint.reference.clone())
    };
    let from_ref = from_ref.ok_or_else(|| {
        DiffError(format!(
            "no checkpoint ref for turn {}",
            range.from_turn_count
        ))
    })?;

    let comparison = Comparison {
        cwd: &to_scope.cwd,
        from: from_ref,
        to: to_checkpoint.reference.clone(),
        ignore_whitespace: range.ignore_whitespace,
        exclude_paths: excluded(nested.as_deref(), &to_scope.id),
    };
    let diff = patch_between(&comparison, MAX_OUTPUT_BYTES)?;
    with_repositories(range, context, to_scope, nested.as_deref(), diff)
}

/// The folders of other scopes a scope's patch excludes.
fn excluded(nested: Option<&[(String, Vec<String>)]>, scope_id: &str) -> Vec<String> {
    nested
        .and_then(|nested| {
            nested
                .iter()
                .find(|(id, _)| id == scope_id)
                .map(|(_, paths)| paths.clone())
        })
        .unwrap_or_default()
}

/// The thread's patch with the tracked repositories' patches beside it.
fn with_repositories(
    range: &Range,
    context: &Context,
    to_scope: &Scope,
    nested: Option<&[(String, Vec<String>)]>,
    diff: String,
) -> Result<Value, DiffError> {
    let Some(nested) = nested else {
        return Ok(result(range, diff, None));
    };
    let budget = MAX_OUTPUT_BYTES.saturating_sub(diff.len());
    let repositories = repository_diffs(range, context, &to_scope.cwd, nested, budget);
    Ok(result(range, diff, Some(repositories)))
}

/// `repositoryDiffs`: a numstat finds the few repositories a turn changed
/// before any patch is built, and those patches then share what the thread's
/// own patch left. A repository Git cannot read is left out, as the original
/// logs and skips it.
fn repository_diffs(
    range: &Range,
    context: &Context,
    thread_cwd: &str,
    nested: &[(String, Vec<String>)],
    max_bytes: usize,
) -> Vec<Value> {
    let mut changed: Vec<(&Scope, Comparison<'_>)> = Vec::new();
    for scope in context
        .scopes
        .iter()
        .filter(|scope| scope.repository_path.is_some())
    {
        let scope_checkpoints: Vec<&Checkpoint> = context
            .checkpoints
            .iter()
            .filter(|checkpoint| checkpoint.scope_id == scope.id)
            .collect();
        let Some((from, to)) = repository_diff_range(&scope_checkpoints, range) else {
            continue;
        };
        let comparison = Comparison {
            cwd: &scope.cwd,
            from: from.reference.clone(),
            to: to.reference.clone(),
            ignore_whitespace: range.ignore_whitespace,
            exclude_paths: excluded(Some(nested), &scope.id),
        };
        if let Ok(numstat) = diff_checkpoints(&comparison, Format::Numstat, None)
            && !numstat.is_empty()
        {
            changed.push((scope, comparison));
        }
    }
    let mut repositories = Vec::new();
    let mut remaining = max_bytes;
    for (scope, comparison) in changed {
        let diff = patch_between(&comparison, remaining).unwrap_or_default();
        if diff.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(diff.len());
        repositories.push(json!({
            "name": scope.label.clone().unwrap_or_else(|| basename(&scope.cwd)),
            "repositoryPath": scope
                .repository_path
                .clone()
                .unwrap_or_else(|| scope.cwd.clone()),
            "relativePath": relative_path(thread_cwd, &scope.cwd),
            "diff": diff,
        }));
    }
    repositories
}

/// `repositoryDiffRange`: only turns that changed a repository are recorded,
/// each with the baseline before it, so the range runs from its first record
/// to its last one inside the range. `None` when no turn in the range changed
/// it, which is also what one lone record means.
fn repository_diff_range<'a>(
    scope_checkpoints: &[&'a Checkpoint],
    range: &Range,
) -> Option<(&'a Checkpoint, &'a Checkpoint)> {
    let mut ready: Vec<&'a Checkpoint> = scope_checkpoints
        .iter()
        .copied()
        .filter(|checkpoint| {
            checkpoint.status == "ready"
                && checkpoint.ordinal_within_scope >= range.from_turn_count
                && checkpoint.ordinal_within_scope <= range.to_turn_count
        })
        .collect();
    ready.sort_by_key(|checkpoint| checkpoint.ordinal_within_scope);
    if ready.len() < 2 {
        return None;
    }
    Some((ready[0], ready[ready.len() - 1]))
}

/// `patchBetween` with `retainedFilePaths` always `null`: one patch, cut at
/// `max_bytes` with the truncation marker in place of what was dropped.
fn patch_between(comparison: &Comparison<'_>, max_bytes: usize) -> Result<String, DiffError> {
    // One extra byte distinguishes an exact fit from a truncated patch.
    let patch = diff_checkpoints(comparison, Format::Patch, Some(max_bytes + 1))
        .map_err(|error| DiffError(error.0))?;
    if patch.len() > max_bytes {
        return Ok(truncate(&patch, max_bytes));
    }
    Ok(patch)
}

/// The first `max_bytes` of `diff` less the marker's own bytes, cut between
/// characters, with the marker in place of what was dropped.
fn truncate(diff: &str, max_bytes: usize) -> String {
    let room = max_bytes.saturating_sub(TRUNCATED_MARKER.len());
    let kept = &diff.as_bytes()[..room.min(diff.len())];
    // A streaming decode drops an incomplete final character at the boundary.
    let text = match std::str::from_utf8(kept) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&kept[..error.valid_up_to()]).unwrap_or_default(),
    };
    format!("{text}{TRUNCATED_MARKER}")
}

/// What `git diff` prints: a patch, or the machine-readable file list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Patch,
    Numstat,
}

/// `GitVcsDriver.checkpoints.diffCheckpoints`, less the `fallbackFromToHead`
/// branch and the `filePaths` no caller here passes.
fn diff_checkpoints(
    comparison: &Comparison<'_>,
    format: Format,
    max_output_bytes: Option<usize>,
) -> Result<String, super::git::Failed> {
    let from = resolve_turn_start(comparison);
    let mut args: Vec<String> = vec![
        // Not --no-relative, which Git before 2.28 rejects.
        "-c".to_owned(),
        "diff.relative=false".to_owned(),
        "-c".to_owned(),
        "diff.suppressBlankEmpty=false".to_owned(),
        "diff".to_owned(),
    ];
    match format {
        Format::Numstat => {
            args.push("--numstat".to_owned());
            args.push("-z".to_owned());
        }
        Format::Patch => args.push("--patch".to_owned()),
    }
    for argument in [
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
    ] {
        args.push(argument.to_owned());
    }
    for prefix in PATCH_PREFIX_ARGS {
        args.push(prefix.to_owned());
    }
    if comparison.ignore_whitespace {
        args.push("--ignore-all-space".to_owned());
    }
    args.push(format!("{from}^{{commit}}"));
    args.push(format!("{}^{{commit}}", comparison.to));
    let exclusions: Vec<String> = comparison
        .exclude_paths
        .iter()
        .map(|path| format!(":(exclude,literal){path}"))
        .collect();
    if !exclusions.is_empty() {
        args.push("--".to_owned());
        args.push(":(top)".to_owned());
        args.extend(exclusions);
    }
    let limit = match format {
        Format::Numstat => Limit::Error,
        Format::Patch => Limit::Truncate,
    };
    let output = git(Path::new(comparison.cwd), args)
        .max_output(max_output_bytes.unwrap_or(MAX_OUTPUT_BYTES), limit)
        .run()?;
    if !output.success() {
        return Err(super::git::Failed(
            "Checkpoint ref is unavailable for diff operation.".to_owned(),
        ));
    }
    Ok(output.stdout)
}

/// `resolveTurnStart`: a checkpoint taken after a branch switch has a second
/// parent, the checkpoint before it with the switch applied, which is where
/// that turn started. Other ranges start at `from` itself.
fn resolve_turn_start(comparison: &Comparison<'_>) -> String {
    let args = vec![
        "-c".to_owned(),
        "log.showSignature=false".to_owned(),
        "log".to_owned(),
        "--no-walk=unsorted".to_owned(),
        "--format=%H %P".to_owned(),
        format!("{}^{{commit}}", comparison.from),
        format!("{}^2", comparison.to),
    ];
    let Ok(output) = git(Path::new(comparison.cwd), args).run() else {
        return comparison.from.clone();
    };
    let mut lines = output.trim_end().split('\n');
    let from_line = lines.next().unwrap_or_default();
    let start_line = lines.next().unwrap_or_default();
    let mut fields = start_line.split(' ');
    let start = fields.next().unwrap_or_default();
    // The second parent of the `to` checkpoint, which a branch switch sets to
    // the checkpoint the turn started from.
    let started_from = fields.nth(1);
    if output.success() && started_from == from_line.split(' ').next() {
        start.to_owned()
    } else {
        comparison.from.clone()
    }
}

/// `path.basename`.
fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

/// `path.relative(threadCwd, cwd)` with `/` separators; it may start `../`.
fn relative_path(from: &str, to: &str) -> String {
    let parts = |path: &str| -> Vec<String> {
        Path::new(path)
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    let from = parts(from);
    let to = parts(to);
    let shared = from
        .iter()
        .zip(to.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative: Vec<String> = vec!["..".to_owned(); from.len() - shared];
    relative.extend(to[shared..].iter().cloned());
    relative.join("/")
}
