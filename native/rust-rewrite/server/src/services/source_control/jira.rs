//! Jira Cloud as an issue tracker, ported from `packages/issue-tracker-jira`.
//!
//! A scope is a project key (`ENG`) and an issue key its own (`ENG-123`). A
//! status is closed when its category is Done. An issue moves only along the
//! transitions its workflow offers from where it stands, so those are the states
//! a detail lists. Everything goes through the REST API (v3) at the site saved
//! beside the account's email and API token, signed with basic auth. Jira writes
//! its refusals for people, so they pass through.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::standalone::{
    self, Answer, CandidatesInput, CreateInput, ListInput, ReactionInput, Reason, Refusal, Session,
    UpdateInput, failed, refuse,
};
use super::transport::{self, Response};

#[path = "jira/adf.rs"]
pub mod adf;
#[path = "jira/markdown.rs"]
mod markdown;

/// Every Jira Cloud site; the one this server reads is part of the credential.
pub const HOST: &str = "atlassian.net";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PAGE: i64 = 100;
/// Pages read of a list that only feeds a picker; past it the list is reported
/// truncated.
const MAX_PAGES: i64 = 5;
const COMMENTS_PAGE: i64 = 50;
const CATEGORY_ORDER: [&str; 3] = ["new", "indeterminate", "done"];

const ISSUE_FIELDS: [&str; 10] = [
    "summary",
    "status",
    "project",
    "reporter",
    "assignee",
    "labels",
    "created",
    "updated",
    "resolutiondate",
    "issuetype",
];

/// Only an issue's own page shows these.
const DETAIL_FIELDS: [&str; 6] = [
    "description",
    "priority",
    "parent",
    "subtasks",
    "issuelinks",
    "attachment",
];

/// No reactions: Jira Cloud's public API has none. Templates are the project's
/// issue types, and linked pull requests come from the development panel.
pub fn capabilities() -> Value {
    json!({
        "create": true,
        "edit": true,
        "comment": true,
        "labels": true,
        "assignees": true,
        "reactions": false,
        "templates": true,
        "linkedPullRequests": true,
        "events": true,
        "search": true,
        "internalComments": true,
    })
}

/// Jira answers no per-issue permissions to a read that fails, so everything is
/// offered and the site decides.
fn everything() -> Value {
    json!({
        "setState": true,
        "comment": true,
        "edit": true,
        "labels": true,
        "assignees": true,
    })
}

// -------------------------------------------------------------- the transport

#[derive(Debug)]
struct Site {
    origin: String,
    auth: String,
}

fn site(session: &Session) -> Answer<Site> {
    let origin = session
        .fields
        .get("site")
        .and_then(|site| super::trackers::site_origin(site))
        .ok_or_else(|| {
            refuse(
                Reason::Unauthenticated,
                "Enter the Jira site as yourteam.atlassian.net.",
            )
        })?;
    let email = session
        .fields
        .get("email")
        .map(|email| email.trim())
        .unwrap_or_default();
    if email.is_empty() {
        return Err(refuse(
            Reason::Unauthenticated,
            "Enter the Jira account's email.",
        ));
    }
    Ok(Site {
        auth: super::trackers::basic_auth(email, &session.token),
        origin,
    })
}

/// The one message Jira wrote for a person, out of the three shapes it uses.
fn said(response: &Response) -> Option<String> {
    let body = response.json()?;
    standalone::array(body.get("errorMessages"))
        .iter()
        .filter_map(|message| standalone::text(Some(message)))
        .chain(
            body.get("errors")
                .and_then(Value::as_object)
                .map(|errors| {
                    errors
                        .values()
                        .filter_map(|message| standalone::text(Some(message)))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        )
        .chain(standalone::text(body.get("message")))
        .next()
}

/// Jira's refusal classified as `JiraApi.refusal` classifies it. The transport
/// keeps only the status and the body, so a rate limit carries no `retryAt`.
fn refusal(response: &Response) -> Refusal {
    let said = said(response);
    match response.status {
        429 => refuse(Reason::RateLimited, "Jira's rate limit was reached."),
        401 => refuse(
            Reason::Unauthenticated,
            "Jira rejected the email or API token.",
        ),
        404 => refuse(
            Reason::NotFound,
            said.unwrap_or_else(|| "Jira has nothing at that address.".to_owned()),
        ),
        403 => failed(
            said.unwrap_or_else(|| "This Jira account is not allowed to do that.".to_owned()),
        ),
        status => failed(said.unwrap_or_else(|| format!("Jira returned HTTP {status}."))),
    }
}

fn query(pairs: &[(&str, String)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let written: Vec<String> = pairs
        .iter()
        .map(|(key, value)| format!("{key}={}", super::repository::urlencode(value)))
        .collect();
    format!("?{}", written.join("&"))
}

async fn send(
    session: &Session,
    method: &'static str,
    path: &str,
    pairs: &[(&str, String)],
    body: Option<Value>,
) -> Answer<Value> {
    let site = site(session)?;
    let url = format!("{}{path}{}", site.origin, query(pairs));
    let mut request = transport::http(method, url)
        .header("authorization", &site.auth)
        .header("accept", "application/json")
        .timeout(REQUEST_TIMEOUT);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string().into_bytes());
    }
    let response = request
        .send()
        .await
        .map_err(|failure| standalone::unreachable(&failure, "Jira could not be reached."))?;
    if !response.ok() {
        return Err(refusal(&response));
    }
    // A write answers 204 with no body.
    if response.status == 204 || response.body.trim().is_empty() {
        return Ok(Value::Null);
    }
    response
        .json()
        .ok_or_else(|| failed("Jira returned an unexpected body."))
}

async fn get(session: &Session, path: &str, pairs: &[(&str, String)]) -> Answer<Value> {
    send(session, "GET", path, pairs, None).await
}

// ----------------------------------------------------------------- the shapes

fn field<'a>(issue: &'a Value, key: &str) -> Option<&'a Value> {
    issue.get("fields")?.get(key)
}

fn string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

fn named(value: Option<&Value>) -> Option<String> {
    value.and_then(|value| string(value.get("name")))
}

/// Jira writes `+0000` where ISO 8601 has `+00:00`.
fn iso(value: &str) -> String {
    let spelled = {
        let bytes = value.as_bytes();
        match bytes.len().checked_sub(5) {
            Some(at)
                if (bytes[at] == b'+' || bytes[at] == b'-')
                    && bytes[at + 1..].iter().all(u8::is_ascii_digit) =>
            {
                format!("{}:{}", &value[..at + 3], &value[at + 3..])
            }
            _ => value.to_owned(),
        }
    };
    match spelled.parse::<jiff::Timestamp>() {
        Ok(at) => format!("{at:.3}"),
        Err(_) => value.to_owned(),
    }
}

fn is_closed(status: Option<&Value>) -> bool {
    status
        .and_then(|status| status.get("statusCategory"))
        .and_then(|category| string(category.get("key")))
        .as_deref()
        == Some("done")
}

fn to_state(status: Option<&Value>) -> Value {
    json!({
        "category": if is_closed(status) { "closed" } else { "open" },
        "name": status.and_then(|status| string(status.get("name"))).unwrap_or_default(),
    })
}

/// The login is the display name, which is all Jira Cloud shows of a person;
/// the account id that filters and writes need is looked up from it inside this
/// driver.
fn to_actor(user: &Value) -> Value {
    let display = string(user.get("displayName"));
    let login = display
        .as_ref()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| string(user.get("accountId")))
        .unwrap_or_default();
    standalone::actor(
        &login,
        display.as_deref(),
        user.get("avatarUrls")
            .and_then(|urls| urls.get("48x48"))
            .and_then(Value::as_str),
        string(user.get("accountType")).as_deref() == Some("app"),
    )
}

fn actor_of(user: Option<&Value>) -> Value {
    match user.filter(|user| user.is_object()) {
        None => Value::Null,
        Some(user) => to_actor(user),
    }
}

fn issue_url(origin: &str, key: &str) -> String {
    format!("{origin}/browse/{key}")
}

fn to_summary(issue: &Value, origin: &str, comment_count: i64) -> Map<String, Value> {
    let key = string(issue.get("key")).unwrap_or_default();
    let status = field(issue, "status");
    let mut summary = Map::new();
    summary.insert("key".into(), json!(key));
    summary.insert("displayKey".into(), json!(key));
    summary.insert(
        "title".into(),
        json!(standalone::raw(field(issue, "summary"))),
    );
    summary.insert("url".into(), json!(issue_url(origin, &key)));
    summary.insert("author".into(), actor_of(field(issue, "reporter")));
    summary.insert("state".into(), to_state(status));
    summary.insert(
        "createdAt".into(),
        json!(iso(&standalone::raw(field(issue, "created")))),
    );
    summary.insert(
        "updatedAt".into(),
        json!(iso(&standalone::raw(field(issue, "updated")))),
    );
    summary.insert(
        "closedAt".into(),
        match string(field(issue, "resolutiondate")) {
            Some(at) if is_closed(status) => json!(iso(&at)),
            _ => Value::Null,
        },
    );
    summary.insert(
        "assignees".into(),
        match field(issue, "assignee").filter(|user| user.is_object()) {
            None => json!([]),
            Some(user) => json!([to_actor(user)]),
        },
    );
    summary.insert(
        "labels".into(),
        Value::Array(
            standalone::array(field(issue, "labels"))
                .iter()
                .filter_map(|label| label.as_str())
                .map(|name| json!({ "name": name, "color": null }))
                .collect(),
        ),
    );
    summary.insert("commentCount".into(), json!(comment_count));
    if let Some(issue_type) = named(field(issue, "issuetype"))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
    {
        summary.insert("issueType".into(), json!(issue_type));
    }
    summary
}

/// Where the issue stands and everywhere its workflow lets this account move
/// it, in board order.
fn to_states(issue: &Value) -> Value {
    let transitions = standalone::array(issue.get("transitions"));
    if transitions.is_empty() {
        return json!([]);
    }
    let mut by_name: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut remember = |status: Option<&Value>| {
        let Some(status) = status.filter(|status| status.is_object()) else {
            return;
        };
        let name = string(status.get("name")).unwrap_or_default();
        match seen.iter().position(|known| *known == name) {
            // A later status of the same name replaces the earlier, as a map does.
            Some(at) => by_name[at] = status.clone(),
            None => {
                seen.push(name);
                by_name.push(status.clone());
            }
        }
    };
    remember(field(issue, "status"));
    for transition in &transitions {
        remember(transition.get("to"));
    }
    let rank = |status: &Value| {
        CATEGORY_ORDER
            .iter()
            .position(|known| {
                Some(*known)
                    == status
                        .get("statusCategory")
                        .and_then(|category| category.get("key"))
                        .and_then(Value::as_str)
            })
            .unwrap_or(1)
    };
    by_name.sort_by_key(rank);
    Value::Array(
        by_name
            .iter()
            .map(|status| to_state(Some(status)))
            .collect(),
    )
}

fn to_relation_ref(origin: &str, related: &Value) -> Value {
    let key = string(related.get("key")).unwrap_or_default();
    let mut reference = Map::new();
    reference.insert("key".into(), json!(key));
    reference.insert(
        "title".into(),
        json!(
            string(
                related
                    .get("fields")
                    .and_then(|fields| fields.get("summary"))
            )
            .map(|title| title.trim().to_owned())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| key.clone())
        ),
    );
    reference.insert("url".into(), json!(issue_url(origin, &key)));
    if let Some(status) = related
        .get("fields")
        .and_then(|fields| fields.get("status"))
        .filter(|status| status.is_object())
    {
        reference.insert("state".into(), to_state(Some(status)));
    }
    Value::Object(reference)
}

fn to_linked_issues(origin: &str, links: &[Value]) -> Value {
    let mut linked: Vec<Value> = Vec::new();
    for link in links {
        let kind = link.get("type");
        let name = || named(kind).unwrap_or_default();
        let relation = |direction: &str| {
            string(kind.and_then(|kind| kind.get(direction)))
                .map(|relation| relation.trim().to_owned())
                .filter(|relation| !relation.is_empty())
                .unwrap_or_else(name)
        };
        let (related, relation) = match (
            link.get("outwardIssue").filter(|issue| issue.is_object()),
            link.get("inwardIssue").filter(|issue| issue.is_object()),
        ) {
            (Some(outward), _) => (outward, relation("outward")),
            (None, Some(inward)) => (inward, relation("inward")),
            (None, None) => continue,
        };
        let mut reference = to_relation_ref(origin, related);
        reference["relation"] = json!(relation);
        linked.push(reference);
    }
    Value::Array(linked)
}

fn to_attachments(attachments: &[Value]) -> Value {
    Value::Array(
        attachments
            .iter()
            .filter_map(|item| {
                let filename = standalone::text(item.get("filename"))?;
                let url = string(item.get("content")).filter(|url| !url.trim().is_empty())?;
                Some(json!({
                    "id": string(item.get("id")).unwrap_or_default(),
                    "filename": filename,
                    "url": url,
                    "mimeType": standalone::text(item.get("mimeType"))
                        .map_or(Value::Null, |kind| json!(kind)),
                    "size": item
                        .get("size")
                        .and_then(Value::as_f64)
                        .filter(|size| *size >= 0.0)
                        .map_or(Value::Null, |size| json!(size.trunc() as i64)),
                }))
            })
            .collect(),
    )
}

/// `<host>/<repository>/pull/1`, as GitHub, GitLab (`-/merge_requests`) or
/// Bitbucket write it.
fn to_linked_pull_requests(pulls: &[Value]) -> Value {
    static PULL_REQUEST_URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^https://[^/]+/(.+?)/(?:pull|-/merge_requests|pull-requests)/(\d+)/?([?#].*)?$",
        )
        .expect("the pull request pattern compiles")
    });
    let mut seen: Vec<String> = Vec::new();
    let mut linked: Vec<Value> = Vec::new();
    for pull in pulls {
        let url = string(pull.get("url")).unwrap_or_default();
        let Some(found) = PULL_REQUEST_URL.captures(&url) else {
            continue;
        };
        if seen.contains(&url) {
            continue;
        }
        seen.push(url.clone());
        let status = string(pull.get("status")).map(|status| status.to_uppercase());
        let state = match status.as_deref() {
            Some("MERGED") => "merged",
            Some("OPEN" | "DRAFT") => "open",
            _ => "closed",
        };
        linked.push(json!({
            "repository": found.get(1).map(|found| found.as_str()).unwrap_or_default(),
            "number": found
                .get(2)
                .and_then(|found| found.as_str().parse::<i64>().ok())
                .unwrap_or(0),
            "title": string(pull.get("name"))
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| url.clone()),
            "url": url,
            "state": state,
            "isDraft": status.as_deref() == Some("DRAFT"),
            "closesIssue": false,
        }));
    }
    Value::Array(linked)
}

fn to_comment(comment: &Value, issue_url: &str) -> Value {
    let id = string(comment.get("id")).unwrap_or_default();
    let mut mapped = Map::new();
    mapped.insert("id".into(), json!(id));
    mapped.insert("author".into(), actor_of(comment.get("author")));
    mapped.insert(
        "body".into(),
        json!(adf::adf_to_markdown(comment.get("body"))),
    );
    mapped.insert(
        "createdAt".into(),
        json!(iso(&standalone::raw(comment.get("created")))),
    );
    mapped.insert(
        "url".into(),
        json!(format!("{issue_url}?focusedCommentId={id}")),
    );
    if comment.get("jsdPublic").and_then(Value::as_bool) == Some(false) {
        mapped.insert("internal".into(), json!(true));
    }
    Value::Object(mapped)
}

fn words(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Jira records a resolution beside the status change that closes or reopens an
/// issue.
fn to_events(histories: &[Value]) -> Value {
    let mut events: Vec<Value> = Vec::new();
    for entry in histories {
        let id = string(entry.get("id")).unwrap_or_default();
        let actor = actor_of(entry.get("author"));
        let created_at = iso(&standalone::raw(entry.get("created")));
        let items = standalone::array(entry.get("items"));
        let resolution = items
            .iter()
            .find(|item| string(item.get("field")).as_deref() == Some("resolution"));
        let mut add = |kind: &str, detail: Option<String>, suffix: String| {
            events.push(json!({
                "id": format!("{id}:{suffix}"),
                "kind": kind,
                "actor": actor.clone(),
                "createdAt": created_at,
                "detail": detail
                    .map(|detail| detail.trim().to_owned())
                    .filter(|detail| !detail.is_empty())
                    .map_or(Value::Null, |detail| json!(detail)),
            }));
        };
        for (index, item) in items.iter().enumerate() {
            let from = string(item.get("fromString"));
            let to = string(item.get("toString"));
            match string(item.get("field")).unwrap_or_default().as_str() {
                "status" => {
                    let kind = match resolution {
                        None => "state-changed",
                        Some(resolution) => {
                            if resolution.get("toString").is_some_and(|to| !to.is_null()) {
                                "closed"
                            } else {
                                "reopened"
                            }
                        }
                    };
                    add(kind, to, format!("status{index}"));
                }
                "labels" => {
                    let before = words(from.as_deref());
                    let after = words(to.as_deref());
                    for label in &after {
                        if !before.contains(label) {
                            add("labeled", Some(label.clone()), format!("label+{label}"));
                        }
                    }
                    for label in &before {
                        if !after.contains(label) {
                            add("unlabeled", Some(label.clone()), format!("label-{label}"));
                        }
                    }
                }
                "assignee" => {
                    if let Some(from) = from {
                        add("unassigned", Some(from), format!("unassigned{index}"));
                    }
                    if let Some(to) = to {
                        add("assigned", Some(to), format!("assigned{index}"));
                    }
                }
                "summary" => {
                    if let Some(to) = to {
                        add("renamed", Some(to), format!("summary{index}"));
                    }
                }
                _ => {}
            }
        }
    }
    Value::Array(events)
}

// -------------------------------------------------------------------- the JQL

/// A JQL string literal.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn involvement_clause(involvement: &str) -> Option<&'static str> {
    match involvement {
        "assigned" => Some("assignee = currentUser()"),
        "authored" => Some("reporter = currentUser()"),
        // Jira cannot search for mentions of a person; watching is the nearest
        // it keeps.
        "mentioned" => Some("watcher = currentUser()"),
        _ => None,
    }
}

/// A raw `jql:` search, split from an optional trailing `ORDER BY ...`.
struct RawJql {
    predicate: String,
    order_by: Option<String>,
}

fn parse_raw_jql(query: &str) -> Option<RawJql> {
    static ORDER_BY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\border\s+by\s+(.+)$").expect("the order pattern compiles")
    });
    if query.len() < 4 || !query[..4].eq_ignore_ascii_case("jql:") {
        return None;
    }
    let raw = query[4..].trim();
    match ORDER_BY.captures(raw) {
        None => Some(RawJql {
            predicate: raw.to_owned(),
            order_by: None,
        }),
        Some(found) => {
            let whole = found.get(0).expect("the match has a span");
            Some(RawJql {
                predicate: raw[..whole.start()].trim().to_owned(),
                order_by: found
                    .get(1)
                    .map(|order| order.as_str().trim().to_owned())
                    .filter(|order| !order.is_empty()),
            })
        }
    }
}

fn project_key(scope: &str) -> String {
    scope.trim().to_uppercase()
}

fn not_found() -> Refusal {
    refuse(
        Reason::NotFound,
        "Jira has no issue by that key, or this account cannot see it.",
    )
}

fn require_key(key: &str) -> Answer<String> {
    static KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[A-Z][A-Z0-9_]*-[1-9][0-9]*$").expect("the key pattern compiles")
    });
    let trimmed = key.trim().to_uppercase();
    if KEY.is_match(&trimmed) {
        Ok(trimmed)
    } else {
        Err(not_found())
    }
}

/// The key a write names, refused unless it is one of the bound project's.
fn require_project_key(session: &Session, key: &str) -> Answer<String> {
    let key = require_key(key)?;
    let project = project_key(&session.scope);
    if !key.starts_with(&format!("{project}-")) {
        return Err(failed(format!(
            "{key} does not belong to Jira project {project}."
        )));
    }
    Ok(key)
}

fn same_text(left: Option<&str>, right: &str) -> bool {
    left.is_some_and(|left| left.trim().to_lowercase() == right.trim().to_lowercase())
}

fn matches_user(user: &Value, named: &str) -> bool {
    string(user.get("accountId")).as_deref() == Some(named)
        || same_text(user.get("displayName").and_then(Value::as_str), named)
        || same_text(user.get("emailAddress").and_then(Value::as_str), named)
}

// ------------------------------------------------------------------ the reads

async fn find_users(session: &Session, named: &str) -> Answer<Vec<Value>> {
    let found = get(
        session,
        "/rest/api/3/user/search",
        &[("query", named.to_owned()), ("maxResults", "20".to_owned())],
    )
    .await?;
    Ok(standalone::array(Some(&found)))
}

/// Reads pages until Jira has no more or the cap is reached. This endpoint drops
/// entries after paging, so only an empty page ends it.
async fn assignable(
    session: &Session,
    project: &str,
    filter: Option<(&str, String)>,
) -> Answer<(Vec<Value>, bool)> {
    let mut users: Vec<Value> = Vec::new();
    for page in 0..MAX_PAGES {
        let mut pairs = vec![
            ("project", project.to_owned()),
            ("startAt", (page * PAGE).to_string()),
            ("maxResults", PAGE.to_string()),
        ];
        if let Some((key, value)) = &filter {
            pairs.push((key, value.clone()));
        }
        let found = get(session, "/rest/api/3/user/assignable/search", &pairs).await?;
        let batch = standalone::array(Some(&found));
        let empty = batch.is_empty();
        users.extend(batch);
        if empty {
            return Ok((users, false));
        }
    }
    Ok((users, true))
}

async fn assignable_page(
    session: &Session,
    project: &str,
    start_at: i64,
    search: Option<&str>,
) -> Answer<(Vec<Value>, bool)> {
    let mut pairs = vec![
        ("project", project.to_owned()),
        ("startAt", start_at.to_string()),
        ("maxResults", PAGE.to_string()),
    ];
    if let Some(search) = search {
        pairs.push(("query", search.to_owned()));
    }
    let found = get(session, "/rest/api/3/user/assignable/search", &pairs).await?;
    let users = standalone::array(Some(&found));
    // Jira drops people the caller may not see after paging, so only a full page
    // promises more.
    let more = users.len() as i64 == PAGE;
    Ok((users, more))
}

/// A picker search past the pages read sends an account id, which user search
/// does not match.
async fn assignable_beyond_pages(
    session: &Session,
    project: &str,
    named: &str,
) -> Answer<Option<Value>> {
    let by_name = find_users(session, named)
        .await?
        .into_iter()
        .find(|user| matches_user(user, named));
    if by_name.is_some() || named.contains([' ', '@']) {
        return Ok(by_name);
    }
    let (users, _) = assignable(session, project, Some(("accountId", named.to_owned()))).await?;
    Ok(users
        .into_iter()
        .find(|user| string(user.get("accountId")).as_deref() == Some(named)))
}

/// The account a client named by display name, email or id, among those the
/// project assigns.
async fn account_id(session: &Session, assignees: &[String]) -> Answer<Option<String>> {
    let Some(first) = assignees.first() else {
        return Ok(None);
    };
    if assignees.len() > 1 {
        return Err(failed("A Jira issue has one assignee at most."));
    }
    let project = project_key(&session.scope);
    let (users, _) = assignable(session, &project, None).await?;
    // Jira hides users after paging, so the pages read never prove someone is
    // missing.
    let found = match users.iter().find(|user| matches_user(user, first)) {
        Some(found) => Some(found.clone()),
        None => assignable_beyond_pages(session, &project, first).await?,
    };
    match found {
        None => Err(failed(format!(
            "\"{first}\" cannot be assigned issues in this Jira project."
        ))),
        Some(found) => Ok(string(found.get("accountId"))),
    }
}

fn label_names(labels: &[String]) -> Answer<Vec<String>> {
    labels
        .iter()
        .map(|label| {
            if label.trim().contains(char::is_whitespace) {
                Err(failed(format!("A Jira label has no spaces: \"{label}\".")))
            } else {
                Ok(label.trim().to_owned())
            }
        })
        .collect()
}

/// The types this account can file in the project.
async fn issue_types(session: &Session, project: &str) -> Answer<Vec<Value>> {
    let answer = get(
        session,
        &format!(
            "/rest/api/3/issue/createmeta/{}/issuetypes",
            super::repository::urlencode(project)
        ),
        &[("maxResults", PAGE.to_string())],
    )
    .await?;
    Ok(standalone::array(answer.get("issueTypes")))
}

fn is_subtask(issue_type: &Value) -> bool {
    issue_type.get("subtask").and_then(Value::as_bool) == Some(true)
}

/// With the description, the transitions the account may make, and the history.
async fn read_issue(session: &Session, key: &str) -> Answer<Value> {
    let fields: Vec<&str> = ISSUE_FIELDS
        .iter()
        .chain(DETAIL_FIELDS.iter())
        .copied()
        .collect();
    let issue = get(
        session,
        &format!("/rest/api/3/issue/{}", super::repository::urlencode(key)),
        &[
            ("fields", fields.join(",")),
            ("expand", "transitions,changelog".to_owned()),
        ],
    )
    .await?;
    if !issue.get("fields").is_some_and(Value::is_object) {
        return Err(failed("Jira returned an unexpected body."));
    }
    Ok(issue)
}

/// Newest first, `start_at` counting from the newest.
async fn read_comments(session: &Session, key: &str, start_at: i64) -> Answer<(Vec<Value>, i64)> {
    let page = get(
        session,
        &format!(
            "/rest/api/3/issue/{}/comment",
            super::repository::urlencode(key)
        ),
        &[
            ("startAt", start_at.to_string()),
            ("maxResults", COMMENTS_PAGE.to_string()),
            ("orderBy", "-created".to_owned()),
        ],
    )
    .await?;
    let comments = standalone::array(page.get("comments"));
    let total = page
        .get("total")
        .and_then(Value::as_i64)
        .unwrap_or(comments.len() as i64);
    Ok((comments, total))
}

/// The pull requests Jira's development panel shows, from every connected tool.
/// Jira serves these from an undocumented API, so a failure means none.
async fn pull_requests(session: &Session, issue_id: &str) -> Answer<Vec<Value>> {
    let summary = get(
        session,
        "/rest/dev-status/latest/issue/summary",
        &[("issueId", issue_id.to_owned())],
    )
    .await?;
    let tools: Vec<String> = summary
        .get("summary")
        .and_then(|summary| summary.get("pullrequest"))
        .and_then(|pulls| pulls.get("byInstanceType"))
        .and_then(Value::as_object)
        .map(|by_type| {
            by_type
                .iter()
                .filter(|(_, tool)| tool.get("count").and_then(Value::as_f64).unwrap_or(0.0) > 0.0)
                .map(|(application_type, _)| application_type.clone())
                .collect()
        })
        .unwrap_or_default();
    let mut pulls: Vec<Value> = Vec::new();
    for application_type in tools {
        let detail = get(
            session,
            "/rest/dev-status/latest/issue/detail",
            &[
                ("issueId", issue_id.to_owned()),
                ("applicationType", application_type),
                ("dataType", "pullrequest".to_owned()),
            ],
        )
        .await;
        let Ok(detail) = detail else { continue };
        for entry in standalone::array(detail.get("detail")) {
            pulls.extend(standalone::array(entry.get("pullRequests")));
        }
    }
    Ok(pulls)
}

// ---------------------------------------------------------------- the methods

pub async fn viewer_login(session: &Session) -> Answer<String> {
    let me = get(session, "/rest/api/3/myself", &[]).await?;
    Ok(to_actor(&me)["login"]
        .as_str()
        .unwrap_or_default()
        .to_owned())
}

pub async fn list(session: &Session, input: &ListInput) -> Answer<(Vec<Value>, Option<String>)> {
    let project = project_key(&session.scope);
    let origin = site(session)?.origin;
    // The filter names a person as issues do; JQL is only exact about an
    // account id.
    let assignee = match (&input.assignee_id, &input.assignee) {
        (Some(id), _) => Some(id.clone()),
        (None, None) => None,
        (None, Some(named)) => Some(
            find_users(session, named)
                .await?
                .iter()
                .find(|user| same_text(user.get("displayName").and_then(Value::as_str), named))
                .and_then(|user| string(user.get("accountId")))
                .unwrap_or_else(|| named.clone()),
        ),
    };
    // `jql:` hands the rest to Jira as written, ANDed with the project and
    // filters.
    let raw_jql = input.query.as_deref().and_then(parse_raw_jql);
    let text = match raw_jql {
        None => input.query.clone(),
        Some(_) => None,
    };
    // `ENG-12`, `#12` or `12` also asks for that one issue of this project.
    let reference = text.as_deref().and_then(|text| {
        let pattern = regex::Regex::new(&format!(
            r"(?i)^(?:{}-|#)?([1-9][0-9]*)$",
            regex::escape(&project)
        ))
        .ok()?;
        pattern
            .captures(text.trim())
            .and_then(|found| found.get(1).map(|number| number.as_str().to_owned()))
    });
    let involvement = match input.jira_involvement() {
        Some(_) => Some("(assignee = currentUser() OR reporter = currentUser())".to_owned()),
        None => involvement_clause(input.involvement()).map(str::to_owned),
    };
    let order_by = raw_jql
        .as_ref()
        .and_then(|raw| raw.order_by.clone())
        .unwrap_or_else(|| {
            let field = if input.sort == "created" {
                "created"
            } else {
                "updated"
            };
            format!("{field} DESC")
        });
    let jql = |with_reference: bool| {
        let mut clauses = vec![format!("project = {}", quoted(&project))];
        if input.state != "all" {
            clauses.push(format!(
                "statusCategory {} Done",
                if input.state == "closed" { "=" } else { "!=" }
            ));
        }
        if let Some(involvement) = &involvement {
            clauses.push(involvement.clone());
        }
        if let Some(assignee) = &assignee {
            clauses.push(format!("assignee = {}", quoted(assignee)));
        }
        for label in &input.labels {
            clauses.push(format!("labels = {}", quoted(label)));
        }
        if !input.issue_types.is_empty() {
            let written: Vec<String> = input.issue_types.iter().map(|kind| quoted(kind)).collect();
            clauses.push(format!("issuetype in ({})", written.join(", ")));
        }
        if !input.states.is_empty() {
            let written: Vec<String> = input.states.iter().map(|state| quoted(state)).collect();
            clauses.push(format!("status in ({})", written.join(", ")));
        }
        if let Some(raw) = raw_jql.as_ref().filter(|raw| !raw.predicate.is_empty()) {
            clauses.push(format!("({})", raw.predicate));
        }
        if let Some(text) = &text {
            clauses.push(match &reference {
                Some(number) if with_reference => format!(
                    "(text ~ {} OR key = {})",
                    quoted(text),
                    quoted(&format!("{project}-{number}"))
                ),
                _ => format!("text ~ {}", quoted(text)),
            });
        }
        format!("{} ORDER BY {order_by}", clauses.join(" AND "))
    };
    let cursor = input
        .cursors
        .as_ref()
        .and_then(|cursors| cursors.first().map(|(_, cursor)| cursor.clone()));
    let search = |jql: String| {
        let cursor = cursor.clone();
        async move {
            let mut body = json!({
                "jql": jql,
                "maxResults": input.limit,
                "fields": ISSUE_FIELDS,
            });
            if let Some(cursor) = cursor {
                body["nextPageToken"] = json!(cursor);
            }
            send(session, "POST", "/rest/api/3/search/jql", &[], Some(body)).await
        }
    };
    let page = match search(jql(true)).await {
        // Jira refuses the whole query over a key that names no issue.
        Err(refusal) if reference.is_some() && refusal.reason == Reason::Failed => {
            search(jql(false)).await?
        }
        other => other?,
    };
    let items = standalone::array(page.get("issues"))
        .iter()
        .map(|issue| Value::Object(to_summary(issue, &origin, 0)))
        .collect();
    Ok((items, string(page.get("nextPageToken"))))
}

pub async fn detail(session: &Session, key: &str) -> Answer<Map<String, Value>> {
    let key = require_key(key)?;
    let origin = site(session)?.origin;
    let permissions = [
        "TRANSITION_ISSUES",
        "ADD_COMMENTS",
        "EDIT_ISSUES",
        "ASSIGN_ISSUES",
    ];
    let asked = [
        ("issueKey", key.clone()),
        ("permissions", permissions.join(",")),
    ];
    let (issue, comments, allowed, me) = tokio::join!(
        read_issue(session, &key),
        read_comments(session, &key, 0),
        get(session, "/rest/api/3/mypermissions", &asked),
        get(session, "/rest/api/3/myself", &[]),
    );
    let issue = issue?;
    let (comments, total) = comments?;
    // An undocumented API: when it moves or refuses, the issue still opens.
    let pulls = pull_requests(session, &standalone::raw(issue.get("id")))
        .await
        .unwrap_or_default();
    let mut detail = to_summary(&issue, &origin, total);
    let url = standalone::raw(detail.get("url"));
    detail.insert(
        "body".into(),
        json!(adf::adf_to_markdown(field(&issue, "description"))),
    );
    detail.insert(
        "viewer".into(),
        match me.as_ref().ok().filter(|me| me.is_object()) {
            None => Value::Null,
            Some(me) => to_actor(me)["login"].clone(),
        },
    );
    detail.insert(
        "viewerPermissions".into(),
        match allowed.as_ref().ok().and_then(|allowed| {
            allowed
                .get("permissions")
                .filter(|permissions| permissions.is_object())
        }) {
            None => everything(),
            Some(allowed) => {
                let held = |name: &str| {
                    allowed
                        .get(name)
                        .and_then(|permission| permission.get("havePermission"))
                        .and_then(Value::as_bool)
                        == Some(true)
                };
                json!({
                    "setState": held("TRANSITION_ISSUES"),
                    "comment": held("ADD_COMMENTS"),
                    "edit": held("EDIT_ISSUES"),
                    "labels": held("EDIT_ISSUES"),
                    "assignees": held("ASSIGN_ISSUES"),
                })
            }
        },
    );
    detail.insert("states".into(), to_states(&issue));
    detail.insert(
        "comments".into(),
        Value::Array(
            comments
                .iter()
                .map(|comment| to_comment(comment, &url))
                .collect(),
        ),
    );
    if string(field(&issue, "project").and_then(|project| project.get("projectTypeKey"))).as_deref()
        == Some("service_desk")
    {
        detail.insert("commentAudiences".into(), json!(true));
    }
    detail.insert(
        "commentsCursor".into(),
        if total > comments.len() as i64 {
            json!(comments.len().to_string())
        } else {
            Value::Null
        },
    );
    detail.insert(
        "events".into(),
        to_events(&standalone::array(
            issue.get("changelog").and_then(|log| log.get("histories")),
        )),
    );
    detail.insert("linkedPullRequests".into(), to_linked_pull_requests(&pulls));
    if let Some(priority) = named(field(&issue, "priority"))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
    {
        detail.insert("priority".into(), json!(priority));
    }
    if let Some(parent) = field(&issue, "parent").filter(|parent| parent.is_object()) {
        detail.insert("parent".into(), to_relation_ref(&origin, parent));
    }
    let subtasks: Vec<Value> = standalone::array(field(&issue, "subtasks"))
        .iter()
        .map(|sub| to_relation_ref(&origin, sub))
        .collect();
    if !subtasks.is_empty() {
        detail.insert("subtasks".into(), Value::Array(subtasks));
    }
    let linked = to_linked_issues(&origin, &standalone::array(field(&issue, "issuelinks")));
    if !standalone::array(Some(&linked)).is_empty() {
        detail.insert("linkedIssues".into(), linked);
    }
    let attachments = to_attachments(&standalone::array(field(&issue, "attachment")));
    if !standalone::array(Some(&attachments)).is_empty() {
        detail.insert("attachments".into(), attachments);
    }
    Ok(detail)
}

pub async fn comments(session: &Session, key: &str, cursor: &str) -> Answer<Value> {
    let key = require_key(key)?;
    let start_at = cursor
        .parse::<i64>()
        .ok()
        .filter(|at| *at >= 0)
        .unwrap_or(0);
    let origin = site(session)?.origin;
    let (comments, total) = read_comments(session, &key, start_at).await?;
    let read = start_at + comments.len() as i64;
    let url = issue_url(&origin, &key);
    Ok(json!({
        "comments": comments
            .iter()
            .map(|comment| to_comment(comment, &url))
            .collect::<Vec<_>>(),
        "nextCursor": if !comments.is_empty() && read < total {
            json!(read.to_string())
        } else {
            Value::Null
        },
    }))
}

pub async fn templates(session: &Session) -> Answer<Value> {
    let types = issue_types(session, &project_key(&session.scope)).await?;
    let templates: Vec<Value> = types
        .iter()
        .filter(|issue_type| !is_subtask(issue_type))
        .map(|issue_type| {
            let name = named(Some(issue_type)).unwrap_or_default();
            json!({
                "key": name,
                "name": name,
                "about": string(issue_type.get("description"))
                    .map(|about| about.trim().to_owned())
                    .unwrap_or_default(),
                "title": "",
                "body": "",
                "labels": [],
                "assignees": [],
            })
        })
        .collect();
    Ok(json!({ "templates": templates, "blankIssuesEnabled": true }))
}

/// Marked as Jira's, so a picker filters by the account id and lets Jira match
/// the search.
fn to_candidate(user: &Value) -> Value {
    let mut candidate = to_actor(user).as_object().cloned().unwrap_or_default();
    candidate.insert(
        "id".into(),
        json!(string(user.get("accountId")).unwrap_or_default()),
    );
    candidate.insert("tracker".into(), json!("jira"));
    Value::Object(candidate)
}

/// One page of the site's labels from `start_at`, or those Jira suggests for a
/// search.
async fn label_page(
    session: &Session,
    start_at: i64,
    search: Option<&str>,
) -> Answer<(Vec<String>, bool)> {
    match search {
        None => {
            let page = get(
                session,
                "/rest/api/3/label",
                &[
                    ("startAt", start_at.to_string()),
                    ("maxResults", PAGE.to_string()),
                ],
            )
            .await?;
            let names = standalone::array(page.get("values"))
                .iter()
                .filter_map(|name| string(Some(name)))
                .collect();
            Ok((
                names,
                page.get("isLast").and_then(Value::as_bool) == Some(false),
            ))
        }
        Some(search) => {
            let page = get(
                session,
                "/rest/api/3/jql/autocompletedata/suggestions",
                &[
                    ("fieldName", "labels".to_owned()),
                    ("fieldValue", search.to_owned()),
                ],
            )
            .await?;
            let names = standalone::array(page.get("results"))
                .iter()
                .filter_map(|result| string(result.get("value")))
                .collect();
            Ok((names, false))
        }
    }
}

async fn all_labels(session: &Session) -> Answer<(Vec<String>, bool)> {
    let mut names: Vec<String> = Vec::new();
    for page in 0..MAX_PAGES {
        let found = get(
            session,
            "/rest/api/3/label",
            &[
                ("startAt", (page * PAGE).to_string()),
                ("maxResults", PAGE.to_string()),
            ],
        )
        .await?;
        let batch: Vec<String> = standalone::array(found.get("values"))
            .iter()
            .filter_map(|name| string(Some(name)))
            .collect();
        let short = (batch.len() as i64) < PAGE;
        names.extend(batch);
        if short {
            return Ok((names, false));
        }
    }
    Ok((names, true))
}

pub async fn candidates(session: &Session, input: &CandidatesInput) -> Answer<Value> {
    let project = project_key(&session.scope);
    let start_at = input.offset.unwrap_or(0);
    let search = input.query.as_deref();
    match input.kind {
        // Every type the project's issues can have, subtasks included.
        Some("issue-types") => {
            let types = get(
                session,
                &format!(
                    "/rest/api/3/project/{}",
                    super::repository::urlencode(&project)
                ),
                &[],
            )
            .await?;
            let names: BTreeSet<String> = standalone::array(types.get("issueTypes"))
                .iter()
                .filter_map(|issue_type| named(Some(issue_type)))
                .collect();
            Ok(json!({
                "labels": [],
                "assignees": [],
                "issueTypes": names.into_iter().collect::<Vec<_>>(),
                "truncated": false,
            }))
        }
        // Every status the project's workflows use, once per issue type.
        Some("states") => {
            let types = get(
                session,
                &format!(
                    "/rest/api/3/project/{}/statuses",
                    super::repository::urlencode(&project)
                ),
                &[],
            )
            .await?;
            let names: BTreeSet<String> = standalone::array(Some(&types))
                .iter()
                .flat_map(|issue_type| standalone::array(issue_type.get("statuses")))
                .filter_map(|status| named(Some(&status)))
                .collect();
            Ok(json!({
                "labels": [],
                "assignees": [],
                "states": names.into_iter().collect::<Vec<_>>(),
                "truncated": false,
            }))
        }
        Some("labels") => {
            let (names, more) = label_page(session, start_at, search).await?;
            Ok(json!({
                "labels": names
                    .iter()
                    .map(|name| json!({ "name": name, "color": null, "description": null }))
                    .collect::<Vec<_>>(),
                "assignees": [],
                "hasMore": more,
                "truncated": more,
            }))
        }
        Some("assignees") => {
            let (users, more) = assignable_page(session, &project, start_at, search).await?;
            Ok(json!({
                "labels": [],
                "assignees": users.iter().map(to_candidate).collect::<Vec<_>>(),
                "hasMore": more,
                "truncated": more,
            }))
        }
        _ => {
            // A person search does not need the label catalogue.
            let (names, labels_truncated) = match search {
                Some(_) => (Vec::new(), false),
                None => all_labels(session).await?,
            };
            let (users, people_truncated) = assignable(
                session,
                &project,
                search.map(|query| ("query", query.to_owned())),
            )
            .await?;
            Ok(json!({
                "labels": names
                    .iter()
                    .filter(|name| !name.trim().is_empty())
                    .map(|name| json!({ "name": name, "color": null, "description": null }))
                    .collect::<Vec<_>>(),
                "assignees": users.iter().map(to_candidate).collect::<Vec<_>>(),
                // Jira filters each assignable page after reading it, so no page
                // shows the list ended.
                "assigneeSearch": true,
                "truncated": labels_truncated || people_truncated,
            }))
        }
    }
}

pub async fn create(session: &Session, input: &CreateInput) -> Answer<Value> {
    let project = project_key(&session.scope);
    let origin = site(session)?.origin;
    let types = issue_types(session, &project).await?;
    let labels = label_names(&input.labels)?;
    let assignee = account_id(session, &input.assignees).await?;
    let standard: Vec<&Value> = types.iter().filter(|kind| !is_subtask(kind)).collect();
    let requested = input
        .issue_type
        .as_ref()
        .map(|kind| kind.trim().to_owned())
        .filter(|kind| !kind.is_empty());
    // Jira files nothing without a type; a Task is the one nearly every project
    // has.
    let issue_type = match &requested {
        None => standard
            .iter()
            .find(|kind| named(Some(kind)).as_deref() == Some("Task"))
            .or_else(|| standard.first())
            .copied(),
        Some(requested) => standard
            .iter()
            .find(|kind| {
                string(kind.get("id")).as_deref() == Some(requested.as_str())
                    || same_text(kind.get("name").and_then(Value::as_str), requested)
            })
            .copied(),
    };
    let Some(issue_type) = issue_type else {
        let available: Vec<String> = standard
            .iter()
            .filter_map(|kind| named(Some(kind)))
            .collect();
        return Err(failed(match &requested {
            None => format!("Jira project {project} has no issue type this account can create."),
            Some(requested) => format!(
                "Jira project {project} has no issue type \"{requested}\". Available: {}.",
                if available.is_empty() {
                    "none".to_owned()
                } else {
                    available.join(", ")
                }
            ),
        }));
    };
    let mut fields = Map::new();
    fields.insert("project".into(), json!({ "key": project }));
    fields.insert(
        "issuetype".into(),
        json!({ "id": string(issue_type.get("id")).unwrap_or_default() }),
    );
    fields.insert("summary".into(), json!(input.title));
    if !input.body.trim().is_empty() {
        fields.insert("description".into(), markdown::to_adf(&input.body));
    }
    if !labels.is_empty() {
        fields.insert("labels".into(), json!(labels));
    }
    if let Some(assignee) = assignee {
        fields.insert("assignee".into(), json!({ "accountId": assignee }));
    }
    let created = send(
        session,
        "POST",
        "/rest/api/3/issue",
        &[],
        Some(json!({ "fields": Value::Object(fields) })),
    )
    .await?;
    let key =
        string(created.get("key")).ok_or_else(|| failed("Jira returned an unexpected body."))?;
    Ok(json!({
        "key": key,
        "displayKey": key,
        "url": issue_url(&origin, &key),
    }))
}

pub async fn comment(
    session: &Session,
    key: &str,
    body: &str,
    audience: Option<&str>,
) -> Answer<Value> {
    let key = require_project_key(session, key)?;
    let issue = get(
        session,
        &format!("/rest/api/3/issue/{}", super::repository::urlencode(&key)),
        &[("fields", "project".to_owned())],
    )
    .await?;
    let service_desk =
        string(field(&issue, "project").and_then(|project| project.get("projectTypeKey")))
            .as_deref()
            == Some("service_desk");
    if !service_desk && audience == Some("internal") {
        return Err(failed(format!(
            "{key} is not in a Service Management project, so it has no internal notes."
        )));
    }
    let written = markdown::to_adf(body);
    // A service desk comment is a reply the customer sees unless marked internal.
    let body = if service_desk {
        json!({
            "body": written,
            "properties": [{
                "key": "sd.public.comment",
                "value": { "internal": audience != Some("public") },
            }],
        })
    } else {
        json!({ "body": written })
    };
    send(
        session,
        "POST",
        &format!(
            "/rest/api/3/issue/{}/comment",
            super::repository::urlencode(&key)
        ),
        &[],
        Some(body),
    )
    .await?;
    Ok(Value::Null)
}

pub async fn update(session: &Session, key: &str, input: &UpdateInput) -> Answer<Value> {
    let key = require_project_key(session, key)?;
    if input.body.is_some() {
        let current = read_issue(session, &key).await?;
        if adf::has_unwritable_content(field(&current, "description")) {
            return Err(failed(
                "This description holds formatting Markdown cannot keep, such as attachments, \
mentions, panels or colored text. Edit it in Jira.",
            ));
        }
    }
    let mut fields = Map::new();
    if let Some(title) = &input.title {
        fields.insert("summary".into(), json!(title));
    }
    if let Some(body) = &input.body {
        fields.insert("description".into(), markdown::to_adf(body));
    }
    if let Some(labels) = &input.labels {
        fields.insert("labels".into(), json!(label_names(labels)?));
    }
    if let Some(assignees) = &input.assignees {
        fields.insert(
            "assignee".into(),
            match account_id(session, assignees).await? {
                None => Value::Null,
                Some(id) => json!({ "accountId": id }),
            },
        );
    }
    send(
        session,
        "PUT",
        &format!("/rest/api/3/issue/{}", super::repository::urlencode(&key)),
        &[],
        Some(json!({ "fields": Value::Object(fields) })),
    )
    .await?;
    Ok(Value::Null)
}

pub async fn set_state(session: &Session, key: &str, state: &str) -> Answer<Value> {
    let key = require_project_key(session, key)?;
    let issue = read_issue(session, &key).await?;
    let standing = named(field(&issue, "status")).unwrap_or_default();
    if standing == state {
        return Ok(Value::Null);
    }
    let transitions = standalone::array(issue.get("transitions"));
    // A move's own name picks one of several that reach the same status
    // (Resolve, Cancel).
    let by_name = transitions
        .iter()
        .find(|transition| named(Some(transition)).as_deref() == Some(state));
    let reaching: Vec<&Value> = transitions
        .iter()
        .filter(|transition| named(transition.get("to")).as_deref() == Some(state))
        .collect();
    if by_name.is_none() && reaching.len() > 1 {
        let written: Vec<String> = reaching
            .iter()
            .map(|transition| format!("\"{}\"", named(Some(transition)).unwrap_or_default()))
            .collect();
        return Err(failed(format!(
            "Several moves reach \"{state}\": {}. Name the move to make.",
            written.join(", ")
        )));
    }
    let Some(wanted) = by_name.or_else(|| reaching.first().copied()) else {
        return Err(failed(format!(
            "This issue's workflow has no move to \"{state}\" from \"{standing}\"."
        )));
    };
    send(
        session,
        "POST",
        &format!(
            "/rest/api/3/issue/{}/transitions",
            super::repository::urlencode(&key)
        ),
        &[],
        Some(json!({
            "transition": { "id": string(wanted.get("id")).unwrap_or_default() },
        })),
    )
    .await?;
    Ok(Value::Null)
}

/// Jira Cloud's public API has no reactions, so the capability is off and the
/// seam refuses before this is reached.
pub async fn react(_session: &Session, _key: &str, _input: &ReactionInput) -> Answer<Value> {
    Err(failed("Jira has no reactions."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session {
            tracker: "jira",
            host: HOST,
            scope: "eng".to_owned(),
            token: String::new(),
            fields: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn a_jira_timestamp_is_read_as_the_contract_writes_one() {
        assert_eq!(
            iso("2024-05-06T07:08:09.123+0000"),
            "2024-05-06T07:08:09.123Z"
        );
        assert_eq!(
            iso("2024-05-06T09:08:09.000+0200"),
            "2024-05-06T07:08:09.000Z"
        );
        assert_eq!(iso("2024-05-06T07:08:09.000Z"), "2024-05-06T07:08:09.000Z");
        // Anything Jira writes that is not a timestamp passes through.
        assert_eq!(iso("soon"), "soon");
    }

    #[test]
    fn a_done_status_closes_an_issue() {
        let done = json!({ "name": "Done", "statusCategory": { "key": "done" } });
        assert_eq!(
            to_state(Some(&done)),
            json!({ "category": "closed", "name": "Done" })
        );
        let doing = json!({ "name": "In Progress", "statusCategory": { "key": "indeterminate" } });
        assert_eq!(
            to_state(Some(&doing)),
            json!({ "category": "open", "name": "In Progress" })
        );
    }

    #[test]
    fn an_app_account_is_marked_a_bot() {
        let app = json!({
            "accountId": "a1",
            "displayName": "Automation ",
            "accountType": "app",
            "avatarUrls": { "48x48": "https://x.test/a.png", "16x16": "https://x.test/s.png" },
        });
        assert_eq!(
            to_actor(&app),
            json!({
                "isBot": true,
                "login": "Automation",
                "name": "Automation ",
                "avatarUrl": "https://x.test/a.png",
            })
        );
        // With no display name the account id is all Jira shows.
        assert_eq!(
            to_actor(&json!({ "accountId": "a2" })),
            json!({ "login": "a2", "name": null, "avatarUrl": null })
        );
    }

    #[test]
    fn the_states_offered_are_where_it_stands_and_where_it_can_go() {
        let issue = json!({
            "fields": { "status": { "name": "In Progress",
                "statusCategory": { "key": "indeterminate" } } },
            "transitions": [
                { "id": "1", "name": "Done", "to": { "name": "Done",
                    "statusCategory": { "key": "done" } } },
                { "id": "2", "name": "Back", "to": { "name": "To Do",
                    "statusCategory": { "key": "new" } } },
                { "id": "3", "name": "Again", "to": { "name": "To Do",
                    "statusCategory": { "key": "new" } } },
            ],
        });
        assert_eq!(
            to_states(&issue),
            json!([
                { "category": "open", "name": "To Do" },
                { "category": "open", "name": "In Progress" },
                { "category": "closed", "name": "Done" },
            ])
        );
        // No transitions means the client offers none.
        assert_eq!(to_states(&json!({ "fields": {} })), json!([]));
    }

    #[test]
    fn a_raw_jql_search_keeps_its_own_order() {
        let raw = parse_raw_jql("jql: labels = x ORDER BY created ASC").expect("a raw search");
        assert_eq!(raw.predicate, "labels = x");
        assert_eq!(raw.order_by.as_deref(), Some("created ASC"));
        let bare = parse_raw_jql("JQL:project = Y").expect("a raw search");
        assert_eq!(bare.predicate, "project = Y");
        assert_eq!(bare.order_by, None);
        assert!(parse_raw_jql("crash on save").is_none());
    }

    #[test]
    fn a_jql_literal_escapes_what_would_end_it() {
        assert_eq!(quoted(r#"a "b" \ c"#), r#""a \"b\" \\ c""#);
    }

    #[test]
    fn only_a_project_key_names_an_issue_to_write_to() {
        let session = session();
        assert_eq!(require_project_key(&session, " eng-12 ").unwrap(), "ENG-12");
        assert_eq!(
            require_project_key(&session, "OPS-12").unwrap_err().detail,
            "OPS-12 does not belong to Jira project ENG."
        );
        assert_eq!(
            require_project_key(&session, "12").unwrap_err().reason,
            Reason::NotFound
        );
    }

    #[test]
    fn a_label_with_a_space_is_refused_before_jira_sees_it() {
        assert_eq!(
            label_names(&["ok".to_owned(), " two words ".to_owned()])
                .unwrap_err()
                .detail,
            "A Jira label has no spaces: \" two words \"."
        );
        assert_eq!(
            label_names(&[" one ".to_owned()]).unwrap(),
            vec!["one".to_owned()]
        );
    }

    #[test]
    fn a_changelog_entry_names_what_changed() {
        let histories = vec![json!({
            "id": "100",
            "created": "2024-05-06T07:08:09.000+0000",
            "author": { "accountId": "a1", "displayName": "Ada" },
            "items": [
                { "field": "status", "fromString": "To Do", "toString": "Done" },
                { "field": "resolution", "fromString": null, "toString": "Fixed" },
                { "field": "labels", "fromString": "a b", "toString": "b c" },
                { "field": "assignee", "fromString": "Ada", "toString": "Bo" },
                { "field": "summary", "fromString": "old", "toString": "new" },
            ],
        })];
        let events = to_events(&histories);
        let kinds: Vec<&str> = events
            .as_array()
            .expect("events")
            .iter()
            .map(|event| event["kind"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            kinds,
            [
                "closed",
                "labeled",
                "unlabeled",
                "unassigned",
                "assigned",
                "renamed"
            ]
        );
        assert_eq!(events[0]["id"], json!("100:status0"));
        assert_eq!(events[0]["createdAt"], json!("2024-05-06T07:08:09.000Z"));
        assert_eq!(events[1]["detail"], json!("c"));
        assert_eq!(events[2]["detail"], json!("a"));
    }

    #[test]
    fn a_development_panel_link_is_a_linked_change_request() {
        let pulls = vec![
            json!({
                "name": " Fix it ",
                "url": "https://github.com/owner/repo/pull/7",
                "status": "merged",
            }),
            json!({ "name": "again", "url": "https://github.com/owner/repo/pull/7" }),
            json!({
                "name": "",
                "url": "https://bitbucket.org/team/repo/pull-requests/3?at=x",
                "status": "DRAFT",
            }),
            json!({ "name": "not one", "url": "https://x.test/a" }),
        ];
        assert_eq!(
            to_linked_pull_requests(&pulls),
            json!([
                {
                    "repository": "owner/repo",
                    "number": 7,
                    "title": "Fix it",
                    "url": "https://github.com/owner/repo/pull/7",
                    "state": "merged",
                    "isDraft": false,
                    "closesIssue": false,
                },
                {
                    "repository": "team/repo",
                    "number": 3,
                    "title": "https://bitbucket.org/team/repo/pull-requests/3?at=x",
                    "url": "https://bitbucket.org/team/repo/pull-requests/3?at=x",
                    "state": "open",
                    "isDraft": true,
                    "closesIssue": false,
                },
            ])
        );
    }

    #[test]
    fn an_issue_link_names_the_relation_from_this_issue() {
        let links = vec![
            json!({
                "type": { "name": "Blocks", "outward": " blocks ", "inward": "is blocked by" },
                "outwardIssue": { "key": "ENG-2", "fields": { "summary": "Other",
                    "status": { "name": "Done", "statusCategory": { "key": "done" } } } },
            }),
            json!({
                "type": { "name": "Relates", "inward": "" },
                "inwardIssue": { "key": "ENG-3", "fields": {} },
            }),
            json!({ "type": { "name": "Nothing" } }),
        ];
        assert_eq!(
            to_linked_issues("https://acme.atlassian.net", &links),
            json!([
                {
                    "key": "ENG-2",
                    "title": "Other",
                    "url": "https://acme.atlassian.net/browse/ENG-2",
                    "state": { "category": "closed", "name": "Done" },
                    "relation": "blocks",
                },
                {
                    "key": "ENG-3",
                    "title": "ENG-3",
                    "url": "https://acme.atlassian.net/browse/ENG-3",
                    "relation": "Relates",
                },
            ])
        );
    }

    #[test]
    fn an_attachment_without_a_name_or_a_link_is_left_out() {
        assert_eq!(
            to_attachments(&[
                json!({ "id": "1", "filename": " plan.pdf ", "content": "https://x.test/1",
                    "mimeType": " application/pdf ", "size": 12.9 }),
                json!({ "id": "2", "filename": "  ", "content": "https://x.test/2" }),
                json!({ "id": "3", "filename": "x", "content": " " }),
            ]),
            json!([{
                "id": "1",
                "filename": "plan.pdf",
                "url": "https://x.test/1",
                "mimeType": "application/pdf",
                "size": 12,
            }])
        );
    }

    #[test]
    fn a_comment_links_to_itself_and_marks_an_internal_note() {
        let comment = json!({
            "id": "9",
            "author": { "accountId": "a1", "displayName": "Ada" },
            "created": "2024-05-06T07:08:09.000+0000",
            "jsdPublic": false,
            "body": { "type": "doc", "version": 1, "content": [
                { "type": "paragraph", "content": [{ "type": "text", "text": "hi" }] },
            ] },
        });
        assert_eq!(
            to_comment(&comment, "https://acme.atlassian.net/browse/ENG-1"),
            json!({
                "id": "9",
                "author": { "login": "Ada", "name": "Ada", "avatarUrl": null },
                "body": "hi",
                "createdAt": "2024-05-06T07:08:09.000Z",
                "url": "https://acme.atlassian.net/browse/ENG-1?focusedCommentId=9",
                "internal": true,
            })
        );
    }

    #[test]
    fn a_summary_names_the_issue_type_only_when_jira_gave_one() {
        let issue = json!({
            "id": "1",
            "key": "ENG-1",
            "fields": {
                "summary": "Crash",
                "status": { "name": "Done", "statusCategory": { "key": "done" } },
                "created": "2024-05-06T07:08:09.000+0000",
                "updated": "2024-05-07T07:08:09.000+0000",
                "resolutiondate": "2024-05-08T07:08:09.000+0000",
                "labels": ["bug"],
                "issuetype": { "name": " Task " },
            },
        });
        let summary = Value::Object(to_summary(&issue, "https://acme.atlassian.net", 3));
        assert_eq!(
            summary["url"],
            json!("https://acme.atlassian.net/browse/ENG-1")
        );
        assert_eq!(summary["closedAt"], json!("2024-05-08T07:08:09.000Z"));
        assert_eq!(summary["labels"], json!([{ "name": "bug", "color": null }]));
        assert_eq!(summary["issueType"], json!("Task"));
        assert_eq!(summary["commentCount"], json!(3));
        assert_eq!(summary["author"], Value::Null);
        assert_eq!(summary["assignees"], json!([]));
    }

    #[test]
    fn a_site_is_the_origin_its_issues_are_linked_on() {
        let mut session = session();
        assert_eq!(
            site(&session).unwrap_err().detail,
            "Enter the Jira site as yourteam.atlassian.net."
        );
        session.fields.insert("site".into(), "acme".into());
        assert_eq!(
            site(&session).unwrap_err().detail,
            "Enter the Jira account's email."
        );
        session
            .fields
            .insert("email".into(), "you@example.com".into());
        assert_eq!(site(&session).unwrap().origin, "https://acme.atlassian.net");
    }
}
