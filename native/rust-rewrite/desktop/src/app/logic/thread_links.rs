//! The pull requests and issues a thread is linked to, read from its shell
//! (`pullRequests`, `linkedPullRequest`, `branchPullRequest` and `issues` of
//! `OrchestrationV2ThreadShell`) for the side panel's Pull request and Linked
//! items tabs.

use serde_json::{Value, json};

use super::work_detail::Target;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Link {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) url: Option<String>,
    pub(crate) target: Target,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// The thread's pull requests, linked ones first and the branch's own last, each once.
pub(crate) fn pull_requests(thread: &Value) -> Vec<Link> {
    let project_id = text(thread, "projectId").unwrap_or("");
    let listed = thread.get("pullRequests").and_then(Value::as_array).into_iter().flatten();
    let single = ["linkedPullRequest", "branchPullRequest"].into_iter().filter_map(|key| thread.get(key)).filter(|value| !value.is_null());
    let mut found: Vec<Link> = Vec::new();
    for entry in listed.chain(single) {
        let (Some(repository), Some(number)) = (text(entry, "repository"), entry.get("number").and_then(Value::as_u64)) else { continue };
        if found.iter().any(|link| matches!(&link.target, Target::PullRequest(reference) if reference["repository"] == repository && reference["number"] == number)) {
            continue;
        }
        let mut reference = json!({"projectId": text(entry, "projectId").unwrap_or(project_id), "repository": repository, "number": number});
        if let Some(host) = text(entry, "host") {
            reference["host"] = json!(host);
        }
        let snapshot = entry.get("snapshot").filter(|snapshot| !snapshot.is_null());
        let title = snapshot.and_then(|snapshot| text(snapshot, "title")).map_or_else(|| format!("{repository}#{number}"), str::to_owned);
        let state = snapshot.and_then(|snapshot| text(snapshot, "state")).map(|state| {
            if snapshot.and_then(|snapshot| snapshot.get("isDraft")).and_then(Value::as_bool) == Some(true) && state == "open" { "draft".to_owned() } else { state.to_owned() }
        });
        found.push(Link {
            title,
            subtitle: [Some(format!("{repository}#{number}")), state].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} "),
            url: text(entry, "url").map(str::to_owned),
            target: Target::PullRequest(reference),
        });
    }
    found
}

/// The issues linked to the thread, in the order the shell lists them.
pub(crate) fn issues(thread: &Value) -> Vec<Link> {
    thread
        .get("issues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let mut reference = json!({});
            for key in ["projectId", "tracker", "host", "scope", "key"] {
                reference[key] = entry.get(key).filter(|value| !value.is_null())?.clone();
            }
            Some(Link {
                title: text(entry, "title")?.to_owned(),
                subtitle: [text(entry, "displayKey"), text(entry, "source")].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} "),
                url: text(entry, "url").map(str::to_owned),
                target: Target::Issue(reference),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_requests_merge_every_shell_field_once() {
        let thread = json!({
            "projectId": "p1",
            "pullRequests": [{"host": "github.com", "repository": "o/r", "number": 4, "url": "https://x/4", "source": "created", "snapshot": {"title": "Add it", "state": "open", "isDraft": true}}],
            "linkedPullRequest": {"projectId": "p1", "repository": "o/r", "number": 4, "url": "https://x/4"},
            "branchPullRequest": {"projectId": "p2", "repository": "o/other", "number": 9, "url": "https://x/9"},
        });
        let found = pull_requests(&thread);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].title, "Add it");
        assert_eq!(found[0].subtitle, "o/r#4 \u{b7} draft");
        assert_eq!(found[0].target, Target::PullRequest(json!({"projectId": "p1", "repository": "o/r", "number": 4, "host": "github.com"})));
        assert_eq!(found[1].title, "o/other#9");
        assert_eq!(found[1].target, Target::PullRequest(json!({"projectId": "p2", "repository": "o/other", "number": 9})));
        assert!(pull_requests(&json!({"pullRequests": [], "linkedPullRequest": null})).is_empty());
    }

    #[test]
    fn issues_carry_the_ref_the_detail_call_needs() {
        let thread = json!({"issues": [
            {"projectId": "p1", "tracker": "github", "host": "github.com", "scope": "o/r", "key": "7", "displayKey": "#7", "title": "Crash", "source": "agent", "url": "https://x/7"},
            {"title": "No ref"},
        ]});
        let found = issues(&thread);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].subtitle, "#7 \u{b7} agent");
        assert_eq!(found[0].target, Target::Issue(json!({"projectId": "p1", "tracker": "github", "host": "github.com", "scope": "o/r", "key": "7"})));
    }
}
