//! Linear as an issue tracker, ported from `packages/issue-tracker-linear`.
//!
//! A scope is a team key (`ENG`) and an issue key its identifier (`ENG-123`).
//! A workflow state is closed when its type is `completed`, `canceled` or
//! `duplicate`, so a detail offers the team's own columns and `setState` is
//! asked for one by name. Everything goes through Linear's GraphQL API with the
//! personal API key `issueTrackers.connect` stored, sent as `authorization`
//! without `Bearer`, which is what a personal key wants. The operations are the
//! ones `LinearApi.graphql` generates, written out here.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::standalone::{
    self, Answer, CandidatesInput, CreateInput, ListInput, ReactionInput, Reason, Refusal, Session,
    failed, refuse,
};
use super::transport::{self, Response};

pub const HOST: &str = "linear.app";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const COMMENTS_PAGE: i64 = 50;
const CLOSED_STATE_TYPES: [&str; 3] = ["completed", "canceled", "duplicate"];
/// The order Linear lists a workflow in; within a type, its own `position` decides.
const STATE_TYPE_ORDER: [&str; 7] = [
    "triage",
    "backlog",
    "unstarted",
    "started",
    "completed",
    "canceled",
    "duplicate",
];

/// Linear's API answers no per-issue permissions and refuses with a message, so
/// everything is offered and the tracker decides.
fn viewer_permissions() -> Value {
    json!({
        "setState": true,
        "comment": true,
        "edit": true,
        "labels": true,
        "assignees": true,
    })
}

pub fn capabilities() -> Value {
    json!({
        "create": true,
        "edit": true,
        "comment": true,
        "labels": true,
        "assignees": true,
        "reactions": true,
        "templates": true,
        "linkedPullRequests": true,
        "events": true,
        "search": true,
    })
}

/// Linear reacts with the emoji itself; GitHub's names are the contract's
/// vocabulary. A read knows both spellings, because a write sends the emoji and
/// the answer carries its short name.
const EMOJI_BY_CONTENT: [(&str, &str); 8] = [
    ("thumbs-up", "👍"),
    ("thumbs-down", "👎"),
    ("laugh", "😄"),
    ("hooray", "🎉"),
    ("confused", "😕"),
    ("heart", "❤️"),
    ("rocket", "🚀"),
    ("eyes", "👀"),
];

const EMOJI_NAME_BY_CONTENT: [(&str, &str); 8] = [
    ("thumbs-up", "+1"),
    ("thumbs-down", "-1"),
    ("laugh", "smile"),
    ("hooray", "tada"),
    ("confused", "confused"),
    ("heart", "heart"),
    ("rocket", "rocket"),
    ("eyes", "eyes"),
];

fn emoji_for(content: &str) -> &'static str {
    EMOJI_BY_CONTENT
        .iter()
        .find(|(name, _)| *name == content)
        .map(|(_, emoji)| *emoji)
        .unwrap_or("👍")
}

fn content_for(emoji: &str) -> Option<&'static str> {
    EMOJI_BY_CONTENT
        .iter()
        .chain(EMOJI_NAME_BY_CONTENT.iter())
        .find(|(_, spelling)| *spelling == emoji)
        .map(|(content, _)| *content)
}

// ------------------------------------------------------------- the documents

const USER: &str = "fragment LinearUser on User { id name displayName email avatarUrl }";
const BOT: &str = "fragment LinearBot on ActorBot { name userDisplayName avatarUrl }";
const WORKFLOW_STATE: &str =
    "fragment LinearWorkflowState on WorkflowState { id name type position }";
const LABEL: &str = "fragment LinearLabel on IssueLabel { id name color }";
const TEAM_LABEL: &str = "fragment LinearTeamLabel on IssueLabel { ...LinearLabel description }";
const REACTION: &str = "fragment LinearReaction on Reaction { id emoji user { ...LinearUser } }";
const PAGE_INFO: &str = "fragment LinearPageInfo on PageInfo { hasNextPage endCursor }";
const COMMENT: &str = "fragment LinearComment on Comment { id body createdAt url \
user { ...LinearUser } botActor { ...LinearBot } reactions { ...LinearReaction } }";
const ISSUE: &str = "fragment LinearIssue on Issue { id identifier number title url createdAt \
updatedAt completedAt canceledAt state { ...LinearWorkflowState } team { key } \
creator { ...LinearUser } botActor { ...LinearBot } assignee { ...LinearUser } \
labels { nodes { ...LinearLabel } } }";

fn viewer_document() -> String {
    format!(
        "query T3Viewer {{ viewer {{ ...LinearUser }} organization {{ urlKey }} \
teams(first: 250) {{ nodes {{ id key name }} }} }} {USER}"
    )
}

fn issues_document() -> String {
    format!(
        "query T3Issues($first: Int!, $after: String, $filter: IssueFilter!, \
$orderBy: PaginationOrderBy!) {{ issues(first: $first, after: $after, filter: $filter, \
orderBy: $orderBy) {{ nodes {{ ...LinearIssue }} pageInfo {{ ...LinearPageInfo }} }} }} \
{ISSUE} {PAGE_INFO} {WORKFLOW_STATE} {USER} {BOT} {LABEL}"
    )
}

fn issue_document() -> String {
    format!(
        "query T3Issue($id: String!, $comments: Int!) {{ issue(id: $id) {{ ...LinearIssue \
description team {{ states(first: 100) {{ nodes {{ ...LinearWorkflowState }} }} }} \
comments(first: $comments, orderBy: createdAt) {{ nodes {{ ...LinearComment }} \
pageInfo {{ ...LinearPageInfo }} }} reactions {{ ...LinearReaction }} \
attachments(first: 50) {{ nodes {{ url title sourceType metadata }} }} \
history(first: 100, orderBy: createdAt) {{ nodes {{ id createdAt actor {{ ...LinearUser }} \
botActor {{ ...LinearBot }} fromState {{ ...LinearWorkflowState }} \
toState {{ ...LinearWorkflowState }} fromAssignee {{ ...LinearUser }} \
toAssignee {{ ...LinearUser }} addedLabels {{ ...LinearLabel }} \
removedLabels {{ ...LinearLabel }} fromTitle toTitle }} }} }} }} \
{ISSUE} {WORKFLOW_STATE} {COMMENT} {PAGE_INFO} {REACTION} {USER} {BOT} {LABEL}"
    )
}

fn comments_document() -> String {
    format!(
        "query T3Comments($id: String!, $first: Int!, $after: String) {{ issue(id: $id) {{ \
comments(first: $first, after: $after, orderBy: createdAt) {{ nodes {{ ...LinearComment }} \
pageInfo {{ ...LinearPageInfo }} }} }} }} {COMMENT} {PAGE_INFO} {USER} {BOT} {REACTION}"
    )
}

fn team_document() -> String {
    format!(
        "query T3Team($key: String!) {{ teams(first: 1, filter: {{ key: {{ eq: $key }} }}) {{ \
nodes {{ id key name states(first: 100) {{ nodes {{ ...LinearWorkflowState }} \
pageInfo {{ ...LinearPageInfo }} }} labels(first: 250) {{ nodes {{ ...LinearTeamLabel }} \
pageInfo {{ ...LinearPageInfo }} }} members(first: 250) {{ nodes {{ ...LinearUser }} \
pageInfo {{ ...LinearPageInfo }} }} templates {{ nodes {{ id name description content type \
hasFormFields templateData }} }} }} }} \
issueLabels(first: 250, filter: {{ team: {{ null: true }} }}) {{ nodes {{ ...LinearTeamLabel }} \
pageInfo {{ ...LinearPageInfo }} }} }} {WORKFLOW_STATE} {PAGE_INFO} {TEAM_LABEL} {USER} {LABEL}"
    )
}

const ISSUE_CREATE: &str = "mutation T3IssueCreate($input: IssueCreateInput!) { \
issueCreate(input: $input) { success issue { identifier url } } }";

const ISSUE_UPDATE: &str = "mutation T3IssueUpdate($id: String!, $input: IssueUpdateInput!) { \
issueUpdate(id: $id, input: $input) { success } }";

const COMMENT_CREATE: &str = "mutation T3CommentCreate($input: CommentCreateInput!) { \
commentCreate(input: $input) { success } }";

const REACTION_CREATE: &str = "mutation T3ReactionCreate($input: ReactionCreateInput!) { \
reactionCreate(input: $input) { success } }";

const REACTION_DELETE: &str = "mutation T3ReactionDelete($id: String!) { \
reactionDelete(id: $id) { success } }";

fn issue_reactions_document() -> String {
    format!(
        "query T3IssueReactions($id: String!) {{ issue(id: $id) {{ \
reactions {{ ...LinearReaction }} }} }} {REACTION} {USER}"
    )
}

fn comment_reactions_document() -> String {
    format!(
        "query T3CommentReactions($id: String!) {{ comment(id: $id) {{ issue {{ id }} \
reactions {{ ...LinearReaction }} }} }} {REACTION} {USER}"
    )
}

// -------------------------------------------------------------- the requests

/// Linear's answer classified as `toTrackerError` classifies it. The transport
/// keeps only the status and the body, so a rate limit carries no `retryAt`.
fn refusal(response: &Response) -> Refusal {
    let body = response.json().unwrap_or(Value::Null);
    let errors = standalone::array(body.get("errors"));
    let has_code = |code: &str| {
        errors.iter().any(|error| {
            error
                .get("extensions")
                .and_then(|extensions| extensions.get("code"))
                .and_then(Value::as_str)
                == Some(code)
        })
    };
    if response.status == 429 || has_code("RATELIMITED") {
        return refuse(Reason::RateLimited, "Linear's rate limit was reached.");
    }
    if response.status == 401 || response.status == 403 || has_code("AUTHENTICATION_ERROR") {
        return refuse(Reason::Unauthenticated, "Linear rejected the API key.");
    }
    if let Some(first) = errors.first() {
        return failed(
            standalone::text(first.get("message"))
                .unwrap_or_else(|| "Linear refused the request.".to_owned()),
        );
    }
    if response.ok() {
        failed("Linear returned an unexpected body.")
    } else {
        failed(format!(
            "Linear returned HTTP {} with an unexpected body.",
            response.status
        ))
    }
}

async fn send(session: &Session, document: &str, variables: Value) -> Answer<Value> {
    let body = json!({ "query": document, "variables": variables });
    let response = transport::http("POST", super::trackers::linear_api_url())
        // A personal API key goes in as-is; `Bearer` is for OAuth tokens.
        .header("authorization", &session.token)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .timeout(REQUEST_TIMEOUT)
        .body(body.to_string().into_bytes())
        .send()
        .await
        .map_err(|failure| standalone::unreachable(&failure, "Linear could not be reached."))?;
    let data = response
        .json()
        .and_then(|body| body.get("data").cloned())
        .filter(Value::is_object);
    match data {
        Some(data) if response.ok() => Ok(data),
        _ => Err(refusal(&response)),
    }
}

/// `applied`: Linear answers a mutation it did not carry out with `success: false`.
fn applied(data: &Value, field: &str) -> Answer<()> {
    if data
        .get(field)
        .and_then(|payload| payload.get("success"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        Ok(())
    } else {
        Err(failed("Linear did not apply the change."))
    }
}

fn not_found() -> Refusal {
    refuse(
        Reason::NotFound,
        "Linear has no issue by that identifier, or this account cannot see it.",
    )
}

// --------------------------------------------------------------- the mappers

/// A field that is present and a string, as `??` reads it.
fn nullable(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// A field with something in it, as `||` reads it.
fn filled(value: &Value, key: &str) -> Option<String> {
    nullable(value, key).filter(|text| !text.is_empty())
}

fn object<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|found| found.is_object())
}

fn nodes(value: Option<&Value>) -> Vec<Value> {
    standalone::array(value.and_then(|value| value.get("nodes")))
}

fn is_closed(state: &Value) -> bool {
    nullable(state, "type").is_some_and(|kind| CLOSED_STATE_TYPES.contains(&kind.as_str()))
}

fn to_state(state: &Value) -> Value {
    let name = nullable(state, "name").unwrap_or_default();
    if is_closed(state) {
        json!({
            "category": "closed",
            "name": name,
            "closeReason": nullable(state, "type").unwrap_or_default(),
        })
    } else {
        json!({ "category": "open", "name": name })
    }
}

/// The login is Linear's handle (its `displayName`, unique in a workspace),
/// which is what people see and what filters and writes are named by; the id
/// stays inside this driver.
fn to_actor(user: &Value) -> Value {
    let login = filled(user, "displayName")
        .or_else(|| nullable(user, "id"))
        .unwrap_or_default();
    standalone::actor(
        &login,
        nullable(user, "name").as_deref(),
        nullable(user, "avatarUrl").as_deref(),
        false,
    )
}

/// Who did it: the person, else the integration that acted (GitHub moving an
/// issue, a form filing one), which Linear reports beside an empty user.
fn actor_of(user: Option<&Value>, bot: Option<&Value>) -> Value {
    if let Some(user) = user {
        return to_actor(user);
    }
    let Some(bot) = bot else {
        return Value::Null;
    };
    let Some(name) = nullable(bot, "userDisplayName")
        .or_else(|| nullable(bot, "name"))
        .filter(|name| !name.is_empty())
    else {
        return Value::Null;
    };
    let login = nullable(bot, "name").unwrap_or_else(|| name.clone());
    standalone::actor(
        &login,
        Some(&name),
        nullable(bot, "avatarUrl").as_deref(),
        true,
    )
}

/// How a user shows in a picker and an event: display name first, then the id.
fn user_name(user: &Value) -> String {
    nullable(user, "displayName")
        .or_else(|| nullable(user, "name"))
        .or_else(|| nullable(user, "email"))
        .or_else(|| nullable(user, "id"))
        .unwrap_or_default()
}

/// Linear's connections report no totals, so a listing shows no comment count.
fn to_summary(issue: &Value, comment_count: usize) -> Map<String, Value> {
    let identifier = nullable(issue, "identifier").unwrap_or_default();
    let closed_at = nullable(issue, "completedAt")
        .or_else(|| nullable(issue, "canceledAt"))
        .map_or(Value::Null, |at| json!(at));
    let assignees = match object(issue, "assignee") {
        None => Vec::new(),
        Some(assignee) => vec![to_actor(assignee)],
    };
    let labels: Vec<Value> = nodes(issue.get("labels"))
        .iter()
        .map(|label| {
            json!({
                "name": nullable(label, "name").unwrap_or_default(),
                "color": nullable(label, "color").map_or(Value::Null, |color| json!(color)),
            })
        })
        .collect();
    let mut summary = Map::new();
    summary.insert("key".into(), json!(identifier));
    summary.insert("displayKey".into(), json!(identifier));
    summary.insert(
        "title".into(),
        json!(nullable(issue, "title").unwrap_or_default()),
    );
    summary.insert(
        "url".into(),
        json!(nullable(issue, "url").unwrap_or_default()),
    );
    summary.insert(
        "author".into(),
        actor_of(object(issue, "creator"), object(issue, "botActor")),
    );
    summary.insert(
        "state".into(),
        to_state(object(issue, "state").unwrap_or(&Value::Null)),
    );
    summary.insert(
        "createdAt".into(),
        json!(nullable(issue, "createdAt").unwrap_or_default()),
    );
    summary.insert(
        "updatedAt".into(),
        json!(nullable(issue, "updatedAt").unwrap_or_default()),
    );
    summary.insert("closedAt".into(), closed_at);
    summary.insert("assignees".into(), Value::Array(assignees));
    summary.insert("labels".into(), Value::Array(labels));
    summary.insert("commentCount".into(), json!(comment_count));
    summary
}

/// One row per emoji, in the order Linear first mentions it; the viewer stays
/// in `count` and never in `actors`.
fn to_reactions(reactions: &[Value], viewer: Option<&str>) -> Value {
    let mut grouped: Vec<(String, Value)> = Vec::new();
    for reaction in reactions {
        let Some(emoji) = nullable(reaction, "emoji") else {
            continue;
        };
        let Some(content) = content_for(&emoji) else {
            continue;
        };
        let user = object(reaction, "user");
        let mine = user.is_some_and(|user| {
            viewer.is_some_and(|viewer| nullable(user, "id").as_deref() == Some(viewer))
        });
        let actor = match user {
            Some(user) if !mine => Some(user_name(user)),
            _ => None,
        };
        match grouped.iter_mut().find(|(name, _)| name == content) {
            None => grouped.push((
                content.to_owned(),
                json!({
                    "content": content,
                    "count": 1,
                    "actors": actor.map(|actor| vec![actor]).unwrap_or_default(),
                    "viewerHasReacted": mine,
                }),
            )),
            Some((_, existing)) => {
                existing["count"] = json!(existing["count"].as_i64().unwrap_or(0) + 1);
                if let (Some(actor), Some(actors)) = (actor, existing["actors"].as_array_mut()) {
                    actors.push(json!(actor));
                }
                if mine {
                    existing["viewerHasReacted"] = json!(true);
                }
            }
        }
    }
    Value::Array(grouped.into_iter().map(|(_, row)| row).collect())
}

fn to_comment(comment: &Value, viewer: Option<&str>) -> Value {
    json!({
        "id": nullable(comment, "id").unwrap_or_default(),
        "author": actor_of(object(comment, "user"), object(comment, "botActor")),
        "body": standalone::raw(comment.get("body")),
        "createdAt": nullable(comment, "createdAt").unwrap_or_default(),
        "url": nullable(comment, "url").map_or(Value::Null, |url| json!(url)),
        "reactions": to_reactions(&standalone::array(comment.get("reactions")), viewer),
    })
}

fn to_events(history: &[Value]) -> Value {
    let mut events: Vec<Value> = Vec::new();
    for entry in history {
        let id = nullable(entry, "id").unwrap_or_default();
        let actor = actor_of(object(entry, "actor"), object(entry, "botActor"));
        let created_at = nullable(entry, "createdAt").unwrap_or_default();
        let mut add = |kind: &str, detail: Option<String>, suffix: &str| {
            events.push(json!({
                "id": format!("{id}:{suffix}"),
                "kind": kind,
                "actor": actor.clone(),
                "createdAt": created_at,
                "detail": detail.map_or(Value::Null, |detail| json!(detail)),
            }));
        };
        let from_state = object(entry, "fromState");
        let to_state_node = object(entry, "toState");
        if let Some(to) = to_state_node
            && nullable(to, "id") != from_state.and_then(|from| nullable(from, "id"))
        {
            let was_closed = from_state.is_some_and(is_closed);
            let now_closed = is_closed(to);
            let kind = if now_closed && !was_closed {
                "closed"
            } else if was_closed && !now_closed {
                "reopened"
            } else {
                "state-changed"
            };
            add(kind, nullable(to, "name"), "state");
        }
        for label in standalone::array(entry.get("addedLabels")) {
            let at = nullable(&label, "id").unwrap_or_default();
            add("labeled", nullable(&label, "name"), &format!("label+{at}"));
        }
        for label in standalone::array(entry.get("removedLabels")) {
            let at = nullable(&label, "id").unwrap_or_default();
            add(
                "unlabeled",
                nullable(&label, "name"),
                &format!("label-{at}"),
            );
        }
        let from_assignee = object(entry, "fromAssignee");
        let to_assignee = object(entry, "toAssignee");
        if let Some(from) = from_assignee
            && nullable(from, "id") != to_assignee.and_then(|to| nullable(to, "id"))
        {
            add("unassigned", Some(user_name(from)), "unassigned");
        }
        if let Some(to) = to_assignee
            && nullable(to, "id") != from_assignee.and_then(|from| nullable(from, "id"))
        {
            add("assigned", Some(user_name(to)), "assigned");
        }
        let to_title = nullable(entry, "toTitle");
        if to_title.is_some() && to_title != nullable(entry, "fromTitle") {
            add("renamed", to_title, "title");
        }
    }
    Value::Array(events)
}

/// Linear's GitHub and GitLab integrations record change requests as attachments.
fn to_linked_pull_requests(attachments: &[Value]) -> Value {
    static PULL_REQUEST_URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^https://(?:github\.com/([^/]+/[^/]+)/pull|gitlab\.com/(.+?)/-/merge_requests)/(\d+)/?([?#].*)?$",
        )
        .expect("the pull request pattern compiles")
    });
    let mut seen: Vec<String> = Vec::new();
    let mut linked: Vec<Value> = Vec::new();
    for attachment in attachments {
        let url = nullable(attachment, "url").unwrap_or_default();
        let Some(found) = PULL_REQUEST_URL.captures(&url) else {
            continue;
        };
        if seen.contains(&url) {
            continue;
        }
        seen.push(url.clone());
        let repository = found
            .get(1)
            .or_else(|| found.get(2))
            .map(|found| found.as_str().to_owned())
            .unwrap_or_default();
        let number: i64 = found
            .get(3)
            .and_then(|found| found.as_str().parse().ok())
            .unwrap_or(0);
        let fields = attachment
            .get("metadata")
            .filter(|metadata| metadata.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let status = nullable(&fields, "status");
        let state = match status.as_deref() {
            Some("merged") => "merged",
            Some("closed") => "closed",
            _ => "open",
        };
        let is_draft = status.as_deref() == Some("draft")
            || fields.get("draft").and_then(Value::as_bool) == Some(true);
        let title = nullable(attachment, "title")
            .map(|title| title.trim().to_owned())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| url.clone());
        linked.push(json!({
            "repository": repository,
            "number": number,
            "title": title,
            "url": url,
            "state": state,
            "isDraft": is_draft,
            "closesIssue": false,
        }));
    }
    Value::Array(linked)
}

/// `inWorkflowOrder`: by state type, then by the state's own position.
fn in_workflow_order(states: &[Value]) -> Vec<Value> {
    let rank = |state: &Value| {
        nullable(state, "type")
            .and_then(|kind| {
                STATE_TYPE_ORDER
                    .iter()
                    .position(|known| *known == kind)
                    .map(|at| at as i64)
            })
            .unwrap_or(-1)
    };
    let mut ordered = states.to_vec();
    ordered.sort_by(|left, right| {
        rank(left).cmp(&rank(right)).then_with(|| {
            let position =
                |state: &Value| state.get("position").and_then(Value::as_f64).unwrap_or(0.0);
            position(left)
                .partial_cmp(&position(right))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    ordered
}

/// The team a write or a picker needs, with the workspace-wide labels any of
/// its issues may also carry.
struct TeamScope {
    id: String,
    key: String,
    states: Vec<Value>,
    labels: Vec<Value>,
    members: Vec<Value>,
    templates: Vec<Value>,
    truncated: bool,
}

impl TeamScope {
    /// The team's labels and the workspace's, which both apply to its issues.
    fn every_label(&self) -> &[Value] {
        &self.labels
    }
}

fn has_next(page: Option<&Value>) -> bool {
    page.and_then(|page| page.get("pageInfo"))
        .and_then(|info| info.get("hasNextPage"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

async fn team(session: &Session) -> Answer<Option<TeamScope>> {
    let key = session.scope.trim().to_uppercase();
    let data = send(session, &team_document(), json!({ "key": key })).await?;
    let teams = nodes(data.get("teams"));
    let Some(team) = teams.first() else {
        return Ok(None);
    };
    let mut labels = nodes(team.get("labels"));
    labels.extend(nodes(data.get("issueLabels")));
    Ok(Some(TeamScope {
        id: nullable(team, "id").unwrap_or_default(),
        key: nullable(team, "key").unwrap_or_default(),
        states: nodes(team.get("states")),
        labels,
        members: nodes(team.get("members")),
        templates: nodes(team.get("templates")),
        truncated: has_next(team.get("states"))
            || has_next(team.get("labels"))
            || has_next(team.get("members"))
            || has_next(data.get("issueLabels")),
    }))
}

async fn require_team(session: &Session) -> Answer<TeamScope> {
    team(session).await?.ok_or_else(|| {
        failed(format!(
            "No Linear team has the key \"{}\".",
            session.scope.trim()
        ))
    })
}

/// `ENG-123`, or none for anything that is not a Linear identifier.
fn parse_identifier(key: &str) -> Option<String> {
    static IDENTIFIER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[A-Za-z][A-Za-z0-9]*-[1-9][0-9]*$").expect("the key pattern compiles")
    });
    let trimmed = key.trim();
    IDENTIFIER.is_match(trimmed).then(|| trimmed.to_uppercase())
}

fn require_identifier(key: &str) -> Answer<String> {
    parse_identifier(key).ok_or_else(not_found)
}

async fn get_issue(session: &Session, identifier: &str, comments: i64) -> Answer<Option<Value>> {
    let variables = json!({ "id": identifier, "comments": comments });
    match send(session, &issue_document(), variables).await {
        // Linear answers an unknown identifier with an error and no data.
        Err(refusal)
            if refusal.reason == Reason::Failed
                && refusal.detail.to_lowercase().contains("not found") =>
        {
            Ok(None)
        }
        Err(refusal) => Err(refusal),
        Ok(data) => Ok(object(&data, "issue").cloned()),
    }
}

/// The issue a write names, refused unless it sits in the bound team: an
/// identifier from another team, or one that moved away, still resolves.
async fn require_team_issue(session: &Session, key: &str) -> Answer<Value> {
    let identifier = require_identifier(key)?;
    // One comment, not none: Linear refuses a page of zero.
    let Some(issue) = get_issue(session, &identifier, 1).await? else {
        return Err(not_found());
    };
    let team = session.scope.trim().to_uppercase();
    let belongs = object(&issue, "team")
        .and_then(|found| nullable(found, "key"))
        .unwrap_or_default();
    if belongs != team {
        let identifier = nullable(&issue, "identifier").unwrap_or(identifier);
        return Err(failed(format!(
            "{identifier} belongs to Linear team {belongs}, not {team}."
        )));
    }
    Ok(issue)
}

/// Names to label ids, within the team's and the workspace's labels.
fn label_ids(team: &TeamScope, names: &[String]) -> Answer<Vec<String>> {
    let mut ids = Vec::with_capacity(names.len());
    for name in names {
        let wanted = name.trim().to_lowercase();
        let found = team.every_label().iter().find(|label| {
            nullable(label, "name").is_some_and(|known| known.to_lowercase() == wanted)
        });
        match found {
            None => {
                return Err(failed(format!(
                    "Linear has no label named \"{name}\" for this team."
                )));
            }
            Some(label) => ids.push(nullable(label, "id").unwrap_or_default()),
        }
    }
    Ok(ids)
}

/// One assignee at most: a Linear issue has a single one.
fn assignee_id(team: &TeamScope, assignees: &[String]) -> Answer<Option<String>> {
    let Some(first) = assignees.first() else {
        return Ok(None);
    };
    if assignees.len() > 1 {
        return Err(failed("A Linear issue has one assignee at most."));
    }
    let wanted = first.to_lowercase();
    let member = team.members.iter().find(|user| {
        nullable(user, "id").as_deref() == Some(first.as_str())
            || nullable(user, "email").is_some_and(|email| email.to_lowercase() == wanted)
            || nullable(user, "displayName").is_some_and(|name| name.to_lowercase() == wanted)
    });
    match member {
        None => Err(failed(format!(
            "\"{first}\" is not a member of this Linear team."
        ))),
        Some(member) => Ok(Some(nullable(member, "id").unwrap_or_default())),
    }
}

/// The viewer's id, which is what a reaction is matched against.
async fn viewer_id(session: &Session) -> Option<String> {
    let data = send(session, &viewer_document(), json!({})).await.ok()?;
    nullable(object(&data, "viewer")?, "id")
}

// --------------------------------------------------------------- the methods

/// `getViewer`: the handle, which is what involvement filtering compares against.
pub async fn viewer_login(session: &Session) -> Answer<String> {
    let data = send(session, &viewer_document(), json!({})).await?;
    let viewer =
        object(&data, "viewer").ok_or_else(|| failed("Linear returned an unexpected body."))?;
    Ok(to_actor(viewer)["login"].as_str().unwrap_or("").to_owned())
}

/// `involvementFilter`.
fn involvement_filter(input: &ListInput) -> Option<(String, Value)> {
    let viewer = input.viewer.clone()?;
    let eq = json!({ "displayName": { "eq": viewer } });
    match input.involvement() {
        "assigned" => Some(("assignee".to_owned(), eq)),
        "authored" => Some(("creator".to_owned(), eq)),
        "mentioned" => Some((
            "subscribers".to_owned(),
            json!({ "some": { "displayName": { "eq": viewer } } }),
        )),
        _ => None,
    }
}

/// `IssueFilter`, as `listIssues` builds it.
fn issue_filter(input: &ListInput, team: &str) -> Value {
    let mut filter = Map::new();
    filter.insert("team".into(), json!({ "key": { "eq": team } }));
    if let Some((key, clause)) = involvement_filter(input) {
        filter.insert(key, clause);
    }
    if input.state != "all" {
        let types = if input.state == "closed" {
            json!({ "in": CLOSED_STATE_TYPES })
        } else {
            json!({ "nin": CLOSED_STATE_TYPES })
        };
        filter.insert("state".into(), json!({ "type": types }));
    }
    // Each is its own clause: an assignee filter must narrow "assigned to me",
    // not replace it.
    let mut clauses: Vec<Value> = Vec::new();
    if let Some(assignee) = &input.assignee {
        clauses.push(json!({ "assignee": { "displayName": { "eq": assignee } } }));
    }
    for label in &input.labels {
        clauses.push(json!({ "labels": { "some": { "name": { "eq": label } } } }));
    }
    if !clauses.is_empty() {
        filter.insert("and".into(), Value::Array(clauses));
    }
    if let Some(query) = &input.query {
        let mut any = vec![
            json!({ "title": { "containsIgnoreCase": query } }),
            json!({ "description": { "containsIgnoreCase": query } }),
        ];
        // A qualified issue number applies only to its own team.
        if let Some(number) = query_number(query, team) {
            any.push(json!({ "number": { "eq": number } }));
        }
        filter.insert("or".into(), Value::Array(any));
    }
    Value::Object(filter)
}

/// `ENG-12`, `#12` or `12`, where the team matches, as a number to look up.
fn query_number(query: &str, team: &str) -> Option<i64> {
    static REFERENCE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?:([A-Za-z][A-Za-z0-9]*)-|#)?([0-9]+)$")
            .expect("the reference pattern compiles")
    });
    let found = REFERENCE.captures(query.trim())?;
    let named = found.get(1).map(|found| found.as_str().to_uppercase());
    if named.is_some_and(|named| named != team) {
        return None;
    }
    found.get(2)?.as_str().parse().ok()
}

pub async fn list(session: &Session, input: &ListInput) -> Answer<(Vec<Value>, Option<String>)> {
    let team = session.scope.trim().to_uppercase();
    let cursor = input
        .cursors
        .as_ref()
        .and_then(|cursors| cursors.first().map(|(_, cursor)| cursor.clone()));
    let variables = json!({
        "first": input.limit,
        "after": cursor.map_or(Value::Null, |cursor| json!(cursor)),
        "filter": issue_filter(input, &team),
        "orderBy": if input.sort == "created" { "createdAt" } else { "updatedAt" },
    });
    let data = send(session, &issues_document(), variables).await?;
    let issues = data.get("issues");
    let items = nodes(issues)
        .iter()
        .map(|issue| Value::Object(to_summary(issue, 0)))
        .collect();
    let next = if has_next(issues) {
        issues
            .and_then(|issues| issues.get("pageInfo"))
            .and_then(|info| nullable(info, "endCursor"))
    } else {
        None
    };
    Ok((items, next))
}

pub async fn detail(session: &Session, key: &str) -> Answer<Map<String, Value>> {
    let identifier = require_identifier(key)?;
    let Some(issue) = get_issue(session, &identifier, COMMENTS_PAGE).await? else {
        return Err(not_found());
    };
    // One read of the viewer: the id matches reactions, the handle is what the
    // client sees.
    let me = send(session, &viewer_document(), json!({}))
        .await
        .ok()
        .and_then(|data| object(&data, "viewer").cloned());
    let viewer = me.as_ref().and_then(|me| nullable(me, "id"));
    let comments = nodes(issue.get("comments"));
    let mut detail = to_summary(&issue, comments.len());
    detail.insert(
        "body".into(),
        json!(standalone::raw(issue.get("description"))),
    );
    detail.insert(
        "viewer".into(),
        me.as_ref()
            .map_or(Value::Null, |me| to_actor(me)["login"].clone()),
    );
    detail.insert("viewerPermissions".into(), viewer_permissions());
    let states = object(&issue, "team")
        .map(|team| nodes(team.get("states")))
        .unwrap_or_default();
    detail.insert(
        "states".into(),
        Value::Array(
            in_workflow_order(&states)
                .iter()
                .map(to_state)
                .collect::<Vec<_>>(),
        ),
    );
    detail.insert(
        "reactions".into(),
        to_reactions(
            &standalone::array(issue.get("reactions")),
            viewer.as_deref(),
        ),
    );
    detail.insert(
        "comments".into(),
        Value::Array(
            comments
                .iter()
                .map(|comment| to_comment(comment, viewer.as_deref()))
                .collect::<Vec<_>>(),
        ),
    );
    let page = issue.get("comments");
    detail.insert(
        "commentsCursor".into(),
        if has_next(page) {
            page.and_then(|page| page.get("pageInfo"))
                .and_then(|info| nullable(info, "endCursor"))
                .map_or(Value::Null, |cursor| json!(cursor))
        } else {
            Value::Null
        },
    );
    detail.insert("events".into(), to_events(&nodes(issue.get("history"))));
    detail.insert(
        "linkedPullRequests".into(),
        to_linked_pull_requests(&nodes(issue.get("attachments"))),
    );
    Ok(detail)
}

pub async fn comments(session: &Session, key: &str, cursor: &str) -> Answer<Value> {
    let identifier = require_identifier(key)?;
    let variables = json!({ "id": identifier, "first": COMMENTS_PAGE, "after": cursor });
    let data = send(session, &comments_document(), variables).await?;
    let Some(issue) = object(&data, "issue") else {
        return Err(refuse(Reason::NotFound, "This issue no longer exists."));
    };
    let page = issue.get("comments");
    let comments = nodes(page);
    // The viewer only matters where a reaction has to be matched against it.
    let viewer = if comments
        .iter()
        .any(|comment| !standalone::array(comment.get("reactions")).is_empty())
    {
        viewer_id(session).await
    } else {
        None
    };
    Ok(json!({
        "comments": comments
            .iter()
            .map(|comment| to_comment(comment, viewer.as_deref()))
            .collect::<Vec<_>>(),
        "nextCursor": if has_next(page) {
            page.and_then(|page| page.get("pageInfo"))
                .and_then(|info| nullable(info, "endCursor"))
                .map_or(Value::Null, |cursor| json!(cursor))
        } else {
            Value::Null
        },
    }))
}

/// Linear sends a template's data as a JSON string, and has sent an object.
fn template_data(template: &Value) -> Value {
    match template.get("templateData") {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        Some(data) if data.is_object() => data.clone(),
        _ => json!({}),
    }
}

/// A template the composer can hold: markdown content, no form fields. Anything
/// else is offered as a link into Linear, where the exact template renders.
fn to_template(
    template: &Value,
    team_key: &str,
    label_names: &BTreeMap<String, String>,
) -> Result<Value, Value> {
    let data = template_data(template);
    let body = nullable(template, "content").or_else(|| {
        data.get("description")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    let has_form_fields = template.get("hasFormFields").and_then(Value::as_bool) == Some(true);
    let rich = body.is_none()
        && data
            .get("descriptionData")
            .is_some_and(|value| !value.is_null());
    let name = nullable(template, "name").unwrap_or_default();
    let about = nullable(template, "description").unwrap_or_default();
    if has_form_fields || rich {
        let id = nullable(template, "id").unwrap_or_default();
        return Err(json!({
            "name": name,
            "about": about,
            "url": format!(
                "https://linear.app/team/{}/new?template={}",
                super::repository::urlencode(team_key),
                super::repository::urlencode(&id)
            ),
        }));
    }
    let labels: Vec<Value> = standalone::array(data.get("labelIds"))
        .iter()
        .filter_map(|id| {
            let id = id.as_str()?;
            label_names.get(id).map(|name| json!(name))
        })
        .collect();
    let assignees = match data.get("assigneeId").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => vec![json!(id)],
        _ => Vec::new(),
    };
    Ok(json!({
        "key": nullable(template, "id").unwrap_or_default(),
        "name": name,
        "about": about,
        "title": data.get("title").and_then(Value::as_str).unwrap_or_default(),
        "body": body.unwrap_or_default(),
        "labels": labels,
        "assignees": assignees,
    }))
}

pub async fn templates(session: &Session) -> Answer<Value> {
    let team = require_team(session).await?;
    let label_names: BTreeMap<String, String> = team
        .every_label()
        .iter()
        .filter_map(|label| Some((nullable(label, "id")?, nullable(label, "name")?)))
        .collect();
    let mut body_shaped: Vec<Value> = Vec::new();
    let mut external: Vec<Value> = Vec::new();
    for template in &team.templates {
        if nullable(template, "type").as_deref() != Some("issue") {
            continue;
        }
        match to_template(template, &team.key, &label_names) {
            Ok(template) => body_shaped.push(template),
            Err(link) => external.push(link),
        }
    }
    Ok(json!({
        "templates": body_shaped,
        "externalTemplates": external,
        "blankIssuesEnabled": true,
    }))
}

pub async fn candidates(session: &Session, _input: &CandidatesInput) -> Answer<Value> {
    let team = require_team(session).await?;
    let labels: Vec<Value> = team
        .every_label()
        .iter()
        .map(|label| {
            json!({
                "name": nullable(label, "name").unwrap_or_default(),
                "color": nullable(label, "color").map_or(Value::Null, |color| json!(color)),
                "description": nullable(label, "description")
                    .map_or(Value::Null, |text| json!(text)),
            })
        })
        .collect();
    let assignees: Vec<Value> = team
        .members
        .iter()
        .map(|user| {
            let mut candidate = to_actor(user).as_object().cloned().unwrap_or_default();
            candidate.insert("id".into(), json!(nullable(user, "id").unwrap_or_default()));
            Value::Object(candidate)
        })
        .collect();
    Ok(json!({
        "labels": labels,
        "assignees": assignees,
        "truncated": team.truncated,
    }))
}

pub async fn create(session: &Session, input: &CreateInput) -> Answer<Value> {
    let team = require_team(session).await?;
    let labels = label_ids(&team, &input.labels)?;
    let assignee = assignee_id(&team, &input.assignees)?;
    let mut fields = Map::new();
    fields.insert("teamId".into(), json!(team.id));
    fields.insert("title".into(), json!(input.title));
    fields.insert("description".into(), json!(input.body));
    fields.insert("labelIds".into(), json!(labels));
    if let Some(assignee) = assignee {
        fields.insert("assigneeId".into(), json!(assignee));
    }
    let data = send(
        session,
        ISSUE_CREATE,
        json!({ "input": Value::Object(fields) }),
    )
    .await?;
    let created = data
        .get("issueCreate")
        .filter(|payload| payload.get("success").and_then(Value::as_bool) == Some(true))
        .and_then(|payload| object(payload, "issue"))
        .ok_or_else(|| failed("Linear did not create the issue."))?;
    let identifier = nullable(created, "identifier").unwrap_or_default();
    Ok(json!({
        "key": identifier,
        "displayKey": identifier,
        "url": nullable(created, "url").unwrap_or_default(),
    }))
}

pub async fn comment(session: &Session, key: &str, body: &str) -> Answer<Value> {
    let issue = require_team_issue(session, key).await?;
    let input = json!({ "issueId": nullable(&issue, "id").unwrap_or_default(), "body": body });
    let data = send(session, COMMENT_CREATE, json!({ "input": input })).await?;
    applied(&data, "commentCreate")?;
    Ok(Value::Null)
}

pub async fn update(
    session: &Session,
    key: &str,
    input: &standalone::UpdateInput,
) -> Answer<Value> {
    let issue = require_team_issue(session, key).await?;
    let identifier = nullable(&issue, "identifier").unwrap_or_default();
    let team = if input.labels.is_some() || input.assignees.is_some() {
        Some(require_team(session).await?)
    } else {
        None
    };
    let mut fields = Map::new();
    if let Some(title) = &input.title {
        fields.insert("title".into(), json!(title));
    }
    if let Some(body) = &input.body {
        fields.insert("description".into(), json!(body));
    }
    if let (Some(team), Some(labels)) = (team.as_ref(), input.labels.as_ref()) {
        fields.insert("labelIds".into(), json!(label_ids(team, labels)?));
    }
    if let (Some(team), Some(assignees)) = (team.as_ref(), input.assignees.as_ref()) {
        fields.insert(
            "assigneeId".into(),
            assignee_id(team, assignees)?.map_or(Value::Null, |id| json!(id)),
        );
    }
    let data = send(
        session,
        ISSUE_UPDATE,
        json!({ "id": identifier, "input": Value::Object(fields) }),
    )
    .await?;
    applied(&data, "issueUpdate")?;
    Ok(Value::Null)
}

pub async fn set_state(session: &Session, key: &str, state: &str) -> Answer<Value> {
    let issue = require_team_issue(session, key).await?;
    let identifier = nullable(&issue, "identifier").unwrap_or_default();
    let team = require_team(session).await?;
    let wanted = team
        .states
        .iter()
        .find(|known| nullable(known, "name").as_deref() == Some(state))
        .ok_or_else(|| failed(format!("This team's workflow has no \"{state}\" state.")))?;
    let input = json!({ "stateId": nullable(wanted, "id").unwrap_or_default() });
    let data = send(
        session,
        ISSUE_UPDATE,
        json!({ "id": identifier, "input": input }),
    )
    .await?;
    applied(&data, "issueUpdate")?;
    Ok(Value::Null)
}

/// The reactions on an issue or a comment, with the issue they hang off.
async fn list_reactions(
    session: &Session,
    issue_id: Option<&str>,
    comment_id: Option<&str>,
) -> Answer<(Option<String>, Vec<Value>)> {
    match comment_id {
        None => {
            let id = issue_id.unwrap_or_default();
            let data = send(session, &issue_reactions_document(), json!({ "id": id })).await?;
            let reactions = object(&data, "issue")
                .map(|issue| standalone::array(issue.get("reactions")))
                .unwrap_or_default();
            Ok((issue_id.map(str::to_owned), reactions))
        }
        Some(id) => {
            let data = send(session, &comment_reactions_document(), json!({ "id": id })).await?;
            let comment = object(&data, "comment");
            let issue = comment
                .and_then(|comment| object(comment, "issue"))
                .and_then(|issue| nullable(issue, "id"));
            let reactions = comment
                .map(|comment| standalone::array(comment.get("reactions")))
                .unwrap_or_default();
            Ok((issue, reactions))
        }
    }
}

pub async fn react(session: &Session, key: &str, input: &ReactionInput) -> Answer<Value> {
    let issue = require_team_issue(session, key).await?;
    let issue_id = nullable(&issue, "id").unwrap_or_default();
    let emoji = emoji_for(input.content);
    // Comment ids are global: prove the comment belongs to this issue before
    // writing anything.
    let subject = if input.subject_id.is_none() && input.reacted {
        None
    } else {
        Some(list_reactions(session, Some(&issue_id), input.subject_id.as_deref()).await?)
    };
    if let Some((belongs, _)) = &subject
        && belongs.as_deref() != Some(issue_id.as_str())
    {
        return Err(failed("The comment does not belong to the selected issue."));
    }
    let target = match &input.subject_id {
        None => json!({ "issueId": issue_id }),
        Some(comment) => json!({ "commentId": comment }),
    };
    if subject.is_none() || input.reacted {
        let mut created = target.as_object().cloned().unwrap_or_default();
        created.insert("emoji".into(), json!(emoji));
        let data = send(
            session,
            REACTION_CREATE,
            json!({ "input": Value::Object(created) }),
        )
        .await?;
        applied(&data, "reactionCreate")?;
        return Ok(Value::Null);
    }
    let viewer = viewer_id(session).await;
    let reactions = subject.map(|(_, reactions)| reactions).unwrap_or_default();
    let own = reactions.iter().find(|reaction| {
        nullable(reaction, "emoji")
            .and_then(|emoji| content_for(&emoji))
            .is_some_and(|content| content == input.content)
            && object(reaction, "user")
                .and_then(|user| nullable(user, "id"))
                .is_some()
            && object(reaction, "user").and_then(|user| nullable(user, "id")) == viewer
    });
    if let Some(own) = own {
        let id = nullable(own, "id").unwrap_or_default();
        let data = send(session, REACTION_DELETE, json!({ "id": id })).await?;
        applied(&data, "reactionDelete")?;
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_state_names_how_it_closed() {
        let done = json!({ "id": "s1", "name": "Done", "type": "completed", "position": 3.0 });
        assert_eq!(
            to_state(&done),
            json!({ "category": "closed", "name": "Done", "closeReason": "completed" })
        );
        let started = json!({ "id": "s2", "name": "In Progress", "type": "started" });
        assert_eq!(
            to_state(&started),
            json!({ "category": "open", "name": "In Progress" })
        );
    }

    #[test]
    fn a_workflow_is_ordered_by_type_then_position() {
        let states = vec![
            json!({ "name": "Done", "type": "completed", "position": 1.0 }),
            json!({ "name": "Todo", "type": "unstarted", "position": 2.0 }),
            json!({ "name": "Backlog", "type": "backlog", "position": 1.0 }),
            json!({ "name": "Doing", "type": "started", "position": 1.0 }),
        ];
        let ordered: Vec<String> = in_workflow_order(&states)
            .iter()
            .map(|state| nullable(state, "name").unwrap_or_default())
            .collect();
        assert_eq!(ordered, ["Backlog", "Todo", "Doing", "Done"]);
    }

    #[test]
    fn an_integration_that_acted_is_the_author_when_no_person_did() {
        let bot = json!({ "name": "github", "userDisplayName": "GitHub", "avatarUrl": null });
        assert_eq!(
            actor_of(None, Some(&bot)),
            json!({ "isBot": true, "login": "github", "name": "GitHub", "avatarUrl": null })
        );
        // A bot with no name at all is nobody.
        assert_eq!(actor_of(None, Some(&json!({}))), Value::Null);
        let user = json!({ "id": "u1", "displayName": "ada", "name": "Ada", "avatarUrl": "a.png" });
        assert_eq!(
            actor_of(Some(&user), Some(&bot)),
            json!({ "login": "ada", "name": "Ada", "avatarUrl": "a.png" })
        );
    }

    #[test]
    fn reactions_group_by_emoji_and_keep_the_viewer_out_of_the_actors() {
        let reactions = vec![
            json!({ "id": "r1", "emoji": "👍", "user": { "id": "u1", "displayName": "ada" } }),
            json!({ "id": "r2", "emoji": "+1", "user": { "id": "u2", "displayName": "bo" } }),
            json!({ "id": "r3", "emoji": "🥳", "user": { "id": "u2", "displayName": "bo" } }),
        ];
        assert_eq!(
            to_reactions(&reactions, Some("u1")),
            json!([{
                "content": "thumbs-up",
                "count": 2,
                "actors": ["bo"],
                "viewerHasReacted": true,
            }])
        );
    }

    #[test]
    fn a_github_attachment_is_a_linked_change_request() {
        let attachments = vec![
            json!({
                "url": "https://github.com/owner/repo/pull/7",
                "title": "  Fix it  ",
                "metadata": { "status": "merged" },
            }),
            // The same link twice is one row.
            json!({ "url": "https://github.com/owner/repo/pull/7", "title": "Fix it" }),
            json!({ "url": "https://linear.app/acme/issue/ENG-1", "title": "Nope" }),
            json!({
                "url": "https://gitlab.com/group/sub/project/-/merge_requests/3?ref=x",
                "title": "",
                "metadata": { "draft": true },
            }),
        ];
        assert_eq!(
            to_linked_pull_requests(&attachments),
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
                    "repository": "group/sub/project",
                    "number": 3,
                    "title": "https://gitlab.com/group/sub/project/-/merge_requests/3?ref=x",
                    "url": "https://gitlab.com/group/sub/project/-/merge_requests/3?ref=x",
                    "state": "open",
                    "isDraft": true,
                    "closesIssue": false,
                },
            ])
        );
    }

    #[test]
    fn only_a_linear_identifier_names_an_issue() {
        assert_eq!(parse_identifier(" eng-12 ").as_deref(), Some("ENG-12"));
        assert_eq!(parse_identifier("ENG-012"), None);
        assert_eq!(parse_identifier("12"), None);
        assert_eq!(parse_identifier("ENG"), None);
    }

    #[test]
    fn a_query_that_names_another_team_is_not_a_number_lookup() {
        assert_eq!(query_number("ENG-12", "ENG"), Some(12));
        assert_eq!(query_number("#12", "ENG"), Some(12));
        assert_eq!(query_number("12", "ENG"), Some(12));
        assert_eq!(query_number("OPS-12", "ENG"), None);
        assert_eq!(query_number("crash", "ENG"), None);
    }

    #[test]
    fn a_form_template_is_offered_as_a_link_into_linear() {
        let labels = BTreeMap::from([("l1".to_owned(), "bug".to_owned())]);
        let form = json!({
            "id": "t1",
            "name": "Bug report",
            "description": "A form",
            "content": null,
            "type": "issue",
            "hasFormFields": true,
            "templateData": "{}",
        });
        assert_eq!(
            to_template(&form, "ENG", &labels),
            Err(json!({
                "name": "Bug report",
                "about": "A form",
                "url": "https://linear.app/team/ENG/new?template=t1",
            }))
        );
        let plain = json!({
            "id": "t2",
            "name": "Chore",
            "description": null,
            "content": "Do the thing",
            "type": "issue",
            "hasFormFields": false,
            "templateData": "{\"title\":\"A chore\",\"labelIds\":[\"l1\",\"gone\"],\"assigneeId\":\"u1\"}",
        });
        assert_eq!(
            to_template(&plain, "ENG", &labels),
            Ok(json!({
                "key": "t2",
                "name": "Chore",
                "about": "",
                "title": "A chore",
                "body": "Do the thing",
                "labels": ["bug"],
                "assignees": ["u1"],
            }))
        );
    }

    #[test]
    fn a_listing_filter_keeps_every_clause_apart() {
        let input = ListInput {
            state: "open",
            involvement: "assigned",
            project_id: None,
            exclude_project_ids: Vec::new(),
            host: None,
            limit: 30,
            cursors: None,
            query: Some("crash".to_owned()),
            labels: vec!["bug".to_owned()],
            assignee: Some("bo".to_owned()),
            assignee_id: None,
            issue_types: Vec::new(),
            states: Vec::new(),
            sort: "updated",
            viewer: Some("ada".to_owned()),
        };
        let filter = issue_filter(&input, "ENG");
        assert_eq!(filter["team"], json!({ "key": { "eq": "ENG" } }));
        assert_eq!(
            filter["assignee"],
            json!({ "displayName": { "eq": "ada" } }),
            "involvement names the viewer"
        );
        assert_eq!(
            filter["and"],
            json!([
                { "assignee": { "displayName": { "eq": "bo" } } },
                { "labels": { "some": { "name": { "eq": "bug" } } } },
            ])
        );
        assert_eq!(
            filter["state"],
            json!({ "type": { "nin": ["completed", "canceled", "duplicate"] } })
        );
        assert_eq!(filter["or"].as_array().map(Vec::len), Some(2));
    }
}
