//! GitHub's issue JSON as the contracts' issue shapes, ported from
//! `gitHubIssueJson.ts`.
//!
//! Every mapping here is pure, so the whole translation is tested without a
//! process: a GraphQL answer goes in, an `IssueSummary`, `IssueDetail`,
//! `IssueComment` list, candidate list or template list comes out.

use serde_json::{Map, Value, json};

/// The eight reactions GitHub has, in its spelling and the contracts'.
const REACTIONS: [(&str, &str); 8] = [
    ("THUMBS_UP", "thumbs-up"),
    ("THUMBS_DOWN", "thumbs-down"),
    ("LAUGH", "laugh"),
    ("HOORAY", "hooray"),
    ("CONFUSED", "confused"),
    ("HEART", "heart"),
    ("ROCKET", "rocket"),
    ("EYES", "eyes"),
];

pub fn github_reaction(content: &str) -> Option<&'static str> {
    REACTIONS
        .iter()
        .find(|(_, name)| *name == content)
        .map(|(github, _)| *github)
}

fn contract_reaction(github: &str) -> Option<&'static str> {
    let upper = github.trim().to_ascii_uppercase();
    REACTIONS
        .iter()
        .find(|(name, _)| *name == upper)
        .map(|(_, content)| *content)
}

pub fn trimmed(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn field(value: &Value, key: &str) -> Option<String> {
    trimmed(value.get(key))
}

fn nodes(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(|value| value.get("nodes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn option_string(value: Option<String>) -> Value {
    match value {
        Some(text) => json!(text),
        None => Value::Null,
    }
}

/// An actor with no login is nobody, as the original's `toActor` has it.
pub fn actor(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|raw| raw.is_object()) else {
        return Value::Null;
    };
    match field(raw, "login") {
        None => Value::Null,
        Some(login) => json!({
            "login": login,
            "name": option_string(field(raw, "name")),
            "avatarUrl": option_string(field(raw, "avatarUrl")),
        }),
    }
}

fn actors(raw: Option<&Value>) -> Vec<Value> {
    nodes(raw)
        .iter()
        .map(|entry| actor(Some(entry)))
        .filter(|entry| !entry.is_null())
        .collect()
}

fn labels(raw: Option<&Value>) -> Vec<Value> {
    nodes(raw)
        .iter()
        .filter_map(|label| {
            Some(json!({
                "name": field(label, "name")?,
                "color": option_string(field(label, "color")),
            }))
        })
        .collect()
}

/// What an issue can be moved to in a repository without issue statuses.
pub const ISSUE_STATES: [(&str, &str, Option<&str>); 4] = [
    ("open", "Open", None),
    ("closed", "Completed", Some("completed")),
    ("closed", "Not planned", Some("not-planned")),
    ("closed", "Duplicate", Some("duplicate")),
];

pub fn state_json(category: &str, name: &str, close_reason: Option<&str>) -> Value {
    let mut state = json!({ "category": category, "name": name });
    if let Some(reason) = close_reason {
        state["closeReason"] = json!(reason);
    }
    state
}

pub fn issue_states() -> Vec<Value> {
    ISSUE_STATES
        .iter()
        .map(|(category, name, reason)| state_json(category, name, *reason))
        .collect()
}

/// GitHub spells close reasons in upper case; an open issue has none or
/// `REOPENED`.
fn issue_state(raw: &Value) -> Value {
    let state = field(raw, "state").unwrap_or_default().to_ascii_uppercase();
    if state != "CLOSED" {
        return state_json("open", "Open", None);
    }
    match field(raw, "stateReason")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "COMPLETED" => state_json("closed", "Completed", Some("completed")),
        "NOT_PLANNED" => state_json("closed", "Not planned", Some("not-planned")),
        "DUPLICATE" => state_json("closed", "Duplicate", Some("duplicate")),
        _ => state_json("closed", "Closed", None),
    }
}

fn number(raw: &Value) -> Option<i64> {
    raw.get("number").and_then(Value::as_i64)
}

/// One row of a listing: everything a list needs and nothing a detail needs.
pub fn summary(raw: &Value) -> Option<Map<String, Value>> {
    let number = number(raw)?;
    let mut summary = Map::new();
    summary.insert("key".into(), json!(number.to_string()));
    summary.insert("displayKey".into(), json!(format!("#{number}")));
    summary.insert("title".into(), json!(field(raw, "title")?));
    summary.insert("url".into(), json!(field(raw, "url")?));
    summary.insert("author".into(), actor(raw.get("author")));
    summary.insert("state".into(), issue_state(raw));
    summary.insert("createdAt".into(), json!(field(raw, "createdAt")?));
    summary.insert("updatedAt".into(), json!(field(raw, "updatedAt")?));
    summary.insert("closedAt".into(), option_string(field(raw, "closedAt")));
    summary.insert("assignees".into(), json!(actors(raw.get("assignees"))));
    summary.insert("labels".into(), json!(labels(raw.get("labels"))));
    summary.insert(
        "commentCount".into(),
        json!(
            raw.get("comments")
                .and_then(|comments| comments.get("totalCount"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0)
        ),
    );
    Some(summary)
}

fn pull_request_state(value: Option<String>) -> &'static str {
    match value.unwrap_or_default().to_ascii_uppercase().as_str() {
        "MERGED" => "merged",
        "CLOSED" => "closed",
        _ => "open",
    }
}

/// A change request GitHub says closes or cites this issue.
fn linked_pull_request(raw: &Value, closes_issue: bool) -> Option<(String, Value)> {
    let number = number(raw)?;
    if number <= 0 {
        return None;
    }
    let repository = trimmed(
        raw.get("repository")
            .and_then(|repository| repository.get("nameWithOwner")),
    )?;
    let link = json!({
        "repository": repository,
        "number": number,
        "title": field(raw, "title")?,
        "url": field(raw, "url")?,
        "state": pull_request_state(field(raw, "state")),
        "isDraft": raw.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        "closesIssue": closes_issue,
    });
    Some((
        format!("{}#{number}", repository.to_ascii_lowercase()),
        link,
    ))
}

/// The change GitHub recorded, or none for a kind this page cannot name.
fn event_fields(raw: &Value) -> Option<(&'static str, Value, Option<Value>)> {
    let assignee_login = || {
        trimmed(
            raw.get("assignee")
                .and_then(|assignee| assignee.get("login")),
        )
    };
    let label_name = || trimmed(raw.get("label").and_then(|label| label.get("name")));
    match raw.get("__typename").and_then(Value::as_str)? {
        "ClosedEvent" => Some(("closed", Value::Null, None)),
        "ReopenedEvent" => Some(("reopened", Value::Null, None)),
        "LabeledEvent" => Some(("labeled", option_string(label_name()), None)),
        "UnlabeledEvent" => Some(("unlabeled", option_string(label_name()), None)),
        "AssignedEvent" => Some(("assigned", option_string(assignee_login()), None)),
        "UnassignedEvent" => Some(("unassigned", option_string(assignee_login()), None)),
        "RenamedTitleEvent" => Some(("renamed", option_string(field(raw, "currentTitle")), None)),
        "CrossReferencedEvent" => {
            let source = raw.get("source").filter(|source| source.is_object());
            let kind = source
                .and_then(|source| source.get("__typename"))
                .and_then(Value::as_str);
            let is_reference = matches!(kind, Some("PullRequest") | Some("Issue"));
            let source = source.filter(|_| is_reference);
            let repository = source.and_then(|source| {
                trimmed(
                    source
                        .get("repository")
                        .and_then(|repository| repository.get("nameWithOwner")),
                )
            });
            let number = source.and_then(number).filter(|number| *number > 0);
            let (Some(source), Some(repository), Some(number)) = (source, repository, number)
            else {
                return Some(("referenced", Value::Null, None));
            };
            let detail = json!(format!("{repository}#{number}"));
            let reference = field(source, "url").map(|url| {
                json!({
                    "repository": repository,
                    "number": number,
                    "kind": if kind == Some("PullRequest") { "pull-request" } else { "issue" },
                    "url": url,
                })
            });
            Some(("referenced", detail, reference))
        }
        _ => None,
    }
}

/// The viewer keeps its place in a reaction's count but not in its actors, so
/// a surface never shows "You" twice.
pub fn reactions(raw: Option<&Value>, viewer: Option<&str>) -> Vec<Value> {
    let viewer = viewer.map(str::to_ascii_lowercase);
    let groups = raw.and_then(Value::as_array).cloned().unwrap_or_default();
    let mut reactions = Vec::new();
    for group in groups {
        let Some(content) =
            field(&group, "content").and_then(|content| contract_reaction(&content))
        else {
            continue;
        };
        let reactors = group.get("reactors");
        let logins: Vec<String> = nodes(reactors)
            .iter()
            .filter_map(|node| field(node, "login"))
            .collect();
        let total = reactors
            .and_then(|reactors| reactors.get("totalCount"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let count = total.max(logins.len() as i64);
        if count <= 0 {
            continue;
        }
        let actors: Vec<String> = match &viewer {
            None => logins,
            Some(viewer) => logins
                .into_iter()
                .filter(|login| &login.to_ascii_lowercase() != viewer)
                .collect(),
        };
        reactions.push(json!({
            "content": content,
            "count": count,
            "actors": actors,
            "viewerHasReacted": group
                .get("viewerHasReacted")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }));
    }
    reactions
}

pub fn comments(raw: Option<&Value>, viewer: Option<&str>) -> Vec<Value> {
    nodes(raw)
        .iter()
        .filter_map(|comment| {
            Some(json!({
                "id": field(comment, "id")?,
                "author": actor(comment.get("author")),
                "body": comment.get("body").and_then(Value::as_str).unwrap_or_default(),
                "createdAt": field(comment, "createdAt")?,
                "url": option_string(field(comment, "url")),
                "reactions": reactions(comment.get("reactionGroups"), viewer),
            }))
        })
        .collect()
}

/// Comments page backwards, so the cursor that carries on is the start of the
/// page already read.
pub fn previous_cursor(page_info: Option<&Value>) -> Value {
    let Some(page_info) = page_info else {
        return Value::Null;
    };
    if page_info
        .get("hasPreviousPage")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        option_string(field(page_info, "startCursor"))
    } else {
        Value::Null
    }
}

fn next_cursor(page_info: Option<&Value>) -> Value {
    let Some(page_info) = page_info else {
        return Value::Null;
    };
    if page_info
        .get("hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        option_string(field(page_info, "endCursor"))
    } else {
        Value::Null
    }
}

/// What the signed-in account may do with this issue. A permission GitHub
/// reports nothing about is granted, so a refusal comes from GitHub, which
/// says why, rather than from a control that is not there.
pub fn viewer_permissions(viewer_permission: Option<&str>, issue: Option<&Value>) -> Value {
    let can_update = issue
        .and_then(|issue| issue.get("viewerCanUpdate"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let can_triage = matches!(
        viewer_permission
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase()
            .as_str(),
        "ADMIN" | "MAINTAIN" | "WRITE" | "TRIAGE"
    );
    // Triage may close and reopen an issue it may not edit, so this is not
    // `viewerCanUpdate`.
    let set_state = match issue {
        None => true,
        Some(issue) => {
            let closed = field(issue, "state")
                .unwrap_or_default()
                .eq_ignore_ascii_case("CLOSED");
            let key = if closed {
                "viewerCanReopen"
            } else {
                "viewerCanClose"
            };
            issue.get(key).and_then(Value::as_bool).unwrap_or(true)
        }
    };
    json!({
        "setState": set_state,
        "comment": true,
        "edit": can_update,
        "labels": can_triage,
        "assignees": can_triage,
    })
}

/// `toIssueSearch`: the rows of a search page and where it carries on.
pub fn issue_search(data: &Value) -> (Vec<Map<String, Value>>, Value) {
    let search = data.get("search");
    let items = nodes(search)
        .iter()
        .filter(|node| node.get("__typename").and_then(Value::as_str) == Some("Issue"))
        .filter_map(summary)
        .collect();
    (
        items,
        next_cursor(search.and_then(|search| search.get("pageInfo"))),
    )
}

/// `toIssueDetail`: null for a number that names no issue the viewer can see.
pub fn issue_detail(data: &Value) -> Option<Map<String, Value>> {
    let repository = data.get("repository").filter(|value| value.is_object())?;
    let issue = repository.get("issue").filter(|value| value.is_object())?;
    let viewer = trimmed(data.get("viewer").and_then(|viewer| viewer.get("login")));
    let mut detail = summary(issue)?;

    // Closing references lead; a cross-reference seen twice keeps the stronger
    // relation, so a link is never listed as both.
    let mut links: Vec<(String, Value)> = Vec::new();
    for node in nodes(issue.get("closedByPullRequestsReferences")) {
        if let Some((key, link)) = linked_pull_request(&node, true)
            && !links.iter().any(|(seen, _)| *seen == key)
        {
            links.push((key, link));
        }
    }
    let mut events = Vec::new();
    for item in nodes(issue.get("timelineItems")) {
        if item.get("__typename").and_then(Value::as_str) == Some("CrossReferencedEvent") {
            let source = item.get("source");
            let is_pull_request = source
                .and_then(|source| source.get("__typename"))
                .and_then(Value::as_str)
                == Some("PullRequest");
            if let Some((key, link)) = source
                .filter(|_| is_pull_request)
                .and_then(|source| linked_pull_request(source, false))
                && !links.iter().any(|(seen, _)| *seen == key)
            {
                links.push((key, link));
            }
        }
        let Some((kind, event_detail, reference)) = event_fields(&item) else {
            continue;
        };
        let (Some(id), Some(created_at)) = (field(&item, "id"), field(&item, "createdAt")) else {
            continue;
        };
        let mut event = json!({
            "id": id,
            "kind": kind,
            "actor": actor(item.get("actor")),
            "createdAt": created_at,
            "detail": event_detail,
        });
        if let Some(reference) = reference {
            event["reference"] = reference;
        }
        events.push(event);
    }

    detail.insert(
        "body".into(),
        json!(
            issue
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
    );
    detail.insert("viewer".into(), option_string(viewer.clone()));
    detail.insert(
        "viewerPermissions".into(),
        viewer_permissions(
            field(repository, "viewerPermission").as_deref(),
            Some(issue),
        ),
    );
    detail.insert("states".into(), json!(issue_states()));
    detail.insert(
        "reactions".into(),
        json!(reactions(issue.get("reactionGroups"), viewer.as_deref())),
    );
    detail.insert(
        "comments".into(),
        json!(comments(issue.get("comments"), viewer.as_deref())),
    );
    detail.insert(
        "commentsCursor".into(),
        previous_cursor(
            issue
                .get("comments")
                .and_then(|comments| comments.get("pageInfo")),
        ),
    );
    detail.insert("events".into(), json!(events));
    detail.insert(
        "linkedPullRequests".into(),
        json!(links.into_iter().map(|(_, link)| link).collect::<Vec<_>>()),
    );
    Some(detail)
}

/// `toIssueComments`: one older page of a conversation.
pub fn issue_comments(data: &Value) -> Option<Value> {
    let page = data
        .get("repository")?
        .get("issue")
        .filter(|issue| issue.is_object())?
        .get("comments");
    let viewer = trimmed(data.get("viewer").and_then(|viewer| viewer.get("login")));
    Some(json!({
        "comments": comments(page, viewer.as_deref()),
        "nextCursor": previous_cursor(page.and_then(|page| page.get("pageInfo"))),
    }))
}

/// `toIssueCandidates`: the labels and people a repository offers.
pub fn issue_candidates(repository: &Value) -> Value {
    let label_page = repository.get("labels");
    let user_page = repository.get("assignableUsers");
    let labels: Vec<Value> = nodes(label_page)
        .iter()
        .filter_map(|label| {
            Some(json!({
                "name": field(label, "name")?,
                "color": option_string(field(label, "color")),
                "description": option_string(field(label, "description")),
            }))
        })
        .collect();
    let assignees: Vec<Value> = actors(user_page)
        .into_iter()
        .map(|mut entry| {
            // GitHub addresses a person by their login on a write.
            let login = entry.get("login").cloned().unwrap_or(Value::Null);
            entry["id"] = login;
            entry
        })
        .collect();
    let has_next = |page: Option<&Value>| {
        page.and_then(|page| page.get("pageInfo"))
            .and_then(|page_info| page_info.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    json!({
        "labels": labels,
        "assignees": assignees,
        "truncated": has_next(label_page) || has_next(user_page),
    })
}

/// `toIssueTemplates`: the repository's markdown templates, keyed by filename.
pub fn issue_templates(repository: &Value) -> Vec<Value> {
    repository
        .get("issueTemplates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|template| {
            let filename = field(template, "filename")?;
            Some(json!({
                "key": filename,
                "name": field(template, "name")?,
                "about": template.get("about").and_then(Value::as_str).unwrap_or_default(),
                "title": template.get("title").and_then(Value::as_str).unwrap_or_default(),
                "body": template.get("body").and_then(Value::as_str).unwrap_or_default(),
                "labels": nodes(template.get("labels"))
                    .iter()
                    .filter_map(|label| field(label, "name"))
                    .collect::<Vec<_>>(),
                "assignees": nodes(template.get("assignees"))
                    .iter()
                    .filter_map(|assignee| field(assignee, "login"))
                    .collect::<Vec<_>>(),
            }))
        })
        .collect()
}

/// The labels and assignees a REST issue answer reports, lower case, so a
/// write that GitHub silently dropped can be told from one it applied.
pub fn issue_metadata(body: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let labels = body
        .get("labels")?
        .as_array()?
        .iter()
        .filter_map(|label| match label {
            Value::String(name) => Some(name.trim().to_ascii_lowercase()),
            other => trimmed(other.get("name")).map(|name| name.to_ascii_lowercase()),
        })
        .collect();
    let assignees = body
        .get("assignees")?
        .as_array()?
        .iter()
        .filter_map(|assignee| {
            trimmed(assignee.get("login")).map(|login| login.to_ascii_lowercase())
        })
        .collect();
    Some((labels, assignees))
}

/// Whether a write asked for exactly what GitHub reports, ignoring order and
/// case, as the original's `sameNames` does.
pub fn same_names(wanted: &[String], applied: &[String]) -> bool {
    let mut wanted: Vec<String> = wanted
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    let mut applied: Vec<String> = applied
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    wanted.sort();
    wanted.dedup();
    applied.sort();
    applied.dedup();
    wanted == applied
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Value {
        json!({
            "__typename": "Issue",
            "number": 12,
            "title": "A bug",
            "url": "https://github.com/o/r/issues/12",
            "state": "CLOSED",
            "stateReason": "NOT_PLANNED",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-02T00:00:00Z",
            "closedAt": "2026-01-02T00:00:00Z",
            "author": { "login": "ada", "name": "Ada", "avatarUrl": null },
            "assignees": { "nodes": [{ "login": "bo", "name": null, "avatarUrl": null }] },
            "labels": { "nodes": [{ "name": "bug", "color": "ff0000" }] },
            "comments": { "totalCount": 3 },
        })
    }

    #[test]
    fn maps_a_search_row() {
        let mapped = Value::Object(summary(&row()).unwrap());
        assert_eq!(mapped["key"], json!("12"));
        assert_eq!(mapped["displayKey"], json!("#12"));
        assert_eq!(
            mapped["state"],
            json!({ "category": "closed", "name": "Not planned", "closeReason": "not-planned" })
        );
        assert_eq!(mapped["author"]["name"], json!("Ada"));
        assert_eq!(mapped["assignees"][0]["login"], json!("bo"));
        assert_eq!(mapped["labels"][0]["color"], json!("ff0000"));
        assert_eq!(mapped["commentCount"], json!(3));
    }

    #[test]
    fn reads_every_close_reason_and_an_open_issue() {
        let open = summary(&json!({
            "number": 1, "title": "t", "url": "u", "state": "OPEN", "stateReason": null,
            "createdAt": "c", "updatedAt": "u",
        }))
        .unwrap();
        assert_eq!(open["state"], json!({ "category": "open", "name": "Open" }));
        let duplicate = summary(&json!({
            "number": 1, "title": "t", "url": "u", "state": "CLOSED", "stateReason": "DUPLICATE",
            "createdAt": "c", "updatedAt": "u",
        }))
        .unwrap();
        assert_eq!(duplicate["state"]["name"], json!("Duplicate"));
        let unknown = summary(&json!({
            "number": 1, "title": "t", "url": "u", "state": "CLOSED", "stateReason": "WAT",
            "createdAt": "c", "updatedAt": "u",
        }))
        .unwrap();
        assert_eq!(
            unknown["state"],
            json!({ "category": "closed", "name": "Closed" })
        );
    }

    #[test]
    fn keeps_the_viewer_in_a_reaction_count_but_not_its_actors() {
        let groups = json!([
            {
                "content": "THUMBS_UP",
                "viewerHasReacted": true,
                "reactors": { "totalCount": 2, "nodes": [{ "login": "ada" }, { "login": "bo" }] },
            },
            { "content": "EYES", "viewerHasReacted": false, "reactors": { "totalCount": 0, "nodes": [] } },
            { "content": "WAT", "viewerHasReacted": false, "reactors": { "totalCount": 5, "nodes": [] } },
        ]);
        let mapped = reactions(Some(&groups), Some("ADA"));
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0]["content"], json!("thumbs-up"));
        assert_eq!(mapped[0]["count"], json!(2));
        assert_eq!(mapped[0]["actors"], json!(["bo"]));
        assert_eq!(mapped[0]["viewerHasReacted"], json!(true));
    }

    #[test]
    fn maps_a_detail_with_events_and_links() {
        // Deeply nested, so written as JSON text rather than as a macro.
        let data: Value = serde_json::from_str(
            r#"{
  "viewer": { "login": "ada" },
  "repository": {
    "viewerPermission": "TRIAGE",
    "issue": {
      "number": 7,
      "title": "Crash",
      "url": "https://github.com/o/r/issues/7",
      "state": "OPEN",
      "stateReason": null,
      "createdAt": "2026-01-01T00:00:00Z",
      "updatedAt": "2026-01-01T00:00:00Z",
      "closedAt": null,
      "author": { "login": "ada", "avatarUrl": null },
      "assignees": { "nodes": [] },
      "labels": { "nodes": [] },
      "body": "It crashes",
      "viewerCanUpdate": false,
      "viewerCanClose": true,
      "viewerCanReopen": false,
      "reactionGroups": [],
      "comments": {
        "totalCount": 1,
        "pageInfo": { "hasPreviousPage": true, "startCursor": "c1" },
        "nodes": [
          {
            "id": "IC_1",
            "author": { "login": "bo", "avatarUrl": null },
            "body": "Same here",
            "createdAt": "2026-01-01T01:00:00Z",
            "url": "https://github.com/o/r/issues/7#issuecomment-1",
            "reactionGroups": []
          }
        ]
      },
      "closedByPullRequestsReferences": {
        "nodes": [
          {
            "number": 9,
            "title": "Fix crash",
            "url": "https://github.com/o/r/pull/9",
            "state": "OPEN",
            "isDraft": false,
            "repository": { "nameWithOwner": "o/r" }
          }
        ]
      },
      "timelineItems": {
        "nodes": [
          {
            "__typename": "LabeledEvent",
            "id": "LE_1",
            "createdAt": "2026-01-01T02:00:00Z",
            "actor": { "login": "ada", "avatarUrl": null },
            "label": { "name": "bug" }
          },
          {
            "__typename": "CrossReferencedEvent",
            "id": "CRE_1",
            "createdAt": "2026-01-01T03:00:00Z",
            "actor": { "login": "bo", "avatarUrl": null },
            "source": {
              "__typename": "PullRequest",
              "number": 9,
              "title": "Fix crash",
              "url": "https://github.com/o/r/pull/9",
              "state": "OPEN",
              "isDraft": false,
              "repository": { "nameWithOwner": "o/r" }
            }
          },
          { "__typename": "MentionedEvent", "id": "ME_1", "createdAt": "x" }
        ]
      }
    }
  }
}"#,
        )
        .unwrap();
        let detail = Value::Object(issue_detail(&data).unwrap());
        assert_eq!(detail["body"], json!("It crashes"));
        assert_eq!(detail["viewer"], json!("ada"));
        // Triage can label but not edit, and can close an open issue.
        assert_eq!(detail["viewerPermissions"]["labels"], json!(true));
        assert_eq!(detail["viewerPermissions"]["edit"], json!(false));
        assert_eq!(detail["viewerPermissions"]["setState"], json!(true));
        assert_eq!(detail["states"].as_array().unwrap().len(), 4);
        assert_eq!(detail["comments"][0]["id"], json!("IC_1"));
        assert_eq!(detail["commentsCursor"], json!("c1"));
        // The same change request is a closing link once, not twice.
        assert_eq!(detail["linkedPullRequests"].as_array().unwrap().len(), 1);
        assert_eq!(detail["linkedPullRequests"][0]["closesIssue"], json!(true));
        let events = detail["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["kind"], json!("labeled"));
        assert_eq!(events[0]["detail"], json!("bug"));
        assert_eq!(events[1]["kind"], json!("referenced"));
        assert_eq!(events[1]["detail"], json!("o/r#9"));
        assert_eq!(events[1]["reference"]["kind"], json!("pull-request"));
    }

    #[test]
    fn maps_candidates_and_templates() {
        let repository = json!({
            "labels": {
                "pageInfo": { "hasNextPage": true },
                "nodes": [{ "name": "bug", "color": "ff0000", "description": "Broken" }],
            },
            "assignableUsers": {
                "pageInfo": { "hasNextPage": false },
                "nodes": [{ "login": "ada", "name": "Ada", "avatarUrl": null }],
            },
            "issueTemplates": [{
                "filename": "bug.md",
                "name": "Bug report",
                "about": "Something broke",
                "title": "[bug] ",
                "body": "What happened?",
                "labels": { "nodes": [{ "name": "bug" }] },
                "assignees": { "nodes": [{ "login": "ada" }] },
            }],
        });
        let candidates = issue_candidates(&repository);
        assert_eq!(candidates["labels"][0]["description"], json!("Broken"));
        assert_eq!(candidates["assignees"][0]["id"], json!("ada"));
        assert_eq!(candidates["truncated"], json!(true));
        let templates = issue_templates(&repository);
        assert_eq!(templates[0]["key"], json!("bug.md"));
        assert_eq!(templates[0]["labels"], json!(["bug"]));
        assert_eq!(templates[0]["assignees"], json!(["ada"]));
    }

    #[test]
    fn tells_a_dropped_write_from_an_applied_one() {
        let body = json!({
            "labels": ["bug", { "name": "P1" }],
            "assignees": [{ "login": "Ada" }],
        });
        let (labels, assignees) = issue_metadata(&body).unwrap();
        assert_eq!(labels, vec!["bug".to_owned(), "p1".to_owned()]);
        assert_eq!(assignees, vec!["ada".to_owned()]);
        assert!(same_names(&["P1".into(), "bug".into()], &labels));
        assert!(!same_names(&["bug".into()], &labels));
    }

    #[test]
    fn names_a_reaction_as_github_does() {
        assert_eq!(github_reaction("thumbs-up"), Some("THUMBS_UP"));
        assert_eq!(github_reaction("eyes"), Some("EYES"));
        assert_eq!(github_reaction("sparkles"), None);
    }
}
