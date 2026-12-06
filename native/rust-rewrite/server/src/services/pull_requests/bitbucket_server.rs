//! The Bitbucket Data Center driver.
//!
//! Mirrors `packages/source-control-bitbucket-server/src/server/BitbucketServerPullRequestApi.ts`
//! and `BitbucketServerPullRequestProvider.ts`. Data Center differs from Cloud in three ways this
//! module has to respect everywhere: a repository is named `PROJECT/slug`, every write to a change
//! request carries the `version` the host last reported, and several reads live under plugin roots
//! (`/rest/build-status/1.0`, `/rest/git/1.0`, `/rest/branch-utils/1.0`,
//! `/rest/comment-likes/1.0`) rather than under the REST API root.

use serde_json::{Map, Value, json};

use super::bitbucket_http::{self as http, Credential, SERVER};
use super::bitbucket_json::{self as map, Core, DetailParts, Origin};
use super::convert;
use super::decode::Payload;
use super::projects::Target;
use super::{errors, reads};

/// `MAX_PAGE_SIZE` and `MAX_PAGES` of the original.
const PAGE_SIZE: u64 = 100;
const MAX_PAGES: usize = 10;

/// `CAPABILITIES` of `BitbucketServerPullRequestProvider`.
pub fn capabilities() -> Value {
    json!({
        "diff": true,
        "comment": true,
        "actions": [
            "merge", "ready", "draft", "close", "reopen", "delete-branch", "update-branch",
            "enable-auto-merge", "disable-auto-merge",
        ],
        "mergeMethods": ["merge", "squash", "rebase"],
        "deleteBranch": true,
        "updateMethods": ["rebase"],
        "search": true,
        "reactions": true,
        "mentions": true,
        "viewedFiles": "environment",
        "withheldFileDiff": true,
        "review": {
            "inlineComment": true,
            "rangeComment": true,
            "reply": true,
            "resolve": true,
            "verdicts": ["comment", "approve", "request-changes"],
        },
        "reviewers": { "request": true, "listCandidates": true, "searchCandidates": true },
        "edit": { "changeRequest": true, "comment": true },
    })
}

/// `bitbucketServerViewerPermissions`: a write-only action is withheld from an account that may
/// not write, and auto-merge is only armed where the repository allows it and the merge is not
/// ready to run now.
fn viewer_permissions(can_write: bool, auto_merge_allowed: bool, mergeability: &str) -> Value {
    let mut actions: Vec<&str> = vec!["ready", "draft", "close", "reopen"];
    if can_write {
        actions.insert(0, "merge");
        actions.extend(["update-branch", "delete-branch", "disable-auto-merge"]);
        if auto_merge_allowed && mergeability != "mergeable" {
            actions.push("enable-auto-merge");
        }
    }
    let mut built = Map::new();
    built.insert("actions".to_owned(), json!(actions));
    built.insert("comment".to_owned(), json!(true));
    built.insert("resolve".to_owned(), json!(true));
    built.insert(
        "verdicts".to_owned(),
        json!(["comment", "approve", "request-changes"]),
    );
    built.insert("requestReviewers".to_owned(), json!(can_write));
    if can_write {
        built.insert("updateMethods".to_owned(), json!(["rebase"]));
    }
    built.insert("labels".to_owned(), json!(false));
    Value::Object(built)
}

/// `parseRepositoryName`: Data Center spells a repository `PROJECTKEY/repo-slug`, and a personal
/// project's key starts with a tilde.
fn project_and_slug(target: &Target, operation: &str) -> Result<(String, String), Value> {
    let (project, slug) = target.repository.split_once('/').ok_or_else(|| {
        errors::operation(
            operation,
            "Pass repository as PROJECT/slug, without the host.",
        )
    })?;
    let valid = |value: &str, tilde: bool| {
        !value.is_empty()
            && value.chars().all(|character| {
                character.is_ascii_alphanumeric()
                    || matches!(character, '.' | '_' | '-')
                    || (tilde && character == '~')
            })
    };
    if !valid(project, true) || !valid(slug, false) {
        return Err(errors::operation(
            operation,
            "Pass repository as PROJECT/slug, without the host.",
        ));
    }
    Ok((project.to_owned(), slug.to_owned()))
}

#[derive(Debug)]
struct Repo {
    project: String,
    slug: String,
}

impl Repo {
    fn path(&self) -> String {
        format!("projects/{}/repos/{}", self.project, self.slug)
    }

    fn plugin_path(&self, root: &str) -> String {
        format!("rest/{root}/projects/{}/repos/{}", self.project, self.slug)
    }
}

fn repo(target: &Target, operation: &str) -> Result<Repo, Value> {
    let (project, slug) = project_and_slug(target, operation)?;
    Ok(Repo { project, slug })
}

/// `probeAuth`: Data Center names the signed-in account in a response header.
async fn viewer(credential: &Credential, operation: &str) -> Result<String, Value> {
    let answer = http::get(credential, "projects?limit=1")
        .run(operation)
        .await?;
    if !answer.ok() {
        return Err(http::failure(
            SERVER,
            operation,
            answer.status,
            &answer.body,
        ));
    }
    let account = answer
        .header("x-ausername")
        .map(http::percent_decode)
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| http::unauthenticated(SERVER))?;
    Ok(account)
}

async fn pull_request_raw(
    credential: &Credential,
    repo: &Repo,
    number: u64,
    operation: &str,
) -> Result<Value, Value> {
    http::get(
        credential,
        &format!("{}/pull-requests/{number}", repo.path()),
    )
    .json_body(operation)
    .await
}

fn core_of(
    credential: &Credential,
    repo: &Repo,
    raw: &Value,
    operation: &str,
) -> Result<Core, Value> {
    map::server_core(raw, &credential.url(&repo.path()))
        .ok_or_else(|| errors::not_found(operation, "Bitbucket has no such change request."))
}

/// Every page of a Data Center listing, which pages by offset.
async fn pages(
    credential: &Credential,
    operation: &str,
    path: &str,
) -> Result<(Vec<Value>, bool), Value> {
    let mut collected: Vec<Value> = Vec::new();
    let mut start: Option<u64> = None;
    let separator = if path.contains('?') { '&' } else { '?' };
    for page in 0..MAX_PAGES {
        let url = match start {
            None => format!("{path}{separator}limit={PAGE_SIZE}"),
            Some(start) => format!("{path}{separator}limit={PAGE_SIZE}&start={start}"),
        };
        let body = http::get(credential, &url).json_body(operation).await?;
        let (values, next) = http::server_page(&body);
        collected.extend(values);
        match next {
            None => return Ok((collected, false)),
            Some(_) if page + 1 == MAX_PAGES => return Ok((collected, true)),
            Some(next) => start = Some(next),
        }
    }
    Ok((collected, true))
}

/// The merge check, which says both whether the change request merges and which requirements it
/// has not met.
async fn merge_check(
    credential: &Credential,
    repo: &Repo,
    number: u64,
    operation: &str,
) -> (&'static str, Vec<Value>) {
    let answer = http::get(
        credential,
        &format!("{}/pull-requests/{number}/merge", repo.path()),
    )
    .json_body(operation)
    .await;
    match answer {
        Ok(body) => map::server_merge_check(&body),
        Err(_) => ("unknown", Vec::new()),
    }
}

/// The build statuses reported on one commit, through the build-status plugin root.
async fn checks_of(
    credential: &Credential,
    head: Option<&str>,
    operation: &str,
) -> Result<Vec<Value>, Value> {
    let Some(head) = head.filter(|head| is_sha(head)) else {
        return Ok(Vec::new());
    };
    let answer = http::plugin(
        credential,
        "GET",
        &format!("rest/build-status/1.0/commits/{head}?limit={PAGE_SIZE}"),
    )
    .json_body(operation)
    .await;
    match answer {
        // A host with no build-status plugin reports no checks rather than failing the read.
        Err(_) => Ok(Vec::new()),
        Ok(body) => {
            let (values, _) = http::server_page(&body);
            Ok(map::server_checks(&values))
        }
    }
}

fn is_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `/diff-stats-summary`: the line counts a change request adds up to.
async fn diff_stats(
    credential: &Credential,
    repo: &Repo,
    number: u64,
    operation: &str,
) -> (u64, u64) {
    let answer = http::get(
        credential,
        &format!("{}/pull-requests/{number}/diff-stats-summary", repo.path()),
    )
    .json_body(operation)
    .await;
    match answer {
        Ok(body) => (
            body.get("totalInsertions")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            body.get("totalDeletions")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ),
        Err(_) => (0, 0),
    }
}

/// Whether the credential may write to this repository.
async fn can_write(credential: &Credential, repo: &Repo, operation: &str) -> bool {
    let query = format!(
        "repos?name={}&permission=REPO_WRITE&limit={PAGE_SIZE}",
        http::encode_segment(&repo.slug)
    );
    match http::get(credential, &query).json_body(operation).await {
        Err(_) => false,
        Ok(body) => {
            let (values, _) = http::server_page(&body);
            values.iter().any(|candidate| {
                let project = candidate
                    .get("project")
                    .and_then(|project| project.get("key"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let slug = candidate
                    .get("slug")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                project.eq_ignore_ascii_case(&repo.project) && slug.eq_ignore_ascii_case(&repo.slug)
            })
        }
    }
}

/// `/settings/auto-merge`: whether the repository lets a change request merge once it may.
async fn auto_merge_allowed(credential: &Credential, repo: &Repo, operation: &str) -> bool {
    http::get(credential, &format!("{}/settings/auto-merge", repo.path()))
        .json_body(operation)
        .await
        .ok()
        .and_then(|body| body.get("enabled").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// `/auto-merge`: a 404 means no auto-merge was requested, which is not a failure.
async fn auto_merge_requested(
    credential: &Credential,
    repo: &Repo,
    number: u64,
    operation: &str,
) -> bool {
    let answer = http::get(
        credential,
        &format!("{}/pull-requests/{number}/auto-merge", repo.path()),
    )
    .run(operation)
    .await;
    matches!(answer, Ok(answer) if answer.ok())
}

/// The version a write has to send back, read right before it.
async fn version(
    credential: &Credential,
    repo: &Repo,
    number: u64,
    operation: &str,
) -> Result<i64, Value> {
    let raw = pull_request_raw(credential, repo, number, operation).await?;
    Ok(raw.get("version").and_then(Value::as_i64).unwrap_or(0))
}

/// The slug the host addresses one account by in a path.
async fn user_slug(
    credential: &Credential,
    account: &str,
    operation: &str,
) -> Result<String, Value> {
    let body = http::get(
        credential,
        &format!("users/{}", http::encode_segment(account)),
    )
    .json_body(operation)
    .await?;
    Ok(convert::trimmed(body.get("slug")).unwrap_or_else(|| account.to_owned()))
}

/// `/raw/{path}?at={commit}`: one side of a changed file, as the host stored it.
async fn raw_file(
    credential: &Credential,
    repo: &Repo,
    path: &str,
    at: Option<&str>,
    operation: &str,
) -> Result<Value, Value> {
    let Some(at) = at.filter(|at| is_sha(at)) else {
        return Ok(Value::Null);
    };
    let encoded: Vec<String> = path.split('/').map(http::encode_segment).collect();
    let text = http::get(
        credential,
        &format!("{}/raw/{}?at={at}", repo.path(), encoded.join("/")),
    )
    .plain()
    .text_body(operation)
    .await?;
    Ok(json!(text))
}

fn origin_of<'a>(target: &'a Target, viewer_login: &'a str, root: &'a str) -> Origin<'a> {
    Origin {
        provider: SERVER,
        project_id: &target.project.id,
        project_title: &target.project.title,
        workspace_root: root,
        host: &target.host,
        repository: &target.repository,
        viewer: viewer_login,
        observed_at: reads::observed_at(),
    }
}

fn comment_id(fields: &Payload<'_>, key: &str, operation: &str) -> Result<String, Value> {
    let raw = fields
        .trimmed(key)
        .map_err(|detail| errors::invalid_payload(operation, detail))?;
    if raw.is_empty() || raw.len() > 15 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(errors::invalid_payload(
            operation,
            fields.invalid(key, "a Bitbucket Data Center comment id"),
        ));
    }
    Ok(raw)
}

/// Every method of this family, answered for Bitbucket Data Center.
pub async fn one(
    tag: &str,
    fields: &Payload<'_>,
    target: &Target,
    credential: &Credential,
) -> Result<Value, Value> {
    let operation = super::short_operation(tag);
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let repo = repo(target, operation)?;
    let number = target.number;
    let root = target.project.root.to_string_lossy().into_owned();
    match tag {
        "pullRequests.routing" => {
            let account = viewer(credential, operation).await?;
            Ok(json!({
                "accountId": account,
                "host": credential.host,
                "provider": SERVER,
                "viewer": account,
                "projectTitle": target.project.title,
                "workspaceRoot": root,
            }))
        }
        "pullRequests.preview" => {
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let core = core_of(credential, &repo, &raw, operation)?;
            Ok(map::preview(
                &core,
                &target.project.id,
                &target.repository,
                reads::observed_at(),
            ))
        }
        "pullRequests.summary" => {
            let account = viewer(credential, operation).await?;
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let core = core_of(credential, &repo, &raw, operation)?;
            let (mergeability, vetoes) = merge_check(credential, &repo, number, operation).await;
            let mut checks = checks_of(credential, core.head_sha.as_deref(), operation).await?;
            checks.extend(vetoes);
            let (additions, deletions) = diff_stats(credential, &repo, number, operation).await;
            let (changed, _) = pages(
                credential,
                operation,
                &format!("{}/pull-requests/{number}/changes", repo.path()),
            )
            .await?;
            let origin = origin_of(target, &account, &root);
            Ok(map::summary(
                &core,
                &origin,
                mergeability,
                map::checks_state(&checks),
                additions,
                deletions,
                map::server_changes(&changed).len() as u64,
            ))
        }
        "pullRequests.detail" => {
            let account = viewer(credential, operation).await?;
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let core = core_of(credential, &repo, &raw, operation)?;
            let (mergeability, vetoes) = merge_check(credential, &repo, number, operation).await;
            let mut checks = checks_of(credential, core.head_sha.as_deref(), operation).await?;
            checks.extend(vetoes);
            let (additions, deletions) = diff_stats(credential, &repo, number, operation).await;
            let (changed, _) = pages(
                credential,
                operation,
                &format!("{}/pull-requests/{number}/changes", repo.path()),
            )
            .await?;
            let writable = can_write(credential, &repo, operation).await;
            let allowed = auto_merge_allowed(credential, &repo, operation).await;
            let origin = origin_of(target, &account, &root);
            Ok(map::detail(
                &core,
                &origin,
                DetailParts {
                    capabilities: capabilities(),
                    viewer_permissions: viewer_permissions(writable, allowed, mergeability),
                    mergeability,
                    additions,
                    deletions,
                    changed_files: map::server_changes(&changed).len() as u64,
                    checks,
                    merge_capabilities: json!({
                        "merge": true,
                        "squash": true,
                        "rebase": true,
                    }),
                    auto_merge_enabled: Some(
                        allowed && auto_merge_requested(credential, &repo, number, operation).await,
                    ),
                    base_comparison: None,
                },
            ))
        }
        "pullRequests.checks" => {
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let core = core_of(credential, &repo, &raw, operation)?;
            let (_, vetoes) = merge_check(credential, &repo, number, operation).await;
            let mut checks = checks_of(credential, core.head_sha.as_deref(), operation).await?;
            checks.extend(vetoes);
            Ok(map::checks_result(core.state, checks, reads::observed_at()))
        }
        "pullRequests.activity" => {
            let account = viewer(credential, operation).await?;
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let core = core_of(credential, &repo, &raw, operation)?;
            let (rows, truncated) = pages(
                credential,
                operation,
                &format!("{}/pull-requests/{number}/activities", repo.path()),
            )
            .await?;
            let (commit_rows, _) = pages(
                credential,
                operation,
                &format!("{}/pull-requests/{number}/commits", repo.path()),
            )
            .await?;
            let activity = map::server_activity(&rows, &account, &core.url);
            let mut comments = activity.comments;
            comments.extend(activity.reviews);
            comments.sort_by(|left, right| {
                let at = |value: &Value| {
                    value
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned()
                };
                at(left).cmp(&at(right))
            });
            Ok(json!({
                "author": core.author,
                "reviewers": core.reviewers,
                "commentCount": comments.len(),
                "comments": comments,
                "commentsTruncated": truncated,
                "reviewThreadsTruncated": truncated,
                // A thread on the change request as a whole is reported apart, because the
                // contract's review threads each name a file.
                "reviewThreads": activity.review_threads,
                "overviewThreads": activity.overview_threads,
                "commits": map::server_commits(&commit_rows),
            }))
        }
        "pullRequests.changeBreakdown" => {
            let patch = http::get(
                credential,
                &format!("{}/pull-requests/{number}.diff", repo.path()),
            )
            .plain()
            .text_body(operation)
            .await?;
            let files = map::patch_file_stats(&map::normalize_unified_diff(&patch));
            Ok(convert::change_breakdown(&files))
        }
        "pullRequests.reviewerCandidates" => {
            let query = fields.optional_trimmed_max("query", 100).map_err(invalid)?;
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let requested: Vec<String> = raw
                .get("reviewers")
                .and_then(Value::as_array)
                .map(|people| {
                    people
                        .iter()
                        .filter_map(|person| {
                            convert::trimmed(person.get("user").and_then(|user| user.get("name")))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut path = format!(
                "users?permission.1=REPO_READ&permission.1.projectKey={}&permission.1.repositorySlug={}",
                http::encode_query(&repo.project),
                http::encode_query(&repo.slug),
            );
            if let Some(query) = query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                path.push_str(&format!("&filter={}", http::encode_query(query)));
            }
            let (values, truncated) = pages(credential, operation, &path).await?;
            let mut candidates: Vec<Value> = Vec::new();
            for user in &values {
                let Some(candidate) = map::server_user_candidate(user) else {
                    continue;
                };
                let login = candidate
                    .get("login")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if candidates
                    .iter()
                    .any(|seen| seen.get("login").and_then(Value::as_str) == Some(login.as_str()))
                {
                    continue;
                }
                let mut entry = candidate.as_object().cloned().unwrap_or_default();
                entry.insert(
                    "isRequested".to_owned(),
                    json!(requested.iter().any(|name| name == &login)),
                );
                candidates.push(Value::Object(entry));
            }
            Ok(json!({ "candidates": candidates, "truncated": truncated }))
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
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let head =
                convert::trimmed(raw.get("fromRef").and_then(|from| from.get("latestCommit")));
            let base = convert::trimmed(raw.get("toRef").and_then(|to| to.get("latestCommit")));
            let old_contents = if change_type == "new" {
                Value::Null
            } else {
                raw_file(credential, &repo, &old_path, base.as_deref(), operation).await?
            };
            let new_contents = if change_type == "deleted" {
                Value::Null
            } else {
                raw_file(credential, &repo, &new_path, head.as_deref(), operation).await?
            };
            Ok(json!({ "oldContents": old_contents, "newContents": new_contents }))
        }
        "pullRequests.filesViewed" => Ok(json!({ "files": [], "truncated": false })),
        "pullRequests.setFilesViewed" => Err(errors::operation(
            operation,
            "Bitbucket Data Center does not record which files a reviewer has read.",
        )),
        "pullRequests.labelCandidates" => Ok(json!({ "candidates": [], "truncated": false })),
        "pullRequests.setLabels" => Err(errors::operation(
            operation,
            "Bitbucket Data Center does not support labels.",
        )),
        // A Data Center thread is answered whole with the activity, so nothing is left to page.
        "pullRequests.threadComments" => Ok(json!({
            "comments": [],
            "nextCursor": Value::Null,
            "hiddenCount": 0,
        })),
        "pullRequests.stack" => Ok(Value::Null),
        "pullRequests.reviewGuide" => {
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            Ok(json!({
                "guide": Value::Null,
                "run": Value::Null,
                "currentHeadSha": convert::trimmed(
                    raw.get("fromRef").and_then(|from| from.get("latestCommit")),
                )
                .map_or(Value::Null, Value::String),
            }))
        }
        "pullRequests.setReaction" => {
            let subject = fields.optional_trimmed("subjectId").map_err(invalid)?;
            let content = fields
                .required_literal(
                    "content",
                    &[
                        "thumbs-up",
                        "thumbs-down",
                        "laugh",
                        "hooray",
                        "confused",
                        "heart",
                        "rocket",
                        "eyes",
                    ],
                )
                .map_err(invalid)?;
            let reacted = fields.required_flag("reacted").map_err(invalid)?;
            let Some(subject) = subject.filter(|id| {
                !id.is_empty() && id.len() <= 15 && id.bytes().all(|byte| byte.is_ascii_digit())
            }) else {
                return Err(errors::operation(
                    operation,
                    "Bitbucket Data Center only takes a reaction on a comment.",
                ));
            };
            let emoticon = map::server_emoticon(content).ok_or_else(|| {
                invalid(fields.invalid("content", "a reaction Bitbucket Data Center knows"))
            })?;
            http::plugin(
                credential,
                if reacted { "PUT" } else { "DELETE" },
                &format!(
                    "{}/pull-requests/{number}/comments/{subject}/reactions/{emoticon}",
                    repo.plugin_path("comment-likes/1.0")
                ),
            )
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.comment" => {
            let body = fields.comment_body("body").map_err(invalid)?;
            http::send(
                credential,
                "POST",
                &format!("{}/pull-requests/{number}/comments", repo.path()),
            )
            .json(&json!({ "text": body }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.updateComment" => {
            let id = comment_id(fields, "commentId", operation)?;
            let body = fields.comment_body("body").map_err(invalid)?;
            let existing = http::get(
                credential,
                &format!("{}/pull-requests/{number}/comments/{id}", repo.path()),
            )
            .json_body(operation)
            .await?;
            http::send(
                credential,
                "PUT",
                &format!("{}/pull-requests/{number}/comments/{id}", repo.path()),
            )
            .json(&json!({
                "version": existing.get("version").and_then(Value::as_i64).unwrap_or(0),
                "text": body,
            }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.replyToThread" => {
            let thread = comment_id(fields, "threadId", operation)?;
            let body = fields.comment_body("body").map_err(invalid)?;
            http::send(
                credential,
                "POST",
                &format!("{}/pull-requests/{number}/comments", repo.path()),
            )
            .json(&json!({ "text": body, "parent": { "id": thread.parse::<u64>().unwrap_or(0) } }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.setThreadResolution" => {
            let thread = comment_id(fields, "threadId", operation)?;
            let resolved = fields.required_flag("resolved").map_err(invalid)?;
            let existing = http::get(
                credential,
                &format!("{}/pull-requests/{number}/comments/{thread}", repo.path()),
            )
            .json_body(operation)
            .await?;
            let version = existing.get("version").and_then(Value::as_i64).unwrap_or(0);
            let blocker = convert::trimmed(existing.get("severity"))
                .map(|severity| severity.to_uppercase())
                .as_deref()
                == Some("BLOCKER");
            let change = if blocker {
                json!({
                    "version": version,
                    "state": if resolved { "RESOLVED" } else { "OPEN" },
                })
            } else {
                json!({ "version": version, "threadResolved": resolved })
            };
            http::send(
                credential,
                "PUT",
                &format!("{}/pull-requests/{number}/comments/{thread}", repo.path()),
            )
            .json(&change)
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.submitReview" => {
            let verdict = fields
                .required_literal("verdict", &["comment", "approve", "request-changes"])
                .map_err(invalid)?;
            let body = fields.required_body("body", 65_536).map_err(invalid)?;
            let drafts = fields.items("comments", 0, 200).map_err(invalid)?;
            for draft in &drafts {
                let path = draft.trimmed("path").map_err(invalid)?;
                let draft_body = draft.comment_body("body").map_err(invalid)?;
                let position = draft.object("position").map_err(invalid)?;
                let mut anchor = Map::new();
                anchor.insert("path".to_owned(), json!(path));
                anchor.insert("diffType".to_owned(), json!("EFFECTIVE"));
                if let Some(position) = position {
                    let new_line = position.integer("newLine", 1, u64::MAX).map_err(invalid)?;
                    let old_line = position.integer("oldLine", 1, u64::MAX).map_err(invalid)?;
                    match (new_line, old_line) {
                        (Some(line), _) => {
                            anchor.insert("line".to_owned(), json!(line));
                            anchor.insert("lineType".to_owned(), json!("ADDED"));
                            anchor.insert("fileType".to_owned(), json!("TO"));
                        }
                        (None, Some(line)) => {
                            anchor.insert("line".to_owned(), json!(line));
                            anchor.insert("lineType".to_owned(), json!("REMOVED"));
                            anchor.insert("fileType".to_owned(), json!("FROM"));
                        }
                        (None, None) => {}
                    }
                }
                http::send(
                    credential,
                    "POST",
                    &format!("{}/pull-requests/{number}/comments", repo.path()),
                )
                .json(&json!({ "text": draft_body, "anchor": Value::Object(anchor) }))
                .json_body(operation)
                .await?;
            }
            if !body.trim().is_empty() {
                http::send(
                    credential,
                    "POST",
                    &format!("{}/pull-requests/{number}/comments", repo.path()),
                )
                .json(&json!({ "text": body }))
                .json_body(operation)
                .await?;
            }
            if verdict != "comment" {
                let account = viewer(credential, operation).await?;
                let slug = user_slug(credential, &account, operation).await?;
                http::send(
                    credential,
                    "PUT",
                    &format!(
                        "{}/pull-requests/{number}/participants/{}",
                        repo.path(),
                        http::encode_segment(&slug)
                    ),
                )
                .json(&json!({
                    "status": if verdict == "approve" { "APPROVED" } else { "NEEDS_WORK" },
                }))
                .json_body(operation)
                .await?;
            }
            Ok(Value::Null)
        }
        "pullRequests.update" => {
            let title = fields
                .optional_trimmed_max("title", 1024)
                .map_err(invalid)?;
            let body = fields.plain_string("body").map_err(invalid)?;
            let base = fields.optional_trimmed("baseBranch").map_err(invalid)?;
            let mut change = Map::new();
            change.insert(
                "version".to_owned(),
                json!(version(credential, &repo, number, operation).await?),
            );
            if let Some(title) = title {
                change.insert("title".to_owned(), json!(title));
            }
            if let Some(body) = body {
                change.insert("description".to_owned(), json!(body));
            }
            if let Some(base) = base {
                change.insert(
                    "toRef".to_owned(),
                    json!({ "id": format!("refs/heads/{base}") }),
                );
            }
            if change.len() == 1 {
                return Ok(Value::Null);
            }
            http::send(
                credential,
                "PUT",
                &format!("{}/pull-requests/{number}", repo.path()),
            )
            .json(&Value::Object(change))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.requestReviewers" => {
            let reviewers = fields.items("reviewers", 1, 100).map_err(invalid)?;
            let requested = fields.required_flag("requested").map_err(invalid)?;
            let mut named: Vec<String> = Vec::new();
            for reviewer in &reviewers {
                named.push(reviewer.trimmed("id").map_err(invalid)?);
            }
            let raw = pull_request_raw(credential, &repo, number, operation).await?;
            let mut logins: Vec<String> = raw
                .get("reviewers")
                .and_then(Value::as_array)
                .map(|people| {
                    people
                        .iter()
                        .filter_map(|person| {
                            convert::trimmed(person.get("user").and_then(|user| user.get("name")))
                        })
                        .collect()
                })
                .unwrap_or_default();
            for login in &named {
                if requested {
                    if !logins.iter().any(|kept| kept.eq_ignore_ascii_case(login)) {
                        logins.push(login.clone());
                    }
                } else {
                    logins.retain(|kept| !kept.eq_ignore_ascii_case(login));
                }
            }
            let people: Vec<Value> = logins
                .iter()
                .map(|login| json!({ "user": { "name": login } }))
                .collect();
            http::send(
                credential,
                "PUT",
                &format!("{}/pull-requests/{number}", repo.path()),
            )
            .json(&json!({
                "version": raw.get("version").and_then(Value::as_i64).unwrap_or(0),
                "reviewers": people,
            }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.runAction" => run_action(fields, target, credential, &repo, operation).await,
        _ => Err(errors::operation(
            operation,
            "Bitbucket Data Center does not support this operation.",
        )),
    }
}

/// `runPullRequestAction` for Data Center: the nine actions its capabilities name.
async fn run_action(
    fields: &Payload<'_>,
    target: &Target,
    credential: &Credential,
    repo: &Repo,
    operation: &str,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let number = target.number;
    let action = fields
        .required_literal(
            "action",
            &[
                "merge",
                "ready",
                "draft",
                "close",
                "reopen",
                "delete-branch",
                "update-branch",
                "enable-auto-merge",
                "disable-auto-merge",
                "revert",
                "approve-workflows",
            ],
        )
        .map_err(invalid)?;
    let merge_method = fields
        .literal("mergeMethod", &["merge", "squash", "rebase"])
        .map_err(invalid)?
        .unwrap_or("merge");
    let with_summary = fields.get("replyWithSummary") == Some(&json!(true));
    let raw = pull_request_raw(credential, repo, number, operation).await?;
    let at = raw.get("version").and_then(Value::as_i64).unwrap_or(0);
    let strategy = match merge_method {
        "squash" => "squash",
        "rebase" => "rebase-no-ff",
        _ => "no-ff",
    };
    match action {
        "merge" | "enable-auto-merge" => {
            let mut body = json!({ "version": at, "strategyId": strategy });
            if action == "enable-auto-merge" {
                body["autoMerge"] = json!(true);
            }
            http::send(
                credential,
                "POST",
                &format!("{}/pull-requests/{number}/merge?version={at}", repo.path()),
            )
            .json(&body)
            .json_body(operation)
            .await?;
        }
        "disable-auto-merge" => {
            http::send(
                credential,
                "DELETE",
                &format!("{}/pull-requests/{number}/auto-merge", repo.path()),
            )
            .json_body(operation)
            .await?;
        }
        "close" => {
            http::send(
                credential,
                "POST",
                &format!(
                    "{}/pull-requests/{number}/decline?version={at}",
                    repo.path()
                ),
            )
            .json(&json!({ "version": at }))
            .json_body(operation)
            .await?;
        }
        "reopen" => {
            http::send(
                credential,
                "POST",
                &format!("{}/pull-requests/{number}/reopen?version={at}", repo.path()),
            )
            .json(&json!({ "version": at }))
            .json_body(operation)
            .await?;
        }
        "ready" | "draft" => {
            http::send(
                credential,
                "PUT",
                &format!("{}/pull-requests/{number}", repo.path()),
            )
            .json(&json!({ "version": at, "draft": action == "draft" }))
            .json_body(operation)
            .await?;
        }
        "update-branch" => {
            http::plugin(
                credential,
                "POST",
                &format!(
                    "{}/pull-requests/{number}/rebase",
                    repo.plugin_path("git/1.0")
                ),
            )
            .json(&json!({ "version": at }))
            .json_body(operation)
            .await?;
        }
        "delete-branch" => {
            let branch =
                convert::trimmed(raw.get("fromRef").and_then(|from| from.get("displayId")))
                    .ok_or_else(|| {
                        errors::operation(operation, "Bitbucket named no branch to delete.")
                    })?;
            let head =
                convert::trimmed(raw.get("fromRef").and_then(|from| from.get("latestCommit")));
            http::plugin(
                credential,
                "DELETE",
                &format!("{}/branches", repo.plugin_path("branch-utils/1.0")),
            )
            .json(&json!({
                "name": format!("refs/heads/{branch}"),
                "endPoint": head.map_or(Value::Null, Value::String),
                "dryRun": false,
            }))
            .json_body(operation)
            .await?;
        }
        other => {
            return Err(errors::operation(
                operation,
                format!("Bitbucket Data Center does not support the {other} action."),
            ));
        }
    }
    if !with_summary {
        return Ok(Value::Null);
    }
    let after = pull_request_raw(credential, repo, number, operation).await?;
    let core = core_of(credential, repo, &after, operation)?;
    Ok(map::action_summary(
        &core,
        SERVER,
        &target.project.id,
        &target.repository,
        reads::observed_at(),
    ))
}

/// The account the credential signs in as, for the listing's own viewer map.
pub async fn viewer_login(credential: &Credential) -> Result<String, Value> {
    viewer(credential, "listChangeRequestsAcross").await
}

/// `pullRequests.listStats`: the line counts of one change request.
pub async fn stats(credential: &Credential, target: &Target) -> Option<(u64, u64)> {
    let repo = repo(target, "listStats").ok()?;
    Some(diff_stats(credential, &repo, target.number, "listStats").await)
}

/// `POST /rest/build-status/1.0/commits/stats`: the rollup state of each head in one read. A
/// commit no build reported on is left out of the answer, so it maps to none here as well.
async fn build_rollups(
    credential: &Credential,
    heads: &[String],
    operation: &str,
) -> std::collections::HashMap<String, Option<&'static str>> {
    let mut rollups = std::collections::HashMap::new();
    if heads.is_empty() {
        return rollups;
    }
    let answer = http::plugin(credential, "POST", "rest/build-status/1.0/commits/stats")
        .json(&json!(heads))
        .json_body(operation)
        .await;
    let Ok(body) = answer else { return rollups };
    for (commit, counts) in body.as_object().into_iter().flatten() {
        rollups.insert(commit.to_lowercase(), map::server_build_stats_state(counts));
    }
    rollups
}

/// One host's rows for the listing.
pub async fn list_rows(
    credential: &Credential,
    target: &Target,
    state: &str,
    viewer_login: &str,
    limit: u64,
) -> Result<(Vec<Value>, bool), Value> {
    let operation = "listChangeRequestsAcross";
    let repo = repo(target, operation)?;
    let host_state = match state {
        "closed" => "DECLINED",
        "merged" => "MERGED",
        "all" => "ALL",
        _ => "OPEN",
    };
    let (values, truncated) = pages(
        credential,
        operation,
        &format!(
            "{}/pull-requests?state={host_state}&order=NEWEST",
            repo.path()
        ),
    )
    .await?;
    let origin = Origin {
        provider: SERVER,
        project_id: &target.project.id,
        project_title: &target.project.title,
        workspace_root: "",
        host: &target.host,
        repository: &target.repository,
        viewer: viewer_login,
        observed_at: reads::observed_at(),
    };
    let attachments = credential.url(&repo.path());
    let cores: Vec<Core> = values
        .iter()
        .take(limit as usize)
        .filter_map(|row| map::server_core(row, &attachments))
        .collect();
    let heads: Vec<String> = cores
        .iter()
        .filter_map(|core| core.head_sha.clone())
        .filter(|head| is_sha(head))
        .collect();
    let rollups = build_rollups(credential, &heads, operation).await;
    let rows = cores
        .iter()
        .map(|core| {
            let checks = core
                .head_sha
                .as_deref()
                .and_then(|head| rollups.get(&head.to_lowercase()).copied())
                .flatten();
            map::list_entry(core, &origin, "unknown", checks, 0, 0)
        })
        .collect();
    Ok((rows, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(repository: &str) -> Target {
        Target {
            project: crate::services::pull_requests::projects::Project {
                id: "p1".to_owned(),
                title: "T".to_owned(),
                root: std::path::PathBuf::from("/tmp"),
                host: "bb.example.com".to_owned(),
                repository: repository.to_owned(),
                provider: SERVER.to_owned(),
            },
            host: "bb.example.com".to_owned(),
            repository: repository.to_owned(),
            number: 2,
        }
    }

    #[test]
    fn a_repository_is_spelled_project_and_slug() {
        let one = repo(&target("proj/app"), "detail").expect("a repository");
        assert_eq!(one.path(), "projects/proj/repos/app");
        assert_eq!(
            one.plugin_path("git/1.0"),
            "rest/git/1.0/projects/proj/repos/app"
        );
        let personal = repo(&target("~ada/app"), "detail").expect("a personal repository");
        assert_eq!(personal.path(), "projects/~ada/repos/app");
        let error = repo(&target("one-part"), "detail").expect_err("a refusal");
        assert_eq!(error["_tag"], json!("PullRequestOperationError"));
        assert!(repo(&target("proj/app?x"), "detail").is_err());
    }

    #[test]
    fn auto_merge_is_only_offered_where_the_repository_allows_it() {
        let armed = viewer_permissions(true, true, "unknown");
        let actions = armed["actions"].as_array().expect("actions").clone();
        assert!(actions.contains(&json!("enable-auto-merge")));
        assert!(actions.contains(&json!("merge")));
        assert_eq!(armed["updateMethods"], json!(["rebase"]));
        let ready_to_merge = viewer_permissions(true, true, "mergeable");
        assert!(
            !ready_to_merge["actions"]
                .as_array()
                .expect("actions")
                .contains(&json!("enable-auto-merge"))
        );
        let read_only = viewer_permissions(false, true, "unknown");
        assert_eq!(
            read_only["actions"],
            json!(["ready", "draft", "close", "reopen"])
        );
        assert_eq!(read_only["updateMethods"], Value::Null);
    }

    #[test]
    fn only_a_commit_sha_is_asked_for_build_statuses() {
        assert!(is_sha("deadbeef"));
        assert!(!is_sha("../etc"));
        assert!(!is_sha("abc"));
    }
}
