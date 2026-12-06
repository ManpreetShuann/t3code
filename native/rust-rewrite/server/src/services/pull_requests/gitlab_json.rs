//! GitLab merge requests as `glab api` answers them, shaped into the contract's own replies.
//!
//! The GitHub driver's `convert` module is the authority on every shape here; this module answers
//! the same keys from GitLab's own fields. REST enums are read as plain strings and normalized, so
//! a GitLab release that adds a state never fails a whole payload.

use serde_json::{Map, Value, json};

use crate::services::source_control::gitlab::shared::{
    actor, array, award_content, field, labels, option_string, trimmed,
};

/// `MAX_PAGE_SIZE`: GitLab's ceiling on `per_page`.
pub const PAGE_SIZE: usize = 100;

/// `CAPABILITIES` of `GitLabPullRequestProvider`.
pub fn capabilities() -> Value {
    json!({
        "diff": true,
        "comment": true,
        "actions": ACTIONS,
        "mergeMethods": ["merge", "squash", "rebase"],
        "deleteBranch": true,
        // GitLab has no merge-target-into-source operation.
        "updateMethods": ["rebase"],
        "search": true,
        "reactions": true,
        "mentions": true,
        "referenceSigils": ["#", "!"],
        // GitLab's viewed marks live in browser-local storage.
        "viewedFiles": "environment",
        "review": {
            "inlineComment": true,
            "rangeComment": true,
            "reply": true,
            "resolve": true,
            "verdicts": ["comment", "approve", "request-changes"],
        },
        "reviewers": { "request": true, "listCandidates": true, "searchCandidates": true },
        "labels": true,
        "edit": { "changeRequest": true, "comment": true, "maintainerEdits": true },
        "withheldFileDiff": true,
    })
}

/// `definition.changeRequestActions`, in the order the definition lists them.
pub const ACTIONS: [&str; 10] = [
    "merge",
    "ready",
    "draft",
    "close",
    "reopen",
    "update-branch",
    "enable-auto-merge",
    "disable-auto-merge",
    "revert",
    "delete-branch",
];

/// `MERGE_ACTIONS`: the actions `user.can_merge` answers for. Rebasing writes to the source
/// branch rather than to the target, so it is not literally the same permission, but GitLab
/// reports nothing narrower and someone it will not let land this change has no business
/// rewriting its branch either.
const MERGE_ACTIONS: [&str; 5] = [
    "merge",
    "update-branch",
    "enable-auto-merge",
    "disable-auto-merge",
    "revert",
];

/// `gitLabViewerPermissions`. Authors may close, reopen and change draft state whatever their
/// role, and REST omits authorship, so those actions are always offered.
pub fn viewer_permissions(
    can_merge: bool,
    can_delete_branch: bool,
    maintainer_edits: Option<bool>,
    can_edit_labels: bool,
) -> Value {
    let actions: Vec<&str> = ACTIONS
        .iter()
        .copied()
        .filter(|action| {
            if *action == "delete-branch" {
                can_delete_branch
            } else {
                !MERGE_ACTIONS.contains(action) || can_merge
            }
        })
        .collect();
    let mut built = Map::new();
    built.insert("actions".to_owned(), json!(actions));
    built.insert("comment".to_owned(), json!(true));
    built.insert("resolve".to_owned(), json!(true));
    built.insert(
        "verdicts".to_owned(),
        json!(["comment", "approve", "request-changes"]),
    );
    built.insert("requestReviewers".to_owned(), json!(true));
    built.insert(
        "maintainerEdits".to_owned(),
        json!(maintainer_edits == Some(true)),
    );
    built.insert("labels".to_owned(), json!(can_edit_labels));
    if can_merge {
        built.insert("updateMethods".to_owned(), json!(["rebase"]));
    }
    Value::Object(built)
}

/// `toState`: a merge time outranks whatever state GitLab names.
pub fn state(raw: &Value) -> &'static str {
    if field(raw, "merged_at").is_some() {
        return "merged";
    }
    match field(raw, "state")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "merged" => "merged",
        "closed" => "closed",
        _ => "open",
    }
}

/// `toMergeability`.
pub fn mergeability(raw: &Value) -> &'static str {
    if raw.get("has_conflicts").and_then(Value::as_bool) == Some(true) {
        return "conflicting";
    }
    match field(raw, "merge_status")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "can_be_merged" => "mergeable",
        "cannot_be_merged" => "conflicting",
        _ => "unknown",
    }
}

/// `toPipelineStatus`.
pub fn pipeline_status(value: Option<&str>) -> &'static str {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "success" => "success",
        "failed" => "failure",
        "canceled" | "canceling" => "cancelled",
        "skipped" => "skipped",
        "manual" => "neutral",
        _ => "pending",
    }
}

/// `toChecksState`: how one pipeline status reads as the listing's rollup.
pub fn checks_state(status: Option<&str>) -> Option<&'static str> {
    match pipeline_status(status) {
        "success" => Some("passing"),
        "failure" => Some("failing"),
        "pending" => Some("pending"),
        _ => None,
    }
}

/// `toChangedFiles`: GitLab reports "1000+" past its counting limit.
fn changed_files(raw: &Value) -> u64 {
    field(raw, "changes_count")
        .and_then(|value| {
            let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })
        .unwrap_or(0)
}

fn is_draft(raw: &Value) -> bool {
    raw.get("draft")
        .or_else(|| raw.get("work_in_progress"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn number(raw: &Value) -> Option<u64> {
    raw.get("iid")
        .and_then(Value::as_u64)
        .filter(|iid| *iid > 0)
}

/// Where a reply says it came from, as the GitHub driver's `Origin` does.
pub struct Origin<'a> {
    pub project_id: &'a str,
    pub project_title: &'a str,
    pub workspace_root: &'a str,
    pub host: &'a str,
    pub repository: &'a str,
    pub viewer: &'a str,
    pub observed_at: f64,
}

/// One `PullRequestListEntry`.
pub fn list_entry(raw: &Value, origin: &Origin<'_>) -> Option<Value> {
    let mut entry = Map::new();
    entry.insert("provider".to_owned(), json!("gitlab"));
    entry.insert("host".to_owned(), json!(origin.host));
    entry.insert("projectId".to_owned(), json!(origin.project_id));
    entry.insert("projectTitle".to_owned(), json!(origin.project_title));
    entry.insert("repository".to_owned(), json!(origin.repository));
    entry.insert("number".to_owned(), json!(number(raw)?));
    entry.insert("title".to_owned(), json!(field(raw, "title")?));
    entry.insert("url".to_owned(), json!(field(raw, "web_url")?));
    entry.insert("author".to_owned(), actor(raw.get("author")));
    entry.insert("headBranch".to_owned(), json!(field(raw, "source_branch")?));
    entry.insert("baseBranch".to_owned(), json!(field(raw, "target_branch")?));
    entry.insert("state".to_owned(), json!(state(raw)));
    entry.insert("isDraft".to_owned(), json!(is_draft(raw)));
    entry.insert("mergeability".to_owned(), json!(mergeability(raw)));
    // GitLab's list answers no line counts; `pullRequests.listStats` reads them apart.
    entry.insert("additions".to_owned(), json!(0));
    entry.insert("deletions".to_owned(), json!(0));
    entry.insert("createdAt".to_owned(), json!(field(raw, "created_at")?));
    entry.insert("updatedAt".to_owned(), json!(field(raw, "updated_at")?));
    entry.insert("observedAt".to_owned(), json!(origin.observed_at));
    let requested = array(raw, "reviewers").iter().any(|reviewer| {
        field(reviewer, "username").is_some_and(|login| login.eq_ignore_ascii_case(origin.viewer))
    });
    entry.insert("viewerReviewRequested".to_owned(), json!(requested));
    entry.insert("labels".to_owned(), json!(labels(raw, "labels")));
    if let Some(state) = checks_state(
        raw.get("head_pipeline")
            .and_then(|pipeline| pipeline.get("status"))
            .and_then(Value::as_str),
    ) {
        entry.insert("checksState".to_owned(), json!(state));
    }
    Some(Value::Object(entry))
}

/// `PullRequestPreview`.
pub fn preview(raw: &Value, project_id: &str, repository: &str, observed_at: f64) -> Option<Value> {
    let mut built = Map::new();
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(raw)?));
    built.insert("title".to_owned(), json!(field(raw, "title")?));
    built.insert("url".to_owned(), json!(field(raw, "web_url")?));
    built.insert("author".to_owned(), actor(raw.get("author")));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert("isDraft".to_owned(), json!(is_draft(raw)));
    built.insert("createdAt".to_owned(), json!(field(raw, "created_at")?));
    if let Some(updated) = field(raw, "updated_at") {
        built.insert("updatedAt".to_owned(), json!(updated));
    }
    built.insert("observedAt".to_owned(), json!(observed_at));
    Some(Value::Object(built))
}

/// Whether auto-merge is armed, which two GitLab releases spell differently, and nothing at all
/// on a host that reports neither field.
fn auto_merge(raw: &Value) -> Option<bool> {
    let flag = |key: &str| raw.get(key).filter(|value| !value.is_null());
    let armed = flag("merge_when_pipeline_succeeds");
    let newer = flag("auto_merge_enabled");
    if armed.is_none() && newer.is_none() {
        return None;
    }
    Some(
        armed.and_then(Value::as_bool) == Some(true)
            || newer.and_then(Value::as_bool) == Some(true),
    )
}

fn insert_auto_merge(built: &mut Map<String, Value>, raw: &Value) {
    if let Some(enabled) = auto_merge(raw) {
        built.insert("autoMergeEnabled".to_owned(), json!(enabled));
        if enabled && raw.get("squash_on_merge").and_then(Value::as_bool) == Some(true) {
            built.insert("autoMergeMethod".to_owned(), json!("squash"));
        }
    }
}

/// `PullRequestSummary`.
pub fn summary(
    raw: &Value,
    project_id: &str,
    repository: &str,
    observed_at: f64,
    review_decision: Option<&str>,
) -> Option<Value> {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!("gitlab"));
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(raw)?));
    built.insert("title".to_owned(), json!(field(raw, "title")?));
    built.insert("url".to_owned(), json!(field(raw, "web_url")?));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert("isDraft".to_owned(), json!(is_draft(raw)));
    built.insert("headBranch".to_owned(), json!(field(raw, "source_branch")?));
    built.insert("baseBranch".to_owned(), json!(field(raw, "target_branch")?));
    built.insert(
        "closedAt".to_owned(),
        option_string(field(raw, "closed_at")),
    );
    built.insert(
        "mergedAt".to_owned(),
        option_string(field(raw, "merged_at")),
    );
    built.insert("updatedAt".to_owned(), json!(field(raw, "updated_at")?));
    built.insert("observedAt".to_owned(), json!(observed_at));
    built.insert("author".to_owned(), actor(raw.get("author")));
    built.insert("additions".to_owned(), json!(0));
    built.insert("deletions".to_owned(), json!(0));
    built.insert("changedFiles".to_owned(), json!(changed_files(raw)));
    built.insert(
        "reviewDecision".to_owned(),
        option_string(review_decision.map(str::to_owned)),
    );
    built.insert(
        "checksState".to_owned(),
        option_string(
            checks_state(
                raw.get("head_pipeline")
                    .and_then(|pipeline| pipeline.get("status"))
                    .and_then(Value::as_str),
            )
            .map(str::to_owned),
        ),
    );
    built.insert("mergeability".to_owned(), json!(mergeability(raw)));
    if let Some(head) = field(raw, "sha") {
        built.insert("headSha".to_owned(), json!(head));
    }
    insert_auto_merge(&mut built, raw);
    Some(Value::Object(built))
}

/// `toPullRequestActionSummary`: the summary an action reads back. GitLab's answer to an action
/// carries no line counts, so none is guessed here.
pub fn action_summary(
    raw: &Value,
    project_id: &str,
    repository: &str,
    observed_at: f64,
) -> Option<Value> {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!("gitlab"));
    built.insert("projectId".to_owned(), json!(project_id));
    built.insert("repository".to_owned(), json!(repository));
    built.insert("number".to_owned(), json!(number(raw)?));
    built.insert("title".to_owned(), json!(field(raw, "title")?));
    built.insert("url".to_owned(), json!(field(raw, "web_url")?));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert("isDraft".to_owned(), json!(is_draft(raw)));
    built.insert("headBranch".to_owned(), json!(field(raw, "source_branch")?));
    built.insert("baseBranch".to_owned(), json!(field(raw, "target_branch")?));
    built.insert(
        "closedAt".to_owned(),
        option_string(field(raw, "closed_at")),
    );
    built.insert(
        "mergedAt".to_owned(),
        option_string(field(raw, "merged_at")),
    );
    built.insert("updatedAt".to_owned(), json!(field(raw, "updated_at")?));
    built.insert("observedAt".to_owned(), json!(observed_at));
    built.insert("author".to_owned(), actor(raw.get("author")));
    if let Some(head) = field(raw, "sha") {
        built.insert("headSha".to_owned(), json!(head));
    }
    insert_auto_merge(&mut built, raw);
    Some(Value::Object(built))
}

/// `toChecks`: with no finer reading of the pipeline, its own status is the one check.
pub fn pipeline_check(raw: &Value) -> Vec<Value> {
    let Some(pipeline) = raw.get("head_pipeline").filter(|value| value.is_object()) else {
        return Vec::new();
    };
    vec![json!({
        "name": "Pipeline",
        "status": pipeline_status(pipeline.get("status").and_then(Value::as_str)),
        "description": option_string(field(pipeline, "source")),
        "url": option_string(field(pipeline, "web_url")),
    })]
}

/// `PIPELINE_STAGES_GRAPHQL_QUERY`.
pub const PIPELINE_STAGES_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      headPipeline {
        path
        project { id }
        stages(first: 100) {
          nodes {
            name
            status
            detailedStatus { label detailsPath }
            jobs(first: 100) {
              nodes {
                id name status allowFailure retried webPath detailedStatus { label }
                downstreamPipeline { status path }
              }
              pageInfo { hasNextPage }
            }
          }
          pageInfo { hasNextPage }
        }
      }
    }
  }
}"#;

/// The numeric part of a GraphQL global id of one type, as `gid://gitlab/<type>/<id>`.
fn global_id(value: Option<&Value>, kind: &str) -> Option<String> {
    let id = trimmed(value)?;
    let rest = id.strip_prefix(&format!("gid://gitlab/{kind}/"))?;
    (!rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()) && !rest.starts_with('0'))
        .then(|| rest.to_owned())
}

fn has_next_page(connection: Option<&Value>) -> bool {
    connection
        .and_then(|value| value.get("pageInfo"))
        .and_then(|info| info.get("hasNextPage"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// `decodePipelineStageChecksJson`: the pipeline's stages and their jobs as checks. Any stage left
/// out could be the failed one, so a partial list is no list.
pub fn pipeline_stage_checks(data: &Value, origin: &str) -> Option<Vec<Value>> {
    let pipeline = data
        .get("project")
        .and_then(|project| project.get("mergeRequest"))
        .and_then(|mr| mr.get("headPipeline"))
        .filter(|value| value.is_object())?;
    let stages = pipeline.get("stages");
    if has_next_page(stages) {
        return None;
    }
    let stage_nodes = stages
        .map(|stages| array(stages, "nodes"))
        .unwrap_or_default();
    if stage_nodes
        .iter()
        .any(|stage| !stage.is_object() || field(stage, "name").is_none())
    {
        return None;
    }
    let link = |path: Option<String>| {
        option_string(
            path.filter(|path| path.starts_with('/'))
                .map(|path| format!("{origin}{path}")),
        )
    };
    let project_id = global_id(
        pipeline
            .get("project")
            .and_then(|project| project.get("id")),
        "Project",
    );
    let pipeline_path = field(pipeline, "path");
    let mut checks: Vec<Value> = Vec::new();
    for stage in &stage_nodes {
        let Some(name) = field(stage, "name") else {
            continue;
        };
        let jobs = stage.get("jobs");
        let job_nodes = jobs.map(|jobs| array(jobs, "nodes")).unwrap_or_default();
        let listed_whole = !job_nodes.is_empty()
            && !has_next_page(jobs)
            && job_nodes
                .iter()
                .all(|job| job.is_object() && field(job, "name").is_some());
        if !listed_whole {
            let detailed = stage.get("detailedStatus");
            checks.push(json!({
                "name": name,
                "status": pipeline_status(stage.get("status").and_then(Value::as_str)),
                "description": option_string(
                    detailed.and_then(|status| field(status, "label")),
                ),
                "url": link(
                    detailed
                        .and_then(|status| field(status, "detailsPath"))
                        .or_else(|| pipeline_path.clone()),
                ),
            }));
            continue;
        }
        for job in &job_nodes {
            if job.get("retried").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            // A trigger job reads as its downstream pipeline.
            let downstream = job
                .get("downstreamPipeline")
                .filter(|value| value.is_object());
            let status = pipeline_status(
                downstream
                    .unwrap_or(job)
                    .get("status")
                    .and_then(Value::as_str),
            );
            // Only a native build has a trace and retry endpoint on the pipeline's project.
            let job_id = global_id(job.get("id"), "Ci::Build");
            let mut check = Map::new();
            check.insert(
                "name".to_owned(),
                json!(format!(
                    "{name} / {}",
                    field(job, "name").unwrap_or_default()
                )),
            );
            check.insert(
                "status".to_owned(),
                json!(
                    // The same reading as `manual`: GitLab was told this failure does not fail
                    // the pipeline.
                    if status == "failure"
                        && job.get("allowFailure").and_then(Value::as_bool) == Some(true)
                    {
                        "neutral"
                    } else {
                        status
                    }
                ),
            );
            check.insert(
                "description".to_owned(),
                if downstream.is_some() {
                    json!("Downstream pipeline")
                } else {
                    option_string(
                        job.get("detailedStatus")
                            .and_then(|status| field(status, "label")),
                    )
                },
            );
            check.insert(
                "url".to_owned(),
                link(match downstream {
                    Some(downstream) => field(downstream, "path"),
                    None => field(job, "webPath"),
                }),
            );
            if let (None, Some(project_id), Some(job_id)) = (downstream, &project_id, &job_id) {
                check.insert(
                    "nativeId".to_owned(),
                    json!(format!("{project_id}/{job_id}")),
                );
            }
            checks.push(Value::Object(check));
        }
    }
    (!checks.is_empty()).then_some(checks)
}

/// `PullRequestDetail`.
#[allow(clippy::too_many_arguments)]
pub fn detail(
    raw: &Value,
    origin: &Origin<'_>,
    checks: Vec<Value>,
    merge_capabilities: Value,
    permissions: Value,
    diverged: Option<u64>,
) -> Option<Value> {
    let mut built = Map::new();
    built.insert("provider".to_owned(), json!("gitlab"));
    built.insert("capabilities".to_owned(), capabilities());
    built.insert("viewerPermissions".to_owned(), permissions);
    built.insert("projectId".to_owned(), json!(origin.project_id));
    built.insert("projectTitle".to_owned(), json!(origin.project_title));
    built.insert("workspaceRoot".to_owned(), json!(origin.workspace_root));
    built.insert("repository".to_owned(), json!(origin.repository));
    built.insert("number".to_owned(), json!(number(raw)?));
    built.insert("title".to_owned(), json!(field(raw, "title")?));
    built.insert(
        "body".to_owned(),
        json!(
            raw.get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
    );
    built.insert("url".to_owned(), json!(field(raw, "web_url")?));
    built.insert("author".to_owned(), actor(raw.get("author")));
    built.insert("state".to_owned(), json!(state(raw)));
    built.insert("isDraft".to_owned(), json!(is_draft(raw)));
    built.insert("mergeability".to_owned(), json!(mergeability(raw)));
    built.insert("additions".to_owned(), json!(0));
    built.insert("deletions".to_owned(), json!(0));
    built.insert("changedFiles".to_owned(), json!(changed_files(raw)));
    built.insert("headBranch".to_owned(), json!(field(raw, "source_branch")?));
    built.insert("headRepositoryNameWithOwner".to_owned(), Value::Null);
    if let Some(head) = field(raw, "sha") {
        built.insert("headSha".to_owned(), json!(head));
    }
    built.insert("baseBranch".to_owned(), json!(field(raw, "target_branch")?));
    built.insert("createdAt".to_owned(), json!(field(raw, "created_at")?));
    built.insert("updatedAt".to_owned(), json!(field(raw, "updated_at")?));
    built.insert("observedAt".to_owned(), json!(origin.observed_at));
    built.insert(
        "mergedAt".to_owned(),
        option_string(field(raw, "merged_at")),
    );
    if let Some(sha) = field(raw, "merge_commit_sha").or_else(|| field(raw, "squash_commit_sha")) {
        built.insert("mergeCommitSha".to_owned(), json!(sha));
    }
    let merged_by = actor(raw.get("merged_by"));
    if !merged_by.is_null() {
        built.insert("mergedBy".to_owned(), merged_by);
    }
    built.insert(
        "closedAt".to_owned(),
        option_string(field(raw, "closed_at")),
    );
    built.insert("reviewers".to_owned(), json!(reviewers(raw)));
    built.insert("labels".to_owned(), json!(labels(raw, "labels")));
    built.insert("checks".to_owned(), json!(checks));
    built.insert("mergeCapabilities".to_owned(), merge_capabilities);
    built.insert("viewer".to_owned(), json!(origin.viewer));
    // The comparison only means anything while the merge request is open.
    if state(raw) == "open" {
        match diverged {
            Some(behind) => {
                built.insert(
                    "baseComparison".to_owned(),
                    json!(if behind == 0 { "up-to-date" } else { "behind" }),
                );
                built.insert("behindBy".to_owned(), json!(behind));
            }
            None => {
                built.insert("baseComparison".to_owned(), json!("unknown"));
            }
        }
    }
    insert_auto_merge(&mut built, raw);
    // `allow_collaboration` means nothing on a merge request within one project.
    let source = raw.get("source_project_id").and_then(Value::as_i64);
    let target = raw.get("target_project_id").and_then(Value::as_i64);
    if let (Some(source), Some(target)) = (source, target)
        && source != target
    {
        built.insert(
            "maintainerCanModify".to_owned(),
            json!(raw.get("allow_collaboration").and_then(Value::as_bool) == Some(true)),
        );
    }
    Some(Value::Object(built))
}

/// The people a merge request names as its reviewers.
pub fn reviewers(raw: &Value) -> Vec<Value> {
    array(raw, "reviewers")
        .iter()
        .map(|reviewer| actor(Some(reviewer)))
        .filter(|person| !person.is_null())
        .collect()
}

/// The numeric ids GitLab writes reviewers by.
pub fn reviewer_ids(raw: &Value) -> Vec<i64> {
    array(raw, "reviewers")
        .iter()
        .filter_map(|reviewer| reviewer.get("id").and_then(Value::as_i64))
        .collect()
}

/// `decodeProjectMergeCapabilitiesJson`: a project's merge settings say which methods it allows.
pub fn merge_capabilities(project: &Value) -> Value {
    let method = field(project, "merge_method")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let squash = field(project, "squash_option")
        .unwrap_or_default()
        .to_ascii_lowercase();
    json!({
        // GitLab's `merge` writes a merge commit; `rebase_merge` and `ff` do not.
        "merge": method == "merge",
        "squash": squash != "never",
        "rebase": method == "rebase_merge" || method == "ff",
    })
}

/// `toComments`: a merge request's own notes, oldest first. A system note is an event rather
/// than a remark, and a note on a diff belongs to its thread.
pub fn comments(notes: &[Value]) -> Vec<Value> {
    let mut built: Vec<Value> = notes
        .iter()
        .filter(|note| note.get("system").and_then(Value::as_bool) != Some(true))
        .filter(|note| {
            note.get("position")
                .filter(|position| !position.is_null())
                .is_none()
        })
        .filter_map(|note| {
            let id = note.get("id").and_then(Value::as_i64)?;
            Some(json!({
                "id": id.to_string(),
                "kind": "issue-comment",
                "author": actor(note.get("author")),
                "body": note.get("body").and_then(Value::as_str).unwrap_or_default(),
                "createdAt": field(note, "created_at")?,
                "editedAt": option_string(field(note, "updated_at").filter(|updated| {
                    field(note, "created_at").is_some_and(|created| created != *updated)
                })),
                "url": Value::Null,
                "path": Value::Null,
                "reviewState": Value::Null,
            }))
        })
        .collect();
    built.sort_by(|left, right| {
        let at = |value: &Value| {
            value
                .get("createdAt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        at(left).cmp(&at(right))
    });
    built
}

/// `toCommits`.
pub fn commits(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(|commit| {
            // A commit names no GitLab account, so the original takes the author's own name as
            // the login, and the address only when there is no name.
            let login = field(commit, "author_name").or_else(|| field(commit, "author_email"));
            let authors: Vec<Value> = match login {
                None => Vec::new(),
                Some(login) => vec![json!({
                    "login": login,
                    "name": option_string(field(commit, "author_name")),
                    "avatarUrl": Value::Null,
                })],
            };
            Some(json!({
                "oid": field(commit, "id")?,
                "messageHeadline": commit
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                "committedDate": field(commit, "committed_date")
                    .or_else(|| field(commit, "created_at"))?,
                "authors": authors,
            }))
        })
        .collect()
}

/// `toThreadComment`: one note of a discussion.
pub fn thread_comment(note: &Value, viewer: &str, reactions: Value) -> Option<Value> {
    let id = note.get("id").and_then(Value::as_i64)?;
    let author = actor(note.get("author"));
    let can_edit = author
        .get("login")
        .and_then(Value::as_str)
        .is_some_and(|login| login.eq_ignore_ascii_case(viewer));
    let created = field(note, "created_at")?;
    Some(json!({
        "id": id.to_string(),
        "author": author,
        "body": note.get("body").and_then(Value::as_str).unwrap_or_default(),
        "createdAt": created.clone(),
        "editedAt": option_string(
            field(note, "updated_at").filter(|updated| *updated != created),
        ),
        "url": Value::Null,
        "reviewUrl": Value::Null,
        "reactions": reactions,
        "canEdit": can_edit,
    }))
}

/// `toReviewThreadEntries`: one `PullRequestReviewThread` per GitLab discussion that sits on a
/// diff. A discussion with no position is a plain remark and reads as a comment instead.
pub fn review_thread(
    discussion: &Value,
    viewer: &str,
    reactions_of: &dyn Fn(&str) -> Value,
) -> Option<Value> {
    let id = field(discussion, "id")?;
    let notes = array(discussion, "notes");
    let first = notes
        .iter()
        .find(|note| note.get("system").and_then(Value::as_bool) != Some(true))?;
    let position = first.get("position").filter(|value| value.is_object())?;
    if field(position, "position_type").unwrap_or_default() != "text" {
        return None;
    }
    let path = field(position, "new_path").or_else(|| field(position, "old_path"));
    let new_line = position.get("new_line").and_then(Value::as_u64);
    let old_line = position.get("old_line").and_then(Value::as_u64);
    let comments: Vec<Value> = notes
        .iter()
        .filter(|note| note.get("system").and_then(Value::as_bool) != Some(true))
        .filter_map(|note| {
            let note_id = note.get("id").and_then(Value::as_i64)?.to_string();
            thread_comment(note, viewer, reactions_of(&note_id))
        })
        .collect();
    let count = comments.len() as u64;
    let resolved = notes
        .iter()
        .any(|note| note.get("resolved").and_then(Value::as_bool) == Some(true));
    Some(json!({
        "id": id,
        "path": option_string(path),
        "line": match new_line.or(old_line) {
            Some(line) if line >= 1 => json!(line),
            _ => Value::Null,
        },
        // GitLab places a note on the new side unless it only names the old one.
        "side": if new_line.is_none() && old_line.is_some() { "left" } else { "right" },
        "isResolved": resolved,
        // GitLab marks no discussion as outdated in its REST answer.
        "isOutdated": false,
        "comments": comments,
        "commentCount": count,
        "canResolve": notes
            .iter()
            .any(|note| note.get("resolvable").and_then(Value::as_bool) == Some(true)),
    }))
}

/// `LIST_STATES_GRAPHQL_QUERY`: what a listed merge request needs beyond REST, which is its
/// approval, reviewer and pipeline state.
pub const LIST_STATES_QUERY: &str = r#"query($fullPath: ID!, $iids: [String!]) {
  metadata { enterprise }
  project(fullPath: $fullPath) {
    mergeRequests(iids: $iids, first: 100) {
      nodes {
        iid
        approved
        approvedBy(first: 1) { nodes { username } }
        reviewers(first: 20) { nodes { username mergeRequestInteraction { reviewState } } }
        headPipeline { status }
      }
    }
  }
}"#;

/// The approval and pipeline state of one listed merge request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListState {
    /// `None` where the approval state cannot be judged, so the reply leaves it unsaid.
    pub review_decision: Option<Option<&'static str>>,
    pub checks_state: Option<&'static str>,
}

/// `toListState`. Only Enterprise Edition holds `approved` to the project's approval rules, so an
/// unapproved merge request there still needs review even when someone, such as a bot, has
/// approved it; Community Edition reports `approved` once anyone has. A reviewer asking for
/// changes outranks both, as it does on GitHub.
fn list_state(node: &Value, enterprise: Option<bool>) -> ListState {
    let checks = checks_state(
        node.get("headPipeline")
            .and_then(|pipeline| pipeline.get("status"))
            .and_then(Value::as_str),
    );
    let reviewers = node
        .get("reviewers")
        .map(|reviewers| array(reviewers, "nodes"))
        .unwrap_or_default();
    if reviewers.iter().any(|reviewer| {
        reviewer
            .get("mergeRequestInteraction")
            .and_then(|interaction| interaction.get("reviewState"))
            .and_then(Value::as_str)
            == Some("REQUESTED_CHANGES")
    }) {
        return ListState {
            review_decision: Some(Some("changes-requested")),
            checks_state: checks,
        };
    }
    let approved = node.get("approved").and_then(Value::as_bool);
    let approvals = node
        .get("approvedBy")
        .filter(|value| !value.is_null())
        .map(|by| array(by, "nodes").len());
    let unjudged = ListState {
        review_decision: None,
        checks_state: checks,
    };
    let (Some(approved), Some(approvals)) = (approved, approvals) else {
        return unjudged;
    };
    if !approved && approvals == 0 && enterprise.is_none() {
        return unjudged;
    }
    let decision = if !approved && (enterprise == Some(true) || approvals > 0) {
        Some("review-required")
    } else if approvals > 0 {
        Some("approved")
    } else {
        None
    };
    ListState {
        review_decision: Some(decision),
        checks_state: checks,
    }
}

/// `decodeListStatesJson`: the state of each merge request the query named.
pub fn list_states(data: &Value) -> Vec<(u64, ListState)> {
    let enterprise = data
        .get("metadata")
        .filter(|value| !value.is_null())
        .and_then(|metadata| metadata.get("enterprise"))
        .and_then(Value::as_bool);
    let nodes = data
        .get("project")
        .filter(|value| !value.is_null())
        .and_then(|project| project.get("mergeRequests"))
        .map(|requests| array(requests, "nodes"))
        .unwrap_or_default();
    nodes
        .iter()
        .filter_map(|node| {
            let iid = trimmed(node.get("iid"))?.parse::<u64>().ok()?;
            Some((iid, list_state(node, enterprise)))
        })
        .collect()
}

/// `AWARD_EMOJI_GRAPHQL_QUERY`: a merge request's own awards and those on each of its notes.
pub const AWARD_EMOJI_QUERY: &str = r#"query($fullPath: ID!, $iid: String!, $cursor: String) {
  currentUser { username }
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      awardEmoji { nodes { name user { username } } }
      notes(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes { id awardEmoji { nodes { name user { username } } } }
      }
    }
  }
}"#;

/// The awards of a merge request and of each of its notes, read from one page of that query.
pub struct Awards {
    pub own: Vec<Value>,
    pub by_note: Map<String, Value>,
    pub next_cursor: Option<String>,
}

pub fn award_page(data: &Value, viewer: &str) -> Awards {
    use crate::services::source_control::gitlab::shared;
    let merge_request = data
        .get("project")
        .and_then(|project| project.get("mergeRequest"));
    let own = merge_request
        .and_then(|mr| mr.get("awardEmoji"))
        .map(|emoji| array(emoji, "nodes"))
        .unwrap_or_default();
    let notes = merge_request.and_then(|mr| mr.get("notes"));
    let mut by_note = Map::new();
    for node in notes.map(|notes| array(notes, "nodes")).unwrap_or_default() {
        let Some(id) = shared::note_id(node.get("id")) else {
            continue;
        };
        let awards = node
            .get("awardEmoji")
            .map(|emoji| array(emoji, "nodes"))
            .unwrap_or_default();
        let reactions = shared::reactions(&awards, Some(viewer));
        if !reactions.is_empty() {
            by_note.insert(id, json!(reactions));
        }
    }
    Awards {
        own: shared::reactions(&own, Some(viewer)),
        by_note,
        next_cursor: notes
            .filter(|notes| has_next_page(Some(notes)))
            .and_then(|notes| {
                trimmed(notes.get("pageInfo").and_then(|info| info.get("endCursor")))
            }),
    }
}

/// The changed files of a merge request, with the line counts a breakdown needs.
pub fn changed_file_stats(changes: &[Value]) -> Vec<(String, u64, u64)> {
    changes
        .iter()
        .filter_map(|change| {
            let path = field(change, "new_path").or_else(|| field(change, "old_path"))?;
            let diff = change
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut additions = 0;
            let mut deletions = 0;
            for line in diff.lines() {
                if line.starts_with("+++") || line.starts_with("---") {
                    continue;
                }
                match line.as_bytes().first() {
                    Some(b'+') => additions += 1,
                    Some(b'-') => deletions += 1,
                    _ => {}
                }
            }
            Some((path, additions, deletions))
        })
        .collect()
}

/// `MERGE_REQUEST_STATS_GRAPHQL_QUERY`: the line counts REST leaves out.
pub const STATS_QUERY: &str = r#"query($fullPath: ID!, $iids: [String!]) {
  project(fullPath: $fullPath) {
    mergeRequests(iids: $iids, first: 100) {
      nodes { iid diffStatsSummary { additions deletions } }
    }
  }
}"#;

/// `decodeMergeRequestStatsJson`: one pair of counts per merge request that answered.
pub fn stats(data: &Value) -> Vec<(u64, u64, u64)> {
    data.get("project")
        .filter(|value| !value.is_null())
        .and_then(|project| project.get("mergeRequests"))
        .map(|requests| array(requests, "nodes"))
        .unwrap_or_default()
        .iter()
        .filter_map(|node| {
            let iid = trimmed(node.get("iid"))?.parse::<u64>().ok()?;
            let summary = node
                .get("diffStatsSummary")
                .filter(|value| !value.is_null())?;
            Some((
                iid,
                summary.get("additions").and_then(Value::as_u64)?,
                summary.get("deletions").and_then(Value::as_u64)?,
            ))
        })
        .collect()
}

/// `MERGE_REQUEST_FILE_STATS_GRAPHQL_QUERY`: per-file counts, which the breakdown sorts.
pub const FILE_STATS_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      diffStatsSummary { fileCount }
      diffStats { path additions deletions }
    }
  }
}"#;

/// `decodeMergeRequestFileStatsJson`, with `None` for a partial list: a split of part of a change
/// would not add up to the totals shown beside it.
pub fn file_stats(data: &Value) -> Option<Vec<(String, u64, u64)>> {
    let merge_request = data
        .get("project")
        .filter(|value| !value.is_null())
        .and_then(|project| project.get("mergeRequest"))
        .filter(|value| !value.is_null())?;
    let files: Vec<(String, u64, u64)> = array(merge_request, "diffStats")
        .iter()
        .filter_map(|row| {
            Some((
                field(row, "path")?,
                row.get("additions").and_then(Value::as_u64).unwrap_or(0),
                row.get("deletions").and_then(Value::as_u64).unwrap_or(0),
            ))
        })
        .collect();
    let count = merge_request
        .get("diffStatsSummary")
        .filter(|value| !value.is_null())
        .and_then(|summary| summary.get("fileCount"))
        .and_then(Value::as_u64)?;
    (files.len() as u64 >= count).then_some(files)
}

/// `LABEL_PERMISSION_GRAPHQL_QUERY`, asked for its permission alone: the labels themselves come
/// from REST with their details.
pub const LABEL_PERMISSION_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) { userPermissions { adminMergeRequest } }
  }
}"#;

fn merge_request_of(data: &Value) -> Option<&Value> {
    data.get("project")
        .filter(|value| !value.is_null())
        .and_then(|project| project.get("mergeRequest"))
        .filter(|value| !value.is_null())
}

/// Whether the reader may change this merge request's labels.
pub fn can_edit_labels(data: &Value) -> bool {
    merge_request_of(data)
        .and_then(|merge_request| merge_request.get("userPermissions"))
        .and_then(|permissions| permissions.get("adminMergeRequest"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// `SOURCE_BRANCH_GRAPHQL_QUERY`.
pub const SOURCE_BRANCH_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  project(fullPath: $fullPath) {
    mergeRequest(iid: $iid) {
      state sourceBranch diffHeadSha
      sourceProject { fullPath }
      userPermissions { removeSourceBranch }
    }
  }
}"#;

/// `decodeSourceBranchJson`: the merge request's source branch and whether it may be deleted.
pub struct SourceBranch {
    /// `locked` is GitLab's transient state while a merge runs, so only merged and closed settle.
    pub open: bool,
    pub branch: String,
    pub head_sha: Option<String>,
    /// `None` when the source project is gone or hidden from the reader, as a deleted fork is.
    pub project: Option<String>,
    /// GitLab's own answer: false once the branch is gone, protected, or out of reach.
    pub can_delete: bool,
}

pub fn source_branch(data: &Value) -> Option<SourceBranch> {
    let merge_request = merge_request_of(data)?;
    let state = field(merge_request, "state").unwrap_or_default();
    Some(SourceBranch {
        open: state != "merged" && state != "closed",
        branch: field(merge_request, "sourceBranch")?,
        head_sha: field(merge_request, "diffHeadSha"),
        project: merge_request
            .get("sourceProject")
            .filter(|value| !value.is_null())
            .and_then(|project| field(project, "fullPath")),
        can_delete: merge_request
            .get("userPermissions")
            .and_then(|permissions| permissions.get("removeSourceBranch"))
            .and_then(Value::as_bool)
            == Some(true),
    })
}

/// `MAINTAINER_EDITS_PERMISSION_GRAPHQL_QUERY`.
pub const MAINTAINER_EDITS_QUERY: &str = r#"query($fullPath: ID!, $iid: String!) {
  currentUser { username }
  project(fullPath: $fullPath) {
    visibility
    mergeRequest(iid: $iid) {
      author { username }
      userPermissions { pushToSourceBranch }
      sourceBranchProtected
      sourceProject { visibility }
    }
  }
}"#;

/// `decodeMaintainerEditsPermissionJson`: GitLab lets the author of a fork's merge request allow
/// maintainer pushes, and only while they may push to that branch themselves.
pub fn maintainer_edits(data: &Value) -> bool {
    let visible = |value: Option<&Value>| {
        matches!(
            value.and_then(Value::as_str),
            Some("public") | Some("internal")
        )
    };
    let Some(viewer) = data
        .get("currentUser")
        .filter(|value| !value.is_null())
        .and_then(|user| field(user, "username"))
    else {
        return false;
    };
    let Some(merge_request) = merge_request_of(data) else {
        return false;
    };
    let author = merge_request
        .get("author")
        .filter(|value| !value.is_null())
        .and_then(|author| field(author, "username"));
    author == Some(viewer)
        && merge_request
            .get("userPermissions")
            .and_then(|permissions| permissions.get("pushToSourceBranch"))
            .and_then(Value::as_bool)
            == Some(true)
        && merge_request
            .get("sourceBranchProtected")
            .and_then(Value::as_bool)
            != Some(true)
        && visible(
            data.get("project")
                .filter(|value| !value.is_null())
                .and_then(|project| project.get("visibility")),
        )
        && visible(
            merge_request
                .get("sourceProject")
                .filter(|value| !value.is_null())
                .and_then(|project| project.get("visibility")),
        )
}

/// `decodeViewerJson` and the account id a route identity reports beside it.
pub fn viewer_identity(user: &Value) -> Option<(String, String)> {
    let login = field(user, "username")?;
    let id = user.get("id").and_then(Value::as_i64)?;
    Some((id.to_string(), login))
}

/// `decodeOwnAwardIdJson`: the reader's own award of one content on a subject, for its deletion.
pub fn own_award_id(awards: &[Value], content: &str, viewer: &str) -> Option<i64> {
    awards.iter().find_map(|award| {
        let name = field(award, "name")?;
        if award_content(&name)? != content {
            return None;
        }
        let login = award
            .get("user")
            .filter(|value| !value.is_null())
            .and_then(|user| field(user, "username"))?;
        login
            .eq_ignore_ascii_case(viewer)
            .then(|| award.get("id").and_then(Value::as_i64))
            .flatten()
    })
}

/// The author of a merge request, as every reply names them.
pub fn actor_of(raw: &Value) -> Value {
    actor(raw.get("author"))
}

/// The names of the labels a merge request carries, in GitLab's own order.
pub fn label_names(raw: &Value) -> Vec<String> {
    labels(raw, "labels")
        .iter()
        .filter_map(|label| label.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// One `PullRequestReferenceCandidate` from an issue or merge request row. GitLab writes an
/// issue's reference with `#` and a merge request's with `!`.
pub fn reference_candidate(raw: &Value, kind: &str) -> Option<Value> {
    let number = number(raw)?;
    let issue = kind == "issue";
    Some(json!({
        "reference": format!("{}{number}", if issue { "#" } else { "!" }),
        "kind": kind,
        "number": number,
        "title": raw.get("title").and_then(Value::as_str).unwrap_or(""),
        "state": if issue {
            match field(raw, "state").unwrap_or_default().as_str() {
                "closed" => "closed",
                _ => "open",
            }
        } else {
            state(raw)
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merged_merge_request_reads_as_merged() {
        assert_eq!(
            state(&json!({ "state": "closed", "merged_at": "x" })),
            "merged"
        );
        assert_eq!(state(&json!({ "state": "closed" })), "closed");
        assert_eq!(state(&json!({ "state": "opened" })), "open");
    }

    #[test]
    fn a_conflict_outranks_the_merge_status() {
        assert_eq!(
            mergeability(&json!({ "has_conflicts": true, "merge_status": "can_be_merged" })),
            "conflicting"
        );
        assert_eq!(
            mergeability(&json!({ "merge_status": "can_be_merged" })),
            "mergeable"
        );
        assert_eq!(mergeability(&json!({})), "unknown");
    }

    #[test]
    fn a_counting_limit_reads_as_the_number_before_the_plus() {
        assert_eq!(changed_files(&json!({ "changes_count": "1000+" })), 1000);
        assert_eq!(changed_files(&json!({ "changes_count": "3" })), 3);
        assert_eq!(changed_files(&json!({})), 0);
    }

    #[test]
    fn a_viewer_who_cannot_merge_is_offered_no_merge_action() {
        let permissions = viewer_permissions(false, false, None, true);
        let actions: Vec<&str> = permissions["actions"]
            .as_array()
            .expect("actions")
            .iter()
            .map(|action| action.as_str().expect("string"))
            .collect();
        assert_eq!(actions, vec!["ready", "draft", "close", "reopen"]);
        assert_eq!(permissions.get("updateMethods"), None);
        assert_eq!(permissions["labels"], json!(true));
    }

    #[test]
    fn a_jobless_stage_reads_as_one_check() {
        let data = json!({
            "project": { "mergeRequest": { "headPipeline": {
                "path": "/group/app/-/pipelines/1",
                "project": { "id": "gid://gitlab/Project/9" },
                "stages": {
                    "pageInfo": { "hasNextPage": false },
                    "nodes": [{
                        "name": "test",
                        "status": "FAILED",
                        "detailedStatus": { "label": "failed", "detailsPath": "/x" },
                        "jobs": { "pageInfo": { "hasNextPage": false }, "nodes": [] },
                    }],
                },
            } } }
        });
        let checks = pipeline_stage_checks(&data, "https://gitlab.com").expect("checks");
        assert_eq!(
            checks,
            vec![json!({
                "name": "test",
                "status": "failure",
                "description": "failed",
                "url": "https://gitlab.com/x",
            })]
        );
    }

    #[test]
    fn a_jobs_stage_names_each_job_and_its_native_id() {
        let data = json!({
            "project": { "mergeRequest": { "headPipeline": {
                "path": "/group/app/-/pipelines/1",
                "project": { "id": "gid://gitlab/Project/9" },
                "stages": {
                    "pageInfo": { "hasNextPage": false },
                    "nodes": [{
                        "name": "test",
                        "status": "SUCCESS",
                        "jobs": { "pageInfo": { "hasNextPage": false }, "nodes": [
                            {
                                "id": "gid://gitlab/Ci::Build/42",
                                "name": "unit",
                                "status": "SUCCESS",
                                "webPath": "/group/app/-/jobs/42",
                                "detailedStatus": { "label": "passed" },
                            },
                            { "id": "gid://gitlab/Ci::Build/43", "name": "old", "retried": true },
                        ] },
                    }],
                },
            } } }
        });
        let checks = pipeline_stage_checks(&data, "https://gitlab.com").expect("checks");
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0]["name"], json!("test / unit"));
        assert_eq!(checks[0]["nativeId"], json!("9/42"));
    }

    #[test]
    fn a_partial_stage_list_is_no_list() {
        let data = json!({
            "project": { "mergeRequest": { "headPipeline": {
                "stages": { "pageInfo": { "hasNextPage": true }, "nodes": [] },
            } } }
        });
        assert_eq!(pipeline_stage_checks(&data, "https://gitlab.com"), None);
    }

    #[test]
    fn a_merge_method_decides_which_merges_a_project_allows() {
        assert_eq!(
            merge_capabilities(&json!({ "merge_method": "ff", "squash_option": "never" })),
            json!({ "merge": false, "squash": false, "rebase": true })
        );
        assert_eq!(
            merge_capabilities(&json!({ "merge_method": "merge", "squash_option": "default_on" })),
            json!({ "merge": true, "squash": true, "rebase": false })
        );
    }

    #[test]
    fn a_diff_counts_its_own_added_and_removed_lines() {
        let changes = vec![json!({
            "new_path": "src/main.rs",
            "diff": "--- a/src/main.rs\n+++ b/src/main.rs\n@@\n+one\n+two\n-three\n context\n",
        })];
        assert_eq!(
            changed_file_stats(&changes),
            vec![("src/main.rs".to_owned(), 2, 1)]
        );
    }

    #[test]
    fn a_discussion_on_a_diff_reads_as_a_review_thread() {
        let discussion = json!({
            "id": "abc",
            "notes": [{
                "id": 7,
                "body": "here",
                "author": { "username": "octo" },
                "created_at": "2026-01-01T00:00:00Z",
                "resolvable": true,
                "resolved": false,
                "position": {
                    "position_type": "text",
                    "new_path": "src/main.rs",
                    "new_line": 4,
                },
            }],
        });
        let none = |_: &str| json!([]);
        let thread = review_thread(&discussion, "octo", &none).expect("thread");
        assert_eq!(thread["id"], json!("abc"));
        assert_eq!(thread["path"], json!("src/main.rs"));
        assert_eq!(thread["line"], json!(4));
        assert_eq!(thread["side"], json!("right"));
        assert_eq!(thread["canResolve"], json!(true));
        assert_eq!(thread["comments"][0]["canEdit"], json!(true));
    }
}
