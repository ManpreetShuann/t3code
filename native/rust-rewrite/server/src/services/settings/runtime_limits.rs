//! `server.getProviderRuntimeModeLimits`: modes a provider instance offers
//! that its settings turn off for a folder. Only Claude reports any: `auto`
//! is off where Claude's settings say `disableAutoMode: "disable"`. This port
//! reads Claude's project sources (`<cwd>/.claude/settings.json` and
//! `settings.local.json`) for a folder inside the workspace; the user,
//! managed and remote sources live in the host's home and are not read.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::store;

const CLAUDE_DRIVER: &str = "claudeAgent";
const MAX_SETTINGS_BYTES: u64 = 1 << 20;

pub struct Input {
    pub instance_id: String,
    pub cwd: String,
}

fn provider_slug(value: &str) -> bool {
    let mut chars = value.chars();
    value.chars().count() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn decode(payload: &Value) -> Result<Input, String> {
    let instance_id = payload
        .get("instanceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| provider_slug(id))
        .ok_or("instanceId: expected a provider instance id")?
        .to_owned();
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .ok_or("cwd: expected a non-empty string")?
        .to_owned();
    Ok(Input { instance_id, cwd })
}

/// The instance's driver, from settings or a built-in instance named for its driver.
fn is_claude_instance(state_dir: &Path, instance_id: &str) -> bool {
    let settings = store::load(state_dir)
        .map(|loaded| loaded.settings)
        .unwrap_or_default();
    match settings
        .get("providerInstances")
        .and_then(|instances| instances.get(instance_id))
    {
        Some(instance) => {
            instance.get("driver").and_then(Value::as_str) == Some(CLAUDE_DRIVER)
                && instance.get("enabled").and_then(Value::as_bool) != Some(false)
        }
        None => instance_id == CLAUDE_DRIVER,
    }
}

fn auto_disabled(settings: &Value) -> bool {
    settings.get("disableAutoMode").and_then(Value::as_str) == Some("disable")
        || settings
            .get("permissions")
            .and_then(|permissions| permissions.get("disableAutoMode"))
            .and_then(Value::as_str)
            == Some("disable")
}

/// A folder inside the workspace, with no `..` escaping it.
fn scan_directory(workspace_root: &Path, cwd: &str) -> Option<PathBuf> {
    let candidate = Path::new(cwd);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        workspace_root.join(candidate)
    };
    let real = joined.canonicalize().ok()?;
    let root = workspace_root.canonicalize().ok()?;
    real.starts_with(&root).then_some(real)
}

fn read_settings(path: &Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SETTINGS_BYTES {
        return None;
    }
    store::lenient_json(&std::fs::read_to_string(path).ok()?)
}

pub fn limits(state_dir: &Path, workspace_root: &Path, input: &Input) -> Value {
    let mut limits = Vec::new();
    if is_claude_instance(state_dir, &input.instance_id)
        && let Some(directory) = scan_directory(workspace_root, &input.cwd)
    {
        let claude = directory.join(".claude");
        let disabled = ["settings.json", "settings.local.json"]
            .iter()
            .filter_map(|name| read_settings(&claude.join(name)))
            .any(|settings| auto_disabled(&settings));
        if disabled {
            limits.push(json!({"mode": "auto", "reason": "project-settings"}));
        }
    }
    json!({ "limits": limits })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_auto_mode_switch_disables_it() {
        assert!(auto_disabled(&json!({"disableAutoMode": "disable"})));
        assert!(auto_disabled(
            &json!({"permissions": {"disableAutoMode": "disable"}})
        ));
        assert!(!auto_disabled(&json!({"disableAutoMode": false})));
        assert!(provider_slug("claudeAgent") && !provider_slug("9x") && !provider_slug("a b"));
    }
}
