//! The eleven `issues.*` methods, served against GitHub.
//!
//! A project's issue scopes are its checkout's GitHub remotes, as
//! `issueBindings` derives them; the lane is one project, so its id is the one
//! the client names and its title is the workspace folder's name. GitHub is
//! read with the same GraphQL documents as `issues.graphql` and written over
//! REST, as `GitHubIssueTracker` does. A standalone tracker (Linear, Jira) is
//! connected and bound by `issueTrackers.*` here but not read: those answer a
//! typed `tracker-unsupported`, and so does `issues.linkedThreads`, which the
//! original answers from the orchestration database.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::transport::{self, ToolFailure};
use super::{Decoded, Payload, github, gitlab, invalid_payload, issue_json, remotes, trackers};
use crate::services::{Dispatch, ServiceContext};

pub const GITHUB: &str = "github";
const MAX_KEY: usize = 256;
const MAX_SCOPE: usize = 512;
const MAX_CURSOR: usize = 4_096;
const MAX_TITLE: usize = 1_024;
const MAX_BODY: usize = 65_536;
const DEFAULT_ROWS: i64 = 30;

/// What the GitHub tracker can do at all, from `GitHubIssueTracker`.
fn capabilities() -> Value {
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

/// `IssueUnavailableError`: the tracker cannot be read at all here.
fn unavailable(reason: &str, tracker: Option<&str>) -> Dispatch {
    let mut error = json!({ "_tag": "IssueUnavailableError", "reason": reason });
    if let Some(tracker) = tracker {
        error["tracker"] = json!(tracker);
    }
    Dispatch::Failure(error)
}

/// `IssueOperationError`: one request failed.
fn operation_failed(operation: &str, detail: impl Into<String>, reason: Option<&str>) -> Dispatch {
    let mut error = json!({
        "_tag": "IssueOperationError",
        "operation": operation,
        "detail": detail.into(),
    });
    if let Some(reason) = reason {
        error["reason"] = json!(reason);
    }
    Dispatch::Failure(error)
}

fn not_found(operation: &str) -> Dispatch {
    operation_failed(
        operation,
        "GitHub could not find the requested issue.",
        Some("not-found"),
    )
}

/// How the original turns a GitHub answer into one of the two issue errors.
fn from_outcome(
    operation: &str,
    outcome: github::Outcome,
    response: &transport::Response,
) -> Dispatch {
    match outcome {
        github::Outcome::Unauthorized => unavailable("unauthenticated", Some(GITHUB)),
        github::Outcome::NotFound => not_found(operation),
        github::Outcome::RateLimited => {
            operation_failed(operation, outcome.detail(response), Some("rate-limited"))
        }
        _ => operation_failed(operation, outcome.detail(response), None),
    }
}

/// A `gh` that is not installed is the tracker being unreadable, not a failed
/// request, as `reasonFor` has it.
fn from_tool_failure(operation: &str, failure: &ToolFailure) -> Dispatch {
    if github::tool_outcome(failure) == "missing-tool" {
        unavailable("tool-missing", Some(GITHUB))
    } else {
        operation_failed(operation, failure.detail(), None)
    }
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Dispatch {
    // Driver choice by tracker: a payload naming another tracker is served by that driver.
    if payload
        .get("tracker")
        .and_then(Value::as_str)
        .map(str::trim)
        == Some(gitlab::issues::KIND)
    {
        return gitlab::issues::dispatch(ctx, tag, payload).await;
    }
    match tag {
        "issues.list" => match list_input(tag, payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(input) => list(ctx, &input).await,
        },
        "issues.templates" | "issues.candidates" | "issues.create" => {
            match scope_input(tag, payload) {
                Err(message) => invalid_payload(tag, message),
                Ok(input) => match tag {
                    "issues.templates" => templates(ctx, &input).await,
                    "issues.candidates" => candidates(ctx, &input).await,
                    _ => create(ctx, &input).await,
                },
            }
        }
        // A thread link is tracker-level, so its payload names no project. The
        // threads themselves live in the orchestration database, which this
        // family does not own.
        "issues.linkedThreads" => match thread_issue_key(tag, payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(()) => unavailable("tracker-unsupported", None),
        },
        _ => match issue_input(tag, payload) {
            Err(message) => invalid_payload(tag, message),
            Ok(input) => match tag {
                "issues.detail" => detail(ctx, &input).await,
                "issues.comments" => comments(ctx, &input).await,
                "issues.comment" => comment(ctx, &input).await,
                "issues.update" => update(ctx, &input).await,
                "issues.setState" => set_state(ctx, &input).await,
                _ => react(ctx, &input).await,
            },
        },
    }
}

/// The project a read is served through. The lane is one project: the client's
/// own id, titled by the workspace folder it is checked out in.
struct Project {
    id: String,
    title: String,
    workspace_root: PathBuf,
}

fn project(ctx: &ServiceContext, project_id: &str) -> Project {
    let title = ctx
        .workspace_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "workspace".to_owned());
    Project {
        id: project_id.to_owned(),
        title,
        workspace_root: ctx.workspace_root.clone(),
    }
}

/// `owner/name`, as a GitHub issue scope is always written.
struct Repository {
    owner: String,
    name: String,
}

fn repository(scope: &str) -> Option<Repository> {
    let trimmed = scope.trim();
    let (owner, name) = trimmed.split_once('/')?;
    let owner_ok = !owner.is_empty()
        && owner
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && owner
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-');
    let name_ok = !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
        && name != "."
        && name != "..";
    (owner_ok && name_ok).then(|| Repository {
        owner: owner.to_owned(),
        name: name.to_owned(),
    })
}

/// A GitHub issue's key is its number.
fn issue_number(key: &str) -> Option<i64> {
    let number: i64 = key.trim().trim_start_matches('#').parse().ok()?;
    (number > 0).then_some(number)
}

fn rest_path(repository: &Repository, number: i64) -> String {
    format!(
        "repos/{}/{}/issues/{number}",
        super::repository::urlencode(&repository.owner),
        super::repository::urlencode(&repository.name)
    )
}

/// The host a ref belongs to: the one it names, else the checkout's own GitHub
/// remote, else github.com.
async fn host_for(input_host: Option<&str>, cwd: &Path) -> String {
    if let Some(host) = input_host {
        return host.trim().to_ascii_lowercase();
    }
    if let Some(binding) = remotes::github_bindings(cwd).await.first() {
        return binding.host.clone();
    }
    super::hosts::PUBLIC_GITHUB_HOST.to_owned()
}

fn kind(fields: &Payload<'_>, key: &str) -> Decoded<String> {
    let value = fields.trimmed(key)?;
    if super::is_kind(&value) {
        Ok(value)
    } else {
        Err(fields.invalid(key, "a lower-case tracker kind"))
    }
}

fn bounded(fields: &Payload<'_>, key: &str, max: usize) -> Decoded<String> {
    let value = fields.trimmed(key)?;
    if value.chars().count() <= max {
        Ok(value)
    } else {
        Err(fields.invalid(key, &format!("at most {max} characters")))
    }
}

struct ScopeInput {
    project_id: String,
    tracker: String,
    host: Option<String>,
    scope: String,
    /// `issues.candidates`
    candidates_kind: Option<&'static str>,
    /// `issues.create`
    title: Option<String>,
    body: Option<String>,
    labels: Vec<String>,
    assignees: Vec<String>,
}

fn scope_input(tag: &str, payload: &Value) -> Decoded<ScopeInput> {
    let fields = Payload::new(tag, payload)?;
    let (title, body) = if tag == "issues.create" {
        let title = bounded(&fields, "title", MAX_TITLE)?;
        let body = fields.text("body", MAX_BODY)?.unwrap_or_default();
        (Some(title), Some(body))
    } else {
        (None, None)
    };
    Ok(ScopeInput {
        project_id: bounded(&fields, "projectId", MAX_KEY)?,
        tracker: kind(&fields, "tracker")?,
        host: fields.optional_trimmed("host")?,
        scope: bounded(&fields, "scope", MAX_SCOPE)?,
        candidates_kind: fields
            .literal("kind", &["labels", "assignees", "issue-types", "states"])?,
        title,
        body,
        labels: fields.trimmed_list("labels", 50, 200)?.unwrap_or_default(),
        assignees: fields
            .trimmed_list("assignees", 25, 320)?
            .unwrap_or_default(),
    })
}

struct IssueInput {
    project_id: String,
    tracker: String,
    host: Option<String>,
    scope: String,
    key: String,
    /// `issues.comments`
    cursor: Option<String>,
    /// `issues.comment`
    comment_body: Option<String>,
    /// `issues.update`
    title: Option<String>,
    body: Option<String>,
    labels: Option<Vec<String>>,
    assignees: Option<Vec<String>>,
    /// `issues.setState`
    state: Option<String>,
    /// `issues.react`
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

/// `ThreadIssueKey`: an issue as a thread link names it, which always carries
/// the host and never a project, because a link outlives the binding that
/// supplied the project's default host.
fn thread_issue_key(tag: &str, payload: &Value) -> Decoded<()> {
    let fields = Payload::new(tag, payload)?;
    kind(&fields, "tracker")?;
    fields.trimmed("host")?;
    bounded(&fields, "scope", MAX_SCOPE)?;
    bounded(&fields, "key", MAX_KEY)?;
    Ok(())
}

fn issue_input(tag: &str, payload: &Value) -> Decoded<IssueInput> {
    let fields = Payload::new(tag, payload)?;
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
    let (title, body, labels, assignees) = if tag == "issues.update" {
        (
            match fields.get("title") {
                None => None,
                Some(_) => Some(bounded(&fields, "title", MAX_TITLE)?),
            },
            fields.text("body", MAX_BODY)?,
            fields.trimmed_list("labels", 50, 200)?,
            fields.trimmed_list("assignees", 25, 320)?,
        )
    } else {
        (None, None, None, None)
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
    Ok(IssueInput {
        project_id: bounded(&fields, "projectId", MAX_KEY)?,
        tracker: kind(&fields, "tracker")?,
        host: fields.optional_trimmed("host")?,
        scope: bounded(&fields, "scope", MAX_SCOPE)?,
        key: bounded(&fields, "key", MAX_KEY)?,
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

/// Where one issue is, once its ref has been checked.
struct Target {
    host: String,
    repository: Repository,
    number: i64,
}

async fn target(
    operation: &str,
    tracker: &str,
    host: Option<&str>,
    scope: &str,
    key: &str,
    cwd: &Path,
) -> Result<Target, Dispatch> {
    if tracker != GITHUB {
        return Err(unavailable("tracker-unsupported", Some(tracker)));
    }
    let Some(repository) = repository(scope) else {
        return Err(operation_failed(
            operation,
            "A GitHub issue scope is named owner/repo.",
            None,
        ));
    };
    let Some(number) = issue_number(key) else {
        return Err(not_found(operation));
    };
    Ok(Target {
        host: host_for(host, cwd).await,
        repository,
        number,
    })
}

/// A GraphQL read, with its answer's `data` or the error that explains it.
async fn graphql(
    operation: &str,
    host: &str,
    query: &str,
    variables: Value,
) -> Result<Value, Dispatch> {
    let response = transport::GitHubApi::graphql(host, query, variables)
        .send()
        .await
        .map_err(|failure| from_tool_failure(operation, &failure))?;
    github::graphql_data(&response).map_err(|outcome| from_outcome(operation, outcome, &response))
}

// The documents, as `issues.graphql` writes them. The issue-status preview is
// left out, so every repository offers GitHub's four fixed states.

const ISSUE_ROW: &str = "fragment IssueRow on Issue { number title url state stateReason \
createdAt updatedAt closedAt author { login avatarUrl ... on User { name } } }";

const REACTIONS_FRAGMENT: &str = "fragment Reactions on Reactable { reactionGroups { content \
viewerHasReacted reactors(first: 10) { totalCount nodes { ... on User { login } \
... on Bot { login } ... on Organization { login } } } } }";

const COMMENT_FIELDS: &str = "id author { login avatarUrl } body createdAt url ...Reactions";

fn issue_search_query() -> String {
    format!(
        "{ISSUE_ROW} query IssueSearch($q: String!, $cursor: String, $rows: Int!) {{ \
search(query: $q, type: ISSUE, first: $rows, after: $cursor) {{ \
pageInfo {{ hasNextPage endCursor }} \
nodes {{ __typename ... on Issue {{ ...IssueRow \
assignees(first: 20) {{ nodes {{ login name avatarUrl }} }} \
labels(first: 20) {{ nodes {{ name color }} }} \
comments {{ totalCount }} }} }} }} }}"
    )
}

fn issue_detail_query() -> String {
    format!(
        "{ISSUE_ROW} {REACTIONS_FRAGMENT} \
query IssueDetail($owner: String!, $name: String!, $number: Int!) {{ \
viewer {{ login }} \
repository(owner: $owner, name: $name) {{ viewerPermission issue(number: $number) {{ \
...IssueRow \
assignees(first: 100) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ login name avatarUrl }} }} \
labels(first: 100) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ name color }} }} \
body viewerCanUpdate viewerCanClose viewerCanReopen ...Reactions \
comments(last: 100) {{ totalCount pageInfo {{ hasPreviousPage startCursor }} \
nodes {{ {COMMENT_FIELDS} }} }} \
closedByPullRequestsReferences(first: 20, includeClosedPrs: true) {{ \
nodes {{ number title url state isDraft repository {{ nameWithOwner }} }} }} \
timelineItems(last: 100, itemTypes: [CLOSED_EVENT REOPENED_EVENT LABELED_EVENT UNLABELED_EVENT \
ASSIGNED_EVENT UNASSIGNED_EVENT RENAMED_TITLE_EVENT CROSS_REFERENCED_EVENT]) {{ \
nodes {{ __typename \
... on ClosedEvent {{ id createdAt actor {{ login avatarUrl }} }} \
... on ReopenedEvent {{ id createdAt actor {{ login avatarUrl }} }} \
... on LabeledEvent {{ id createdAt actor {{ login avatarUrl }} label {{ name }} }} \
... on UnlabeledEvent {{ id createdAt actor {{ login avatarUrl }} label {{ name }} }} \
... on AssignedEvent {{ id createdAt actor {{ login avatarUrl }} \
assignee {{ ... on User {{ login name }} ... on Bot {{ login }} }} }} \
... on UnassignedEvent {{ id createdAt actor {{ login avatarUrl }} \
assignee {{ ... on User {{ login name }} ... on Bot {{ login }} }} }} \
... on RenamedTitleEvent {{ id createdAt actor {{ login avatarUrl }} currentTitle }} \
... on CrossReferencedEvent {{ id createdAt actor {{ login avatarUrl }} source {{ __typename \
... on PullRequest {{ number title url state isDraft repository {{ nameWithOwner }} }} \
... on Issue {{ number url repository {{ nameWithOwner }} }} }} }} }} }} }} }} }}"
    )
}

fn issue_comments_query() -> String {
    format!(
        "{REACTIONS_FRAGMENT} \
query IssueComments($owner: String!, $name: String!, $number: Int!, $cursor: String!) {{ \
viewer {{ login }} \
repository(owner: $owner, name: $name) {{ issue(number: $number) {{ \
comments(last: 100, before: $cursor) {{ pageInfo {{ hasPreviousPage startCursor }} \
nodes {{ {COMMENT_FIELDS} }} }} }} }} }}"
    )
}

const ISSUE_CANDIDATES_QUERY: &str = "query IssueCandidates($owner: String!, $name: String!) { \
repository(owner: $owner, name: $name) { \
labels(first: 100) { pageInfo { hasNextPage } nodes { name color description } } \
assignableUsers(first: 100) { pageInfo { hasNextPage } nodes { login name avatarUrl } } } }";

const ISSUE_TEMPLATES_QUERY: &str = "query IssueTemplates($owner: String!, $name: String!) { \
repository(owner: $owner, name: $name) { \
templateDirectory: object(expression: \"HEAD:.github/ISSUE_TEMPLATE\") { \
... on Tree { entries { name object { ... on Blob { text isTruncated } } } } } \
issueTemplates { filename name about title body \
assignees(first: 25) { nodes { login } } labels(first: 50) { nodes { name } } } } }";

const ISSUE_NODE_ID_QUERY: &str = "query IssueNodeId($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { issue(number: $number) { id state stateReason } } }";

const ISSUE_COMMENT_SCOPE_QUERY: &str = "query IssueCommentScope($owner: String!, $name: String!, $number: Int!, $commentId: ID!) { \
repository(owner: $owner, name: $name) { issue(number: $number) { id } } \
node(id: $commentId) { __typename ... on IssueComment { issue { id } } } }";

const ADD_REACTION: &str = "mutation AddReaction($subjectId: ID!, $content: ReactionContent!) { \
addReaction(input: { subjectId: $subjectId, content: $content }) { reaction { content } } }";

const REMOVE_REACTION: &str = "mutation RemoveReaction($subjectId: ID!, $content: ReactionContent!) { \
removeReaction(input: { subjectId: $subjectId, content: $content }) { reaction { content } } }";

const VIEWER_QUERY: &str = "query IssueViewer { viewer { login } }";

/// Quoted, so no character in a search term can start a qualifier of its own.
fn quoted_term(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn involvement_qualifier(involvement: &str) -> Option<&'static str> {
    match involvement {
        "assigned" => Some("assignee"),
        "authored" => Some("author"),
        "mentioned" => Some("mentions"),
        _ => None,
    }
}

/// `searchQuery`, as the GitHub tracker builds it.
fn search_query(input: &ListInput, scope: &str, viewer: Option<&str>) -> String {
    let mut terms = vec!["is:issue".to_owned(), format!("repo:{}", scope.trim())];
    if input.state != "all" {
        terms.push(format!("is:{}", input.state));
    }
    if let (Some(qualifier), Some(viewer)) =
        (input.involvement.and_then(involvement_qualifier), viewer)
    {
        terms.push(format!("{qualifier}:{viewer}"));
    }
    for label in &input.labels {
        terms.push(format!("label:{}", quoted_term(label)));
    }
    if let Some(assignee) = &input.assignee {
        terms.push(format!("assignee:{}", quoted_term(assignee)));
    }
    terms.push(format!("sort:{}-desc", input.sort));
    for word in input
        .query
        .as_deref()
        .unwrap_or_default()
        .split_whitespace()
    {
        terms.push(quoted_term(word));
    }
    terms.join(" ")
}

struct ListInput {
    state: &'static str,
    involvement: Option<&'static str>,
    project_id: Option<String>,
    exclude_project_ids: Vec<String>,
    host: Option<String>,
    limit: Option<i64>,
    cursors: Vec<(String, String)>,
    query: Option<String>,
    labels: Vec<String>,
    assignee: Option<String>,
    issue_types: Vec<String>,
    states: Vec<String>,
    sort: &'static str,
}

fn list_input(tag: &str, payload: &Value) -> Decoded<ListInput> {
    let fields = Payload::new(tag, payload)?;
    Ok(ListInput {
        state: fields.required_literal("state", &["all", "open", "closed"])?,
        involvement: fields.literal(
            "involvement",
            &[
                "all",
                "assigned",
                "authored",
                "mentioned",
                "assigned-or-authored",
            ],
        )?,
        project_id: fields.optional_trimmed("projectId")?,
        exclude_project_ids: fields
            .trimmed_list("excludeProjectIds", 1_000, MAX_KEY)?
            .unwrap_or_default(),
        host: fields.optional_trimmed("host")?,
        limit: fields.integer("limit", 1, 200)?,
        cursors: fields.record("cursors", MAX_CURSOR)?.unwrap_or_default(),
        query: fields.optional_trimmed("query")?,
        labels: fields.trimmed_list("labels", 20, 200)?.unwrap_or_default(),
        assignee: fields.optional_trimmed("assignee")?,
        issue_types: fields
            .trimmed_list("issueTypes", 20, 200)?
            .unwrap_or_default(),
        states: fields.trimmed_list("states", 20, 200)?.unwrap_or_default(),
        sort: fields
            .literal("sort", &["updated", "created"])?
            .unwrap_or("updated"),
    })
}

/// `"<host> <scope>"`, the key a listing's cursors are kept under.
fn cursor_key(host: &str, scope: &str) -> String {
    format!("{host} {scope}")
}

async fn viewer_login(host: &str) -> Option<String> {
    let data = graphql("list", host, VIEWER_QUERY, json!({})).await.ok()?;
    issue_json::trimmed(data.get("viewer").and_then(|viewer| viewer.get("login")))
}

async fn list(ctx: &ServiceContext, input: &ListInput) -> Dispatch {
    let project_id = input.project_id.clone().unwrap_or_else(|| "project".into());
    let project = project(ctx, &project_id);
    if input.exclude_project_ids.contains(&project.id) {
        return Dispatch::Success(json!({
            "viewers": {},
            "trackers": [],
            "entries": [],
            "errors": [],
            "nextCursors": {},
            "scopes": [],
        }));
    }
    // Jira-only filters narrow a listing to a tracker this family cannot read.
    let jira_only = !input.issue_types.is_empty() || !input.states.is_empty();
    let bindings = remotes::github_bindings(&project.workspace_root).await;
    let wanted_host = input.host.as_ref().map(|host| host.to_ascii_lowercase());
    let scopes: Vec<(String, String)> = if jira_only {
        Vec::new()
    } else {
        bindings
            .iter()
            .filter(|binding| {
                wanted_host
                    .as_ref()
                    .is_none_or(|host| *host == binding.host)
            })
            .map(|binding| (binding.host.clone(), binding.scope.clone()))
            .collect()
    };
    // Only a narrowed listing compares against the signed-in account.
    let narrowed = input
        .involvement
        .is_some_and(|involvement| involvement != "all" && involvement != "assigned-or-authored");
    let mut viewers = Map::new();
    if narrowed {
        for (host, _) in &scopes {
            if viewers.contains_key(host) {
                continue;
            }
            if let Some(login) = viewer_login(host).await {
                viewers.insert(host.clone(), json!(login));
            }
        }
    }
    let mut trackers = Vec::new();
    let mut entries: Vec<Value> = Vec::new();
    let mut errors = Vec::new();
    let mut next_cursors = Map::new();
    let mut counted: Vec<String> = Vec::new();
    for (host, _) in &scopes {
        if counted.contains(host) {
            continue;
        }
        counted.push(host.clone());
        trackers.push(json!({
            "tracker": GITHUB,
            "host": host,
            "projectCount": 1,
            "capabilities": capabilities(),
            "configured": true,
            "detail": null,
        }));
    }
    // A standalone tracker bound in settings is named here, so the page can
    // say it is unreadable rather than silently leaving it out.
    let mut bound: Vec<Value> = Vec::new();
    if let Some(binding) = trackers::project_binding(&ctx.state_dir, &project.id) {
        let host = trackers_host(&binding.tracker);
        trackers.push(json!({
            "tracker": binding.tracker,
            "host": host,
            "projectCount": 1,
            "capabilities": null,
            "configured": false,
            "detail": "Issues cannot be browsed for this host yet.",
        }));
        bound.extend(binding.scopes.iter().map(|scope| {
            json!({
                "projectId": project.id,
                "tracker": binding.tracker,
                "host": host,
                "scope": scope,
            })
        }));
    }
    let continuing = !input.cursors.is_empty();
    let rows = input.limit.unwrap_or(DEFAULT_ROWS);
    for (host, scope) in &scopes {
        let key = cursor_key(host, scope);
        let cursor = input
            .cursors
            .iter()
            .find(|(named, _)| *named == key)
            .map(|(_, cursor)| cursor.clone());
        // With a continuation only the scopes it names are read.
        if continuing && cursor.is_none() {
            continue;
        }
        let viewer = viewers.get(host).and_then(Value::as_str);
        let query = search_query(input, scope, viewer);
        let variables = json!({
            "q": query,
            "rows": rows,
            "cursor": cursor.clone().map(Value::String).unwrap_or(Value::Null),
        });
        match graphql("list", host, &issue_search_query(), variables).await {
            Err(rejected) => {
                if let Some(cursor) = cursor {
                    next_cursors.insert(key.clone(), json!(cursor));
                }
                errors.push(json!({
                    "projectId": project.id,
                    "projectTitle": if scopes.len() > 1 {
                        format!("{} ({scope})", project.title)
                    } else {
                        project.title.clone()
                    },
                    "message": error_message(&rejected),
                }));
            }
            Ok(data) => {
                let (items, next) = issue_json::issue_search(&data);
                for item in items {
                    let mut entry = item;
                    entry.insert("tracker".into(), json!(GITHUB));
                    entry.insert("host".into(), json!(host));
                    entry.insert("scope".into(), json!(scope));
                    entry.insert("projectId".into(), json!(project.id));
                    entry.insert("projectTitle".into(), json!(project.title));
                    entries.push(Value::Object(entry));
                }
                if let Some(next) = next.as_str() {
                    next_cursors.insert(key, json!(next));
                }
            }
        }
    }
    let field = if input.sort == "created" {
        "createdAt"
    } else {
        "updatedAt"
    };
    entries.sort_by(|left, right| {
        let at = |entry: &Value| entry[field].as_str().unwrap_or_default().to_owned();
        at(right).cmp(&at(left))
    });
    Dispatch::Success(json!({
        "viewers": viewers,
        "trackers": trackers,
        "entries": entries,
        "errors": errors,
        "nextCursors": next_cursors,
        "scopes": scopes
            .iter()
            .map(|(host, scope)| json!({
                "projectId": project.id,
                "tracker": GITHUB,
                "host": host,
                "scope": scope,
            }))
            .chain(bound)
            .collect::<Vec<_>>(),
    }))
}

/// The host a standalone tracker's issues carry, for a listing's tracker row.
fn trackers_host(tracker: &str) -> &str {
    match tracker {
        trackers::LINEAR => "linear.app",
        trackers::JIRA => "atlassian.net",
        other => other,
    }
}

/// The words a failure puts in a listing's `errors`, never a credential.
fn error_message(rejected: &Dispatch) -> String {
    let Dispatch::Failure(error) = rejected else {
        return "The issue tracker request failed.".to_owned();
    };
    error
        .get("detail")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| match error.get("reason").and_then(Value::as_str) {
            Some("tool-missing") => {
                "The tool this tracker is read through is not installed or set up.".to_owned()
            }
            Some("unauthenticated") => "This tracker has no working credentials.".to_owned(),
            _ => "Issues cannot be browsed for this project yet.".to_owned(),
        })
}

async fn detail(ctx: &ServiceContext, input: &IssueInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    let target = match target(
        "getIssue",
        &input.tracker,
        input.host.as_deref(),
        &input.scope,
        &input.key,
        &project.workspace_root,
    )
    .await
    {
        Err(rejected) => return rejected,
        Ok(target) => target,
    };
    let variables = json!({
        "owner": target.repository.owner,
        "name": target.repository.name,
        "number": target.number,
    });
    let data = match graphql("getIssue", &target.host, &issue_detail_query(), variables).await {
        Err(rejected) => return rejected,
        Ok(data) => data,
    };
    let Some(mut detail) = issue_json::issue_detail(&data) else {
        return not_found("getIssue");
    };
    // The project owns the scope, so the issue is writable through it.
    let writable = remotes::github_bindings(&project.workspace_root)
        .await
        .iter()
        .any(|binding| {
            binding.host == target.host && binding.scope.eq_ignore_ascii_case(input.scope.trim())
        });
    detail.insert("tracker".into(), json!(GITHUB));
    detail.insert("host".into(), json!(target.host));
    detail.insert("scope".into(), json!(input.scope.trim()));
    detail.insert("projectId".into(), json!(project.id));
    detail.insert("projectTitle".into(), json!(project.title));
    detail.insert("writable".into(), json!(writable));
    detail.insert("capabilities".into(), capabilities());
    Dispatch::Success(Value::Object(detail))
}

async fn comments(ctx: &ServiceContext, input: &IssueInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    let target = match target(
        "getComments",
        &input.tracker,
        input.host.as_deref(),
        &input.scope,
        &input.key,
        &project.workspace_root,
    )
    .await
    {
        Err(rejected) => return rejected,
        Ok(target) => target,
    };
    let variables = json!({
        "owner": target.repository.owner,
        "name": target.repository.name,
        "number": target.number,
        "cursor": input.cursor.clone().unwrap_or_default(),
    });
    match graphql(
        "getComments",
        &target.host,
        &issue_comments_query(),
        variables,
    )
    .await
    {
        Err(rejected) => rejected,
        Ok(data) => match issue_json::issue_comments(&data) {
            None => not_found("getComments"),
            Some(page) => Dispatch::Success(page),
        },
    }
}

/// `blank_issues_enabled` in `.github/ISSUE_TEMPLATE/config.yml`, read without
/// a YAML parser: the key is a plain boolean at the document's top level.
fn blank_issues_enabled(text: &str) -> Option<bool> {
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default();
        let Some(value) = line.strip_prefix("blank_issues_enabled") else {
            continue;
        };
        let value = value.trim_start().strip_prefix(':')?.trim();
        return match value.to_ascii_lowercase().as_str() {
            "false" | "no" | "off" => Some(false),
            "true" | "yes" | "on" => Some(true),
            _ => None,
        };
    }
    None
}

async fn templates(ctx: &ServiceContext, input: &ScopeInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    if input.tracker != GITHUB {
        return unavailable("tracker-unsupported", Some(&input.tracker));
    }
    let Some(repository) = repository(&input.scope) else {
        return operation_failed(
            "listTemplates",
            "A GitHub issue scope is named owner/repo.",
            None,
        );
    };
    let host = host_for(input.host.as_deref(), &project.workspace_root).await;
    let variables = json!({ "owner": repository.owner, "name": repository.name });
    let data = match graphql("listTemplates", &host, ISSUE_TEMPLATES_QUERY, variables).await {
        Err(rejected) => return rejected,
        Ok(data) => data,
    };
    let Some(repository) = data.get("repository").filter(|value| value.is_object()) else {
        return not_found("listTemplates");
    };
    let templates = issue_json::issue_templates(repository);
    // A typed issue form needs a YAML parser to flatten into a body, which
    // this port does not have; only `config.yml` is read, for blank issues.
    let mut blank_issues = true;
    let entries = repository
        .get("templateDirectory")
        .and_then(|directory| directory.get("entries"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for entry in entries {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name != "config.yml" && name != "config.yaml" {
            continue;
        }
        let blob = entry.get("object");
        if blob
            .and_then(|blob| blob.get("isTruncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return operation_failed(
                "listTemplates",
                "GitHub returned incomplete issue template contents.",
                None,
            );
        }
        let Some(text) = blob
            .and_then(|blob| blob.get("text"))
            .and_then(Value::as_str)
        else {
            return operation_failed(
                "listTemplates",
                "GitHub returned incomplete issue template contents.",
                None,
            );
        };
        if let Some(enabled) = blank_issues_enabled(text) {
            blank_issues = enabled;
        }
    }
    Dispatch::Success(json!({
        "templates": templates,
        "blankIssuesEnabled": blank_issues,
    }))
}

async fn candidates(ctx: &ServiceContext, input: &ScopeInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    if input.tracker != GITHUB {
        return unavailable("tracker-unsupported", Some(&input.tracker));
    }
    let Some(repository) = repository(&input.scope) else {
        return operation_failed(
            "listCandidates",
            "A GitHub issue scope is named owner/repo.",
            None,
        );
    };
    let host = host_for(input.host.as_deref(), &project.workspace_root).await;
    let variables = json!({ "owner": repository.owner, "name": repository.name });
    let data = match graphql("listCandidates", &host, ISSUE_CANDIDATES_QUERY, variables).await {
        Err(rejected) => return rejected,
        Ok(data) => data,
    };
    let Some(repository) = data.get("repository").filter(|value| value.is_object()) else {
        return not_found("listCandidates");
    };
    let mut candidates = issue_json::issue_candidates(repository);
    // GitHub has no issue types or workflow states, so a picker for either is
    // empty rather than absent.
    if let Some(kind) = input.candidates_kind
        && (kind == "issue-types" || kind == "states")
    {
        candidates["labels"] = json!([]);
        candidates["assignees"] = json!([]);
    }
    Dispatch::Success(candidates)
}

async fn create(ctx: &ServiceContext, input: &ScopeInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    if input.tracker != GITHUB {
        return unavailable("tracker-unsupported", Some(&input.tracker));
    }
    let Some(repository) = repository(&input.scope) else {
        return operation_failed("create", "A GitHub issue scope is named owner/repo.", None);
    };
    let host = host_for(input.host.as_deref(), &project.workspace_root).await;
    let body = json!({
        "title": input.title.clone().unwrap_or_default(),
        "body": input.body.clone().unwrap_or_default(),
        "labels": input.labels,
        "assignees": input.assignees,
    });
    let path = format!(
        "repos/{}/{}/issues",
        super::repository::urlencode(&repository.owner),
        super::repository::urlencode(&repository.name)
    );
    let response = match transport::github(&host, path)
        .method("POST")
        .json(&body)
        .send()
        .await
    {
        Err(failure) => return from_tool_failure("create", &failure),
        Ok(response) => response,
    };
    let outcome = github::classify(&response);
    if outcome != github::Outcome::Ok {
        return from_outcome("create", outcome, &response);
    }
    let created = response.json().unwrap_or(Value::Null);
    let number = created.get("number").and_then(Value::as_i64);
    let url = issue_json::trimmed(created.get("html_url"));
    let (Some(number), Some(url)) = (number, url) else {
        return operation_failed(
            "create",
            "GitHub returned an unreadable create response.",
            None,
        );
    };
    Dispatch::Success(json!({
        "key": number.to_string(),
        "displayKey": format!("#{number}"),
        "url": url,
    }))
}

/// A write first proves the issue is where the ref says it is, as the
/// original's `verifiedIssue` does, and keeps its node id and state.
async fn verified(
    operation: &str,
    target: &Target,
) -> Result<(String, String, Option<String>), Dispatch> {
    let variables = json!({
        "owner": target.repository.owner,
        "name": target.repository.name,
        "number": target.number,
    });
    let data = graphql(operation, &target.host, ISSUE_NODE_ID_QUERY, variables).await?;
    let issue = data
        .get("repository")
        .and_then(|repository| repository.get("issue"))
        .filter(|issue| issue.is_object())
        .ok_or_else(|| not_found(operation))?;
    let id = issue_json::trimmed(issue.get("id")).ok_or_else(|| not_found(operation))?;
    let state = issue_json::trimmed(issue.get("state")).unwrap_or_default();
    Ok((id, state, issue_json::trimmed(issue.get("stateReason"))))
}

async fn rest_write(
    operation: &str,
    host: &str,
    path: String,
    method: &'static str,
    body: &Value,
) -> Result<transport::Response, Dispatch> {
    let response = transport::github(host, path)
        .method(method)
        .json(body)
        .send()
        .await
        .map_err(|failure| from_tool_failure(operation, &failure))?;
    let outcome = github::classify(&response);
    if outcome == github::Outcome::Ok {
        Ok(response)
    } else {
        Err(from_outcome(operation, outcome, &response))
    }
}

async fn comment(ctx: &ServiceContext, input: &IssueInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    let target = match target(
        "comment",
        &input.tracker,
        input.host.as_deref(),
        &input.scope,
        &input.key,
        &project.workspace_root,
    )
    .await
    {
        Err(rejected) => return rejected,
        Ok(target) => target,
    };
    if let Err(rejected) = verified("comment", &target).await {
        return rejected;
    }
    let body = json!({ "body": input.comment_body.clone().unwrap_or_default() });
    let path = format!("{}/comments", rest_path(&target.repository, target.number));
    match rest_write("comment", &target.host, path, "POST", &body).await {
        Err(rejected) => rejected,
        Ok(_) => Dispatch::Success(Value::Null),
    }
}

async fn update(ctx: &ServiceContext, input: &IssueInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    if input.title.is_none()
        && input.body.is_none()
        && input.labels.is_none()
        && input.assignees.is_none()
    {
        return operation_failed("update", "An update needs at least one field.", None);
    }
    let target = match target(
        "update",
        &input.tracker,
        input.host.as_deref(),
        &input.scope,
        &input.key,
        &project.workspace_root,
    )
    .await
    {
        Err(rejected) => return rejected,
        Ok(target) => target,
    };
    if let Err(rejected) = verified("update", &target).await {
        return rejected;
    }
    let mut body = Map::new();
    if let Some(title) = &input.title {
        body.insert("title".into(), json!(title));
    }
    if let Some(text) = &input.body {
        body.insert("body".into(), json!(text));
    }
    if let Some(labels) = &input.labels {
        body.insert("labels".into(), json!(labels));
    }
    if let Some(assignees) = &input.assignees {
        body.insert("assignees".into(), json!(assignees));
    }
    let path = rest_path(&target.repository, target.number);
    let response =
        match rest_write("update", &target.host, path, "PATCH", &Value::Object(body)).await {
            Err(rejected) => return rejected,
            Ok(response) => response,
        };
    // Without triage access GitHub drops labels and assignees and still
    // answers with success, so the answer is compared with what was asked.
    if let Some((labels, assignees)) = response
        .json()
        .as_ref()
        .and_then(issue_json::issue_metadata)
    {
        let dropped = input
            .labels
            .as_ref()
            .is_some_and(|wanted| !issue_json::same_names(wanted, &labels))
            || input
                .assignees
                .as_ref()
                .is_some_and(|wanted| !issue_json::same_names(wanted, &assignees));
        if dropped {
            return operation_failed(
                "update",
                "GitHub did not apply the labels or assignees. Changing them needs triage access to the repository.",
                None,
            );
        }
    }
    Dispatch::Success(Value::Null)
}

async fn set_state(ctx: &ServiceContext, input: &IssueInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    let target = match target(
        "setState",
        &input.tracker,
        input.host.as_deref(),
        &input.scope,
        &input.key,
        &project.workspace_root,
    )
    .await
    {
        Err(rejected) => return rejected,
        Ok(target) => target,
    };
    let (_, state, state_reason) = match verified("setState", &target).await {
        Err(rejected) => return rejected,
        Ok(found) => found,
    };
    let wanted = input.state.clone().unwrap_or_default();
    let Some((category, _, close_reason)) = issue_json::ISSUE_STATES
        .iter()
        .find(|(_, name, _)| *name == wanted)
    else {
        return operation_failed(
            "setState",
            format!("A GitHub issue has no \"{wanted}\" state."),
            None,
        );
    };
    let reason = close_reason.map(|reason| reason.replace('-', "_"));
    // GitHub ignores `state_reason` unless the state changes, and would
    // answer with success.
    if let Some(reason) = &reason {
        let already_closed = state.eq_ignore_ascii_case("CLOSED");
        let same_reason = state_reason
            .as_deref()
            .is_some_and(|current| current.eq_ignore_ascii_case(reason));
        if already_closed && !same_reason {
            return operation_failed(
                "setState",
                "GitHub cannot change why a closed issue was closed. Reopen it, then close it again.",
                None,
            );
        }
    }
    let mut body = Map::new();
    body.insert("state".into(), json!(category));
    if let Some(reason) = reason {
        body.insert("state_reason".into(), json!(reason));
    }
    let path = rest_path(&target.repository, target.number);
    match rest_write(
        "setState",
        &target.host,
        path,
        "PATCH",
        &Value::Object(body),
    )
    .await
    {
        Err(rejected) => rejected,
        Ok(_) => Dispatch::Success(Value::Null),
    }
}

async fn react(ctx: &ServiceContext, input: &IssueInput) -> Dispatch {
    let project = project(ctx, &input.project_id);
    let target = match target(
        "setReaction",
        &input.tracker,
        input.host.as_deref(),
        &input.scope,
        &input.key,
        &project.workspace_root,
    )
    .await
    {
        Err(rejected) => return rejected,
        Ok(target) => target,
    };
    let subject_id = match &input.subject_id {
        None => match verified("setReaction", &target).await {
            Err(rejected) => return rejected,
            Ok((id, _, _)) => id,
        },
        Some(comment_id) => {
            // Node ids are global, so the comment is proved to belong to this
            // issue before anything is written.
            let variables = json!({
                "owner": target.repository.owner,
                "name": target.repository.name,
                "number": target.number,
                "commentId": comment_id,
            });
            let data = match graphql(
                "setReaction",
                &target.host,
                ISSUE_COMMENT_SCOPE_QUERY,
                variables,
            )
            .await
            {
                Err(rejected) => return rejected,
                Ok(data) => data,
            };
            let expected = data
                .get("repository")
                .and_then(|repository| repository.get("issue"))
                .and_then(|issue| issue.get("id"))
                .and_then(Value::as_str);
            let node = data.get("node");
            let is_comment = node
                .and_then(|node| node.get("__typename"))
                .and_then(Value::as_str)
                == Some("IssueComment");
            let belongs = node
                .and_then(|node| node.get("issue"))
                .and_then(|issue| issue.get("id"))
                .and_then(Value::as_str);
            if expected.is_none() || !is_comment || belongs != expected {
                return operation_failed(
                    "setReaction",
                    "The comment does not belong to the selected issue.",
                    None,
                );
            }
            comment_id.clone()
        }
    };
    let Some(content) = input.content.and_then(issue_json::github_reaction) else {
        return operation_failed("setReaction", "GitHub has no such reaction.", None);
    };
    let document = if input.reacted == Some(true) {
        ADD_REACTION
    } else {
        REMOVE_REACTION
    };
    match graphql(
        "setReaction",
        &target.host,
        document,
        json!({ "subjectId": subject_id, "content": content }),
    )
    .await
    {
        Err(rejected) => rejected,
        Ok(_) => Dispatch::Success(Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_a_repository_scope_and_a_numeric_key() {
        assert!(repository("owner/repo").is_some());
        assert!(repository("owner/repo.name").is_some());
        assert!(repository("owner").is_none());
        assert!(repository("owner/..").is_none());
        assert!(repository("-owner/repo").is_none());
        assert_eq!(issue_number("12"), Some(12));
        assert_eq!(issue_number("#12"), Some(12));
        assert_eq!(issue_number("0"), None);
        assert_eq!(issue_number("ENG-12"), None);
    }

    #[test]
    fn builds_the_search_query_the_tracker_builds() {
        let input = ListInput {
            state: "open",
            involvement: Some("assigned"),
            project_id: None,
            exclude_project_ids: Vec::new(),
            host: None,
            limit: None,
            cursors: Vec::new(),
            query: Some("crash on \"save\"".to_owned()),
            labels: vec!["needs triage".to_owned()],
            assignee: Some("ada".to_owned()),
            issue_types: Vec::new(),
            states: Vec::new(),
            sort: "created",
        };
        assert_eq!(
            search_query(&input, "owner/repo", Some("ada")),
            "is:issue repo:owner/repo is:open assignee:ada label:\"needs triage\" \
assignee:\"ada\" sort:created-desc \"crash\" \"on\" \"\\\"save\\\"\""
        );
        let all = ListInput {
            involvement: Some("all"),
            query: None,
            labels: Vec::new(),
            assignee: None,
            state: "all",
            sort: "updated",
            ..input
        };
        assert_eq!(
            search_query(&all, "owner/repo", Some("ada")),
            "is:issue repo:owner/repo sort:updated-desc"
        );
    }

    #[test]
    fn reads_blank_issues_from_a_config_file() {
        assert_eq!(
            blank_issues_enabled("blank_issues_enabled: false\ncontact_links: []\n"),
            Some(false)
        );
        assert_eq!(
            blank_issues_enabled("# a comment\nblank_issues_enabled: true\n"),
            Some(true)
        );
        assert_eq!(blank_issues_enabled("contact_links: []\n"), None);
        assert_eq!(
            blank_issues_enabled("blank_issues_enabled: # unset\n"),
            None
        );
    }

    #[test]
    fn keys_a_listing_cursor_by_host_and_scope() {
        assert_eq!(
            cursor_key("github.com", "owner/repo"),
            "github.com owner/repo"
        );
    }

    #[tokio::test]
    async fn refuses_a_tracker_it_cannot_read_and_linked_threads() {
        let dir = std::env::temp_dir();
        let ctx = ServiceContext {
            state_dir: dir.clone(),
            workspace_root: dir,
            granted_scopes: Vec::new(),
        };
        let linear = dispatch(
            &ctx,
            "issues.detail",
            &json!({
                "projectId": "p1",
                "tracker": "linear",
                "scope": "ENG",
                "key": "ENG-12",
            }),
        )
        .await;
        let Dispatch::Failure(error) = linear else {
            panic!("expected a refusal");
        };
        assert_eq!(error["reason"], json!("tracker-unsupported"));
        assert_eq!(error["tracker"], json!("linear"));
        let threads = dispatch(
            &ctx,
            "issues.linkedThreads",
            // A thread link names the host itself and no project.
            &json!({
                "tracker": "github",
                "host": "github.com",
                "scope": "owner/repo",
                "key": "12",
            }),
        )
        .await;
        let Dispatch::Failure(error) = threads else {
            panic!("expected a refusal");
        };
        assert_eq!(error["reason"], json!("tracker-unsupported"));
        assert!(error.get("tracker").is_none());
    }

    #[tokio::test]
    async fn refuses_an_update_with_nothing_in_it() {
        let dir = std::env::temp_dir();
        let ctx = ServiceContext {
            state_dir: dir.clone(),
            workspace_root: dir,
            granted_scopes: Vec::new(),
        };
        let empty = dispatch(
            &ctx,
            "issues.update",
            &json!({
                "projectId": "p1",
                "tracker": "github",
                "scope": "owner/repo",
                "key": "12",
            }),
        )
        .await;
        let Dispatch::Failure(error) = empty else {
            panic!("expected a refusal");
        };
        assert_eq!(error["operation"], json!("update"));
        assert_eq!(
            error["detail"],
            json!("An update needs at least one field.")
        );
    }
}
