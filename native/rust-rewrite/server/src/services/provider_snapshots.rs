//! The `providers` list of `server.getConfig`: the `ServerProvider` rows the
//! original's `ProviderRegistry.getProviders` holds before any readiness check
//! has run, for the instances this server knows how to describe.
//!
//! An ACP Registry instance reports the driver's placeholder snapshot
//! (`buildInitialAcpRegistrySnapshot` in `provider-acp-registry`'s `driver.ts`):
//! not installed, waiting on its first check. An instance whose driver is
//! retired or not registered reports `buildUnavailableProviderSnapshot`. The
//! other built-in drivers, and a config that does not decode (whose reason is a
//! schema message), have no row: this server runs no probe that could fill one
//! in, and inventing one would mislead a client.

use std::path::Path;

use serde_json::{Value, json};

use super::orchestration::decode::js_trim;
use super::provider_instances::{self, Availability, ProviderInstance, Unavailable};
use crate::acp_registry_settings::{self, AcpRegistrySettings, AcpSource, CustomModel};

const ICON_ORIGIN: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest";

/// The `BUILT_IN_DRIVER_ORDER` of `providerStatusCache.ts`.
const DRIVER_ORDER: &[&str] = &[
    "codex",
    "claudeAgent",
    "cursor",
    "opencode",
    "antigravity",
    "fx",
    "kiro",
];

const RETIRED_GROK: &str = "The legacy Grok Build ACP integration was retired. You can read existing threads and start new work with Grok Build.";

/// `orderProviderSnapshots` over every instance in `state_dir`'s settings.
pub fn snapshots(state_dir: &Path) -> Vec<Value> {
    let checked_at = format!("{:.3}", jiff::Timestamp::now());
    let mut rows: Vec<Value> = provider_instances::load_entries(state_dir)
        .into_iter()
        .filter_map(|(entry, instance)| snapshot(&entry, &instance, &checked_at))
        .collect();
    rows.sort_by(|left, right| {
        let driver = |row: &Value| row["driver"].as_str().unwrap_or_default().to_owned();
        let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
        let rank = |driver: &str| {
            DRIVER_ORDER
                .iter()
                .position(|known| *known == driver)
                .unwrap_or(DRIVER_ORDER.len())
        };
        rank(&driver(left))
            .cmp(&rank(&driver(right)))
            .then_with(|| locale_compare(&driver(left), &driver(right)))
            .then_with(|| locale_compare(&text(left, "displayName"), &text(right, "displayName")))
            .then_with(|| locale_compare(&text(left, "instanceId"), &text(right, "instanceId")))
    });
    rows
}

fn snapshot(entry: &Value, instance: &ProviderInstance, checked_at: &str) -> Option<Value> {
    match &instance.availability {
        Availability::Live {
            enabled,
            continuation,
        } if instance.driver == acp_registry_settings::DRIVER => {
            let config = entry.get("config").filter(|config| !config.is_null());
            let settings: AcpRegistrySettings = match config {
                Some(config) => serde_json::from_value(config.clone()).ok()?,
                None => AcpRegistrySettings::default(),
            };
            Some(acp_registry(
                instance,
                entry,
                &settings,
                *enabled,
                &continuation.continuation_key,
                checked_at,
            ))
        }
        Availability::Unavailable(Unavailable::Retired) => Some(unavailable(
            instance,
            entry,
            Some("Grok Build (legacy ACP)"),
            RETIRED_GROK.to_owned(),
            checked_at,
        )),
        Availability::Unavailable(Unavailable::UnregisteredDriver) => Some(unavailable(
            instance,
            entry,
            None,
            format!(
                "Driver '{}' is not registered in this build.",
                instance.driver
            ),
            checked_at,
        )),
        _ => None,
    }
}

fn accent_color(entry: &Value) -> Option<String> {
    let color = js_trim(entry.get("accentColor")?.as_str()?);
    (!color.is_empty()).then(|| color.to_owned())
}

/// `baseSnapshot` over `buildInitialAcpRegistrySnapshot`.
fn acp_registry(
    instance: &ProviderInstance,
    entry: &Value,
    settings: &AcpRegistrySettings,
    enabled: bool,
    continuation_key: &str,
    checked_at: &str,
) -> Value {
    let mut row = json!({
        "instanceId": instance.id,
        "driver": acp_registry_settings::DRIVER,
        "continuation": {"groupKey": continuation_key},
        "enabled": enabled,
        "installed": false,
        "version": null,
        "status": if enabled { "warning" } else { "disabled" },
        "auth": {"status": "unknown", "canLogout": false},
        "checkedAt": checked_at,
        "setup": {"canInstall": false, "canAuthenticate": false},
        "message": if enabled {
            "Checking ACP Registry agent readiness..."
        } else {
            "ACP Registry is disabled in T3 Code settings."
        },
        "models": models(&settings.custom_models),
        "slashCommands": [],
        "skills": [],
    });
    let fields = row.as_object_mut().expect("a JSON object");
    if let Some(name) = instance
        .display_name
        .as_deref()
        .filter(|name| !name.is_empty())
    {
        fields.insert("displayName".into(), name.into());
    }
    if let Some(color) = accent_color(entry) {
        fields.insert("accentColor".into(), color.into());
    }
    if let Some(icon) = icon_url(settings) {
        fields.insert("iconUrl".into(), icon.into());
    }
    row
}

/// `officialAcpRegistryIconUrlForAgentId` for a registry source.
fn icon_url(settings: &AcpRegistrySettings) -> Option<String> {
    if settings.source == AcpSource::Local {
        return None;
    }
    let id = settings.agent_id.as_str();
    let mut chars = id.chars();
    let first = chars.next()?;
    let allowed = |ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit();
    (allowed(first) && chars.all(|ch| allowed(ch) || matches!(ch, '.' | '_' | '-')))
        .then(|| format!("{ICON_ORIGIN}/{id}.svg"))
}

/// `modelsFromDiscovery(undefined, customModels)`: the default model, then
/// `providerModelsFromSettings`' custom entries.
fn models(custom: &[CustomModel]) -> Vec<Value> {
    let empty = json!({"optionDescriptors": []});
    let mut entries: Vec<(String, String, Option<Value>)> = Vec::new();
    for model in custom {
        let (slug, name, capabilities) = match model {
            CustomModel::LegacySlug(slug) => (js_trim(slug).to_owned(), None, None),
            CustomModel::Entry(entry) => (
                entry.slug.as_str().to_owned(),
                entry.name.as_ref().map(|name| name.as_str().to_owned()),
                entry.capabilities.as_ref().map(|capabilities| {
                    json!({"optionDescriptors": capabilities
                        .option_descriptors
                        .as_ref()
                        .map_or_else(|| json!([]), |descriptors| json!(descriptors))})
                }),
            ),
        };
        if slug.is_empty() || entries.iter().any(|(seen, ..)| *seen == slug) {
            continue;
        }
        entries.push((slug.clone(), name.unwrap_or(slug), capabilities));
    }
    let default_name = entries
        .iter()
        .find(|(slug, name, _)| slug == "default" && name != slug)
        .map_or("Default", |(_, name, _)| name.as_str());
    let mut models = vec![json!({
        "slug": "default",
        "name": default_name,
        "isCustom": false,
        "isDefault": true,
        "capabilities": empty,
    })];
    for (slug, name, capabilities) in &entries {
        if slug == "default" {
            continue;
        }
        models.push(json!({
            "slug": slug,
            "name": name,
            "isCustom": true,
            "capabilities": capabilities.clone().unwrap_or_else(|| empty.clone()),
        }));
    }
    models
}

/// `buildUnavailableProviderSnapshot`.
fn unavailable(
    instance: &ProviderInstance,
    entry: &Value,
    default_name: Option<&str>,
    reason: String,
    checked_at: &str,
) -> Value {
    let name = instance.display_name.as_deref().or(default_name);
    let display_name = name
        .map(js_trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&instance.driver);
    let mut row = json!({
        "instanceId": instance.id,
        "driver": instance.driver,
        "displayName": display_name,
        "enabled": false,
        "installed": false,
        "version": null,
        "status": "disabled",
        "auth": {"status": "unknown"},
        "checkedAt": checked_at,
        "message": reason,
        "availability": "unavailable",
        "unavailableReason": reason,
        "models": [],
        "slashCommands": [],
        "skills": [],
    });
    if let Some(color) = accent_color(entry) {
        row["accentColor"] = color.into();
    }
    row
}

/// `String.prototype.localeCompare` for the ASCII text instance ids and names
/// are made of: ICU's root order puts punctuation before digits before
/// letters, compares letters without case, and only then ranks lowercase
/// before uppercase.
fn locale_compare(left: &str, right: &str) -> std::cmp::Ordering {
    const PUNCTUATION: &str = "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";
    let primary = |ch: char| match PUNCTUATION.find(ch) {
        Some(index) => (0, index as u32),
        None if ch.is_ascii_digit() => (1, u32::from(ch)),
        None => (2, u32::from(ch.to_ascii_lowercase())),
    };
    left.chars()
        .map(primary)
        .cmp(right.chars().map(primary))
        .then_with(|| {
            let tertiary =
                |text: &str| text.chars().map(|ch| ch.is_uppercase()).collect::<Vec<_>>();
            tertiary(left).cmp(&tertiary(right))
        })
}

#[cfg(test)]
mod tests {
    use super::locale_compare;
    use std::cmp::Ordering::{Greater, Less};

    #[test]
    fn orders_like_icu_for_ascii() {
        assert_eq!(locale_compare("acp-a", "acp_a"), Greater);
        assert_eq!(locale_compare("a", "B"), Less);
        assert_eq!(locale_compare("a", "A"), Less);
        assert_eq!(locale_compare("a1", "ab"), Less);
        assert_eq!(locale_compare("", "a"), Less);
    }
}
