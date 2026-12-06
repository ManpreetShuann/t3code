//! The family's writes. Each one checks that what it is about to change belongs to the change
//! request named in the payload, then sends the original's own mutation or REST call.

use serde_json::{Map, Value, json};

use super::convert;
use super::decode::Payload;
use super::errors;
use super::gh::{self, Credential};
use super::graphql;
use super::projects::Target;
use super::reads;

/// `PULL_REQUEST_CHANGE_BATCH_LIMIT`.
const CHANGE_BATCH_LIMIT: usize = 25;
/// `MAX_FILES_VIEWED_PRESSES`.
const FILES_VIEWED_PRESSES: usize = 500;
/// `IMMEDIATELY_MERGEABLE`: states in which `--auto` merges at once instead of arming auto-merge.
const IMMEDIATELY_MERGEABLE: [&str; 3] = ["CLEAN", "HAS_HOOKS", "UNSTABLE"];

/// The pull request's own node id, which every mutation names.
async fn node_id(
    target: &Target,
    credential: &Credential,
    operation: &str,
) -> Result<String, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        operation,
        graphql::PULL_REQUEST_NODE_ID,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await?;
    data.get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .and_then(|pr| convert::trimmed(pr.get("id")))
        .ok_or_else(|| errors::not_found(operation, "GitHub has no such change request."))
}

/// `subjectBelongsToPullRequest`: a comment, review or thread id from another change request must
/// not be writable through this one.
async fn subject_belongs(
    target: &Target,
    credential: &Credential,
    operation: &str,
    subject_id: &str,
) -> Result<bool, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        operation,
        graphql::PULL_REQUEST_SUBJECT,
        json!({
            "owner": owner,
            "name": name,
            "number": target.number,
            "subjectId": subject_id,
        }),
    )
    .await?;
    let expected = data
        .get("repository")
        .filter(|value| !value.is_null())
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .and_then(|pr| convert::trimmed(pr.get("id")));
    let node = data.get("node").filter(|value| !value.is_null());
    let owning = |key: &str| {
        node.and_then(|node| node.get(key))
            .filter(|value| !value.is_null())
            .and_then(|pr| convert::trimmed(pr.get("id")))
    };
    let actual = match node
        .and_then(|node| node.get("__typename"))
        .and_then(Value::as_str)
    {
        Some("IssueComment") => owning("pullRequest"),
        Some("PullRequestReviewComment") => owning("reviewCommentPullRequest"),
        Some("PullRequestReview") => owning("reviewPullRequest"),
        Some("PullRequestReviewThread") => owning("threadPullRequest"),
        _ => node.and_then(|node| convert::trimmed(node.get("id"))),
    };
    Ok(match (expected, actual) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => false,
    })
}

/// `GitHubSubjectScopeError`, as the service turns it into a typed operation failure.
fn subject_scope(operation: &str) -> Value {
    errors::operation(
        operation,
        "That comment or thread is not on this change request.",
    )
}

async fn require_subject(
    target: &Target,
    credential: &Credential,
    operation: &str,
    subject_id: &str,
) -> Result<(), Value> {
    if subject_belongs(target, credential, operation, subject_id).await? {
        Ok(())
    } else {
        Err(subject_scope(operation))
    }
}

/// `pullRequests.comment`.
pub async fn comment(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let body = fields
        .comment_body("body")
        .map_err(|detail| errors::invalid_payload("commentOnPullRequest", detail))?;
    let subject = node_id(target, credential, "commentOnPullRequest").await?;
    gh::graphql(
        credential,
        "commentOnPullRequest",
        graphql::ADD_COMMENT,
        json!({ "subjectId": subject, "body": body }),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.updateComment`.
pub async fn update_comment(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("updateComment", detail);
    let comment_id = fields.trimmed("commentId").map_err(invalid)?;
    let kind = fields
        .required_literal("kind", &["issue-comment", "review-comment"])
        .map_err(invalid)?;
    let body = fields.comment_body("body").map_err(invalid)?;
    require_subject(target, credential, "updateComment", &comment_id).await?;
    let document = if kind == "issue-comment" {
        graphql::UPDATE_ISSUE_COMMENT
    } else {
        graphql::UPDATE_REVIEW_COMMENT
    };
    gh::graphql(
        credential,
        "updateComment",
        document,
        json!({ "commentId": comment_id, "body": body }),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.update`.
pub async fn update(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("updatePullRequest", detail);
    let title = fields
        .optional_trimmed_max("title", 1024)
        .map_err(invalid)?;
    let body = match fields.plain_string("body").map_err(invalid)? {
        Some(body) if body.chars().count() > 65_536 => {
            return Err(invalid(fields.invalid("body", "at most 65536 characters")));
        }
        other => other,
    };
    let maintainer = fields.flag("maintainerCanModify").map_err(invalid)?;
    let pull_request_id = node_id(target, credential, "updatePullRequest").await?;
    gh::graphql(
        credential,
        "updatePullRequest",
        graphql::UPDATE_PULL_REQUEST,
        json!({
            "pullRequestId": pull_request_id,
            "title": title,
            "body": body,
            "maintainerCanModify": maintainer,
        }),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.replyToThread`.
pub async fn reply_to_thread(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("replyToReviewThread", detail);
    let thread_id = fields.trimmed("threadId").map_err(invalid)?;
    let body = fields.comment_body("body").map_err(invalid)?;
    require_subject(target, credential, "replyToReviewThread", &thread_id).await?;
    gh::graphql(
        credential,
        "replyToReviewThread",
        graphql::ADD_REVIEW_THREAD_REPLY,
        json!({ "threadId": thread_id, "body": body }),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.setThreadResolution`.
pub async fn set_thread_resolution(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("setThreadResolution", detail);
    let thread_id = fields.trimmed("threadId").map_err(invalid)?;
    let resolved = fields.required_flag("resolved").map_err(invalid)?;
    require_subject(target, credential, "setThreadResolution", &thread_id).await?;
    let document = if resolved {
        graphql::RESOLVE_REVIEW_THREAD
    } else {
        graphql::UNRESOLVE_REVIEW_THREAD
    };
    gh::graphql(
        credential,
        "setThreadResolution",
        document,
        json!({ "threadId": thread_id }),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.setReaction`: with no subject the reaction goes on the change request itself.
pub async fn set_reaction(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("setReaction", detail);
    let given = fields.optional_trimmed("subjectId").map_err(invalid)?;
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
    let subject = match given {
        None => node_id(target, credential, "setReaction").await?,
        Some(subject) => {
            require_subject(target, credential, "setReaction", &subject).await?;
            subject
        }
    };
    let github = convert::github_reaction(content)
        .ok_or_else(|| invalid(fields.invalid("content", "a reaction GitHub knows")))?;
    let document = if reacted {
        graphql::ADD_REACTION
    } else {
        graphql::REMOVE_REACTION
    };
    gh::graphql(
        credential,
        "setReaction",
        document,
        json!({ "subjectId": subject, "content": github }),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.setFilesViewed`: one mutation per file, in the order the payload lists them, so a
/// later press of the same file wins as it does on the page.
pub async fn set_files_viewed(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("setPullRequestFileViewed", detail);
    let files = fields
        .items("files", 0, FILES_VIEWED_PRESSES)
        .map_err(invalid)?;
    let mut presses: Vec<(String, bool)> = Vec::with_capacity(files.len());
    for file in &files {
        let path = file.file_path("path").map_err(invalid)?;
        let viewed = file.required_flag("viewed").map_err(invalid)?;
        // `revision` records which diff the reader saw; GitHub's mutation takes only the path.
        file.optional_trimmed_max("revision", 256)
            .map_err(invalid)?;
        presses.push((path, viewed));
    }
    if presses.is_empty() {
        return Ok(Value::Null);
    }
    let pull_request_id = node_id(target, credential, "setPullRequestFileViewed").await?;
    for (path, viewed) in presses {
        gh::graphql(
            credential,
            "setPullRequestFileViewed",
            graphql::SET_FILE_VIEWED,
            json!({ "pullRequestId": pull_request_id, "path": path, "viewed": viewed }),
        )
        .await?;
    }
    Ok(Value::Null)
}

/// `pullRequests.requestReviewers`.
pub async fn request_reviewers(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("setReviewerRequest", detail);
    let (owner, name) = target.owner_and_name()?;
    let reviewers = fields
        .items("reviewers", 1, CHANGE_BATCH_LIMIT)
        .map_err(invalid)?;
    let mut users: Vec<String> = Vec::new();
    let mut teams: Vec<String> = Vec::new();
    for reviewer in &reviewers {
        let id = reviewer.trimmed("id").map_err(invalid)?;
        match reviewer
            .required_literal("kind", &["user", "team"])
            .map_err(invalid)?
        {
            "team" => teams.push(id),
            _ => users.push(id),
        }
    }
    let requested = fields.required_flag("requested").map_err(invalid)?;
    gh::rest(
        credential,
        "setReviewerRequest",
        if requested { "POST" } else { "DELETE" },
        &format!(
            "repos/{owner}/{name}/pulls/{}/requested_reviewers",
            target.number
        ),
        Some(json!({ "reviewers": users, "team_reviewers": teams })),
    )
    .await?;
    Ok(Value::Null)
}

/// `pullRequests.setLabels`: GitHub adds labels in one call and removes them one at a time.
pub async fn set_labels(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("setLabels", detail);
    let (owner, name) = target.owner_and_name()?;
    let labels = fields
        .trimmed_list("labels", 1, CHANGE_BATCH_LIMIT)
        .map_err(invalid)?;
    let applied = fields.required_flag("applied").map_err(invalid)?;
    let issue = format!("repos/{owner}/{name}/issues/{}/labels", target.number);
    if applied {
        gh::rest(
            credential,
            "setLabels",
            "POST",
            &issue,
            Some(json!({ "labels": labels })),
        )
        .await?;
        return Ok(Value::Null);
    }
    for label in &labels {
        gh::rest(
            credential,
            "setLabels",
            "DELETE",
            &format!("{issue}/{}", encode_component(label)),
            None,
        )
        .await?;
    }
    Ok(Value::Null)
}

/// `encodeURIComponent` over the bytes of one path component.
fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `pullRequests.submitReview`.
pub async fn submit_review(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("submitReview", detail);
    let (owner, name) = target.owner_and_name()?;
    let expected_head = fields
        .optional_trimmed("expectedHeadSha")
        .map_err(invalid)?;
    let verdict = fields
        .required_literal("verdict", &["comment", "approve", "request-changes"])
        .map_err(invalid)?;
    let body = fields.required_body("body", 65_536).map_err(invalid)?;
    let drafts = fields.items("comments", 0, usize::MAX).map_err(invalid)?;
    let mut comments: Vec<Value> = Vec::with_capacity(drafts.len());
    for draft in &drafts {
        let path = draft.trimmed("path").map_err(invalid)?;
        draft.optional_trimmed("oldPath").map_err(invalid)?;
        let end = review_position(draft, "position")?
            .ok_or_else(|| invalid(draft.invalid("position", "a review position")))?;
        let start = review_position(draft, "startPosition")?;
        let draft_body = draft.comment_body("body").map_err(invalid)?;
        let mut entry = Map::new();
        entry.insert("path".to_owned(), json!(path));
        // GitHub refuses a start that is the end itself, so a one-line range is sent as one line.
        if let Some((line, side)) = start.filter(|start| *start != end) {
            entry.insert("start_line".to_owned(), json!(line));
            entry.insert("start_side".to_owned(), json!(side));
        }
        entry.insert("line".to_owned(), json!(end.0));
        entry.insert("side".to_owned(), json!(end.1));
        entry.insert("body".to_owned(), json!(draft_body));
        comments.push(Value::Object(entry));
    }
    let mut submission = Map::new();
    if let Some(sha) = expected_head {
        submission.insert("commit_id".to_owned(), json!(sha));
    }
    submission.insert(
        "event".to_owned(),
        json!(match verdict {
            "approve" => "APPROVE",
            "request-changes" => "REQUEST_CHANGES",
            _ => "COMMENT",
        }),
    );
    submission.insert("body".to_owned(), json!(body));
    submission.insert("comments".to_owned(), Value::Array(comments));
    gh::rest(
        credential,
        "submitReview",
        "POST",
        &format!("repos/{owner}/{name}/pulls/{}/reviews", target.number),
        Some(Value::Object(submission)),
    )
    .await?;
    Ok(Value::Null)
}

/// `gitHubReviewPosition`: which line and which side of the diff a draft comment sits on.
fn review_position(draft: &Payload<'_>, key: &str) -> Result<Option<(u64, &'static str)>, Value> {
    let invalid = |detail: String| errors::invalid_payload("submitReview", detail);
    let Some(position) = draft.object(key).map_err(invalid)? else {
        return Ok(None);
    };
    let line = |field: &str| {
        position
            .required_integer(field, 1, u64::MAX)
            .map_err(invalid)
    };
    let kind = position
        .required_literal("kind", &["added", "deleted", "context"])
        .map_err(invalid)?;
    Ok(Some(match kind {
        "added" => (line("newLine")?, "RIGHT"),
        "deleted" => (line("oldLine")?, "LEFT"),
        _ => {
            let old_line = line("oldLine")?;
            let new_line = line("newLine")?;
            match position
                .required_literal("side", &["left", "right"])
                .map_err(invalid)?
            {
                "left" => (old_line, "LEFT"),
                _ => (new_line, "RIGHT"),
            }
        }
    }))
}

/// `pullRequests.runAction`.
pub async fn run_action(
    target: &Target,
    credential: &Credential,
    fields: &Payload<'_>,
) -> Result<Value, Value> {
    let invalid = |detail: String| errors::invalid_payload("runPullRequestAction", detail);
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
    let stack_number = fields
        .integer("stackNumber", 1, u64::MAX)
        .map_err(invalid)?;
    let merge_method = fields
        .literal("mergeMethod", &["merge", "squash", "rebase"])
        .map_err(invalid)?
        .unwrap_or("merge");
    let update_method = fields
        .literal("updateMethod", &["merge", "rebase"])
        .map_err(invalid)?
        .unwrap_or("merge");
    let expected_head = fields
        .optional_trimmed("expectedHeadSha")
        .map_err(invalid)?;
    if let Some(heads) = fields.array("expectedStackHeads").map_err(invalid)?
        && heads.len() > 100
    {
        return Err(invalid(
            fields.invalid("expectedStackHeads", "at most 100 entries"),
        ));
    }
    let with_summary = fields.get("replyWithSummary") == Some(&json!(true));
    // A native stack is the orchestration engine's own feature; this port advertises none, so a
    // stack-scoped action is refused rather than silently run on the one layer named.
    if stack_number.is_some() && action != "disable-auto-merge" {
        return Err(errors::operation(
            "runPullRequestAction",
            "Stack-wide actions are not available on this server.",
        ));
    }
    let summary = |raw: Option<&Value>| match raw.filter(|value| !value.is_null()) {
        None => Value::Null,
        Some(raw) => convert::action_summary(
            raw,
            &target.project.provider,
            &target.project.id,
            &target.repository,
            reads::observed_at(),
        )
        .unwrap_or(Value::Null),
    };
    let reply = |data: &Value, field: &str| {
        if !with_summary {
            return Value::Null;
        }
        summary(
            data.get(field)
                .and_then(|payload| payload.get("pullRequest")),
        )
    };
    match action {
        "delete-branch" => return delete_branch(target, credential).await,
        "approve-workflows" => return approve_workflows(target, credential).await,
        "revert" => {
            let pull_request_id = node_id(target, credential, "revertPullRequest").await?;
            gh::graphql(
                credential,
                "revertPullRequest",
                graphql::REVERT_PULL_REQUEST,
                json!({ "pullRequestId": pull_request_id }),
            )
            .await?;
            return Ok(Value::Null);
        }
        "ready" | "draft" | "close" | "reopen" | "disable-auto-merge" => {
            let pull_request_id = node_id(target, credential, "runPullRequestAction").await?;
            let (document, field) = match action {
                "ready" => (
                    graphql::MARK_READY_FOR_REVIEW,
                    "markPullRequestReadyForReview",
                ),
                "draft" => (graphql::CONVERT_TO_DRAFT, "convertPullRequestToDraft"),
                "close" => (graphql::CLOSE_PULL_REQUEST, "closePullRequest"),
                "reopen" => (graphql::REOPEN_PULL_REQUEST, "reopenPullRequest"),
                _ if stack_number.is_some() => (
                    graphql::DISABLE_STACK_AUTO_MERGE,
                    "disablePullRequestAutoMerge",
                ),
                _ => (graphql::DISABLE_AUTO_MERGE, "disablePullRequestAutoMerge"),
            };
            let data = gh::graphql(
                credential,
                "runPullRequestAction",
                &graphql::with_summary(document),
                json!({ "pullRequestId": pull_request_id }),
            )
            .await?;
            return Ok(reply(&data, field));
        }
        _ => {}
    }
    // Fresh head and merge-queue state decide the mutation's revision and its route.
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "runPullRequestAction",
        graphql::ACTION_STATE,
        json!({
            "owner": owner,
            "name": name,
            "number": target.number,
            "headRef": format!("refs/pull/{}/head", target.number),
        }),
    )
    .await?;
    let state = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            errors::not_found("runPullRequestAction", "GitHub has no such change request.")
        })?;
    let pull_request_id = convert::trimmed(state.get("id")).ok_or_else(|| {
        errors::operation(
            "runPullRequestAction",
            "GitHub's answer was missing the change request's id.",
        )
    })?;
    let head_oid = convert::trimmed(state.get("headRefOid")).unwrap_or_default();
    if action == "update-branch" {
        let behind = state
            .get("baseRef")
            .filter(|value| !value.is_null())
            .and_then(|base| base.get("compare"))
            .filter(|value| !value.is_null())
            .and_then(|compare| compare.get("behindBy"))
            .and_then(Value::as_u64);
        if behind == Some(0) {
            return Ok(Value::Null);
        }
        let data = gh::graphql(
            credential,
            "runPullRequestAction",
            &graphql::with_summary(graphql::UPDATE_PULL_REQUEST_BRANCH),
            json!({
                "pullRequestId": pull_request_id,
                "expectedHeadOid": head_oid,
                "updateMethod": if update_method == "rebase" { "REBASE" } else { "MERGE" },
            }),
        )
        .await?;
        return Ok(reply(&data, "updatePullRequestBranch"));
    }
    let merge_state = state
        .get("mergeStateStatus")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_uppercase();
    // A merge queue always arms auto-merge, and a change request that became ready since the page
    // loaded merges at once, as `gh pr merge --auto` does.
    let auto = state.get("isMergeQueueEnabled").and_then(Value::as_bool) == Some(true)
        || (action == "enable-auto-merge"
            && !IMMEDIATELY_MERGEABLE.contains(&merge_state.as_str()));
    let mut input = Map::new();
    input.insert("pullRequestId".to_owned(), json!(pull_request_id));
    input.insert(
        "mergeMethod".to_owned(),
        json!(match merge_method {
            "squash" => "SQUASH",
            "rebase" => "REBASE",
            _ => "MERGE",
        }),
    );
    if let Some(sha) = expected_head {
        input.insert("expectedHeadOid".to_owned(), json!(sha));
    }
    let (document, field) = if auto {
        (graphql::ENABLE_AUTO_MERGE, "enablePullRequestAutoMerge")
    } else {
        (graphql::MERGE_PULL_REQUEST, "mergePullRequest")
    };
    let data = gh::graphql(
        credential,
        "runPullRequestAction",
        &graphql::with_summary(document),
        json!({ "input": Value::Object(input) }),
    )
    .await?;
    Ok(reply(&data, field))
}

/// `GitHubBranchDeletionRefusedError`, which the service reports as a typed operation failure.
fn deletion_refused(reason: &str) -> Value {
    errors::operation(
        "deletePullRequestBranch",
        match reason {
            "stack" => "A stack's branches are not deleted one at a time.",
            "open-pr" => "The change request is still open, so its branch stays.",
            "unsafe-branch" => "That branch is the repository's default or its own base.",
            "head-changed" => "The branch has moved on since it was read.",
            _ => "GitHub did not say where the branch lives.",
        },
    )
}

/// The `delete-branch` action, which refuses every branch it cannot prove is the merged head.
async fn delete_branch(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let data = gh::graphql(
        credential,
        "deletePullRequestBranch",
        graphql::BRANCH_TO_DELETE,
        json!({ "owner": owner, "name": name, "number": target.number }),
    )
    .await?;
    let branch = data
        .get("repository")
        .and_then(|repository| repository.get("pullRequest"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            errors::not_found(
                "deletePullRequestBranch",
                "GitHub has no such change request.",
            )
        })?;
    if branch.get("state").and_then(Value::as_str) == Some("OPEN") {
        return Err(deletion_refused("open-pr"));
    }
    let repository_id = branch
        .get("headRepository")
        .filter(|value| !value.is_null())
        .and_then(|repository| convert::trimmed(repository.get("id")));
    let head_name = convert::trimmed(branch.get("headRefName"));
    let head_oid = convert::trimmed(branch.get("headRefOid"));
    let (Some(repository_id), Some(head_name), Some(head_oid)) =
        (repository_id, head_name, head_oid)
    else {
        return Err(deletion_refused("source-unavailable"));
    };
    if Some(head_name.as_str()) == convert::trimmed(branch.get("baseRefName")).as_deref() {
        return Err(deletion_refused("unsafe-branch"));
    }
    let reference = format!("refs/heads/{head_name}");
    let source = gh::graphql(
        credential,
        "deletePullRequestBranch",
        graphql::SOURCE_BRANCH,
        json!({ "repositoryId": repository_id, "ref": reference }),
    )
    .await?;
    let node = source
        .get("node")
        .filter(|value| !value.is_null())
        .filter(|node| node.get("__typename").and_then(Value::as_str) == Some("Repository"))
        .ok_or_else(|| deletion_refused("source-unavailable"))?;
    let Some(reference_node) = node.get("ref").filter(|value| !value.is_null()) else {
        // The branch is already gone, which is what the caller asked for.
        return Ok(Value::Null);
    };
    let default_branch = node
        .get("defaultBranchRef")
        .filter(|value| !value.is_null())
        .and_then(|default| convert::trimmed(default.get("name")));
    match default_branch {
        None => return Err(deletion_refused("unsafe-branch")),
        Some(default) if default == head_name => return Err(deletion_refused("unsafe-branch")),
        Some(_) => {}
    }
    let at = reference_node
        .get("target")
        .filter(|value| !value.is_null())
        .and_then(|target| convert::trimmed(target.get("oid")));
    if at.as_deref() != Some(head_oid.as_str()) {
        return Err(deletion_refused("head-changed"));
    }
    gh::graphql(
        credential,
        "deletePullRequestBranch",
        graphql::DELETE_PULL_REQUEST_BRANCH,
        json!({
            "input": {
                "repositoryId": repository_id,
                "refUpdates": [{
                    "name": reference,
                    "beforeOid": head_oid,
                    "afterOid": "0000000000000000000000000000000000000000",
                }],
            },
        }),
    )
    .await?;
    Ok(Value::Null)
}

/// The `approve-workflows` action: each run that waits for approval on this change request's own
/// head, re-read before each approval so a head that moves stops the rest.
async fn approve_workflows(target: &Target, credential: &Credential) -> Result<Value, Value> {
    let (owner, name) = target.owner_and_name()?;
    let head = head_of(target, credential).await?;
    let runs = runs_awaiting_approval(credential, owner, name, &head).await?;
    for run in &runs {
        let now = head_of(target, credential).await?;
        if now != head {
            return Err(errors::operation(
                "approveWorkflowRun",
                "The change request's head commit moved while the runs were being approved.",
            ));
        }
        let still = runs_awaiting_approval(credential, owner, name, &head).await?;
        if !still.contains(run) {
            continue;
        }
        gh::rest(
            credential,
            "approveWorkflowRun",
            "POST",
            &format!("repos/{owner}/{name}/actions/runs/{run}/approve"),
            None,
        )
        .await?;
    }
    Ok(Value::Null)
}

/// The head this change request's workflow runs must belong to: its commit, its branch and the
/// owner of the repository the branch lives in.
async fn head_of(
    target: &Target,
    credential: &Credential,
) -> Result<(String, String, String), Value> {
    let (owner, name) = target.owner_and_name()?;
    let pull = gh::rest(
        credential,
        "approveWorkflowRun",
        "GET",
        &format!("repos/{owner}/{name}/pulls/{}", target.number),
        None,
    )
    .await?;
    let side = pull.get("head").filter(|value| !value.is_null());
    let sha = side.and_then(|side| convert::trimmed(side.get("sha")));
    let branch = side.and_then(|side| convert::trimmed(side.get("ref")));
    let repository_owner = side
        .and_then(|side| side.get("repo"))
        .filter(|value| !value.is_null())
        .and_then(|repository| repository.get("owner"))
        .filter(|value| !value.is_null())
        .and_then(|owner| convert::trimmed(owner.get("login")));
    match (sha, branch, repository_owner) {
        (Some(sha), Some(branch), Some(owner)) => Ok((sha, branch, owner.to_lowercase())),
        _ => Err(errors::operation(
            "approveWorkflowRun",
            "GitHub did not say which commit the change request points at.",
        )),
    }
}

async fn runs_awaiting_approval(
    credential: &Credential,
    owner: &str,
    name: &str,
    head: &(String, String, String),
) -> Result<Vec<u64>, Value> {
    let listed = gh::rest(
        credential,
        "approveWorkflowRun",
        "GET",
        &format!("repos/{owner}/{name}/actions/runs?status=action_required&per_page=100"),
        None,
    )
    .await?;
    let (sha, branch, repository_owner) = head;
    Ok(listed
        .get("workflow_runs")
        .and_then(Value::as_array)
        .map(|runs| {
            runs.iter()
                .filter(|run| {
                    convert::trimmed(run.get("head_sha")).as_deref() == Some(sha.as_str())
                        && convert::trimmed(run.get("head_branch")).as_deref()
                            == Some(branch.as_str())
                        && run
                            .get("head_repository")
                            .filter(|value| !value.is_null())
                            .and_then(|repository| repository.get("owner"))
                            .filter(|value| !value.is_null())
                            .and_then(|owner| convert::trimmed(owner.get("login")))
                            .map(|login| login.to_lowercase())
                            .as_deref()
                            == Some(repository_owner.as_str())
                })
                .filter_map(|run| run.get("id").and_then(Value::as_u64))
                .collect()
        })
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(value: &Value) -> Payload<'_> {
        Payload::new("pullRequests.submitReview", value).expect("an object")
    }

    #[test]
    fn an_added_line_is_commented_on_the_right_side() {
        let draft = json!({ "position": { "kind": "added", "newLine": 12 } });
        let found = review_position(&payload(&draft), "position").expect("decodes");
        assert_eq!(found, Some((12, "RIGHT")));
    }

    #[test]
    fn a_deleted_line_is_commented_on_the_left_side() {
        let draft = json!({ "position": { "kind": "deleted", "oldLine": 4 } });
        let found = review_position(&payload(&draft), "position").expect("decodes");
        assert_eq!(found, Some((4, "LEFT")));
    }

    #[test]
    fn a_context_line_takes_the_line_of_the_side_it_names() {
        let draft = json!({
            "position": { "kind": "context", "oldLine": 3, "newLine": 9, "side": "left" },
        });
        let found = review_position(&payload(&draft), "position").expect("decodes");
        assert_eq!(found, Some((3, "LEFT")));
    }

    #[test]
    fn a_missing_start_position_is_absent_rather_than_an_error() {
        let draft = json!({ "position": { "kind": "added", "newLine": 1 } });
        assert_eq!(
            review_position(&payload(&draft), "startPosition").expect("decodes"),
            None
        );
    }

    #[test]
    fn a_label_is_percent_encoded_for_its_delete_path() {
        assert_eq!(encode_component("needs triage"), "needs%20triage");
        assert_eq!(encode_component("bug/urgent"), "bug%2Furgent");
    }

    #[test]
    fn only_the_states_that_merge_at_once_skip_auto_merge() {
        assert!(IMMEDIATELY_MERGEABLE.contains(&"CLEAN"));
        assert!(!IMMEDIATELY_MERGEABLE.contains(&"BLOCKED"));
    }
}
