//! Issue and pull request detail views of the Work routes: what to ask the
//! server for, how its replies read, and the comment, state and review
//! calls that go back.
//!
//! Wire shapes are `IssueDetail`, `IssueCommentInput`, `IssueSetStateInput`
//! (packages/contracts/src/issue.ts) and `PullRequestDetail`,
//! `PullRequestActivity`, `PullRequestActionInput`,
//! `PullRequestSubmitReviewInput` (packages/contracts/src/pullRequest.ts).

use serde_json::{Value, json};

use crate::app::chat::time::relative_label;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    Issue(Value),
    PullRequest(Value),
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

fn person(value: Option<&Value>) -> Option<String> {
    let value = value?;
    ["login", "name", "displayName"].iter().find_map(|key| text(value, key)).map(str::to_owned)
}

fn pick(raw: &Value, keys: &[&str]) -> Option<Value> {
    let mut found = serde_json::Map::new();
    for key in keys {
        if let Some(value) = raw.get(*key).filter(|value| !value.is_null()) {
            found.insert((*key).to_owned(), value.clone());
        }
    }
    Some(Value::Object(found))
}

/// The ref a list row identifies its item by, or `None` for a row that carries none.
pub(crate) fn target_of(route: &str, raw: &Value) -> Option<Target> {
    match route {
        "issues" => {
            let found = pick(raw, &["projectId", "tracker", "host", "scope", "key"])?;
            ["projectId", "tracker", "scope", "key"].iter().all(|key| found.get(*key).is_some()).then_some(Target::Issue(found))
        }
        "pull-requests" => {
            let found = pick(raw, &["projectId", "host", "repository", "number"])?;
            ["projectId", "repository", "number"].iter().all(|key| found.get(*key).is_some()).then_some(Target::PullRequest(found))
        }
        _ => None,
    }
}

fn with(reference: &Value, extra: Value) -> Value {
    let mut merged = reference.as_object().cloned().unwrap_or_default();
    if let Value::Object(extra) = extra {
        merged.extend(extra);
    }
    Value::Object(merged)
}

pub(crate) fn detail_request(target: &Target) -> (&'static str, Value) {
    match target {
        Target::Issue(reference) => ("issues.detail", reference.clone()),
        Target::PullRequest(reference) => ("pullRequests.detail", reference.clone()),
    }
}

pub(crate) fn activity_request(reference: &Value) -> (&'static str, Value) {
    ("pullRequests.activity", reference.clone())
}

pub(crate) fn comment_request(target: &Target, body: &str) -> Result<(&'static str, Value), &'static str> {
    if body.trim().is_empty() {
        return Err("Write a comment first.");
    }
    Ok(match target {
        Target::Issue(reference) => ("issues.comment", with(reference, json!({"body": body}))),
        Target::PullRequest(reference) => ("pullRequests.comment", with(reference, json!({"body": body}))),
    })
}

pub(crate) fn set_state_request(reference: &Value, state: &str) -> (&'static str, Value) {
    ("issues.setState", with(reference, json!({"state": state})))
}

/// `PullRequestActionInput` for `action`; a merge names the method and the head it was read at.
pub(crate) fn pull_request_action_request(reference: &Value, action: &str, merge_method: Option<&str>, head_sha: Option<&str>) -> (&'static str, Value) {
    let mut extra = json!({"action": action});
    if action == "merge" {
        if let Some(method) = merge_method {
            extra["mergeMethod"] = json!(method);
        }
        if let Some(sha) = head_sha {
            extra["expectedHeadSha"] = json!(sha);
        }
    }
    ("pullRequests.runAction", with(reference, extra))
}

pub(crate) const VERDICTS: [(&str, &str); 3] = [("comment", "Comment"), ("approve", "Approve"), ("request-changes", "Request changes")];

pub(crate) fn verdict_label(verdict: &str) -> &'static str {
    VERDICTS.iter().find(|(value, _)| *value == verdict).map_or("Comment", |(_, label)| label)
}

/// A request-changes or comment-only review needs words; an approval does not.
pub(crate) fn submit_review_request(reference: &Value, verdict: &str, body: &str, head_sha: Option<&str>) -> Result<(&'static str, Value), &'static str> {
    if verdict != "approve" && body.trim().is_empty() {
        return Err("Write a comment first.");
    }
    let mut extra = json!({"verdict": verdict, "body": body, "comments": []});
    if let Some(sha) = head_sha {
        extra["expectedHeadSha"] = json!(sha);
    }
    Ok(("pullRequests.submitReview", with(reference, extra)))
}

pub(crate) fn action_label(action: &str) -> Option<&'static str> {
    Some(match action {
        "merge" => "Merge",
        "close" => "Close",
        "reopen" => "Reopen",
        "ready" => "Ready for review",
        "draft" => "Convert to draft",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Comment {
    pub(crate) author: String,
    pub(crate) when: String,
    pub(crate) body: String,
    pub(crate) note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Detail {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) url: Option<String>,
    pub(crate) facts: Vec<(&'static str, String)>,
    pub(crate) body: String,
    pub(crate) comments: Vec<Comment>,
    pub(crate) events: Vec<String>,
    pub(crate) can_comment: bool,
    /// Issue states it can move to, other than the current one.
    pub(crate) states: Vec<String>,
    /// Pull request actions the viewer may run, as `(action, label)`.
    pub(crate) actions: Vec<(String, &'static str)>,
    pub(crate) verdicts: Vec<&'static str>,
    pub(crate) merge_method: Option<String>,
    pub(crate) head_sha: Option<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

fn comment_of(entry: &Value, now_ms: i64, note: Option<String>) -> Comment {
    Comment {
        author: person(entry.get("author")).unwrap_or_else(|| "Unknown".to_owned()),
        when: text(entry, "createdAt").map(|at| relative_label(at, now_ms)).unwrap_or_default(),
        body: entry.get("body").and_then(Value::as_str).unwrap_or("").to_owned(),
        note,
    }
}

fn event_line(event: &Value, now_ms: i64) -> Option<String> {
    let actor = person(event.get("actor")).unwrap_or_else(|| "Someone".to_owned());
    let detail = text(event, "detail");
    let what = match text(event, "kind")? {
        "closed" => "closed this".to_owned(),
        "reopened" => "reopened this".to_owned(),
        "labeled" => format!("added the label {}", detail.unwrap_or("")),
        "unlabeled" => format!("removed the label {}", detail.unwrap_or("")),
        "assigned" => format!("assigned {}", detail.unwrap_or("someone")),
        "unassigned" => format!("unassigned {}", detail.unwrap_or("someone")),
        "renamed" => format!("renamed this to {}", detail.unwrap_or("")),
        "referenced" => "referenced this".to_owned(),
        "state-changed" => format!("moved this to {}", detail.unwrap_or("another state")),
        _ => return None,
    };
    let when = text(event, "createdAt").map(|at| relative_label(at, now_ms)).unwrap_or_default();
    Some(format!("{actor} {what} \u{b7} {when}"))
}

pub(crate) fn parse_issue(reply: &Value, now_ms: i64) -> Detail {
    let state = reply.get("state").and_then(|state| text(state, "name")).unwrap_or("").to_owned();
    let writable = reply.get("writable").and_then(Value::as_bool).unwrap_or(false);
    let permission = |key: &str| reply.pointer(&format!("/viewerPermissions/{key}")).and_then(Value::as_bool).unwrap_or(true);
    let capability = |key: &str| reply.pointer(&format!("/capabilities/{key}")).and_then(Value::as_bool).unwrap_or(false);
    let display = text(reply, "displayKey").unwrap_or("");
    let labels = reply
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| labels.iter().filter_map(|label| text(label, "name")).collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    let assignees = reply.get("assignees").and_then(Value::as_array).map(|people| people.iter().filter_map(|entry| person(Some(entry))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let mut facts = vec![("State", state.clone())];
    for (label, value) in [("Author", person(reply.get("author")).unwrap_or_default()), ("Assignees", assignees), ("Labels", labels), ("Project", text(reply, "projectTitle").unwrap_or("").to_owned())] {
        if !value.is_empty() {
            facts.push((label, value));
        }
    }
    let linked = reply.get("linkedPullRequests").and_then(Value::as_array).map(|items| {
        items.iter().filter_map(|pull| Some(format!("{}#{} {}", text(pull, "repository")?, pull.get("number")?.as_u64()?, text(pull, "title")?))).collect::<Vec<_>>().join("; ")
    });
    if let Some(linked) = linked.filter(|linked| !linked.is_empty()) {
        facts.push(("Linked pull requests", linked));
    }
    Detail {
        title: text(reply, "title").unwrap_or("").to_owned(),
        subtitle: [display, text(reply, "projectTitle").unwrap_or("")].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(" \u{b7} "),
        url: text(reply, "url").map(str::to_owned),
        facts,
        body: reply.get("body").and_then(Value::as_str).unwrap_or("").to_owned(),
        comments: reply
            .get("comments")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(|entry| comment_of(entry, now_ms, entry.get("internal").and_then(Value::as_bool).filter(|internal| *internal).map(|_| "Internal note".to_owned()))).collect())
            .unwrap_or_default(),
        events: reply.get("events").and_then(Value::as_array).map(|items| items.iter().filter_map(|event| event_line(event, now_ms)).collect()).unwrap_or_default(),
        can_comment: writable && capability("comment") && permission("comment"),
        states: if writable && permission("setState") {
            reply
                .get("states")
                .and_then(Value::as_array)
                .map(|states| states.iter().filter_map(|entry| text(entry, "name")).filter(|name| *name != state).map(str::to_owned).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        },
        actions: Vec::new(),
        verdicts: Vec::new(),
        merge_method: None,
        head_sha: None,
    }
}

pub(crate) fn parse_pull_request(reply: &Value, now_ms: i64) -> Detail {
    let state = text(reply, "state").unwrap_or("");
    let state_label = match (state, reply.get("isDraft").and_then(Value::as_bool).unwrap_or(false)) {
        ("open", true) => "Draft".to_owned(),
        ("open", false) => "Open".to_owned(),
        ("merged", _) => "Merged".to_owned(),
        ("closed", _) => "Closed".to_owned(),
        (other, _) => other.to_owned(),
    };
    let number = reply.get("number").and_then(Value::as_u64).unwrap_or(0);
    let repository = text(reply, "repository").unwrap_or("");
    let count = |key: &str| reply.get(key).and_then(Value::as_u64).unwrap_or(0);
    let mut facts = vec![
        ("State", state_label),
        ("Branches", format!("{} \u{2192} {}", text(reply, "headBranch").unwrap_or(""), text(reply, "baseBranch").unwrap_or(""))),
        ("Changes", format!("+{} \u{2212}{} in {} files", count("additions"), count("deletions"), count("changedFiles"))),
    ];
    let mergeability = match text(reply, "mergeability") {
        Some("mergeable") => Some("No conflicts"),
        Some("conflicting") => Some("Has conflicts"),
        _ => None,
    };
    if let Some(mergeability) = mergeability {
        facts.push(("Mergeability", mergeability.to_owned()));
    }
    if let Some(author) = person(reply.get("author")) {
        facts.push(("Author", author));
    }
    let reviewers = reply.get("reviewers").and_then(Value::as_array).map(|people| people.iter().filter_map(|entry| person(Some(entry))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    if !reviewers.is_empty() {
        facts.push(("Reviewers", reviewers));
    }
    let checks = reply.get("checks").and_then(Value::as_array).map_or(0, Vec::len);
    if checks > 0 {
        facts.push(("Checks", format!("{checks} reported")));
    }
    let permitted = strings(reply.pointer("/viewerPermissions/actions"));
    let offered = strings(reply.pointer("/capabilities/actions"));
    let actions: Vec<(String, &'static str)> = ["merge", "ready", "draft", "close", "reopen"]
        .iter()
        .filter(|action| permitted.iter().any(|allowed| allowed == *action) && (offered.is_empty() || offered.iter().any(|allowed| allowed == *action)))
        .filter_map(|action| action_label(action).map(|label| ((*action).to_owned(), label)))
        .collect();
    let verdict_values = strings(reply.pointer("/viewerPermissions/verdicts"));
    Detail {
        title: text(reply, "title").unwrap_or("").to_owned(),
        subtitle: format!("{repository}#{number}"),
        url: text(reply, "url").map(str::to_owned),
        facts,
        body: reply.get("body").and_then(Value::as_str).unwrap_or("").to_owned(),
        comments: Vec::new(),
        events: Vec::new(),
        can_comment: reply.pointer("/viewerPermissions/comment").and_then(Value::as_bool).unwrap_or(false) && reply.pointer("/capabilities/comment").and_then(Value::as_bool).unwrap_or(false),
        states: Vec::new(),
        actions,
        verdicts: VERDICTS.iter().filter(|(value, _)| verdict_values.iter().any(|allowed| allowed == value)).map(|(value, _)| *value).collect(),
        merge_method: strings(reply.pointer("/capabilities/mergeMethods")).into_iter().next(),
        head_sha: text(reply, "headSha").map(str::to_owned),
    }
}

/// Conversation entries of `pullRequests.activity`, reviews and line comments labelled.
pub(crate) fn parse_activity(reply: &Value, now_ms: i64) -> Vec<Comment> {
    reply
        .get("comments")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|entry| {
                    let note = match text(entry, "kind") {
                        Some("review") => Some(format!("Review{}", text(entry, "reviewState").map(|state| format!(" \u{b7} {}", state.to_lowercase().replace('_', " "))).unwrap_or_default())),
                        Some("review-comment") => Some(text(entry, "path").map_or("Review comment".to_owned(), |path| format!("On {path}"))),
                        _ => None,
                    };
                    comment_of(entry, now_ms, note)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_767_225_600_000;

    fn issue_row() -> Value {
        json!({"projectId": "p1", "tracker": "github", "host": "github.com", "scope": "o/r", "key": "7", "displayKey": "#7", "title": "T", "extra": 1})
    }

    #[test]
    fn rows_become_refs_and_requests_carry_them() {
        let Some(Target::Issue(reference)) = target_of("issues", &issue_row()) else { panic!("no ref") };
        assert_eq!(reference, json!({"projectId": "p1", "tracker": "github", "host": "github.com", "scope": "o/r", "key": "7"}));
        let target = Target::Issue(reference.clone());
        assert_eq!(detail_request(&target), ("issues.detail", reference.clone()));
        assert_eq!(comment_request(&target, "hi").unwrap().1["body"], "hi");
        assert_eq!(comment_request(&target, "  ").unwrap_err(), "Write a comment first.");
        assert_eq!(set_state_request(&reference, "Closed").1["state"], "Closed");
        assert!(target_of("issues", &json!({"projectId": "p1"})).is_none());
        assert!(target_of("workflows", &issue_row()).is_none());
        let pull = json!({"projectId": "p1", "host": "github.com", "repository": "o/r", "number": 4, "title": "x"});
        let Some(Target::PullRequest(reference)) = target_of("pull-requests", &pull) else { panic!("no ref") };
        assert_eq!(reference, json!({"projectId": "p1", "host": "github.com", "repository": "o/r", "number": 4}));
        assert_eq!(detail_request(&Target::PullRequest(reference)).0, "pullRequests.detail");
    }

    #[test]
    fn issue_details_gate_writes_on_permissions() {
        let reply = json!({
            "displayKey": "#7", "title": "Crash", "projectTitle": "App", "url": "https://x/7", "writable": true,
            "state": {"category": "open", "name": "Open"},
            "author": {"login": "ann"}, "assignees": [{"login": "bob"}], "labels": [{"name": "bug"}],
            "capabilities": {"comment": true}, "viewerPermissions": {"comment": true, "setState": true},
            "states": [{"name": "Open"}, {"name": "Closed"}],
            "body": "It crashes.",
            "comments": [{"author": {"login": "bob"}, "body": "me too", "createdAt": "2025-12-31T23:00:00Z", "internal": true}],
            "events": [{"kind": "labeled", "actor": {"login": "ann"}, "detail": "bug", "createdAt": "2025-12-31T23:30:00Z"}],
            "linkedPullRequests": [{"repository": "o/r", "number": 9, "title": "Fix"}],
        });
        let detail = parse_issue(&reply, NOW);
        assert_eq!(detail.subtitle, "#7 \u{b7} App");
        assert_eq!(detail.states, ["Closed"]);
        assert!(detail.can_comment);
        assert_eq!(detail.comments[0].note.as_deref(), Some("Internal note"));
        assert_eq!(detail.events, ["ann added the label bug \u{b7} 30m ago"]);
        assert_eq!(detail.facts.iter().find(|(label, _)| *label == "Linked pull requests").map(|(_, value)| value.as_str()), Some("o/r#9 Fix"));
        let read_only = parse_issue(&json!({"writable": false, "state": {"name": "Open"}, "states": [{"name": "Closed"}], "capabilities": {"comment": true}}), NOW);
        assert!(!read_only.can_comment);
        assert!(read_only.states.is_empty());
    }

    #[test]
    fn pull_request_details_offer_only_permitted_actions() {
        let reply = json!({
            "repository": "o/r", "number": 4, "title": "Add", "state": "open", "isDraft": true, "headBranch": "f", "baseBranch": "main",
            "additions": 10, "deletions": 2, "changedFiles": 3, "mergeability": "conflicting", "headSha": "abc",
            "capabilities": {"comment": true, "actions": ["merge", "close", "revert"], "mergeMethods": ["squash", "merge"]},
            "viewerPermissions": {"comment": true, "actions": ["merge", "close", "revert", "ready"], "verdicts": ["comment", "approve"]},
        });
        let detail = parse_pull_request(&reply, NOW);
        assert_eq!(detail.facts[0], ("State", "Draft".to_owned()));
        assert_eq!(detail.facts[2].1, "+10 \u{2212}2 in 3 files");
        assert_eq!(detail.actions, [("merge".to_owned(), "Merge"), ("close".to_owned(), "Close")]);
        assert_eq!(detail.verdicts, ["comment", "approve"]);
        assert_eq!(detail.merge_method.as_deref(), Some("squash"));
        let reference = json!({"projectId": "p1", "repository": "o/r", "number": 4});
        assert_eq!(
            pull_request_action_request(&reference, "merge", detail.merge_method.as_deref(), detail.head_sha.as_deref()).1,
            json!({"projectId": "p1", "repository": "o/r", "number": 4, "action": "merge", "mergeMethod": "squash", "expectedHeadSha": "abc"})
        );
        assert_eq!(pull_request_action_request(&reference, "close", Some("squash"), Some("abc")).1["action"], "close");
        assert!(pull_request_action_request(&reference, "close", Some("squash"), Some("abc")).1.get("mergeMethod").is_none());
    }

    #[test]
    fn reviews_need_words_unless_approving() {
        let reference = json!({"projectId": "p1", "repository": "o/r", "number": 4});
        assert_eq!(submit_review_request(&reference, "request-changes", "", None).unwrap_err(), "Write a comment first.");
        assert!(submit_review_request(&reference, "approve", "", None).is_ok());
        let (tag, payload) = submit_review_request(&reference, "comment", "nit", Some("abc")).unwrap();
        assert_eq!(tag, "pullRequests.submitReview");
        assert_eq!(payload["comments"], json!([]));
        assert_eq!(payload["expectedHeadSha"], "abc");
        assert_eq!(verdict_label("request-changes"), "Request changes");
    }

    #[test]
    fn activity_labels_reviews_and_line_comments() {
        let reply = json!({"comments": [
            {"kind": "issue-comment", "author": {"login": "a"}, "body": "x", "createdAt": "2025-12-31T23:00:00Z"},
            {"kind": "review", "author": {"login": "b"}, "body": "y", "reviewState": "CHANGES_REQUESTED", "createdAt": "2025-12-31T23:00:00Z"},
            {"kind": "review-comment", "author": {"login": "c"}, "body": "z", "path": "src/a.rs", "createdAt": "2025-12-31T23:00:00Z"},
        ]});
        let notes: Vec<Option<String>> = parse_activity(&reply, NOW).into_iter().map(|comment| comment.note).collect();
        assert_eq!(notes, [None, Some("Review \u{b7} changes requested".to_owned()), Some("On src/a.rs".to_owned())]);
    }
}
