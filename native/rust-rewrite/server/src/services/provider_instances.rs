//! Which provider instances exist, and what the registry knows about each
//! before a driver runs.
//!
//! Ported from `deriveProviderInstanceConfigMap`
//! (`provider/ProviderInstanceRegistryHydration.ts`) and the decisions
//! `makeProviderInstanceRegistry`'s `buildEntry` (`provider/ProviderInstanceRegistry.ts`)
//! takes before it calls a driver's `create`: whether the driver is built in,
//! whether the config decodes, whether the instance waits on a secret, and its
//! enabled state. The continuation identity is the one each driver's `create`
//! names (`CodexDriver`, `ClaudeDriver`, `defaultProviderContinuationIdentity`
//! for the rest). Nothing here launches, probes or signs in.
//!
//! Gaps, each leaving an instance live where the original could park it:
//! driver configs are decoded only for the fields read here, a managed
//! policy's driver allowlist is not applied (this server has none), and a
//! driver's own `create` failure cannot happen because no driver runs.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value};

use super::orchestration::decode::js_trim;
use super::settings::store;

/// `BUILT_IN_DRIVERS` in order, with whether each has a default instance
/// (`metadata.hasDefaultInstance !== false`).
const BUILT_IN_DRIVERS: &[(&str, bool)] = &[
    ("codex", true),
    ("claudeAgent", true),
    ("cursor", true),
    ("fx", true),
    ("opencode", true),
    ("antigravity", true),
    ("kiro", true),
    ("pi", true),
    ("muse", true),
    ("acpRegistry", false),
];

/// `DEFAULT_DISABLED_PROVIDER_DRIVERS`: each driver's `enabled` decoding default.
const DEFAULT_DISABLED_DRIVERS: &[&str] = &[
    "cursor",
    "fx",
    "kiro",
    "muse",
    "pi",
    "opencode",
    "antigravity",
];

/// `ProviderContinuationIdentity`: two instances with equal identities can
/// resume each other's provider threads.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ContinuationIdentity {
    pub driver_kind: String,
    pub continuation_key: String,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Availability {
    /// The registry builds it (`getInstance` answers it).
    Live {
        enabled: bool,
        continuation: ContinuationIdentity,
    },
    /// Enabled with a secret reference: live only once its vault answers,
    /// which this server cannot ask.
    NeedsSecrets,
    Unavailable(Unavailable),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unavailable {
    /// The legacy `grok` driver.
    Retired,
    /// "Driver '…' is not registered in this build."
    UnregisteredDriver,
    /// "Invalid config for instance '…'".
    InvalidConfig,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProviderInstance {
    pub id: String,
    pub driver: String,
    pub display_name: Option<String>,
    pub availability: Availability,
}

/// Every configured instance, in the original's config map order.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct ProviderInstances(pub Vec<ProviderInstance>);

impl ProviderInstances {
    pub fn get(&self, id: &str) -> Option<&ProviderInstance> {
        self.0.iter().find(|instance| instance.id == id)
    }
}

/// What a driver's `create` reads from the machine.
#[derive(Clone, Debug)]
pub struct Host {
    /// `HostProcess.HomeDirectory`.
    pub home: String,
    /// The directory `path.resolve` resolves a relative path against.
    pub cwd: String,
    /// `HostProcess.Environment` and `process.env`.
    pub env: BTreeMap<String, String>,
}

impl Host {
    pub fn current() -> Self {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self {
            home: env.get("HOME").cloned().unwrap_or_else(|| "/".to_owned()),
            cwd: std::env::current_dir()
                .map(|dir| dir.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "/".to_owned()),
            env,
        }
    }
}

/// The registry for a state directory's settings. Unreadable settings give no
/// instances, as the original's hydration does when its first read fails.
pub fn load(state_dir: &Path) -> ProviderInstances {
    ProviderInstances(
        load_entries(state_dir)
            .into_iter()
            .map(|(_, instance)| instance)
            .collect(),
    )
}

/// [`load`] with each instance's settings entry (`driver`, `displayName`,
/// `accentColor`, `config`, ...) alongside what the registry made of it.
pub fn load_entries(state_dir: &Path) -> Vec<(Value, ProviderInstance)> {
    let Ok(loaded) = store::load(state_dir) else {
        return Vec::new();
    };
    let order = std::fs::read_to_string(store::settings_path(state_dir))
        .map(|text| instance_order(&text))
        .unwrap_or_default();
    derive_entries(&loaded.settings, &order, &Host::current())
}

/// [`load`] over a settings file's text: a document that does not decode
/// reads as the restricted defaults, which configure no instance.
pub fn from_settings_text(text: &str, host: &Host) -> ProviderInstances {
    let settings = store::lenient_json(text)
        .and_then(|document| store::decode(document).ok())
        .unwrap_or_default();
    derive(&settings, &instance_order(text), host)
}

/// The keys of `providerInstances` in the order the settings file lists
/// them, which the decoded settings map does not keep.
pub fn instance_order(text: &str) -> Vec<String> {
    let bytes = store::lenient_bytes(text);
    let mut deserializer = serde_json::Deserializer::from_slice(&bytes);
    SettingsKeys::deserialize(&mut deserializer)
        .map(|keys| keys.0)
        .unwrap_or_default()
}

/// `deriveProviderInstanceConfigMap`: the saved instances, then a default
/// instance per built-in driver that has none, with project-enabled instances
/// switched on.
pub fn config_map(settings: &Map<String, Value>, order: &[String]) -> Vec<(String, Value)> {
    let saved = settings
        .get("providerInstances")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut keys: Vec<&String> = order
        .iter()
        .filter(|key| saved.contains_key(*key))
        .collect();
    for key in saved.keys() {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    let mut merged: Vec<(String, Value)> = keys
        .into_iter()
        .map(|key| (key.clone(), saved[key].clone()))
        .collect();
    for (driver, has_default) in BUILT_IN_DRIVERS {
        if !has_default || merged.iter().any(|(id, _)| id == driver) {
            continue;
        }
        merged.push((
            (*driver).to_owned(),
            serde_json::json!({ "driver": driver }),
        ));
    }
    let overrides = settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object);
    for project in overrides.into_iter().flat_map(Map::values) {
        let Some(instances) = project.get("providerInstances").and_then(Value::as_object) else {
            continue;
        };
        for (id, project_override) in instances {
            if project_override.get("enabled") != Some(&Value::Bool(true)) {
                continue;
            }
            let Some((_, existing)) = merged.iter_mut().find(|(key, _)| key == id) else {
                continue;
            };
            if resolve_instance_enabled(existing) {
                continue;
            }
            existing["enabled"] = Value::Bool(true);
            if config_enabled_flag(existing.get("config")) == Some(false) {
                existing["config"]["enabled"] = Value::Bool(true);
            }
        }
    }
    merged
}

/// The registry's view of every instance in [`config_map`].
pub fn derive(settings: &Map<String, Value>, order: &[String], host: &Host) -> ProviderInstances {
    ProviderInstances(
        derive_entries(settings, order, host)
            .into_iter()
            .map(|(_, instance)| instance)
            .collect(),
    )
}

/// [`derive`] keeping each instance's settings entry.
pub fn derive_entries(
    settings: &Map<String, Value>,
    order: &[String],
    host: &Host,
) -> Vec<(Value, ProviderInstance)> {
    config_map(settings, order)
        .into_iter()
        .map(|(id, entry)| {
            let instance = build(id, &entry, host);
            (entry, instance)
        })
        .collect()
}

/// `buildEntry`, up to the driver's `create`.
fn build(id: String, entry: &Value, host: &Host) -> ProviderInstance {
    let driver = entry
        .get("driver")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let display_name = entry
        .get("displayName")
        .and_then(Value::as_str)
        .map(|name| js_trim(name).to_owned());
    let availability = availability(&id, &driver, entry, host);
    ProviderInstance {
        id,
        driver,
        display_name,
        availability,
    }
}

fn availability(id: &str, driver: &str, entry: &Value, host: &Host) -> Availability {
    if !BUILT_IN_DRIVERS.iter().any(|(kind, _)| *kind == driver) {
        return Availability::Unavailable(if driver == "grok" {
            Unavailable::Retired
        } else {
            Unavailable::UnregisteredDriver
        });
    }
    // `entry.config ?? driver.defaultConfig()`.
    let config = match entry.get("config") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(config)) => config.clone(),
        Some(_) => return Availability::Unavailable(Unavailable::InvalidConfig),
    };
    if !config_decodes(driver, &config) {
        return Availability::Unavailable(Unavailable::InvalidConfig);
    }
    // `resolveEntryEnabled` over the decoded config, whose `enabled` defaults
    // per driver: for a built-in driver, `resolveProviderInstanceEnabled`.
    let enabled = resolve_instance_enabled(entry);
    let environment = entry
        .get("environment")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if enabled && has_secret_reference(&environment, &config) {
        return Availability::NeedsSecrets;
    }
    Availability::Live {
        enabled,
        continuation: continuation(id, driver, &config, &environment, host),
    }
}

/// The part of each driver's `configSchema` this port reads; every other
/// field is taken as decoding.
fn config_decodes(driver: &str, config: &Map<String, Value>) -> bool {
    let is = |key: &str, check: fn(&Value) -> bool| config.get(key).is_none_or(check);
    let string_fields: &[&str] = match driver {
        "codex" => &["homePath", "shadowHomePath"],
        "claudeAgent" => &["homePath"],
        _ => &[],
    };
    is("enabled", Value::is_boolean)
        && string_fields.iter().all(|key| is(key, Value::is_string))
        && (driver != "codex"
            || is("setupMode", |mode| {
                matches!(mode.as_str(), Some("managed" | "existing"))
            }))
}

/// `providerInstanceConfigEnabledFlag`.
fn config_enabled_flag(config: Option<&Value>) -> Option<bool> {
    config?.as_object()?.get("enabled")?.as_bool()
}

/// `resolveProjectProviderInstanceEnabled` (`packages/contracts/src/settings.ts`):
/// a project's own override wins over the instance's setting, and an instance
/// with no saved config is on only for the two defaults that ship enabled.
pub fn project_instance_enabled(
    settings: &Map<String, Value>,
    project_id: &str,
    instance_id: &str,
) -> bool {
    let config = settings
        .get("providerInstances")
        .and_then(Value::as_object)
        .and_then(|instances| instances.get(instance_id));
    if config
        .and_then(|config| config.get("driver"))
        .and_then(Value::as_str)
        == Some("grok")
    {
        return false;
    }
    let project_override = settings
        .get("projectSettingsOverrides")
        .and_then(|overrides| overrides.get(project_id))
        .and_then(|project| project.get("providerInstances"))
        .and_then(|instances| instances.get(instance_id))
        .and_then(|instance| instance.get("enabled"))
        .and_then(Value::as_bool);
    if let Some(enabled) = project_override {
        return enabled;
    }
    match config {
        Some(config) => resolve_instance_enabled(config),
        None => matches!(instance_id, "codex" | "claudeAgent"),
    }
}

/// `resolveProviderInstanceEnabled`.
fn resolve_instance_enabled(entry: &Value) -> bool {
    let driver = entry
        .get("driver")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if driver == "grok" {
        return false;
    }
    let config_enabled = config_enabled_flag(entry.get("config"));
    let entry_enabled = entry.get("enabled").and_then(Value::as_bool);
    if entry_enabled == Some(false) || config_enabled == Some(false) {
        return false;
    }
    entry_enabled
        .or(config_enabled)
        .unwrap_or(!DEFAULT_DISABLED_DRIVERS.contains(&driver))
}

/// `secretReferencesOf`: a stored environment variable's `secret`, or a
/// config field holding a reference (directly or as a record entry). Fields
/// a driver does not mark as secret are counted too, which can only hold an
/// instance back.
fn has_secret_reference(environment: &[Value], config: &Map<String, Value>) -> bool {
    environment.iter().any(|variable| {
        variable
            .get("secret")
            .is_some_and(store::is_secret_reference)
    }) || config.values().any(|value| {
        store::is_secret_reference(value)
            || value
                .as_object()
                .is_some_and(|record| record.values().any(store::is_secret_reference))
    })
}

/// The `continuationIdentity` each driver's `create` returns.
fn continuation(
    id: &str,
    driver: &str,
    config: &Map<String, Value>,
    environment: &[Value],
    host: &Host,
) -> ContinuationIdentity {
    let text = |key: &str| {
        config
            .get(key)
            .and_then(Value::as_str)
            .map(|value| js_trim(value).to_owned())
            .unwrap_or_default()
    };
    let continuation_key = match driver {
        "codex" => {
            // `resolveManagedCodexHomeLayout` keeps the configured home; the
            // shadow home it adds does not change the key.
            let managed = config.get("setupMode").and_then(Value::as_str) == Some("managed");
            let mut home_path = text("homePath");
            if !managed && home_path.is_empty() {
                // `CodexDriver.create` falls back to the merged `CODEX_HOME`, untrimmed.
                if let Some(inherited) = merged_env(environment, host).remove("CODEX_HOME")
                    && !js_trim(&inherited).is_empty()
                {
                    home_path = inherited;
                }
            }
            // `resolveCodexHomeLayout`'s `resolveHomePath`.
            let shared = if js_trim(&home_path).is_empty() {
                resolve(&host.cwd, &format!("{}/.codex", host.home))
            } else {
                resolve(&host.cwd, &expand_home_path(&home_path, &host.home))
            };
            format!("codex:home:{shared}")
        }
        "claudeAgent" => {
            // `resolveClaudeHomePath`, then `makeClaudeContinuationGroupKey`'s real path.
            let home_path = text("homePath");
            let inherited = merged_env(environment, host)
                .remove("CLAUDE_CONFIG_DIR")
                .map(|value| js_trim(&value).to_owned())
                .unwrap_or_default();
            let resolved = if !home_path.is_empty() {
                resolve(&host.cwd, &expand_home_path(&home_path, &host.home))
            } else if !inherited.is_empty() {
                resolve(&host.cwd, &inherited)
            } else {
                resolve(&host.cwd, &format!("{}/.claude", host.home))
            };
            let canonical = std::fs::canonicalize(&resolved)
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or(resolved);
            format!("claude:home:{canonical}")
        }
        _ => format!("{driver}:instance:{id}"),
    };
    ContinuationIdentity {
        driver_kind: driver.to_owned(),
        continuation_key,
    }
}

/// `mergeProviderInstanceEnvironment` on a POSIX host, for the instance's
/// plain variables (secret ones are absent from a disabled instance's
/// environment, and an enabled one never gets here).
fn merged_env(environment: &[Value], host: &Host) -> BTreeMap<String, String> {
    let mut env = host.env.clone();
    for variable in environment {
        if variable.get("secret").is_some() {
            continue;
        }
        let (Some(name), Some(value)) = (
            variable.get("name").and_then(Value::as_str),
            variable.get("value").and_then(Value::as_str),
        ) else {
            continue;
        };
        let name = js_trim(name).to_owned();
        let value = if matches!(
            name.as_str(),
            "CODEX_HOME" | "CLAUDE_CONFIG_DIR" | "GROK_HOME"
        ) {
            expand_home_path(value, &host.home)
        } else {
            value.to_owned()
        };
        env.insert(name, value);
    }
    env
}

/// `expandHomePath`.
fn expand_home_path(value: &str, home: &str) -> String {
    if value == "~" {
        return home.to_owned();
    }
    match value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        Some(rest) => normalize(&format!("{home}/{rest}")),
        None => value.to_owned(),
    }
}

/// POSIX `path.resolve(path)` against `cwd`.
fn resolve(cwd: &str, path: &str) -> String {
    if path.starts_with('/') {
        normalize(path)
    } else {
        normalize(&format!("{cwd}/{path}"))
    }
}

/// `path.normalize` for an absolute path, without the trailing slash
/// `path.resolve` drops.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The settings document's top-level keys, keeping only the order of
/// `providerInstances`'s own keys.
struct SettingsKeys(Vec<String>);

impl<'de> Deserialize<'de> for SettingsKeys {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Document;
        impl<'de> Visitor<'de> for Document {
            type Value = SettingsKeys;
            fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
                out.write_str("a settings object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SettingsKeys, A::Error> {
                let mut order = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "providerInstances" {
                        order = map.next_value::<ObjectKeys>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(SettingsKeys(order))
            }
        }
        deserializer.deserialize_map(Document)
    }
}

struct ObjectKeys(Vec<String>);

impl<'de> Deserialize<'de> for ObjectKeys {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = ObjectKeys;
            fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
                out.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<ObjectKeys, A::Error> {
                let mut keys: Vec<String> = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<IgnoredAny>()?;
                    // A repeated key keeps its first position, as `JSON.parse` does.
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                Ok(ObjectKeys(keys))
            }
            fn visit_unit<E: de::Error>(self) -> Result<ObjectKeys, E> {
                Ok(ObjectKeys(Vec::new()))
            }
        }
        deserializer.deserialize_any(Keys)
    }
}
