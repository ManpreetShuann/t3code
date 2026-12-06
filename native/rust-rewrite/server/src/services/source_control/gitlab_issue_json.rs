//! GitLab issues as `glab api` answers them, shaped into the contract's own replies.
//!
//! REST enums are read as plain strings and normalized here, so a GitLab release that adds a
//! state or a label action never fails a whole payload; a row that cannot be read is skipped
//! rather than failing its page.

use serde_json::{Map, Value, json};

use super::shared::{PAGE_SIZE, actor, actors, array, field, labels, option_string, trimmed};

/// `ISSUE_STATES`: GitLab has exactly the two states and records no reason for a close.
pub fn issue_states() -> Vec<Value> {
    vec![
        json!({ "category": "open", "name": "Open" }),
        json!({ "category": "closed", "name": "Closed" }),
    ]
}

/// `VIEWER_PERMISSIONS`: everything granted. GitLab's REST API reports the viewer's role on the
/// project but never whether they opened this issue, and an issue's author may close, reopen and
/// edit it whatever their role.
pub fn viewer_permissions() -> Value {
    json!({
        "setState": true,
        "comment": true,
        "edit": true,
        "labels": true,
        "assignees": true,
    })
}

/// `CAPABILITIES` of `GitLabIssueTracker`.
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

fn state(raw: &Value) -> Value {
    if field(raw, "state")
        .unwrap_or_default()
        .eq_ignore_ascii_case("closed")
    {
        json!({ "category": "closed", "name": "Closed" })
    } else {
        json!({ "category": "open", "name": "Open" })
    }
}

/// `toSummary`: one row of a listing.
pub fn summary(raw: &Value) -> Option<Map<String, Value>> {
    let iid = raw
        .get("iid")
        .and_then(Value::as_i64)
        .filter(|iid| *iid > 0)?;
    let mut summary = Map::new();
    summary.insert("key".into(), json!(iid.to_string()));
    summary.insert("displayKey".into(), json!(format!("#{iid}")));
    summary.insert("title".into(), json!(field(raw, "title")?));
    summary.insert("url".into(), json!(field(raw, "web_url")?));
    summary.insert("author".into(), actor(raw.get("author")));
    summary.insert("state".into(), state(raw));
    summary.insert("createdAt".into(), json!(field(raw, "created_at")?));
    summary.insert("updatedAt".into(), json!(field(raw, "updated_at")?));
    summary.insert("closedAt".into(), option_string(field(raw, "closed_at")));
    summary.insert("assignees".into(), json!(actors(raw, "assignees")));
    summary.insert("labels".into(), json!(labels(raw, "labels")));
    summary.insert(
        "commentCount".into(),
        json!(
            raw.get("user_notes_count")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0)
        ),
    );
    Some(summary)
}

/// `decodeCreatedIssueJson`.
pub fn created(raw: &Value) -> Option<(i64, String)> {
    let iid = raw
        .get("iid")
        .and_then(Value::as_i64)
        .filter(|iid| *iid > 0)?;
    Some((iid, field(raw, "web_url")?))
}

/// One page of notes, split into what people wrote and what GitLab wrote about the issue.
pub struct Notes {
    pub comments: Vec<Value>,
    pub events: Vec<Value>,
    /// Rows GitLab returned, counted before decoding, so a skipped row cannot hide a next page.
    pub raw_count: usize,
}

/// `decodeIssueNotesJson`.
pub fn notes(rows: &[Value]) -> Notes {
    let mut comments = Vec::new();
    let mut events = Vec::new();
    for note in rows {
        let Some(id) = note.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let Some(created_at) = field(note, "created_at") else {
            continue;
        };
        let body = note
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if note.get("system").and_then(Value::as_bool) == Some(true) {
            let Some((kind, detail)) = system_event(&body) else {
                continue;
            };
            events.push(json!({
                // Notes and label events are numbered apart, so each carries where it came from.
                "id": format!("note-{id}"),
                "kind": kind,
                "actor": actor(note.get("author")),
                "createdAt": created_at,
                "detail": option_string(detail),
            }));
            continue;
        }
        comments.push(json!({
            "id": id.to_string(),
            "author": actor(note.get("author")),
            "body": body,
            "createdAt": created_at,
            "url": Value::Null,
            "reactions": Vec::<Value>::new(),
        }));
    }
    Notes {
        comments,
        events,
        raw_count: rows.len(),
    }
}

/// `nextCursor` of a notes page: `X-Next-Page` when the headers named one, else a full page is
/// taken as the sign that more exists.
pub fn next_page(answered: Option<u32>, raw_count: usize, page: u32) -> Option<u32> {
    match answered {
        Some(next) => Some(next),
        None if raw_count >= PAGE_SIZE => Some(page + 1),
        None => None,
    }
}

const ENTITIES: [(&str, char); 5] = [
    ("amp", '&'),
    ("lt", '<'),
    ("gt", '>'),
    ("quot", '"'),
    ("#39", '\''),
];

/// `toSystemEvent`: the events GitLab records as notes of its own. A label note names its labels
/// by id ("added ~7 label"), which is why labellings come from `/resource_label_events`.
fn system_event(body: &str) -> Option<(&'static str, Option<String>)> {
    let text = body.trim();
    if text == "closed" {
        return Some(("closed", None));
    }
    if text == "reopened" {
        return Some(("reopened", None));
    }
    if let Some(rest) = text.strip_prefix("assigned to ") {
        return Some(("assigned", bare_handle(rest)));
    }
    if let Some(rest) = text.strip_prefix("unassigned ") {
        return Some(("unassigned", bare_handle(rest)));
    }
    if let Some(rest) = text.strip_prefix("mentioned in ") {
        let rest = rest.trim();
        return Some(("referenced", (!rest.is_empty()).then(|| rest.to_owned())));
    }
    // GitLab 17.11 and newer write a title change as HTML; older notes used `**…**` with
    // `{-…-}`/`{+…+}` markers.
    if text.starts_with("<p>changed title") || text.starts_with("<div>changed title") {
        return Some(("renamed", html_new_title(text)));
    }
    if text.starts_with("changed title") {
        let raw = legacy_new_title(text)?;
        return Some(("renamed", strip_insertions(&raw)));
    }
    None
}

fn bare_handle(value: &str) -> Option<String> {
    let handle = value.trim().trim_start_matches('@').trim();
    (!handle.is_empty()).then(|| handle.to_owned())
}

/// The text of the last `<code class="idiff">…</code>` of an HTML title change.
fn html_new_title(text: &str) -> Option<String> {
    let marker = " to <code class=\"idiff\">";
    let start = text.rfind(marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find("</code>")?;
    let inner = &rest[..end];
    let mut plain = String::with_capacity(inner.len());
    let mut depth = 0usize;
    for character in inner.chars() {
        match character {
            '<' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            other if depth == 0 => plain.push(other),
            _ => {}
        }
    }
    let decoded = decode_entities(&plain);
    let decoded = decoded.trim();
    (!decoded.is_empty()).then(|| decoded.to_owned())
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        match ENTITIES.iter().find(|(entity, _)| *entity == name) {
            Some((_, character)) => {
                out.push(*character);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `legacyNewTitle`: the new side of "changed title from **old** to **new**". Whole `{-…-}` runs
/// in the old title are skipped so a deleted "** to **" is not the boundary. One forward scan, so
/// a malformed note cannot backtrack.
fn legacy_new_title(text: &str) -> Option<String> {
    const PREFIX: &str = "changed title from **";
    const BOUNDARY: &str = "** to **";
    if !text.starts_with(PREFIX) || !text.ends_with("**") {
        return None;
    }
    let bytes = text.as_bytes();
    let mut index = PREFIX.len();
    let mut deletions_close = true;
    while index < bytes.len() && !text[index..].starts_with(BOUNDARY) {
        if deletions_close && text[index..].starts_with("{-") {
            match text[index + 2..].find("-}") {
                Some(at) => {
                    index = index + 2 + at + 2;
                    continue;
                }
                // No later `{-` can close either, so the scan stops looking.
                None => deletions_close = false,
            }
        }
        index += 1;
    }
    let start = index + BOUNDARY.len();
    (start <= text.len() - 2).then(|| text[start..text.len() - 2].to_owned())
}

/// `{+…+}` marks an insertion, whose text is the new title's.
fn strip_insertions(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("{+") {
        out.push_str(&rest[..at]);
        rest = &rest[at + 2..];
        match rest.find("+}") {
            Some(end) => {
                out.push_str(&rest[..end]);
                rest = &rest[end + 2..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_owned())
}

/// `MENTION`: "merge request group/app!12" or "issue app#3", as a mention note writes it.
fn mention(detail: &str) -> Option<(bool, String, i64)> {
    let (is_merge_request, rest) = match detail.strip_prefix("merge request ") {
        Some(rest) => (true, rest),
        None => (false, detail.strip_prefix("issue ")?),
    };
    let sigil = if is_merge_request { '!' } else { '#' };
    let (path, digits) = rest.rsplit_once(sigil)?;
    if !path
        .chars()
        .all(|one| one.is_ascii_alphanumeric() || matches!(one, '.' | '-' | '_' | '/'))
    {
        return None;
    }
    let number: i64 = digits.parse().ok()?;
    (number > 0).then(|| (is_merge_request, path.to_owned(), number))
}

/// `withMentionReference`: where a "mentioned in merge request !12" note came from, addressed
/// from the issue's own web URL so a self-managed host under a subpath resolves.
pub fn with_mention_reference(event: &mut Value, issue_url: &str, scope: &str) {
    if event.get("kind").and_then(Value::as_str) != Some("referenced") {
        return;
    }
    let Some(detail) = trimmed(event.get("detail")) else {
        return;
    };
    let Some((is_merge_request, path, number)) = mention(&detail) else {
        return;
    };
    let project_url = issue_url.split("/-/").next().unwrap_or(issue_url);
    let scope = scope.trim();
    if !project_url
        .to_ascii_lowercase()
        .ends_with(&format!("/{}", scope.to_ascii_lowercase()))
    {
        return;
    }
    // A project in the same namespace is named by its path alone.
    let repository = if path.is_empty() {
        scope.to_owned()
    } else if path.contains('/') {
        path
    } else {
        let namespace = match scope.rfind('/') {
            Some(at) => &scope[..=at],
            None => "",
        };
        format!("{namespace}{path}")
    };
    let base = &project_url[..project_url.len() - scope.len()];
    let kind = if is_merge_request {
        "merge_requests"
    } else {
        "issues"
    };
    event["reference"] = json!({
        "repository": repository,
        "number": number,
        "kind": if is_merge_request { "pull-request" } else { "issue" },
        "url": format!("{base}{repository}/-/{kind}/{number}"),
    });
}

/// `decodeLabelEventsJson`.
pub fn label_events(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(|event| {
            let id = event.get("id").and_then(Value::as_i64)?;
            let action = field(event, "action")?.to_ascii_lowercase();
            let kind = match action.as_str() {
                "add" => "labeled",
                "remove" => "unlabeled",
                _ => return None,
            };
            Some(json!({
                "id": format!("label-{id}"),
                "kind": kind,
                "actor": actor(event.get("user")),
                "createdAt": field(event, "created_at")?,
                "detail": option_string(trimmed(
                    event.get("label").and_then(|label| label.get("name")),
                )),
            }))
        })
        .collect()
}

fn pull_request_state(value: Option<String>) -> &'static str {
    match value.unwrap_or_default().to_ascii_lowercase().as_str() {
        "merged" => "merged",
        "closed" => "closed",
        // `locked` is an open merge request whose discussion is locked.
        _ => "open",
    }
}

/// `decodeLinkedMergeRequestsJson`: `references.full` is `group/project!12`, which is the only
/// place a linked merge request names its project.
pub fn linked_merge_requests(rows: &[Value], closes_issue: bool) -> Vec<(String, Value)> {
    rows.iter()
        .filter_map(|raw| {
            let iid = raw
                .get("iid")
                .and_then(Value::as_i64)
                .filter(|iid| *iid > 0)?;
            let full = trimmed(raw.get("references").and_then(|names| names.get("full")))?;
            let repository = full.split('!').next()?.trim().to_owned();
            if repository.is_empty() {
                return None;
            }
            let draft = raw
                .get("draft")
                .or_else(|| raw.get("work_in_progress"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some((
                format!("{}!{iid}", repository.to_ascii_lowercase()),
                json!({
                    "repository": repository,
                    "number": iid,
                    "title": field(raw, "title")?,
                    "url": field(raw, "web_url")?,
                    "state": pull_request_state(field(raw, "state")),
                    "isDraft": draft,
                    "closesIssue": closes_issue,
                }),
            ))
        })
        .collect()
}

/// `decodeProjectLabelsJson`.
pub fn label_candidates(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(|label| {
            Some(json!({
                "name": field(label, "name")?,
                "color": option_string(field(label, "color")),
                "description": option_string(field(label, "description")),
            }))
        })
        .collect()
}

/// `decodeProjectMembersJson`: GitLab addresses an assignment by numeric id and by nothing else,
/// so a member it named no id for is dropped rather than offered under a handle a write discards.
pub fn assignee_candidates(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(|user| {
            let id = user.get("id").and_then(Value::as_i64)?;
            let mut entry = actor(Some(user));
            if entry.is_null() {
                return None;
            }
            entry["id"] = json!(id.to_string());
            Some(entry)
        })
        .collect()
}

/// `decodeTemplateEntriesJson`: a row names a template but carries none of it.
pub fn template_entries(rows: &[Value]) -> Vec<(String, String)> {
    rows.iter()
        .filter_map(|entry| {
            let key = field(entry, "key")?;
            let name = field(entry, "name").unwrap_or_else(|| key.clone());
            Some((key, name))
        })
        .collect()
}

/// `decodeTemplateJson`: one template's answer is the markdown a description starts out as.
pub fn template(key: &str, name: &str, raw: &Value) -> Value {
    json!({
        "key": key,
        "name": name,
        "about": "",
        "title": "",
        "body": raw.get("content").and_then(Value::as_str).unwrap_or_default(),
        "labels": Vec::<Value>::new(),
        "assignees": Vec::<Value>::new(),
    })
}

/// `decodeUserIdsJson`: the id of the one user a `/users?username=` lookup answered with.
pub fn first_user_id(rows: &[Value]) -> Option<i64> {
    rows.iter().find_map(|user| user.get("id")?.as_i64())
}

/// The awards GitLab holds against each note of an issue, by note id, read from the GraphQL page
/// `ISSUE_AWARD_EMOJI_GRAPHQL_QUERY` answers.
pub struct AwardPage {
    pub by_note: Map<String, Value>,
    pub next_cursor: Option<String>,
}

/// `ISSUE_AWARD_EMOJI_GRAPHQL_QUERY`: `mergeRequest` is an alias for the issue field, so the
/// merge request driver's own decoder answers for both. GitLab's `Issue` type has no
/// `awardEmoji`, so the issue's own awards are read from REST `award_emoji` instead.
pub fn award_emoji_query() -> String {
    format!(
        "query($fullPath: ID!, $iid: String!, $cursor: String) {{
  currentUser {{ username }}
  project(fullPath: $fullPath) {{
    mergeRequest: issue(iid: $iid) {{
      notes(first: {PAGE_SIZE}, after: $cursor) {{
        pageInfo {{ hasNextPage endCursor }}
        nodes {{ id awardEmoji {{ nodes {{ name user {{ username }} }} }} }}
      }}
    }}
  }}
}}"
    )
}

/// `decodeAwardEmojiJson`, for the issue tracker's own use.
pub fn award_page(data: &Value) -> AwardPage {
    let viewer = trimmed(
        data.get("currentUser")
            .and_then(|user| user.get("username")),
    );
    let notes = data
        .get("project")
        .and_then(|project| project.get("mergeRequest"))
        .and_then(|issue| issue.get("notes"));
    let mut by_note = Map::new();
    for node in notes.map(|notes| array(notes, "nodes")).unwrap_or_default() {
        let Some(id) = super::shared::note_id(node.get("id")) else {
            continue;
        };
        let awards = node
            .get("awardEmoji")
            .map(|emoji| array(emoji, "nodes"))
            .unwrap_or_default();
        let reactions = super::shared::reactions(&awards, viewer.as_deref());
        if !reactions.is_empty() {
            by_note.insert(id, json!(reactions));
        }
    }
    let page_info = notes.and_then(|notes| notes.get("pageInfo"));
    let next_cursor = page_info
        .filter(|info| info.get("hasNextPage").and_then(Value::as_bool) == Some(true))
        .and_then(|info| trimmed(info.get("endCursor")));
    AwardPage {
        by_note,
        next_cursor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_note_reads_as_the_event_it_records() {
        assert_eq!(system_event("closed"), Some(("closed", None)));
        assert_eq!(
            system_event("assigned to @octo"),
            Some(("assigned", Some("octo".to_owned())))
        );
        assert_eq!(
            system_event("mentioned in merge request !12"),
            Some(("referenced", Some("merge request !12".to_owned())))
        );
        assert_eq!(system_event("added ~7 label"), None);
    }

    #[test]
    fn a_title_change_reads_from_either_spelling() {
        assert_eq!(
            system_event(
                "<p>changed title from <code class=\"idiff\">Old</code> to <code class=\"idiff\">New &amp; shiny</code></p>"
            ),
            Some(("renamed", Some("New & shiny".to_owned())))
        );
        assert_eq!(
            system_event("changed title from **{-Old-}** to **{+New+}**"),
            Some(("renamed", Some("New".to_owned())))
        );
    }

    #[test]
    fn a_deleted_boundary_in_the_old_title_is_not_the_boundary() {
        assert_eq!(
            legacy_new_title("changed title from **a{-** to **-}b** to **c**"),
            Some("c".to_owned())
        );
    }

    #[test]
    fn a_mention_of_a_sibling_project_is_addressed_from_the_issue_url() {
        let mut event = json!({
            "kind": "referenced",
            "detail": "merge request other!12",
        });
        with_mention_reference(
            &mut event,
            "https://gitlab.example.com/code/group/app/-/issues/3",
            "group/app",
        );
        assert_eq!(
            event["reference"],
            json!({
                "repository": "group/other",
                "number": 12,
                "kind": "pull-request",
                "url": "https://gitlab.example.com/code/group/other/-/merge_requests/12",
            })
        );
    }

    #[test]
    fn a_short_page_of_notes_ends_the_paging() {
        assert_eq!(next_page(None, 3, 1), None);
        assert_eq!(next_page(None, PAGE_SIZE, 1), Some(2));
        assert_eq!(next_page(Some(5), 3, 1), Some(5));
    }
}
