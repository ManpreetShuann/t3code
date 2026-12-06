//! Background activity profiles, ported from packages/shared/src/backgroundActivitySettings.ts.
//! Durations are milliseconds, as `Schema.DurationFromMillis` encodes them.

use serde_json::{Map, Value, json};

pub const DEFAULT_PROFILE: &str = "balanced";
const PROFILES: [&str; 3] = ["balanced", "performance", "battery-saver"];
const DURATIONS: [&str; 4] = [
    "automaticGitFetchInterval",
    "providerHealthRefreshInterval",
    "hostPowerMonitorActiveInterval",
    "hostPowerMonitorIdleInterval",
];
const SWITCHES: [&str; 4] = [
    "pauseWhenHostLocked",
    "pauseWhenHostLowPower",
    "pauseWhenClientLowPower",
    "pauseWhenOnBattery",
];

#[derive(Clone, Copy, PartialEq)]
pub struct Resolved {
    pub profile: &'static str,
    pub durations: [f64; 4],
    switches: [bool; 4],
}

impl Resolved {
    pub fn automatic_git_fetch_interval(&self) -> f64 {
        self.durations[0]
    }
    pub fn provider_health_refresh_interval(&self) -> f64 {
        self.durations[1]
    }
}

fn preset(profile: &str) -> Resolved {
    match profile {
        "performance" => Resolved {
            profile: "performance",
            durations: [15_000.0, 60_000.0, 30_000.0, 120_000.0],
            switches: [true, false, false, false],
        },
        "battery-saver" => Resolved {
            profile: "battery-saver",
            durations: [0.0, 900_000.0, 60_000.0, 600_000.0],
            switches: [true, true, true, true],
        },
        _ => Resolved {
            profile: "balanced",
            durations: [30_000.0, 300_000.0, 30_000.0, 300_000.0],
            switches: [true, true, true, false],
        },
    }
}

fn known_profile(profile: Option<&str>) -> Option<&'static str> {
    PROFILES.into_iter().find(|known| Some(*known) == profile)
}

/// Milliseconds as a JSON number, integral when it can be.
pub fn millis(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn base_profile(settings: &Value) -> &'static str {
    let profile = settings.get("profile").and_then(Value::as_str);
    if profile == Some("custom") {
        known_profile(settings.get("baseProfile").and_then(Value::as_str))
            .unwrap_or(DEFAULT_PROFILE)
    } else {
        known_profile(profile).unwrap_or(DEFAULT_PROFILE)
    }
}

pub fn resolve(settings: &Value) -> Resolved {
    let base = preset(base_profile(settings));
    let custom = settings.get("profile").and_then(Value::as_str) == Some("custom");
    let overrides = custom
        .then(|| settings.get("overrides"))
        .flatten()
        .and_then(Value::as_object);
    let mut resolved = base;
    for (index, key) in DURATIONS.iter().enumerate() {
        if let Some(ms) = overrides.and_then(|o| o.get(*key)).and_then(Value::as_f64) {
            resolved.durations[index] = ms;
        }
    }
    for (index, key) in SWITCHES.iter().enumerate() {
        if let Some(on) = overrides.and_then(|o| o.get(*key)).and_then(Value::as_bool) {
            resolved.switches[index] = on;
        }
    }
    resolved
}

fn same(a: &Resolved, b: &Resolved) -> bool {
    a.durations == b.durations && a.switches == b.switches
}

/// The canonical form: a preset when the values match one, else custom with only the differences.
pub fn normalize(settings: &Value) -> Value {
    if settings.get("profile").and_then(Value::as_str) != Some("custom") {
        let profile = known_profile(settings.get("profile").and_then(Value::as_str))
            .unwrap_or(DEFAULT_PROFILE);
        return json!({"schemaVersion": 1, "profile": profile, "overrides": {}});
    }
    let resolved = resolve(settings);
    let base = base_profile(settings);
    for profile in [base, "balanced", "performance", "battery-saver"] {
        if same(&resolved, &preset(profile)) {
            return json!({"schemaVersion": 1, "profile": profile, "overrides": {}});
        }
    }
    let defaults = preset(base);
    let mut overrides = Map::new();
    for (index, key) in DURATIONS.iter().enumerate() {
        if resolved.durations[index] != defaults.durations[index] {
            overrides.insert((*key).into(), millis(resolved.durations[index]));
        }
    }
    for (index, key) in SWITCHES.iter().enumerate() {
        if resolved.switches[index] != defaults.switches[index] {
            overrides.insert((*key).into(), resolved.switches[index].into());
        }
    }
    json!({"schemaVersion": 1, "profile": "custom", "baseProfile": base, "overrides": overrides})
}

fn number(settings: &Map<String, Value>, key: &str, fallback: f64) -> f64 {
    settings
        .get(key)
        .and_then(Value::as_f64)
        .unwrap_or(fallback)
}

/// `resolveServerBackgroundActivitySettings`: legacy top-level fields count
/// only while `backgroundActivity` is still the default.
fn resolve_server(settings: &Map<String, Value>) -> Resolved {
    let empty = json!({});
    let activity = settings.get("backgroundActivity").unwrap_or(&empty);
    let activity_is_default = activity
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROFILE)
        == DEFAULT_PROFILE
        && activity.get("baseProfile").is_none()
        && activity
            .get("overrides")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty);
    let legacy = known_profile(
        settings
            .get("backgroundActivityProfile")
            .and_then(Value::as_str),
    )
    .unwrap_or(DEFAULT_PROFILE);
    let fetch = number(settings, "automaticGitFetchInterval", 30_000.0);
    let health = number(settings, "providerHealthRefreshInterval", 300_000.0);
    let legacy_overrides = legacy != DEFAULT_PROFILE || fetch != 30_000.0 || health != 300_000.0;
    if !(activity_is_default && legacy_overrides) {
        return resolve(activity);
    }
    let preset = preset(legacy);
    let mut overrides = Map::new();
    if fetch != preset.durations[0] {
        overrides.insert("automaticGitFetchInterval".into(), millis(fetch));
    }
    if health != preset.durations[1] {
        overrides.insert("providerHealthRefreshInterval".into(), millis(health));
    }
    let profile = if overrides.is_empty() {
        legacy
    } else {
        "custom"
    };
    resolve(
        &json!({"schemaVersion": 1, "profile": profile, "baseProfile": legacy, "overrides": overrides}),
    )
}

/// `normalizeServerBackgroundActivitySettings`.
pub fn normalize_server(settings: &Map<String, Value>) -> Value {
    let resolved = resolve_server(settings);
    let mut overrides = Map::new();
    for (index, key) in DURATIONS.iter().enumerate() {
        overrides.insert((*key).into(), millis(resolved.durations[index]));
    }
    for (index, key) in SWITCHES.iter().enumerate() {
        overrides.insert((*key).into(), resolved.switches[index].into());
    }
    normalize(&json!({
        "schemaVersion": 1,
        "profile": "custom",
        "baseProfile": resolved.profile,
        "overrides": overrides,
    }))
}

/// Deep merge of a background activity patch onto the current settings, with
/// `overrides` replaced whole when the patch has it.
pub fn merge(current: &Value, patch: &Value) -> Value {
    let mut next = current.as_object().cloned().unwrap_or_default();
    for (key, value) in patch.as_object().into_iter().flatten() {
        next.insert(key.clone(), value.clone());
    }
    Value::Object(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_values_matching_a_preset_collapse_to_it() {
        let custom = json!({"profile": "custom", "baseProfile": "balanced",
            "overrides": {"automaticGitFetchInterval": 15000, "providerHealthRefreshInterval": 60000,
                "hostPowerMonitorIdleInterval": 120000, "pauseWhenHostLowPower": false,
                "pauseWhenClientLowPower": false}});
        assert_eq!(
            normalize(&custom),
            json!({"schemaVersion": 1, "profile": "performance", "overrides": {}})
        );
        let odd = json!({"profile": "custom", "baseProfile": "balanced", "overrides": {"automaticGitFetchInterval": 5000}});
        assert_eq!(
            normalize(&odd),
            json!({"schemaVersion": 1, "profile": "custom", "baseProfile": "balanced",
                "overrides": {"automaticGitFetchInterval": 5000}})
        );
    }
}
