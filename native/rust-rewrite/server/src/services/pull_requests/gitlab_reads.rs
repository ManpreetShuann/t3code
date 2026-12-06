//! Every GitLab merge request read: `GitLabPullRequestProvider`'s own reads over the glab
//! transport, shaped by `gitlab_json`.

use serde_json::{Map, Value, json};

use super::json as shape;
use crate::services::pull_requests::decode::{FilterOptionsInput, ListInput};
use crate::services::pull_requests::gitlab::{self, Where};
use crate::services::pull_requests::projects::{Project, Target};
use crate::services::pull_requests::{convert, errors};
use crate::services::source_control::gitlab::api::{self, Failure};

/// `CONVERSATION_PAGES`: how many pages of notes or discussions one activity read covers.
const CONVERSATION_PAGES: u32 = 10;
/// `COMMIT_PAGE_SIZE`.
const COMMIT_PAGE_SIZE: usize = 100;
/// `REFERENCE_PAGE_SIZE`.
const REFERENCE_PAGE_SIZE: usize = 20;

fn failed(operation: &str, error: Failure) -> Value {
    gitlab::failure(operation, &error)
}

/// A read the original recovers from: an optional endpoint may lose part of an answer, but an
/// unusable CLI, account or throttled host must still reach the caller.
fn recover<T>(operation: &str, outcome: Result<T, Failure>, fallback: T) -> Result<T, Value> {
    match outcome {
        Ok(value) => Ok(value),
        Err(error) if error.optional() => Ok(fallback),
        Err(error) => Err(failed(operation, error)),
    }
}

/// One merge request as REST answers it, with the fields a detail needs.
async fn merge_request(operation: &str, at: &Where<'_>, diverged: bool) -> Result<Value, Value> {
    let path = format!(
        "{}?{}",
        at.path(),
        api::query(&[
            ("with_labels_details", "true".to_owned()),
            ("include_diverged_commits_count", diverged.to_string()),
        ])
    );
    let raw = api::get(at.host, &path)
        .await
        .map_err(|error| failed(operation, error))?;
    if !raw.is_object() {
        return Err(errors::not_found(
            operation,
            "GitLab has no such merge request.",
        ));
    }
    Ok(raw)
}

fn missing_field(operation: &str) -> Value {
    errors::operation(operation, "GitLab's answer was missing a required field.")
}

/// One GraphQL read against a merge request, which every extra read of a detail is.
async fn graphql_one(operation: &str, at: &Where<'_>, query: &str) -> Result<Value, Value> {
    api::graphql(
        at.host,
        query,
        json!({ "fullPath": at.repository, "iid": at.number.to_string() }),
    )
    .await
    .map_err(|error| failed(operation, error))
}

/// `pullRequests.routingIdentity` for a host whose projects are GitLab's.
pub async fn routing_identity(host: &str) -> Result<Value, Value> {
    let (account_id, viewer) = identity("routeIdentity", host).await?;
    Ok(json!({
        "accountId": account_id,
        "host": host,
        "provider": gitlab::KIND,
        "viewer": viewer,
    }))
}

/// The signed-in account on a host, as `glab api user` answers it.
pub async fn identity(operation: &str, host: &str) -> Result<(String, String), Value> {
    let user = api::get(host, "user")
        .await
        .map_err(|error| failed(operation, error))?;
    shape::viewer_identity(&user)
        .ok_or_else(|| errors::operation(operation, "The signed-in account could not be verified."))
}

/// `pullRequests.routing`.
pub async fn routing(target: &Target) -> Result<Value, Value> {
    let (account_id, viewer) = identity("routeIdentity", &target.host).await?;
    Ok(json!({
        "accountId": account_id,
        "host": target.host,
        "provider": gitlab::KIND,
        "viewer": viewer,
        "projectTitle": target.project.title,
        "workspaceRoot": target.project.root.to_string_lossy(),
    }))
}

/// The line counts REST leaves out, read for one merge request.
async fn line_counts(operation: &str, at: &Where<'_>) -> Result<Option<(u64, u64)>, Value> {
    let data = api::graphql(
        at.host,
        shape::STATS_QUERY,
        json!({ "fullPath": at.repository, "iids": [at.number.to_string()] }),
    )
    .await;
    let data = recover(operation, data, Value::Null)?;
    Ok(shape::stats(&data)
        .into_iter()
        .find(|(iid, _, _)| *iid == at.number)
        .map(|(_, additions, deletions)| (additions, deletions)))
}

/// The approval and pipeline state of one merge request, which REST does not report.
async fn list_state(operation: &str, at: &Where<'_>) -> Result<shape::ListState, Value> {
    let data = api::graphql(
        at.host,
        shape::LIST_STATES_QUERY,
        json!({ "fullPath": at.repository, "iids": [at.number.to_string()] }),
    )
    .await;
    let data = recover(operation, data, Value::Null)?;
    Ok(shape::list_states(&data)
        .into_iter()
        .find(|(iid, _)| *iid == at.number)
        .map(|(_, state)| state)
        .unwrap_or_default())
}

/// The counts and the review decision a summary or a listed row carries beyond REST.
fn with_counts(built: &mut Map<String, Value>, counts: Option<(u64, u64)>) {
    if let Some((additions, deletions)) = counts {
        built.insert("additions".to_owned(), json!(additions));
        built.insert("deletions".to_owned(), json!(deletions));
    }
}

/// `pullRequests.summary`.
pub async fn summary(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let raw = merge_request("summary", &at, false).await?;
    let counts = line_counts("summary", &at).await?;
    let state = list_state("summary", &at).await?;
    let mut built = shape::summary(
        &raw,
        &target.project.id,
        &target.repository,
        gitlab::observed_at(),
        state.review_decision.flatten(),
    )
    .and_then(|summary| summary.as_object().cloned())
    .ok_or_else(|| missing_field("summary"))?;
    with_counts(&mut built, counts);
    if let Some(checks) = state.checks_state {
        built.insert("checksState".to_owned(), json!(checks));
    }
    Ok(Value::Object(built))
}

/// `pullRequests.preview`.
pub async fn preview(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let raw = merge_request("preview", &at, false).await?;
    shape::preview(
        &raw,
        &target.project.id,
        &target.repository,
        gitlab::observed_at(),
    )
    .ok_or_else(|| missing_field("preview"))
}

/// The checks of a merge request: its own pipeline, or the stages of that pipeline when the host
/// reports every one of them.
async fn checks_of(operation: &str, at: &Where<'_>, raw: &Value) -> Result<Vec<Value>, Value> {
    let own = shape::pipeline_check(raw);
    if own.is_empty() {
        return Ok(own);
    }
    let data = api::graphql(
        at.host,
        shape::PIPELINE_STAGES_QUERY,
        json!({ "fullPath": at.repository, "iid": at.number.to_string() }),
    )
    .await;
    // Best-effort: an unanswered stage read keeps the merge request's single pipeline check.
    let data = recover(operation, data, Value::Null)?;
    Ok(shape::pipeline_stage_checks(&data, &at.origin()).unwrap_or(own))
}

/// `pullRequests.checks`.
pub async fn checks(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let raw = merge_request("checks", &at, false).await?;
    let checks = checks_of("checks", &at, &raw).await?;
    Ok(json!({
        "observedAt": gitlab::observed_at(),
        "state": shape::state(&raw),
        "checks": checks,
    }))
}

/// The head commit alone, which the review guide reports as `currentHeadSha`.
pub async fn head_sha(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let raw = merge_request("reviewGuide", &at, false).await?;
    Ok(raw
        .get("sha")
        .and_then(Value::as_str)
        .map(|sha| json!(sha.trim()))
        .unwrap_or(Value::Null))
}

/// `pullRequests.detail`.
pub async fn detail(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let raw = merge_request("detail", &at, true).await?;
    let (_, viewer) = identity("detail", &target.host).await?;
    let counts = line_counts("detail", &at).await?;
    let checks = checks_of("detail", &at, &raw).await?;
    let project = api::get(&target.host, &format!("{}?license=false", at.project())).await;
    let merge_capabilities = shape::merge_capabilities(&recover("detail", project, Value::Null)?);
    // Best-effort: a permission read the host refuses leaves the narrower answer, which is that
    // the reader may not do it.
    let labels = graphql_one("detail", &at, shape::LABEL_PERMISSION_QUERY).await;
    let can_edit_labels =
        shape::can_edit_labels(&recover("detail", labels.map_err(as_failure), Value::Null)?);
    let open = shape::state(&raw) == "open";
    // Only a closed or merged merge request offers its branch for deletion, and only an open
    // fork's has maintainer edits to change, so each extra read is skipped elsewhere.
    let (can_delete_branch, maintainer_edits) = if open {
        let forked = raw.get("maintainerCanModify").is_some()
            || raw
                .get("source_project_id")
                .and_then(Value::as_i64)
                .zip(raw.get("target_project_id").and_then(Value::as_i64))
                .is_some_and(|(source, target)| source != target);
        if !forked {
            (false, false)
        } else {
            let data = graphql_one("detail", &at, shape::MAINTAINER_EDITS_QUERY).await;
            (
                false,
                shape::maintainer_edits(&recover("detail", data.map_err(as_failure), Value::Null)?),
            )
        }
    } else {
        let data = graphql_one("detail", &at, shape::SOURCE_BRANCH_QUERY).await;
        let data = recover("detail", data.map_err(as_failure), Value::Null)?;
        (
            shape::source_branch(&data).is_some_and(|source| source.can_delete),
            false,
        )
    };
    let can_merge = raw
        .get("user")
        .filter(|value| !value.is_null())
        .and_then(|user| user.get("can_merge"))
        .and_then(Value::as_bool)
        != Some(false);
    let permissions = shape::viewer_permissions(
        can_merge,
        can_delete_branch,
        Some(maintainer_edits),
        can_edit_labels,
    );
    let root = target.project.root.to_string_lossy();
    let origin = shape::Origin {
        project_id: &target.project.id,
        project_title: &target.project.title,
        workspace_root: &root,
        host: &target.host,
        repository: &target.repository,
        viewer: &viewer,
        observed_at: gitlab::observed_at(),
    };
    let diverged = raw.get("diverged_commits_count").and_then(Value::as_u64);
    let mut built = shape::detail(
        &raw,
        &origin,
        checks,
        merge_capabilities,
        permissions,
        diverged,
    )
    .and_then(|detail| detail.as_object().cloned())
    .ok_or_else(|| errors::not_found("detail", "GitLab has no such merge request."))?;
    with_counts(&mut built, counts);
    Ok(Value::Object(built))
}

/// A typed error that came back from a GraphQL read, read back as a failure so the optional reads
/// above can treat it as one.
fn as_failure(error: Value) -> Failure {
    use crate::services::source_control::gitlab::api::Kind;
    let detail = error
        .get("detail")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let kind = match error.get("reason").and_then(Value::as_str) {
        Some("cli-missing") => Kind::Missing,
        Some("cli-unauthenticated") => Kind::Unauthenticated,
        _ => Kind::Failed,
    };
    Failure::new(kind, detail)
}

/// `pullRequests.activity`.
pub async fn activity(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let (_, viewer) = identity("activity", &target.host).await?;
    let detail = merge_request("activity", &at, false).await?;
    let url = detail
        .get("web_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    // Notes, oldest first, which `toComments` reads as the merge request's own remarks.
    let mut notes: Vec<Value> = Vec::new();
    let mut comments_truncated = false;
    for page in 1..=CONVERSATION_PAGES {
        let path = format!(
            "{}/notes?{}",
            at.path(),
            api::query(&[
                ("per_page", shape::PAGE_SIZE.to_string()),
                ("page", page.to_string()),
                ("order_by", "created_at".to_owned()),
                ("sort", "asc".to_owned()),
            ])
        );
        let rows = recover(
            "activity",
            api::get_list(&target.host, &path).await,
            Value::Array(Vec::new()),
        )?;
        let rows = rows.as_array().cloned().unwrap_or_default();
        let full = rows.len() == shape::PAGE_SIZE;
        notes.extend(rows);
        if !full {
            break;
        }
        if page == CONVERSATION_PAGES {
            comments_truncated = true;
        }
    }
    // Discussions, which hold the review threads.
    let mut discussions: Vec<Value> = Vec::new();
    let mut threads_truncated = false;
    for page in 1..=CONVERSATION_PAGES {
        let path = format!(
            "{}/discussions?{}",
            at.path(),
            api::query(&[
                ("per_page", shape::PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ])
        );
        let rows = recover(
            "activity",
            api::get_list(&target.host, &path).await,
            Value::Array(Vec::new()),
        )?;
        let rows = rows.as_array().cloned().unwrap_or_default();
        let full = rows.len() == shape::PAGE_SIZE;
        discussions.extend(rows);
        if !full {
            break;
        }
        if page == CONVERSATION_PAGES {
            threads_truncated = true;
        }
    }
    let path = format!(
        "{}/commits?{}",
        at.path(),
        api::query(&[
            ("per_page", COMMIT_PAGE_SIZE.to_string()),
            ("with_stats", "true".to_owned()),
        ])
    );
    let commit_rows = recover(
        "activity",
        api::get_list(&target.host, &path).await,
        Value::Array(Vec::new()),
    )?;
    // Awards: the merge request's own, and each note's, in pages of a hundred notes.
    let mut own_reactions: Vec<Value> = Vec::new();
    let mut by_note: Map<String, Value> = Map::new();
    let mut cursor: Option<String> = None;
    for page in 0..CONVERSATION_PAGES {
        let data = api::graphql(
            &target.host,
            shape::AWARD_EMOJI_QUERY,
            json!({
                "fullPath": target.repository,
                "iid": target.number.to_string(),
                "cursor": cursor,
            }),
        )
        .await;
        let data = recover("activity", data, Value::Null)?;
        if data.is_null() {
            break;
        }
        let awards = shape::award_page(&data, &viewer);
        if page == 0 {
            own_reactions = awards.own;
        }
        for (id, reactions) in awards.by_note {
            by_note.insert(id, reactions);
        }
        match awards.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let reactions_of = |note_id: &str| {
        by_note
            .get(note_id)
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()))
    };
    let note_url = |id: &str| {
        if url.is_empty() {
            Value::Null
        } else {
            json!(format!("{url}#note_{id}"))
        }
    };
    let mut comments: Vec<Value> = shape::comments(&notes);
    for comment in &mut comments {
        let Some(id) = comment.get("id").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        if let Some(fields) = comment.as_object_mut() {
            fields.insert("url".to_owned(), note_url(&id));
            fields.insert("reactions".to_owned(), reactions_of(&id));
        }
    }
    let threads: Vec<Value> = discussions
        .iter()
        .filter_map(|discussion| shape::review_thread(discussion, &viewer, &reactions_of))
        .collect();
    Ok(json!({
        "author": shape::actor_of(&detail),
        "reviewers": shape::reviewers(&detail),
        "commentCount": comments.len(),
        "comments": comments,
        "commentsTruncated": comments_truncated || threads_truncated,
        "reviewThreadsTruncated": threads_truncated,
        "reviewThreads": threads,
        "reactions": own_reactions,
        "commits": shape::commits(&commit_rows.as_array().cloned().unwrap_or_default()),
    }))
}

/// `pullRequests.threadComments`: GitLab answers a discussion whole, so one read holds every
/// note of the thread and there is never a next page.
pub async fn thread_comments(
    target: &Target,
    thread_id: &str,
    _cursor: &str,
) -> Result<Value, Value> {
    let at = Where::of(target);
    let (_, viewer) = identity("threadComments", &target.host).await?;
    let path = format!("{}/discussions/{}", at.path(), api::encode(thread_id));
    let discussion = api::get(&target.host, &path)
        .await
        .map_err(|error| failed("threadComments", error))?;
    let notes = discussion
        .get("notes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let comments: Vec<Value> = notes
        .iter()
        .filter(|note| note.get("system").and_then(Value::as_bool) != Some(true))
        // The awards of each note come with the activity read, which covers the whole
        // conversation in one request rather than one request per note.
        .filter_map(|note| shape::thread_comment(note, &viewer, Value::Array(Vec::new())))
        .collect();
    Ok(json!({
        "comments": comments,
        "nextCursor": Value::Null,
        "hiddenCount": 0,
    }))
}

/// `pullRequests.changeBreakdown`.
pub async fn change_breakdown(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let data = api::graphql(
        at.host,
        shape::FILE_STATS_QUERY,
        json!({ "fullPath": at.repository, "iid": at.number.to_string() }),
    )
    .await;
    // A host too old for `diffStats` answers nothing, and the raw diff still carries the counts.
    let data = recover("changeBreakdown", data, Value::Null)?;
    if let Some(files) = shape::file_stats(&data) {
        return Ok(convert::change_breakdown(&files));
    }
    let changes = api::get(
        at.host,
        &format!("{}/changes?access_raw_diffs=true", at.path()),
    )
    .await
    .map_err(|error| failed("changeBreakdown", error))?;
    let rows = changes
        .get("changes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Null when the host has more files than one read covers, because a split of part of a change
    // would not add up to the totals shown beside it.
    if rows.is_empty() || changes.get("overflow").and_then(Value::as_bool) == Some(true) {
        return Ok(Value::Null);
    }
    Ok(convert::change_breakdown(&shape::changed_file_stats(&rows)))
}

/// `pullRequests.diffFileContents`.
pub async fn diff_file_contents(
    target: &Target,
    change_type: &str,
    old_path: &str,
    new_path: &str,
    commit: Option<&str>,
) -> Result<Value, Value> {
    let at = Where::of(target);
    let operation = "diffFileContents";
    let (base, head) = match commit {
        None => {
            let raw = merge_request(operation, &at, false).await?;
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
            (sha("base_sha"), sha("head_sha"))
        }
        Some(commit) => {
            if !commit.len().eq(&40) || !commit.chars().all(|digit| digit.is_ascii_hexdigit()) {
                return Err(errors::invalid_payload(
                    operation,
                    "Pass commit as a full commit SHA.".to_owned(),
                ));
            }
            let path = format!("{}/repository/commits/{commit}", at.project());
            let read = api::get(&target.host, &path)
                .await
                .map_err(|error| failed(operation, error))?;
            let parent = read
                .get("parent_ids")
                .and_then(Value::as_array)
                .and_then(|parents| parents.first())
                .and_then(Value::as_str)
                .map(str::to_owned);
            match parent {
                Some(parent) => (parent, commit.to_owned()),
                None if change_type == "new" => (String::new(), commit.to_owned()),
                None => {
                    return Err(errors::operation(
                        operation,
                        "That commit has no parent to compare against.",
                    ));
                }
            }
        }
    };
    let project = at.project();
    let old_contents = if change_type == "new" {
        String::new()
    } else {
        raw_file(&target.host, &project, &base, old_path).await?
    };
    let new_contents = if change_type == "deleted" {
        String::new()
    } else {
        raw_file(&target.host, &project, &head, new_path).await?
    };
    Ok(json!({ "oldContents": old_contents, "newContents": new_contents }))
}

/// One file of the repository at one revision. A merge request read grants no arbitrary read of
/// the repository: only the two sides of a file the change itself touches reach this.
async fn raw_file(host: &str, project: &str, revision: &str, path: &str) -> Result<String, Value> {
    let at = format!(
        "{project}/repository/files/{}/raw?{}",
        api::encode(path),
        api::query(&[("ref", revision.to_owned())])
    );
    api::text(host, &at)
        .await
        .map_err(|error| failed("diffFileContents", error))
}

/// The project's own members, which are the people a merge request may be reviewed by.
async fn project_users(
    operation: &str,
    at: &Where<'_>,
    query: Option<&str>,
) -> Result<(Vec<Value>, bool), Value> {
    let mut pairs = vec![("per_page", shape::PAGE_SIZE.to_string())];
    // GitLab's user search answers nothing under three characters, so shorter text reads the
    // unsearched page, which this driver narrows itself.
    if let Some(query) = query.map(str::trim).filter(|query| query.len() >= 3) {
        pairs.push(("search", query.to_owned()));
    }
    let path = format!("{}/users?{}", at.project(), api::query(&pairs));
    let rows = api::get_list(at.host, &path)
        .await
        .map_err(|error| failed(operation, error))?;
    let rows = rows.as_array().cloned().unwrap_or_default();
    let truncated = rows.len() >= shape::PAGE_SIZE;
    Ok((rows, truncated))
}

fn candidate(person: &Value, id: &str, requested: bool) -> Value {
    let mut built = person.as_object().cloned().unwrap_or_default();
    built.insert("id".to_owned(), json!(id));
    built.insert("kind".to_owned(), json!("user"));
    built.insert("isRequested".to_owned(), json!(requested));
    Value::Object(built)
}

/// `pullRequests.reviewerCandidates`. Merge request reviewers are users; groups belong to
/// approval rules, which this driver does not write.
pub async fn reviewer_candidates(target: &Target, query: Option<&str>) -> Result<Value, Value> {
    let at = Where::of(target);
    let operation = "reviewerCandidates";
    let raw = merge_request(operation, &at, false).await?;
    let (rows, truncated) = project_users(operation, &at, query).await?;
    let author = shape::actor_of(&raw)
        .get("login")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // The reviewers lead, and come from the merge request rather than the users page: that page
    // stops at a hundred, and somebody missing from it could not be taken off.
    let searching = query.is_some_and(|query| !query.trim().is_empty());
    let mut candidates: Vec<Value> = Vec::new();
    let mut listed: Vec<String> = Vec::new();
    if !searching {
        for reviewer in raw
            .get("reviewers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let Some(id) = reviewer.get("id").and_then(Value::as_i64) else {
                continue;
            };
            let person = crate::services::source_control::gitlab::shared::actor(Some(&reviewer));
            if person.is_null() {
                continue;
            }
            listed.push(id.to_string());
            candidates.push(candidate(&person, &id.to_string(), true));
        }
    }
    // Every reviewer id, not only the ones shown above: a reviewer GitLab sent without a username
    // can still turn up on the users page, and must read as requested there.
    let requested: Vec<String> = shape::reviewer_ids(&raw)
        .into_iter()
        .map(|id| id.to_string())
        .collect();
    for row in &rows {
        let Some(id) = row
            .get("id")
            .and_then(Value::as_i64)
            .map(|id| id.to_string())
        else {
            continue;
        };
        let person = crate::services::source_control::gitlab::shared::actor(Some(row));
        if person.is_null() || listed.contains(&id) {
            continue;
        }
        // The author is dropped rather than shown unusable: GitLab refuses to make the person who
        // opened a merge request its reviewer.
        if person.get("login").and_then(Value::as_str) == author.as_deref() {
            continue;
        }
        candidates.push(candidate(&person, &id, requested.contains(&id)));
    }
    Ok(json!({ "candidates": candidates, "truncated": truncated }))
}

/// The project's labels, with the ones this merge request carries marked.
async fn label_rows(
    operation: &str,
    at: &Where<'_>,
    search: Option<&str>,
) -> Result<(Vec<Value>, bool), Value> {
    let mut pairs = vec![
        ("per_page", shape::PAGE_SIZE.to_string()),
        ("with_counts", "false".to_owned()),
        ("include_ancestor_groups", "true".to_owned()),
    ];
    if let Some(search) = search.map(str::trim).filter(|search| !search.is_empty()) {
        pairs.push(("search", search.to_owned()));
    }
    let path = format!("{}/labels?{}", at.project(), api::query(&pairs));
    let rows = api::get_list(at.host, &path)
        .await
        .map_err(|error| failed(operation, error))?;
    let rows = rows.as_array().cloned().unwrap_or_default();
    let truncated = rows.len() >= shape::PAGE_SIZE;
    Ok((rows, truncated))
}

/// One `PullRequestLabel` from a project's own label row.
fn label_entry(row: &Value, applied: bool) -> Option<Value> {
    use crate::services::source_control::gitlab::shared::{field, option_string};
    Some(json!({
        "name": field(row, "name")?,
        "color": option_string(field(row, "color")),
        "description": option_string(field(row, "description")),
        "isApplied": applied,
    }))
}

/// `pullRequests.labelCandidates`.
pub async fn label_candidates(target: &Target) -> Result<Value, Value> {
    let at = Where::of(target);
    let operation = "labelCandidates";
    let raw = merge_request(operation, &at, false).await?;
    let applied: Vec<String> = shape::label_names(&raw);
    let (rows, truncated) = label_rows(operation, &at, None).await?;
    let known: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect();
    // An applied label the project page does not list stays removable.
    let mut candidates: Vec<Value> = applied
        .iter()
        .filter(|name| !known.contains(name))
        .map(|name| {
            json!({
                "name": name,
                "color": Value::Null,
                "description": Value::Null,
                "isApplied": true,
            })
        })
        .collect();
    for row in &rows {
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        // An archived label nobody applied is no longer offered.
        let is_applied = applied.contains(&name);
        if row.get("archived").and_then(Value::as_bool) == Some(true) && !is_applied {
            continue;
        }
        if let Some(entry) = label_entry(row, is_applied) {
            candidates.push(entry);
        }
    }
    Ok(json!({ "candidates": candidates, "truncated": truncated }))
}

/// `pullRequests.filterOptions` against a GitLab project.
pub async fn filter_options(project: &Project, input: &FilterOptionsInput) -> Result<Value, Value> {
    let at = Where {
        host: &project.host,
        repository: &project.repository,
        number: 0,
    };
    let operation = "filterOptions";
    let mut labels: Vec<Value> = Vec::new();
    let mut authors: Vec<Value> = Vec::new();
    let mut references: Vec<Value> = Vec::new();
    let mut truncated = false;
    match input.kind {
        "labels" => {
            let (rows, more) = label_rows(operation, &at, input.query.as_deref()).await?;
            labels = rows
                .iter()
                .filter(|row| row.get("archived").and_then(Value::as_bool) != Some(true))
                .filter_map(|row| {
                    let entry = label_entry(row, false)?;
                    let mut fields = entry.as_object().cloned()?;
                    fields.remove("isApplied");
                    Some(Value::Object(fields))
                })
                .collect();
            truncated = more;
        }
        "authors" => {
            let (rows, more) = project_users(operation, &at, input.query.as_deref()).await?;
            authors = rows
                .iter()
                .map(|row| crate::services::source_control::gitlab::shared::actor(Some(row)))
                .filter(|person| !person.is_null())
                .collect();
            truncated = more;
        }
        _ => {
            // GitLab writes an issue reference with `#` and a merge request's with `!`, so each
            // sigil narrows the search to one kind.
            let query = input.query.clone().unwrap_or_default();
            let exact = query
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|number| *number >= 1);
            let kinds: Vec<(&str, &str)> = match input.sigil {
                Some("#") => vec![("issues", "issue")],
                Some("!") => vec![("merge_requests", "change-request")],
                _ => vec![("issues", "issue"), ("merge_requests", "change-request")],
            };
            for (path, kind) in kinds {
                let mut pairs = vec![
                    ("per_page", REFERENCE_PAGE_SIZE.to_string()),
                    ("order_by", "updated_at".to_owned()),
                    ("sort", "desc".to_owned()),
                ];
                match exact {
                    // A text search cannot match a number, so a numeric query asks for that iid.
                    Some(number) => pairs.push(("iids[]", number.to_string())),
                    None if query.trim().len() >= 3 => {
                        pairs.push(("search", query.trim().to_owned()));
                        pairs.push(("in", "title".to_owned()));
                    }
                    None => {}
                }
                let read = api::get_list(
                    &project.host,
                    &format!("{}/{path}?{}", at.project(), api::query(&pairs)),
                )
                .await;
                // A project with issues turned off answers 403 for them; its merge requests still
                // complete.
                let rows = recover(operation, read, Value::Array(Vec::new()))?;
                for row in rows.as_array().cloned().unwrap_or_default() {
                    if let Some(entry) = shape::reference_candidate(&row, kind) {
                        references.push(entry);
                    }
                }
            }
        }
    }
    Ok(json!({
        "labels": labels,
        "authors": authors,
        "references": references,
        "truncated": truncated,
    }))
}

/// One GitLab project's rows of `pullRequests.list`.
pub async fn list_project(
    project: &Project,
    host: &str,
    viewer: &str,
    input: &ListInput,
    listing: &mut gitlab::Listing,
) {
    let at = Where {
        host,
        repository: &project.repository,
        number: 0,
    };
    let key = format!("{host} {}", project.repository.to_lowercase());
    let page = input
        .cursors
        .iter()
        .find(|(cursor_key, _)| *cursor_key == key)
        .and_then(|(_, value)| value.trim().parse::<u32>().ok())
        .filter(|page| *page >= 1)
        .unwrap_or(1);
    let per_page = (input.limit as usize + 1).min(shape::PAGE_SIZE);
    let mut pairs = vec![
        (
            "state",
            if input.state == "open" {
                "opened".to_owned()
            } else {
                input.state.to_owned()
            },
        ),
        ("order_by", "updated_at".to_owned()),
        ("sort", "desc".to_owned()),
        ("with_labels_details", "true".to_owned()),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    match input.involvement {
        "authored" => pairs.push(("author_username", viewer.to_owned())),
        "reviewing" => pairs.push(("reviewer_username", viewer.to_owned())),
        _ => {}
    }
    if let Some(query) = input
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    {
        pairs.push(("search", query.to_owned()));
    }
    if let Some(filters) = input.filters.as_ref() {
        // GitLab's `labels` asks for every label it names, so only groups of one go to it; a
        // group of alternatives is left for the family's own filter to narrow. A comma would
        // split a name in two, and `None` and `Any` mean unlabeled and labeled to GitLab.
        let listable = |name: &String| {
            !name.contains(',')
                && !matches!(name.trim().to_ascii_lowercase().as_str(), "none" | "any")
        };
        let required: Vec<String> = filters
            .labels
            .iter()
            .filter(|group| group.len() == 1)
            .flat_map(|group| group.iter().filter(|name| listable(name)).cloned())
            .collect();
        if !required.is_empty() {
            pairs.push(("labels", required.join(",")));
        }
        let excluded: Vec<String> = filters
            .excluded_labels
            .iter()
            .filter(|name| listable(name))
            .cloned()
            .collect();
        if !excluded.is_empty() {
            pairs.push(("not[labels]", excluded.join(",")));
        }
        if let Some(author) = filters
            .author
            .as_deref()
            .filter(|_| input.involvement != "authored")
        {
            let author = if author.eq_ignore_ascii_case("@me") {
                viewer.to_owned()
            } else {
                author.to_owned()
            };
            pairs.push(("author_username", author));
        }
        if let Some(draft) = filters.draft {
            pairs.push(("wip", if draft == "only" { "yes" } else { "no" }.to_owned()));
        }
        match filters.review {
            Some("approved") => pairs.push(("approved_by_usernames[]", "Any".to_owned())),
            Some("none") => pairs.push(("approved_by_ids[]", "None".to_owned())),
            _ => {}
        }
    }
    let path = format!("{}/merge_requests?{}", at.project(), api::query(&pairs));
    let rows = match api::get_list(host, &path).await {
        Ok(rows) => rows.as_array().cloned().unwrap_or_default(),
        Err(error) => {
            let message = if error.detail.trim().is_empty() {
                "Merge requests could not be read.".to_owned()
            } else {
                error.detail.clone()
            };
            listing.errors.push(json!({
                "projectId": project.id,
                "projectTitle": project.title,
                "message": message,
            }));
            return;
        }
    };
    let full = rows.len() >= per_page;
    let observed_at = gitlab::observed_at();
    let origin = shape::Origin {
        project_id: &project.id,
        project_title: &project.title,
        workspace_root: "",
        host,
        repository: &project.repository,
        viewer,
        observed_at,
    };
    let mut entries: Vec<Value> = rows
        .iter()
        .take(input.limit as usize)
        .filter_map(|row| shape::list_entry(row, &origin))
        .collect();
    // REST reports neither the approval state nor the counts, so both are read apart.
    let numbers: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.get("number").and_then(Value::as_u64))
        .map(|number| number.to_string())
        .collect();
    if !numbers.is_empty() {
        let states = api::graphql(
            host,
            shape::LIST_STATES_QUERY,
            json!({ "fullPath": project.repository, "iids": numbers }),
        )
        .await
        .ok()
        .map(|data| shape::list_states(&data))
        .unwrap_or_default();
        for entry in &mut entries {
            let Some(number) = entry.get("number").and_then(Value::as_u64) else {
                continue;
            };
            let Some((_, state)) = states.iter().find(|(iid, _)| *iid == number) else {
                continue;
            };
            let Some(fields) = entry.as_object_mut() else {
                continue;
            };
            if let Some(decision) = state.review_decision {
                fields.insert(
                    "reviewDecision".to_owned(),
                    decision.map_or(Value::Null, |decision| json!(decision)),
                );
            }
            match state.checks_state {
                Some(checks) => {
                    fields.insert("checksState".to_owned(), json!(checks));
                }
                None => {
                    fields.remove("checksState");
                }
            }
        }
    }
    listing.entries.extend(entries);
    if full {
        listing.next_cursors.insert(key, (page + 1).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_graphql_refusal_reads_back_as_the_failure_it_came_from() {
        let unauthenticated = gitlab::failure(
            "detail",
            &Failure::new(
                crate::services::source_control::gitlab::api::Kind::Unauthenticated,
                "x",
            ),
        );
        // An optional read may swallow an ordinary failure, never an unusable account.
        assert!(!as_failure(unauthenticated).optional());
        let refused = errors::operation("detail", "GitLab refused the query.");
        assert!(as_failure(refused).optional());
    }

    #[test]
    fn a_project_label_reads_as_a_candidate() {
        let row = json!({ "name": "bug", "color": "#d9534f", "description": null });
        let entry = label_entry(&row, true).expect("an entry");
        assert_eq!(entry["name"], json!("bug"));
        assert_eq!(entry["color"], json!("#d9534f"));
        assert_eq!(entry["description"], Value::Null);
        assert_eq!(entry["isApplied"], json!(true));
    }
}
