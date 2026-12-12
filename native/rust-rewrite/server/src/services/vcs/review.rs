//! `review.getBranchCommits`, `review.getDiffPreview` and `review.getDiffFileContents`, after the
//! pinned `GitVcsDriverCore` review readers. Per-file statistics (`files`) need the numstat
//! reader that RUST-GIT-02 owns, so previews omit them the way older servers do and always
//! carry the bounded patch.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::git::{GitCommandError, Output, git};
use super::repo::{current_branch, ref_exists};
use super::status::base_for_branch;

const BRANCH_COMMIT_LIMIT: usize = 100;
const BRANCH_SUBJECT_LIMIT: usize = 300;
const BRANCH_COMMIT_MAX_OUTPUT: usize = 128 * 1024;
const DIFF_PATCH_MAX_OUTPUT: usize = 120_000;
const DIFF_FILE_MAX_OUTPUT: usize = 1024 * 1024;
const METADATA_MAX_OUTPUT: usize = 16 * 1024 * 1024;
const UNTRACKED_MAX_FILES: usize = 5_000;
/// Client patch parsers need a/ and b/ prefixes, blank context lines and short submodule lines.
const DIFF_ARGS: [&str; 10] = [
    "-c",
    "diff.suppressBlankEmpty=false",
    "diff",
    "--find-renames",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--submodule=short",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

fn commit_error(cwd: &Path, detail: &str) -> GitCommandError {
    GitCommandError::new("GitVcsDriver.reviewCommit", "git cat-file", cwd, detail)
}

fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Cuts at 300 UTF-16 units without splitting a surrogate pair, as the original does.
fn truncate_subject(subject: &str) -> String {
    let mut units = 0;
    subject
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= BRANCH_SUBJECT_LIMIT
        })
        .collect()
}

pub fn now_iso() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

/// `resolveReviewRepository`: the work tree root, or `None` outside a work tree.
async fn worktree_root(cwd: &Path) -> Result<Option<PathBuf>, GitCommandError> {
    if !cwd.is_dir() {
        return Ok(None);
    }
    let out = git(
        "GitVcsDriver.resolveRepositoryPaths.worktreeRoot",
        cwd,
        ["rev-parse", "--show-toplevel"],
    )
    .run()
    .await?;
    let text = out.text();
    let root = text.strip_suffix('\n').unwrap_or(&text);
    Ok((out.success() && !root.is_empty()).then(|| PathBuf::from(root)))
}

pub(super) async fn empty_tree(cwd: &Path) -> Result<String, GitCommandError> {
    Ok(git(
        "GitVcsDriver.review.emptyTree",
        cwd,
        ["hash-object", "-t", "tree", "/dev/null"],
    )
    .ok()
    .await?
    .trimmed())
}

/// `resolveReviewMergeBase`: `(baseRef, mergeBase)`, with `HEAD` when there is no base.
async fn merge_base(
    cwd: &Path,
    branch: Option<&str>,
    explicit: Option<&str>,
) -> Result<(Option<String>, String), GitCommandError> {
    let base = match (explicit, branch) {
        (Some(explicit), _) => Some(match comparison_ref(cwd, explicit).await? {
            Some(comparison) => (explicit.to_owned(), comparison),
            None => {
                let local = format!("refs/heads/{explicit}");
                let comparison =
                    if !explicit.starts_with("refs/") && ref_exists(cwd, &local).await? {
                        local
                    } else {
                        explicit.to_owned()
                    };
                (explicit.to_owned(), comparison)
            }
        }),
        (None, Some(branch)) => base_for_branch(cwd, branch, true).await.unwrap_or(None),
        (None, None) => None,
    };
    let Some((base_ref, comparison)) = base else {
        return Ok((None, "HEAD".to_owned()));
    };
    let args = [
        "merge-base",
        "--end-of-options",
        comparison.as_str(),
        "HEAD",
    ];
    let out = git("GitVcsDriver.resolveReviewMergeBase", cwd, args)
        .run()
        .await?;
    let found = out.trimmed();
    if out.success() && !found.is_empty() {
        return Ok((Some(base_ref), found));
    }
    let head = git(
        "GitVcsDriver.resolveReviewMergeBase.head",
        cwd,
        ["rev-parse", "--verify", "--quiet", "HEAD"],
    )
    .run()
    .await?;
    if explicit.is_none() && !head.success() {
        return Ok((None, "HEAD".to_owned()));
    }
    Err(GitCommandError::new(
        "GitVcsDriver.resolveReviewMergeBase",
        "git",
        cwd,
        format!("Could not find a common commit between '{base_ref}' and HEAD."),
    )
    .with_argument_count(args.len())
    .with_exit_code(out.code))
}

/// `resolveComparisonBaseRef`: a full or `remote/branch` ref that exists.
async fn comparison_ref(cwd: &Path, base: &str) -> Result<Option<String>, GitCommandError> {
    let candidate = if base.starts_with("refs/heads/") || base.starts_with("refs/remotes/") {
        base.to_owned()
    } else if base.contains('/') && !base.starts_with("refs/") {
        format!("refs/remotes/{base}")
    } else {
        return Ok(None);
    };
    Ok(ref_exists(cwd, &candidate).await?.then_some(candidate))
}

pub async fn branch_commits(cwd: &Path, base_ref: Option<&str>) -> Result<Value, GitCommandError> {
    let empty = json!({"commits": [], "truncated": false});
    let Some(root) = worktree_root(cwd).await? else {
        return Ok(empty);
    };
    let head = git(
        "GitVcsDriver.getReviewBranchCommits.head",
        &root,
        ["rev-parse", "--verify", "--quiet", "HEAD"],
    )
    .run()
    .await?;
    if !head.success() {
        if head.code == Some(1) && head.stderr.trim().is_empty() {
            return Ok(empty);
        }
        return Err(commit_error(
            &root,
            "Could not resolve the current branch commit.",
        ));
    }
    let branch = current_branch("GitVcsDriver.review.currentBranch", cwd).await?;
    let (_, base) = merge_base(&root, branch.as_deref(), base_ref).await?;
    let max_count = format!("--max-count={}", BRANCH_COMMIT_LIMIT + 1);
    let range = format!("{base}..HEAD");
    let out = git(
        "GitVcsDriver.getReviewBranchCommits",
        &root,
        [
            "log",
            "-z",
            "--no-notes",
            "--no-show-signature",
            "--format=%H%x00%s%x00%cI",
            max_count.as_str(),
            range.as_str(),
        ],
    )
    .max_output(BRANCH_COMMIT_MAX_OUTPUT)
    .truncate()
    .ok()
    .await?;
    let text = out.text();
    if !out.truncated && !text.is_empty() && !text.ends_with('\0') {
        return Err(commit_error(
            &root,
            "Could not read branch commit metadata.",
        ));
    }
    let fields: Vec<&str> = text.split('\0').collect();
    let complete = fields.len().saturating_sub(1);
    let mut commits = Vec::new();
    let mut index = 0;
    while index + 2 < complete && commits.len() <= BRANCH_COMMIT_LIMIT {
        // `log -z` ends each record with NUL, so later records start with a newline.
        let sha = fields[index].trim_start_matches('\n');
        let (subject, committed_at) = (fields[index + 1], fields[index + 2]);
        if !is_object_id(sha) || committed_at.is_empty() {
            return Err(commit_error(
                &root,
                "Could not read branch commit metadata.",
            ));
        }
        commits.push(json!({
            "sha": sha,
            "subject": truncate_subject(subject),
            "committedAt": committed_at,
        }));
        index += 3;
    }
    if out.truncated && commits.is_empty() {
        return Err(commit_error(
            &root,
            "Branch commit metadata exceeds the response limit.",
        ));
    }
    let truncated = out.truncated || commits.len() > BRANCH_COMMIT_LIMIT;
    commits.truncate(BRANCH_COMMIT_LIMIT);
    Ok(json!({"commits": commits, "truncated": truncated}))
}

pub struct PreviewFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub source_kind: String,
}

pub struct PreviewInput {
    pub cwd_text: String,
    pub base_ref: Option<String>,
    pub merge_base: Option<String>,
    pub commit_sha: Option<String>,
    pub ignore_whitespace: bool,
    pub source_kind: Option<String>,
    pub file: Option<PreviewFile>,
}

/// `resolveReviewCommit`: the commit and its first parent, or the empty tree for a root commit.
async fn resolve_commit(cwd: &Path, sha: &str) -> Result<(String, String), GitCommandError> {
    let unavailable = || commit_error(cwd, "Selected commit is invalid or no longer available.");
    if !is_object_id(sha) {
        return Err(unavailable());
    }
    let present = |object: String| async move {
        git(
            "GitVcsDriver.reviewCommit.present",
            cwd,
            ["cat-file", "-e", &format!("{object}^{{commit}}")],
        )
        .env("GIT_NO_LAZY_FETCH", "1")
        .run()
        .await
        .map(|out| out.success())
    };
    if !present(sha.to_owned()).await? {
        return Err(unavailable());
    }
    let object = git(
        "GitVcsDriver.reviewCommit.parents",
        cwd,
        ["cat-file", "commit", sha],
    )
    .ok()
    .await?
    .text();
    let parent = object
        .split('\n')
        .nth(1)
        .and_then(|line| line.strip_prefix("parent "))
        .map(str::to_owned);
    let parent = match parent {
        Some(parent) => {
            if !present(parent.clone()).await? {
                return Err(commit_error(
                    cwd,
                    "Selected commit's parent is not available locally.",
                ));
            }
            parent
        }
        None => empty_tree(cwd).await?,
    };
    Ok((sha.to_lowercase(), parent))
}

fn diff_hash(diff: &str) -> String {
    let encoded = serde_json::to_string(&json!([diff, []])).expect("serializable");
    hex::encode(Sha256::digest(encoded.as_bytes()))
}

fn literal(path: &str) -> String {
    format!(":(top,literal){path}")
}

/// A copy of the index with untracked files added as intent-to-add, so `git diff` shows them
/// as new files. `None` means none to add; `Err(())` means the list was too long to include.
struct ReviewIndex {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

async fn untracked_index(
    root: &Path,
    temp_parent: &Path,
    path_args: &[String],
    only_path: Option<&str>,
) -> Result<Option<Result<ReviewIndex, ()>>, GitCommandError> {
    let mut args = vec![
        "ls-files".to_owned(),
        "--others".into(),
        "--exclude-standard".into(),
        "-z".into(),
        "--".into(),
    ];
    args.extend(path_args.iter().cloned());
    let listed = git("GitVcsDriver.review.listUntracked", root, &args)
        .max_output(METADATA_MAX_OUTPUT)
        .run()
        .await?;
    if !listed.success() {
        return Ok(Some(Err(())));
    }
    let text = listed.text();
    let paths: Vec<&str> = text
        .split('\0')
        .filter(|path| !path.is_empty())
        // ls-files lists a nested repository with a trailing slash; its diff path has none.
        .filter(|path| {
            only_path.is_none_or(|only| *path == only || path.strip_suffix('/') == Some(only))
        })
        .collect();
    if paths.is_empty() {
        return Ok(None);
    }
    if paths.len() > UNTRACKED_MAX_FILES {
        return Ok(Some(Err(())));
    }
    let index_path = git(
        "GitVcsDriver.review.indexPath",
        root,
        ["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )
    .ok()
    .await?
    .trimmed();
    let prepare_error = || {
        GitCommandError::new(
            "GitVcsDriver.prepareReviewIndex",
            "git diff",
            root,
            "Could not prepare the review index.",
        )
    };
    std::fs::create_dir_all(temp_parent).map_err(|_| prepare_error())?;
    let dir = tempfile::tempdir_in(temp_parent).map_err(|_| prepare_error())?;
    let copy = dir.path().join("index");
    if Path::new(&index_path).exists() {
        std::fs::copy(&index_path, &copy).map_err(|_| prepare_error())?;
    }
    let mut pathspecs = Vec::new();
    for path in &paths {
        pathspecs.extend_from_slice(literal(path.trim_end_matches('/')).as_bytes());
        pathspecs.push(0);
    }
    git(
        "GitVcsDriver.prepareReviewIndex",
        root,
        [
            "add",
            "--intent-to-add",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
    )
    .env("GIT_INDEX_FILE", copy.as_os_str())
    .stdin(pathspecs)
    .ok()
    .await?;
    Ok(Some(Ok(ReviewIndex {
        _dir: dir,
        path: copy,
    })))
}

async fn read_patch(
    root: &Path,
    reference: &str,
    diff_args: &[String],
    path_args: &[String],
    limit: usize,
    index: Option<&Path>,
) -> Result<Output, GitCommandError> {
    let mut args = diff_args.to_vec();
    args.push("--patch".into());
    args.push(reference.to_owned());
    args.push("--".into());
    args.extend(path_args.iter().cloned());
    let mut command = git("GitVcsDriver.getReviewDiffPreview.patch", root, &args)
        .max_output(limit)
        .truncate();
    if let Some(index) = index {
        command = command.env("GIT_INDEX_FILE", index.as_os_str());
    }
    command.ok().await
}

pub async fn diff_preview(
    cwd: &Path,
    temp_parent: &Path,
    input: PreviewInput,
) -> Result<Value, GitCommandError> {
    let path_args: Vec<String> = input
        .file
        .iter()
        .flat_map(|file| std::iter::once(&file.path).chain(file.previous_path.as_ref()))
        .map(|path| literal(path))
        .collect();
    let limit = if input.file.is_some() {
        DIFF_FILE_MAX_OUTPUT
    } else {
        DIFF_PATCH_MAX_OUTPUT
    };
    let file_kind = input.file.as_ref().map(|file| file.source_kind.as_str());
    if let (Some(requested), Some(file_kind)) = (&input.source_kind, file_kind)
        && requested != file_kind
    {
        return Err(GitCommandError::new(
            "GitVcsDriver.getReviewDiffPreview",
            "git diff",
            cwd,
            "Review source selectors must agree.",
        ));
    }
    let source_kind = file_kind.or(input.source_kind.as_deref());
    let empty = || json!({"cwd": input.cwd_text, "generatedAt": now_iso(), "sources": []});
    let Some(root) = worktree_root(cwd).await? else {
        return Ok(empty());
    };
    let mut diff_args: Vec<String> = DIFF_ARGS.iter().map(|arg| (*arg).to_owned()).collect();
    if input.ignore_whitespace {
        diff_args.push("--ignore-all-space".into());
    }
    if input.commit_sha.is_some() || file_kind == Some("commit") {
        let sha = match (&input.commit_sha, file_kind) {
            (Some(sha), None | Some("commit")) if !sha.is_empty() => sha.clone(),
            _ => return Err(commit_error(&root, "Selected commit request is invalid.")),
        };
        let (sha, parent) = resolve_commit(&root, &sha).await?;
        let message = git(
            "GitVcsDriver.readReviewCommitMessage",
            &root,
            [
                "show",
                "-s",
                "--no-notes",
                "--no-show-signature",
                "--format=%s",
                sha.as_str(),
            ],
        )
        .max_output(8_192)
        .truncate()
        .ok()
        .await?
        .text();
        let subject = truncate_subject(message.split('\n').next().unwrap_or(""));
        let mut args = diff_args.clone();
        args.extend([
            "--patch".to_owned(),
            parent.clone(),
            sha.clone(),
            "--".to_owned(),
        ]);
        args.extend(path_args.iter().cloned());
        let patch = git(
            "GitVcsDriver.getReviewDiffPreview.commitPatch",
            &root,
            &args,
        )
        .max_output(limit)
        .truncate()
        .ok()
        .await?;
        let diff = patch.text();
        let mut source = Map::new();
        source.insert("id".into(), json!(sha));
        source.insert("kind".into(), json!("commit"));
        source.insert("title".into(), json!(format!("Commit {}", &sha[..7])));
        if !subject.trim().is_empty() {
            source.insert("commitSubject".into(), json!(subject.trim()));
        }
        source.insert("baseRef".into(), json!(parent));
        source.insert("headRef".into(), json!(sha));
        source.insert("diffHash".into(), json!(diff_hash(&diff)));
        source.insert("diff".into(), json!(diff));
        source.insert("truncated".into(), json!(patch.truncated));
        return Ok(json!({"cwd": input.cwd_text, "generatedAt": now_iso(), "sources": [source]}));
    }

    let preview_merge_base = input
        .merge_base
        .clone()
        .filter(|_| file_kind == Some("branch-range"));
    let needs_branch = source_kind != Some("working-tree") && preview_merge_base.is_none();
    let branch = if needs_branch {
        current_branch("GitVcsDriver.review.currentBranch", cwd).await?
    } else {
        None
    };
    let (base_ref, merge_base) = match (source_kind, preview_merge_base) {
        (Some("working-tree"), _) => (input.base_ref.clone(), None),
        (_, Some(merge_base)) => (input.base_ref.clone(), Some(merge_base)),
        _ => {
            let (base_ref, merge_base) =
                merge_base(&root, branch.as_deref(), input.base_ref.as_deref()).await?;
            (base_ref, Some(merge_base))
        }
    };
    let dirty_ref = (source_kind != Some("branch-range")).then(|| "HEAD".to_owned());
    let only_path = input.file.as_ref().map(|file| file.path.as_str());
    let index = untracked_index(&root, temp_parent, &path_args, only_path).await?;
    let (index, omitted) = match index {
        None => (None, false),
        Some(Ok(index)) => (Some(index), false),
        Some(Err(())) => (None, true),
    };
    let index_path = index.as_ref().map(|index| index.path.as_path());
    // An unborn HEAD diffs against the empty tree.
    let head_resolves = git(
        "GitVcsDriver.getReviewDiffPreview.head",
        &root,
        ["rev-parse", "--verify", "--quiet", "HEAD"],
    )
    .run()
    .await?
    .success();
    let empty_tree_ref = if head_resolves {
        None
    } else {
        Some(empty_tree(&root).await?)
    };
    let read = |reference: Option<String>| {
        let root = root.clone();
        let diff_args = diff_args.clone();
        let path_args = path_args.clone();
        let empty_tree_ref = empty_tree_ref.clone();
        async move {
            let Some(reference) = reference else {
                return Ok::<_, GitCommandError>((String::new(), false));
            };
            let reference = match (&empty_tree_ref, reference.as_str()) {
                (Some(empty), "HEAD") => empty.clone(),
                _ => reference,
            };
            let out =
                read_patch(&root, &reference, &diff_args, &path_args, limit, index_path).await?;
            Ok((out.text(), out.truncated))
        }
    };
    let (dirty, base) = if merge_base == dirty_ref {
        let result = read(dirty_ref.clone()).await?;
        (result.clone(), result)
    } else {
        tokio::try_join!(read(dirty_ref.clone()), read(merge_base.clone()))?
    };
    drop(index);
    let mut sources = Vec::new();
    if input.source_kind.as_deref() != Some("branch-range") {
        sources.push(json!({
            "id": "working-tree",
            "kind": "working-tree",
            "title": "Uncommitted",
            "baseRef": "HEAD",
            "headRef": null,
            "diff": dirty.0,
            "diffHash": diff_hash(&dirty.0),
            // Untracked files left out make the diff partial.
            "truncated": dirty.1 || (omitted && dirty_ref.is_some()),
        }));
    }
    if input.source_kind.as_deref() != Some("working-tree") {
        let mut source = Map::new();
        source.insert("id".into(), json!("branch-range"));
        source.insert("kind".into(), json!("branch-range"));
        source.insert(
            "title".into(),
            json!(
                base_ref
                    .as_ref()
                    .map_or_else(|| "Changes".to_owned(), |base| format!("Changes vs {base}"))
            ),
        );
        source.insert("baseRef".into(), json!(base_ref));
        source.insert(
            "headRef".into(),
            json!(branch.unwrap_or_else(|| "HEAD".to_owned())),
        );
        if let Some(merge_base) = &merge_base {
            source.insert("mergeBase".into(), json!(merge_base));
        }
        source.insert("diffHash".into(), json!(diff_hash(&base.0)));
        source.insert("diff".into(), json!(base.0));
        source.insert(
            "truncated".into(),
            json!(base.1 || (omitted && merge_base.is_some())),
        );
        sources.push(Value::Object(source));
    }
    Ok(json!({"cwd": input.cwd_text, "generatedAt": now_iso(), "sources": sources}))
}

pub struct FileContentsInput {
    pub source_kind: String,
    pub change_type: String,
    pub base_ref: Option<String>,
    pub head_ref: Option<String>,
    pub old_path: String,
    pub new_path: String,
}

fn file_error(cwd: &Path, operation: &str, command: &str, detail: String) -> GitCommandError {
    GitCommandError::new(operation, command, cwd, detail)
}

async fn file_at_revision(
    cwd: &Path,
    revision: &str,
    path: &str,
) -> Result<String, GitCommandError> {
    let spec = format!("{revision}:{path}");
    let out = git(
        "GitVcsDriver.getReviewDiffFileContents.revision",
        cwd,
        ["show", "--end-of-options", spec.as_str()],
    )
    .max_output(DIFF_FILE_MAX_OUTPUT)
    .ok()
    .await?;
    if out.stdout.contains(&0) {
        return Err(file_error(
            cwd,
            "GitVcsDriver.getReviewDiffFileContents",
            "git",
            format!("Cannot expand binary file '{path}'."),
        ));
    }
    Ok(out.text())
}

fn working_tree_file(cwd: &Path, root: &Path, new_path: &str) -> Result<String, GitCommandError> {
    let fail = |stage: &str, detail: String| {
        file_error(
            cwd,
            &format!("GitVcsDriver.getReviewDiffFileContents.workingTree.{stage}"),
            stage,
            detail,
        )
    };
    let outside = || format!("Diff file '{new_path}' resolves outside the review workspace.");
    let requested = root.join(new_path);
    if Path::new(new_path).is_absolute()
        || Path::new(new_path)
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(fail("path.resolve", outside()));
    }
    let resolve = || format!("Could not resolve diff file '{new_path}'.");
    let real_root = std::fs::canonicalize(root).map_err(|_| fail("fs.realPath", resolve()))?;
    let real = std::fs::canonicalize(&requested).map_err(|_| fail("fs.realPath", resolve()))?;
    if !real.starts_with(&real_root) {
        return Err(fail("fs.realPath", outside()));
    }
    let meta = std::fs::metadata(&real).map_err(|_| {
        fail(
            "fs.stat",
            format!("Could not inspect diff file '{new_path}'."),
        )
    })?;
    if !meta.is_file() {
        return Err(fail(
            "fs.stat",
            format!("Diff path '{new_path}' is not a file."),
        ));
    }
    if meta.len() > DIFF_FILE_MAX_OUTPUT as u64 {
        return Err(fail(
            "fs.stat",
            format!("Diff file '{new_path}' exceeds the 1 MB expansion limit."),
        ));
    }
    let bytes = std::fs::read(&real).map_err(|_| {
        fail(
            "fs.readFile",
            format!("Could not read diff file '{new_path}'."),
        )
    })?;
    if bytes.contains(&0) {
        return Err(fail(
            "fs.readFile",
            format!("Cannot expand binary file '{new_path}'."),
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub async fn file_contents(cwd: &Path, input: FileContentsInput) -> Result<Value, GitCommandError> {
    let error = |detail: &str| {
        file_error(
            cwd,
            "GitVcsDriver.getReviewDiffFileContents",
            "git",
            detail.to_owned(),
        )
    };
    let root = git(
        "GitVcsDriver.getReviewDiffFileContents.repositoryRoot",
        cwd,
        ["rev-parse", "--show-toplevel"],
    )
    .ok()
    .await?
    .text();
    let root = root.strip_suffix('\n').unwrap_or(&root);
    if root.is_empty() {
        return Err(error("Could not resolve the Git repository root."));
    }
    let root = PathBuf::from(root);
    let (old_contents, new_contents) = if input.source_kind == "commit" {
        let Some(head) = &input.head_ref else {
            return Err(error("Selected commit is no longer available."));
        };
        let (sha, parent) = resolve_commit(cwd, head).await?;
        if input.base_ref.as_deref() != Some(parent.as_str()) {
            return Err(error("Selected commit changed. Refresh the comparison."));
        }
        let old = async {
            if input.change_type == "new" {
                Ok(String::new())
            } else {
                file_at_revision(cwd, &parent, &input.old_path).await
            }
        };
        let new = async {
            if input.change_type == "deleted" {
                Ok(String::new())
            } else {
                file_at_revision(cwd, &sha, &input.new_path).await
            }
        };
        tokio::try_join!(old, new)?
    } else {
        let old_revision = if input.source_kind == "working-tree" {
            input.base_ref.clone().unwrap_or_else(|| "HEAD".to_owned())
        } else {
            merge_base(cwd, None, input.base_ref.as_deref()).await?.1
        };
        let old = if input.change_type == "new" {
            String::new()
        } else {
            file_at_revision(cwd, &old_revision, &input.old_path).await?
        };
        let new = if input.change_type == "deleted" {
            String::new()
        } else {
            working_tree_file(cwd, &root, &input.new_path)?
        };
        (old, new)
    };
    Ok(json!({"oldContents": old_contents, "newContents": new_contents}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_cut_at_utf16_units_without_splitting_pairs() {
        let long = "a".repeat(299) + "\u{1F600}";
        assert_eq!(truncate_subject(&long), "a".repeat(299));
        assert_eq!(truncate_subject("short"), "short");
    }

    #[test]
    fn hash_matches_json_stringify_of_diff_and_empty_files() {
        // sha256 of JSON.stringify(["", []]) === '["",[]]'
        assert_eq!(diff_hash(""), hex::encode(Sha256::digest(br#"["",[]]"#)));
    }

    #[test]
    fn iso_time_has_milliseconds() {
        let now = now_iso();
        assert_eq!(now.len(), 24);
        assert!(now.ends_with('Z'));
    }
}
