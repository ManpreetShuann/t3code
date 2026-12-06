//! `applyServerSettingsPatch` from packages/shared/src/serverSettings.ts, on
//! decoded JSON. The patch has already passed the generated
//! ClientServerSettingsPatch schema; the keys in [`UNSUPPORTED_KEYS`] are
//! refused before this runs.

use serde_json::{Map, Value, json};

use super::background;

/// Keys whose values hold credentials or need services this port lacks.
pub const UNSUPPORTED_KEYS: &[&str] = &[
    "providerInstances",
    "sourceControlHosts",
    "usageLimitSources",
    "textGenerators",
    "secretProviders",
    "mcpServers",
    "deviceHosts",
    "easDeviceHosts",
    "simlockDeviceHosts",
];

const LEGACY_PROJECT_MAPS: [(&str, &str); 3] = [
    (
        "projectAgentBrowserAccessOverrides",
        "enableAgentBrowserAccess",
    ),
    ("projectAutoPullOverrides", "defaultAutoPull"),
    ("projectScriptOverrides", "defaultProjectScripts"),
];

/// Applied after the deep merge, so they hold whole values.
const REPLACED_KEYS: [&str; 7] = [
    "defaultModelSelection",
    "fallbackModelSelection",
    "speechPostProcessingModelSelection",
    "defaultProjectScripts",
    "disabledSkills",
    "sourceControlWriterModelSelection",
    "reviewGuideModelSelection",
];

const CLEANUP_RULES: [&str; 6] = [
    "worktreeKeepWhen",
    "worktreeAfterDays",
    "worktreeSettledAfterDays",
    "worktreeOnMerge",
    "worktreeOnDelete",
    "worktreeUnchanged",
];

pub fn deep_merge(current: &Value, patch: &Value) -> Value {
    match (current, patch) {
        (Value::Object(current), Value::Object(patch)) => {
            let mut next = current.clone();
            for (key, value) in patch {
                let merged = match next.get(key) {
                    Some(existing) => deep_merge(existing, value),
                    None => value.clone(),
                };
                next.insert(key.clone(), merged);
            }
            Value::Object(next)
        }
        _ => patch.clone(),
    }
}

/// `a ?? b` for JSON: null and absent both fall through.
fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

fn entries(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn merge_entries(current: Option<&Value>, patch: &Value) -> Value {
    let mut next = entries(current);
    for (id, entry) in patch.as_object().into_iter().flatten() {
        if entry.is_null() {
            next.remove(id);
        } else {
            next.insert(id.clone(), entry.clone());
        }
    }
    Value::Object(next)
}

/// The global idle compaction mode, from `idleCompaction` or the legacy switch.
pub fn global_idle_compaction(settings: &Map<String, Value>) -> &str {
    if let Some(mode) = settings.get("idleCompaction").and_then(Value::as_str) {
        return mode;
    }
    match settings.get("compactIdleThreads") {
        Some(Value::String(mode)) => mode,
        Some(Value::Bool(true)) => "beforeCacheExpires",
        _ => "onReturn",
    }
}

pub fn with_idle_compaction(settings: &mut Map<String, Value>, mode: &str) {
    let legacy = mode == "beforeCacheExpires";
    settings.insert("idleCompaction".into(), mode.into());
    settings.insert("compactIdleThreads".into(), legacy.into());
}

fn patched_idle_compaction(current: &Map<String, Value>, patch: &Map<String, Value>) -> String {
    if let Some(mode) = patch.get("idleCompaction").and_then(Value::as_str) {
        return mode.into();
    }
    match patch.get("compactIdleThreads") {
        None => global_idle_compaction(current).into(),
        Some(Value::String(mode)) => mode.clone(),
        Some(Value::Bool(true)) => "beforeCacheExpires".into(),
        Some(_) if global_idle_compaction(current) == "off" => "off".into(),
        Some(_) => "onReturn".into(),
    }
}

/// The three per-project maps older clients read, derived from the overrides.
pub fn derive_legacy_project_overrides(settings: &mut Map<String, Value>) {
    let overrides = entries(settings.get("projectSettingsOverrides"));
    for (legacy, key) in LEGACY_PROJECT_MAPS {
        let derived: Map<String, Value> = overrides
            .iter()
            .filter_map(|(project, entry)| Some((project.clone(), entry.get(key)?.clone())))
            .collect();
        settings.insert(legacy.into(), Value::Object(derived));
    }
}

fn translate_legacy_project_maps(current: &Map<String, Value>, patch: &mut Map<String, Value>) {
    let legacy: Vec<(&str, Value)> = LEGACY_PROJECT_MAPS
        .iter()
        .filter_map(|(map, key)| Some((*key, patch.remove(*map)?)))
        .collect();
    if legacy.is_empty() {
        return;
    }
    let canonical = entries(patch.get("projectSettingsOverrides"));
    let stored = entries(current.get("projectSettingsOverrides"));
    let mut translated = canonical.clone();
    for (key, map) in legacy {
        for (project, value) in map.as_object().into_iter().flatten() {
            if canonical.contains_key(project) {
                continue;
            }
            let mut entry = translated
                .get(project)
                .or_else(|| stored.get(project))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if value.is_null() {
                entry.remove(key);
            } else {
                entry.insert(key.into(), value.clone());
            }
            let entry = if entry.is_empty() {
                Value::Null
            } else {
                Value::Object(entry)
            };
            translated.insert(project.clone(), entry);
        }
    }
    patch.insert("projectSettingsOverrides".into(), Value::Object(translated));
}

fn merge_project_overrides(current: Option<&Value>, patch: &Value, known: &[String]) -> Value {
    let stored = entries(current);
    let mut next = stored.clone();
    for (project, entry) in patch.as_object().into_iter().flatten() {
        let Some(entry) = entry.as_object() else {
            next.remove(project);
            continue;
        };
        let saved = stored.get(project).and_then(Value::as_object);
        // Unknown stored keys survive a downgrade; unknown new keys are dropped.
        let mut merged: Map<String, Value> = saved
            .into_iter()
            .flatten()
            .filter(|(key, _)| !known.contains(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        merged.extend(
            entry
                .iter()
                .filter(|(key, _)| known.contains(key))
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        if !entry.contains_key("providerInstances")
            && let Some(instances) = saved.and_then(|saved| saved.get("providerInstances"))
        {
            merged.insert("providerInstances".into(), instances.clone());
        }
        next.insert(project.clone(), Value::Object(merged));
    }
    next.retain(|_, entry| entry.as_object().is_some_and(|entry| !entry.is_empty()));
    Value::Object(next)
}

fn favorite_key(entry: &Value) -> (Option<&str>, Option<&str>) {
    (
        entry.get("provider").and_then(Value::as_str),
        entry.get("model").and_then(Value::as_str),
    )
}

fn apply_favorites(
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
    migrate: Option<&Value>,
) -> Value {
    let initial = present(patch.get("favorites"))
        .or_else(|| present(current.get("favorites")))
        .or_else(|| present(migrate.and_then(|m| m.get("favorites"))))
        .cloned()
        .unwrap_or(Value::Null);
    let Some(changes) = patch.get("setModelFavorites").and_then(Value::as_array) else {
        return initial;
    };
    let mut favorites = initial.as_array().cloned().unwrap_or_default();
    for change in changes {
        let key = favorite_key(change);
        if change.get("favorite").and_then(Value::as_bool) == Some(true) {
            if !favorites
                .iter()
                .any(|favorite| favorite_key(favorite) == key)
            {
                favorites.push(json!({"provider": key.0, "model": key.1}));
            }
        } else {
            favorites.retain(|favorite| favorite_key(favorite) != key);
        }
    }
    Value::Array(favorites)
}

fn empty_preferences() -> Value {
    json!({"hiddenModels": [], "modelOrder": []})
}

fn apply_model_preferences(
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
    migrate: Option<&Value>,
) -> Value {
    let mut preferences = present(patch.get("providerModelPreferences"))
        .or_else(|| present(current.get("providerModelPreferences")))
        .or_else(|| present(migrate.and_then(|m| m.get("providerModelPreferences"))))
        .cloned()
        .unwrap_or(Value::Null);
    if let Some(changes) = patch
        .get("setModelsHidden")
        .and_then(Value::as_array)
        .filter(|changes| !changes.is_empty())
    {
        let mut updated = preferences.as_object().cloned().unwrap_or_default();
        for change in changes {
            let (Some(provider), Some(model)) = favorite_key(change) else {
                continue;
            };
            let mut entry = present(updated.get(provider))
                .cloned()
                .unwrap_or_else(empty_preferences);
            let mut hidden: Vec<Value> = entry
                .get("hiddenModels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|hidden| hidden.as_str() != Some(model))
                .cloned()
                .collect();
            if change.get("hidden").and_then(Value::as_bool) == Some(true) {
                hidden.push(model.into());
            }
            entry["hiddenModels"] = Value::Array(hidden);
            updated.insert(provider.into(), entry);
        }
        preferences = Value::Object(updated);
    }
    if let Some(order) = patch.get("setProviderModelOrder")
        && let Some(provider) = order.get("provider").and_then(Value::as_str)
    {
        let mut updated = preferences.as_object().cloned().unwrap_or_default();
        let mut entry = present(updated.get(provider))
            .cloned()
            .unwrap_or_else(empty_preferences);
        entry["modelOrder"] = order
            .get("modelOrder")
            .cloned()
            .unwrap_or_else(|| json!([]));
        updated.insert(provider.into(), entry);
        preferences = Value::Object(updated);
    }
    preferences
}

fn background_patch(current_activity: &Value, patch: &Map<String, Value>) -> Option<Value> {
    let fetch = patch.get("automaticGitFetchInterval");
    let health = patch.get("providerHealthRefreshInterval");
    let intervals = fetch.is_some() || health.is_some();
    let mut overrides = Map::new();
    let profile = patch
        .get("backgroundActivityProfile")
        .and_then(Value::as_str);
    if profile.is_none() && !intervals {
        return None;
    }
    if profile.is_none()
        && current_activity.get("profile").and_then(Value::as_str) == Some("custom")
    {
        overrides = entries(current_activity.get("overrides"));
    }
    if let Some(fetch) = fetch {
        overrides.insert("automaticGitFetchInterval".into(), fetch.clone());
    }
    if let Some(health) = health {
        overrides.insert("providerHealthRefreshInterval".into(), health.clone());
    }
    let base = profile.map_or_else(
        || {
            let resolved = background::resolve(current_activity);
            Value::from(resolved.profile)
        },
        Value::from,
    );
    let mut next = json!({"schemaVersion": 1, "overrides": overrides});
    if intervals {
        next["profile"] = "custom".into();
        next["baseProfile"] = base;
    } else {
        next["profile"] = base;
    }
    Some(next)
}

fn option_selections(options: Option<&Value>) -> Option<Vec<(String, Value)>> {
    match options? {
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|item| {
                    Some((
                        item.get("id")?.as_str()?.to_owned(),
                        item.get("value")?.clone(),
                    ))
                })
                .collect(),
        ),
        Value::Object(record) => Some(
            record
                .iter()
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect(),
        ),
        _ => None,
    }
}

fn model_selection(
    instance_id: Value,
    model: Value,
    options: Option<Vec<(String, Value)>>,
) -> Value {
    let mut selection = json!({"instanceId": instance_id, "model": model});
    if let Some(options) = options.filter(|options| !options.is_empty()) {
        selection["options"] = options
            .into_iter()
            .map(|(id, value)| json!({"id": id, "value": value}))
            .collect();
    }
    selection
}

fn text_generation_selection(current: &Value, patch: &Value) -> Value {
    let instance_id = patch
        .get("instanceId")
        .or_else(|| current.get("instanceId"))
        .cloned()
        .unwrap_or(Value::Null);
    let model = patch
        .get("model")
        .or_else(|| current.get("model"))
        .cloned()
        .unwrap_or(Value::Null);
    let current_options = option_selections(current.get("options"));
    let patch_options = option_selections(patch.get("options"));
    let replace = patch.get("instanceId").is_some() || patch.get("model").is_some();
    let options = if replace {
        patch_options
    } else {
        match patch_options {
            None => current_options,
            Some(patch_options) if patch_options.is_empty() => None,
            Some(patch_options) => {
                let mut merged = current_options.unwrap_or_default();
                for (id, value) in patch_options {
                    match merged.iter_mut().find(|(existing, _)| *existing == id) {
                        Some(slot) => slot.1 = value,
                        None => merged.push((id, value)),
                    }
                }
                Some(merged)
            }
        }
    };
    model_selection(instance_id, model, options)
}

/// `current` is the full decoded settings; the result is the full next settings.
pub fn apply(
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
    known_project_keys: &[String],
) -> Map<String, Value> {
    let mut patch = patch.clone();
    translate_legacy_project_maps(current, &mut patch);
    let migrate = patch.get("migrateModelPreferences").cloned();
    let current_activity = background::normalize_server(current);
    let activity_patch = background_patch(&current_activity, &patch);
    let favorites = apply_favorites(current, &patch, migrate.as_ref());
    let preferences = apply_model_preferences(current, &patch, migrate.as_ref());

    let separate = [
        "migrateModelPreferences",
        "setModelFavorites",
        "setModelsHidden",
        "setProviderModelOrder",
        "providerModelPreferences",
        "automaticGitFetchInterval",
        "providerHealthRefreshInterval",
        "backgroundActivityProfile",
        "backgroundActivity",
        "worktreeCleanup",
        "usagePriceOverrides",
        "usageModelAliases",
        "projectSettingsOverrides",
    ];
    let for_merge: Map<String, Value> = patch
        .iter()
        .filter(|(key, _)| !separate.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let Value::Object(mut next) =
        deep_merge(&Value::Object(current.clone()), &Value::Object(for_merge))
    else {
        unreachable!("merging two objects yields an object");
    };
    next.insert("favorites".into(), favorites);
    next.insert("providerModelPreferences".into(), preferences);

    if let Some(cleanup) = patch.get("worktreeCleanup") {
        let value = if cleanup.get("mode").and_then(Value::as_str) == Some("custom") {
            let storage = entries(next.get("storageCleanup"));
            let mut rules: Map<String, Value> = CLEANUP_RULES
                .iter()
                .map(|key| {
                    (
                        (*key).to_owned(),
                        storage.get(*key).cloned().unwrap_or(Value::Null),
                    )
                })
                .collect();
            if let Some(saved) = current.get("worktreeCleanup")
                && saved.get("mode").and_then(Value::as_str) == Some("custom")
            {
                rules.extend(entries(saved.get("rules")));
            }
            rules.extend(entries(cleanup.get("rules")));
            json!({"mode": "custom", "rules": rules})
        } else {
            cleanup.clone()
        };
        next.insert("worktreeCleanup".into(), value);
    }

    let activity = match patch.get("backgroundActivity") {
        Some(activity) => background::merge(&current_activity, activity),
        None => activity_patch.unwrap_or(current_activity),
    };

    if let Some(directory) = patch.get("worktreesDirectory").and_then(Value::as_str)
        && Some(directory) != current.get("worktreesDirectory").and_then(Value::as_str)
    {
        let saved = current
            .get("worktreesDirectory")
            .and_then(Value::as_str)
            .unwrap_or("");
        let previous: Vec<Value> = current
            .get("previousWorktreesDirectories")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut next_previous: Vec<Value> = previous
            .iter()
            .filter(|entry| entry.as_str() != Some(directory))
            .cloned()
            .collect();
        if !saved.is_empty() && !previous.iter().any(|entry| entry.as_str() == Some(saved)) {
            next_previous.push(saved.into());
        }
        next.insert(
            "previousWorktreesDirectories".into(),
            Value::Array(next_previous),
        );
    }
    if let Some(overrides) = patch.get("projectSettingsOverrides") {
        let merged = merge_project_overrides(
            current.get("projectSettingsOverrides"),
            overrides,
            known_project_keys,
        );
        next.insert("projectSettingsOverrides".into(), merged);
    }
    for key in REPLACED_KEYS {
        if let Some(value) = patch.get(key) {
            next.insert(key.into(), value.clone());
        }
    }
    for key in ["usagePriceOverrides", "usageModelAliases"] {
        if let Some(value) = patch.get(key) {
            next.insert(key.into(), merge_entries(current.get(key), value));
        }
    }

    let mode = patched_idle_compaction(current, &patch);
    with_idle_compaction(&mut next, &mode);
    derive_legacy_project_overrides(&mut next);
    let normalized = background::normalize(&activity);
    let resolved = background::resolve(&normalized);
    next.insert("backgroundActivity".into(), normalized);
    next.insert(
        "automaticGitFetchInterval".into(),
        background::millis(resolved.automatic_git_fetch_interval()),
    );
    next.insert(
        "providerHealthRefreshInterval".into(),
        background::millis(resolved.provider_health_refresh_interval()),
    );
    next.insert("backgroundActivityProfile".into(), resolved.profile.into());

    if let Some(selection) = patch.get("textGenerationModelSelection") {
        let saved = current
            .get("textGenerationModelSelection")
            .cloned()
            .unwrap_or(Value::Null);
        next.insert(
            "textGenerationModelSelection".into(),
            text_generation_selection(&saved, selection),
        );
    }
    next
}
