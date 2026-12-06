//! `tools.list`, as apps/server/src/mcp/resolveAgentTools.ts lists it: the
//! MCP servers a thread's sessions get, with the project's overrides applied.
//!
//! Skills come from the providers' own workspace scans in the original. This
//! lane holds no provider instances, so the skills list is empty; the MCP
//! servers come from settings, which this lane does keep.

use std::{collections::BTreeMap, path::Path};

use serde_json::{Value, json};

use super::wire;

pub struct ListInput {
    pub project_id: Option<String>,
}

pub fn decode(payload: &Value) -> Result<ListInput, String> {
    let fields = wire::object(payload, "payload")?;
    if let Some(thread_id) = fields.get("threadId").filter(|value| !value.is_null()) {
        wire::id(Some(thread_id), "threadId")?;
    }
    let project_id = match fields.get("projectId").filter(|value| !value.is_null()) {
        Some(value) => Some(wire::id(Some(value), "projectId")?),
        None => None,
    };
    Ok(ListInput { project_id })
}

fn settings_error(state_dir: &Path, cause: &str) -> Value {
    json!({
        "_tag": "ServerSettingsError",
        "settingsPath": state_dir.join("settings.json").to_string_lossy(),
        // `ServerSettingsOperation`, as the original's reader reports it.
        "operation": "read-file",
        "cause": { "name": "Error", "message": cause },
    })
}

struct Server {
    name: String,
    summary: String,
    defined_by: &'static str,
    settings_enabled: bool,
    enabled: bool,
}

/// `mcpServerTransportSummary`: a command line or a URL, never a secret.
fn transport_summary(transport: &Value) -> Option<String> {
    match transport.get("type")?.as_str()? {
        "stdio" => {
            let command = transport.get("command")?.as_str()?.to_owned();
            let args = transport
                .get("args")
                .and_then(Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Some(
                std::iter::once(command)
                    .chain(args)
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }
        _ => Some(transport.get("url")?.as_str()?.to_owned()),
    }
}

pub fn list(state_dir: &Path, input: &ListInput) -> Result<Value, Value> {
    let path = state_dir.join("settings.json");
    let settings: Value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|error| settings_error(state_dir, &error.to_string()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(settings_error(state_dir, &error.to_string())),
    };
    let environment = settings
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let project_entries = input
        .project_id
        .as_ref()
        .and_then(|project_id| {
            settings
                .get("projectSettingsOverrides")?
                .get(project_id)?
                .get("mcpServers")?
                .as_object()
                .cloned()
        })
        .unwrap_or_default();

    // `mergeProjectMcpServers`: the project adds to and switches the
    // environment's entries instead of replacing the whole value.
    let mut merged: BTreeMap<String, Value> = environment
        .iter()
        .map(|(name, server)| (name.clone(), server.clone()))
        .collect();
    for (name, entry) in &project_entries {
        let enabled = entry
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        match entry.get("transport") {
            Some(transport) if !transport.is_null() => {
                merged.insert(
                    name.clone(),
                    json!({ "enabled": enabled, "transport": transport }),
                );
            }
            _ => {
                if let Some(inherited) = environment.get(name) {
                    let mut server = inherited.clone();
                    server["enabled"] = json!(enabled);
                    merged.insert(name.clone(), server);
                }
            }
        }
    }

    let mut servers: Vec<Server> = Vec::new();
    for (name, server) in &merged {
        let Some(summary) = server.get("transport").and_then(transport_summary) else {
            continue;
        };
        let enabled = server
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let own_transport = project_entries
            .get(name)
            .and_then(|entry| entry.get("transport"))
            .is_some_and(|transport| !transport.is_null());
        servers.push(Server {
            name: name.clone(),
            summary,
            defined_by: if own_transport { "project" } else { "settings" },
            settings_enabled: enabled,
            // A thread's own overrides live with the thread, which this lane
            // does not keep, so a thread's switches are the project's.
            enabled,
        });
    }
    // `toSorted(byName)` with `localeCompare`; the keys are ASCII server names.
    servers.sort_by(|left, right| left.name.cmp(&right.name));

    Ok(json!({
        "mcpServers": servers.iter().map(|server| json!({
            "name": server.name,
            "summary": server.summary,
            "definedBy": server.defined_by,
            "settingsEnabled": server.settings_enabled,
            "enabled": server.enabled,
        })).collect::<Vec<_>>(),
        "skills": [],
    }))
}
