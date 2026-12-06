//! Every GitLab merge request write. The original runs the five `glab mr` subcommands through
//! the CLI and everything else through the same `glab api` passthrough, and so does this.

use serde_json::{Map, Value, json};

use super::json as shape;
use super::reads;
use crate::services::pull_requests::decode::Payload;
use crate::services::pull_requests::errors;
use crate::services::pull_requests::gitlab::{self, Where};
use crate::services::pull_requests::projects::Target;
use crate::services::source_control::gitlab::api::{self, Failure};
use crate::services::source_control::gitlab::shared::award_name;

/// The body a comment or a description may carry, as the family's own decode bounds it.
const MAX_BODY: usize = 65_536;

fn failed(operation: &str, error: Failure) -> Value {
    gitlab::failure(operation, &error)
}

/// A write whose only answer is that it happened.
fn done() -> Result<Value, Value> {
    Ok(Value::Null)
}

async fn send(
    operation: &str,
    host: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, Value> {
    api::send(host, method, path, body)
        .await
        .map_err(|error| failed(operation, error))
}

/// `glab mr <subcommand> <number> --repo <repository> [flags]`.
async fn merge_request_command(
    operation: &str,
    at: &Where<'_>,
    subcommand: &str,
    flags: &[String],
) -> Result<(), Value> {
    let number = at.number.to_string();
    let mut args: Vec<&str> = vec!["mr", subcommand, &number, "--repo", at.repository];
    args.extend(flags.iter().map(String::as_str));
    api::merge_request(at.host, &args)
        .await
        .map(|_| ())
        .map_err(|error| failed(operation, error))
}

/// `actionArgs`: the `glab mr` subcommand and flags one action runs.
fn action_args(action: &str, merge_method: Option<&str>) -> (&'static str, Vec<String>) {
    let squash = |flags: &mut Vec<String>| {
        if merge_method == Some("squash") {
            flags.push("--squash".to_owned());
        }
    };
    match action {
        "merge" => {
            // glab defaults to auto-merge during a running pipeline.
            let mut flags = vec!["--auto-merge=false".to_owned(), "--yes".to_owned()];
            squash(&mut flags);
            ("merge", flags)
        }
        "enable-auto-merge" => {
            let mut flags = vec!["--auto-merge=true".to_owned(), "--yes".to_owned()];
            squash(&mut flags);
            ("merge", flags)
        }
        "ready" => ("update", vec!["--ready".to_owned()]),
        "draft" => ("update", vec!["--draft".to_owned()]),
        "close" => ("close", Vec::new()),
        "reopen" => ("reopen", Vec::new()),
        _ => ("rebase", Vec::new()),
    }
}

/// The diff refs of a merge request, which a merge or a line comment is placed against.
async fn diff_refs(operation: &str, at: &Where<'_>) -> Result<(String, String, String), Value> {
    let raw = api::get(at.host, &at.path())
        .await
        .map_err(|error| failed(operation, error))?;
    let refs = raw
        .get("diff_refs")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            errors::operation(
                operation,
                "GitLab reported no diff refs for this merge request.",
            )
        })?;
    let sha = |key: &str| {
        refs.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default()
    };
    Ok((sha("base_sha"), sha("head_sha"), sha("start_sha")))
}

/// `pullRequests.runAction`.
pub async fn run_action(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "runPullRequestAction";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let action = fields
        .required_literal("action", &shape::ACTIONS)
        .map_err(invalid)?;
    let merge_method = fields
        .literal("mergeMethod", &["merge", "squash", "rebase"])
        .map_err(invalid)?;
    let expected_head = fields
        .optional_trimmed("expectedHeadSha")
        .map_err(invalid)?;
    let at = Where::of(target);
    match action {
        "delete-branch" => delete_source_branch(target).await,
        "disable-auto-merge" => {
            // `glab mr merge` arms auto-merge and never disarms it, so the one direction the CLI
            // has no flag for is asked of GitLab directly.
            let raw = send(
                operation,
                &target.host,
                "POST",
                &format!("{}/cancel_merge_when_pipeline_succeeds", at.path()),
                None,
            )
            .await?;
            Ok(summary_of(target, &raw))
        }
        "revert" => revert(target).await,
        "merge" | "enable-auto-merge" => {
            let (_, mut flags) = action_args(action, merge_method);
            if merge_method == Some("rebase") {
                // GitLab's rebase takes no SHA, so the reviewed head is checked just before it.
                if let Some(expected) = expected_head.as_deref() {
                    let (_, head, _) = diff_refs(operation, &at).await?;
                    if head != expected {
                        return Err(errors::operation(
                            operation,
                            format!("The head is now {head}, not {expected}."),
                        ));
                    }
                }
                // A rebase changes the source SHA, so wait for it before reading the merge guard.
                merge_request_command(operation, &at, "rebase", &[]).await?;
            }
            let (_, head, _) = diff_refs(operation, &at).await?;
            flags.push("--sha".to_owned());
            // After a rebase, the head checked above is replaced by its rebased commits.
            flags.push(if merge_method == Some("rebase") {
                head
            } else {
                expected_head.unwrap_or(head)
            });
            merge_request_command(operation, &at, "merge", &flags).await?;
            done()
        }
        _ => {
            let (subcommand, flags) = action_args(action, merge_method);
            merge_request_command(operation, &at, subcommand, &flags).await?;
            done()
        }
    }
}

/// The summary an action reads back, with the counts GitLab's answer does not carry left out
/// rather than guessed at zero.
fn summary_of(target: &Target, raw: &Value) -> Value {
    let Some(summary) = shape::action_summary(
        raw,
        &target.project.id,
        &target.repository,
        gitlab::observed_at(),
    ) else {
        return Value::Null;
    };
    summary
}

/// `deleteSourceBranch`: GitLab's own answer decides, and the branch's head must be the one the
/// merge request landed.
async fn delete_source_branch(target: &Target) -> Result<Value, Value> {
    let operation = "runPullRequestAction";
    let at = Where::of(target);
    let data = api::graphql(
        &target.host,
        shape::SOURCE_BRANCH_QUERY,
        json!({ "fullPath": target.repository, "iid": target.number.to_string() }),
    )
    .await
    .map_err(|error| failed(operation, error))?;
    let source = shape::source_branch(&data)
        .ok_or_else(|| errors::not_found(operation, "GitLab reported no merge request."))?;
    let refuse = |reason: &str| {
        Err(errors::operation(
            operation,
            format!("The source branch cannot be deleted: {reason}."),
        ))
    };
    if source.open {
        return refuse("the merge request is still open");
    }
    if !source.can_delete {
        return refuse("GitLab does not allow it");
    }
    let (Some(project), Some(head)) = (source.project.as_deref(), source.head_sha.as_deref())
    else {
        return refuse("its project is out of reach");
    };
    let path = format!(
        "projects/{}/repository/branches/{}",
        api::project_path(project),
        api::encode(&source.branch)
    );
    let branch = api::get(&target.host, &path)
        .await
        .map_err(|error| failed(operation, error))?;
    if branch.get("default").and_then(Value::as_bool) == Some(true) {
        return refuse("it is the project's default branch");
    }
    let branch_head = branch
        .get("commit")
        .and_then(|commit| commit.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if branch_head != head {
        return refuse("its head has moved since the merge");
    }
    let _ = at;
    send(operation, &target.host, "DELETE", &path, None).await?;
    done()
}

/// `revertMergeRequest`: what GitLab's own Revert button does, which is to revert onto a new
/// branch and open a merge request from it.
async fn revert(target: &Target) -> Result<Value, Value> {
    let operation = "runPullRequestAction";
    let at = Where::of(target);
    let project = at.project();
    let raw = api::get(&target.host, &at.path())
        .await
        .map_err(|error| failed(operation, error))?;
    if shape::state(&raw) != "merged" {
        return Err(errors::operation(
            operation,
            "Only a merged merge request can be reverted.",
        ));
    }
    let commit = raw
        .get("merge_commit_sha")
        .or_else(|| raw.get("squash_commit_sha"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let commit = match commit {
        Some(commit) => commit,
        None => {
            // A fast-forward merge leaves no merge commit, so only a single commit can be reverted.
            let path = format!("{}/commits?per_page=2", at.path());
            let rows = api::get_list(&target.host, &path)
                .await
                .map_err(|error| failed(operation, error))?;
            let rows = rows.as_array().cloned().unwrap_or_default();
            match rows.as_slice() {
                [only] => only
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        errors::operation(operation, "GitLab reported no commit to revert.")
                    })?,
                _ => {
                    return Err(errors::operation(
                        operation,
                        "This merge request has several commits and no merge commit to revert.",
                    ));
                }
            }
        }
    };
    let target_branch = raw
        .get("target_branch")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let title = raw.get("title").and_then(Value::as_str).unwrap_or_default();
    let branch = format!("revert-{}", &commit[..commit.len().min(8)]);
    send(
        operation,
        &target.host,
        "POST",
        &format!("{project}/repository/branches"),
        Some(json!({ "branch": branch, "ref": target_branch })),
    )
    .await?;
    let opened = async {
        send(
            operation,
            &target.host,
            "POST",
            &format!("{project}/repository/commits/{commit}/revert"),
            Some(json!({ "branch": branch })),
        )
        .await?;
        send(
            operation,
            &target.host,
            "POST",
            &format!("{project}/merge_requests"),
            Some(json!({
                "source_branch": branch,
                "target_branch": target_branch,
                "title": format!("Revert \"{title}\""),
                "description": format!("This reverts merge request !{}", target.number),
                "remove_source_branch": true,
            })),
        )
        .await
    }
    .await;
    if opened.is_err() {
        // Leaving the branch behind would make every retry fail on creating it again.
        let _ = api::send(
            &target.host,
            "DELETE",
            &format!("{project}/repository/branches/{}", api::encode(&branch)),
            None,
        )
        .await;
    }
    opened.map(|_| Value::Null)
}

/// `pullRequests.update`.
pub async fn update(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "updatePullRequest";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let title = fields
        .optional_trimmed_max("title", 1024)
        .map_err(invalid)?;
    let body = fields.plain_string("body").map_err(invalid)?;
    let maintainer = fields.flag("maintainerCanModify").map_err(invalid)?;
    let mut changes = Map::new();
    if let Some(title) = title {
        changes.insert("title".to_owned(), json!(title));
    }
    if let Some(body) = body {
        if body.len() > MAX_BODY {
            return Err(invalid("body must be at most 65536 characters.".to_owned()));
        }
        changes.insert("description".to_owned(), json!(body));
    }
    if let Some(maintainer) = maintainer {
        changes.insert("allow_collaboration".to_owned(), json!(maintainer));
    }
    if changes.is_empty() {
        return done();
    }
    let at = Where::of(target);
    // Omitted fields remain unchanged; empty values clear them.
    send(
        operation,
        &target.host,
        "PUT",
        &at.path(),
        Some(Value::Object(changes)),
    )
    .await?;
    done()
}

/// `pullRequests.comment`.
pub async fn comment(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "commentOnPullRequest";
    let body = fields
        .comment_body("body")
        .map_err(|detail| errors::invalid_payload(operation, detail))?;
    let at = Where::of(target);
    // JSON rather than a form field, which avoids glab coercing a numeric body.
    send(
        operation,
        &target.host,
        "POST",
        &format!("{}/notes", at.path()),
        Some(json!({ "body": body })),
    )
    .await?;
    done()
}

/// `pullRequests.updateComment`.
pub async fn update_comment(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "updateComment";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let comment_id = fields.non_empty("commentId").map_err(invalid)?;
    let body = fields.comment_body("body").map_err(invalid)?;
    let at = Where::of(target);
    send(
        operation,
        &target.host,
        "PUT",
        &format!("{}/notes/{}", at.path(), api::encode(&comment_id)),
        Some(json!({ "body": body })),
    )
    .await?;
    done()
}

/// `pullRequests.submitReview`. GitLab has no pending review, so a review is replayed as separate
/// requests: requesting changes goes first, so an older server fails before any comment lands,
/// and the approval goes last, so a half-sent review never approves.
pub async fn submit_review(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "submitReview";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let verdict = fields
        .required_literal("verdict", &["comment", "approve", "request-changes"])
        .map_err(invalid)?;
    let body = fields.required_body("body", MAX_BODY).map_err(invalid)?;
    let expected_head = fields
        .optional_trimmed("expectedHeadSha")
        .map_err(invalid)?;
    let comments = fields.items("comments", 0, 100).map_err(invalid)?;
    let at = Where::of(target);
    if verdict == "request-changes" {
        // GitLab keeps the verdict on the reviewer, so the viewer joins the reviewers first.
        let (_, viewer) = reads::identity(operation, &target.host).await?;
        let variables =
            json!({ "projectPath": target.repository, "iid": target.number.to_string() });
        let mut with_reviewer = variables.clone();
        with_reviewer["reviewers"] = json!([viewer]);
        api::graphql(&target.host, SET_SELF_AS_REVIEWER, with_reviewer)
            .await
            .map_err(|error| failed(operation, error))?;
        api::graphql(&target.host, REQUEST_CHANGES, variables)
            .await
            .map_err(|error| failed(operation, error))?;
    }
    if !comments.is_empty() {
        let (base, head, start) = diff_refs(operation, &at).await?;
        // Line comments are placed on the head read here, so it must be the one reviewed.
        if let Some(expected) = expected_head.as_deref()
            && head != expected
        {
            return Err(errors::operation(
                operation,
                format!("The head is now {head}, not {expected}."),
            ));
        }
        for comment in &comments {
            let path = comment.file_path("path").map_err(invalid)?;
            let old_path = comment
                .optional_trimmed("oldPath")
                .map_err(invalid)?
                .unwrap_or_else(|| path.clone());
            let body = comment.comment_body("body").map_err(invalid)?;
            let lines = review_position(comment)?;
            let mut position = Map::new();
            position.insert("base_sha".to_owned(), json!(base));
            position.insert("head_sha".to_owned(), json!(head));
            position.insert("start_sha".to_owned(), json!(start));
            position.insert("position_type".to_owned(), json!("text"));
            // Both paths are sent because GitLab resolves a position against both sides of the
            // diff. They differ only for a renamed file, which is why the draft carries the name
            // the file had before the change.
            position.insert("old_path".to_owned(), json!(old_path));
            position.insert("new_path".to_owned(), json!(path));
            for (key, line) in lines {
                position.insert(key.to_owned(), json!(line));
            }
            send(
                operation,
                &target.host,
                "POST",
                &format!("{}/discussions", at.path()),
                Some(json!({ "body": body, "position": Value::Object(position) })),
            )
            .await?;
        }
    }
    if !body.trim().is_empty() {
        send(
            operation,
            &target.host,
            "POST",
            &format!("{}/notes", at.path()),
            Some(json!({ "body": body })),
        )
        .await?;
    }
    if verdict == "approve" {
        // GitLab answers 409 when `sha` is no longer the merge request's head.
        let body = expected_head.map(|sha| json!({ "sha": sha }));
        send(
            operation,
            &target.host,
            "POST",
            &format!("{}/approve", at.path()),
            body,
        )
        .await?;
    }
    done()
}

/// `gitLabReviewPositionLines`: which line, or which pair of lines, a draft comment sits on.
/// A range comment's own highlight needs GitLab's line codes, which are a digest of the diff this
/// port does not read, so a range is placed on its last line.
fn review_position(comment: &Payload<'_>) -> Result<Vec<(&'static str, u64)>, Value> {
    let invalid = |detail: String| errors::invalid_payload("submitReview", detail);
    let position = comment
        .object("position")
        .map_err(invalid)?
        .ok_or_else(|| invalid(comment.invalid("position", "a review position")))?;
    let line = |field: &str| {
        position
            .required_integer(field, 1, u64::MAX)
            .map_err(invalid)
    };
    let kind = position
        .required_literal("kind", &["added", "deleted", "context"])
        .map_err(invalid)?;
    Ok(match kind {
        "added" => vec![("new_line", line("newLine")?)],
        "deleted" => vec![("old_line", line("oldLine")?)],
        _ => vec![
            ("old_line", line("oldLine")?),
            ("new_line", line("newLine")?),
        ],
    })
}

/// `SET_SELF_AS_REVIEWER_MUTATION`.
const SET_SELF_AS_REVIEWER: &str = r#"mutation($projectPath: ID!, $iid: String!, $reviewers: [String!]!) {
  mergeRequestSetReviewers(input: { projectPath: $projectPath, iid: $iid, reviewerUsernames: $reviewers }) { errors }
}"#;

/// `REQUEST_CHANGES_MUTATION`, which GitLab 18.9 and newer serve.
const REQUEST_CHANGES: &str = r#"mutation($projectPath: ID!, $iid: String!) {
  mergeRequestRequestChanges(input: { projectPath: $projectPath, iid: $iid }) { errors }
}"#;

/// `pullRequests.replyToThread`.
pub async fn reply_to_thread(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "replyToReviewThread";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let thread_id = fields.non_empty("threadId").map_err(invalid)?;
    let body = fields.comment_body("body").map_err(invalid)?;
    let at = Where::of(target);
    send(
        operation,
        &target.host,
        "POST",
        &format!(
            "{}/discussions/{}/notes",
            at.path(),
            api::encode(&thread_id)
        ),
        Some(json!({ "body": body })),
    )
    .await?;
    done()
}

/// `pullRequests.setThreadResolution`.
pub async fn set_thread_resolution(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "setThreadResolution";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let thread_id = fields.non_empty("threadId").map_err(invalid)?;
    let resolved = fields.required_flag("resolved").map_err(invalid)?;
    let at = Where::of(target);
    send(
        operation,
        &target.host,
        "PUT",
        &format!("{}/discussions/{}", at.path(), api::encode(&thread_id)),
        Some(json!({ "resolved": resolved })),
    )
    .await?;
    done()
}

/// `pullRequests.setReaction`.
pub async fn set_reaction(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "setReaction";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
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
    let subject_id = fields.optional_trimmed("subjectId").map_err(invalid)?;
    let name = award_name(content)
        .ok_or_else(|| errors::operation(operation, "GitLab has no award for that reaction."))?;
    let at = Where::of(target);
    let subject = match subject_id.as_deref() {
        None => format!("{}/award_emoji", at.path()),
        Some(note) => format!("{}/notes/{}/award_emoji", at.path(), api::encode(note)),
    };
    if reacted {
        send(
            operation,
            &target.host,
            "POST",
            &format!("{subject}?{}", api::query(&[("name", name.to_owned())])),
            None,
        )
        .await?;
        return done();
    }
    // GitLab deletes an award by its id and takes no emoji name there, so the reader's own award
    // of that name is looked up first.
    let (_, viewer) = reads::identity(operation, &target.host).await?;
    for page in 1..=shape::PAGE_SIZE {
        let path = format!(
            "{subject}?{}",
            api::query(&[
                ("per_page", shape::PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ])
        );
        let rows = api::get_list(&target.host, &path)
            .await
            .map_err(|error| failed(operation, error))?;
        let rows = rows.as_array().cloned().unwrap_or_default();
        if let Some(id) = shape::own_award_id(&rows, content, &viewer) {
            send(
                operation,
                &target.host,
                "DELETE",
                &format!("{subject}/{id}"),
                None,
            )
            .await?;
            return done();
        }
        // An empty page establishes exhaustion even when the host caps the page size.
        if rows.is_empty() {
            break;
        }
    }
    done()
}

/// `pullRequests.requestReviewers`. GitLab replaces `reviewer_ids` wholesale, so the request is
/// built from the reviewers it already has.
pub async fn request_reviewers(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "setReviewerRequest";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let requested = fields.required_flag("requested").map_err(invalid)?;
    let items = fields.items("reviewers", 1, 50).map_err(invalid)?;
    let mut named: Vec<i64> = Vec::new();
    for item in &items {
        let id = item.non_empty("id").map_err(invalid)?;
        if let Ok(id) = id.parse::<i64>()
            && id > 0
        {
            named.push(id);
        }
    }
    let at = Where::of(target);
    let raw = api::get(&target.host, &at.path())
        .await
        .map_err(|error| failed(operation, error))?;
    let mut ids = shape::reviewer_ids(&raw);
    for id in named {
        let held = ids.iter().position(|held| *held == id);
        match (requested, held) {
            (true, None) => ids.push(id),
            (false, Some(at)) => {
                ids.remove(at);
            }
            _ => {}
        }
    }
    send(
        operation,
        &target.host,
        "PUT",
        &at.path(),
        Some(json!({ "reviewer_ids": ids })),
    )
    .await?;
    done()
}

/// `pullRequests.setLabels`.
pub async fn set_labels(target: &Target, fields: &Payload<'_>) -> Result<Value, Value> {
    let operation = "setLabels";
    let invalid = |detail: String| errors::invalid_payload(operation, detail);
    let applied = fields.required_flag("applied").map_err(invalid)?;
    let labels = fields.trimmed_list("labels", 1, 50).map_err(invalid)?;
    let at = Where::of(target);
    if applied {
        // GitLab creates any label it is asked to add that the project does not have yet, so each
        // name is looked up first and an unknown one refused.
        let mut unknown: Vec<String> = Vec::new();
        for label in &labels {
            let path = format!(
                "{}/labels/{}?{}",
                at.project(),
                api::encode(label),
                api::query(&[("include_ancestor_groups", "true".to_owned())])
            );
            // The lookup also matches a numeric id, so the returned name must be the one asked for.
            let found = match api::get(&target.host, &path).await {
                Ok(row) => row.get("name").and_then(Value::as_str) == Some(&**label),
                Err(error) if matches!(error.kind, api::Kind::NotFound) => false,
                Err(error) => return Err(failed(operation, error)),
            };
            if !found {
                unknown.push(label.to_string());
            }
        }
        if !unknown.is_empty() {
            return Err(errors::operation(
                operation,
                format!("This project has no label named {}.", unknown.join(", ")),
            ));
        }
    }
    // A GitLab label name cannot hold a comma, so one request carries them all.
    let key = if applied {
        "add_labels"
    } else {
        "remove_labels"
    };
    send(
        operation,
        &target.host,
        "PUT",
        &at.path(),
        Some(json!({ key: labels.join(",") })),
    )
    .await?;
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_turns_glabs_own_auto_merge_off() {
        let (subcommand, flags) = action_args("merge", None);
        assert_eq!(subcommand, "merge");
        assert_eq!(flags, vec!["--auto-merge=false", "--yes"]);
    }

    #[test]
    fn arming_auto_merge_runs_the_same_subcommand_the_other_way() {
        let (subcommand, flags) = action_args("enable-auto-merge", Some("squash"));
        assert_eq!(subcommand, "merge");
        assert_eq!(flags, vec!["--auto-merge=true", "--yes", "--squash"]);
    }

    #[test]
    fn the_draft_actions_update_the_merge_request() {
        assert_eq!(action_args("ready", None).1, vec!["--ready"]);
        assert_eq!(action_args("draft", None).1, vec!["--draft"]);
        assert_eq!(action_args("update-branch", None).0, "rebase");
        assert!(action_args("close", None).1.is_empty());
    }
}
