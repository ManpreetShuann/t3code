//! The pieces both GitLab drivers read the same way: a REST user, a label reference, and the
//! award emoji GitLab keeps in place of reactions.

use serde_json::{Map, Value, json};

/// `PAGE_SIZE`: GitLab's ceiling on `per_page`, which every bounded read asks for.
pub const PAGE_SIZE: usize = 100;

/// A trimmed string, or nothing for an absent or blank one.
pub fn trimmed(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

pub fn field(value: &Value, key: &str) -> Option<String> {
    trimmed(value.get(key))
}

pub fn option_string(value: Option<String>) -> Value {
    match value {
        Some(text) => json!(text),
        None => Value::Null,
    }
}

pub fn rows(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

pub fn array(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// `toActor`: GitLab names a person by `username`, and a row without one is nobody.
pub fn actor(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|raw| raw.is_object()) else {
        return Value::Null;
    };
    match field(raw, "username") {
        None => Value::Null,
        Some(login) => json!({
            "login": login,
            "name": option_string(field(raw, "name")),
            "avatarUrl": option_string(field(raw, "avatar_url")),
        }),
    }
}

pub fn actors(raw: &Value, key: &str) -> Vec<Value> {
    array(raw, key)
        .iter()
        .map(|entry| actor(Some(entry)))
        .filter(|entry| !entry.is_null())
        .collect()
}

/// `toLabels`: `with_labels_details=true` answers label objects; a host that ignores it still
/// sends names.
pub fn labels(raw: &Value, key: &str) -> Vec<Value> {
    array(raw, key)
        .iter()
        .filter_map(|label| match label {
            Value::String(name) => {
                let name = name.trim();
                (!name.is_empty()).then(|| json!({ "name": name, "color": Value::Null }))
            }
            label => {
                let name = field(label, "name")?;
                Some(json!({
                    "name": name,
                    "color": option_string(field(label, "color")),
                    "description": option_string(field(label, "description")),
                }))
            }
        })
        .collect()
}

/// `GITLAB_AWARD_BY_CONTENT`: the award emoji GitLab keeps for each reaction the contract names.
pub const AWARDS: [(&str, &str); 8] = [
    ("thumbs-up", "thumbsup"),
    ("thumbs-down", "thumbsdown"),
    ("laugh", "laughing"),
    ("hooray", "tada"),
    ("confused", "confused"),
    ("heart", "heart"),
    ("rocket", "rocket"),
    ("eyes", "eyes"),
];

/// `gitLabAwardName`.
pub fn award_name(content: &str) -> Option<&'static str> {
    AWARDS
        .iter()
        .find(|(reaction, _)| *reaction == content)
        .map(|(_, name)| *name)
}

/// `CONTENT_BY_GITLAB_AWARD`.
pub fn award_content(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    AWARDS
        .iter()
        .find(|(_, award)| *award == lower)
        .map(|(reaction, _)| *reaction)
}

/// `toReactions`: one group per reaction, in the order GitLab first named each, with the viewer
/// kept out of the actors so a surface never shows them twice.
pub fn reactions(awards: &[Value], viewer: Option<&str>) -> Vec<Value> {
    let viewer = viewer.map(str::to_ascii_lowercase);
    let mut order: Vec<&'static str> = Vec::new();
    let mut counts: Map<String, Value> = Map::new();
    for award in awards {
        let Some(content) = field(award, "name").and_then(|name| award_content(&name)) else {
            continue;
        };
        let Some(username) = trimmed(award.get("user").and_then(|user| user.get("username")))
        else {
            continue;
        };
        if !order.contains(&content) {
            order.push(content);
            counts.insert(
                content.to_owned(),
                json!({ "content": content, "count": 0, "actors": [], "viewerHasReacted": false }),
            );
        }
        let group = counts.get_mut(content).expect("inserted above");
        group["count"] = json!(group["count"].as_i64().unwrap_or(0) + 1);
        if viewer
            .as_deref()
            .is_some_and(|viewer| username.to_ascii_lowercase() == viewer)
        {
            group["viewerHasReacted"] = json!(true);
        } else if let Some(actors) = group["actors"].as_array_mut() {
            actors.push(json!(username));
        }
    }
    order
        .into_iter()
        .filter_map(|content| counts.get(content).cloned())
        .collect()
}

/// The numeric part of a GraphQL note id, which is `gid://gitlab/Note/42`.
pub fn note_id(global_id: Option<&Value>) -> Option<String> {
    let id = trimmed(global_id)?;
    let last = id.rsplit('/').next()?;
    (!last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit())).then(|| last.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reaction_group_counts_the_viewer_without_naming_them() {
        let awards = vec![
            json!({ "name": "thumbsup", "user": { "username": "octo" } }),
            json!({ "name": "thumbsup", "user": { "username": "ada" } }),
            json!({ "name": "shrug", "user": { "username": "ada" } }),
        ];
        assert_eq!(
            reactions(&awards, Some("octo")),
            vec![json!({
                "content": "thumbs-up",
                "count": 2,
                "actors": ["ada"],
                "viewerHasReacted": true,
            })]
        );
    }

    #[test]
    fn a_label_reference_reads_as_a_name_or_an_object() {
        let raw = json!({ "labels": ["bug", { "name": "ui", "color": "#fff" }] });
        assert_eq!(
            labels(&raw, "labels"),
            vec![
                json!({ "name": "bug", "color": null }),
                json!({ "name": "ui", "color": "#fff", "description": null }),
            ]
        );
    }

    #[test]
    fn a_graphql_note_id_is_its_last_segment() {
        assert_eq!(
            note_id(Some(&json!("gid://gitlab/Note/42"))),
            Some("42".to_owned())
        );
        assert_eq!(note_id(Some(&json!("gid://gitlab/Note/x"))), None);
    }
}
