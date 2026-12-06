//! The request payloads of the scheduled-task methods, decoded as the
//! original contracts decode them.

use serde_json::{Map, Value, json};

use super::decode::{
    Decoded, array, boolean, git_ref, invalid, literal, null_or, object, optional, required,
    string, trimmed,
};
use super::schedule::{self, UpsertSchedule};
use super::time::js_trim;

const THREAD_MODES: &[&str] = &["new_thread", "continue", "fresh_session"];
const RUNTIME_MODES: &[&str] = &[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
const INTERACTION_MODES: &[&str] = &["default", "plan"];
const ACTORS: &[&str] = &["user", "agent", "system"];
const CREATION_SOURCES: &[&str] = &["web", "mobile", "mcp", "provider", "server"];
/// `PROJECT_TRACKED_FOLDERS_MAX`.
const TRACKED_FOLDERS_MAX: usize = 128;

/// `ScheduledTaskUpsertInput`.
pub struct UpsertInput {
    pub id: Option<String>,
    pub require_existing: bool,
    pub command_id: Option<String>,
    pub title: String,
    pub prompt: String,
    pub enabled: bool,
    pub schedule: UpsertSchedule,
    pub project_id: String,
    /// Missing and `null` both keep the stored thread.
    pub thread_id: Option<String>,
    pub unbind_thread: bool,
    pub thread_mode: Option<String>,
    pub workspace_strategy: Value,
    pub model_selection: Value,
    pub runtime_mode: String,
    pub interaction_mode: String,
    pub created_by: Option<String>,
    pub creation_source: Option<String>,
}

pub fn upsert(payload: &Value) -> Decoded<UpsertInput> {
    let map = object(payload, "payload")?;
    let path = "";
    let owned = |value: &str| value.to_owned();
    Ok(UpsertInput {
        id: optional(map, path, "id", trimmed)?,
        require_existing: optional(map, path, "requireExisting", boolean)?.unwrap_or(false),
        command_id: optional(map, path, "commandId", trimmed)?,
        title: required(map, path, "title", trimmed)?,
        prompt: required(map, path, "prompt", trimmed)?,
        enabled: required(map, path, "enabled", boolean)?,
        schedule: required(map, path, "schedule", |value, path| {
            schedule::decode(value, path, true)
        })?,
        project_id: required(map, path, "projectId", trimmed)?,
        thread_id: optional(map, path, "threadId", |value, path| {
            null_or(value, path, trimmed)
        })?
        .flatten(),
        unbind_thread: optional(map, path, "unbindThread", boolean)?.unwrap_or(false),
        thread_mode: optional(map, path, "threadMode", |value, path| {
            literal(value, path, THREAD_MODES)
        })?
        .map(owned),
        workspace_strategy: required(map, path, "workspaceStrategy", workspace_strategy)?,
        model_selection: required(map, path, "modelSelection", model_selection)?,
        runtime_mode: owned(required(map, path, "runtimeMode", |value, path| {
            literal(value, path, RUNTIME_MODES)
        })?),
        interaction_mode: owned(required(map, path, "interactionMode", |value, path| {
            literal(value, path, INTERACTION_MODES)
        })?),
        created_by: optional(map, path, "createdBy", |value, path| {
            literal(value, path, ACTORS)
        })?
        .map(owned),
        creation_source: optional(map, path, "creationSource", |value, path| {
            literal(value, path, CREATION_SOURCES)
        })?
        .map(owned),
    })
}

/// `OrchestrationV2ThreadLaunchWorkspaceStrategy`.
fn workspace_strategy(value: &Value, path: &str) -> Decoded<Value> {
    let map = object(value, path)?;
    let kind = required(map, path, "type", |value, path| {
        literal(value, path, &["root", "existing_worktree", "worktree"])
    })?;
    let mut strategy = Map::new();
    strategy.insert("type".into(), kind.into());
    match kind {
        "existing_worktree" => {
            let worktree = required(map, path, "worktreePath", trimmed)?;
            strategy.insert("worktreePath".into(), worktree.into());
        }
        "worktree" => {
            let base = required(map, path, "baseRef", git_ref)?;
            strategy.insert("baseRef".into(), base.into());
        }
        _ => {}
    }
    if let Some(branch) = optional(map, path, "branch", git_ref)? {
        strategy.insert("branch".into(), branch.into());
    }
    if kind == "worktree" {
        if let Some(from_origin) = optional(map, path, "startFromOrigin", boolean)? {
            strategy.insert("startFromOrigin".into(), from_origin.into());
        }
        let repositories = optional(map, path, "repositories", |value, path| {
            let items = array(value, path)?;
            if items.len() > TRACKED_FOLDERS_MAX {
                return invalid(path, "at most 128 repositories");
            }
            items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    let path = format!("{path}[{index}]");
                    let folder = object(item, &path)?;
                    Ok(json!({"path": required(folder, &path, "path", trimmed)?}))
                })
                .collect::<Decoded<Vec<_>>>()
        })?;
        if let Some(repositories) = repositories {
            strategy.insert("repositories".into(), repositories.into());
        }
    }
    Ok(Value::Object(strategy))
}

/// `ModelSelection`: a legacy `provider` names the instance, and legacy
/// option objects become the `{id, value}` list.
fn model_selection(value: &Value, path: &str) -> Decoded<Value> {
    let map = object(value, path)?;
    let instance = match (map.get("instanceId"), map.get("provider")) {
        (Some(instance), _) => instance,
        (None, Some(provider)) if provider.is_string() => provider,
        _ => return invalid(&format!("{path}.instanceId"), "a provider instance id"),
    };
    let instance = trimmed(instance, &format!("{path}.instanceId"))?;
    let slug = instance
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && instance.len() <= 64
        && instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !slug {
        return invalid(&format!("{path}.instanceId"), "a provider instance id");
    }
    let model = required(map, path, "model", trimmed)?;
    let mut selection = json!({"instanceId": instance, "model": model});
    if let Some(options) = optional(map, path, "options", |value, path| {
        null_or(value, path, option_selections)
    })?
    .flatten()
    {
        selection["options"] = options;
    }
    Ok(selection)
}

/// `ProviderOptionSelections`: the list, or a legacy object of id to value.
fn option_selections(value: &Value, path: &str) -> Decoded<Value> {
    let selection_value = |value: &Value, path: &str| -> Decoded<Value> {
        match value {
            Value::Bool(flag) => Ok(Value::Bool(*flag)),
            _ => trimmed(value, path).map(Value::String),
        }
    };
    match value {
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let path = format!("{path}[{index}]");
                let entry = object(item, &path)?;
                Ok(json!({
                    "id": required(entry, &path, "id", trimmed)?,
                    "value": required(entry, &path, "value", selection_value)?,
                }))
            })
            .collect::<Decoded<Vec<_>>>()
            .map(Value::Array),
        Value::Object(record) => Ok(Value::Array(
            record
                .iter()
                .filter_map(|(key, value)| {
                    let id = js_trim(key);
                    let value = match value {
                        Value::String(text) if !js_trim(text).is_empty() => {
                            Value::String(js_trim(text).to_owned())
                        }
                        Value::Bool(flag) => Value::Bool(*flag),
                        _ => return None,
                    };
                    (!id.is_empty()).then(|| json!({"id": id, "value": value}))
                })
                .collect(),
        )),
        _ => invalid(path, "a list of option selections"),
    }
}

/// Inputs that only name a task.
pub fn task_id(payload: &Value) -> Decoded<String> {
    required(object(payload, "payload")?, "", "id", trimmed)
}

pub fn set_enabled(payload: &Value) -> Decoded<(String, bool)> {
    let map = object(payload, "payload")?;
    Ok((
        required(map, "", "id", trimmed)?,
        required(map, "", "enabled", boolean)?,
    ))
}

/// `(id, deliveryId, acceptAnyOutcome)`; the list input has no delivery id.
pub fn deliveries(payload: &Value, with_delivery: bool) -> Decoded<(String, Option<String>, bool)> {
    let map = object(payload, "payload")?;
    let id = required(map, "", "id", trimmed)?;
    let delivery = if with_delivery {
        Some(required(map, "", "deliveryId", trimmed)?)
    } else {
        None
    };
    let any = optional(map, "", "acceptAnyOutcome", boolean)?.unwrap_or(false);
    Ok((id, delivery, any))
}

/// `Schema.Struct({})`: any object.
pub fn empty(payload: &Value) -> Decoded<()> {
    object(payload, "payload").map(|_| ())
}

/// The workflows' `{ changes?: boolean }`.
pub fn changes(payload: &Value) -> Decoded<bool> {
    let map = object(payload, "payload")?;
    Ok(optional(map, "", "changes", boolean)?.unwrap_or(false))
}

pub fn run_id(payload: &Value) -> Decoded<String> {
    required(object(payload, "payload")?, "", "runId", string)
}

/// `WorkflowRunsAboutInput`; only `subject` matters without stored runs.
pub fn about(payload: &Value) -> Decoded<String> {
    let map = object(payload, "payload")?;
    for key in ["issue", "pullRequest"] {
        optional(map, "", key, object)?;
    }
    required(map, "", "subject", string)
}

/// `(name, source)` of a definition save, or `(name, None)` of a delete.
pub fn definition(payload: &Value, with_source: bool) -> Decoded<(String, Option<String>)> {
    let map = object(payload, "payload")?;
    let name = required(map, "", "name", string)?;
    let source = if with_source {
        Some(required(map, "", "source", string)?)
    } else {
        None
    };
    Ok((name, source))
}
