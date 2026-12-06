//! `server.updateSettings`: the scopes a patch needs
//! (`requiredScopesForServerSettingsPatch` in packages/contracts/src/settings.ts),
//! patch decoding, and the locked read-apply-normalize-write cycle from
//! apps/server/src/serverSettings.ts.

use std::path::Path;

use serde_json::{Map, Value};

use super::{json_schema, patch, store};
use store::SettingsError;

pub const SETTINGS_WRITE: &str = "settings:write";
pub const PROVIDERS_MANAGE: &str = "providers:manage";
pub const ACCESS_WRITE: &str = "access:write";
pub const ORCHESTRATION_OPERATE: &str = "orchestration:operate";

const ACCESS_KEYS: [&str; 2] = ["requireConnectDeviceApproval", "enablePreviewTunnel"];
const PROVIDER_KEYS: [&str; 6] = [
    "providers",
    "providerInstances",
    "usageLimitSources",
    "textGenerators",
    "secretProviders",
    "mcpServers",
];
/// Top-level `TrimmedString` fields of the patch.
const TRIMMED_KEYS: [&str; 6] = [
    "worktreesDirectory",
    "addProjectBaseDirectory",
    "threadTitleInstructions",
    "branchNamePrefix",
    "branchNameInstructions",
    "reviewGuideInstructions",
];

pub struct Request {
    pub patch: Map<String, Value>,
    pub has_mutation: bool,
}

fn values(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.values())
}

fn carries_project_scripts(patch: &Map<String, Value>) -> bool {
    patch.contains_key("defaultProjectScripts")
        || values(patch.get("projectScriptOverrides")).any(|scripts| !scripts.is_null())
        || values(patch.get("projectSettingsOverrides"))
            .any(|entry| entry.get("defaultProjectScripts").is_some())
}

pub fn required_scopes(patch: &Map<String, Value>) -> Vec<&'static str> {
    let mut providers = false;
    let mut settings = false;
    let mut access = false;
    for key in patch.keys() {
        if ACCESS_KEYS.contains(&key.as_str()) {
            access = true;
        } else if PROVIDER_KEYS.contains(&key.as_str()) {
            providers = true;
        } else {
            settings = true;
        }
    }
    if store::contains_secret_reference(&Value::Object(patch.clone())) {
        providers = true;
    }
    if values(patch.get("secretProviders")).any(Value::is_null) {
        settings = true;
    }
    if values(patch.get("projectSettingsOverrides")).any(|entry| {
        values(entry.get("mcpServers")).any(|server| server.get("transport").is_some())
    }) {
        providers = true;
    }
    let mut scopes = Vec::new();
    if settings || (!providers && !access) {
        scopes.push(SETTINGS_WRITE);
    }
    if providers {
        scopes.push(PROVIDERS_MANAGE);
    }
    if access {
        scopes.push(ACCESS_WRITE);
    }
    if carries_project_scripts(patch) {
        scopes.push(ORCHESTRATION_OPERATE);
    }
    scopes
}

/// The middleware's rule: a provider instance mutation needs
/// `providers:manage`, alone when the patch is empty.
pub fn required_scopes_for_request(request: &Request) -> Vec<&'static str> {
    let mut scopes = required_scopes(&request.patch);
    if request.has_mutation {
        if request.patch.is_empty() {
            scopes = vec![PROVIDERS_MANAGE];
        } else if !scopes.contains(&PROVIDERS_MANAGE) {
            scopes.push(PROVIDERS_MANAGE);
        }
    }
    scopes
}

fn trim(value: &mut Value) {
    if let Value::String(text) = value {
        let trimmed = text.trim();
        if trimmed.len() != text.len() {
            *text = trimmed.to_owned();
        }
    }
}

fn trim_keys(map: &mut Value) {
    if let Value::Object(entries) = map {
        *entries = std::mem::take(entries)
            .into_iter()
            .map(|(key, value)| (key.trim().to_owned(), value))
            .collect();
    }
}

/// Decoding transformations the generated JSON Schema cannot express.
fn trim_patch(patch: &mut Map<String, Value>) {
    for key in TRIMMED_KEYS {
        if let Some(value) = patch.get_mut(key) {
            trim(value);
        }
    }
    if let Some(Value::Object(fields)) = patch.get_mut("observability") {
        fields.values_mut().for_each(trim);
    }
    if let Some(instructions) = patch
        .get_mut("sourceControlWritingStyle")
        .and_then(|style| style.get_mut("customInstructions"))
    {
        trim(instructions);
    }
    if let Some(order) = patch
        .get_mut("setProviderModelOrder")
        .and_then(|order| order.get_mut("modelOrder"))
        .and_then(Value::as_array_mut)
    {
        order.iter_mut().for_each(trim);
    }
    if let Some(prices) = patch.get_mut("usagePriceOverrides") {
        trim_keys(prices);
    }
    if let Some(aliases) = patch.get_mut("usageModelAliases") {
        trim_keys(aliases);
        if let Value::Object(entries) = aliases {
            entries.values_mut().for_each(trim);
        }
    }
}

/// Decodes `{patch, providerInstanceMutation?}`; the message is the reason it failed.
pub fn decode(payload: &Value) -> Result<Request, String> {
    let Some(Value::Object(raw)) = payload.get("patch") else {
        return Err("patch: expected an object".into());
    };
    let mut raw = Value::Object(raw.clone());
    if let Value::Object(patch) = &mut raw {
        trim_patch(patch);
    }
    json_schema::check(store::patch_schema(), &raw)
        .map_err(|problem| format!("patch.{problem}"))?;
    let Value::Object(patch) = json_schema::project(store::patch_schema(), &raw) else {
        return Err("patch: expected an object".into());
    };
    let has_mutation = match payload.get("providerInstanceMutation") {
        None => false,
        Some(Value::Object(mutation)) if mutation.get("type").is_some_and(Value::is_string) => true,
        Some(_) => {
            return Err("providerInstanceMutation: expected a provider instance mutation".into());
        }
    };
    Ok(Request {
        patch,
        has_mutation,
    })
}

fn unsupported(what: &str) -> SettingsError {
    SettingsError::new(
        "normalize",
        format!("{what} is not supported by the native server yet."),
    )
}

/// Applies the patch under the write lock and returns the stored settings.
pub async fn update(
    state_dir: &Path,
    request: &Request,
) -> Result<Map<String, Value>, SettingsError> {
    if request.has_mutation {
        return Err(unsupported("providerInstanceMutation"));
    }
    if let Some(key) = patch::UNSUPPORTED_KEYS
        .iter()
        .find(|key| request.patch.contains_key(**key))
    {
        return Err(unsupported(key));
    }
    if values(request.patch.get("projectSettingsOverrides"))
        .any(|entry| entry.get("mcpServers").is_some())
    {
        return Err(unsupported("projectSettingsOverrides.mcpServers"));
    }
    let lock = store::write_lock(state_dir);
    let _guard = lock.lock().await;
    let loaded = store::load(state_dir)?;
    if !loaded.trusted {
        return Err(SettingsError::new(
            "read-file",
            "settings.json could not be decoded; fix or remove it before saving settings.",
        ));
    }
    let current = loaded.settings;
    let applied = patch::apply(&current, &request.patch, store::project_override_keys());
    let next = normalize(applied)?;
    let next = normalize(store::persist_voice_secrets(state_dir, &current, next)?)?;
    store::write_file(state_dir, &next)?;
    Ok(next)
}

/// `normalizeServerSettings`: encode, decode, idle compaction and legacy project maps.
fn normalize(settings: Map<String, Value>) -> Result<Map<String, Value>, SettingsError> {
    let mut next = store::decode(Value::Object(settings)).map_err(|cause| SettingsError {
        in_memory: true,
        ..SettingsError::new("normalize", cause)
    })?;
    let mode = patch::global_idle_compaction(&next).to_owned();
    patch::with_idle_compaction(&mut next, &mode);
    patch::derive_legacy_project_overrides(&mut next);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn scopes(patch: Value) -> Vec<&'static str> {
        required_scopes(patch.as_object().unwrap())
    }

    #[test]
    fn scopes_follow_the_original_mapping() {
        assert_eq!(scopes(json!({})), vec![SETTINGS_WRITE]);
        assert_eq!(
            scopes(json!({"enablePreviewTunnel": true})),
            vec![ACCESS_WRITE]
        );
        assert_eq!(scopes(json!({"mcpServers": {}})), vec![PROVIDERS_MANAGE]);
        assert_eq!(
            scopes(json!({"secretProviders": {"vault": null}})),
            vec![SETTINGS_WRITE, PROVIDERS_MANAGE]
        );
        assert_eq!(
            scopes(
                json!({"cloudSpeechCredentials": {"openai": {"provider": "p", "reference": "r"}}})
            ),
            vec![SETTINGS_WRITE, PROVIDERS_MANAGE]
        );
        assert_eq!(
            scopes(json!({"projectScriptOverrides": {"p": []}})),
            vec![SETTINGS_WRITE, ORCHESTRATION_OPERATE]
        );
        let request = Request {
            patch: Map::new(),
            has_mutation: true,
        };
        assert_eq!(
            required_scopes_for_request(&request),
            vec![PROVIDERS_MANAGE]
        );
    }
}
