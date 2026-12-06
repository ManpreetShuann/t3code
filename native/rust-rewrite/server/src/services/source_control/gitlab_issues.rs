//! `GitLabIssueTracker`: the `issues.*` methods served against GitLab over `glab api`.
//!
//! GitLab pages by offset, so every cursor is a page number. Notes, label events, linked merge
//! requests and awards are separate endpoints, joined into the detail.

use serde_json::{Map, Value, json};

use super::super::{Decoded, Payload, invalid_payload, remotes};
use super::api::{self, Failure, Kind};
use super::issue_json as convert;
use super::shared::{PAGE_SIZE, rows, trimmed};
use crate::services::{Dispatch, ServiceContext};

pub const KIND: &str = "gitlab";
/// `MAX_ACTIVITY_PAGES`: how many pages of system notes the timeline reads before giving up.
const MAX_ACTIVITY_PAGES: u32 = 20;
/// `TEMPLATE_LIMIT`: how many of a scope's templates are read in full, each its own request.
const TEMPLATE_LIMIT: usize = 20;
const MAX_KEY: usize = 256;
const MAX_SCOPE: usize = 512;
const MAX_CURSOR: usize = 4_096;
const MAX_TITLE: usize = 1_024;
const MAX_BODY: usize = 65_536;

fn unavailable(reason: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "IssueUnavailableError",
        "reason": reason,
        "tracker": KIND,
    }))
}

fn operation_failed(operation: &str, detail: impl Into<String>, reason: Option<&str>) -> Value {
    let mut error = json!({
        "_tag": "IssueOperationError",
        "operation": operation,
        "detail": detail.into(),
    });
    if let Some(reason) = reason {
        error["reason"] = json!(reason);
    }
    error
}

fn not_found(operation: &str) -> Value {
    operation_failed(
        operation,
        "GitLab could not find the requested issue.",
        Some("not-found"),
    )
}

fn refused(operation: &str, detail: impl Into<String>) -> Value {
    operation_failed(operation, detail, None)
}

/// `reasonFor`: which of the two issue errors a glab failure is.
fn from_failure(operation: &str, error: &Failure) -> Value {
    match error.kind {
        Kind::Missing => json!({
            "_tag": "IssueUnavailableError", "reason": "tool-missing", "tracker": KIND,
        }),
        Kind::Unauthenticated => json!({
            "_tag": "IssueUnavailableError", "reason": "unauthenticated", "tracker": KIND,
        }),
        Kind::RateLimited => operation_failed(operation, &error.detail, Some("rate-limited")),
        Kind::NotFound => not_found(operation),
        Kind::Failed => operation_failed(operation, &error.detail, None),
    }
}

/// Everything the eleven methods decode out of a payload. Each method reads only its own keys,
/// as the family's own decoders do.
struct Input {
    project_id: String,
    host: Option<String>,
    scope: String,
    key: String,
    cursor: Option<String>,
    comment_body: Option<String>,
    title: Option<String>,
    body: Option<String>,
    labels: Option<Vec<String>>,
    assignees: Option<Vec<String>>,
    state: Option<String>,
    subject_id: Option<String>,
    content: Option<&'static str>,
    reacted: Option<bool>,
}

const REACTION_CONTENTS: [&str; 8] = [
    "thumbs-up",
    "thumbs-down",
    "laugh",
    "hooray",
    "confused",
    "heart",
    "rocket",
    "eyes",
];

fn bounded(fields: &Payload<'_>, key: &str, max: usize) -> Decoded<String> {
    let value = fields.trimmed(key)?;
    if value.chars().count() > max {
        return Err(fields.invalid(key, &format!("at most {max} characters")));
    }
    Ok(value)
}

fn input(tag: &str, payload: &Value) -> Decoded<Input> {
    let fields = Payload::new(tag, payload)?;
    let needs_key = !matches!(
        tag,
        "issues.templates" | "issues.candidates" | "issues.create"
    );
    let cursor = if tag == "issues.comments" {
        Some(bounded(&fields, "cursor", MAX_CURSOR)?)
    } else {
        None
    };
    let comment_body = if tag == "issues.comment" {
        let body = fields
            .text("body", MAX_BODY)?
            .ok_or_else(|| fields.invalid("body", "a comment body"))?;
        if body.trim().is_empty() {
            return Err(fields.invalid("body", "a comment that is not only whitespace"));
        }
        Some(body)
    } else {
        None
    };
    let (title, body) = match tag {
        "issues.create" => (
            Some(bounded(&fields, "title", MAX_TITLE)?),
            Some(fields.text("body", MAX_BODY)?.unwrap_or_default()),
        ),
        "issues.update" => (
            match fields.get("title") {
                None => None,
                Some(_) => Some(bounded(&fields, "title", MAX_TITLE)?),
            },
            fields.text("body", MAX_BODY)?,
        ),
        _ => (None, None),
    };
    let (labels, assignees) = if tag == "issues.create" {
        (
            Some(fields.trimmed_list("labels", 50, 200)?.unwrap_or_default()),
            Some(
                fields
                    .trimmed_list("assignees", 25, 320)?
                    .unwrap_or_default(),
            ),
        )
    } else if tag == "issues.update" {
        (
            fields.trimmed_list("labels", 50, 200)?,
            fields.trimmed_list("assignees", 25, 320)?,
        )
    } else {
        (None, None)
    };
    let state = if tag == "issues.setState" {
        Some(bounded(&fields, "state", 200)?)
    } else {
        None
    };
    let (content, reacted) = if tag == "issues.react" {
        (
            Some(fields.required_literal("content", &REACTION_CONTENTS)?),
            Some(
                fields
                    .flag("reacted")?
                    .ok_or_else(|| fields.invalid("reacted", "a boolean"))?,
            ),
        )
    } else {
        (None, None)
    };
    Ok(Input {
        project_id: bounded(&fields, "projectId", MAX_KEY)?,
        host: fields.optional_trimmed("host")?,
        scope: bounded(&fields, "scope", MAX_SCOPE)?,
        key: if needs_key {
            bounded(&fields, "key", MAX_KEY)?
        } else {
            String::new()
        },
        cursor,
        comment_body,
        title,
        body,
        labels,
        assignees,
        state,
        subject_id: fields.optional_trimmed("subjectId")?,
        content,
        reacted,
    })
}

/// The host a ref belongs to: the one it names, else the checkout's own non-GitHub remote, else
/// the host glab's own login is for.
async fn host_for(named: Option<&str>, cwd: &std::path::Path) -> String {
    if let Some(host) = named {
        return api::host_of(host);
    }
    for remote in remotes::list(cwd).await {
        if let Some((host, _)) = remotes::parse_remote(&remote.url)
            && !remotes::is_github_host(&host)
        {
            return host;
        }
    }
    api::default_host()
}

/// Where one issue is: the project's own path and the iid the key names.
struct Target {
    host: String,
    scope: String,
    number: i64,
}

impl Target {
    fn path(&self) -> String {
        format!(
            "projects/{}/issues/{}",
            api::project_path(&self.scope),
            self.number
        )
    }

    fn project(&self) -> String {
        format!("projects/{}", api::project_path(&self.scope))
    }
}

/// `parseNumber`: an issue key is its iid; anything else names no GitLab issue.
fn issue_number(key: &str) -> Option<i64> {
    let trimmed = key.trim().trim_start_matches('#');
    let number: i64 = trimmed.parse().ok()?;
    (number > 0).then_some(number)
}

async fn target(operation: &str, input: &Input, cwd: &std::path::Path) -> Result<Target, Value> {
    let number = issue_number(&input.key).ok_or_else(|| not_found(operation))?;
    Ok(Target {
        host: host_for(input.host.as_deref(), cwd).await,
        scope: input.scope.trim().to_owned(),
        number,
    })
}

/// `parsePage`: a page cursor this tracker handed out, or nothing for one it could not have.
fn parse_page(cursor: Option<&str>) -> Option<u32> {
    let Some(cursor) = cursor else {
        return Some(1);
    };
    let cursor = cursor.trim();
    (cursor.len() <= 7 && !cursor.starts_with('0'))
        .then(|| cursor.parse::<u32>().ok())
        .flatten()
        .filter(|page| *page > 0)
}

/// `parseCommentsCursor`: the next REST page of notes and, after a colon, where GraphQL's awards
/// for that page start. The two page alike, so a page of comments joins its own awards.
fn parse_comments_cursor(cursor: &str) -> Option<(u32, Option<String>)> {
    let (page, awards) = match cursor.split_once(':') {
        Some((page, awards)) if !awards.is_empty() && awards.len() <= 512 => {
            (page, Some(awards.to_owned()))
        }
        Some(_) => return None,
        None => (cursor, None),
    };
    Some((parse_page(Some(page))?, awards))
}

/// `commentsCursor`.
fn comments_cursor(notes_next: Option<u32>, awards_next: Option<&str>) -> Value {
    match (notes_next, awards_next) {
        (None, _) => Value::Null,
        (Some(page), None) => json!(page.to_string()),
        (Some(page), Some(awards)) => json!(format!("{page}:{awards}")),
    }
}

/// `viewer`: the signed-in account. An answer naming nobody is a failure, since every comparison
/// needs a login.
async fn viewer(operation: &str, host: &str) -> Result<String, Value> {
    let user = api::get(host, "user")
        .await
        .map_err(|error| from_failure(operation, &error))?;
    trimmed(user.get("username")).ok_or_else(|| {
        refused(
            operation,
            "GitLab returned no username for the signed-in account.",
        )
    })
}

fn paged(path: &str, page: u32) -> String {
    format!("{path}?per_page={PAGE_SIZE}&page={page}")
}

/// One page of an issue's notes, with the page that carries on.
async fn notes_page(
    operation: &str,
    target: &Target,
    page: u32,
    only_activity: bool,
) -> Result<(convert::Notes, Option<u32>), Value> {
    let mut path = format!(
        "{}/notes?per_page={PAGE_SIZE}&page={page}&order_by=created_at&sort=asc",
        target.path()
    );
    if only_activity {
        path.push_str("&activity_filter=only_activity");
    }
    let (body, next) = api::get_paged(&target.host, &path)
        .await
        .map_err(|error| from_failure(operation, &error))?;
    let page_rows = rows(&body);
    let notes = convert::notes(&page_rows);
    let next = convert::next_page(next, notes.raw_count, page);
    Ok((notes, next))
}

/// `activity`: every system note, wherever it falls among the comments, for the timeline.
async fn activity(target: &Target) -> Result<Vec<Value>, Value> {
    let mut events = Vec::new();
    let mut page = 1;
    for _ in 0..MAX_ACTIVITY_PAGES {
        let (notes, next) = notes_page("getIssue", target, page, true).await?;
        events.extend(notes.events);
        match next {
            None => break,
            Some(next) => page = next,
        }
    }
    Ok(events)
}

/// The awards on every note of the issue. GitLab before 16.1 has no `Note.awardEmoji`, so a
/// refusal here leaves comments without reactions rather than failing the read.
async fn awards(target: &Target, cursor: Option<&str>) -> Option<convert::AwardPage> {
    let variables = json!({
        "fullPath": target.scope,
        "iid": target.number.to_string(),
        "cursor": cursor,
    });
    let data = api::graphql(&target.host, &convert::award_emoji_query(), variables)
        .await
        .ok()?;
    Some(convert::award_page(&data))
}

/// `linked`: the merge requests that close the issue, and those that only mention it.
async fn linked(target: &Target, endpoint: &str) -> Result<Vec<(String, Value)>, Value> {
    let path = paged(&format!("{}/{endpoint}", target.path()), 1);
    let body = api::get(&target.host, &path)
        .await
        .map_err(|error| from_failure("getIssue", &error))?;
    Ok(convert::linked_merge_requests(
        &rows(&body),
        endpoint == "closed_by",
    ))
}

/// `assigneeIds`: GitLab writes assignees by numeric id, which is what the candidates carry as
/// `id`. An issue names the people it already has by username, so a kept assignee is looked up.
async fn assignee_ids(
    operation: &str,
    host: &str,
    assignees: &[String],
) -> Result<Vec<i64>, Value> {
    let mut ids = Vec::with_capacity(assignees.len());
    for assignee in assignees {
        if let Ok(id) = assignee.parse::<i64>()
            && id > 0
            && !assignee.starts_with('0')
        {
            ids.push(id);
            continue;
        }
        let path = format!("users?username={}", api::encode(assignee));
        let found = api::get(host, &path)
            .await
            .map_err(|error| from_failure(operation, &error))?;
        let id = convert::first_user_id(&rows(&found))
            .ok_or_else(|| refused(operation, format!("GitLab has no user named {assignee}.")))?;
        ids.push(id);
    }
    Ok(ids)
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Dispatch {
    // A thread link lives in the orchestration database, which this family does not own.
    if tag == "issues.linkedThreads" {
        return unavailable("tracker-unsupported");
    }
    let input = match input(tag, payload) {
        Err(message) => return invalid_payload(tag, message),
        Ok(input) => input,
    };
    let cwd = ctx.workspace_root.clone();
    let outcome = match tag {
        "issues.detail" => detail(ctx, &input, &cwd).await,
        "issues.comments" => comments(&input, &cwd).await,
        "issues.comment" => comment(&input, &cwd).await,
        "issues.update" => update(&input, &cwd).await,
        "issues.setState" => set_state(&input, &cwd).await,
        "issues.react" => react(&input, &cwd).await,
        "issues.templates" => templates(&input, &cwd).await,
        "issues.candidates" => candidates(&input, &cwd).await,
        "issues.create" => create(&input, &cwd).await,
        // `issues.list` aggregates every tracker a project is bound to; GitLab contributes no
        // rows to it here, so a tag this driver does not serve is refused rather than answered.
        _ => Err(json!({
            "_tag": "IssueUnavailableError", "reason": "tracker-unsupported", "tracker": KIND,
        })),
    };
    match outcome {
        Ok(value) => Dispatch::Success(value),
        Err(error) => Dispatch::Failure(error),
    }
}

/// `getIssue`. GitLab's `GET /issues/:iid` ignores `with_labels_details`, so the detail is read
/// as an `iids[]` list of one.
async fn detail(
    ctx: &ServiceContext,
    input: &Input,
    cwd: &std::path::Path,
) -> Result<Value, Value> {
    let target = target("getIssue", input, cwd).await?;
    let path = format!(
        "{}/issues?iids[]={}&with_labels_details=true&per_page=1",
        target.project(),
        target.number
    );
    let found = api::get(&target.host, &path)
        .await
        .map_err(|error| from_failure("getIssue", &error))?;
    let issue = rows(&found)
        .into_iter()
        .next()
        .ok_or_else(|| not_found("getIssue"))?;
    let mut detail = convert::summary(&issue).ok_or_else(|| not_found("getIssue"))?;
    let url = detail
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let viewer_login = viewer("getIssue", &target.host).await?;
    let (notes, notes_next) = notes_page("getIssue", &target, 1, false).await?;
    let system_events = activity(&target).await?;
    let label_rows = api::get(
        &target.host,
        &paged(&format!("{}/resource_label_events", target.path()), 1),
    )
    .await
    .map_err(|error| from_failure("getIssue", &error))?;
    let closing = linked(&target, "closed_by").await?;
    let related = linked(&target, "related_merge_requests").await?;
    let award_page = awards(&target, None).await;
    let issue_awards = api::get(
        &target.host,
        &paged(&format!("{}/award_emoji", target.path()), 1),
    )
    .await
    .map_err(|error| from_failure("getIssue", &error))?;

    let mut events: Vec<Value> = system_events;
    for event in &mut events {
        convert::with_mention_reference(event, &url, &target.scope);
    }
    events.extend(convert::label_events(&rows(&label_rows)));
    events.sort_by(|left, right| {
        let at = |value: &Value| {
            value
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        at(left).cmp(&at(right))
    });
    let mut comments = notes.comments;
    with_reactions(&mut comments, award_page.as_ref());
    // A merge request that closes the issue outranks its sighting as a mere mention.
    let mut links: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (key, link) in closing.into_iter().chain(related) {
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        links.push(link);
    }

    detail.insert(
        "body".into(),
        json!(
            issue
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
    );
    detail.insert("viewer".into(), json!(viewer_login));
    detail.insert("viewerPermissions".into(), convert::viewer_permissions());
    detail.insert("states".into(), json!(convert::issue_states()));
    detail.insert(
        "reactions".into(),
        json!(super::shared::reactions(
            &rows(&issue_awards),
            Some(&viewer_login)
        )),
    );
    detail.insert("comments".into(), json!(comments));
    detail.insert(
        "commentsCursor".into(),
        comments_cursor(
            notes_next,
            award_page
                .as_ref()
                .and_then(|page| page.next_cursor.as_deref()),
        ),
    );
    detail.insert("events".into(), json!(events));
    detail.insert("linkedPullRequests".into(), json!(links));
    detail.insert("tracker".into(), json!(KIND));
    detail.insert("host".into(), json!(target.host));
    detail.insert("scope".into(), json!(target.scope));
    detail.insert("projectId".into(), json!(input.project_id));
    detail.insert("projectTitle".into(), json!(project_title(ctx)));
    detail.insert("writable".into(), json!(true));
    detail.insert("capabilities".into(), convert::capabilities());
    Ok(Value::Object(detail))
}

fn project_title(ctx: &ServiceContext) -> String {
    ctx.workspace_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "workspace".to_owned())
}

fn with_reactions(comments: &mut [Value], awards: Option<&convert::AwardPage>) {
    for comment in comments {
        let Some(id) = comment.get("id").and_then(Value::as_str) else {
            continue;
        };
        let reactions = awards
            .and_then(|page| page.by_note.get(id))
            .cloned()
            .unwrap_or_else(|| json!([]));
        comment["reactions"] = reactions;
    }
}

/// `getComments`.
async fn comments(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let target = target("getComments", input, cwd).await?;
    let cursor = input.cursor.as_deref().unwrap_or("1");
    let (page, award_cursor) = parse_comments_cursor(cursor)
        .ok_or_else(|| refused("getComments", "The cursor was not one GitLab handed out."))?;
    let (notes, next) = notes_page("getComments", &target, page, false).await?;
    // Without its awards cursor a later page's awards cannot be found.
    let award_page = if award_cursor.is_none() && page > 1 {
        None
    } else {
        awards(&target, award_cursor.as_deref()).await
    };
    let mut comments = notes.comments;
    with_reactions(&mut comments, award_page.as_ref());
    Ok(json!({
        "comments": comments,
        "nextCursor": comments_cursor(
            next,
            award_page.as_ref().and_then(|page| page.next_cursor.as_deref()),
        ),
    }))
}

/// `create`.
async fn create(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let host = host_for(input.host.as_deref(), cwd).await;
    let scope = input.scope.trim();
    let assignees = input.assignees.clone().unwrap_or_default();
    let ids = assignee_ids("create", &host, &assignees).await?;
    let body = json!({
        "title": input.title.clone().unwrap_or_default(),
        "description": input.body.clone().unwrap_or_default(),
        "labels": input.labels.clone().unwrap_or_default().join(","),
        "assignee_ids": ids,
    });
    let path = format!("projects/{}/issues", api::project_path(scope));
    let created = api::send(&host, "POST", &path, Some(body))
        .await
        .map_err(|error| from_failure("create", &error))?;
    let (number, url) = convert::created(&created)
        .ok_or_else(|| refused("create", "GitLab returned an invalid issue."))?;
    Ok(json!({
        "key": number.to_string(),
        "displayKey": format!("#{number}"),
        "url": url,
    }))
}

/// `comment`.
async fn comment(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let target = target("comment", input, cwd).await?;
    let body = json!({ "body": input.comment_body.clone().unwrap_or_default() });
    api::send(
        &target.host,
        "POST",
        &format!("{}/notes", target.path()),
        Some(body),
    )
    .await
    .map_err(|error| from_failure("comment", &error))?;
    Ok(Value::Null)
}

/// `update`.
async fn update(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    if input.title.is_none()
        && input.body.is_none()
        && input.labels.is_none()
        && input.assignees.is_none()
    {
        return Err(refused("update", "An update needs at least one field."));
    }
    let target = target("update", input, cwd).await?;
    let mut body = Map::new();
    if let Some(title) = &input.title {
        body.insert("title".into(), json!(title));
    }
    if let Some(description) = &input.body {
        body.insert("description".into(), json!(description));
    }
    if let Some(labels) = &input.labels {
        body.insert("labels".into(), json!(labels.join(",")));
    }
    if let Some(assignees) = &input.assignees {
        let ids = assignee_ids("update", &target.host, assignees).await?;
        body.insert("assignee_ids".into(), json!(ids));
    }
    api::send(
        &target.host,
        "PUT",
        &target.path(),
        Some(Value::Object(body)),
    )
    .await
    .map_err(|error| from_failure("update", &error))?;
    Ok(Value::Null)
}

/// Which `state_event` moves an issue to the state named, of the two `ISSUE_STATES` GitLab has.
fn state_event(state: &str) -> Option<&'static str> {
    match state.trim() {
        "Closed" => Some("close"),
        "Open" => Some("reopen"),
        _ => None,
    }
}

/// `setState`: GitLab has the two states and takes a `state_event` for each.
async fn set_state(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let wanted = input.state.clone().unwrap_or_default();
    let Some(event) = state_event(&wanted) else {
        return Err(refused(
            "setState",
            format!("A GitLab issue has no \"{wanted}\" state."),
        ));
    };
    let target = target("setState", input, cwd).await?;
    api::send(
        &target.host,
        "PUT",
        &target.path(),
        Some(json!({ "state_event": event })),
    )
    .await
    .map_err(|error| from_failure("setState", &error))?;
    Ok(Value::Null)
}

/// `setReaction`. GitLab deletes an award by its id and takes no emoji name there, so the
/// reader's own award of that name is looked up first. Nothing to delete is success.
async fn react(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let target = target("setReaction", input, cwd).await?;
    let content = input.content.unwrap_or("thumbs-up");
    let name = super::shared::award_name(content)
        .ok_or_else(|| refused("setReaction", "GitLab knows no such reaction."))?;
    let subject = match &input.subject_id {
        None => format!("{}/award_emoji", target.path()),
        Some(id) => {
            if issue_number(id).is_none() {
                return Err(refused(
                    "setReaction",
                    "The comment id names no GitLab note.",
                ));
            }
            format!("{}/notes/{}/award_emoji", target.path(), id.trim())
        }
    };
    if input.reacted == Some(true) {
        api::send(
            &target.host,
            "POST",
            &format!("{subject}?name={}", api::encode(name)),
            None,
        )
        .await
        .map_err(|error| from_failure("setReaction", &error))?;
        return Ok(Value::Null);
    }
    let login = viewer("setReaction", &target.host).await?;
    let mut page = 1;
    loop {
        let body = api::get(&target.host, &paged(&subject, page))
            .await
            .map_err(|error| from_failure("setReaction", &error))?;
        let awards = rows(&body);
        let own = awards.iter().find(|award| {
            super::shared::field(award, "name")
                .is_some_and(|given| given.eq_ignore_ascii_case(name))
                && trimmed(award.get("user").and_then(|user| user.get("username"))).as_deref()
                    == Some(login.as_str())
        });
        if let Some(id) = own
            .and_then(|award| award.get("id"))
            .and_then(Value::as_i64)
        {
            api::send(&target.host, "DELETE", &format!("{subject}/{id}"), None)
                .await
                .map_err(|error| from_failure("setReaction", &error))?;
            return Ok(Value::Null);
        }
        // An empty raw page establishes exhaustion even when the host caps the page size.
        if awards.is_empty() {
            return Ok(Value::Null);
        }
        page += 1;
        if page > MAX_ACTIVITY_PAGES {
            return Ok(Value::Null);
        }
    }
}

/// `listTemplates`: GitLab has no switch that forbids an issue filed from nothing.
async fn templates(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let host = host_for(input.host.as_deref(), cwd).await;
    let scope = api::project_path(input.scope.trim());
    let listed = api::get(&host, &format!("projects/{scope}/templates/issues"))
        .await
        .map_err(|error| from_failure("listTemplates", &error))?;
    let mut templates = Vec::new();
    for (key, name) in convert::template_entries(&rows(&listed))
        .into_iter()
        .take(TEMPLATE_LIMIT)
    {
        let path = format!("projects/{scope}/templates/issues/{}", api::encode(&key));
        let body = api::get(&host, &path)
            .await
            .map_err(|error| from_failure("listTemplates", &error))?;
        templates.push(convert::template(&key, &name, &body));
    }
    Ok(json!({ "templates": templates, "blankIssuesEnabled": true }))
}

/// `listCandidates`.
async fn candidates(input: &Input, cwd: &std::path::Path) -> Result<Value, Value> {
    let host = host_for(input.host.as_deref(), cwd).await;
    let scope = api::project_path(input.scope.trim());
    let labels = api::get(&host, &paged(&format!("projects/{scope}/labels"), 1))
        .await
        .map_err(|error| from_failure("listCandidates", &error))?;
    let members = api::get(&host, &paged(&format!("projects/{scope}/members/all"), 1))
        .await
        .map_err(|error| from_failure("listCandidates", &error))?;
    let labels = convert::label_candidates(&rows(&labels));
    let assignees = convert::assignee_candidates(&rows(&members));
    Ok(json!({
        "labels": labels,
        "assignees": assignees,
        "truncated": labels.len() >= PAGE_SIZE || assignees.len() >= PAGE_SIZE,
    }))
}

/// The scopes of a checkout's GitLab remotes, for a caller that lists what a project is bound to.
pub async fn bindings(cwd: &std::path::Path) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    for remote in remotes::list(cwd).await {
        if let Some((host, scope)) = remotes::parse_remote(&remote.url)
            && !remotes::is_github_host(&host)
            && !found
                .iter()
                .any(|(seen, path)| *seen == host && *path == scope)
        {
            found.push((host, scope));
        }
    }
    found
}

/// Whether the award page carried any reaction at all, which a test reads.
#[cfg(test)]
fn award_count(page: &convert::AwardPage) -> usize {
    page.by_note.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_is_a_page_number_and_an_optional_awards_cursor() {
        assert_eq!(parse_comments_cursor("2"), Some((2, None)));
        assert_eq!(
            parse_comments_cursor("2:abc"),
            Some((2, Some("abc".to_owned())))
        );
        assert_eq!(parse_comments_cursor("0"), None);
        assert_eq!(parse_comments_cursor("x"), None);
    }

    #[test]
    fn a_comments_cursor_joins_both_pages() {
        assert_eq!(comments_cursor(None, Some("abc")), Value::Null);
        assert_eq!(comments_cursor(Some(3), None), json!("3"));
        assert_eq!(comments_cursor(Some(3), Some("abc")), json!("3:abc"));
    }

    #[test]
    fn an_issue_key_is_an_iid() {
        assert_eq!(issue_number("12"), Some(12));
        assert_eq!(issue_number("#12"), Some(12));
        assert_eq!(issue_number("abc"), None);
        assert_eq!(issue_number("0"), None);
    }

    #[test]
    fn awards_are_grouped_by_the_note_they_are_on() {
        let data = json!({
            "currentUser": { "username": "octo" },
            "project": { "mergeRequest": { "notes": {
                "pageInfo": { "hasNextPage": false, "endCursor": "z" },
                "nodes": [{
                    "id": "gid://gitlab/Note/7",
                    "awardEmoji": { "nodes": [{ "name": "tada", "user": { "username": "ada" } }] },
                }],
            } } },
        });
        let page = convert::award_page(&data);
        assert_eq!(award_count(&page), 1);
        assert_eq!(page.next_cursor, None);
        assert_eq!(
            page.by_note["7"],
            json!([{ "content": "hooray", "count": 1, "actors": ["ada"], "viewerHasReacted": false }])
        );
    }

    #[test]
    fn a_state_name_maps_to_the_event_gitlab_takes() {
        assert_eq!(state_event("Closed"), Some("close"));
        assert_eq!(state_event("Open"), Some("reopen"));
        assert_eq!(state_event("Duplicate"), None);
    }
}
