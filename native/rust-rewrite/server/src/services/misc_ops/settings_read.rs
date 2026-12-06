//! The few settings this family reads, straight from `<state_dir>/settings.json`.
//!
//! The original reads them through `ServerSettingsService.getSettings`, whose
//! decoding fills missing keys from the defaults; only three keys matter here
//! and each defaults to empty (`providerInstances` `{}`, `textGenerators` `{}`,
//! `guestSharingEnabled` `false`), so a file without them reads as the
//! original's own defaults. A file that cannot be read at all is an error, as
//! `getSettings` failing is for every caller in this family.

use std::{fs, io, path::Path};

use serde_json::{Map, Value};

pub struct Settings {
    pub values: Map<String, Value>,
}

/// Why the settings could not be read. Every caller maps it to its own typed
/// error, as the original's `Effect.mapError` does at each call site.
pub struct ReadError {
    pub message: String,
}

pub fn load(state_dir: &Path) -> Result<Settings, ReadError> {
    let path = state_dir.join("settings.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::from("{}"),
        Err(error) => {
            return Err(ReadError {
                message: format!("Could not read {}: {error}", path.display()),
            });
        }
    };
    // The original's settings store falls back to restricted defaults for a
    // file it cannot decode rather than failing, so an unreadable file reads as
    // settings that hold none of these keys.
    let values = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    Ok(Settings { values })
}

impl Settings {
    /// `settings.guestSharingEnabled`.
    pub fn guest_sharing_enabled(&self) -> bool {
        self.values
            .get("guestSharingEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn map(&self, key: &str) -> Map<String, Value> {
        self.values
            .get(key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    }

    pub fn provider_instances(&self) -> Map<String, Value> {
        self.map("providerInstances")
    }

    /// `textGeneratorForSelection`: the entry saved under that instance id, if any.
    pub fn text_generator(&self, instance_id: &str) -> Option<Value> {
        self.map("textGenerators").get(instance_id).cloned()
    }
}

/// `resolveProviderInstanceEnabled`: `enabled` on the instance, else on its
/// config, else the driver's default. Grok is never enabled.
pub fn instance_enabled(instance: &Value) -> bool {
    let driver = instance.get("driver").and_then(Value::as_str).unwrap_or("");
    if driver == "grok" {
        return false;
    }
    let instance_flag = instance.get("enabled").and_then(Value::as_bool);
    let config_flag = instance
        .get("config")
        .and_then(Value::as_object)
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    if instance_flag == Some(false) || config_flag == Some(false) {
        return false;
    }
    instance_flag
        .or(config_flag)
        .unwrap_or_else(|| default_enabled_for_driver(driver))
}

/// `DEFAULT_DISABLED_PROVIDER_DRIVERS`, which must match each driver's own
/// `enabled` decoding default.
fn default_enabled_for_driver(driver: &str) -> bool {
    !matches!(
        driver,
        "cursor" | "fx" | "kiro" | "muse" | "pi" | "opencode" | "antigravity"
    )
}

/// The last value an instance's environment gives for `name`, as the original's
/// `findLast` takes it.
pub fn instance_environment<'a>(instance: &'a Value, name: &str) -> Option<&'a str> {
    instance
        .get("environment")
        .and_then(Value::as_array)?
        .iter()
        .rev()
        .find(|variable| variable.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|variable| variable.get("value"))
        .and_then(Value::as_str)
}

/// `expandHomePath`: a leading `~` means the home directory.
pub fn expand_home(value: &str, home: &Path) -> String {
    if value.is_empty() {
        return String::new();
    }
    if value == "~" {
        return home.to_string_lossy().into_owned();
    }
    match value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None => value.to_owned(),
    }
}
