//! The change-request family: every `pullRequests.*` method of the original WebSocket API, and
//! the three `git.*` methods that read or check out a pull request.
//!
//! GitHub is the only driver, as the original's GitHub provider is: the credential is resolved
//! exactly as `GitHubCredentials` resolves it (an environment token, else `gh auth token`), and
//! every read and write goes out through `gh api`, which is the transport the original's own CLI
//! path uses. A project on any other host gets the original's typed unsupported error.
//!
//! What the original keeps in the orchestration engine is not here: the project store, the linked
//! threads, the worktree threads and the source-control writer model. Each of those is a recorded
//! typed refusal rather than a quiet success. The project register this module keeps instead
//! lives at `<state_dir>/pull_requests/projects.json`.

// The Bitbucket drivers. Each module chooses its own driver by provider, so the hooks into this
// family are the `bitbucket::route` call in `run` and the driver gate in `projects`.
mod bitbucket;
mod bitbucket_http;
mod bitbucket_json;
mod bitbucket_server;
mod convert;
mod decode;
mod diff;
mod errors;
mod gh;
mod git_actions;
// Driver choice by provider: the GitLab driver of this family.
mod gitlab;
mod graphql;
mod projects;
mod reads;
mod state;
mod writes;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use decode::{FilterOptionsInput, ListInput, Payload, Reference};
use gh::Credential;
use projects::Target;
use state::Refreshes;

pub use diff::{Input as DiffInput, read as read_diff};
pub use projects::REGISTER_FILE;

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const WRITE: &str = "source-control:write";

/// Each owned method and the scope the original requires for it. The writes take
/// `source-control:write` through the original's client-guarded table, which its server spreads
/// into its own; `generateReviewGuide` spends a model, so it takes `orchestration:operate`.
const METHODS: &[(&str, &str)] = &[
    ("pullRequests.list", READ),
    ("pullRequests.listStats", READ),
    ("pullRequests.filterOptions", READ),
    ("pullRequests.summary", READ),
    ("pullRequests.routing", READ),
    ("pullRequests.routingIdentity", READ),
    ("pullRequests.stack", READ),
    ("pullRequests.linkedThreads", READ),
    ("pullRequests.detail", READ),
    ("pullRequests.preview", READ),
    ("pullRequests.checks", READ),
    ("pullRequests.activity", READ),
    ("pullRequests.reviewGuide", READ),
    ("pullRequests.generateReviewGuide", OPERATE),
    ("pullRequests.threadComments", READ),
    ("pullRequests.diffFileContents", READ),
    ("pullRequests.filesViewed", READ),
    ("pullRequests.changeBreakdown", READ),
    ("pullRequests.invalidate", READ),
    ("pullRequests.reportState", READ),
    ("pullRequests.subscribeRefreshes", READ),
    ("pullRequests.subscribeLinkedThreadRefreshes", READ),
    ("pullRequests.reviewerCandidates", READ),
    ("pullRequests.labelCandidates", READ),
    ("pullRequests.setFilesViewed", WRITE),
    ("pullRequests.runAction", WRITE),
    ("pullRequests.update", WRITE),
    ("pullRequests.comment", WRITE),
    ("pullRequests.updateComment", WRITE),
    ("pullRequests.submitReview", WRITE),
    ("pullRequests.replyToThread", WRITE),
    ("pullRequests.setThreadResolution", WRITE),
    ("pullRequests.setReaction", WRITE),
    ("pullRequests.requestReviewers", WRITE),
    ("pullRequests.setLabels", WRITE),
    ("git.resolvePullRequest", READ),
    ("git.preparePullRequestThread", WRITE),
    ("git.runStackedAction", WRITE),
];

/// Every method that changes something on the host, so the readers are woken after it.
fn is_write(tag: &str) -> bool {
    METHODS
        .iter()
        .any(|(method, scope)| *method == tag && *scope == WRITE)
}

/// One set of refreshes per state directory for the life of the process, so one connection's
/// write wakes another connection's subscription.
fn shared(state_dir: &Path) -> Arc<Refreshes> {
    type Registry = Mutex<HashMap<PathBuf, Arc<Refreshes>>>;
    static REFRESHES: OnceLock<Registry> = OnceLock::new();
    let mut registry = REFRESHES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        registry
            .entry(state_dir.to_path_buf())
            .or_insert_with(|| Arc::new(Refreshes::default())),
    )
}

fn answer(outcome: Result<Value, Value>) -> Dispatch {
    match outcome {
        Ok(value) => Dispatch::Success(value),
        Err(error) => Dispatch::Failure(error),
    }
}

/// The project and the credential a single-change-request method needs, with the account the
/// client expected still signed in.
async fn target_of(state_dir: &Path, reference: &Reference) -> Result<(Target, Credential), Value> {
    let target = projects::require(state_dir, reference)?;
    let credential = gh::credential(&target.host).await?;
    if let Some(expected) = &reference.expected_account_id {
        // The client names the account it drew the page for; another account's answer would be a
        // different change request's, or another person's view of this one.
        let identity = reads::identity(&credential).await?;
        let host_matches = reference
            .host
            .as_deref()
            .is_none_or(|host| host.eq_ignore_ascii_case(&target.host));
        if !host_matches || &identity.account_id != expected {
            return Err(errors::operation(
                "routeIdentity",
                "The signed-in account could not be verified before starting the operation.",
            ));
        }
    }
    Ok((target, credential))
}

/// `PullRequestReviewGuideResult` with no guide: this port stores none and generates none.
fn no_review_guide(head_sha: Value) -> Value {
    json!({ "guide": Value::Null, "run": Value::Null, "currentHeadSha": head_sha })
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let scope = METHODS
        .iter()
        .find(|(method, _)| *method == tag)
        .map(|(_, scope)| *scope)?;
    if !ctx.has_scope(scope) {
        return Some(missing_scope(scope));
    }
    let refreshes = shared(&ctx.state_dir);
    let fields = match Payload::new(tag, payload) {
        Ok(fields) => fields,
        Err(detail) => {
            return Some(Dispatch::Failure(errors::invalid_payload(
                short_operation(tag),
                detail,
            )));
        }
    };
    // The two streams take an empty payload, so neither reads a reference nor spends a credential.
    match tag {
        "pullRequests.subscribeRefreshes" => return Some(refreshes.subscribe(false)),
        "pullRequests.subscribeLinkedThreadRefreshes" => return Some(refreshes.subscribe(true)),
        "pullRequests.invalidate" => return Some(answer(refreshes.invalidate(&fields))),
        "pullRequests.reportState" => return Some(answer(refreshes.report_state(&fields))),
        _ => {}
    }
    let outcome = run(ctx, &refreshes, tag, &fields).await;
    // A write of this family's own wakes every reader, as the original's invalidate does.
    if is_write(tag) && !matches!(outcome, Outcome::Reply(Err(_))) {
        refreshes.notify_readers();
    }
    Some(match outcome {
        Outcome::Reply(reply) => answer(reply),
        Outcome::Streamed(stream) => stream,
    })
}

enum Outcome {
    Reply(Result<Value, Value>),
    Streamed(Dispatch),
}

impl From<Result<Value, Value>> for Outcome {
    fn from(reply: Result<Value, Value>) -> Self {
        Self::Reply(reply)
    }
}

/// The operation name the original reports in a typed error for this method.
fn short_operation(tag: &str) -> &'static str {
    match tag {
        "pullRequests.list" => "listChangeRequestsAcross",
        "pullRequests.listStats" => "listStats",
        "pullRequests.filterOptions" => "filterOptions",
        "pullRequests.summary" => "summary",
        "pullRequests.routing" | "pullRequests.routingIdentity" => "routeIdentity",
        "pullRequests.stack" => "stack",
        "pullRequests.linkedThreads" => "linkedThreads",
        "pullRequests.detail" => "detail",
        "pullRequests.preview" => "preview",
        "pullRequests.checks" => "checks",
        "pullRequests.activity" => "activity",
        "pullRequests.reviewGuide" | "pullRequests.generateReviewGuide" => "reviewGuide",
        "pullRequests.threadComments" => "threadComments",
        "pullRequests.diffFileContents" => "diffFileContents",
        "pullRequests.filesViewed" => "filesViewed",
        "pullRequests.changeBreakdown" => "changeBreakdown",
        "pullRequests.invalidate" => "invalidate",
        "pullRequests.reportState" => "reportState",
        "pullRequests.reviewerCandidates" => "reviewerCandidates",
        "pullRequests.labelCandidates" => "labelCandidates",
        "pullRequests.setFilesViewed" => "setPullRequestFileViewed",
        "pullRequests.runAction" => "runPullRequestAction",
        "pullRequests.update" => "updatePullRequest",
        "pullRequests.comment" => "commentOnPullRequest",
        "pullRequests.updateComment" => "updateComment",
        "pullRequests.submitReview" => "submitReview",
        "pullRequests.replyToThread" => "replyToReviewThread",
        "pullRequests.setThreadResolution" => "setThreadResolution",
        "pullRequests.setReaction" => "setReaction",
        "pullRequests.requestReviewers" => "setReviewerRequest",
        "pullRequests.setLabels" => "setLabels",
        "git.resolvePullRequest" => "resolvePullRequest",
        "git.preparePullRequestThread" => "preparePullRequestThread",
        _ => "runStackedAction",
    }
}

async fn run(
    ctx: &ServiceContext,
    refreshes: &Refreshes,
    tag: &str,
    fields: &Payload<'_>,
) -> Outcome {
    let operation = short_operation(tag);
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let state_dir = ctx.state_dir.as_path();
    match tag {
        "pullRequests.list" => {
            let input = match ListInput::decode(fields) {
                Ok(input) => input,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            reads::list(state_dir, &input).await.into()
        }
        "pullRequests.listStats" => {
            let items = match fields.items("references", 0, 200) {
                Ok(items) => items,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            let mut refs = Vec::with_capacity(items.len());
            for item in &items {
                match Reference::decode(item) {
                    Ok(reference) => refs.push(reference),
                    Err(detail) => return Err(invalid(detail)).into(),
                }
            }
            reads::list_stats(state_dir, &refs).await.into()
        }
        "pullRequests.filterOptions" => {
            let input = match FilterOptionsInput::decode(fields) {
                Ok(input) => input,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            reads::filter_options(state_dir, &input).await.into()
        }
        "pullRequests.routingIdentity" => {
            let host = match fields.trimmed("host") {
                Ok(host) => host,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            // Driver choice by provider: a host whose projects are a forge's own answer for it.
            if gitlab::serves(state_dir, &host) {
                return gitlab::routing_identity(&host).await.into();
            }
            reads::routing_identity(&host).await.into()
        }
        "git.resolvePullRequest" | "git.preparePullRequestThread" => {
            let raw_cwd = match fields.trimmed("cwd") {
                Ok(cwd) => cwd,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            let Some(cwd) = git_actions::bounded(ctx, &raw_cwd) else {
                return Err(invalid(
                    "Repository cwd must stay within the configured workspace root.".to_owned(),
                ))
                .into();
            };
            let reference = match fields.trimmed("reference") {
                Ok(reference) => reference,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            if tag == "git.resolvePullRequest" {
                return git_actions::resolve_pull_request(&cwd, &reference)
                    .await
                    .into();
            }
            let mode = match fields.required_literal("mode", &["local", "worktree"]) {
                Ok(mode) => mode,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            git_actions::prepare_pull_request_thread(&cwd, &reference, mode)
                .await
                .into()
        }
        "git.runStackedAction" => match git_actions::ActionInput::decode(ctx, fields) {
            Ok(input) => Outcome::Streamed(git_actions::run_stacked_action(input)),
            Err(error) => Err(error).into(),
        },
        _ => {
            // Everything left names one change request.
            let reference = match Reference::decode(fields) {
                Ok(reference) => reference,
                Err(detail) => return Err(invalid(detail)).into(),
            };
            // A Bitbucket project is read through its own driver, before a GitHub credential is
            // spent on a host `gh` cannot answer for.
            if let Some(answer) =
                bitbucket::route(state_dir, refreshes, tag, fields, &reference).await
            {
                return answer.into();
            }
            // Driver choice by provider: a project on a forge with its own driver is served by
            // it, and `None` means this reference is not one of its projects.
            if let Some(answered) = gitlab::one(refreshes, state_dir, tag, fields, &reference).await
            {
                return answered.into();
            }
            let (target, credential) = match target_of(state_dir, &reference).await {
                Ok(resolved) => resolved,
                Err(error) => return Err(error).into(),
            };
            one(refreshes, tag, fields, &reference, &target, &credential)
                .await
                .into()
        }
    }
}

async fn one(
    refreshes: &Refreshes,
    tag: &str,
    fields: &Payload<'_>,
    reference: &Reference,
    target: &Target,
    credential: &Credential,
) -> Result<Value, Value> {
    let operation = short_operation(tag);
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    match tag {
        "pullRequests.routing" => reads::routing(target, credential).await,
        "pullRequests.summary" => reads::summary(target, credential).await,
        "pullRequests.preview" => reads::preview(target, credential).await,
        "pullRequests.detail" => reads::detail(target, credential).await,
        "pullRequests.checks" => reads::checks(target, credential).await,
        "pullRequests.activity" => reads::activity(target, credential).await,
        "pullRequests.stack" => reads::stack(target, credential).await,
        "pullRequests.filesViewed" => reads::files_viewed(target, credential).await,
        "pullRequests.changeBreakdown" => reads::change_breakdown(target, credential).await,
        "pullRequests.labelCandidates" => reads::label_candidates(target, credential).await,
        "pullRequests.reviewerCandidates" => {
            let query = fields.optional_trimmed_max("query", 100).map_err(invalid)?;
            reads::reviewer_candidates(target, credential, query.as_deref()).await
        }
        "pullRequests.threadComments" => {
            let thread_id = fields.trimmed("threadId").map_err(invalid)?;
            let cursor = fields.trimmed("cursor").map_err(invalid)?;
            reads::thread_comments(target, credential, &thread_id, &cursor).await
        }
        "pullRequests.diffFileContents" => {
            let change_type = fields
                .required_literal(
                    "changeType",
                    &["change", "rename-pure", "rename-changed", "new", "deleted"],
                )
                .map_err(invalid)?;
            let old_path = fields.non_empty("oldPath").map_err(invalid)?;
            let new_path = fields.non_empty("newPath").map_err(invalid)?;
            let commit = fields.optional_trimmed("commit").map_err(invalid)?;
            reads::diff_file_contents(
                target,
                credential,
                change_type,
                &old_path,
                &new_path,
                commit.as_deref(),
            )
            .await
        }
        // The guide is written by a model through the orchestration engine, which this port does
        // not hold. The head commit is still reported, so the page can say the guide is missing
        // for the commit it is looking at rather than show a stale one.
        "pullRequests.reviewGuide" => Ok(no_review_guide(
            reads::head_sha(target, credential)
                .await
                .unwrap_or(Value::Null),
        )),
        "pullRequests.generateReviewGuide" => Err(errors::operation(
            "reviewGuide",
            "Writing a review guide needs a text generation model, which is not available on this server.",
        )),
        // The thread links live in the orchestration engine's own store, so no change request has
        // any here. The original answers the same shape when a reference resolves to no project.
        "pullRequests.linkedThreads" => {
            refreshes.notify_linked_threads();
            Ok(json!({ "threads": [] }))
        }
        "pullRequests.setFilesViewed" => writes::set_files_viewed(target, credential, fields).await,
        "pullRequests.runAction" => writes::run_action(target, credential, fields).await,
        "pullRequests.update" => writes::update(target, credential, fields).await,
        "pullRequests.comment" => writes::comment(target, credential, fields).await,
        "pullRequests.updateComment" => writes::update_comment(target, credential, fields).await,
        "pullRequests.submitReview" => writes::submit_review(target, credential, fields).await,
        "pullRequests.replyToThread" => writes::reply_to_thread(target, credential, fields).await,
        "pullRequests.setThreadResolution" => {
            writes::set_thread_resolution(target, credential, fields).await
        }
        "pullRequests.setReaction" => writes::set_reaction(target, credential, fields).await,
        "pullRequests.requestReviewers" => {
            writes::request_reviewers(target, credential, fields).await
        }
        _ => {
            let _ = reference;
            writes::set_labels(target, credential, fields).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_owned_method_appears_once() {
        let mut seen: Vec<&str> = METHODS.iter().map(|(method, _)| *method).collect();
        let count = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), count);
        assert_eq!(count, 38);
    }

    #[test]
    fn the_writes_take_the_source_control_scope() {
        for method in [
            "pullRequests.runAction",
            "pullRequests.setLabels",
            "git.runStackedAction",
            "git.preparePullRequestThread",
        ] {
            assert!(is_write(method), "{method}");
        }
        for method in ["pullRequests.list", "git.resolvePullRequest"] {
            assert!(!is_write(method), "{method}");
        }
    }

    #[test]
    fn generating_a_review_guide_takes_the_operate_scope() {
        let scope = METHODS
            .iter()
            .find(|(method, _)| *method == "pullRequests.generateReviewGuide")
            .map(|(_, scope)| *scope);
        assert_eq!(scope, Some(OPERATE));
    }

    #[test]
    fn every_method_reports_its_own_operation_name() {
        for (method, _) in METHODS {
            let operation = short_operation(method);
            assert!(!operation.is_empty(), "{method}");
        }
        assert_eq!(
            short_operation("pullRequests.comment"),
            "commentOnPullRequest"
        );
        assert_eq!(short_operation("git.runStackedAction"), "runStackedAction");
    }

    #[tokio::test]
    async fn a_method_the_family_does_not_own_is_passed_on() {
        let ctx = ServiceContext {
            state_dir: PathBuf::from("/tmp"),
            workspace_root: PathBuf::from("/tmp"),
            granted_scopes: vec![READ.to_owned()],
        };
        assert!(dispatch(&ctx, "issues.list", &json!({})).await.is_none());
    }

    #[tokio::test]
    async fn a_read_without_the_scope_is_refused_before_anything_is_spent() {
        let ctx = ServiceContext {
            state_dir: PathBuf::from("/tmp"),
            workspace_root: PathBuf::from("/tmp"),
            granted_scopes: Vec::new(),
        };
        let reply = dispatch(&ctx, "pullRequests.list", &json!({}))
            .await
            .expect("owned");
        match reply {
            Dispatch::Failure(error) => {
                assert_eq!(error["_tag"], json!("EnvironmentAuthorizationError"));
                assert_eq!(error["requiredPermission"], json!(READ));
            }
            _ => panic!("expected a refusal"),
        }
    }
}
