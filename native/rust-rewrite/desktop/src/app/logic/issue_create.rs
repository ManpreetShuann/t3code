//! Creating an issue from the Issues route: which scopes can take one and the
//! `issues.create` request (`IssueCreateInput` in packages/contracts/src/issue.ts).

use serde_json::{Value, json};

pub(crate) const TITLE_MAX: usize = 1024;
pub(crate) const BODY_MAX: usize = 65_536;
pub(crate) const LABELS_MAX: usize = 50;
pub(crate) const ASSIGNEES_MAX: usize = 25;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Scope {
    pub(crate) project_id: String,
    pub(crate) tracker: String,
    pub(crate) host: Option<String>,
    pub(crate) scope: String,
    pub(crate) project: Option<String>,
}

impl Scope {
    fn key(&self) -> (String, String, Option<String>, String) {
        (self.project_id.clone(), self.tracker.clone(), self.host.clone(), self.scope.clone())
    }

    /// What a picker shows: the project when the listing named it, else the scope.
    pub(crate) fn label(&self) -> String {
        match &self.project {
            Some(project) if *project != self.scope => format!("{project} \u{b7} {}", self.scope),
            _ => self.scope.clone(),
        }
    }
}

fn scope_of(value: &Value, project: Option<&str>) -> Option<Scope> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned);
    Some(Scope {
        project_id: text("projectId")?,
        tracker: text("tracker")?,
        host: text("host"),
        scope: text("scope")?,
        project: project.map(str::to_owned),
    })
}

/// The scopes a listing covers: its own `scopes`, or the ones its rows came from.
pub(crate) fn scopes(reply: &Value) -> Vec<Scope> {
    let mut found: Vec<Scope> = Vec::new();
    let listed = reply.get("scopes").and_then(Value::as_array).into_iter().flatten().filter_map(|scope| scope_of(scope, None));
    let from_rows = reply
        .get("entries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| scope_of(entry, entry.get("projectTitle").and_then(Value::as_str)));
    for scope in listed.chain(from_rows) {
        match found.iter_mut().find(|known| known.key() == scope.key()) {
            Some(known) => known.project = known.project.take().or(scope.project),
            None => found.push(scope),
        }
    }
    found
}

fn names(draft: &str, max: usize, what: &str) -> Result<Vec<String>, String> {
    let mut found: Vec<String> = Vec::new();
    for name in draft.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        if !found.iter().any(|known| known == name) {
            found.push(name.to_owned());
        }
    }
    if found.len() > max {
        return Err(format!("Use at most {max} {what}."));
    }
    Ok(found)
}

/// Validates the form and builds the request.
pub(crate) fn create_request(scope: &Scope, title: &str, body: &str, labels: &str, assignees: &str) -> Result<(&'static str, Value), String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Give the issue a title.".into());
    }
    if title.chars().count() > TITLE_MAX {
        return Err(format!("The title can be at most {TITLE_MAX} characters."));
    }
    if body.chars().count() > BODY_MAX {
        return Err(format!("The description can be at most {BODY_MAX} characters."));
    }
    let mut payload = json!({
        "projectId": scope.project_id,
        "tracker": scope.tracker,
        "scope": scope.scope,
        "title": title,
        "body": body,
        "labels": names(labels, LABELS_MAX, "labels")?,
        "assignees": names(assignees, ASSIGNEES_MAX, "assignees")?,
    });
    if let Some(host) = &scope.host {
        payload["host"] = json!(host);
    }
    Ok(("issues.create", payload))
}

/// "Created OWNER/REPO#4" with the link, from `IssueCreateResult`.
pub(crate) fn created(reply: &Value) -> Option<(String, String)> {
    let display = reply.get("displayKey")?.as_str()?;
    let url = reply.get("url")?.as_str()?;
    Some((format!("Created {display}"), url.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope { project_id: "p1".into(), tracker: "github".into(), host: Some("github.com".into()), scope: "org/repo".into(), project: Some("Repo".into()) }
    }

    #[test]
    fn scopes_come_from_the_listing_or_its_rows_without_repeats() {
        let reply = json!({
            "scopes": [{"projectId": "p1", "tracker": "github", "host": "github.com", "scope": "org/repo"}],
            "entries": [
                {"projectId": "p1", "tracker": "github", "host": "github.com", "scope": "org/repo", "projectTitle": "Repo"},
                {"projectId": "p2", "tracker": "linear", "scope": "ENG", "projectTitle": "ENG"},
                {"title": "no scope"},
            ],
        });
        let found = scopes(&reply);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].label(), "Repo \u{b7} org/repo");
        assert_eq!((found[1].host.clone(), found[1].label()), (None, "ENG".to_owned()));
        assert!(scopes(&json!({})).is_empty());
    }

    #[test]
    fn the_request_trims_splits_and_dedupes() {
        let (tag, body) = create_request(&scope(), "  Crash on start  ", "Steps\n", "bug, ui ,bug,", "alice").unwrap();
        assert_eq!(tag, "issues.create");
        assert_eq!(body, json!({"projectId": "p1", "tracker": "github", "scope": "org/repo", "host": "github.com", "title": "Crash on start", "body": "Steps\n", "labels": ["bug", "ui"], "assignees": ["alice"]}));
        let mut hostless = scope();
        hostless.host = None;
        assert!(create_request(&hostless, "t", "", "", "").unwrap().1.get("host").is_none());
    }

    #[test]
    fn the_form_refuses_what_the_contract_refuses() {
        assert_eq!(create_request(&scope(), "   ", "", "", "").unwrap_err(), "Give the issue a title.");
        assert!(create_request(&scope(), &"t".repeat(1025), "", "", "").is_err());
        assert!(create_request(&scope(), "t", &"b".repeat(65_537), "", "").is_err());
        let many = (0..51).map(|index| format!("l{index}")).collect::<Vec<_>>().join(",");
        assert_eq!(create_request(&scope(), "t", "", &many, "").unwrap_err(), "Use at most 50 labels.");
    }

    #[test]
    fn the_result_names_the_new_issue() {
        assert_eq!(created(&json!({"key": "4", "displayKey": "org/repo#4", "url": "https://h/4"})), Some(("Created org/repo#4".into(), "https://h/4".into())));
        assert_eq!(created(&json!({})), None);
    }
}
