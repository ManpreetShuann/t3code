//! Bitbucket's answers turned into the shapes `packages/contracts/src/pullRequest.ts` declares.
//!
//! Every function here mirrors one in `bitbucketPullRequestJson.ts` (Cloud) or
//! `bitbucketServerPullRequestJson.ts` (Data Center). The two hosts name the same things
//! differently, so each has its own readers and both feed one set of emitters, which write the
//! contract's shapes exactly as `convert.rs` writes them for GitHub.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::convert::{rollup_check_statuses, trimmed};

fn text(raw: &Value, key: &str) -> Option<String> {
    trimmed(raw.get(key))
}

fn nested<'a>(raw: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut at = raw;
    for step in path {
        at = at.get(step)?;
    }
    (!at.is_null()).then_some(at)
}

fn nested_text(raw: &Value, path: &[&str]) -> Option<String> {
    trimmed(nested(raw, path))
}

fn nullable(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}

/// The fields every shape of one change request is built from, whichever host answered.
#[derive(Clone, Debug)]
pub struct Core {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub body: String,
    pub author: Value,
    pub state: &'static str,
    pub is_draft: bool,
    pub head_branch: String,
    pub base_branch: String,
    pub head_sha: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub reviewers: Vec<Value>,
    pub review_decision: Option<&'static str>,
}

// ------------------------------------------------------------------ Bitbucket Cloud

/// `toActor`: Cloud names an account by its nickname, falling back to the display name.
pub fn cloud_actor(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Value::Null;
    };
    let display = text(raw, "display_name");
    let Some(login) = text(raw, "nickname").or_else(|| display.clone()) else {
        return Value::Null;
    };
    json!({
        "login": login,
        "name": nullable(display),
        "avatarUrl": nullable(nested_text(raw, &["links", "avatar", "href"])),
    })
}

/// `toState`: a declined or superseded change request is closed.
pub fn cloud_state(raw: &Value) -> &'static str {
    match text(raw, "state")
        .map(|state| state.to_uppercase())
        .as_deref()
    {
        Some("MERGED") => "merged",
        Some("DECLINED") | Some("SUPERSEDED") => "closed",
        _ => "open",
    }
}

/// The review verdicts the participants of a Cloud change request have given.
fn cloud_review_decision(raw: &Value) -> Option<&'static str> {
    let participants = raw
        .get("participants")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut approved = false;
    for participant in &participants {
        match text(participant, "state")
            .map(|state| state.to_lowercase())
            .as_deref()
        {
            Some("changes_requested") => return Some("changes-requested"),
            Some("approved") => approved = true,
            _ => {}
        }
        if participant.get("approved").and_then(Value::as_bool) == Some(true) {
            approved = true;
        }
    }
    approved.then_some("approved")
}

/// `decodePullRequestJson`: one Cloud change request.
pub fn cloud_core(raw: &Value) -> Option<Core> {
    let state = cloud_state(raw);
    let closed_at = text(raw, "closed_on");
    let reviewers = raw
        .get("reviewers")
        .and_then(Value::as_array)
        .map(|people| {
            people
                .iter()
                .map(|person| cloud_actor(Some(person)))
                .filter(|person| !person.is_null())
                .collect()
        })
        .unwrap_or_default();
    Some(Core {
        number: raw.get("id")?.as_u64()?,
        title: text(raw, "title")?,
        url: nested_text(raw, &["links", "html", "href"]).unwrap_or_default(),
        body: raw
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        author: cloud_actor(raw.get("author")),
        state,
        is_draft: raw.get("draft").and_then(Value::as_bool).unwrap_or(false),
        head_branch: nested_text(raw, &["source", "branch", "name"]).unwrap_or_default(),
        base_branch: nested_text(raw, &["destination", "branch", "name"]).unwrap_or_default(),
        head_sha: nested_text(raw, &["source", "commit", "hash"]),
        created_at: text(raw, "created_on")?,
        updated_at: text(raw, "updated_on").or_else(|| text(raw, "created_on"))?,
        merged_at: (state == "merged").then(|| closed_at.clone()).flatten(),
        closed_at,
        merge_commit_sha: nested_text(raw, &["merge_commit", "hash"]),
        reviewers,
        review_decision: cloud_review_decision(raw),
    })
}

/// `toBuildStatus` of the Cloud mapper.
fn cloud_check_status(raw: &Value) -> &'static str {
    match text(raw, "state")
        .map(|state| state.to_uppercase())
        .as_deref()
    {
        Some("SUCCESSFUL") => "success",
        Some("FAILED") => "failure",
        Some("STOPPED") => "cancelled",
        Some("INPROGRESS") => "pending",
        _ => "neutral",
    }
}

/// `decodeStatusesJson`: the build statuses on a Cloud change request, newest run per key.
pub fn cloud_checks(values: &[Value]) -> Vec<Value> {
    let entries = values
        .iter()
        .filter_map(|status| {
            let name = text(status, "name").or_else(|| text(status, "key"))?;
            let check = json!({
                "name": name,
                "status": cloud_check_status(status),
                "description": nullable(text(status, "description")),
                "url": nullable(text(status, "url")),
            });
            Some((
                check,
                text(status, "key"),
                text(status, "updated_on").or_else(|| text(status, "created_on")),
            ))
        })
        .collect();
    dedupe_checks(entries)
}

/// `decodeCommentsJson`: every Cloud comment that is not deleted, not pending and not empty. One
/// written on a file keeps that path and counts as a review comment, as the original reports it,
/// so the conversation holds both kinds.
pub fn cloud_comments(values: &[Value]) -> Vec<Value> {
    let mut built: Vec<Value> = values
        .iter()
        .filter(|comment| !is_hidden_cloud_comment(comment))
        .filter_map(|comment| {
            let path = nullable(nested_text(comment, &["inline", "path"]));
            Some(json!({
                "id": comment.get("id")?.as_u64()?.to_string(),
                "kind": if path.is_null() { "issue-comment" } else { "review-comment" },
                "author": cloud_actor(comment.get("user")),
                "body": cloud_comment_body(comment),
                "createdAt": text(comment, "created_on")?,
                "url": nullable(nested_text(comment, &["links", "html", "href"])),
                "path": path,
                "reviewState": Value::Null,
            }))
        })
        .collect();
    sort_by_created(&mut built);
    built
}

fn cloud_comment_body(comment: &Value) -> String {
    nested_text(comment, &["content", "raw"]).unwrap_or_default()
}

fn is_hidden_cloud_comment(comment: &Value) -> bool {
    comment.get("deleted").and_then(Value::as_bool) == Some(true)
        || comment.get("pending").and_then(Value::as_bool) == Some(true)
        || cloud_comment_body(comment).trim().is_empty()
}

/// `toReviews`: a Cloud approval is a review with no words, whose id names the participant.
pub fn cloud_reviews(raw: &Value, number: u64) -> Vec<Value> {
    raw.get("participants")
        .and_then(Value::as_array)
        .map(|people| {
            people
                .iter()
                .filter_map(|participant| {
                    // The host's own word for the verdict, kept as it writes it. A participant
                    // who has not voted carries no `participated_on`, and is no review.
                    let verdict = text(participant, "state").or_else(|| {
                        (participant.get("approved").and_then(Value::as_bool) == Some(true))
                            .then(|| "approved".to_owned())
                    })?;
                    let voted_at = text(participant, "participated_on")?;
                    let author = cloud_actor(participant.get("user"));
                    let login = author.get("login")?.as_str()?.to_owned();
                    Some(json!({
                        "id": format!("{number}:{login}"),
                        "kind": "review",
                        "author": author,
                        "body": "",
                        "createdAt": voted_at,
                        "url": Value::Null,
                        "path": Value::Null,
                        "reviewState": verdict,
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `toReviewThreads`: Cloud carries one comment per inline remark, so a thread is the comments
/// that share a root, oldest first.
pub fn cloud_threads(values: &[Value]) -> Vec<Value> {
    let mut roots: Vec<u64> = Vec::new();
    let mut by_root: HashMap<u64, Vec<&Value>> = HashMap::new();
    let mut parents: HashMap<u64, u64> = HashMap::new();
    for comment in values {
        let Some(id) = comment.get("id").and_then(Value::as_u64) else {
            continue;
        };
        if let Some(parent) = nested(comment, &["parent", "id"]).and_then(Value::as_u64) {
            parents.insert(id, parent);
        }
    }
    let root_of = |mut id: u64| {
        for _ in 0..32 {
            match parents.get(&id) {
                Some(parent) => id = *parent,
                None => break,
            }
        }
        id
    };
    for comment in values {
        if is_hidden_cloud_comment(comment) {
            continue;
        }
        let Some(id) = comment.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let root = root_of(id);
        let on_a_file = values.iter().any(|candidate| {
            candidate.get("id").and_then(Value::as_u64) == Some(root)
                && nested(candidate, &["inline", "path"]).is_some()
        });
        if !on_a_file {
            continue;
        }
        if !by_root.contains_key(&root) {
            roots.push(root);
        }
        by_root.entry(root).or_default().push(comment);
    }
    roots
        .into_iter()
        .filter_map(|root| {
            let comments = by_root.get(&root)?;
            let head = comments
                .iter()
                .find(|comment| comment.get("id").and_then(Value::as_u64) == Some(root))
                .copied()
                .or_else(|| comments.first().copied())?;
            let inline = head.get("inline")?;
            let side = if inline.get("to").is_none_or(Value::is_null) {
                "left"
            } else {
                "right"
            };
            let line = inline
                .get("to")
                .and_then(Value::as_u64)
                .or_else(|| inline.get("from").and_then(Value::as_u64));
            let entries: Vec<Value> = comments
                .iter()
                .filter_map(|comment| cloud_thread_comment(comment))
                .collect();
            Some(json!({
                "id": root.to_string(),
                "path": nullable(trimmed(inline.get("path"))),
                "line": line.map_or(Value::Null, |line| json!(line)),
                "side": side,
                "isResolved": nested(head, &["resolution"]).is_some(),
                "isOutdated": head.get("outdated").and_then(Value::as_bool).unwrap_or(false),
                "comments": entries,
            }))
        })
        .collect()
}

/// One comment inside a Cloud review thread.
pub fn cloud_thread_comment(comment: &Value) -> Option<Value> {
    Some(json!({
        "id": comment.get("id")?.as_u64()?.to_string(),
        "author": cloud_actor(comment.get("user")),
        "body": cloud_comment_body(comment),
        "createdAt": text(comment, "created_on")?,
        "url": nullable(nested_text(comment, &["links", "html", "href"])),
    }))
}

/// `decodeCommitsJson`: Cloud lists commits newest first and the page reads oldest first.
pub fn cloud_commits(values: &[Value]) -> Vec<Value> {
    let mut built: Vec<Value> = values
        .iter()
        .filter_map(|commit| {
            let author = cloud_actor(nested(commit, &["author", "user"]));
            Some(json!({
                "oid": text(commit, "hash")?,
                "messageHeadline": commit
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned(),
                "committedDate": text(commit, "date")?,
                "authors": if author.is_null() { json!([]) } else { json!([author]) },
            }))
        })
        .collect();
    built.reverse();
    built
}

/// `decodeDiffStatJson`: the files a Cloud change request touches, with their line counts.
pub fn cloud_diffstat(values: &[Value]) -> Vec<(String, u64, u64)> {
    values
        .iter()
        .filter_map(|entry| {
            let path = nested_text(entry, &["new", "path"])
                .or_else(|| nested_text(entry, &["old", "path"]))?;
            Some((
                path,
                entry
                    .get("lines_added")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                entry
                    .get("lines_removed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            ))
        })
        .collect()
}

/// `decodeRepositoryPermissionJson` for Cloud: admin, write or an unnamed permission can write.
pub fn cloud_can_write(body: &Value) -> bool {
    let Some(first) = body
        .get("values")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
    else {
        return false;
    };
    matches!(
        text(first, "permission")
            .map(|permission| permission.to_lowercase())
            .as_deref(),
        None | Some("admin") | Some("write")
    )
}

// ------------------------------------------------------------------ Bitbucket Data Center

/// `toActor`: Data Center names an account by its user name, falling back to its email address.
pub fn server_actor(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Value::Null;
    };
    let Some(login) = text(raw, "name").or_else(|| text(raw, "emailAddress")) else {
        return Value::Null;
    };
    json!({
        "login": login,
        "name": nullable(text(raw, "displayName")),
        "avatarUrl": Value::Null,
    })
}

/// `toState`: Data Center declines rather than closes.
pub fn server_state(raw: &Value) -> &'static str {
    match text(raw, "state")
        .map(|state| state.to_uppercase())
        .as_deref()
    {
        Some("MERGED") => "merged",
        Some("DECLINED") => "closed",
        _ => "open",
    }
}

fn server_review_decision(raw: &Value) -> Option<&'static str> {
    let mut approved = false;
    for list in ["reviewers", "participants"] {
        for person in raw
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match text(person, "status")
                .map(|status| status.to_uppercase())
                .as_deref()
            {
                Some("NEEDS_WORK") => return Some("changes-requested"),
                Some("APPROVED") => approved = true,
                _ => {}
            }
        }
    }
    approved.then_some("approved")
}

fn millis_to_iso(millis: i64) -> String {
    // The contract carries a date as a string; a host millisecond stamp is written in the shape
    // `new Date(ms).toISOString()` produces, without reaching for a date crate.
    let (seconds, fraction) = (millis.div_euclid(1000), millis.rem_euclid(1000));
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let (mut year, mut remaining) = (1970_i64, days);
    loop {
        let length = if leap(year) { 366 } else { 365 };
        if remaining < length {
            break;
        }
        remaining -= length;
        year += 1;
    }
    while remaining < 0 {
        year -= 1;
        remaining += if leap(year) { 366 } else { 365 };
    }
    let lengths = [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 0;
    while month < 12 && remaining >= lengths[month] {
        remaining -= lengths[month];
        month += 1;
    }
    format!(
        "{year:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{fraction:03}Z",
        month + 1,
        remaining + 1,
        time / 3600,
        (time % 3600) / 60,
        time % 60,
    )
}

const fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn server_time(raw: &Value, key: &str) -> Option<String> {
    match raw.get(key) {
        Some(Value::Number(number)) => number.as_i64().map(millis_to_iso),
        other => trimmed(other),
    }
}

/// `decodePullRequestJson` of the Data Center mapper.
pub fn server_core(raw: &Value, attachment_base: &str) -> Option<Core> {
    let state = server_state(raw);
    let closed_at = server_time(raw, "closedDate");
    let url = nested(raw, &["links", "self"])
        .and_then(Value::as_array)
        .and_then(|links| links.first())
        .and_then(|link| trimmed(link.get("href")))
        .unwrap_or_default();
    let reviewers = raw
        .get("reviewers")
        .and_then(Value::as_array)
        .map(|people| {
            people
                .iter()
                .map(|person| server_actor(person.get("user")))
                .filter(|person| !person.is_null())
                .collect()
        })
        .unwrap_or_default();
    Some(Core {
        number: raw.get("id")?.as_u64()?,
        title: text(raw, "title")?,
        url,
        body: with_attachment_urls(
            raw.get("description").and_then(Value::as_str).unwrap_or(""),
            attachment_base,
        ),
        author: server_actor(nested(raw, &["author", "user"])),
        state,
        is_draft: raw.get("draft").and_then(Value::as_bool).unwrap_or(false),
        head_branch: nested_text(raw, &["fromRef", "displayId"]).unwrap_or_default(),
        base_branch: nested_text(raw, &["toRef", "displayId"]).unwrap_or_default(),
        head_sha: nested_text(raw, &["fromRef", "latestCommit"]),
        created_at: server_time(raw, "createdDate")?,
        updated_at: server_time(raw, "updatedDate").or_else(|| server_time(raw, "createdDate"))?,
        merged_at: (state == "merged").then(|| closed_at.clone()).flatten(),
        closed_at,
        merge_commit_sha: nested_text(raw, &["properties", "mergeCommit", "id"]),
        reviewers,
        review_decision: server_review_decision(raw),
    })
}

/// `withAttachmentUrls`: Data Center writes an attachment as a repository-relative link, which
/// only resolves against the repository's own attachment mount.
pub fn with_attachment_urls(body: &str, base: &str) -> String {
    if base.is_empty() {
        return body.to_owned();
    }
    body.replace("](attachment:", &format!("]({base}/attachments/"))
}

/// `decodeMergeCheckJson`: whether the host says this change request merges, and every veto it
/// reported as a required check that has not passed.
pub fn server_merge_check(body: &Value) -> (&'static str, Vec<Value>) {
    let mergeability = if body.get("conflicted").and_then(Value::as_bool) == Some(true) {
        "conflicting"
    } else if body.get("canMerge").and_then(Value::as_bool) == Some(true) {
        "mergeable"
    } else {
        "unknown"
    };
    let vetoes = body
        .get("vetoes")
        .and_then(Value::as_array)
        .map(|vetoes| {
            vetoes
                .iter()
                .filter_map(|veto| {
                    let summary = text(veto, "summaryMessage");
                    let detail = text(veto, "detailedMessage");
                    let name = summary.clone().or_else(|| detail.clone())?;
                    Some(json!({
                        "name": name,
                        "status": "pending",
                        "description": nullable(detail),
                        "url": Value::Null,
                        "required": true,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    (mergeability, vetoes)
}

/// `toBuildStatus` of the Data Center mapper.
fn server_build_status(raw: &Value) -> &'static str {
    match text(raw, "state")
        .map(|state| state.to_uppercase())
        .as_deref()
    {
        Some("SUCCESSFUL") => "success",
        Some("FAILED") => "failure",
        Some("CANCELLED") => "cancelled",
        Some("INPROGRESS") => "pending",
        _ => "neutral",
    }
}

/// `decodeBuildStatusesJson`: build statuses on one commit, newest run under each key.
pub fn server_checks(values: &[Value]) -> Vec<Value> {
    let entries = values
        .iter()
        .filter_map(|status| {
            let name = text(status, "name").or_else(|| text(status, "key"))?;
            let check = json!({
                "name": name,
                "status": server_build_status(status),
                "description": nullable(text(status, "description")),
                "url": nullable(text(status, "url")),
            });
            Some((check, text(status, "key"), server_time(status, "dateAdded")))
        })
        .collect();
    dedupe_checks(entries)
}

/// `decodeBuildStatsJson`: the rollup state a commit's build counts add up to.
pub fn server_build_stats_state(counts: &Value) -> Option<&'static str> {
    let of = |key: &str| counts.get(key).and_then(Value::as_u64).unwrap_or(0);
    if of("failed") + of("cancelled") > 0 {
        return Some("failing");
    }
    if of("inProgress") + of("unknown") > 0 {
        return Some("pending");
    }
    (of("successful") > 0).then_some("passing")
}

/// `BITBUCKET_SERVER_EMOTICONS`: which reaction the contract's name is on the host.
pub fn server_emoticon(content: &str) -> Option<&'static str> {
    match content {
        "thumbs-up" => Some("thumbsup"),
        "thumbs-down" => Some("thumbsdown"),
        "laugh" => Some("laughing"),
        "hooray" => Some("tada"),
        "confused" => Some("confused"),
        "heart" => Some("heart"),
        "rocket" => Some("rocket"),
        "eyes" => Some("eyes"),
        _ => None,
    }
}

fn server_reaction_name(emoticon: &str) -> Option<&'static str> {
    match emoticon {
        "thumbsup" => Some("thumbs-up"),
        "thumbsdown" => Some("thumbs-down"),
        "laughing" => Some("laugh"),
        "tada" => Some("hooray"),
        "confused" => Some("confused"),
        "heart" => Some("heart"),
        "rocket" => Some("rocket"),
        "eyes" => Some("eyes"),
        _ => None,
    }
}

/// `toReactions`: the reactions a Data Center comment carries, and whether the viewer gave each.
pub fn server_reactions(comment: &Value, viewer: &str) -> Vec<Value> {
    comment
        .get("properties")
        .and_then(|properties| properties.get("reactions"))
        .or_else(|| comment.get("reactions"))
        .and_then(Value::as_array)
        .map(|reactions| {
            reactions
                .iter()
                .filter_map(|reaction| {
                    let name = server_reaction_name(text(reaction, "emoticon")?.as_str())?;
                    let users = reaction
                        .get("users")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let reacted = users.iter().any(|user| {
                        text(user, "name").is_some_and(|login| login.eq_ignore_ascii_case(viewer))
                    });
                    Some(json!({
                        "content": name,
                        "count": users.len().max(1),
                        "viewerReacted": reacted,
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `isTask`: a Data Center comment a reviewer must clear before the merge.
fn is_task(comment: &Value) -> bool {
    text(comment, "severity").map(|severity| severity.to_uppercase()) == Some("BLOCKER".to_owned())
}

fn server_comment_body(comment: &Value) -> String {
    comment
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// One comment of a Data Center thread, with its replies flattened oldest first.
fn flatten_comment<'a>(comment: &'a Value, into: &mut Vec<&'a Value>) {
    into.push(comment);
    for reply in comment
        .get("comments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        flatten_comment(reply, into);
    }
}

fn server_thread_comment(comment: &Value, viewer: &str, pr_url: &str) -> Option<Value> {
    let author = server_actor(comment.get("author"));
    let id = comment.get("id")?.as_u64()?;
    Some(json!({
        "id": id.to_string(),
        "author": author,
        "body": server_comment_body(comment),
        "createdAt": server_time(comment, "createdDate")?,
        "url": if pr_url.is_empty() {
            Value::Null
        } else {
            json!(format!("{pr_url}/overview?commentId={id}"))
        },
        "reactions": server_reactions(comment, viewer),
    }))
}

/// The activity a Data Center change request carries: its conversation comments, the threads on
/// its files, the threads on its overview, and the review verdicts.
pub struct ServerActivity {
    pub comments: Vec<Value>,
    pub review_threads: Vec<Value>,
    pub overview_threads: Vec<Value>,
    pub reviews: Vec<Value>,
}

/// `decodeActivitiesJson`: only a row that added a comment carries one, and a verdict row is a
/// review with no words.
pub fn server_activity(values: &[Value], viewer: &str, pr_url: &str) -> ServerActivity {
    let mut comments: Vec<Value> = Vec::new();
    let mut review_threads: Vec<Value> = Vec::new();
    let mut overview_threads: Vec<Value> = Vec::new();
    let mut reviews: Vec<Value> = Vec::new();
    for row in values {
        let action = text(row, "action")
            .map(|action| action.to_uppercase())
            .unwrap_or_default();
        if action == "APPROVED" || action == "REVIEWED" || action == "UNAPPROVED" {
            let author = server_actor(row.get("user"));
            if let (Some(id), Some(at)) = (
                row.get("id").and_then(Value::as_u64),
                server_time(row, "createdDate"),
            ) && !author.is_null()
            {
                reviews.push(json!({
                    "id": format!("activity:{id}"),
                    "kind": "review",
                    "author": author,
                    "body": "",
                    "createdAt": at,
                    "url": Value::Null,
                    "path": Value::Null,
                    "reviewState": match action.as_str() {
                        "APPROVED" => "approved",
                        "REVIEWED" => "changes_requested",
                        _ => "dismissed",
                    },
                }));
            }
            continue;
        }
        if action != "COMMENTED"
            || text(row, "commentAction").map(|value| value.to_uppercase())
                != Some("ADDED".to_owned())
        {
            continue;
        }
        let Some(comment) = row.get("comment").filter(|value| !value.is_null()) else {
            continue;
        };
        // The original reads the anchor off the root comment; the host also repeats it on the
        // row, which is read only when the comment carries none.
        let anchor = comment
            .get("anchor")
            .or_else(|| row.get("commentAnchor"))
            .filter(|value| !value.is_null());
        // `TO` counts lines in the file as it is now and `FROM` as it was. An anchor naming no
        // side sits on the removed side only when it is on a removed line.
        let file_type = anchor
            .and_then(|anchor| text(anchor, "fileType"))
            .map(|kind| kind.trim().to_uppercase());
        let side = if file_type.as_deref() == Some("FROM")
            || (file_type.as_deref() != Some("TO")
                && anchor
                    .and_then(|anchor| text(anchor, "lineType"))
                    .map(|kind| kind.to_uppercase())
                    == Some("REMOVED".to_owned()))
        {
            "left"
        } else {
            "right"
        };
        let path = anchor.and_then(|anchor| {
            if side == "left" {
                trimmed(anchor.get("srcPath")).or_else(|| trimmed(anchor.get("path")))
            } else {
                trimmed(anchor.get("path"))
            }
        });
        let mut flattened: Vec<&Value> = Vec::new();
        flatten_comment(comment, &mut flattened);
        let entries: Vec<Value> = flattened
            .iter()
            .filter_map(|one| server_thread_comment(one, viewer, pr_url))
            .collect();
        if entries.is_empty() {
            continue;
        }
        let Some(id) = comment.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let resolved = if is_task(comment) {
            text(comment, "state").map(|state| state.to_uppercase()) == Some("RESOLVED".to_owned())
        } else {
            comment
                .get("properties")
                .and_then(|properties| properties.get("threadResolved"))
                .or_else(|| comment.get("threadResolved"))
                .and_then(Value::as_bool)
                == Some(true)
        };
        // The root and every reply are conversation comments as well as the thread's own, as the
        // original reports both; one written on a file keeps that path.
        for one in &flattened {
            let Some(at) = server_time(one, "createdDate") else {
                continue;
            };
            let Some(comment_id) = one.get("id").and_then(Value::as_u64) else {
                continue;
            };
            comments.push(json!({
                "id": comment_id.to_string(),
                "kind": if path.is_none() { "issue-comment" } else { "review-comment" },
                "author": server_actor(one.get("author")),
                "body": server_comment_body(one),
                "createdAt": at,
                "url": if pr_url.is_empty() {
                    Value::Null
                } else {
                    json!(format!("{pr_url}/overview?commentId={comment_id}"))
                },
                "path": nullable(path.clone()),
                "reviewState": Value::Null,
                "reactions": server_reactions(one, viewer),
            }));
        }
        let thread = json!({
            "id": id.to_string(),
            "path": nullable(path.clone()),
            "line": anchor
                .and_then(|anchor| anchor.get("line"))
                .and_then(Value::as_u64)
                .map_or(Value::Null, |line| json!(line)),
            "side": side,
            "isResolved": resolved,
            "isOutdated": anchor
                .and_then(|anchor| anchor.get("orphaned"))
                .and_then(Value::as_bool)
                == Some(true),
            "comments": entries,
        });
        if path.is_some() {
            review_threads.push(thread);
        } else {
            overview_threads.push(thread);
        }
    }
    sort_by_created(&mut comments);
    ServerActivity {
        comments,
        review_threads,
        overview_threads,
        reviews,
    }
}

/// `decodeCommitsJson` of the Data Center mapper: the host lists newest first.
pub fn server_commits(values: &[Value]) -> Vec<Value> {
    let mut built: Vec<Value> = values
        .iter()
        .filter_map(|commit| {
            let author = server_actor(commit.get("author"));
            Some(json!({
                "oid": text(commit, "id")?,
                "messageHeadline": commit
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned(),
                "committedDate": server_time(commit, "authorTimestamp")
                    .or_else(|| server_time(commit, "committerTimestamp"))?,
                "authors": if author.is_null() { json!([]) } else { json!([author]) },
            }))
        })
        .collect();
    built.reverse();
    built
}

/// `decodeChangesPageJson`: the files a Data Center change request touches. The host states no
/// line counts here, so each file is reported with none.
pub fn server_changes(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(|change| {
            nested_text(change, &["path", "toString"])
                .or_else(|| nested_text(change, &["srcPath", "toString"]))
        })
        .collect()
}

/// `decodeUsersPageJson`: everyone a Data Center repository may ask to review.
pub fn server_user_candidate(raw: &Value) -> Option<Value> {
    let name = text(raw, "name")?;
    Some(json!({
        "id": name,
        "kind": "user",
        "login": name,
        "name": nullable(text(raw, "displayName")),
        "avatarUrl": Value::Null,
    }))
}

/// `patchFileStats`: added and deleted line counts per file, read off a unified diff.
pub fn patch_file_stats(patch: &str) -> Vec<(String, u64, u64)> {
    let mut files: Vec<(String, u64, u64)> = Vec::new();
    let mut in_body = false;
    let path_of = |token: &str| {
        let path = token.trim().trim_matches('"');
        path.strip_prefix("a/")
            .or_else(|| path.strip_prefix("b/"))
            .unwrap_or(path)
            .to_owned()
    };
    for line in patch.split('\n') {
        if line.starts_with("diff --git ") {
            files.push((String::new(), 0, 0));
            in_body = false;
            continue;
        }
        let Some(current) = files.last_mut() else {
            continue;
        };
        if !in_body
            && (line.starts_with("--- ") || line.starts_with("+++ "))
            && line != "--- /dev/null"
            && line != "+++ /dev/null"
        {
            current.0 = path_of(&line[4..]);
        } else if line.starts_with("@@") {
            in_body = true;
        } else if in_body && line.starts_with('+') {
            current.1 += 1;
        } else if in_body && line.starts_with('-') {
            current.2 += 1;
        }
    }
    files.retain(|file| !file.0.is_empty());
    files
}

/// `normalizeUnifiedDiff`: Data Center writes `src://` and `dst://` where git writes `a/` and
/// `b/`, and the diff viewer reads git's spelling.
pub fn normalize_unified_diff(patch: &str) -> String {
    let mut in_hunk = false;
    let mut out: Vec<String> = Vec::new();
    for line in patch.split('\n') {
        if line.starts_with("diff --git ") {
            in_hunk = false;
            out.push(line.replace(" src://", " a/").replace(" dst://", " b/"));
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
        }
        if in_hunk {
            out.push(line.to_owned());
            continue;
        }
        out.push(match line {
            line if line.starts_with("--- src://") => format!("--- a/{}", &line[10..]),
            line if line.starts_with("+++ dst://") => format!("+++ b/{}", &line[10..]),
            line if line.starts_with("rename from src://") => {
                format!("rename from {}", &line[18..])
            }
            line if line.starts_with("rename to dst://") => format!("rename to {}", &line[16..]),
            line => line.to_owned(),
        });
    }
    out.join("\n")
}

// ------------------------------------------------------------------ the contract's own shapes

fn sort_by_created(entries: &mut [Value]) {
    entries.sort_by(|left, right| {
        let at = |value: &Value| {
            value
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        at(left).cmp(&at(right))
    });
}

/// `dedupeChecks` and `sortChecks` of `pullRequestChecks.ts`: a rerun replaces the older run of
/// the same check, a name shared across workflows is qualified by its workflow, and a failing
/// check comes first.
pub fn dedupe_checks(entries: Vec<(Value, Option<String>, Option<String>)>) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut newest: HashMap<String, (Value, Option<String>, Option<String>)> = HashMap::new();
    for entry in entries {
        let name = entry
            .0
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let key = format!("{}\u{0}{name}", entry.1.clone().unwrap_or_default());
        match newest.get(&key) {
            Some(kept) if entry.2 < kept.2 => continue,
            Some(_) => {}
            None => order.push(key.clone()),
        }
        newest.insert(key, entry);
    }
    let survivors: Vec<&(Value, Option<String>, Option<String>)> =
        order.iter().filter_map(|key| newest.get(key)).collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for entry in &survivors {
        let name = entry.0.get("name").and_then(Value::as_str).unwrap_or("");
        *counts.entry(name).or_insert(0) += 1;
    }
    let mut checks: Vec<Value> = survivors
        .iter()
        .map(|entry| {
            let workflow = entry.1.clone().unwrap_or_default();
            let name = entry.0.get("name").and_then(Value::as_str).unwrap_or("");
            if workflow.is_empty()
                || workflow == name
                || counts.get(name).copied().unwrap_or(0) <= 1
            {
                return entry.0.clone();
            }
            let mut renamed = entry.0.clone();
            renamed["name"] = json!(format!("{workflow} / {name}"));
            renamed
        })
        .collect();
    let failing = |check: &Value| {
        matches!(
            check.get("status").and_then(Value::as_str),
            Some("failure") | Some("cancelled")
        )
    };
    checks.sort_by_key(|check| u8::from(!failing(check)));
    checks
}

/// `rollupChecksState` over checks already named.
pub fn checks_state(checks: &[Value]) -> Option<&'static str> {
    let statuses: Vec<&str> = checks
        .iter()
        .filter_map(|check| check.get("status").and_then(Value::as_str))
        .collect();
    rollup_check_statuses(&statuses)
}

/// Where a change request came from, as every shape repeats it.
pub struct Origin<'a> {
    pub provider: &'a str,
    pub project_id: &'a str,
    pub project_title: &'a str,
    pub workspace_root: &'a str,
    pub host: &'a str,
    pub repository: &'a str,
    pub viewer: &'a str,
    pub observed_at: f64,
}

/// `PullRequestListEntry`.
pub fn list_entry(
    core: &Core,
    origin: &Origin<'_>,
    mergeability: &str,
    checks: Option<&str>,
    additions: u64,
    deletions: u64,
) -> Value {
    let requested = core.reviewers.iter().any(|reviewer| {
        reviewer
            .get("login")
            .and_then(Value::as_str)
            .is_some_and(|login| login.eq_ignore_ascii_case(origin.viewer))
    });
    let mut entry = Map::new();
    entry.insert("provider".to_owned(), json!(origin.provider));
    entry.insert("host".to_owned(), json!(origin.host));
    entry.insert("projectId".to_owned(), json!(origin.project_id));
    entry.insert("projectTitle".to_owned(), json!(origin.project_title));
    entry.insert("repository".to_owned(), json!(origin.repository));
    entry.insert("number".to_owned(), json!(core.number));
    entry.insert("title".to_owned(), json!(core.title));
    entry.insert("url".to_owned(), json!(core.url));
    entry.insert("author".to_owned(), core.author.clone());
    entry.insert("headBranch".to_owned(), json!(core.head_branch));
    entry.insert("baseBranch".to_owned(), json!(core.base_branch));
    entry.insert("state".to_owned(), json!(core.state));
    entry.insert("isDraft".to_owned(), json!(core.is_draft));
    entry.insert("mergeability".to_owned(), json!(mergeability));
    entry.insert("additions".to_owned(), json!(additions));
    entry.insert("deletions".to_owned(), json!(deletions));
    entry.insert("createdAt".to_owned(), json!(core.created_at));
    entry.insert("updatedAt".to_owned(), json!(core.updated_at));
    entry.insert("observedAt".to_owned(), json!(origin.observed_at));
    entry.insert("viewerReviewRequested".to_owned(), json!(requested));
    entry.insert("labels".to_owned(), json!([]));
    if let Some(decision) = core.review_decision {
        entry.insert("reviewDecision".to_owned(), json!(decision));
    }
    if let Some(state) = checks {
        entry.insert("checksState".to_owned(), json!(state));
    }
    Value::Object(entry)
}

/// `PullRequestPreview`.
pub fn preview(core: &Core, project_id: &str, repository: &str, observed_at: f64) -> Value {
    json!({
        "projectId": project_id,
        "repository": repository,
        "number": core.number,
        "title": core.title,
        "url": core.url,
        "author": core.author,
        "state": core.state,
        "isDraft": core.is_draft,
        "createdAt": core.created_at,
        "updatedAt": core.updated_at,
        "observedAt": observed_at,
    })
}

/// `PullRequestSummary`.
pub fn summary(
    core: &Core,
    origin: &Origin<'_>,
    mergeability: &str,
    checks: Option<&str>,
    additions: u64,
    deletions: u64,
    changed_files: u64,
) -> Value {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!(origin.provider));
    built.insert("projectId".to_owned(), json!(origin.project_id));
    built.insert("repository".to_owned(), json!(origin.repository));
    built.insert("number".to_owned(), json!(core.number));
    built.insert("title".to_owned(), json!(core.title));
    built.insert("url".to_owned(), json!(core.url));
    built.insert("state".to_owned(), json!(core.state));
    built.insert("isDraft".to_owned(), json!(core.is_draft));
    built.insert("headBranch".to_owned(), json!(core.head_branch));
    built.insert("baseBranch".to_owned(), json!(core.base_branch));
    built.insert("closedAt".to_owned(), nullable(core.closed_at.clone()));
    built.insert("mergedAt".to_owned(), nullable(core.merged_at.clone()));
    built.insert("updatedAt".to_owned(), json!(core.updated_at));
    built.insert("observedAt".to_owned(), json!(origin.observed_at));
    built.insert("author".to_owned(), core.author.clone());
    built.insert("additions".to_owned(), json!(additions));
    built.insert("deletions".to_owned(), json!(deletions));
    built.insert("changedFiles".to_owned(), json!(changed_files));
    built.insert(
        "reviewDecision".to_owned(),
        core.review_decision
            .map_or(Value::Null, |value| json!(value)),
    );
    built.insert(
        "checksState".to_owned(),
        checks.map_or(Value::Null, |value| json!(value)),
    );
    built.insert("mergeability".to_owned(), json!(mergeability));
    if let Some(head) = &core.head_sha {
        built.insert("headSha".to_owned(), json!(head));
    }
    Value::Object(built)
}

/// `toPullRequestActionSummary`.
pub fn action_summary(
    core: &Core,
    provider: &str,
    project_id: &str,
    repository: &str,
    at: f64,
) -> Value {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!(provider));
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(core.number));
    built.insert("title".to_owned(), json!(core.title));
    built.insert("url".to_owned(), json!(core.url));
    built.insert("state".to_owned(), json!(core.state));
    built.insert("isDraft".to_owned(), json!(core.is_draft));
    built.insert("headBranch".to_owned(), json!(core.head_branch));
    built.insert("baseBranch".to_owned(), json!(core.base_branch));
    built.insert("closedAt".to_owned(), nullable(core.closed_at.clone()));
    built.insert("mergedAt".to_owned(), nullable(core.merged_at.clone()));
    built.insert("updatedAt".to_owned(), json!(core.updated_at));
    built.insert("observedAt".to_owned(), json!(at));
    built.insert("author".to_owned(), core.author.clone());
    if let Some(head) = &core.head_sha {
        built.insert("headSha".to_owned(), json!(head));
    }
    Value::Object(built)
}

/// What one change request's page is given: `PullRequestDetail`.
pub struct DetailParts<'a> {
    pub capabilities: Value,
    pub viewer_permissions: Value,
    pub mergeability: &'a str,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub checks: Vec<Value>,
    pub merge_capabilities: Value,
    pub auto_merge_enabled: Option<bool>,
    pub base_comparison: Option<&'a str>,
}

pub fn detail(core: &Core, origin: &Origin<'_>, parts: DetailParts<'_>) -> Value {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!(origin.provider));
    built.insert("capabilities".to_owned(), parts.capabilities);
    built.insert("viewerPermissions".to_owned(), parts.viewer_permissions);
    built.insert("projectId".to_owned(), json!(origin.project_id));
    built.insert("projectTitle".to_owned(), json!(origin.project_title));
    built.insert("workspaceRoot".to_owned(), json!(origin.workspace_root));
    built.insert("repository".to_owned(), json!(origin.repository));
    built.insert("number".to_owned(), json!(core.number));
    built.insert("title".to_owned(), json!(core.title));
    built.insert("body".to_owned(), json!(core.body));
    built.insert("url".to_owned(), json!(core.url));
    built.insert("author".to_owned(), core.author.clone());
    built.insert("state".to_owned(), json!(core.state));
    built.insert("isDraft".to_owned(), json!(core.is_draft));
    built.insert("mergeability".to_owned(), json!(parts.mergeability));
    built.insert("additions".to_owned(), json!(parts.additions));
    built.insert("deletions".to_owned(), json!(parts.deletions));
    built.insert("changedFiles".to_owned(), json!(parts.changed_files));
    built.insert("headBranch".to_owned(), json!(core.head_branch));
    built.insert("headRepositoryNameWithOwner".to_owned(), Value::Null);
    if let Some(head) = &core.head_sha {
        built.insert("headSha".to_owned(), json!(head));
    }
    built.insert("baseBranch".to_owned(), json!(core.base_branch));
    built.insert("createdAt".to_owned(), json!(core.created_at));
    built.insert("updatedAt".to_owned(), json!(core.updated_at));
    built.insert("observedAt".to_owned(), json!(origin.observed_at));
    built.insert("mergedAt".to_owned(), nullable(core.merged_at.clone()));
    if let Some(sha) = &core.merge_commit_sha {
        built.insert("mergeCommitSha".to_owned(), json!(sha));
    }
    built.insert("closedAt".to_owned(), nullable(core.closed_at.clone()));
    built.insert("reviewers".to_owned(), json!(core.reviewers));
    built.insert("labels".to_owned(), json!([]));
    built.insert("checks".to_owned(), json!(parts.checks));
    built.insert("mergeCapabilities".to_owned(), parts.merge_capabilities);
    built.insert("viewer".to_owned(), json!(origin.viewer));
    if let Some(comparison) = parts.base_comparison {
        built.insert("baseComparison".to_owned(), json!(comparison));
    }
    if let Some(enabled) = parts.auto_merge_enabled {
        built.insert("autoMergeEnabled".to_owned(), json!(enabled));
    }
    Value::Object(built)
}

/// `PullRequestChecks`.
pub fn checks_result(state: &str, checks: Vec<Value>, observed_at: f64) -> Value {
    json!({ "observedAt": observed_at, "state": state, "checks": checks })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cloud_actor_is_named_by_its_nickname() {
        let built = cloud_actor(Some(&json!({
            "nickname": "ada",
            "display_name": "Ada Lovelace",
            "links": { "avatar": { "href": "https://pictures.invalid/ada" } },
        })));
        assert_eq!(built["login"], json!("ada"));
        assert_eq!(built["name"], json!("Ada Lovelace"));
        assert_eq!(built["avatarUrl"], json!("https://pictures.invalid/ada"));
        assert_eq!(
            cloud_actor(Some(&json!({ "display_name": "Ada" })))["login"],
            json!("Ada")
        );
        assert_eq!(cloud_actor(Some(&json!({}))), Value::Null);
        assert_eq!(cloud_actor(None), Value::Null);
    }

    #[test]
    fn a_superseded_cloud_change_request_is_closed() {
        assert_eq!(cloud_state(&json!({ "state": "SUPERSEDED" })), "closed");
        assert_eq!(cloud_state(&json!({ "state": "DECLINED" })), "closed");
        assert_eq!(cloud_state(&json!({ "state": "MERGED" })), "merged");
        assert_eq!(cloud_state(&json!({})), "open");
    }

    #[test]
    fn a_data_center_actor_falls_back_to_its_email_address() {
        assert_eq!(
            server_actor(Some(&json!({ "emailAddress": "ada@example.invalid" })))["login"],
            json!("ada@example.invalid")
        );
        assert_eq!(
            server_actor(Some(&json!({ "name": "ada", "displayName": "Ada" })))["name"],
            json!("Ada")
        );
        assert_eq!(server_actor(Some(&Value::Null)), Value::Null);
    }

    #[test]
    fn a_host_millisecond_stamp_is_written_as_an_iso_date() {
        assert_eq!(millis_to_iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(millis_to_iso(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        assert_eq!(millis_to_iso(1_709_164_800_000), "2024-02-29T00:00:00.000Z");
    }

    #[test]
    fn a_veto_is_a_required_check_that_has_not_passed() {
        let (mergeability, vetoes) = server_merge_check(&json!({
            "canMerge": false,
            "conflicted": false,
            "vetoes": [
                { "summaryMessage": "You need 2 more approvals.",
                  "detailedMessage": "Requires 2 approvals before merging." },
                { "summaryMessage": null, "detailedMessage": null },
            ],
        }));
        assert_eq!(mergeability, "unknown");
        assert_eq!(vetoes.len(), 1);
        assert_eq!(vetoes[0]["status"], json!("pending"));
        assert_eq!(vetoes[0]["required"], json!(true));
        assert_eq!(
            server_merge_check(&json!({ "conflicted": true })).0,
            "conflicting"
        );
        assert_eq!(
            server_merge_check(&json!({ "canMerge": true })).0,
            "mergeable"
        );
    }

    #[test]
    fn a_rerun_of_a_build_replaces_the_older_run() {
        let checks = server_checks(&[
            json!({ "key": "build", "name": "build", "state": "FAILED", "dateAdded": 1 }),
            json!({ "key": "build", "name": "build", "state": "SUCCESSFUL", "dateAdded": 2 }),
            json!({ "key": "lint", "name": "lint", "state": "INPROGRESS", "dateAdded": 2 }),
        ]);
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0]["name"], json!("build"));
        assert_eq!(checks[0]["status"], json!("success"));
        assert_eq!(checks_state(&checks), Some("pending"));
    }

    #[test]
    fn cloud_statuses_are_mapped_to_the_contracts_own_words() {
        let checks = cloud_checks(&[
            json!({ "key": "pipeline", "name": "pipeline", "state": "STOPPED" }),
            json!({ "key": "deploy", "name": "deploy", "state": "WHAT" }),
        ]);
        assert_eq!(checks[0]["status"], json!("cancelled"));
        assert_eq!(checks[1]["status"], json!("neutral"));
        assert_eq!(checks_state(&checks), Some("failing"));
    }

    #[test]
    fn a_cloud_inline_comment_and_its_reply_make_one_thread() {
        let values = [
            json!({
                "id": 1,
                "user": { "nickname": "ada" },
                "content": { "raw": "needs a test" },
                "created_on": "2024-01-01T00:00:00Z",
                "inline": { "path": "src/lib.rs", "to": 12 },
            }),
            json!({
                "id": 2,
                "user": { "nickname": "bob" },
                "content": { "raw": "agreed" },
                "created_on": "2024-01-02T00:00:00Z",
                "parent": { "id": 1 },
            }),
            json!({
                "id": 3,
                "user": { "nickname": "ada" },
                "content": { "raw": "overall looks good" },
                "created_on": "2024-01-03T00:00:00Z",
            }),
        ];
        let threads = cloud_threads(&values);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0]["path"], json!("src/lib.rs"));
        assert_eq!(threads[0]["line"], json!(12));
        assert_eq!(threads[0]["side"], json!("right"));
        assert_eq!(threads[0]["comments"].as_array().unwrap().len(), 2);
        // The conversation holds every comment, the ones on a file included.
        let comments = cloud_comments(&values);
        assert_eq!(comments.len(), 3);
        assert_eq!(comments[0]["kind"], json!("review-comment"));
        assert_eq!(comments[0]["path"], json!("src/lib.rs"));
        assert_eq!(comments[2]["id"], json!("3"));
        assert_eq!(comments[2]["kind"], json!("issue-comment"));
    }

    #[test]
    fn a_data_center_activity_splits_file_threads_from_the_overview() {
        let activity = server_activity(
            &[
                json!({
                    "id": 10,
                    "action": "COMMENTED",
                    "commentAction": "ADDED",
                    "commentAnchor": { "path": "src/lib.rs", "line": 4, "fileType": "TO" },
                    "comment": {
                        "id": 100,
                        "author": { "name": "ada" },
                        "text": "here",
                        "createdDate": 1_700_000_000_000_i64,
                        "comments": [{
                            "id": 101,
                            "author": { "name": "bob" },
                            "text": "fixed",
                            "createdDate": 1_700_000_001_000_i64,
                        }],
                    },
                }),
                json!({
                    "id": 11,
                    "action": "COMMENTED",
                    "commentAction": "ADDED",
                    "comment": {
                        "id": 102,
                        "author": { "name": "ada" },
                        "text": "overall",
                        "createdDate": 1_700_000_002_000_i64,
                    },
                }),
                json!({ "id": 12, "action": "APPROVED", "user": { "name": "bob" },
                        "createdDate": 1_700_000_003_000_i64 }),
            ],
            "ada",
            "https://bb.example.com/pr/1",
        );
        assert_eq!(activity.review_threads.len(), 1);
        assert_eq!(
            activity.review_threads[0]["comments"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(activity.overview_threads.len(), 1);
        // The anchored remark, its reply and the overview comment.
        assert_eq!(activity.comments.len(), 3);
        assert_eq!(activity.comments[0]["kind"], json!("review-comment"));
        assert_eq!(activity.comments[2]["kind"], json!("issue-comment"));
        assert_eq!(activity.reviews.len(), 1);
        assert_eq!(activity.reviews[0]["id"], json!("activity:12"));
        assert_eq!(activity.reviews[0]["reviewState"], json!("approved"));
        assert_eq!(
            activity.review_threads[0]["comments"][0]["url"],
            json!("https://bb.example.com/pr/1/overview?commentId=100")
        );
    }

    #[test]
    fn a_data_center_diff_is_rewritten_into_gits_own_spelling() {
        let patch = "diff --git src://a.txt dst://a.txt\n--- src://a.txt\n+++ dst://a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        let normalized = normalize_unified_diff(patch);
        assert!(normalized.contains("diff --git a/a.txt b/a.txt"));
        assert!(normalized.contains("--- a/a.txt"));
        assert!(normalized.contains("+++ b/a.txt"));
        let stats = patch_file_stats(&normalized);
        assert_eq!(stats, vec![("a.txt".to_owned(), 1, 1)]);
    }

    #[test]
    fn a_cloud_change_request_reads_its_own_identity() {
        let core = cloud_core(&json!({
            "id": 7,
            "title": "Add a thing",
            "description": "why",
            "state": "MERGED",
            "created_on": "2024-01-01T00:00:00Z",
            "updated_on": "2024-01-02T00:00:00Z",
            "closed_on": "2024-01-03T00:00:00Z",
            "links": { "html": { "href": "https://bitbucket.org/ws/repo/pull-requests/7" } },
            "author": { "nickname": "ada" },
            "source": { "branch": { "name": "feature" }, "commit": { "hash": "abc" } },
            "destination": { "branch": { "name": "main" } },
            "participants": [{ "user": { "nickname": "bob" }, "state": "changes_requested" }],
        }))
        .expect("a change request");
        assert_eq!(core.number, 7);
        assert_eq!(core.state, "merged");
        assert_eq!(core.merged_at.as_deref(), Some("2024-01-03T00:00:00Z"));
        assert_eq!(core.head_sha.as_deref(), Some("abc"));
        assert_eq!(core.review_decision, Some("changes-requested"));
        assert!(cloud_core(&json!({ "title": "no id" })).is_none());
    }

    #[test]
    fn a_data_center_change_request_carries_its_version() {
        let core = server_core(
            &json!({
                "id": 3,
                "version": 4,
                "title": "Fix",
                "description": "see ](attachment:1/x.png)",
                "state": "OPEN",
                "createdDate": 1_700_000_000_000_i64,
                "updatedDate": 1_700_000_100_000_i64,
                "fromRef": { "displayId": "feature", "latestCommit": "deadbeef" },
                "toRef": { "displayId": "main" },
                "author": { "user": { "name": "ada" } },
                "reviewers": [{ "user": { "name": "bob" }, "status": "APPROVED" }],
                "links": { "self": [{ "href": "https://bb.example.com/pr/3" }] },
            }),
            "https://bb.example.com/rest/api/1.0/projects/P/repos/r",
        )
        .expect("a change request");
        assert_eq!(core.review_decision, Some("approved"));
        assert_eq!(core.url, "https://bb.example.com/pr/3");
        assert!(core.body.contains("/attachments/1/x.png"));
        assert_eq!(core.created_at, "2023-11-14T22:13:20.000Z");
    }
}
