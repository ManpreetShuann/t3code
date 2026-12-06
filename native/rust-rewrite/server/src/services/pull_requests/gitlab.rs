//! The GitLab driver of the `pull_requests` family: `GitLabPullRequestProvider` and the
//! `GitLabPullRequestCli` reads and writes beneath it, over the one transport the original uses.
//!
//! The glab transport itself lives once, in the `source_control` family's GitLab driver, and is
//! reached here through `crate::services::source_control::gitlab::api`.

#[path = "gitlab_json.rs"]
pub mod json;
#[path = "gitlab_reads.rs"]
mod reads;
#[path = "gitlab_writes.rs"]
mod writes;

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::decode::{FilterOptionsInput, ListInput, Payload, Reference};
use super::projects::{self, Project, Target};
use super::state::Refreshes;
use super::{errors, reads as github_reads};
use crate::services::source_control::gitlab::api::{self, Failure, Kind};

/// `SourceControlProviderKind` for this driver.
pub const KIND: &str = "gitlab";
/// `UNAVAILABLE_REQUIREMENT.missing` of `GitLabPullRequestProvider`.
const MISSING_REQUIREMENT: &str = "GitLab CLI (`glab`) is required to browse change requests on this host. Install it from https://gitlab.com/gitlab-org/cli and reload.";

/// `PullRequestUnavailableError` with this driver's own requirement wording.
fn unavailable(reason: &str, requirement: &str) -> Value {
    json!({
        "_tag": "PullRequestUnavailableError",
        "reason": reason,
        "provider": KIND,
        "requirement": requirement,
    })
}

/// `gitLabProviderFailure`: how a glab failure reads as one of the family's two errors.
pub fn failure(operation: &str, error: &Failure) -> Value {
    match error.kind {
        Kind::Missing => unavailable("cli-missing", MISSING_REQUIREMENT),
        Kind::Unauthenticated => {
            unavailable("cli-unauthenticated", api::UNAUTHENTICATED_REQUIREMENT)
        }
        Kind::NotFound => errors::not_found(operation, &error.detail),
        _ => errors::operation(operation, &error.detail),
    }
}

/// The words a listing's `errors` entry carries, never a credential.
fn error_message(error: &Value) -> String {
    error
        .get("detail")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            error
                .get("requirement")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Change requests could not be read.".to_owned())
}

/// Where one merge request is, with the project it is served through.
pub struct Where<'a> {
    pub host: &'a str,
    pub repository: &'a str,
    pub number: u64,
}

impl<'a> Where<'a> {
    pub fn of(target: &'a Target) -> Where<'a> {
        Where {
            host: &target.host,
            repository: &target.repository,
            number: target.number,
        }
    }

    /// `projects/:path/merge_requests/:iid`.
    pub fn path(&self) -> String {
        format!(
            "projects/{}/merge_requests/{}",
            api::project_path(self.repository),
            self.number
        )
    }

    pub fn project(&self) -> String {
        format!("projects/{}", api::project_path(self.repository))
    }

    /// The origin a check's own URL is resolved against, as the merge request's web URL names it.
    pub fn origin(&self) -> String {
        format!("https://{}", self.host)
    }
}

/// `viewerUsername`: the account glab is signed in as on this host.
pub async fn viewer(operation: &str, host: &str) -> Result<String, Value> {
    reads::identity(operation, host)
        .await
        .map(|(_, viewer)| viewer)
}

/// Whether the projects on a host are a GitLab project's, so this driver answers for the host
/// itself rather than one change request on it.
pub fn serves(state_dir: &Path, host: &str) -> bool {
    let host = host.trim().to_lowercase();
    let on_host: Vec<Project> = projects::scoped(state_dir, &[], Some(&host));
    !on_host.is_empty() && on_host.iter().all(|project| project.provider == KIND)
}

/// `pullRequests.routingIdentity` on such a host.
pub async fn routing_identity(host: &str) -> Result<Value, Value> {
    reads::routing_identity(host).await
}

/// Driver choice by provider: every method that names one change request, served against GitLab.
/// `None` means this reference is not a GitLab project's, so the GitHub path answers it.
pub async fn one(
    refreshes: &Refreshes,
    state_dir: &Path,
    tag: &str,
    fields: &Payload<'_>,
    reference: &Reference,
) -> Option<Result<Value, Value>> {
    let target = projects::require(state_dir, reference).ok()?;
    if target.project.provider != KIND {
        return None;
    }
    Some(run(refreshes, tag, fields, reference, &target).await)
}

async fn run(
    refreshes: &Refreshes,
    tag: &str,
    fields: &Payload<'_>,
    reference: &Reference,
    target: &Target,
) -> Result<Value, Value> {
    let operation = super::short_operation(tag);
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    // The client names the account it drew the page for; another account's answer would be a
    // different change request's, or another person's view of this one.
    if let Some(expected) = &reference.expected_account_id {
        let (account_id, _) = reads::identity("routeIdentity", &target.host).await?;
        let host_matches = reference
            .host
            .as_deref()
            .is_none_or(|host| host.eq_ignore_ascii_case(&target.host));
        if !host_matches || &account_id != expected {
            return Err(errors::operation(
                "routeIdentity",
                "The signed-in account could not be verified before starting the operation.",
            ));
        }
    }
    match tag {
        "pullRequests.routing" => reads::routing(target).await,
        "pullRequests.summary" => reads::summary(target).await,
        "pullRequests.preview" => reads::preview(target).await,
        "pullRequests.detail" => reads::detail(target).await,
        "pullRequests.checks" => reads::checks(target).await,
        "pullRequests.activity" => reads::activity(target).await,
        // GitLab has no stacked merge requests, so no change request is in a stack.
        "pullRequests.stack" => Ok(Value::Null),
        // `viewedFiles: "environment"`: GitLab keeps a reader's viewed marks in the browser, so
        // the host holds none to report.
        "pullRequests.filesViewed" => Ok(json!({ "files": [], "truncated": false })),
        "pullRequests.setFilesViewed" => Ok(Value::Null),
        "pullRequests.changeBreakdown" => reads::change_breakdown(target).await,
        "pullRequests.labelCandidates" => reads::label_candidates(target).await,
        "pullRequests.reviewerCandidates" => {
            let query = fields.optional_trimmed_max("query", 100).map_err(invalid)?;
            reads::reviewer_candidates(target, query.as_deref()).await
        }
        "pullRequests.threadComments" => {
            let thread_id = fields.trimmed("threadId").map_err(invalid)?;
            let cursor = fields.trimmed("cursor").map_err(invalid)?;
            reads::thread_comments(target, &thread_id, &cursor).await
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
            reads::diff_file_contents(target, change_type, &old_path, &new_path, commit.as_deref())
                .await
        }
        // The guide is written by a model through the orchestration engine, which this port does
        // not hold. The head commit is still reported, so the page can say the guide is missing
        // for the commit it is looking at rather than show a stale one.
        "pullRequests.reviewGuide" => Ok(super::no_review_guide(
            reads::head_sha(target).await.unwrap_or(Value::Null),
        )),
        "pullRequests.generateReviewGuide" => Err(errors::operation(
            "reviewGuide",
            "Writing a review guide needs a text generation model, which is not available on this server.",
        )),
        "pullRequests.linkedThreads" => {
            refreshes.notify_linked_threads();
            Ok(json!({ "threads": [] }))
        }
        "pullRequests.runAction" => writes::run_action(target, fields).await,
        "pullRequests.update" => writes::update(target, fields).await,
        "pullRequests.comment" => writes::comment(target, fields).await,
        "pullRequests.updateComment" => writes::update_comment(target, fields).await,
        "pullRequests.submitReview" => writes::submit_review(target, fields).await,
        "pullRequests.replyToThread" => writes::reply_to_thread(target, fields).await,
        "pullRequests.setThreadResolution" => writes::set_thread_resolution(target, fields).await,
        "pullRequests.setReaction" => writes::set_reaction(target, fields).await,
        "pullRequests.requestReviewers" => writes::request_reviewers(target, fields).await,
        _ => writes::set_labels(target, fields).await,
    }
}

/// What one host's GitLab projects contribute to `pullRequests.list`.
#[derive(Default)]
pub struct Listing {
    hosts: Vec<String>,
    pub viewers: Map<String, Value>,
    pub providers: Vec<Value>,
    pub entries: Vec<Value>,
    pub errors: Vec<Value>,
    pub next_cursors: BTreeMap<String, String>,
    pub truncated: bool,
}

impl Listing {
    /// Whether this driver answered for the host, so the family's own loop skips it.
    pub fn claims(&self, host: &str) -> bool {
        self.hosts.iter().any(|claimed| claimed == host)
    }

    /// Folds what this driver read into the family's own accumulators.
    #[allow(clippy::too_many_arguments)]
    pub fn merge(
        self,
        viewers: &mut Map<String, Value>,
        providers: &mut Vec<Value>,
        entries: &mut Vec<Value>,
        errors: &mut Vec<Value>,
        next_cursors: &mut BTreeMap<String, String>,
        truncated: &mut bool,
    ) {
        for (host, viewer) in self.viewers {
            viewers.insert(host, viewer);
        }
        providers.extend(self.providers);
        entries.extend(self.entries);
        errors.extend(self.errors);
        next_cursors.extend(self.next_cursors);
        *truncated = *truncated || self.truncated;
    }
}

/// `pullRequests.list` for every host whose projects are all GitLab's.
pub async fn list(scoped: &[Project], input: &ListInput) -> Listing {
    let mut listing = Listing::default();
    let mut hosts: Vec<String> = Vec::new();
    for project in scoped {
        if !hosts.contains(&project.host) {
            hosts.push(project.host.clone());
        }
    }
    for host in hosts {
        let on_host: Vec<&Project> = scoped.iter().filter(|one| one.host == host).collect();
        // A host shared with another provider's projects is left to the family's own loop.
        if !on_host.iter().all(|one| one.provider == KIND) {
            continue;
        }
        listing.hosts.push(host.clone());
        let ids: Vec<String> = on_host.iter().map(|one| one.id.clone()).collect();
        let login = match viewer("list", &host).await {
            Ok(login) => login,
            Err(error) => {
                listing.providers.push(provider_summary(
                    &host,
                    on_host.len(),
                    &ids,
                    None,
                    Some(error_message(&error)),
                ));
                continue;
            }
        };
        listing.viewers.insert(host.clone(), json!(login.clone()));
        listing.providers.push(provider_summary(
            &host,
            on_host.len(),
            &ids,
            Some(&login),
            None,
        ));
        for project in on_host {
            reads::list_project(project, &host, &login, input, &mut listing).await;
        }
    }
    listing
}

/// One `PullRequestListProvider` entry, as the family writes GitHub's.
fn provider_summary(
    host: &str,
    projects: usize,
    ids: &[String],
    viewer: Option<&str>,
    detail: Option<String>,
) -> Value {
    // The contract knows these fields and no others, and `detail` is always carried, so an
    // unreadable host and a readable one have the same shape.
    json!({
        "host": host,
        "kind": KIND,
        "searchesOnHost": false,
        "actions": json::ACTIONS,
        "projectCount": projects.max(1),
        "projectIds": ids,
        "configured": viewer.is_some(),
        "detail": detail.map_or(Value::Null, Value::String),
    })
}

/// `pullRequests.listStats` for one GitLab change request, or nothing when GitLab refused. REST
/// reports no line counts, so they are read through GraphQL as the original reads them.
pub async fn list_stat(target: &Target) -> Option<Value> {
    let data = api::graphql(
        &target.host,
        json::STATS_QUERY,
        json!({ "fullPath": target.repository, "iids": [target.number.to_string()] }),
    )
    .await
    .ok()?;
    let (_, additions, deletions) = json::stats(&data)
        .into_iter()
        .find(|(iid, _, _)| *iid == target.number)?;
    Some(json!({
        "projectId": target.project.id,
        "host": target.host,
        "repository": target.repository,
        "number": target.number,
        "additions": additions,
        "deletions": deletions,
    }))
}

/// `pullRequests.filterOptions` against a GitLab project.
pub async fn filter_options(project: &Project, input: &FilterOptionsInput) -> Result<Value, Value> {
    reads::filter_options(project, input).await
}

/// The time every reply stamps itself with, which the family reads the same way.
pub fn observed_at() -> f64 {
    github_reads::observed_at()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_request_path_names_the_project_and_the_iid() {
        let at = Where {
            host: "gitlab.com",
            repository: "group/sub/app",
            number: 7,
        };
        assert_eq!(at.path(), "projects/group%2Fsub%2Fapp/merge_requests/7");
        assert_eq!(at.project(), "projects/group%2Fsub%2Fapp");
        assert_eq!(at.origin(), "https://gitlab.com");
    }

    #[test]
    fn a_missing_tool_reads_as_the_drivers_own_requirement() {
        let error = failure("summary", &Failure::new(Kind::Missing, "x"));
        assert_eq!(error["reason"], json!("cli-missing"));
        assert_eq!(error["provider"], json!("gitlab"));
        assert!(
            error["requirement"]
                .as_str()
                .expect("requirement")
                .contains("glab")
        );
    }
}
