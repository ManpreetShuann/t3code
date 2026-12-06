//! The Bitbucket Cloud driver, and the one place this family chooses a Bitbucket driver at all.
//!
//! Mirrors `packages/source-control-bitbucket/src/server/BitbucketPullRequestApi.ts` and
//! `BitbucketPullRequestProvider.ts`: every read goes to Bitbucket Cloud's REST v2 API with the
//! credential `bitbucket_http` resolved, and every method the original implements for this
//! provider is answered here. What that provider implements nothing for — reactions, labels,
//! host-stored viewed files, stacks — answers exactly as it does rather than pretending.

use serde_json::{Value, json};

use super::bitbucket_http::{self as http, CLOUD, Credential, SERVER};
use super::bitbucket_json::{self as map, Core, DetailParts, Origin};
use super::convert;
use super::decode::{Payload, Reference};
use super::state::Refreshes;
use super::{bitbucket_server, errors, projects, reads};
use projects::Target;

/// `MAX_PAGE_SIZE` and `MAX_LIST_PAGES` of the original.
pub const PAGE_SIZE: u64 = 50;
pub const MAX_PAGES: usize = 10;

/// Which Bitbucket driver serves this project, if either. `None` leaves the reference to the
/// GitHub path, so a project on any other host answers exactly as it did before.
pub async fn route(
    state_dir: &std::path::Path,
    refreshes: &Refreshes,
    tag: &str,
    fields: &Payload<'_>,
    reference: &Reference,
) -> Option<Result<Value, Value>> {
    let target = projects::require(state_dir, reference).ok()?;
    let provider = match target.project.provider.as_str() {
        CLOUD => CLOUD,
        SERVER => SERVER,
        _ => return None,
    };
    let credential = match http::credential(state_dir, provider, &target.host) {
        Ok(credential) => credential,
        Err(error) => return Some(Err(error)),
    };
    // The two methods whose answer is the same on every host this port drives.
    match tag {
        "pullRequests.linkedThreads" => {
            refreshes.notify_linked_threads();
            return Some(Ok(json!({ "threads": [] })));
        }
        "pullRequests.generateReviewGuide" => {
            return Some(Err(errors::operation(
                "reviewGuide",
                "Writing a review guide needs a text generation model, which is not available on this server.",
            )));
        }
        _ => {}
    }
    Some(if provider == SERVER {
        bitbucket_server::one(tag, fields, &target, &credential).await
    } else {
        one(tag, fields, &target, &credential).await
    })
}

/// `CAPABILITIES` of `BitbucketPullRequestProvider`.
pub fn capabilities() -> Value {
    json!({
        "diff": true,
        "comment": true,
        "actions": ["merge", "close"],
        "mergeMethods": ["merge", "squash", "rebase"],
        "search": true,
        "reactions": false,
        "mentions": false,
        "referenceSigils": [],
        "viewedFiles": "environment",
        "review": {
            "inlineComment": true,
            "reply": true,
            "resolve": true,
            "verdicts": ["comment", "approve", "request-changes"],
        },
        "reviewers": { "request": true, "listCandidates": true, "searchCandidates": true },
        "edit": { "changeRequest": true, "comment": true },
    })
}

/// `bitbucketViewerPermissions`: the merge control is only offered to an account that may write.
fn viewer_permissions(can_write: bool) -> Value {
    let mut actions: Vec<&str> = vec!["close"];
    if can_write {
        actions.insert(0, "merge");
    }
    json!({
        "actions": actions,
        "comment": true,
        "resolve": true,
        "verdicts": ["comment", "approve", "request-changes"],
        "requestReviewers": can_write,
        "labels": false,
    })
}

/// `repositoryPath`: `repositories/{workspace}/{slug}`.
fn repo_path(target: &Target) -> String {
    format!("repositories/{}", target.repository.trim_matches('/'))
}

fn workspace(target: &Target) -> String {
    target
        .repository
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// `probeAuth`: who the credential signs in as. The original falls back to what the credential
/// itself says when the host answers nothing useful.
async fn viewer(credential: &Credential, operation: &str) -> Result<(String, String), Value> {
    let body = http::get(credential, "user").json_body(operation).await?;
    let login = convert::trimmed(body.get("nickname"))
        .or_else(|| convert::trimmed(body.get("display_name")))
        .or_else(|| convert::trimmed(body.get("username")))
        .ok_or_else(|| http::unauthenticated(CLOUD))?;
    let account = convert::trimmed(body.get("account_id"))
        .or_else(|| convert::trimmed(body.get("uuid")))
        .unwrap_or_else(|| login.clone());
    Ok((account, login))
}

/// One change request, with `closed_on` asked for as the original asks for it.
async fn pull_request_raw(
    credential: &Credential,
    target: &Target,
    operation: &str,
) -> Result<Value, Value> {
    http::get(
        credential,
        &format!(
            "{}/pullrequests/{}?fields=%2Bclosed_on",
            repo_path(target),
            target.number
        ),
    )
    .json_body(operation)
    .await
}

fn core_of(raw: &Value, operation: &str) -> Result<Core, Value> {
    map::cloud_core(raw)
        .ok_or_else(|| errors::not_found(operation, "Bitbucket has no such change request."))
}

async fn pull_request(
    credential: &Credential,
    target: &Target,
    operation: &str,
) -> Result<Core, Value> {
    core_of(
        &pull_request_raw(credential, target, operation).await?,
        operation,
    )
}

/// `/conflicts`: an empty page means the change request merges.
async fn mergeability(credential: &Credential, target: &Target, operation: &str) -> &'static str {
    let answer = http::get(
        credential,
        &format!(
            "{}/pullrequests/{}/conflicts",
            repo_path(target),
            target.number
        ),
    )
    .json_body(operation)
    .await;
    match answer {
        Ok(body) => {
            let (values, _) = http::cloud_page(&body);
            if values.is_empty() {
                "mergeable"
            } else {
                "conflicting"
            }
        }
        Err(_) => "unknown",
    }
}

/// Every page of one paged read, up to the original's page limit.
async fn pages(
    credential: &Credential,
    operation: &str,
    first: String,
) -> Result<(Vec<Value>, bool), Value> {
    let mut collected: Vec<Value> = Vec::new();
    let mut url = credential.url(&first);
    for page in 0..MAX_PAGES {
        let body = http::absolute(credential, &url)
            .json_body(operation)
            .await?;
        let (values, next) = http::cloud_page(&body);
        collected.extend(values);
        match next {
            None => return Ok((collected, false)),
            Some(_) if page + 1 == MAX_PAGES => return Ok((collected, true)),
            Some(next) => url = next,
        }
    }
    Ok((collected, true))
}

async fn checks_of(
    credential: &Credential,
    target: &Target,
    operation: &str,
) -> Result<Vec<Value>, Value> {
    let (values, _) = pages(
        credential,
        operation,
        format!(
            "{}/pullrequests/{}/statuses?pagelen={PAGE_SIZE}",
            repo_path(target),
            target.number
        ),
    )
    .await?;
    Ok(map::cloud_checks(&values))
}

async fn diffstat(
    credential: &Credential,
    target: &Target,
    operation: &str,
) -> Result<Vec<(String, u64, u64)>, Value> {
    let (values, _) = pages(
        credential,
        operation,
        format!(
            "{}/pullrequests/{}/diffstat?pagelen={PAGE_SIZE}",
            repo_path(target),
            target.number
        ),
    )
    .await?;
    Ok(map::cloud_diffstat(&values))
}

fn totals(files: &[(String, u64, u64)]) -> (u64, u64, u64) {
    let additions = files.iter().map(|file| file.1).sum();
    let deletions = files.iter().map(|file| file.2).sum();
    (additions, deletions, files.len() as u64)
}

/// Whether the credential may write to this repository, which decides the merge control.
async fn can_write(credential: &Credential, target: &Target, operation: &str) -> bool {
    let query = format!(
        "user/permissions/repositories?q=repository.full_name%3D%22{}%22",
        http::encode_query(&target.repository)
    );
    match http::get(credential, &query).json_body(operation).await {
        Ok(body) => map::cloud_can_write(&body),
        Err(_) => false,
    }
}

fn origin_of<'a>(target: &'a Target, viewer_login: &'a str, root: &'a str) -> Origin<'a> {
    Origin {
        provider: CLOUD,
        project_id: &target.project.id,
        project_title: &target.project.title,
        workspace_root: root,
        host: &target.host,
        repository: &target.repository,
        viewer: viewer_login,
        observed_at: reads::observed_at(),
    }
}

/// Every method of this family, answered for Bitbucket Cloud.
pub async fn one(
    tag: &str,
    fields: &Payload<'_>,
    target: &Target,
    credential: &Credential,
) -> Result<Value, Value> {
    let operation = super::short_operation(tag);
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let root = target.project.root.to_string_lossy().into_owned();
    match tag {
        "pullRequests.routing" => {
            let (account, login) = viewer(credential, operation).await?;
            Ok(json!({
                "accountId": account,
                "host": target.host,
                "provider": CLOUD,
                "viewer": login,
                "projectTitle": target.project.title,
                "workspaceRoot": root,
            }))
        }
        "pullRequests.preview" => {
            let core = pull_request(credential, target, operation).await?;
            Ok(map::preview(
                &core,
                &target.project.id,
                &target.repository,
                reads::observed_at(),
            ))
        }
        "pullRequests.summary" => {
            let (_, login) = viewer(credential, operation).await?;
            let core = pull_request(credential, target, operation).await?;
            let files = diffstat(credential, target, operation).await?;
            let (additions, deletions, changed) = totals(&files);
            let checks = checks_of(credential, target, operation).await?;
            let origin = origin_of(target, &login, &root);
            Ok(map::summary(
                &core,
                &origin,
                mergeability(credential, target, operation).await,
                map::checks_state(&checks),
                additions,
                deletions,
                changed,
            ))
        }
        "pullRequests.detail" => {
            let (_, login) = viewer(credential, operation).await?;
            let core = pull_request(credential, target, operation).await?;
            let files = diffstat(credential, target, operation).await?;
            let (additions, deletions, changed) = totals(&files);
            let checks = checks_of(credential, target, operation).await?;
            let writable = can_write(credential, target, operation).await;
            let origin = origin_of(target, &login, &root);
            Ok(map::detail(
                &core,
                &origin,
                DetailParts {
                    capabilities: capabilities(),
                    viewer_permissions: viewer_permissions(writable),
                    mergeability: mergeability(credential, target, operation).await,
                    additions,
                    deletions,
                    changed_files: changed,
                    checks,
                    merge_capabilities: json!({
                        "merge": true,
                        "squash": true,
                        "rebase": true,
                    }),
                    auto_merge_enabled: None,
                    base_comparison: None,
                },
            ))
        }
        "pullRequests.checks" => {
            let core = pull_request(credential, target, operation).await?;
            let checks = checks_of(credential, target, operation).await?;
            Ok(map::checks_result(core.state, checks, reads::observed_at()))
        }
        "pullRequests.activity" => {
            let raw = pull_request_raw(credential, target, operation).await?;
            let core = core_of(&raw, operation)?;
            let (comment_values, truncated) = pages(
                credential,
                operation,
                format!(
                    "{}/pullrequests/{}/comments?pagelen={PAGE_SIZE}",
                    repo_path(target),
                    target.number
                ),
            )
            .await?;
            let (commit_values, _) = pages(
                credential,
                operation,
                format!(
                    "{}/pullrequests/{}/commits?pagelen={PAGE_SIZE}",
                    repo_path(target),
                    target.number
                ),
            )
            .await?;
            let mut comments = map::cloud_comments(&comment_values);
            comments.extend(map::cloud_reviews(&raw, core.number));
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
                "reviewThreads": map::cloud_threads(&comment_values),
                "commits": map::cloud_commits(&commit_values),
            }))
        }
        "pullRequests.changeBreakdown" => {
            let files = diffstat(credential, target, operation).await?;
            Ok(convert::change_breakdown(&files))
        }
        "pullRequests.reviewerCandidates" => {
            let query = fields.optional_trimmed_max("query", 100).map_err(invalid)?;
            let core = pull_request(credential, target, operation).await?;
            let requested: Vec<String> = core
                .reviewers
                .iter()
                .filter_map(|person| {
                    person
                        .get("login")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect();
            let (values, truncated) = pages(
                credential,
                operation,
                format!(
                    "workspaces/{}/members?pagelen={PAGE_SIZE}",
                    workspace(target)
                ),
            )
            .await?;
            let wanted = query.map(|query| query.to_lowercase());
            let mut candidates: Vec<Value> = Vec::new();
            for member in &values {
                let person = map::cloud_actor(member.get("user").or(Some(member)));
                let Some(login) = person.get("login").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(wanted) = &wanted {
                    let name = person
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    if !login.to_lowercase().contains(wanted) && !name.contains(wanted) {
                        continue;
                    }
                }
                if candidates
                    .iter()
                    .any(|seen| seen.get("login").and_then(Value::as_str) == Some(login))
                {
                    continue;
                }
                let mut entry = person.as_object().cloned().unwrap_or_default();
                entry.insert("id".to_owned(), json!(login));
                entry.insert("kind".to_owned(), json!("user"));
                entry.insert(
                    "isRequested".to_owned(),
                    json!(requested.iter().any(|name| name == login)),
                );
                candidates.push(Value::Object(entry));
            }
            Ok(json!({ "candidates": candidates, "truncated": truncated }))
        }
        // `viewedFiles: "environment"`: the page keeps them, so the host holds none.
        "pullRequests.filesViewed" => Ok(json!({ "files": [], "truncated": false })),
        "pullRequests.setFilesViewed" => Err(errors::operation(
            operation,
            "Bitbucket does not record which files a reviewer has read.",
        )),
        // Bitbucket has no labels, so there is nothing to offer and nothing to apply.
        "pullRequests.labelCandidates" => Ok(json!({ "candidates": [], "truncated": false })),
        "pullRequests.setLabels" => Err(errors::operation(
            operation,
            "Bitbucket does not support labels.",
        )),
        "pullRequests.setReaction" => Err(errors::operation(
            operation,
            "Bitbucket does not support reactions.",
        )),
        // A Cloud thread is answered whole with the activity, so nothing is left to page.
        "pullRequests.threadComments" => Ok(json!({
            "comments": [],
            "nextCursor": Value::Null,
            "hiddenCount": 0,
        })),
        "pullRequests.diffFileContents" => Err(errors::operation(
            operation,
            "Bitbucket does not read one file of a diff on its own.",
        )),
        // Stacks are the orchestration engine's own feature; Bitbucket reports none.
        "pullRequests.stack" => Ok(Value::Null),
        "pullRequests.reviewGuide" => {
            let core = pull_request(credential, target, operation).await?;
            Ok(json!({
                "guide": Value::Null,
                "run": Value::Null,
                "currentHeadSha": core.head_sha.map_or(Value::Null, Value::String),
            }))
        }
        "pullRequests.comment" => {
            let body = fields.comment_body("body").map_err(invalid)?;
            http::send(
                credential,
                "POST",
                &format!(
                    "{}/pullrequests/{}/comments",
                    repo_path(target),
                    target.number
                ),
            )
            .json(&json!({ "content": { "raw": body } }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.updateComment" => {
            let comment_id = comment_id(fields, operation)?;
            let body = fields.comment_body("body").map_err(invalid)?;
            http::send(
                credential,
                "PUT",
                &format!(
                    "{}/pullrequests/{}/comments/{comment_id}",
                    repo_path(target),
                    target.number
                ),
            )
            .json(&json!({ "content": { "raw": body } }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.replyToThread" => {
            let thread_id = comment_number(fields, "threadId", operation)?;
            let body = fields.comment_body("body").map_err(invalid)?;
            http::send(
                credential,
                "POST",
                &format!(
                    "{}/pullrequests/{}/comments",
                    repo_path(target),
                    target.number
                ),
            )
            .json(&json!({ "content": { "raw": body }, "parent": { "id": thread_id } }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.setThreadResolution" => {
            let thread_id = comment_number(fields, "threadId", operation)?;
            let resolved = fields.required_flag("resolved").map_err(invalid)?;
            http::send(
                credential,
                if resolved { "POST" } else { "DELETE" },
                &format!(
                    "{}/pullrequests/{}/comments/{thread_id}/resolve",
                    repo_path(target),
                    target.number
                ),
            )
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
                let mut inline = serde_json::Map::new();
                inline.insert("path".to_owned(), json!(path));
                if let Some(position) = position {
                    if let Some(line) = position.integer("newLine", 1, u64::MAX).map_err(invalid)? {
                        inline.insert("to".to_owned(), json!(line));
                    } else if let Some(line) =
                        position.integer("oldLine", 1, u64::MAX).map_err(invalid)?
                    {
                        inline.insert("from".to_owned(), json!(line));
                    }
                }
                http::send(
                    credential,
                    "POST",
                    &format!(
                        "{}/pullrequests/{}/comments",
                        repo_path(target),
                        target.number
                    ),
                )
                .json(&json!({
                    "content": { "raw": draft_body },
                    "inline": Value::Object(inline),
                }))
                .json_body(operation)
                .await?;
            }
            if !body.trim().is_empty() {
                http::send(
                    credential,
                    "POST",
                    &format!(
                        "{}/pullrequests/{}/comments",
                        repo_path(target),
                        target.number
                    ),
                )
                .json(&json!({ "content": { "raw": body } }))
                .json_body(operation)
                .await?;
            }
            match verdict {
                "approve" => {
                    http::send(
                        credential,
                        "POST",
                        &format!(
                            "{}/pullrequests/{}/approve",
                            repo_path(target),
                            target.number
                        ),
                    )
                    .json_body(operation)
                    .await?;
                }
                "request-changes" => {
                    http::send(
                        credential,
                        "POST",
                        &format!(
                            "{}/pullrequests/{}/request-changes",
                            repo_path(target),
                            target.number
                        ),
                    )
                    .json_body(operation)
                    .await?;
                }
                _ => {}
            }
            Ok(Value::Null)
        }
        "pullRequests.update" => {
            let title = fields
                .optional_trimmed_max("title", 1024)
                .map_err(invalid)?;
            let body = fields.plain_string("body").map_err(invalid)?;
            let base = fields.optional_trimmed("baseBranch").map_err(invalid)?;
            let mut change = serde_json::Map::new();
            if let Some(title) = title {
                change.insert("title".to_owned(), json!(title));
            }
            if let Some(body) = body {
                change.insert("description".to_owned(), json!(body));
            }
            if let Some(base) = base {
                change.insert(
                    "destination".to_owned(),
                    json!({ "branch": { "name": base } }),
                );
            }
            if change.is_empty() {
                return Ok(Value::Null);
            }
            http::send(
                credential,
                "PUT",
                &format!("{}/pullrequests/{}", repo_path(target), target.number),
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
            let body = http::get(
                credential,
                &format!("{}/pullrequests/{}", repo_path(target), target.number),
            )
            .json_body(operation)
            .await?;
            let (members, _) = pages(
                credential,
                operation,
                format!(
                    "workspaces/{}/members?pagelen={PAGE_SIZE}",
                    workspace(target)
                ),
            )
            .await?;
            let uuid_of = |login: &str| {
                members.iter().find_map(|member| {
                    let user = member.get("user").unwrap_or(member);
                    let name = convert::trimmed(user.get("nickname"))
                        .or_else(|| convert::trimmed(user.get("display_name")))?;
                    name.eq_ignore_ascii_case(login)
                        .then(|| convert::trimmed(user.get("uuid")))?
                })
            };
            let mut uuids: Vec<String> = body
                .get("reviewers")
                .and_then(Value::as_array)
                .map(|people| {
                    people
                        .iter()
                        .filter_map(|person| convert::trimmed(person.get("uuid")))
                        .collect()
                })
                .unwrap_or_default();
            for login in &named {
                let Some(uuid) = uuid_of(login) else {
                    return Err(errors::operation(
                        operation,
                        format!("Bitbucket has no member named {login} in this workspace."),
                    ));
                };
                if requested {
                    if !uuids.contains(&uuid) {
                        uuids.push(uuid);
                    }
                } else {
                    uuids.retain(|kept| kept != &uuid);
                }
            }
            let reviewers: Vec<Value> = uuids.iter().map(|uuid| json!({ "uuid": uuid })).collect();
            http::send(
                credential,
                "PUT",
                &format!("{}/pullrequests/{}", repo_path(target), target.number),
            )
            .json(&json!({ "reviewers": reviewers }))
            .json_body(operation)
            .await?;
            Ok(Value::Null)
        }
        "pullRequests.runAction" => run_action(fields, target, credential, operation).await,
        _ => Err(errors::operation(
            operation,
            "Bitbucket does not support this operation.",
        )),
    }
}

fn comment_id(fields: &Payload<'_>, operation: &str) -> Result<String, Value> {
    let raw = fields
        .trimmed("commentId")
        .map_err(|detail| errors::invalid_payload(operation, detail))?;
    if raw.len() > 15 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(errors::invalid_payload(
            operation,
            fields.invalid("commentId", "a Bitbucket comment id"),
        ));
    }
    Ok(raw)
}

fn comment_number(fields: &Payload<'_>, key: &str, operation: &str) -> Result<String, Value> {
    let raw = fields
        .trimmed(key)
        .map_err(|detail| errors::invalid_payload(operation, detail))?;
    if raw.len() > 15 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(errors::invalid_payload(
            operation,
            fields.invalid(key, "a Bitbucket comment id"),
        ));
    }
    Ok(raw)
}

/// `runPullRequestAction`: Cloud offers the two the original's capabilities name.
async fn run_action(
    fields: &Payload<'_>,
    target: &Target,
    credential: &Credential,
    operation: &str,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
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
    match action {
        "merge" => {
            http::send(
                credential,
                "POST",
                &format!("{}/pullrequests/{}/merge", repo_path(target), target.number),
            )
            .json(&json!({
                "merge_strategy": match merge_method {
                    "squash" => "squash",
                    "rebase" => "rebase_fast_forward",
                    _ => "merge_commit",
                },
            }))
            .json_body(operation)
            .await?;
        }
        "close" => {
            http::send(
                credential,
                "POST",
                &format!(
                    "{}/pullrequests/{}/decline",
                    repo_path(target),
                    target.number
                ),
            )
            .json_body(operation)
            .await?;
        }
        other => {
            return Err(errors::operation(
                operation,
                format!("Bitbucket does not support the {other} action."),
            ));
        }
    }
    if !with_summary {
        return Ok(Value::Null);
    }
    let core = pull_request(credential, target, operation).await?;
    Ok(map::action_summary(
        &core,
        CLOUD,
        &target.project.id,
        &target.repository,
        reads::observed_at(),
    ))
}

/// `listChangeRequests`: one host's rows for the listing, newest first.
pub async fn list_rows(
    credential: &Credential,
    target: &Target,
    state: &str,
    query: Option<&str>,
    viewer_login: &str,
    limit: u64,
) -> Result<(Vec<Value>, bool), Value> {
    let operation = "listChangeRequestsAcross";
    let states: &[&str] = match state {
        "closed" => &["DECLINED", "SUPERSEDED"],
        "merged" => &["MERGED"],
        "all" => &["OPEN", "MERGED", "DECLINED", "SUPERSEDED"],
        _ => &["OPEN"],
    };
    let mut url = format!(
        "{}/pullrequests?pagelen={}&sort=-updated_on&fields=%2Bvalues.reviewers",
        repo_path(target),
        PAGE_SIZE.min(limit.max(1))
    );
    for state in states {
        url.push_str(&format!("&state={state}"));
    }
    if let Some(query) = query.map(str::trim).filter(|query| !query.is_empty()) {
        let escaped = query.replace('"', "");
        url.push_str(&format!(
            "&q={}",
            http::encode_query(&format!("title~\"{escaped}\""))
        ));
    }
    let (values, truncated) = pages(credential, operation, url).await?;
    let origin = Origin {
        provider: CLOUD,
        project_id: &target.project.id,
        project_title: &target.project.title,
        workspace_root: "",
        host: &target.host,
        repository: &target.repository,
        viewer: viewer_login,
        observed_at: reads::observed_at(),
    };
    let rows = values
        .iter()
        .take(limit as usize)
        .filter_map(|row| {
            let core = map::cloud_core(row)?;
            Some(map::list_entry(&core, &origin, "unknown", None, 0, 0))
        })
        .collect();
    Ok((rows, truncated))
}

/// What one Bitbucket host contributes to the listing.
pub struct HostRead {
    pub provider: Value,
    pub viewer: Option<String>,
    pub entries: Vec<Value>,
    pub errors: Vec<Value>,
    pub truncated: bool,
}

fn provider_row(
    host: &str,
    kind: &str,
    projects_on_host: &[&projects::Project],
    configured: bool,
    detail: Option<String>,
) -> Value {
    let ids: Vec<String> = projects_on_host
        .iter()
        .map(|project| project.id.clone())
        .collect();
    let actions = if kind == SERVER {
        bitbucket_server::capabilities()["actions"].clone()
    } else {
        capabilities()["actions"].clone()
    };
    json!({
        "host": host,
        "kind": kind,
        "searchesOnHost": true,
        "actions": actions,
        "projectCount": projects_on_host.len().max(1),
        "projectIds": ids,
        "configured": configured,
        "detail": detail.map_or(Value::Null, Value::String),
    })
}

fn requirement_of(error: &Value) -> String {
    error
        .get("requirement")
        .and_then(Value::as_str)
        .or_else(|| error.get("detail").and_then(Value::as_str))
        .unwrap_or("This host could not be read.")
        .to_owned()
}

/// `pullRequests.list` for one Bitbucket host: every project on it, read through its own driver.
/// `None` means the host is not a Bitbucket host, so the listing answers for it as it did before.
pub async fn list_host(
    state_dir: &std::path::Path,
    projects_on_host: &[&projects::Project],
    host: &str,
    input: &super::decode::ListInput,
) -> Option<HostRead> {
    let kind = match projects_on_host.first()?.provider.as_str() {
        CLOUD => CLOUD,
        SERVER => SERVER,
        _ => return None,
    };
    // One host, one provider: a project of another provider on the same host keeps its own path.
    if projects_on_host
        .iter()
        .any(|project| project.provider != kind)
    {
        return None;
    }
    let unread = |error: &Value| HostRead {
        provider: provider_row(
            host,
            kind,
            projects_on_host,
            false,
            Some(requirement_of(error)),
        ),
        viewer: None,
        entries: Vec::new(),
        errors: Vec::new(),
        truncated: false,
    };
    let credential = match http::credential(state_dir, kind, host) {
        Ok(credential) => credential,
        Err(error) => return Some(unread(&error)),
    };
    let read_viewer = if kind == SERVER {
        bitbucket_server::viewer_login(&credential).await
    } else {
        viewer(&credential, "listChangeRequestsAcross")
            .await
            .map(|(_, login)| login)
    };
    let login = match read_viewer {
        Ok(login) => login,
        Err(error) => return Some(unread(&error)),
    };
    let mut entries: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut truncated = false;
    for project in projects_on_host {
        let target = Target {
            project: (*project).clone(),
            host: project.host.clone(),
            repository: project.repository.clone(),
            number: 0,
        };
        let read = if kind == SERVER {
            bitbucket_server::list_rows(&credential, &target, input.state, &login, input.limit)
                .await
        } else {
            list_rows(
                &credential,
                &target,
                input.state,
                input.query.as_deref(),
                &login,
                input.limit,
            )
            .await
        };
        match read {
            Ok((rows, more)) => {
                entries.extend(rows);
                truncated = truncated || more;
            }
            Err(_) => errors.push(json!({
                "projectId": project.id,
                "projectTitle": project.title,
                "message": format!("{} could not be read.", project.repository),
            })),
        }
    }
    Some(HostRead {
        provider: provider_row(host, kind, projects_on_host, true, None),
        viewer: Some(login),
        entries,
        errors,
        truncated,
    })
}

/// `pullRequests.listStats` for one Bitbucket change request: the line counts the page shows
/// beside it.
pub async fn stats(state_dir: &std::path::Path, target: &Target) -> Option<Value> {
    let kind = match target.project.provider.as_str() {
        CLOUD => CLOUD,
        SERVER => SERVER,
        _ => return None,
    };
    let credential = http::credential(state_dir, kind, &target.host).ok()?;
    let (additions, deletions) = if kind == SERVER {
        bitbucket_server::stats(&credential, target).await?
    } else {
        let files = diffstat(&credential, target, "listStats").await.ok()?;
        let (additions, deletions, _) = totals(&files);
        (additions, deletions)
    };
    Some(json!({
        "projectId": target.project.id,
        "host": target.host,
        "repository": target.repository,
        "number": target.number,
        "additions": additions,
        "deletions": deletions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_merge_control_is_only_offered_to_an_account_that_may_write() {
        let permissions = viewer_permissions(false);
        assert_eq!(permissions["actions"], json!(["close"]));
        assert_eq!(permissions["requestReviewers"], json!(false));
        let writable = viewer_permissions(true);
        assert_eq!(writable["actions"], json!(["merge", "close"]));
    }

    #[test]
    fn the_capabilities_are_the_originals_own() {
        let capabilities = capabilities();
        assert_eq!(capabilities["actions"], json!(["merge", "close"]));
        assert_eq!(capabilities["reactions"], json!(false));
        assert_eq!(capabilities["viewedFiles"], json!("environment"));
        assert_eq!(capabilities["review"]["rangeComment"], Value::Null);
    }

    #[test]
    fn a_repository_is_addressed_by_its_workspace_and_slug() {
        let target = Target {
            project: projects::Project {
                id: "p1".to_owned(),
                title: "T".to_owned(),
                root: std::path::PathBuf::from("/tmp"),
                host: "bitbucket.org".to_owned(),
                repository: "ws/repo".to_owned(),
                provider: CLOUD.to_owned(),
            },
            host: "bitbucket.org".to_owned(),
            repository: "ws/repo".to_owned(),
            number: 4,
        };
        assert_eq!(repo_path(&target), "repositories/ws/repo");
        assert_eq!(workspace(&target), "ws");
    }
}
