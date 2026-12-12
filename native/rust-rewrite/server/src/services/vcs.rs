//! The source-control family: `vcs.*`, `review.*`, `subscribeVcsStatus` and `subscribeVcsBranch`.
//!
//! Every method runs the real `git` CLI (see `vcs/git.rs`) with bounded output, deadlines and
//! no shell. Payloads are decoded field for field against the pinned Effect schemas; a payload
//! that does not decode fails with a tagged error from the method's own error union.

#[path = "vcs/git.rs"]
mod git;
#[path = "vcs/repo.rs"]
mod repo;
#[path = "vcs/review.rs"]
mod review;
#[path = "vcs/status.rs"]
mod status;
#[path = "vcs/watch.rs"]
mod watch;
pub(super) use watch::notify_changed;

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use crate::git_refs::RefKind;

const WRITE: &str = "source-control:write";
const READ: &str = "orchestration:read";
const FILES: &str = "filesystem:read";
const LIST_REFS_MAX_LIMIT: u64 = 200;
const LIST_REFS_MAX_QUERY: usize = 4_096;
const CHANGE_TYPES: [&str; 5] = ["change", "rename-pure", "rename-changed", "new", "deleted"];
const SOURCE_KINDS: [&str; 3] = ["working-tree", "branch-range", "commit"];

/// Which tagged error a method reports for a payload or cwd it refuses.
#[derive(Clone, Copy)]
enum Errors {
    /// `GitCommandError`, the whole union of the ref and worktree methods.
    Command,
    /// `GitManagerServiceError`, whose `GitManagerError` member fits a refused request.
    Manager,
    /// `VcsError`, used by `vcs.init` and the review methods.
    Vcs,
}

struct Route {
    scope: &'static str,
    operation: &'static str,
    errors: Errors,
    /// The review methods' own wording for a cwd outside the workspace.
    subject: Option<&'static str>,
}

fn route(tag: &str) -> Option<Route> {
    use Errors::{Command, Manager, Vcs};
    let (scope, operation, errors, subject) = match tag {
        "vcs.init" => (WRITE, "VcsProvisioningService.initRepository", Vcs, None),
        "vcs.listRefs" => (READ, "GitWorkflowService.listRefs", Command, None),
        "vcs.createRef" => (WRITE, "GitWorkflowService.createRef", Command, None),
        "vcs.switchRef" => (WRITE, "GitWorkflowService.switchRef", Command, None),
        "vcs.createWorktree" => (WRITE, "GitWorkflowService.createWorktree", Command, None),
        "vcs.removeWorktree" => (WRITE, "GitVcsDriver.removeWorktree", Command, None),
        "vcs.pull" => (WRITE, "GitWorkflowService.pullCurrentBranch", Command, None),
        "vcs.refreshStatus" => (READ, "VcsStatusBroadcaster.refreshStatus", Manager, None),
        "vcs.refreshBranch" => (
            READ,
            "VcsStatusBroadcaster.refreshBranchStatus",
            Manager,
            None,
        ),
        "subscribeVcsStatus" => (READ, "VcsStatusBroadcaster.streamStatus", Manager, None),
        "subscribeVcsBranch" => (
            READ,
            "VcsStatusBroadcaster.streamBranchStatus",
            Manager,
            None,
        ),
        "review.getBranchCommits" => (
            FILES,
            "ReviewService.getBranchCommits",
            Vcs,
            Some("commit list"),
        ),
        "review.getDiffPreview" => (
            FILES,
            "ReviewService.getDiffPreview",
            Vcs,
            Some("diff preview"),
        ),
        "review.getDiffFileContents" => (
            FILES,
            "ReviewService.getDiffFileContents",
            Vcs,
            Some("diff file contents"),
        ),
        _ => return None,
    };
    Some(Route {
        scope,
        operation,
        errors,
        subject,
    })
}

impl Route {
    fn error(&self, cwd: &str, detail: impl Into<String>) -> Value {
        let tag = match self.errors {
            Errors::Command => "GitCommandError",
            Errors::Manager => "GitManagerError",
            Errors::Vcs => "VcsRepositoryDetectionError",
        };
        let mut error = json!({
            "_tag": tag,
            "operation": self.operation,
            "cwd": cwd,
            "detail": detail.into(),
        });
        if matches!(self.errors, Errors::Command) {
            error["command"] = json!("vcs-route");
        }
        error
    }
}

// ---------------------------------------------------------------- payload decoding

/// One payload object; each accessor applies the matching Effect schema. Unknown keys are
/// ignored, as Effect's default `onExcessProperty: "ignore"` does.
struct Payload<'a> {
    tag: &'a str,
    fields: &'a Map<String, Value>,
}

type Decoded<T> = Result<T, String>;

impl<'a> Payload<'a> {
    fn new(tag: &'a str, payload: &'a Value) -> Decoded<Self> {
        payload
            .as_object()
            .map(|fields| Self { tag, fields })
            .ok_or_else(|| format!("Invalid {tag} payload: expected an object."))
    }

    fn invalid(&self, key: &str, expected: &str) -> String {
        format!("Invalid {} payload: `{key}` must be {expected}.", self.tag)
    }

    /// `Schema.optional` accepts an absent key, never `null`.
    fn get(&self, key: &str) -> Option<&'a Value> {
        self.fields.get(key)
    }

    fn string(&self, key: &str, expected: &str) -> Decoded<Option<&'a str>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(self.invalid(key, expected)),
        }
    }

    /// `NonBlankString`: keeps edge whitespace, refuses a blank string.
    fn non_blank(&self, key: &str) -> Decoded<String> {
        match self.string(key, "a non-blank string")? {
            Some(text) if !text.trim().is_empty() => Ok(text.to_owned()),
            _ => Err(self.invalid(key, "a non-blank string")),
        }
    }

    /// `GitRefName`: trims ASCII whitespace, then refuses an empty name.
    fn ref_name(&self, key: &str) -> Decoded<String> {
        self.optional_ref_name(key)?
            .ok_or_else(|| self.invalid(key, "a non-blank Git ref name"))
    }

    fn optional_ref_name(&self, key: &str) -> Decoded<Option<String>> {
        match self.string(key, "a non-blank Git ref name")? {
            Some(text) => {
                let trimmed = git::trim_ascii(text);
                if trimmed.is_empty() {
                    Err(self.invalid(key, "a non-blank Git ref name"))
                } else {
                    Ok(Some(trimmed.to_owned()))
                }
            }
            None => Ok(None),
        }
    }

    /// `Schema.NullOr(GitRefName)`, a required key.
    fn nullable_ref_name(&self, key: &str) -> Decoded<Option<String>> {
        match self.get(key) {
            Some(Value::Null) => Ok(None),
            Some(_) => self.ref_name(key).map(Some),
            None => Err(self.invalid(key, "a Git ref name or null")),
        }
    }

    fn non_empty(&self, key: &str) -> Decoded<String> {
        match self.string(key, "a non-empty string")? {
            Some(text) if !text.is_empty() => Ok(text.to_owned()),
            _ => Err(self.invalid(key, "a non-empty string")),
        }
    }

    fn flag(&self, key: &str) -> Decoded<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Bool(value)) => Ok(Some(*value)),
            Some(_) => Err(self.invalid(key, "a boolean")),
        }
    }

    fn literal(&self, key: &str, allowed: &[&'static str]) -> Decoded<Option<&'static str>> {
        let expected = format!("one of {}", allowed.join(", "));
        match self.string(key, &expected)? {
            None => Ok(None),
            Some(text) => allowed
                .iter()
                .find(|candidate| **candidate == text)
                .map(|found| Some(*found))
                .ok_or_else(|| self.invalid(key, &expected)),
        }
    }

    fn required_literal(&self, key: &str, allowed: &[&'static str]) -> Decoded<&'static str> {
        self.literal(key, allowed)?
            .ok_or_else(|| self.invalid(key, &format!("one of {}", allowed.join(", "))))
    }

    /// An integer within `min..=max`; JSON `2.0` is the integer 2, as in JavaScript.
    fn integer(&self, key: &str, min: u64, max: u64, expected: &str) -> Decoded<Option<u64>> {
        let Some(value) = self.get(key) else {
            return Ok(None);
        };
        let number = value
            .as_u64()
            .or_else(|| {
                value
                    .as_f64()
                    .filter(|f| f.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(f))
                    .map(|f| f as u64)
            })
            .filter(|n| (min..=max).contains(n));
        number.map(Some).ok_or_else(|| self.invalid(key, expected))
    }
}

// ---------------------------------------------------------------- cwd bounds

/// Lexically resolves `.` and `..`, then canonicalizes the deepest folder that exists, so a
/// symlink cannot lead out of the workspace and a folder that does not exist yet still resolves.
fn resolve(base: &Path, path: &str) -> PathBuf {
    let mut lexical = PathBuf::new();
    for part in base.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            other => lexical.push(other),
        }
    }
    let mut existing = lexical.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            return rest.iter().rev().fold(real, |path, part| path.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return lexical,
        }
    }
}

fn worktrees_dir(ctx: &ServiceContext) -> PathBuf {
    ctx.state_dir.join("worktrees")
}

/// The original accepts any folder the client names for `vcs.*`, and the workspace root or a
/// known workspace for `review.*`. This port bounds every method the same way: the workspace
/// root, or a managed worktree under `<state_dir>/worktrees`.
pub(super) fn bounded(ctx: &ServiceContext, raw: &str) -> Option<PathBuf> {
    let candidate = resolve(&ctx.workspace_root, raw);
    let roots = [
        resolve(&ctx.workspace_root, "."),
        resolve(&worktrees_dir(ctx), "."),
    ];
    roots
        .iter()
        .any(|root| candidate.starts_with(root))
        .then_some(candidate)
}

fn bound_detail(route: &Route) -> String {
    match route.subject {
        Some(subject) => {
            format!("Review {subject} cwd must stay within the configured workspace root.")
        }
        None => "Repository cwd must stay within the configured workspace root.".to_owned(),
    }
}

// ---------------------------------------------------------------- dispatch

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let route = route(tag)?;
    if !ctx.has_scope(route.scope) {
        return Some(missing_scope(route.scope));
    }
    let raw_cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let decoded = Payload::new(tag, payload)
        .and_then(|fields| fields.non_blank("cwd").map(|cwd| (fields, cwd)));
    let (fields, cwd_text) = match decoded {
        Ok(decoded) => decoded,
        Err(detail) => return Some(Dispatch::Failure(route.error(&raw_cwd, detail))),
    };
    let Some(cwd) = bounded(ctx, &cwd_text) else {
        return Some(Dispatch::Failure(
            route.error(&cwd_text, bound_detail(&route)),
        ));
    };
    // Boxed so the connection task holds a pointer, not every method's state.
    Some(
        match Box::pin(run(ctx, &route, tag, &fields, &cwd, &cwd_text)).await {
            Ok(dispatch) => dispatch,
            Err(Refused::Payload(detail)) => Dispatch::Failure(route.error(&cwd_text, detail)),
            Err(Refused::Error(error)) => Dispatch::Failure(error),
        },
    )
}

enum Refused {
    Payload(String),
    Error(Value),
}

impl From<String> for Refused {
    fn from(detail: String) -> Self {
        Self::Payload(detail)
    }
}

impl From<git::GitCommandError> for Refused {
    fn from(error: git::GitCommandError) -> Self {
        Self::Error(error.into())
    }
}

/// Success for a method that changed the repository; open streams re-read at once.
fn mutated(result: Value) -> Dispatch {
    watch::notify_changed();
    Dispatch::Success(result)
}

async fn run(
    ctx: &ServiceContext,
    route: &Route,
    tag: &str,
    fields: &Payload<'_>,
    cwd: &Path,
    cwd_text: &str,
) -> Result<Dispatch, Refused> {
    Ok(match tag {
        "vcs.init" => {
            let kind = fields.literal("kind", &["git", "jj", "unknown"])?;
            repo::init(&ctx.workspace_root, cwd, kind)
                .await
                .map_err(Refused::Error)?;
            mutated(Value::Null)
        }
        "vcs.listRefs" => {
            let query = fields.optional_ref_name("query")?;
            if query
                .as_ref()
                .is_some_and(|query| query.encode_utf16().count() > LIST_REFS_MAX_QUERY)
            {
                let expected = "a Git ref name of at most 4096 characters";
                return Err(fields.invalid("query", expected).into());
            }
            let cursor = fields.integer("cursor", 0, u64::MAX, "a non-negative integer")?;
            let limit = fields.integer(
                "limit",
                1,
                LIST_REFS_MAX_LIMIT,
                "a positive integer of at most 200",
            )?;
            let ref_kind = match fields.literal("refKind", &["all", "local", "remote"])? {
                Some("local") => RefKind::Local,
                Some("remote") => RefKind::Remote,
                _ => RefKind::All,
            };
            // There is no ref cache to refresh; every call reads Git.
            fields.flag("refresh")?;
            let input = repo::ListRefsInput {
                query,
                cursor: cursor.map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
                limit: limit.map(|n| n as usize),
                include_matching_remote_refs: fields
                    .flag("includeMatchingRemoteRefs")?
                    .unwrap_or(false),
                ref_kind,
            };
            Dispatch::Success(repo::list_refs(cwd, input).await?)
        }
        "vcs.createRef" => {
            let ref_name = fields.ref_name("refName")?;
            let switch = fields.flag("switchRef")?.unwrap_or(false);
            mutated(repo::create_ref(cwd, &ref_name, switch).await?)
        }
        "vcs.switchRef" => {
            let ref_name = fields.ref_name("refName")?;
            mutated(repo::switch_ref(cwd, &ref_name).await?)
        }
        "vcs.createWorktree" => {
            let input = repo::CreateWorktreeInput {
                ref_name: fields.ref_name("refName")?,
                new_ref_name: fields.optional_ref_name("newRefName")?,
                base_ref_name: fields.optional_ref_name("baseRefName")?,
            };
            // The route takes `path: Schema.Null`: the server picks the folder.
            if fields.get("path") != Some(&Value::Null) {
                return Err(fields.invalid("path", "null").into());
            }
            mutated(repo::create_worktree(cwd, &worktrees_dir(ctx), input).await?)
        }
        "vcs.removeWorktree" => {
            let path_text = fields.non_blank("path")?;
            let force = fields.flag("force")?.unwrap_or(false);
            let Some(target) = bounded(ctx, &path_text) else {
                let detail = "Worktree path must stay within the configured workspace root.";
                return Err(Refused::Error(route.error(cwd_text, detail)));
            };
            repo::remove_worktree(cwd, &target, force).await?;
            mutated(Value::Null)
        }
        "vcs.pull" => {
            let expected = fields.optional_ref_name("expectedBranch")?;
            if fields.flag("automatic")?.unwrap_or(false) {
                let local = status::local_status(cwd).await?;
                let remote = status::remote_status(cwd).await?.unwrap_or(Value::Null);
                if expected.is_none() || local["refName"].as_str() != expected.as_deref()
                    || local["isRepo"] != true || local["isDefaultRef"] != true
                    || local["hasWorkingTreeChanges"] != false || remote["hasUpstream"] != true
                    || remote["aheadCount"] != 0 || remote["behindCount"].as_u64().unwrap_or(0) == 0
                {
                    return Err(Refused::Error(route.error(cwd_text,
                        "Auto-pull skipped because the checkout or upstream changed.")));
                }
            }
            mutated(repo::pull(cwd, expected.as_deref()).await?)
        }
        "vcs.refreshStatus" => {
            // Remote counts come from local tracking refs, so `localOnly` changes nothing here.
            fields.flag("localOnly")?;
            let local = status::local_status(cwd).await?;
            let remote = status::remote_status(cwd).await?;
            let mut result = status::merge(&local, remote.as_ref());
            if let Some(digest) = status::refs_digest(cwd).await {
                result["refsDigest"] = json!(digest);
            }
            watch::notify_changed();
            Dispatch::Success(result)
        }
        "vcs.refreshBranch" => {
            watch::notify_changed();
            Dispatch::Success(Value::Null)
        }
        "subscribeVcsStatus" => {
            let include_remote = fields.flag("includeRemote")?.unwrap_or(true);
            let (initial, updates) =
                watch::status_stream(cwd.to_path_buf(), include_remote).await?;
            Dispatch::Stream { initial, updates }
        }
        "subscribeVcsBranch" => {
            let (initial, updates) = watch::branch_stream(cwd.to_path_buf()).await?;
            Dispatch::Stream { initial, updates }
        }
        "review.getBranchCommits" => {
            let base_ref = fields.optional_ref_name("baseRef")?;
            Dispatch::Success(review::branch_commits(cwd, base_ref.as_deref()).await?)
        }
        "review.getDiffPreview" => {
            let input = preview_input(fields, cwd_text)?;
            let temp_parent = ctx.state_dir.join("tmp");
            Dispatch::Success(review::diff_preview(cwd, &temp_parent, input).await?)
        }
        "review.getDiffFileContents" => {
            let input = review::FileContentsInput {
                source_kind: fields
                    .required_literal("sourceKind", &SOURCE_KINDS)?
                    .to_owned(),
                change_type: fields
                    .required_literal("changeType", &CHANGE_TYPES)?
                    .to_owned(),
                base_ref: fields.nullable_ref_name("baseRef")?,
                head_ref: fields.nullable_ref_name("headRef")?,
                old_path: fields.non_empty("oldPath")?,
                new_path: fields.non_empty("newPath")?,
            };
            Dispatch::Success(review::file_contents(cwd, input).await?)
        }
        _ => unreachable!("route() owns the tag list"),
    })
}

/// `ReviewMergeBase`: a lowercase object id or `HEAD`, never an option-looking revision.
fn is_merge_base(text: &str) -> bool {
    text == "HEAD"
        || (matches!(text.len(), 40 | 64)
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

fn preview_input(fields: &Payload<'_>, cwd_text: &str) -> Result<review::PreviewInput, Refused> {
    let merge_base = match fields.string("mergeBase", "an object id or HEAD")? {
        Some(text) if is_merge_base(text) => Some(text.to_owned()),
        Some(_) => return Err(fields.invalid("mergeBase", "an object id or HEAD").into()),
        None => None,
    };
    // `TrimmedNonEmptyString` trims before it checks.
    let commit_sha = match fields.string("commitSha", "a non-blank string")? {
        Some(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        Some(_) => return Err(fields.invalid("commitSha", "a non-blank string").into()),
        None => None,
    };
    fields.string("completionToken", "a string")?;
    let file = match fields.get("file") {
        None => None,
        Some(Value::Object(file)) => {
            let nested = Payload {
                tag: fields.tag,
                fields: file,
            };
            let previous_path = match nested.get("previousPath") {
                Some(Value::Null) => None,
                Some(_) => Some(nested.non_empty("previousPath")?),
                None => return Err(fields.invalid("file.previousPath", "a path or null").into()),
            };
            nested.literal("changeType", &CHANGE_TYPES)?;
            Some(review::PreviewFile {
                path: nested.non_empty("path")?,
                previous_path,
                source_kind: nested
                    .required_literal("sourceKind", &SOURCE_KINDS)?
                    .to_owned(),
            })
        }
        Some(_) => return Err(fields.invalid("file", "an object").into()),
    };
    Ok(review::PreviewInput {
        tracked_only: fields.flag("trackedOnly")?.unwrap_or(false),
        metadata_only: fields.flag("metadataOnly")?.unwrap_or(false),
        cwd_text: cwd_text.to_owned(),
        base_ref: fields.optional_ref_name("baseRef")?,
        merge_base,
        commit_sha,
        ignore_whitespace: fields.flag("ignoreWhitespace")?.unwrap_or(false),
        source_kind: fields
            .literal("sourceKind", &["working-tree", "branch-range"])?
            .map(str::to_owned),
        file,
    })
}
