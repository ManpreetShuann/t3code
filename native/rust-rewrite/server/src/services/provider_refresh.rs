//! `server.refreshProviders` (`apps/server/src/ws.ts`).
//!
//! The original re-probes providers and answers the registry's snapshots.
//! This server runs no probe, so a refresh answers the snapshots
//! [`provider_snapshots`](super::provider_snapshots) lists, shaped as the
//! handler shapes them. A per-folder workspace scan is not ported: a reply
//! for one instance and folder carries no `workspaceSnapshots`.

use serde_json::{Value, json};

use super::provider_snapshots::snapshots;
use super::settings::invalid_payload;
use super::{Dispatch, ServiceContext, missing_scope};

const TAG: &str = "server.refreshProviders";
const SCOPE: &str = "orchestration:read";
const BOOLEANS: &[&str] = &[
    "fresh",
    "refreshModels",
    "modelCatalogOnly",
    "limitsOnly",
    "reloadSecrets",
    "workspaceSnapshotsOnDemand",
    "usageLimitsCommand",
    "providerCatalogsOnDemand",
    "omitProviders",
    "machineCatalog",
];

pub fn owns(tag: &str) -> bool {
    tag == TAG
}

struct Input {
    instance_id: Option<String>,
    cwd: Option<String>,
    flags: Vec<&'static str>,
}

impl Input {
    fn flag(&self, name: &str) -> bool {
        self.flags.contains(&name)
    }
}

/// The payload struct: optional trimmed non-empty strings and booleans, each
/// absent or of its type.
fn decode(payload: &Value) -> Result<Input, String> {
    let fields = payload.as_object().ok_or("Expected an object")?;
    let text = |key: &str| -> Result<Option<String>, String> {
        match fields.get(key) {
            None => Ok(None),
            Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.clone())),
            Some(_) => Err(format!("Expected a non-empty string at [\"{key}\"]")),
        }
    };
    let mut flags = Vec::new();
    for name in BOOLEANS {
        match fields.get(*name) {
            None => {}
            Some(Value::Bool(true)) => flags.push(*name),
            Some(Value::Bool(false)) => {}
            Some(_) => return Err(format!("Expected a boolean at [\"{name}\"]")),
        }
    }
    Ok(Input {
        instance_id: text("instanceId")?,
        cwd: text("cwd")?,
        flags,
    })
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if !owns(tag) {
        return None;
    }
    let input = match decode(payload) {
        Ok(input) => input,
        Err(message) => return Some(invalid_payload(tag, message)),
    };
    if !ctx.has_scope(SCOPE) {
        return Some(missing_scope(SCOPE));
    }
    let state_dir = ctx.state_dir.clone();
    let providers = tokio::task::spawn_blocking(move || snapshots(&state_dir))
        .await
        .ok()?;
    Some(Dispatch::Success(
        json!({"providers": reply(&input, providers)}),
    ))
}

/// The tail of the handler: which snapshots the reply carries.
fn reply(input: &Input, providers: Vec<Value>) -> Vec<Value> {
    if input.flag("modelCatalogOnly") || input.flag("limitsOnly") {
        return Vec::new();
    }
    let scoped = input.instance_id.as_ref().zip(input.cwd.as_ref());
    if input.flag("omitProviders") && scoped.is_none() {
        return Vec::new();
    }
    if !input.flag("workspaceSnapshotsOnDemand") {
        return providers;
    }
    let Some((instance_id, _)) = scoped else {
        return providers
            .into_iter()
            .map(|mut provider| {
                if let Some(fields) = provider.as_object_mut() {
                    fields.remove("workspaceSnapshots");
                }
                provider
            })
            .collect();
    };
    providers
        .into_iter()
        .filter(|provider| provider["instanceId"] == instance_id.as_str())
        .map(|mut provider| {
            provider["models"] = json!([]);
            provider["slashCommands"] = json!([]);
            provider["skills"] = json!([]);
            provider
        })
        .collect()
}
