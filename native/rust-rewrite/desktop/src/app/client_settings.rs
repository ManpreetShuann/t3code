//! Device-local settings: the original keeps `ClientSettings` in the
//! browser's storage, so here they live in `client-settings.json` beside the
//! pairing file in the per-user config directory.
//!
//! A `Global` holds the loaded values so any screen can read them; changes are
//! written through before the global is updated.

use std::{fs, io, path::PathBuf};

use gpui::{App, Global};
use serde_json::{Map, Value};

use crate::live::config::ConfigStore;

const FILE: &str = "client-settings.json";

#[derive(Clone, Debug, Default)]
pub(crate) struct ClientSettings {
    directory: Option<PathBuf>,
    values: Value,
}

impl Global for ClientSettings {}

impl ClientSettings {
    pub(crate) fn load(directory: Option<PathBuf>) -> Self {
        let values = directory
            .as_ref()
            .and_then(|directory| fs::read(directory.join(FILE)).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Map::new()));
        Self { directory, values }
    }

    pub(crate) fn values(&self) -> &Value {
        &self.values
    }

    /// Merges `patch` (objects merge, everything else replaces) and writes the file.
    pub(crate) fn apply(&mut self, patch: &Value) -> io::Result<()> {
        merge(&mut self.values, patch);
        let Some(directory) = &self.directory else {
            return Err(io::Error::other("No per-user config directory is available."));
        };
        fs::create_dir_all(directory)?;
        let bytes = serde_json::to_vec_pretty(&self.values).map_err(io::Error::other)?;
        let scratch = directory.join(format!("{FILE}.{}.tmp", std::process::id()));
        fs::write(&scratch, bytes)?;
        fs::rename(scratch, directory.join(FILE))
    }
}

pub(super) fn merge(target: &mut Value, patch: &Value) {
    match (target.as_object_mut(), patch.as_object()) {
        (Some(target), Some(patch)) => {
            for (key, value) in patch {
                merge(target.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        _ => *target = patch.clone(),
    }
}

/// The loaded settings, reading them from disk the first time.
pub(crate) fn current(cx: &mut App) -> ClientSettings {
    if !cx.has_global::<ClientSettings>() {
        let directory = ConfigStore::default_location().map(|store| store.directory().to_owned());
        cx.set_global(ClientSettings::load(directory));
    }
    cx.global::<ClientSettings>().clone()
}

/// Saves `patch` and publishes it; returns the failure text when the write failed.
pub(crate) fn update(cx: &mut App, patch: &Value) -> Result<(), String> {
    let mut settings = current(cx);
    let outcome = settings.apply(patch).map_err(|error| format!("Could not save settings: {error}"));
    cx.set_global(settings);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("t3-client-settings-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn patches_merge_nested_objects_and_replace_scalars() {
        let mut settings = ClientSettings::load(Some(scratch("merge")));
        settings.apply(&json!({"a": {"x": 1, "y": 2}, "b": true})).unwrap();
        settings.apply(&json!({"a": {"y": 3}, "b": false})).unwrap();
        assert_eq!(settings.values(), &json!({"a": {"x": 1, "y": 3}, "b": false}));
    }

    #[test]
    fn values_survive_a_reload_and_a_damaged_file_reads_as_empty() {
        let directory = scratch("reload");
        let mut settings = ClientSettings::load(Some(directory.clone()));
        settings.apply(&json!({"sendShortcut": "mod-enter"})).unwrap();
        assert_eq!(ClientSettings::load(Some(directory.clone())).values()["sendShortcut"], "mod-enter");
        fs::write(directory.join(FILE), "not json").unwrap();
        assert_eq!(ClientSettings::load(Some(directory)).values(), &json!({}));
    }

    #[test]
    fn without_a_directory_the_value_applies_but_the_write_reports_failure() {
        let mut settings = ClientSettings::load(None);
        assert!(settings.apply(&json!({"k": 1})).is_err());
        assert_eq!(settings.values()["k"], 1);
    }
}
