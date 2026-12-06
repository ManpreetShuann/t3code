//! GitHub's answers turned into the shapes `packages/contracts/src/pullRequest.ts` declares.
//!
//! Every function here mirrors one in
//! `packages/source-control-github/src/server/gitHubPullRequestJson.ts` or, for the check rollup
//! and the change breakdown, in `packages/source-control-core/src/server/pullRequestChecks.ts`
//! and `packages/shared/src/changedFileKind.ts`.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::decode::trim_js;

/// `trimmed`: a non-blank trimmed string, or nothing.
pub fn trimmed(value: Option<&Value>) -> Option<String> {
    let text = trim_js(value?.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

fn text(raw: &Value, key: &str) -> Option<String> {
    trimmed(raw.get(key))
}

/// `Schema.NullOr(Schema.String)`: a trimmed string or JSON null.
fn nullable(raw: &Value, key: &str) -> Value {
    text(raw, key).map_or(Value::Null, Value::String)
}

fn number(raw: &Value, key: &str) -> Option<u64> {
    raw.get(key)?.as_u64()
}

fn count(raw: &Value, key: &str) -> u64 {
    number(raw, key).unwrap_or(0)
}

fn flag(raw: &Value, key: &str) -> Option<bool> {
    raw.get(key)?.as_bool()
}

/// `nodesOf`: the non-null nodes of a GraphQL connection.
pub fn nodes(connection: Option<&Value>) -> Vec<&Value> {
    connection
        .and_then(|value| value.get("nodes"))
        .and_then(Value::as_array)
        .map(|items| items.iter().filter(|item| !item.is_null()).collect())
        .unwrap_or_default()
}

/// `nextCursorOf`: GitHub returns `endCursor` even on the last page, so `hasNextPage` decides.
pub fn next_cursor(connection: Option<&Value>) -> Option<String> {
    let page = connection?.get("pageInfo")?;
    (flag(page, "hasNextPage") == Some(true)).then(|| text(page, "endCursor"))?
}

/// `toActor`: a `PullRequestActor`, or null when GitHub names nobody.
pub fn actor(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Value::Null;
    };
    let Some(login) = text(raw, "login") else {
        return Value::Null;
    };
    let mut built = Map::new();
    if raw.get("__typename").and_then(Value::as_str) == Some("Bot") {
        built.insert("isBot".to_owned(), json!(true));
    }
    built.insert("login".to_owned(), json!(login));
    built.insert("name".to_owned(), nullable(raw, "name"));
    built.insert("avatarUrl".to_owned(), nullable(raw, "avatarUrl"));
    Value::Object(built)
}

/// `toRequestedTeam`: a team reviewer, which travels under `combinedSlug` so it cannot collide
/// with a person's login.
pub fn requested_team(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|value| value.get("combinedSlug").is_some()) else {
        return Value::Null;
    };
    let Some(login) = text(raw, "combinedSlug") else {
        return Value::Null;
    };
    json!({
        "login": login,
        "name": nullable(raw, "teamName"),
        "avatarUrl": nullable(raw, "teamAvatarUrl"),
    })
}

/// `toCommitActor`: an unlinked signature keeps its name or email so co-authors stay visible.
fn commit_actor(raw: &Value) -> Value {
    let login = raw
        .get("user")
        .and_then(|user| text(user, "login"))
        .or_else(|| text(raw, "name"))
        .or_else(|| text(raw, "email"));
    match login {
        None => Value::Null,
        Some(login) => json!({
            "login": login,
            "name": nullable(raw, "name"),
            "avatarUrl": Value::Null,
        }),
    }
}

/// `toState`: a merge time outranks the state GitHub names.
pub fn state(raw: &Value) -> &'static str {
    if text(raw, "mergedAt").is_some() {
        return "merged";
    }
    match text(raw, "state")
        .map(|value| value.to_uppercase())
        .as_deref()
    {
        Some("MERGED") => "merged",
        Some("CLOSED") => "closed",
        _ => "open",
    }
}

/// `toMergeability`.
fn mergeability(raw: &Value) -> &'static str {
    match text(raw, "mergeable")
        .map(|value| value.to_uppercase())
        .as_deref()
    {
        Some("MERGEABLE") => "mergeable",
        Some("CONFLICTING") => "conflicting",
        _ => "unknown",
    }
}

/// `toMergeMethod`.
fn merge_method(value: Option<&str>) -> Option<&'static str> {
    match value.map(str::to_uppercase).as_deref() {
        Some("MERGE") => Some("merge"),
        Some("SQUASH") => Some("squash"),
        Some("REBASE") => Some("rebase"),
        _ => None,
    }
}

/// `toReviewDecision`.
fn review_decision(value: Option<String>) -> Option<&'static str> {
    match value.map(|text| text.to_uppercase()).as_deref() {
        Some("APPROVED") => Some("approved"),
        Some("CHANGES_REQUESTED") => Some("changes-requested"),
        Some("REVIEW_REQUIRED") => Some("review-required"),
        _ => None,
    }
}

/// `toReviewDecisionWithReviews`: GitHub summarizes a listing row's decision loosely, so the
/// reviews it carries settle a request for changes the summary left out.
fn review_decision_with_reviews(raw: &Value, reviews: &[&Value]) -> Option<&'static str> {
    let summarized = review_decision(text(raw, "reviewDecision"));
    if matches!(summarized, Some("approved") | Some("changes-requested")) {
        return summarized;
    }
    let states: Vec<String> = reviews
        .iter()
        .filter(|review| flag(review, "isMinimized") != Some(true))
        .map(|review| text(review, "state").unwrap_or_default().to_uppercase())
        .collect();
    if states.iter().any(|value| value == "CHANGES_REQUESTED") {
        return Some("changes-requested");
    }
    if summarized.is_none() && states.iter().any(|value| value == "APPROVED") {
        return Some("approved");
    }
    summarized
}

/// `toLabels`.
pub fn labels(nodes: &[&Value]) -> Vec<Value> {
    nodes
        .iter()
        .filter_map(|label| {
            let name = text(label, "name")?;
            Some(json!({
                "name": name,
                "color": nullable(label, "color"),
                "description": nullable(label, "description"),
            }))
        })
        .collect()
}

/// `toCheckStatus`.
fn check_status(raw: &Value) -> &'static str {
    let status = text(raw, "status").map(|value| value.to_uppercase());
    if let Some(status) = status.as_deref()
        && status != "COMPLETED"
        && !status.is_empty()
    {
        return "pending";
    }
    let outcome = text(raw, "conclusion")
        .or_else(|| text(raw, "state"))
        .map(|value| value.to_uppercase());
    match outcome.as_deref() {
        Some("SUCCESS") => "success",
        Some("ACTION_REQUIRED") => "action-required",
        Some("FAILURE") | Some("ERROR") | Some("TIMED_OUT") | Some("STARTUP_FAILURE") => "failure",
        Some("CANCELLED") => "cancelled",
        Some("SKIPPED") => "skipped",
        Some("PENDING") | Some("EXPECTED") => "pending",
        _ => "neutral",
    }
}

/// GitHub's sentinel for a timestamp not reached yet.
const UNSET_TIMESTAMP: &str = "0001-01-01T00:00:00Z";
const STILL_RUNNING: &str = "9999-12-31T23:59:59Z";

fn real_timestamp(raw: &Value, key: &str) -> Option<String> {
    text(raw, key).filter(|at| at != UNSET_TIMESTAMP)
}

/// `rollupCheckStatuses`.
pub fn rollup_check_statuses(statuses: &[&str]) -> Option<&'static str> {
    if statuses.is_empty() {
        return None;
    }
    if statuses
        .iter()
        .any(|status| *status == "failure" || *status == "cancelled")
    {
        return Some("failing");
    }
    if statuses
        .iter()
        .any(|status| *status == "pending" || *status == "action-required")
    {
        return Some("pending");
    }
    statuses.contains(&"success").then_some("passing")
}

struct Entry {
    check: Value,
    workflow_name: Option<String>,
    at: Option<String>,
}

/// `isAtLeastAsNew`. Timestamps are compared at their own precision; jiff keeps nanoseconds, so
/// an unparsable pair falls back to the original's own string comparison.
fn at_least_as_new(candidate: Option<&String>, kept: Option<&String>) -> bool {
    let Some(candidate) = candidate else {
        return kept.is_none();
    };
    let Some(kept) = kept else { return true };
    match (
        candidate.parse::<jiff::Timestamp>(),
        kept.parse::<jiff::Timestamp>(),
    ) {
        (Ok(left), Ok(right)) => left >= right,
        _ => candidate >= kept,
    }
}

/// `PULL_REQUEST_EVENTS`: the events whose runs supersede one another.
fn is_pull_request_event(event: &str) -> bool {
    event == "pull_request" || event == "pull_request_target"
}

/// `toCheckEntries`: an unfinished run outranks a finished run of the same check, and a newer
/// pull request run supersedes the older one's cancelled checks.
fn check_entries(contexts: &[&Value]) -> Vec<Entry> {
    let lineage = |run: &Value| {
        let workflow = run
            .get("workflow")
            .and_then(|workflow| text(workflow, "id"))
            .unwrap_or_default();
        let event = text(run, "event").unwrap_or_default();
        format!("{workflow} {event}")
    };
    let mut newest: HashMap<String, u64> = HashMap::new();
    let mut note = |key: String, run_number: u64| {
        let entry = newest.entry(key).or_insert(run_number);
        if run_number > *entry {
            *entry = run_number;
        }
    };
    for context in contexts {
        let Some(run) = context.get("workflowRun").filter(|run| !run.is_null()) else {
            continue;
        };
        let event = text(run, "event").unwrap_or_default();
        if !is_pull_request_event(&event) {
            continue;
        }
        let run_number = count(run, "runNumber");
        let name = text(context, "name").unwrap_or_default();
        note(lineage(run), run_number);
        note(format!("{} {name}", lineage(run)), run_number);
    }
    contexts
        .iter()
        .filter_map(|context| {
            let name = text(context, "name").or_else(|| text(context, "context"))?;
            let status = check_status(context);
            let run = context.get("workflowRun").filter(|run| !run.is_null());
            if status == "cancelled"
                && let Some(run) = run
            {
                // Branch protection names required checks, so only a newer same-name check
                // replaces one.
                let replaced_by = if flag(context, "isRequired") == Some(true) {
                    format!("{} {name}", lineage(run))
                } else {
                    lineage(run)
                };
                let run_number = count(run, "runNumber");
                if run_number < newest.get(&replaced_by).copied().unwrap_or(run_number) {
                    return None;
                }
            }
            let mut check = Map::new();
            check.insert("name".to_owned(), json!(name));
            check.insert("status".to_owned(), json!(status));
            check.insert("description".to_owned(), nullable(context, "description"));
            check.insert(
                "url".to_owned(),
                text(context, "detailsUrl")
                    .or_else(|| text(context, "targetUrl"))
                    .map_or(Value::Null, Value::String),
            );
            if let Some(required) = flag(context, "isRequired") {
                check.insert("required".to_owned(), json!(required));
            }
            Some(Entry {
                check: Value::Object(check),
                workflow_name: text(context, "workflowName"),
                at: if status == "pending" {
                    Some(STILL_RUNNING.to_owned())
                } else {
                    real_timestamp(context, "completedAt")
                        .or_else(|| real_timestamp(context, "startedAt"))
                },
            })
        })
        .collect()
}

/// `sortChecks`: a failing check comes first, and the sort is stable, as `toSorted` is.
fn sort_checks(mut checks: Vec<Value>) -> Vec<Value> {
    let failing = |check: &Value| {
        matches!(
            check.get("status").and_then(Value::as_str),
            Some("failure") | Some("cancelled")
        )
    };
    checks.sort_by_key(|check| u8::from(!failing(check)));
    checks
}

/// `dedupeChecks`: a rollup repeats checks across reruns and checks carry no ids, so one is
/// identified by its workflow and name.
fn dedupe_checks(entries: Vec<Entry>) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut newest: HashMap<String, Entry> = HashMap::new();
    for entry in entries {
        let name = entry
            .check
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let key = format!(
            "{}\u{0}{name}",
            entry.workflow_name.clone().unwrap_or_default()
        );
        match newest.get(&key) {
            Some(kept) if !at_least_as_new(entry.at.as_ref(), kept.at.as_ref()) => continue,
            Some(_) => {}
            None => order.push(key.clone()),
        }
        newest.insert(key, entry);
    }
    let survivors: Vec<&Entry> = order.iter().filter_map(|key| newest.get(key)).collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for entry in &survivors {
        let name = entry
            .check
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("");
        *counts.entry(name).or_insert(0) += 1;
    }
    sort_checks(
        survivors
            .iter()
            .map(|entry| {
                let workflow = entry.workflow_name.clone().unwrap_or_default();
                let name = entry
                    .check
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if workflow.is_empty() || counts.get(name).copied().unwrap_or(0) <= 1 {
                    return entry.check.clone();
                }
                let mut renamed = entry.check.clone();
                renamed["name"] = json!(format!("{workflow} / {name}"));
                renamed
            })
            .collect(),
    )
}

/// `toCheckContexts`: flattens the workflow run a check run carries.
pub fn check_contexts(contexts: &[&Value]) -> Vec<Value> {
    contexts
        .iter()
        .map(|context| {
            let mut flat = context.as_object().cloned().unwrap_or_default();
            let run = context
                .get("checkSuite")
                .and_then(|suite| suite.get("workflowRun"))
                .filter(|run| !run.is_null())
                .cloned();
            if let Some(run) = run {
                if let Some(name) = run
                    .get("workflow")
                    .and_then(|workflow| text(workflow, "name"))
                {
                    flat.insert("workflowName".to_owned(), json!(name));
                }
                flat.insert("workflowRun".to_owned(), run);
            }
            flat.remove("checkSuite");
            Value::Object(flat)
        })
        .collect()
}

/// `toChecks`.
pub fn checks(contexts: &[&Value]) -> Vec<Value> {
    dedupe_checks(check_entries(contexts))
}

/// `isNamelessCheck`: a context with no name is not a check, but its state still counts.
fn is_nameless(context: &Value) -> bool {
    text(context, "name").is_none() && text(context, "context").is_none()
}

/// `rollupChecksState`.
pub fn rollup_checks_state(contexts: &[&Value]) -> Option<&'static str> {
    let named = checks(contexts);
    let mut statuses: Vec<&str> = named
        .iter()
        .filter_map(|check| check.get("status").and_then(Value::as_str))
        .collect();
    let nameless: Vec<&'static str> = contexts
        .iter()
        .filter(|context| is_nameless(context))
        .map(|context| check_status(context))
        .collect();
    statuses.extend(nameless);
    rollup_check_statuses(&statuses)
}

/// `rollupStates`: a listing row carries one rollup state, not the contexts behind it.
pub fn rollup_states(row: &Value) -> Vec<Value> {
    nodes(row.get("commits"))
        .iter()
        .filter_map(|commit| {
            let state = commit
                .get("commit")
                .and_then(|commit| commit.get("statusCheckRollup"))
                .filter(|rollup| !rollup.is_null())
                .and_then(|rollup| text(rollup, "state"))?;
            Some(json!({ "state": state }))
        })
        .collect()
}

/// `toStackMembership`.
pub fn stack_membership(row: &Value) -> Option<Value> {
    let stack = row.get("stack").filter(|value| !value.is_null())?;
    let entry = row.get("stackEntry").filter(|value| !value.is_null())?;
    Some(json!({
        "number": number(stack, "number")?,
        "position": number(entry, "position")?,
        "size": number(stack, "size")?,
        "base": text(stack, "baseRefName")?,
    }))
}

/// `toReviewRequestLogins` and `hasTeamReviewRequest` from a listing row's review requests.
fn review_requests(row: &Value) -> (Vec<String>, bool) {
    let mut logins = Vec::new();
    let mut team = false;
    for request in nodes(row.get("reviewRequests")) {
        let Some(reviewer) = request
            .get("requestedReviewer")
            .filter(|value| !value.is_null())
        else {
            continue;
        };
        match text(reviewer, "login") {
            Some(login) => logins.push(login),
            None => {
                if text(reviewer, "slug").is_some() || text(reviewer, "name").is_some() {
                    team = true;
                }
            }
        }
    }
    (logins, team)
}

/// Who a change request belongs to and who is looking at it, which the two big mappers stamp
/// onto every answer they build.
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

/// One `PullRequestListEntry` from a listing row.
pub fn list_entry(row: &Value, origin: &Origin<'_>) -> Option<Value> {
    let &Origin {
        provider,
        project_id,
        project_title,
        host,
        repository,
        viewer,
        observed_at,
        ..
    } = origin;
    let mut entry = Map::new();
    if let Some(stack) = stack_membership(row) {
        entry.insert("stack".to_owned(), stack);
    }
    let latest = nodes(row.get("latestReviews"));
    let (logins, team) = review_requests(row);
    let rollup = rollup_states(row);
    let rollup: Vec<&Value> = rollup.iter().collect();
    entry.insert("provider".to_owned(), json!(provider));
    entry.insert("host".to_owned(), json!(host));
    entry.insert("projectId".to_owned(), json!(project_id));
    entry.insert("projectTitle".to_owned(), json!(project_title));
    entry.insert("repository".to_owned(), json!(repository));
    entry.insert("number".to_owned(), json!(number(row, "number")?));
    entry.insert("title".to_owned(), json!(text(row, "title")?));
    entry.insert("url".to_owned(), json!(text(row, "url")?));
    entry.insert("author".to_owned(), actor(row.get("author")));
    entry.insert("headBranch".to_owned(), json!(text(row, "headRefName")?));
    entry.insert("baseBranch".to_owned(), json!(text(row, "baseRefName")?));
    entry.insert("state".to_owned(), json!(state(row)));
    entry.insert(
        "isDraft".to_owned(),
        json!(flag(row, "isDraft").unwrap_or(false)),
    );
    entry.insert("mergeability".to_owned(), json!(mergeability(row)));
    entry.insert("additions".to_owned(), json!(count(row, "additions")));
    entry.insert("deletions".to_owned(), json!(count(row, "deletions")));
    entry.insert("createdAt".to_owned(), json!(text(row, "createdAt")?));
    entry.insert("updatedAt".to_owned(), json!(text(row, "updatedAt")?));
    entry.insert("observedAt".to_owned(), json!(observed_at));
    let requested = team
        || logins
            .iter()
            .any(|login| login.eq_ignore_ascii_case(viewer));
    entry.insert("viewerReviewRequested".to_owned(), json!(requested));
    entry.insert(
        "labels".to_owned(),
        Value::Array(labels(&nodes(row.get("labels")))),
    );
    if let Some(decision) = review_decision_with_reviews(row, &latest) {
        entry.insert("reviewDecision".to_owned(), json!(decision));
    }
    if let Some(checks_state) = rollup_checks_state(&rollup) {
        entry.insert("checksState".to_owned(), json!(checks_state));
    }
    Some(Value::Object(entry))
}

/// `PullRequestPreview`.
pub fn preview(raw: &Value, project_id: &str, repository: &str, observed_at: f64) -> Option<Value> {
    let mut built = Map::new();
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(raw, "number")?));
    built.insert("title".to_owned(), json!(text(raw, "title")?));
    built.insert("url".to_owned(), json!(text(raw, "url")?));
    built.insert("author".to_owned(), actor(raw.get("author")));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert(
        "isDraft".to_owned(),
        json!(flag(raw, "isDraft").unwrap_or(false)),
    );
    built.insert("createdAt".to_owned(), json!(text(raw, "createdAt")?));
    if let Some(updated) = text(raw, "updatedAt") {
        built.insert("updatedAt".to_owned(), json!(updated));
    }
    built.insert("observedAt".to_owned(), json!(observed_at));
    Some(Value::Object(built))
}

/// `PullRequestSummary`, built from the summary read.
pub fn summary(
    raw: &Value,
    provider: &str,
    project_id: &str,
    repository: &str,
    observed_at: f64,
) -> Option<Value> {
    let rollup = rollup_states(raw);
    let rollup: Vec<&Value> = rollup.iter().collect();
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!(provider));
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(raw, "number")?));
    built.insert("title".to_owned(), json!(text(raw, "title")?));
    built.insert("url".to_owned(), json!(text(raw, "url")?));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert(
        "isDraft".to_owned(),
        json!(flag(raw, "isDraft").unwrap_or(false)),
    );
    built.insert("headBranch".to_owned(), json!(text(raw, "headRefName")?));
    built.insert("baseBranch".to_owned(), json!(text(raw, "baseRefName")?));
    built.insert("closedAt".to_owned(), nullable(raw, "closedAt"));
    built.insert("mergedAt".to_owned(), nullable(raw, "mergedAt"));
    built.insert("updatedAt".to_owned(), json!(text(raw, "updatedAt")?));
    built.insert("observedAt".to_owned(), json!(observed_at));
    built.insert("author".to_owned(), actor(raw.get("author")));
    built.insert("additions".to_owned(), json!(count(raw, "additions")));
    built.insert("deletions".to_owned(), json!(count(raw, "deletions")));
    built.insert("changedFiles".to_owned(), json!(count(raw, "changedFiles")));
    built.insert(
        "reviewDecision".to_owned(),
        review_decision(text(raw, "reviewDecision")).map_or(Value::Null, |value| json!(value)),
    );
    built.insert(
        "checksState".to_owned(),
        rollup_checks_state(&rollup).map_or(Value::Null, |value| json!(value)),
    );
    built.insert("mergeability".to_owned(), json!(mergeability(raw)));
    if let Some(head) = text(raw, "headRefOid") {
        built.insert("headSha".to_owned(), json!(head));
    }
    let auto = raw.get("autoMergeRequest");
    if let Some(auto) = auto {
        built.insert("autoMergeEnabled".to_owned(), json!(!auto.is_null()));
        if let Some(method) = merge_method(auto.get("mergeMethod").and_then(Value::as_str)) {
            built.insert("autoMergeMethod".to_owned(), json!(method));
        }
    }
    Some(Value::Object(built))
}

/// `toPullRequestActionSummary`, the summary an action reads back.
pub fn action_summary(
    raw: &Value,
    provider: &str,
    project_id: &str,
    repository: &str,
    observed_at: f64,
) -> Option<Value> {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!(provider));
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(raw, "number")?));
    built.insert("title".to_owned(), json!(text(raw, "title")?));
    built.insert("url".to_owned(), json!(text(raw, "url")?));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert(
        "isDraft".to_owned(),
        json!(flag(raw, "isDraft").unwrap_or(false)),
    );
    built.insert("headBranch".to_owned(), json!(text(raw, "headRefName")?));
    built.insert("baseBranch".to_owned(), json!(text(raw, "baseRefName")?));
    built.insert("closedAt".to_owned(), nullable(raw, "closedAt"));
    built.insert("mergedAt".to_owned(), nullable(raw, "mergedAt"));
    built.insert("updatedAt".to_owned(), json!(text(raw, "updatedAt")?));
    built.insert("observedAt".to_owned(), json!(observed_at));
    built.insert("author".to_owned(), actor(raw.get("author")));
    if let Some(head) = text(raw, "headRefOid") {
        built.insert("headSha".to_owned(), json!(head));
    }
    if let Some(auto) = raw.get("autoMergeRequest") {
        built.insert("autoMergeEnabled".to_owned(), json!(!auto.is_null()));
        if let Some(method) = merge_method(auto.get("mergeMethod").and_then(Value::as_str)) {
            built.insert("autoMergeMethod".to_owned(), json!(method));
        }
    }
    Some(Value::Object(built))
}

/// `toCanWrite` / `toCanTriage`: what a repository permission allows.
fn can_write(permission: Option<&str>) -> bool {
    matches!(permission, Some("ADMIN") | Some("MAINTAIN") | Some("WRITE"))
}

fn can_triage(permission: Option<&str>) -> bool {
    can_write(permission) || permission == Some("TRIAGE")
}

/// `IMMEDIATELY_MERGEABLE`: the merge states a merge can be run on now.
fn merges_now(status: Option<&str>) -> bool {
    matches!(status, Some("CLEAN") | Some("HAS_HOOKS") | Some("UNSTABLE"))
}

/// `CAPABILITIES`, the GitHub provider's own.
pub fn github_capabilities() -> Value {
    json!({
        "diff": true,
        "comment": true,
        "actions": [
            "merge", "ready", "draft", "close", "reopen", "delete-branch", "update-branch",
            "enable-auto-merge", "disable-auto-merge", "revert", "approve-workflows",
        ],
        "mergeMethods": ["merge", "squash", "rebase"],
        "deleteBranch": true,
        "updateMethods": ["merge", "rebase"],
        "search": true,
        "reactions": true,
        "mentions": true,
        "referenceSigils": ["#"],
        "viewedFiles": "host",
        "review": {
            "inlineComment": true,
            "rangeComment": true,
            "reply": true,
            "resolve": true,
            "verdicts": ["comment", "approve", "request-changes"],
        },
        "reviewers": { "request": true, "listCandidates": true, "searchCandidates": true },
        "edit": { "changeRequest": true, "comment": true, "maintainerEdits": true },
        "stacks": true,
        "stackActions": true,
        "stackAutoMerge": true,
        "labels": true,
        "checksAlwaysReport": true,
        "withheldFileDiff": true,
    })
}

/// `gitHubViewerPermissions`.
fn viewer_permissions(repository: &Value, pull_request: &Value) -> Value {
    let permission = repository.get("viewerPermission").and_then(Value::as_str);
    let write = can_write(permission);
    let head_repository = pull_request
        .get("headRepository")
        .filter(|value| !value.is_null());
    let delete_branch = can_write(
        head_repository
            .and_then(|repo| repo.get("viewerPermission"))
            .and_then(Value::as_str),
    ) && pull_request
        .get("headRef")
        .is_some_and(|value| !value.is_null());
    let update = flag(pull_request, "viewerCanUpdate") != Some(false);
    let did_author = flag(pull_request, "viewerDidAuthor") == Some(true);
    let update_branch = flag(pull_request, "viewerCanUpdateBranch") == Some(true);
    let auto_merge_allowed = flag(repository, "autoMergeAllowed") == Some(true);
    let merges_now = merges_now(pull_request.get("mergeStateStatus").and_then(Value::as_str));
    let mut actions: Vec<&str> = Vec::new();
    if delete_branch {
        actions.push("delete-branch");
    }
    if write {
        actions.push("merge");
        if auto_merge_allowed && !merges_now {
            actions.push("enable-auto-merge");
        }
        actions.extend(["disable-auto-merge", "revert", "approve-workflows"]);
    }
    if update {
        actions.extend(["ready", "draft", "close", "reopen"]);
    }
    if update_branch {
        actions.push("update-branch");
    }
    let mut built = Map::new();
    if write {
        built.insert("stackRebase".to_owned(), json!(true));
    }
    built.insert("actions".to_owned(), json!(actions));
    built.insert("comment".to_owned(), json!(true));
    built.insert("resolve".to_owned(), json!(write || did_author));
    built.insert(
        "verdicts".to_owned(),
        if did_author {
            json!(["comment"])
        } else {
            json!(["comment", "approve", "request-changes"])
        },
    );
    built.insert("requestReviewers".to_owned(), json!(write));
    if update_branch {
        built.insert("updateMethods".to_owned(), json!(["merge", "rebase"]));
    }
    built.insert("labels".to_owned(), json!(can_triage(permission)));
    Value::Object(built)
}

/// `PullRequestDetail` from one `PullRequestCore` answer.
pub fn detail(data: &Value, origin: &Origin<'_>) -> Option<Value> {
    let &Origin {
        provider,
        project_id,
        project_title,
        workspace_root,
        repository,
        viewer,
        observed_at,
        ..
    } = origin;
    let repository_node = data.get("repository").filter(|value| !value.is_null())?;
    let pr = repository_node
        .get("pullRequest")
        .filter(|value| !value.is_null())?;
    let contexts = nodes(pr.get("commits"))
        .first()
        .and_then(|commit| commit.get("commit"))
        .and_then(|commit| commit.get("statusCheckRollup"))
        .filter(|rollup| !rollup.is_null())
        .and_then(|rollup| rollup.get("contexts"))
        .cloned();
    let flattened = check_contexts(&nodes(contexts.as_ref()));
    let flattened: Vec<&Value> = flattened.iter().collect();
    let mut reviewers: Vec<Value> = Vec::new();
    for request in nodes(pr.get("reviewRequests")) {
        let raw = request.get("requestedReviewer");
        let person = actor(raw);
        if !person.is_null() {
            reviewers.push(person);
            continue;
        }
        let team = requested_team(raw);
        if !team.is_null() {
            reviewers.push(team);
        }
    }
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!(provider));
    built.insert("capabilities".to_owned(), github_capabilities());
    built.insert(
        "viewerPermissions".to_owned(),
        viewer_permissions(repository_node, pr),
    );
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("projectTitle".to_owned(), json!(project_title));
    built.insert("workspaceRoot".to_owned(), json!(workspace_root));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(pr, "number")?));
    built.insert("title".to_owned(), json!(text(pr, "title")?));
    built.insert(
        "body".to_owned(),
        json!(pr.get("body").and_then(Value::as_str).unwrap_or("")),
    );
    built.insert("url".to_owned(), json!(text(pr, "url")?));
    built.insert("author".to_owned(), actor(pr.get("author")));
    built.insert("state".to_owned(), json!(state(pr)));
    built.insert(
        "isDraft".to_owned(),
        json!(flag(pr, "isDraft").unwrap_or(false)),
    );
    built.insert("mergeability".to_owned(), json!(mergeability(pr)));
    built.insert("additions".to_owned(), json!(count(pr, "additions")));
    built.insert("deletions".to_owned(), json!(count(pr, "deletions")));
    built.insert("changedFiles".to_owned(), json!(count(pr, "changedFiles")));
    built.insert("headBranch".to_owned(), json!(text(pr, "headRefName")?));
    built.insert(
        "headRepositoryNameWithOwner".to_owned(),
        pr.get("headRepository")
            .filter(|value| !value.is_null())
            .and_then(|repo| text(repo, "nameWithOwner"))
            .map_or(Value::Null, Value::String),
    );
    if let Some(head) = text(pr, "headRefOid") {
        built.insert("headSha".to_owned(), json!(head));
    }
    built.insert("baseBranch".to_owned(), json!(text(pr, "baseRefName")?));
    built.insert("createdAt".to_owned(), json!(text(pr, "createdAt")?));
    built.insert("updatedAt".to_owned(), json!(text(pr, "updatedAt")?));
    built.insert("observedAt".to_owned(), json!(observed_at));
    built.insert("mergedAt".to_owned(), nullable(pr, "mergedAt"));
    if let Some(sha) = pr
        .get("mergeCommit")
        .filter(|value| !value.is_null())
        .and_then(|commit| text(commit, "oid"))
    {
        built.insert("mergeCommitSha".to_owned(), json!(sha));
    }
    let merged_by = actor(pr.get("mergedBy"));
    if !merged_by.is_null() {
        built.insert("mergedBy".to_owned(), merged_by);
    }
    built.insert("closedAt".to_owned(), nullable(pr, "closedAt"));
    built.insert("reviewers".to_owned(), Value::Array(reviewers));
    built.insert(
        "labels".to_owned(),
        Value::Array(labels(&nodes(pr.get("labels")))),
    );
    built.insert("checks".to_owned(), Value::Array(checks(&flattened)));
    built.insert(
        "mergeCapabilities".to_owned(),
        json!({
            "merge": flag(repository_node, "mergeCommitAllowed").unwrap_or(false),
            "squash": flag(repository_node, "squashMergeAllowed").unwrap_or(false),
            "rebase": flag(repository_node, "rebaseMergeAllowed").unwrap_or(false),
        }),
    );
    built.insert("viewer".to_owned(), json!(viewer));
    // The comparison only means anything while the pull request is open.
    let behind = pr
        .get("baseRef")
        .filter(|value| !value.is_null())
        .and_then(|base| base.get("compare"))
        .filter(|value| !value.is_null())
        .and_then(|compare| number(compare, "behindBy"));
    if pr.get("state").and_then(Value::as_str) == Some("OPEN") {
        if let Some(behind) = behind {
            built.insert(
                "baseComparison".to_owned(),
                json!(if behind == 0 { "up-to-date" } else { "behind" }),
            );
            built.insert("behindBy".to_owned(), json!(behind));
        } else {
            built.insert("baseComparison".to_owned(), json!("unknown"));
        }
    }
    if let Some(auto) = pr.get("autoMergeRequest") {
        built.insert("autoMergeEnabled".to_owned(), json!(!auto.is_null()));
        if let Some(method) = merge_method(auto.get("mergeMethod").and_then(Value::as_str)) {
            built.insert("autoMergeMethod".to_owned(), json!(method));
        }
    }
    if let Some(removal) = nodes(pr.get("mergeQueueRemovals"))
        .last()
        .filter(|removal| removal.get("id").is_some())
    {
        built.insert(
            "mergeQueueRemoval".to_owned(),
            json!({
                "id": text(removal, "id")?,
                "removedAt": text(removal, "createdAt")?,
                "reason": nullable(removal, "reason"),
            }),
        );
    }
    if let Some(modify) = flag(pr, "maintainerCanModify") {
        built.insert("maintainerCanModify".to_owned(), json!(modify));
    }
    Some(Value::Object(built))
}

/// `PullRequestChecks` from one `PullRequestCheckContexts` answer.
pub fn checks_result(pr: &Value, contexts: &[&Value], observed_at: f64) -> Value {
    json!({
        "observedAt": observed_at,
        "state": state(pr),
        "checks": checks(contexts),
    })
}

/// `isReviewVerdict`: whether a review with no words still says something.
fn is_review_verdict(review_state: Option<&str>) -> bool {
    matches!(
        review_state.map(str::to_uppercase).as_deref(),
        Some("APPROVED") | Some("CHANGES_REQUESTED") | Some("DISMISSED")
    )
}

/// `toComments`: issue comments and reviews in one list, oldest first. A hidden remark is left
/// out, as github.com collapses one a maintainer marked spam, off-topic or outdated.
pub fn comments(comment_nodes: &[&Value], review_nodes: &[&Value]) -> Vec<Value> {
    let mut built: Vec<Value> = comment_nodes
        .iter()
        .filter(|comment| flag(comment, "isMinimized") != Some(true))
        .filter_map(|comment| {
            Some(json!({
                "id": text(comment, "id")?,
                "kind": "issue-comment",
                "author": actor(comment.get("author")),
                "body": comment.get("body").and_then(Value::as_str).unwrap_or(""),
                "createdAt": text(comment, "createdAt")?,
                "editedAt": nullable(comment, "lastEditedAt"),
                "url": nullable(comment, "url"),
                "path": Value::Null,
                "reviewState": Value::Null,
            }))
        })
        .collect();
    for review in review_nodes {
        let submitted = text(review, "submittedAt");
        let review_state = text(review, "state");
        let body = review.get("body").and_then(Value::as_str).unwrap_or("");
        if flag(review, "isMinimized") == Some(true)
            || submitted.is_none()
            || (body.trim().is_empty() && !is_review_verdict(review_state.as_deref()))
        {
            continue;
        }
        let Some(id) = text(review, "id") else {
            continue;
        };
        built.push(json!({
            "id": id,
            "kind": "review",
            "author": actor(review.get("author")),
            "body": body,
            "createdAt": submitted,
            "editedAt": nullable(review, "lastEditedAt"),
            "url": nullable(review, "url"),
            "path": Value::Null,
            "reviewState": review_state.map_or(Value::Null, Value::String),
        }));
    }
    built.sort_by(|left, right| {
        let at = |value: &Value| {
            value
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        };
        at(left).cmp(&at(right))
    });
    built
}

/// `toCommits`.
pub fn commits(commit_nodes: &[&Value]) -> Vec<Value> {
    commit_nodes
        .iter()
        .filter_map(|node| {
            let commit = node.get("commit").filter(|value| !value.is_null())?;
            let authors: Vec<Value> = nodes(commit.get("authors"))
                .iter()
                .map(|author| commit_actor(author))
                .filter(|author| !author.is_null())
                .collect();
            Some(json!({
                "oid": text(commit, "oid")?,
                "messageHeadline": commit
                    .get("messageHeadline")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                "committedDate": text(commit, "committedDate")?,
                "authors": authors,
            }))
        })
        .collect()
}

/// `REACTION_CONTENT_BY_GITHUB` and its reverse.
pub fn reaction_content(github: &str) -> Option<&'static str> {
    match github.to_uppercase().as_str() {
        "THUMBS_UP" => Some("thumbs-up"),
        "THUMBS_DOWN" => Some("thumbs-down"),
        "LAUGH" => Some("laugh"),
        "HOORAY" => Some("hooray"),
        "CONFUSED" => Some("confused"),
        "HEART" => Some("heart"),
        "ROCKET" => Some("rocket"),
        "EYES" => Some("eyes"),
        _ => None,
    }
}

pub fn github_reaction(content: &str) -> Option<&'static str> {
    match content {
        "thumbs-up" => Some("THUMBS_UP"),
        "thumbs-down" => Some("THUMBS_DOWN"),
        "laugh" => Some("LAUGH"),
        "hooray" => Some("HOORAY"),
        "confused" => Some("CONFUSED"),
        "heart" => Some("HEART"),
        "rocket" => Some("ROCKET"),
        "eyes" => Some("EYES"),
        _ => None,
    }
}

/// `toReactions`: the viewer's own login is left out of `actors`, though `count` still holds it.
pub fn reactions(raw: &Value, viewer: &str) -> Vec<Value> {
    raw.get("reactionGroups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .filter_map(|group| {
                    let content = reaction_content(&text(group, "content")?)?;
                    let reactors = group.get("reactors");
                    let total = reactors
                        .map(|value| count(value, "totalCount"))
                        .unwrap_or(0);
                    if total == 0 {
                        return None;
                    }
                    let viewer_reacted = flag(group, "viewerHasReacted") == Some(true);
                    let actors: Vec<String> = nodes(reactors)
                        .iter()
                        .filter_map(|node| text(node, "login"))
                        .filter(|login| !(viewer_reacted && login.eq_ignore_ascii_case(viewer)))
                        .collect();
                    Some(json!({
                        "content": content,
                        "count": total,
                        "actors": actors,
                        "viewerHasReacted": viewer_reacted,
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `toThreadComment`.
pub fn thread_comment(comment: &Value, viewer: &str) -> Option<Value> {
    let author = actor(comment.get("author"));
    let can_edit = author
        .get("login")
        .and_then(Value::as_str)
        .is_some_and(|login| login.eq_ignore_ascii_case(viewer));
    let mut built = Map::new();
    built.insert("id".to_owned(), json!(text(comment, "id")?));
    built.insert("author".to_owned(), author);
    built.insert(
        "body".to_owned(),
        json!(comment.get("body").and_then(Value::as_str).unwrap_or("")),
    );
    built.insert("createdAt".to_owned(), json!(text(comment, "createdAt")?));
    built.insert("editedAt".to_owned(), nullable(comment, "lastEditedAt"));
    built.insert("url".to_owned(), nullable(comment, "url"));
    built.insert(
        "reviewUrl".to_owned(),
        comment
            .get("pullRequestReview")
            .filter(|value| !value.is_null())
            .map(|review| nullable(review, "url"))
            .unwrap_or(Value::Null),
    );
    built.insert(
        "reactions".to_owned(),
        Value::Array(reactions(comment, viewer)),
    );
    built.insert("canEdit".to_owned(), json!(can_edit));
    Some(Value::Object(built))
}

/// `toReviewThreadEntries`: one `PullRequestReviewThread` per node, hidden comments left out.
pub fn review_thread(thread: &Value, viewer: &str, can_resolve: bool) -> Option<Value> {
    let path = text(thread, "path");
    let comment_connection = thread.get("comments");
    let visible: Vec<&Value> = nodes(comment_connection)
        .into_iter()
        .filter(|comment| flag(comment, "isMinimized") != Some(true))
        .collect();
    let comments: Vec<Value> = visible
        .iter()
        .filter_map(|comment| thread_comment(comment, viewer))
        .collect();
    let total = comment_connection
        .map(|value| count(value, "totalCount"))
        .unwrap_or(comments.len() as u64);
    let mut built = Map::new();
    built.insert("id".to_owned(), json!(text(thread, "id")?));
    built.insert(
        "path".to_owned(),
        path.clone().map_or(Value::Null, Value::String),
    );
    built.insert(
        "line".to_owned(),
        number(thread, "line")
            .filter(|line| *line >= 1)
            .map_or(Value::Null, |line| json!(line)),
    );
    built.insert(
        "side".to_owned(),
        json!(
            if thread.get("diffSide").and_then(Value::as_str) == Some("LEFT") {
                "left"
            } else {
                "right"
            }
        ),
    );
    built.insert(
        "isResolved".to_owned(),
        json!(flag(thread, "isResolved").unwrap_or(false)),
    );
    built.insert(
        "isOutdated".to_owned(),
        json!(flag(thread, "isOutdated").unwrap_or(false)),
    );
    built.insert("comments".to_owned(), Value::Array(comments));
    built.insert("commentCount".to_owned(), json!(total));
    if let Some(cursor) = next_cursor(comment_connection) {
        built.insert("nextCommentsCursor".to_owned(), json!(cursor));
    }
    built.insert("canResolve".to_owned(), json!(can_resolve));
    Some(Value::Object(built))
}

/// `classifyChangedFile`: which kind a changed file is, judged from its path alone.
pub fn classify_changed_file(path: &str) -> &'static str {
    struct Patterns {
        generated_name: Regex,
        mock_name: Regex,
        mock_prefix: Regex,
        test_name: Regex,
        class_test_name: Regex,
        docs_name: Regex,
        not_docs_name: Regex,
    }
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| Patterns {
        generated_name: Regex::new(
            r"(?i)(\.generated\.|\.gen\.|\.g\.dart$|\.pb\.go$|_pb2(_grpc)?\.py$|\.pb\.(cc|h)$|\.min\.(js|css)$|\.([cm]?js|jsx|d\.[cm]?ts|css)\.map$)",
        )
        .expect("generated pattern"),
        mock_name: Regex::new(r"(?i)(\.snap$|\.(mocks?|fixtures?|stubs?|fakes?)\.[^.]+$)")
            .expect("mock pattern"),
        mock_prefix: Regex::new(r"^([Mm]ocks?|[Ff]ixtures?|[Ss]tubs?|[Ff]akes?)([-_.A-Z]|$)")
            .expect("mock prefix"),
        test_name: Regex::new(
            r"(?i)(\.(test|spec|e2e|eval|stories)\.[^.]+$|\.(test|spec)-d\.[cm]?[jt]sx?$|\.cy\.[cm]?[jt]sx?$|_(tests?|spec)\.[^.]+$|^test_.+\.py$|^conftest\.py$|^(vitest|jest)\.setup\.[^.]+$)",
        )
        .expect("test pattern"),
        class_test_name: Regex::new(r"(Tests?|Spec)\.(java|kt|kts|scala|groovy|cs|php|swift|m)$")
            .expect("class test pattern"),
        docs_name: Regex::new(r"(?i)\.(md|mdx|markdown|rst|adoc|txt)$").expect("docs pattern"),
        not_docs_name: Regex::new(
            r"(?i)^(requirements.*|constraints.*|CMakeLists|robots|llms)\.txt$",
        )
        .expect("not docs pattern"),
    });
    const GENERATED_FILES: [&str; 20] = [
        "bun.lock",
        "bun.lockb",
        "cargo.lock",
        "composer.lock",
        "deno.lock",
        "flake.lock",
        "gemfile.lock",
        "go.sum",
        "gradle.lockfile",
        "mix.lock",
        "npm-shrinkwrap.json",
        "package-lock.json",
        "packages.lock.json",
        "pipfile.lock",
        "pnpm-lock.yaml",
        "podfile.lock",
        "poetry.lock",
        "pubspec.lock",
        "uv.lock",
        "yarn.lock",
    ];
    const GENERATED_DIRS: [&str; 3] = ["__generated__", "_generated", "generated"];
    const MOCK_DIRS: [&str; 10] = [
        "__fixtures__",
        "__mocks__",
        "__snapshots__",
        "fakes",
        "fixture",
        "fixtures",
        "mock",
        "mocks",
        "stubs",
        "testdata",
    ];
    const TEST_DIRS: [&str; 9] = [
        "__tests__",
        "__test__",
        "cypress",
        "e2e",
        "evals",
        "spec",
        "specs",
        "test",
        "tests",
    ];
    // Paths come from Git, where `/` is the only separator.
    let mut segments: Vec<&str> = path.split('/').collect();
    let name = segments.pop().unwrap_or("");
    let dirs: Vec<String> = segments
        .iter()
        .map(|segment| segment.to_lowercase())
        .collect();
    let in_dir = |set: &[&str]| dirs.iter().any(|dir| set.contains(&dir.as_str()));
    if GENERATED_FILES.contains(&name.to_lowercase().as_str())
        || patterns.generated_name.is_match(name)
        || in_dir(&GENERATED_DIRS)
    {
        return "generated";
    }
    if patterns.mock_name.is_match(name)
        || patterns.mock_prefix.is_match(name)
        || in_dir(&MOCK_DIRS)
    {
        return "mocks";
    }
    if patterns.test_name.is_match(name)
        || patterns.class_test_name.is_match(name)
        || in_dir(&TEST_DIRS)
    {
        return "tests";
    }
    if patterns.docs_name.is_match(name) && !patterns.not_docs_name.is_match(name) {
        return "docs";
    }
    "code"
}

/// `summarizeChangedFiles`: a change's line counts split by what its files are.
pub fn change_breakdown(files: &[(String, u64, u64)]) -> Value {
    let mut totals: HashMap<&'static str, (u64, u64)> = HashMap::new();
    for kind in ["code", "tests", "mocks", "generated", "docs"] {
        totals.insert(kind, (0, 0));
    }
    for (path, additions, deletions) in files {
        let bucket = totals
            .get_mut(classify_changed_file(path))
            .expect("every kind has a bucket");
        bucket.0 += additions;
        bucket.1 += deletions;
    }
    let of = |kind: &str| {
        let (additions, deletions) = totals[kind];
        json!({ "additions": additions, "deletions": deletions })
    };
    json!({
        "code": of("code"),
        "tests": of("tests"),
        "mocks": of("mocks"),
        "generated": of("generated"),
        "docs": of("docs"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_actor_with_no_login_is_nobody() {
        assert_eq!(actor(Some(&json!({ "login": "  " }))), Value::Null);
        assert_eq!(actor(None), Value::Null);
    }

    #[test]
    fn a_bot_actor_is_marked_as_one() {
        let built = actor(Some(&json!({ "__typename": "Bot", "login": "dependabot" })));
        assert_eq!(built["isBot"], json!(true));
        assert_eq!(built["name"], Value::Null);
    }

    #[test]
    fn a_merge_time_outranks_the_state_github_names() {
        assert_eq!(
            state(&json!({ "state": "CLOSED", "mergedAt": "x" })),
            "merged"
        );
        assert_eq!(state(&json!({ "state": "CLOSED" })), "closed");
        assert_eq!(state(&json!({})), "open");
    }

    #[test]
    fn an_unfinished_check_is_pending_whatever_it_concluded() {
        let check = json!({ "status": "IN_PROGRESS", "conclusion": "SUCCESS" });
        assert_eq!(check_status(&check), "pending");
    }

    #[test]
    fn a_rollup_reports_failing_before_pending() {
        assert_eq!(
            rollup_check_statuses(&["pending", "failure"]),
            Some("failing")
        );
        assert_eq!(
            rollup_check_statuses(&["success", "pending"]),
            Some("pending")
        );
        assert_eq!(rollup_check_statuses(&["success"]), Some("passing"));
        assert_eq!(rollup_check_statuses(&["neutral"]), None);
        assert_eq!(rollup_check_statuses(&[]), None);
    }

    #[test]
    fn a_rerun_replaces_the_older_run_of_the_same_check() {
        let contexts = [
            json!({
                "name": "build",
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "completedAt": "2026-01-01T00:00:00Z",
                "workflowName": "ci",
            }),
            json!({
                "name": "build",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "completedAt": "2026-01-02T00:00:00Z",
                "workflowName": "ci",
            }),
        ];
        let borrowed: Vec<&Value> = contexts.iter().collect();
        let built = checks(&borrowed);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0]["status"], json!("success"));
    }

    #[test]
    fn two_workflows_sharing_a_job_name_are_told_apart() {
        let contexts = [
            json!({ "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS",
                    "completedAt": "2026-01-01T00:00:00Z", "workflowName": "ci" }),
            json!({ "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS",
                    "completedAt": "2026-01-01T00:00:00Z", "workflowName": "release" }),
        ];
        let borrowed: Vec<&Value> = contexts.iter().collect();
        let names: Vec<String> = checks(&borrowed)
            .iter()
            .map(|check| check["name"].as_str().unwrap_or("").to_owned())
            .collect();
        assert!(names.contains(&"ci / build".to_owned()));
        assert!(names.contains(&"release / build".to_owned()));
    }

    #[test]
    fn a_hidden_remark_never_reaches_a_reader() {
        let hidden = json!({ "id": "c1", "body": "spam", "createdAt": "2026-01-01T00:00:00Z",
                             "isMinimized": true });
        let shown = json!({ "id": "c2", "body": "hello", "createdAt": "2026-01-02T00:00:00Z" });
        let built = comments(&[&hidden, &shown], &[]);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0]["id"], json!("c2"));
    }

    #[test]
    fn a_bodiless_review_with_a_verdict_still_speaks() {
        let verdict = json!({ "id": "r1", "body": "", "state": "APPROVED",
                              "submittedAt": "2026-01-01T00:00:00Z" });
        let silent = json!({ "id": "r2", "body": "   ", "state": "COMMENTED",
                             "submittedAt": "2026-01-02T00:00:00Z" });
        let built = comments(&[], &[&verdict, &silent]);
        assert_eq!(built.len(), 1);
        assert_eq!(built[0]["reviewState"], json!("APPROVED"));
    }

    #[test]
    fn files_are_sorted_by_their_paths() {
        assert_eq!(classify_changed_file("src/main.rs"), "code");
        assert_eq!(classify_changed_file("Cargo.lock"), "generated");
        assert_eq!(classify_changed_file("src/a.test.ts"), "tests");
        assert_eq!(classify_changed_file("__mocks__/fs.ts"), "mocks");
        assert_eq!(classify_changed_file("docs/README.md"), "docs");
        assert_eq!(classify_changed_file("requirements.txt"), "code");
        assert_eq!(classify_changed_file("src/MockClock.ts"), "mocks");
        assert_eq!(classify_changed_file("src/Mockup.ts"), "code");
    }

    #[test]
    fn a_breakdown_adds_each_file_to_its_own_kind() {
        let built = change_breakdown(&[
            ("src/main.rs".to_owned(), 10, 2),
            ("src/main.test.rs".to_owned(), 5, 0),
            ("README.md".to_owned(), 1, 1),
        ]);
        assert_eq!(built["code"], json!({ "additions": 10, "deletions": 2 }));
        assert_eq!(built["tests"], json!({ "additions": 5, "deletions": 0 }));
        assert_eq!(built["docs"], json!({ "additions": 1, "deletions": 1 }));
        assert_eq!(built["mocks"], json!({ "additions": 0, "deletions": 0 }));
    }

    #[test]
    fn the_viewer_is_left_out_of_the_reactors_it_is_among() {
        let raw = json!({
            "reactionGroups": [{
                "content": "THUMBS_UP",
                "viewerHasReacted": true,
                "reactors": { "totalCount": 2, "nodes": [{ "login": "me" }, { "login": "you" }] },
            }],
        });
        let built = reactions(&raw, "me");
        assert_eq!(built.len(), 1);
        assert_eq!(built[0]["count"], json!(2));
        assert_eq!(built[0]["actors"], json!(["you"]));
    }

    #[test]
    fn a_later_page_is_only_reported_when_github_says_there_is_one() {
        let more = json!({ "pageInfo": { "hasNextPage": true, "endCursor": "c" } });
        assert_eq!(next_cursor(Some(&more)), Some("c".to_owned()));
        let last = json!({ "pageInfo": { "hasNextPage": false, "endCursor": "c" } });
        assert_eq!(next_cursor(Some(&last)), None);
    }
}
