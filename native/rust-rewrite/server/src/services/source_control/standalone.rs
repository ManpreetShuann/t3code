//! The seam the two standalone issue trackers, Linear and Jira, are served
//! through.
//!
//! A standalone tracker is not a git host: it is reached with the credential
//! `issueTrackers.connect` saved rather than a checkout's, and a project opts
//! into it by binding one of its scopes. This module does what
//! `apps/server/src/issue/IssueService.ts` does around a driver: it decodes the
//! `issues.*` payload, resolves which project and scope serve the reference,
//! refuses a write outside the project's own scopes, checks the tracker's
//! capabilities, and turns the driver's one failure shape into the two issue
//! errors the contract has. The drivers themselves are `linear` and `jira`.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value, json};

use super::transport::ToolFailure;
use super::{Decoded, Payload, invalid_payload, jira, linear, trackers};
use crate::services::{Dispatch, ServiceContext};

const MAX_KEY: usize = 256;
const MAX_SCOPE: usize = 512;
const MAX_CURSOR: usize = 4_096;
const MAX_TITLE: usize = 1_024;
const MAX_BODY: usize = 65_536;
const MAX_QUERY: usize = 320;
/// `DEFAULT_LIST_LIMIT` in `IssueService`.
pub const DEFAULT_LIST_LIMIT: i64 = 50;

pub const REACTION_CONTENTS: [&str; 8] = [
    "thumbs-up",
    "thumbs-down",
    "laugh",
    "hooray",
    "confused",
    "heart",
    "rocket",
    "eyes",
];

/// Why a tracker request did not answer, as the original's `IssueTrackerError`
/// reports it. The service turns it into one of the contract's two errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    MissingTool,
    Unauthenticated,
    RateLimited,
    NotFound,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Refusal {
    pub reason: Reason,
    pub detail: String,
}

pub fn refuse(reason: Reason, detail: impl Into<String>) -> Refusal {
    Refusal {
        reason,
        detail: detail.into(),
    }
}

/// A tool that is not installed is a missing tool, as the original reports it;
/// anything else leaves the tracker out of reach.
pub fn unreachable(failure: &ToolFailure, detail: &str) -> Refusal {
    if matches!(failure, ToolFailure::Missing { .. }) {
        refuse(Reason::MissingTool, failure.detail())
    } else {
        refuse(Reason::Failed, detail)
    }
}

pub fn failed(detail: impl Into<String>) -> Refusal {
    refuse(Reason::Failed, detail)
}

pub type Answer<T> = Result<T, Refusal>;

impl Refusal {
    /// `trackerDetail`: a tracker may fail with no words; the wire carries some.
    fn detail(&self) -> String {
        let trimmed = self.detail.trim();
        if trimmed.is_empty() {
            "The issue tracker request failed.".to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    /// Whether the whole tracker is unusable, not just this request.
    fn unusable(&self) -> bool {
        matches!(self.reason, Reason::MissingTool | Reason::Unauthenticated)
    }
}

/// `IssueUnavailableError`: the tracker cannot be read at all here.
pub fn unavailable(reason: &str, tracker: Option<&str>) -> Dispatch {
    let mut error = json!({ "_tag": "IssueUnavailableError", "reason": reason });
    if let Some(tracker) = tracker {
        error["tracker"] = json!(tracker);
    }
    Dispatch::Failure(error)
}

/// `IssueOperationError`: one request failed.
pub fn operation_failed(
    operation: &str,
    detail: impl Into<String>,
    reason: Option<&str>,
) -> Dispatch {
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

/// `toIssueError`: a driver failure as the client sees it.
fn issue_error(operation: &str, tracker: &str, refusal: &Refusal) -> Dispatch {
    match refusal.reason {
        Reason::MissingTool => unavailable("tool-missing", Some(tracker)),
        Reason::Unauthenticated => unavailable("unauthenticated", Some(tracker)),
        Reason::NotFound => operation_failed(operation, refusal.detail(), Some("not-found")),
        Reason::RateLimited => operation_failed(operation, refusal.detail(), Some("rate-limited")),
        Reason::Failed => operation_failed(operation, refusal.detail(), None),
    }
}

/// `readOnly`: the reference is served by the project but is not one of its own
/// scopes, so nothing may be written through it.
fn read_only(operation: &str) -> Dispatch {
    operation_failed(
        operation,
        "This issue belongs to a repository outside the selected project and cannot be changed from here.",
        Some("read-only"),
    )
}

/// `unsupported`: the tracker has no such feature at all.
fn unsupported(operation: &str, what: &str) -> Dispatch {
    operation_failed(
        operation,
        format!("This tracker does not support {what}."),
        None,
    )
}

/// One tracker's fixed description: how it is reached and what it can do.
pub struct Driver {
    pub tracker: &'static str,
    /// Where the tracker is served from; what an issue's `host` carries.
    pub host: &'static str,
    pub capabilities: Value,
}

pub fn driver(tracker: &str) -> Option<Driver> {
    match tracker {
        trackers::LINEAR => Some(Driver {
            tracker: trackers::LINEAR,
            host: linear::HOST,
            capabilities: linear::capabilities(),
        }),
        trackers::JIRA => Some(Driver {
            tracker: trackers::JIRA,
            host: jira::HOST,
            capabilities: jira::capabilities(),
        }),
        _ => None,
    }
}

fn capability(capabilities: &Value, name: &str) -> bool {
    capabilities
        .get(name)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Everything a driver needs to serve one reference: the credential, where the
/// tracker is, and which container the read is in.
pub struct Session {
    pub tracker: &'static str,
    pub host: &'static str,
    pub scope: String,
    pub token: String,
    pub fields: BTreeMap<String, String>,
}

/// The project a read is served through. The lane is one project, as the rest of
/// this family models it: the id the client names, titled by the workspace it is
/// checked out in.
struct Project {
    id: String,
    title: String,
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
    }
}

/// The scopes a project bound on one tracker, in binding order.
fn bound_scopes(
    state_dir: &Path,
    project_id: &str,
    tracker: &str,
) -> (Vec<String>, Option<String>) {
    match trackers::project_binding(state_dir, project_id) {
        Some(binding) if binding.tracker == tracker => (binding.scopes, binding.account_id),
        _ => (Vec::new(), None),
    }
}

/// `requireProject`, for a standalone tracker: which account serves the
/// reference, and whether the reference is one of the project's own scopes.
/// A project with no binding for the tracker still serves it, with the
/// tracker's first account, as `requireStandaloneProject` has it.
fn resolve_for(
    ctx: &ServiceContext,
    driver: &Driver,
    project_id: &str,
    host: Option<&str>,
    scope: &str,
) -> Result<(Session, bool), Dispatch> {
    let wanted = host.map(|host| host.trim().to_ascii_lowercase());
    if wanted.as_deref().is_some_and(|host| host != driver.host) {
        return Err(unavailable("tracker-unsupported", None));
    }
    let (scopes, account_id) = bound_scopes(&ctx.state_dir, project_id, driver.tracker);
    let scope = scope.trim().to_owned();
    // With a binding, the reference is writable only when it names one of the
    // project's own scopes; with none, the project serves its references with
    // the tracker's first account and the tracker decides what it may change.
    let writable = if scopes.is_empty() {
        true
    } else {
        scopes
            .iter()
            .any(|bound| bound.eq_ignore_ascii_case(&scope))
    };
    let Some(credential) =
        trackers::credential(&ctx.state_dir, driver.tracker, account_id.as_deref())
    else {
        return Err(unavailable("unauthenticated", Some(driver.tracker)));
    };
    Ok((
        Session {
            tracker: driver.tracker,
            host: driver.host,
            scope,
            token: credential.token,
            fields: credential.fields,
        },
        writable,
    ))
}

// ------------------------------------------------------------------ payloads

/// A lower-case tracker kind, as `IssueTrackerKind` spells it.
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

/// `IssueScopeRef` and `IssueRef`: everything that addresses a scope or an issue.
pub struct Ref {
    pub project_id: String,
    pub host: Option<String>,
    pub scope: String,
    pub key: String,
}

fn issue_ref(tag: &str, payload: &Value, with_key: bool) -> Decoded<Ref> {
    let fields = Payload::new(tag, payload)?;
    Ok(Ref {
        project_id: bounded(&fields, "projectId", MAX_KEY)?,
        host: {
            // Checked here, though the driver it names is already picked.
            kind(&fields, "tracker")?;
            fields.optional_trimmed("host")?
        },
        scope: bounded(&fields, "scope", MAX_SCOPE)?,
        key: if with_key {
            bounded(&fields, "key", MAX_KEY)?
        } else {
            String::new()
        },
    })
}

/// `IssueCandidatesInput`.
pub struct CandidatesInput {
    pub kind: Option<&'static str>,
    pub query: Option<String>,
    pub offset: Option<i64>,
}

/// `IssueCreateInput`.
pub struct CreateInput {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub issue_type: Option<String>,
}

/// `IssueUpdateInput`: every field optional, only the present ones written.
pub struct UpdateInput {
    pub title: Option<String>,
    pub body: Option<String>,
    pub labels: Option<Vec<String>>,
    pub assignees: Option<Vec<String>>,
}

/// `IssueReactionInput`.
pub struct ReactionInput {
    pub subject_id: Option<String>,
    pub content: &'static str,
    pub reacted: bool,
}

/// `IssueListInput`.
pub struct ListInput {
    pub state: &'static str,
    pub involvement: &'static str,
    pub project_id: Option<String>,
    pub exclude_project_ids: Vec<String>,
    pub host: Option<String>,
    pub limit: i64,
    pub cursors: Option<Vec<(String, String)>>,
    pub query: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub assignee_id: Option<String>,
    pub issue_types: Vec<String>,
    pub states: Vec<String>,
    pub sort: &'static str,
    /// The signed-in account a narrowed listing compares against, read once per
    /// tracker account before the scopes are listed.
    pub viewer: Option<String>,
}

impl ListInput {
    /// `jiraInvolvement`: the one involvement Jira answers itself.
    pub fn jira_involvement(&self) -> Option<&'static str> {
        (self.involvement == "assigned-or-authored").then_some(self.involvement)
    }

    /// What the drivers see: `assigned-or-authored` is Jira's own, so every
    /// other tracker reads it as `all`.
    pub fn involvement(&self) -> &'static str {
        if self.involvement == "assigned-or-authored" {
            "all"
        } else {
            self.involvement
        }
    }
}

fn list_input(tag: &str, payload: &Value) -> Decoded<ListInput> {
    let fields = Payload::new(tag, payload)?;
    Ok(ListInput {
        state: fields.required_literal("state", &["all", "open", "closed"])?,
        involvement: fields
            .literal(
                "involvement",
                &[
                    "all",
                    "assigned",
                    "authored",
                    "mentioned",
                    "assigned-or-authored",
                ],
            )?
            .unwrap_or("all"),
        project_id: fields.optional_trimmed("projectId")?,
        exclude_project_ids: fields
            .trimmed_list("excludeProjectIds", 1_000, MAX_KEY)?
            .unwrap_or_default(),
        host: fields.optional_trimmed("host")?,
        limit: fields
            .integer("limit", 1, 200)?
            .unwrap_or(DEFAULT_LIST_LIMIT),
        cursors: fields.record("cursors", MAX_CURSOR)?,
        query: fields.optional_trimmed("query")?,
        labels: fields.trimmed_list("labels", 20, 200)?.unwrap_or_default(),
        assignee: fields.optional_trimmed("assignee")?,
        assignee_id: fields.optional_trimmed("assigneeId")?,
        issue_types: fields
            .trimmed_list("issueTypes", 20, 200)?
            .unwrap_or_default(),
        states: fields.trimmed_list("states", 20, 200)?.unwrap_or_default(),
        sort: fields
            .literal("sort", &["updated", "created"])?
            .unwrap_or("updated"),
        viewer: None,
    })
}

/// `jiraOnly`: a listing narrowed by something only Jira answers reads no other
/// tracker's scopes.
pub fn narrows_to_jira(payload: &Value) -> bool {
    let Ok(input) = list_input("issues.list", payload) else {
        return false;
    };
    narrows_to_jira_fields(
        &input.issue_types,
        &input.states,
        input.assignee_id.as_deref(),
        Some(input.involvement),
    )
}

/// The same question of a listing the git-host family has already decoded, so
/// both sides of a merged listing agree on which trackers it covers.
pub fn narrows_to_jira_fields(
    issue_types: &[String],
    states: &[String],
    assignee_id: Option<&str>,
    involvement: Option<&str>,
) -> bool {
    !issue_types.is_empty()
        || !states.is_empty()
        || assignee_id.is_some()
        || involvement == Some("assigned-or-authored")
}

// ------------------------------------------------------------------ dispatch

/// The `issues.*` methods of a standalone tracker. `None` leaves the tag to the
/// git-host driver: another tracker, `issues.list` (which merges both) and
/// `issues.linkedThreads` (whose links live in the orchestration database).
pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let tracker = payload
        .get("tracker")
        .and_then(Value::as_str)
        .map(str::trim)?;
    let driver = driver(tracker)?;
    if !matches!(
        tag,
        "issues.detail"
            | "issues.comments"
            | "issues.templates"
            | "issues.candidates"
            | "issues.create"
            | "issues.comment"
            | "issues.update"
            | "issues.setState"
            | "issues.react"
    ) {
        return None;
    }
    Some(read(ctx, &driver, tag, payload).await)
}

/// Decodes the reference, resolves the project, checks what the tracker and the
/// account may do, and runs the method.
async fn read(ctx: &ServiceContext, driver: &Driver, tag: &str, payload: &Value) -> Dispatch {
    let with_key = !matches!(
        tag,
        "issues.templates" | "issues.candidates" | "issues.create"
    );
    let reference = match issue_ref(tag, payload, with_key) {
        Err(message) => return invalid_payload(tag, message),
        Ok(reference) => reference,
    };
    let operation = operation_of(tag);
    let (session, writable) = match resolve_for(
        ctx,
        driver,
        &reference.project_id,
        reference.host.as_deref(),
        &reference.scope,
    ) {
        Err(rejected) => return rejected,
        Ok(resolved) => resolved,
    };
    let writes = matches!(
        tag,
        "issues.create" | "issues.comment" | "issues.update" | "issues.setState" | "issues.react"
    );
    if writes && !writable {
        return read_only(operation);
    }
    let project = project(ctx, &reference.project_id);
    let fields = match Payload::new(tag, payload) {
        Err(message) => return invalid_payload(tag, message),
        Ok(fields) => fields,
    };
    match tag {
        "issues.detail" => match call_detail(&session, &reference.key).await {
            Err(refusal) => issue_error(operation, driver.tracker, &refusal),
            Ok(mut detail) => {
                detail.insert("tracker".into(), json!(session.tracker));
                detail.insert("host".into(), json!(session.host));
                detail.insert("scope".into(), json!(session.scope));
                detail.insert("projectId".into(), json!(project.id));
                detail.insert("projectTitle".into(), json!(project.title));
                detail.insert("writable".into(), json!(writable));
                detail.insert("capabilities".into(), driver.capabilities.clone());
                Dispatch::Success(Value::Object(detail))
            }
        },
        "issues.comments" => {
            let cursor = match bounded(&fields, "cursor", MAX_CURSOR) {
                Err(message) => return invalid_payload(tag, message),
                Ok(cursor) => cursor,
            };
            answer(
                operation,
                driver.tracker,
                call_comments(&session, &reference.key, &cursor).await,
            )
        }
        "issues.templates" => {
            if !capability(&driver.capabilities, "templates") {
                return unsupported(operation, "issue templates");
            }
            answer(operation, driver.tracker, call_templates(&session).await)
        }
        "issues.candidates" => {
            if !capability(&driver.capabilities, "labels")
                && !capability(&driver.capabilities, "assignees")
            {
                return unsupported(operation, "labels or assignees");
            }
            let input = match candidates_input(&fields) {
                Err(message) => return invalid_payload(tag, message),
                Ok(input) => input,
            };
            answer(
                operation,
                driver.tracker,
                call_candidates(&session, &input).await,
            )
        }
        "issues.create" => {
            if !capability(&driver.capabilities, "create") {
                return unsupported(operation, "filing issues");
            }
            let input = match create_input(&fields) {
                Err(message) => return invalid_payload(tag, message),
                Ok(input) => input,
            };
            answer(
                operation,
                driver.tracker,
                call_create(&session, &input).await,
            )
        }
        "issues.comment" => {
            let body = match fields.text("body", MAX_BODY) {
                Err(message) => return invalid_payload(tag, message),
                Ok(None) => {
                    return invalid_payload(
                        tag,
                        "Invalid issues.comment payload: `body` must be a comment body.",
                    );
                }
                Ok(Some(body)) => body,
            };
            let audience = match fields.literal("audience", &["internal", "public"]) {
                Err(message) => return invalid_payload(tag, message),
                Ok(audience) => audience,
            };
            if body.trim().is_empty() {
                return operation_failed(operation, "A comment needs some text.", None);
            }
            if audience == Some("internal") && !capability(&driver.capabilities, "internalComments")
            {
                return unsupported(operation, "internal notes");
            }
            if !capability(&driver.capabilities, "comment") {
                return unsupported(operation, "comments");
            }
            answer(
                operation,
                driver.tracker,
                call_comment(&session, &reference.key, &body, audience).await,
            )
        }
        "issues.update" => {
            let input = match update_input(&fields) {
                Err(message) => return invalid_payload(tag, message),
                Ok(input) => input,
            };
            let wants_words = input.title.is_some() || input.body.is_some();
            if !wants_words && input.labels.is_none() && input.assignees.is_none() {
                return operation_failed(operation, "Nothing to change.", None);
            }
            if wants_words && !capability(&driver.capabilities, "edit") {
                return unsupported(operation, "editing the title or body");
            }
            if input.labels.is_some() && !capability(&driver.capabilities, "labels") {
                return unsupported(operation, "labels");
            }
            if input.assignees.is_some() && !capability(&driver.capabilities, "assignees") {
                return unsupported(operation, "assignees");
            }
            answer(
                operation,
                driver.tracker,
                call_update(&session, &reference.key, &input).await,
            )
        }
        "issues.setState" => {
            let state = match bounded(&fields, "state", 200) {
                Err(message) => return invalid_payload(tag, message),
                Ok(state) => state,
            };
            answer(
                operation,
                driver.tracker,
                call_set_state(&session, &reference.key, &state).await,
            )
        }
        _ => {
            if !capability(&driver.capabilities, "reactions") {
                return unsupported(operation, "reactions");
            }
            let input = match reaction_input(&fields) {
                Err(message) => return invalid_payload(tag, message),
                Ok(input) => input,
            };
            answer(
                operation,
                driver.tracker,
                call_react(&session, &reference.key, &input).await,
            )
        }
    }
}

/// The operation an `IssueOperationError` names, as `IssueService` names it.
fn operation_of(tag: &str) -> &'static str {
    match tag {
        "issues.detail" => "detail",
        "issues.comments" => "comments",
        "issues.templates" => "templates",
        "issues.candidates" => "candidates",
        "issues.create" => "create",
        "issues.comment" => "comment",
        "issues.update" => "update",
        "issues.setState" => "setState",
        _ => "react",
    }
}

fn answer(operation: &str, tracker: &str, result: Answer<Value>) -> Dispatch {
    match result {
        Err(refusal) => issue_error(operation, tracker, &refusal),
        Ok(value) => Dispatch::Success(value),
    }
}

fn candidates_input(fields: &Payload<'_>) -> Decoded<CandidatesInput> {
    Ok(CandidatesInput {
        kind: fields.literal("kind", &["labels", "assignees", "issue-types", "states"])?,
        query: fields
            .text("query", MAX_QUERY)?
            .map(|query| query.trim().to_owned())
            .filter(|query| !query.is_empty()),
        offset: fields.integer("offset", 0, i64::MAX)?,
    })
}

fn create_input(fields: &Payload<'_>) -> Decoded<CreateInput> {
    Ok(CreateInput {
        title: bounded(fields, "title", MAX_TITLE)?,
        body: fields.text("body", MAX_BODY)?.unwrap_or_default(),
        labels: fields.trimmed_list("labels", 50, 200)?.unwrap_or_default(),
        assignees: fields
            .trimmed_list("assignees", 25, 320)?
            .unwrap_or_default(),
        issue_type: fields.optional_trimmed("issueType")?,
    })
}

fn update_input(fields: &Payload<'_>) -> Decoded<UpdateInput> {
    Ok(UpdateInput {
        title: match fields.get("title") {
            None => None,
            Some(_) => Some(bounded(fields, "title", MAX_TITLE)?),
        },
        body: fields.text("body", MAX_BODY)?,
        labels: fields.trimmed_list("labels", 50, 200)?,
        assignees: fields.trimmed_list("assignees", 25, 320)?,
    })
}

fn reaction_input(fields: &Payload<'_>) -> Decoded<ReactionInput> {
    Ok(ReactionInput {
        subject_id: fields.optional_trimmed("subjectId")?,
        content: fields.required_literal("content", &REACTION_CONTENTS)?,
        reacted: fields
            .flag("reacted")?
            .ok_or_else(|| fields.invalid("reacted", "a boolean"))?,
    })
}

// ------------------------------------------------------- the driver's methods

async fn call_detail(session: &Session, key: &str) -> Answer<Map<String, Value>> {
    match session.tracker {
        trackers::LINEAR => linear::detail(session, key).await,
        _ => jira::detail(session, key).await,
    }
}

async fn call_comments(session: &Session, key: &str, cursor: &str) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::comments(session, key, cursor).await,
        _ => jira::comments(session, key, cursor).await,
    }
}

async fn call_templates(session: &Session) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::templates(session).await,
        _ => jira::templates(session).await,
    }
}

async fn call_candidates(session: &Session, input: &CandidatesInput) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::candidates(session, input).await,
        _ => jira::candidates(session, input).await,
    }
}

async fn call_create(session: &Session, input: &CreateInput) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::create(session, input).await,
        _ => jira::create(session, input).await,
    }
}

async fn call_comment(
    session: &Session,
    key: &str,
    body: &str,
    audience: Option<&str>,
) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::comment(session, key, body).await,
        _ => jira::comment(session, key, body, audience).await,
    }
}

async fn call_update(session: &Session, key: &str, input: &UpdateInput) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::update(session, key, input).await,
        _ => jira::update(session, key, input).await,
    }
}

async fn call_set_state(session: &Session, key: &str, state: &str) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::set_state(session, key, state).await,
        _ => jira::set_state(session, key, state).await,
    }
}

async fn call_react(session: &Session, key: &str, input: &ReactionInput) -> Answer<Value> {
    match session.tracker {
        trackers::LINEAR => linear::react(session, key, input).await,
        _ => jira::react(session, key, input).await,
    }
}

async fn call_list(session: &Session, input: &ListInput) -> Answer<(Vec<Value>, Option<String>)> {
    match session.tracker {
        trackers::LINEAR => linear::list(session, input).await,
        _ => jira::list(session, input).await,
    }
}

async fn call_viewer(session: &Session) -> Answer<String> {
    match session.tracker {
        trackers::LINEAR => linear::viewer_login(session).await,
        _ => jira::viewer_login(session).await,
    }
}

// ---------------------------------------------------------------------- list

/// Adds a project's bound standalone tracker to a listing the git-host driver
/// already answered: its tracker row, its scopes, its issues and its errors.
pub async fn merge(ctx: &ServiceContext, payload: &Value, reply: Dispatch) -> Dispatch {
    let Dispatch::Success(mut listing) = reply else {
        return reply;
    };
    let Ok(input) = list_input("issues.list", payload) else {
        return Dispatch::Success(listing);
    };
    let project_id = input.project_id.clone().unwrap_or_else(|| "project".into());
    if input.exclude_project_ids.contains(&project_id) {
        return Dispatch::Success(listing);
    }
    let project = project(ctx, &project_id);
    let Some(binding) = trackers::project_binding(&ctx.state_dir, &project.id) else {
        return Dispatch::Success(listing);
    };
    let Some(driver) = driver(&binding.tracker) else {
        return Dispatch::Success(listing);
    };
    if input
        .host
        .as_ref()
        .is_some_and(|host| !host.eq_ignore_ascii_case(driver.host))
    {
        return Dispatch::Success(listing);
    }
    if narrows_to_jira(payload) && driver.tracker != trackers::JIRA {
        return Dispatch::Success(listing);
    }
    let credential = trackers::credential(
        &ctx.state_dir,
        driver.tracker,
        binding.account_id.as_deref(),
    );
    // Every scope of the binding is read once, under the account that was bound.
    let mut trackers_row = json!({
        "tracker": driver.tracker,
        "host": driver.host,
        "projectCount": 1,
        "capabilities": driver.capabilities.clone(),
        "configured": true,
        "detail": Value::Null,
    });
    let mut scopes: Vec<Value> = Vec::new();
    let mut entries: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut next_cursors: Map<String, Value> = Map::new();
    let mut usable = false;
    let mut unusable: Option<String> = None;
    let forked = binding.scopes.len() > 1;
    for scope in &binding.scopes {
        scopes.push(json!({
            "projectId": project.id,
            "tracker": driver.tracker,
            "host": driver.host,
            "scope": scope,
        }));
        let key = cursor_key(driver.host, binding.account_id.as_deref(), scope);
        let cursor = input
            .cursors
            .as_ref()
            .map(|cursors| {
                cursors
                    .iter()
                    .find(|(named, _)| *named == key)
                    .map(|(_, cursor)| cursor.clone())
            })
            .unwrap_or(None);
        // A continuation names the scopes it wants; one not named has nothing to add.
        if input.cursors.is_some() && cursor.is_none() {
            continue;
        }
        let Some(credential) = credential.as_ref() else {
            unusable = Some("This tracker has no working credentials.".to_owned());
            errors.push(json!({
                "projectId": project.id,
                "projectTitle": project_title(&project, forked, scope),
                "message": "This tracker has no working credentials.",
            }));
            continue;
        };
        let session = Session {
            tracker: driver.tracker,
            host: driver.host,
            scope: scope.clone(),
            token: credential.token.clone(),
            fields: credential.fields.clone(),
        };
        let mut narrowed = ListInput {
            state: input.state,
            involvement: input.involvement,
            project_id: input.project_id.clone(),
            exclude_project_ids: Vec::new(),
            host: input.host.clone(),
            limit: input.limit,
            cursors: cursor.clone().map(|cursor| vec![(key.clone(), cursor)]),
            query: input.query.clone(),
            labels: input.labels.clone(),
            assignee: input.assignee.clone(),
            assignee_id: input.assignee_id.clone(),
            issue_types: input.issue_types.clone(),
            states: input.states.clone(),
            sort: input.sort,
            viewer: None,
        };
        // Only a narrowed listing compares against the signed-in account.
        if narrowed.involvement() != "all" {
            match call_viewer(&session).await {
                Err(refusal) => {
                    record(
                        &mut usable,
                        &mut unusable,
                        &mut errors,
                        &project,
                        forked,
                        scope,
                        &refusal,
                    );
                    if let Some(cursor) = cursor {
                        next_cursors.insert(key.clone(), json!(cursor));
                    }
                    continue;
                }
                Ok(login) => {
                    if let Some(viewers) = listing["viewers"].as_object_mut() {
                        viewers.insert(
                            viewer_key(driver.host, binding.account_id.as_deref()),
                            json!(login),
                        );
                    }
                    narrowed.viewer = Some(login);
                }
            }
        }
        match call_list(&session, &narrowed).await {
            Err(refusal) => {
                if let Some(cursor) = cursor {
                    next_cursors.insert(key.clone(), json!(cursor));
                }
                record(
                    &mut usable,
                    &mut unusable,
                    &mut errors,
                    &project,
                    forked,
                    scope,
                    &refusal,
                );
            }
            Ok((items, next)) => {
                usable = true;
                for item in items {
                    let mut entry = item.as_object().cloned().unwrap_or_default();
                    entry.insert("tracker".into(), json!(driver.tracker));
                    entry.insert("host".into(), json!(driver.host));
                    entry.insert("scope".into(), json!(scope));
                    entry.insert("projectId".into(), json!(project.id));
                    entry.insert("projectTitle".into(), json!(project.title));
                    entries.push(Value::Object(entry));
                }
                if let Some(next) = next {
                    next_cursors.insert(key, json!(next));
                }
            }
        }
    }
    // The host is unusable only when every read of it failed for want of a
    // credential; otherwise the failure stays its project's error.
    if !usable && let Some(detail) = unusable {
        trackers_row["configured"] = json!(false);
        trackers_row["detail"] = json!(detail);
    }
    push(&mut listing, "trackers", vec![trackers_row]);
    push(&mut listing, "scopes", scopes);
    push(&mut listing, "errors", errors);
    push(&mut listing, "entries", entries);
    if let Some(cursors) = listing["nextCursors"].as_object_mut() {
        cursors.extend(next_cursors);
    }
    // Newest first by the requested field, across every scope this answer covers.
    let field = if input.sort == "created" {
        "createdAt"
    } else {
        "updatedAt"
    };
    if let Some(entries) = listing["entries"].as_array_mut() {
        entries.sort_by(|left, right| {
            let at = |entry: &Value| entry[field].as_str().unwrap_or_default().to_owned();
            at(right).cmp(&at(left))
        });
    }
    Dispatch::Success(listing)
}

fn record(
    usable: &mut bool,
    unusable: &mut Option<String>,
    errors: &mut Vec<Value>,
    project: &Project,
    forked: bool,
    scope: &str,
    refusal: &Refusal,
) {
    if refusal.unusable() {
        *unusable = Some(refusal.detail());
    } else {
        *usable = true;
    }
    errors.push(json!({
        "projectId": project.id,
        "projectTitle": project_title(project, forked, scope),
        "message": refusal.detail(),
    }));
}

/// A multi-team binding reads several scopes; a failure names its own.
fn project_title(project: &Project, forked: bool, scope: &str) -> String {
    if forked {
        format!("{} ({scope})", project.title)
    } else {
        project.title.clone()
    }
}

fn push(listing: &mut Value, key: &str, values: Vec<Value>) {
    if values.is_empty() {
        return;
    }
    match listing.get_mut(key).and_then(Value::as_array_mut) {
        Some(existing) => existing.extend(values),
        None => {
            listing[key] = Value::Array(values);
        }
    }
}

/// `listCursorKey`: lower case, so a scope keeps its cursor whichever spelling
/// is read, and prefixed by the account when the binding named one.
fn cursor_key(host: &str, account_id: Option<&str>, scope: &str) -> String {
    let scope = scope.to_lowercase();
    match account_id {
        None => format!("{host} {scope}"),
        Some(account) => format!("{host} {account}/{scope}"),
    }
}

/// `viewerKey`: one signed-in account per tracker account.
fn viewer_key(host: &str, account_id: Option<&str>) -> String {
    match account_id {
        None => host.to_owned(),
        Some(account) => format!("{host} {account}"),
    }
}

// ------------------------------------------------------------ shared mapping

/// `IssueActor`, as every tracker's people map onto it.
pub fn actor(login: &str, name: Option<&str>, avatar: Option<&str>, is_bot: bool) -> Value {
    let mut actor = Map::new();
    if is_bot {
        actor.insert("isBot".into(), json!(true));
    }
    actor.insert("login".into(), json!(login));
    actor.insert("name".into(), name.map_or(Value::Null, |name| json!(name)));
    actor.insert(
        "avatarUrl".into(),
        avatar.map_or(Value::Null, |url| json!(url)),
    );
    Value::Object(actor)
}

/// A string field with something in it, trimmed.
pub fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// A string field as it was sent, which a body or a comment needs.
pub fn raw(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_default()
}

pub fn array(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_narrowed_to_jira_reads_no_other_tracker() {
        assert!(narrows_to_jira(
            &json!({ "state": "open", "issueTypes": ["Bug"] })
        ));
        assert!(narrows_to_jira(
            &json!({ "state": "open", "involvement": "assigned-or-authored" })
        ));
        assert!(narrows_to_jira(
            &json!({ "state": "open", "assigneeId": "5b10a2" })
        ));
        assert!(!narrows_to_jira(
            &json!({ "state": "open", "involvement": "assigned" })
        ));
    }

    #[test]
    fn a_cursor_names_its_account_only_when_the_binding_did() {
        assert_eq!(cursor_key("linear.app", None, "ENG"), "linear.app eng");
        assert_eq!(
            cursor_key("linear.app", Some("a1"), "ENG"),
            "linear.app a1/eng"
        );
        assert_eq!(viewer_key("linear.app", None), "linear.app");
        assert_eq!(viewer_key("linear.app", Some("a1")), "linear.app a1");
    }

    #[test]
    fn a_driver_failure_becomes_the_error_its_reason_names() {
        let unauthenticated = issue_error(
            "detail",
            "linear",
            &refuse(Reason::Unauthenticated, "Linear rejected the API key."),
        );
        match unauthenticated {
            Dispatch::Failure(error) => {
                assert_eq!(error["_tag"], "IssueUnavailableError");
                assert_eq!(error["reason"], "unauthenticated");
                assert_eq!(error["tracker"], "linear");
            }
            _ => panic!("a refusal fails"),
        }
        match issue_error("detail", "jira", &refuse(Reason::NotFound, "")) {
            Dispatch::Failure(error) => {
                assert_eq!(error["_tag"], "IssueOperationError");
                assert_eq!(error["reason"], "not-found");
                // A tracker that said nothing still carries words on the wire.
                assert_eq!(error["detail"], "The issue tracker request failed.");
            }
            _ => panic!("a refusal fails"),
        }
    }
}
