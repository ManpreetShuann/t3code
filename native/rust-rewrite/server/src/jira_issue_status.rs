//! Read-only workflow state projection matching the pinned fork's
//! `packages/issue-tracker-jira/src/server/JiraIssueTracker.ts`.
//! This accepts only the decisive status fields, not a whole issue.

use std::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};

pub const MAX_STATUS_WIRE_BYTES: usize = 16 * 1024;
const MAX_STATUS_NAME_BYTES: usize = 128;
const MAX_CATEGORY_BYTES: usize = 32;
const MAX_TRANSITIONS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueStateCategory {
    Open,
    Closed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct JiraIssueState {
    pub category: IssueStateCategory,
    pub name: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct JiraWorkflowStatus {
    pub state: JiraIssueState,
    pub states: Vec<JiraIssueState>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatusError {
    LimitExceeded,
    Malformed,
    UnsafeLabel,
}

impl fmt::Display for StatusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::LimitExceeded => "Jira workflow status exceeded its limits.",
            Self::Malformed => "Invalid Jira workflow status fields.",
            Self::UnsafeLabel => "Jira workflow status contained an unsupported label.",
        })
    }
}

impl std::error::Error for StatusError {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireStatus {
    name: String,
    status_category: Option<Object<WireCategory>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCategory {
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireWorkflow {
    fields: Object<WireFields>,
    #[serde(default)]
    transitions: Vec<Object<WireTransition>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireFields {
    status: Object<WireStatus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireTransition {
    to: Object<WireStatus>,
}

struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a status-field object")
            }

            fn visit_map<M: MapAccess<'de>>(self, fields: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(fields)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

/// Decode a status-only projection consisting of name and optional
/// statusCategory.key. A missing or unrecognized category remains open,
/// exactly as in the original, without rewriting the supplied name.
pub fn decode_status_json(bytes: &[u8]) -> Result<JiraIssueState, StatusError> {
    let status = decode::<WireStatus>(bytes)?;
    normalize(status).map(|(_, state)| state)
}

/// Decode the minimized issue subset `fields.status` and `transitions[].to`.
/// Callers must strip all other issue/transition fields before using this
/// boundary; movement IDs, descriptions, people and URLs are not accepted.
pub fn decode_workflow_json(bytes: &[u8]) -> Result<JiraWorkflowStatus, StatusError> {
    let workflow = decode::<WireWorkflow>(bytes)?;
    if workflow.transitions.len() > MAX_TRANSITIONS {
        return Err(StatusError::LimitExceeded);
    }
    let (rank, state) = normalize(workflow.fields.0.status.0)?;
    let mut choices = Vec::new();
    if !workflow.transitions.is_empty() {
        choices.push((rank, state.clone()));
        for transition in workflow.transitions {
            let next = normalize(transition.0.to.0)?;
            if let Some(existing) = choices
                .iter_mut()
                .find(|(_, candidate)| candidate.name == next.1.name)
            {
                // Like the pinned Map: a later definition of an exact name
                // replaces its category without changing first insertion order.
                *existing = next;
            } else {
                choices.push(next);
            }
        }
        choices.sort_by_key(|(rank, _)| *rank);
    }
    Ok(JiraWorkflowStatus {
        state,
        states: choices.into_iter().map(|(_, state)| state).collect(),
    })
}

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, StatusError> {
    if bytes.len() > MAX_STATUS_WIRE_BYTES {
        return Err(StatusError::LimitExceeded);
    }
    let Object(data) = serde_json::from_slice(bytes).map_err(|_| StatusError::Malformed)?;
    Ok(data)
}

fn normalize(status: WireStatus) -> Result<(u8, JiraIssueState), StatusError> {
    let key = status
        .status_category
        .as_ref()
        .map(|object| object.0.key.as_str());
    if status.name.len() > MAX_STATUS_NAME_BYTES
        || key.is_some_and(|key| key.len() > MAX_CATEGORY_BYTES)
    {
        return Err(StatusError::LimitExceeded);
    }
    if !safe_label(&status.name)
        || key.is_some_and(|key| {
            !key.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    {
        return Err(StatusError::UnsafeLabel);
    }
    let (rank, category) = match key {
        Some("new") => (0, IssueStateCategory::Open),
        Some("done") => (2, IssueStateCategory::Closed),
        // Includes "indeterminate", missing, and unrecognized categories.
        _ => (1, IssueStateCategory::Open),
    };
    Ok((
        rank,
        JiraIssueState {
            category,
            name: status.name,
        },
    ))
}

// Workflow display labels are not issue summaries or arbitrary HTML. Accept
// bounded letter/number labels with ordinary workflow punctuation, not URLs,
// inline identity fields, control/bidi characters, or markup delimiters.
fn safe_label(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.starts_with('/')
        && !name.contains("//")
        && name.chars().any(char::is_alphanumeric)
        && name.chars().all(|ch| {
            ch.is_alphanumeric()
                || matches!(
                    ch,
                    ' ' | '-' | '_' | '/' | '(' | ')' | '+' | '&' | '\'' | '’'
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn done_is_exact_and_unknown_open_keeps_the_original_name() {
        for (wire, category, name) in [
            (
                r#"{"name":"Completed","statusCategory":{"key":"done"}}"#,
                IssueStateCategory::Closed,
                "Completed",
            ),
            (
                r#"{"name":"Done","statusCategory":{"key":"new"}}"#,
                IssueStateCategory::Open,
                "Done",
            ),
            (
                r#"{"name":"Active","statusCategory":{"key":"indeterminate"}}"#,
                IssueStateCategory::Open,
                "Active",
            ),
            (
                r#"{"name":"QA / Approval","statusCategory":{"key":"custom"}}"#,
                IssueStateCategory::Open,
                "QA / Approval",
            ),
            (
                r#"{"name":"Review","statusCategory":{"key":"DONE"}}"#,
                IssueStateCategory::Open,
                "Review",
            ),
            (
                r#"{"name":"À vérifier","statusCategory":null}"#,
                IssueStateCategory::Open,
                "À vérifier",
            ),
            (r#"{"name":"Waiting"}"#, IssueStateCategory::Open, "Waiting"),
        ] {
            assert_eq!(
                decode_status_json(wire.as_bytes()),
                Ok(JiraIssueState {
                    category,
                    name: name.into()
                })
            );
        }
    }

    #[test]
    fn workflow_states_use_stable_board_order_and_last_exact_name_category() {
        let wire = br#"{
            "fields":{"status":{"name":"In Progress","statusCategory":{"key":"indeterminate"}}},
            "transitions":[
                {"to":{"name":"Done","statusCategory":{"key":"done"}}},
                {"to":{"name":"To Do","statusCategory":{"key":"new"}}},
                {"to":{"name":"Review","statusCategory":{"key":"custom"}}},
                {"to":{"name":"Review","statusCategory":{"key":"indeterminate"}}},
                {"to":{"name":"In Progress","statusCategory":{"key":"done"}}}
            ]
        }"#;
        assert_eq!(
            serde_json::to_value(decode_workflow_json(wire).unwrap()).unwrap(),
            json!({
                "state":{"name":"In Progress","category":"open"},
                "states":[
                    {"name":"To Do","category":"open"},
                    {"name":"Review","category":"open"},
                    {"name":"In Progress","category":"closed"},
                    {"name":"Done","category":"closed"}
                ]
            })
        );
    }

    #[test]
    fn no_offered_transitions_does_not_invent_actions() {
        for wire in [
            br#"{"fields":{"status":{"name":"In Progress"}}}"#.as_slice(),
            br#"{"fields":{"status":{"name":"In Progress"}},"transitions":[]}"#,
        ] {
            let workflow = decode_workflow_json(wire).unwrap();
            assert_eq!(workflow.state.name, "In Progress");
            assert!(workflow.states.is_empty());
        }
    }

    #[test]
    fn strict_input_does_not_accept_whole_issues_identities_links_or_adf() {
        for wire in [
            r#"{"name":"State","id":"10001"}"#,
            r#"{"name":"State","author":{"displayName":"Person"}}"#,
            r#"{"name":"State","statusCategory":{"key":"done","self":"https://redacted.invalid"}}"#,
            r#"{"name":"State","name":"Other"}"#,
            r#"["State",null]"#,
            r#"{"name":"State","statusCategory":["done"]}"#,
        ] {
            assert_eq!(
                decode_status_json(wire.as_bytes()),
                Err(StatusError::Malformed)
            );
        }
        for wire in [
            r#"{"fields":{"status":{"name":"State"},"description":{"type":"doc"}}}"#,
            r#"{"fields":{"status":{"name":"State"}},"transitions":[{"to":{"name":"Done"},"id":"3"}]}"#,
            r#"{"fields":{"status":{"name":"State"}},"transitions":null}"#,
            r#"{"fields":{"status":{"name":"State"}},"transitions":[[{"name":"Done"}]]}"#,
        ] {
            assert_eq!(
                decode_workflow_json(wire.as_bytes()),
                Err(StatusError::Malformed)
            );
        }
        for name in [
            "",
            " State",
            "state\nvalue",
            "https://private.invalid",
            "<b>State</b>",
            "user@private",
            "bidi\u{202e}",
            "/tmp/file",
        ] {
            let wire = serde_json::to_vec(&json!({"name":name})).unwrap();
            assert_eq!(decode_status_json(&wire), Err(StatusError::UnsafeLabel));
        }
    }

    #[test]
    fn rejects_oversized_wire_status_and_transition_sets() {
        assert_eq!(
            decode_status_json(&vec![b' '; MAX_STATUS_WIRE_BYTES + 1]),
            Err(StatusError::LimitExceeded)
        );
        for wire in [
            json!({"name":"a".repeat(MAX_STATUS_NAME_BYTES + 1)}),
            json!({"name":"Open","statusCategory":{"key":"x".repeat(MAX_CATEGORY_BYTES + 1)}}),
        ] {
            assert_eq!(
                decode_status_json(&serde_json::to_vec(&wire).unwrap()),
                Err(StatusError::LimitExceeded)
            );
        }
        let wire = json!({
            "fields":{"status":{"name":"Ready"}},
            "transitions":vec![json!({"to":{"name":"Closed"}}); MAX_TRANSITIONS + 1]
        });
        assert_eq!(
            decode_workflow_json(&serde_json::to_vec(&wire).unwrap()),
            Err(StatusError::LimitExceeded)
        );
    }
}
