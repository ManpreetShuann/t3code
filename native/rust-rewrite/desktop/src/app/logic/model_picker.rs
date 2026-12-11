//! The provider and model picker's view model, read from the `providers` of
//! `server.getConfig`.
//!
//! Ported from `providerInstances.ts`, `modelOrdering.ts`, `modelSelection.ts`,
//! `providerModels.ts`, `client-runtime/modelSearch.ts` and the list building of
//! `components/chat/ModelPickerContent.tsx`.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{
    composer_logic::{RuntimeMode, SkillInfo, RUNTIME_MODES},
    composer_menu::{ProviderSkill, ProviderSlashCommand},
    search_ranking::{normalize_search_query, score_query_match, QueryMatch},
};

pub(crate) const ANTIGRAVITY_DEFAULT_MODEL: &str = "antigravity-default";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderModel {
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) short_name: Option<String>,
    pub(crate) sub_provider: Option<String>,
    pub(crate) aliases: Vec<String>,
    pub(crate) badge_new: bool,
    pub(crate) is_custom: bool,
    pub(crate) is_default: bool,
    pub(crate) is_legacy: bool,
    pub(crate) is_unavailable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubProvider {
    pub(crate) name: String,
    pub(crate) unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderEntry {
    pub(crate) instance_id: String,
    pub(crate) driver_kind: String,
    pub(crate) display_name: String,
    pub(crate) accent_color: Option<String>,
    pub(crate) continuation_group_key: Option<String>,
    pub(crate) enabled: bool,
    pub(crate) installed: bool,
    pub(crate) status: String,
    pub(crate) is_default: bool,
    pub(crate) is_available: bool,
    pub(crate) auth_status: String,
    pub(crate) sub_providers: Option<Vec<SubProvider>>,
    pub(crate) models_retained: bool,
    pub(crate) supported_runtime_modes: Vec<RuntimeMode>,
    pub(crate) show_interaction_mode_toggle: bool,
    pub(crate) message: Option<String>,
    pub(crate) can_authenticate: bool,
    pub(crate) can_install: bool,
    pub(crate) models: Vec<ProviderModel>,
    pub(crate) skills: Vec<ProviderSkill>,
    pub(crate) slash_commands: Vec<ProviderSlashCommand>,
}

fn skill_from_json(value: &Value) -> Option<ProviderSkill> {
    Some(ProviderSkill {
        info: SkillInfo {
            name: text(value, "name")?,
            display_name: text(value, "displayName"),
            short_description: text(value, "shortDescription"),
            description: text(value, "description"),
            scope: text(value, "scope"),
        },
        enabled: value.get("enabled").and_then(Value::as_bool)?,
        user_invocable: value.get("userInvocable").and_then(Value::as_bool).unwrap_or(true),
    })
}

fn slash_command_from_json(value: &Value) -> Option<ProviderSlashCommand> {
    Some(ProviderSlashCommand {
        name: text(value, "name")?,
        description: text(value, "description"),
        hint: value.get("input").and_then(|input| text(input, "hint")),
    })
}

fn provider_display_name_for_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "antigravity" => "Antigravity",
        "codex" => "Codex",
        "claudeAgent" | "claude" => "Claude",
        "cursor" => "Grok Build",
        "grok" => "Grok Build (legacy ACP)",
        "fx" => "fx",
        "kiro" => "Kiro",
        "muse" => "Muse Code",
        "acpRegistry" => "ACP Registry",
        "pi" => "Pi",
        "opencode" => "OpenCode",
        _ => return None,
    })
}

fn humanize_slug(slug: &str) -> String {
    let mut spaced = String::new();
    let mut previous: Option<char> = None;
    for ch in slug.chars() {
        if previous.is_some_and(|p| p.is_lowercase()) && ch.is_uppercase() {
            spaced.push(' ');
        }
        spaced.push(if matches!(ch, '_' | '-') { ' ' } else { ch });
        previous = Some(ch);
    }
    let mut out = String::new();
    let mut at_word_start = true;
    for ch in spaced.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if at_word_start {
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
        at_word_start = ch == ' ';
    }
    out
}

pub(crate) fn resolve_display_name(instance_id: &str, driver: &str, snapshot_name: Option<&str>) -> String {
    let trimmed = snapshot_name.map(str::trim).filter(|name| !name.is_empty());
    let kind_label = provider_display_name_for_kind(driver)
        .map(str::to_owned)
        .unwrap_or_else(|| humanize_slug(driver));
    if let Some(name) = trimmed
        && name != kind_label
    {
        return name.to_owned();
    }
    if instance_id != driver {
        let humanized = humanize_slug(instance_id);
        if !humanized.is_empty() {
            return humanized;
        }
    }
    trimmed.map_or(kind_label, str::to_owned)
}

pub(crate) fn normalize_accent_color(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    let hex = trimmed.strip_prefix('#')?;
    (hex.len() == 6 && hex.chars().all(|ch| ch.is_ascii_hexdigit())).then(|| trimmed.to_owned())
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|text| !text.is_empty())
}

fn model_from_json(value: &Value) -> Option<ProviderModel> {
    Some(ProviderModel {
        slug: text(value, "slug")?,
        name: text(value, "name")?,
        short_name: text(value, "shortName"),
        sub_provider: text(value, "subProvider"),
        aliases: value
            .get("aliases")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        badge_new: value.get("badge").and_then(Value::as_str) == Some("new"),
        is_custom: value.get("isCustom").and_then(Value::as_bool).unwrap_or(false),
        is_default: value.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
        is_legacy: value.get("isLegacy").and_then(Value::as_bool).unwrap_or(false),
        is_unavailable: false,
    })
}

/// `deriveProviderInstanceEntries`. A provider that does not decode is skipped.
pub(crate) fn entries_from_providers(providers: &Value) -> Vec<ProviderEntry> {
    let Some(items) = providers.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|snapshot| {
            let instance_id = text(snapshot, "instanceId")?;
            let driver = text(snapshot, "driver")?;
            let setup = snapshot.get("setup");
            Some(ProviderEntry {
                display_name: resolve_display_name(
                    &instance_id,
                    &driver,
                    snapshot.get("displayName").and_then(Value::as_str),
                ),
                accent_color: normalize_accent_color(snapshot.get("accentColor").and_then(Value::as_str)),
                continuation_group_key: snapshot
                    .get("continuation")
                    .and_then(|continuation| text(continuation, "groupKey")),
                enabled: snapshot.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                installed: snapshot.get("installed").and_then(Value::as_bool).unwrap_or(false),
                status: text(snapshot, "status").unwrap_or_else(|| "error".to_owned()),
                is_default: instance_id == driver,
                is_available: snapshot.get("availability").and_then(Value::as_str) != Some("unavailable"),
                auth_status: snapshot
                    .get("auth")
                    .and_then(|auth| text(auth, "status"))
                    .unwrap_or_else(|| "unknown".to_owned()),
                sub_providers: snapshot.get("subProviders").and_then(Value::as_array).map(|list| {
                    list.iter()
                        .filter_map(|item| {
                            Some(SubProvider {
                                name: text(item, "name")?,
                                unavailable_reason: text(item, "unavailableReason"),
                            })
                        })
                        .collect()
                }),
                models_retained: snapshot
                    .get("modelsRetained")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                supported_runtime_modes: snapshot
                    .get("supportedRuntimeModes")
                    .and_then(Value::as_array)
                    .map(|modes| {
                        modes
                            .iter()
                            .filter_map(|mode| mode.as_str().and_then(RuntimeMode::from_wire))
                            .collect()
                    })
                    .unwrap_or_default(),
                show_interaction_mode_toggle: snapshot
                    .get("showInteractionModeToggle")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                message: text(snapshot, "message"),
                can_authenticate: setup
                    .and_then(|setup| setup.get("canAuthenticate"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                can_install: setup
                    .and_then(|setup| setup.get("canInstall"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                models: snapshot
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|models| models.iter().filter_map(model_from_json).collect())
                    .unwrap_or_default(),
                skills: snapshot
                    .get("skills")
                    .and_then(Value::as_array)
                    .map(|skills| skills.iter().filter_map(skill_from_json).collect())
                    .unwrap_or_default(),
                slash_commands: snapshot
                    .get("slashCommands")
                    .and_then(Value::as_array)
                    .map(|commands| commands.iter().filter_map(slash_command_from_json).collect())
                    .unwrap_or_default(),
                instance_id,
                driver_kind: driver,
            })
        })
        .collect()
}

/// Picker order: each driver's default instance first, then its custom instances.
pub(crate) fn sort_entries(entries: Vec<ProviderEntry>) -> Vec<ProviderEntry> {
    let mut kinds: Vec<String> = Vec::new();
    for entry in &entries {
        if !kinds.contains(&entry.driver_kind) {
            kinds.push(entry.driver_kind.clone());
        }
    }
    let mut sorted = Vec::with_capacity(entries.len());
    for kind in kinds {
        let bucket = entries.iter().filter(|entry| entry.driver_kind == kind);
        sorted.extend(bucket.clone().filter(|entry| entry.is_default).cloned());
        sorted.extend(bucket.filter(|entry| !entry.is_default).cloned());
    }
    sorted
}

fn is_healthy(entry: &ProviderEntry) -> bool {
    if !entry.enabled || !entry.is_available {
        return false;
    }
    if entry.status == "ready" {
        return true;
    }
    if entry.status != "warning" {
        return false;
    }
    let usable: HashSet<&str> = entry
        .sub_providers
        .iter()
        .flatten()
        .filter(|sub| sub.unavailable_reason.is_none())
        .map(|sub| sub.name.as_str())
        .collect();
    entry
        .models
        .iter()
        .any(|model| model.sub_provider.as_deref().is_some_and(|sub| usable.contains(sub)))
}

/// Also true after a check that only failed or ran late: an earlier check's models stay offered.
pub(crate) fn is_picker_ready(entry: &ProviderEntry) -> bool {
    if is_healthy(entry) {
        return true;
    }
    if !entry.enabled || !entry.is_available || entry.sub_providers.is_some() {
        return false;
    }
    if entry.models_retained {
        return true;
    }
    entry.status == "warning"
        && entry.installed
        && entry.auth_status == "authenticated"
        && !entry.models.is_empty()
}

pub(crate) fn is_picker_visible(entry: &ProviderEntry) -> bool {
    entry.enabled
}

fn is_selectable(entry: &ProviderEntry) -> bool {
    entry.enabled && entry.is_available
}

pub(crate) fn resolve_selectable_entry<'a>(
    entries: &'a [ProviderEntry],
    instance_id: Option<&str>,
) -> Option<&'a ProviderEntry> {
    if let Some(id) = instance_id
        && let Some(requested) = entries.iter().find(|entry| entry.instance_id == id)
        && is_selectable(requested)
    {
        return Some(requested);
    }
    entries
        .iter()
        .find(|entry| is_healthy(entry))
        .or_else(|| entries.iter().find(|entry| is_selectable(entry) && entry.status != "error"))
}

pub(crate) fn default_instance_model(entry: &ProviderEntry) -> Option<String> {
    entry
        .models
        .iter()
        .find(|model| model.is_default && !model.is_custom)
        .or_else(|| entry.models.iter().find(|model| !model.is_custom))
        .or_else(|| entry.models.first())
        .map(|model| model.slug.clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelSelection {
    pub(crate) instance_id: String,
    pub(crate) model: String,
}

impl ModelSelection {
    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            instance_id: text(value, "instanceId")?,
            model: text(value, "model")?,
        })
    }

    pub(crate) fn to_json(&self) -> Value {
        serde_json::json!({"instanceId": self.instance_id, "model": self.model})
    }
}

pub(crate) fn resolve_default_selection(
    entries: &[ProviderEntry],
    selection: Option<&ModelSelection>,
) -> Option<ModelSelection> {
    let entry = resolve_selectable_entry(entries, selection.map(|s| s.instance_id.as_str()))?;
    if let Some(selection) = selection
        && selection.instance_id == entry.instance_id
    {
        return Some(selection.clone());
    }
    default_instance_model(entry).map(|model| ModelSelection {
        instance_id: entry.instance_id.clone(),
        model,
    })
}

/// A project's own default: the first driver group wins before any other.
pub(crate) fn resolve_project_default_selection(entries: &[ProviderEntry]) -> Option<ModelSelection> {
    let first_kind = entries.first().map(|entry| entry.driver_kind.as_str());
    let group: Vec<ProviderEntry> = entries
        .iter()
        .filter(|entry| Some(entry.driver_kind.as_str()) == first_kind)
        .cloned()
        .collect();
    let entry = resolve_selectable_entry(&group, None).or_else(|| resolve_selectable_entry(entries, None))?;
    default_instance_model(entry).map(|model| ModelSelection {
        instance_id: entry.instance_id.clone(),
        model,
    })
}

/// `resolveSelectableModel`: a slug, or the model whose name or alias matches it.
pub(crate) fn resolve_selectable_model(value: &str, options: &[ProviderModel]) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_lowercase();
    options
        .iter()
        .find(|option| option.slug == trimmed)
        .or_else(|| options.iter().find(|option| option.name.to_lowercase() == lowered))
        .or_else(|| {
            options
                .iter()
                .find(|option| option.aliases.iter().any(|alias| alias.to_lowercase() == lowered))
        })
        .map(|option| option.slug.clone())
}

/// The model preferences the picker applies: hidden slugs and a custom order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelPreferences {
    pub(crate) hidden: Vec<String>,
    pub(crate) order: Vec<String>,
    pub(crate) favorites: Vec<(String, String)>,
}

impl ModelPreferences {
    /// Reads `providerModelPreferences[instanceId]` and the favorites of the server settings.
    pub(crate) fn from_settings(settings: &Value, instance_id: &str) -> Self {
        let preferences = settings
            .get("providerModelPreferences")
            .and_then(|all| all.get(instance_id));
        let list = |key: &str| -> Vec<String> {
            preferences
                .and_then(|prefs| prefs.get(key))
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
                .unwrap_or_default()
        };
        Self {
            hidden: list("hiddenModels"),
            order: list("modelOrder"),
            favorites: favorites_from_settings(settings),
        }
    }
}

pub(crate) fn favorites_from_settings(settings: &Value) -> Vec<(String, String)> {
    settings
        .get("favorites")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| Some((text(item, "provider")?, text(item, "model")?)))
                .collect()
        })
        .unwrap_or_default()
}

/// `sortModelsForProviderInstance`: custom order first, then the provider's own order.
pub(crate) fn sort_models(models: &[ProviderModel], order: &[String]) -> Vec<ProviderModel> {
    let rank = |slug: &str| order.iter().position(|candidate| candidate == slug);
    let mut indexed: Vec<(usize, &ProviderModel)> = models.iter().enumerate().collect();
    indexed.sort_by_key(|(index, model)| (rank(&model.slug).unwrap_or(usize::MAX), *index));
    indexed.into_iter().map(|(_, model)| model.clone()).collect()
}

/// The model options one instance offers: hidden built-ins removed, the order applied, and the
/// thread's own selection kept when a runtime catalog briefly omits it.
pub(crate) fn model_options(
    entry: &ProviderEntry,
    preferences: &ModelPreferences,
    selected_model: Option<&str>,
) -> Vec<ProviderModel> {
    let visible: Vec<ProviderModel> = entry
        .models
        .iter()
        .filter(|model| model.is_custom || !preferences.hidden.contains(&model.slug))
        .cloned()
        .collect();
    let mut options = sort_models(&visible, &preferences.order);
    if has_runtime_model_catalog(&entry.driver_kind)
        && let Some(slug) = selected_model.map(str::trim).filter(|slug| !slug.is_empty())
        && !is_runtime_default_alias(&entry.driver_kind, slug)
        && resolve_selectable_model(slug, &entry.models).is_none()
        && !preferences.hidden.iter().any(|hidden| hidden == slug)
        && !options.iter().any(|option| option.slug == slug)
    {
        options.push(ProviderModel {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            short_name: None,
            sub_provider: None,
            aliases: Vec::new(),
            badge_new: false,
            is_custom: false,
            is_default: false,
            is_legacy: false,
            is_unavailable: true,
        });
    }
    options
}

pub(crate) fn has_runtime_model_catalog(driver: &str) -> bool {
    matches!(driver, "codex" | "opencode" | "antigravity" | "cursor" | "pi" | "acpRegistry")
}

fn is_runtime_default_alias(driver: &str, model: &str) -> bool {
    matches!(driver, "antigravity" | "acpRegistry") && model == default_model_for_driver(driver)
}

fn default_model_for_driver(driver: &str) -> &'static str {
    match driver {
        "antigravity" => ANTIGRAVITY_DEFAULT_MODEL,
        _ => "default",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickerItem {
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) short_name: Option<String>,
    pub(crate) sub_provider: Option<String>,
    pub(crate) badge_new: bool,
    pub(crate) instance_id: String,
    pub(crate) driver_kind: String,
    pub(crate) instance_display_name: String,
    pub(crate) accent_color: Option<String>,
    pub(crate) continuation_group_key: Option<String>,
    pub(crate) is_legacy: bool,
    pub(crate) is_unavailable: bool,
}

pub(crate) fn model_key(instance_id: &str, slug: &str) -> String {
    format!("{instance_id}:{slug}")
}

/// The picker's own item key, `modelPickerModelKey`.
pub(crate) fn picker_model_key(instance_id: &str, slug: &str) -> String {
    format!("model:{}:{instance_id}{slug}", instance_id.len())
}

pub(crate) fn parse_picker_model_key(key: &str) -> Option<(String, String)> {
    let encoded = key.strip_prefix("model:")?;
    let (length, value) = encoded.split_once(':')?;
    let length: usize = length.parse().ok()?;
    (length <= value.len() && value.is_char_boundary(length))
        .then(|| (value[..length].to_owned(), value[length..].to_owned()))
}

fn should_include_option(
    entry: &ProviderEntry,
    option: &ProviderModel,
    active_instance_id: &str,
    active_model: &str,
) -> bool {
    if entry.driver_kind == "antigravity" && option.slug == ANTIGRAVITY_DEFAULT_MODEL {
        return false;
    }
    if is_picker_ready(entry) {
        return true;
    }
    entry.enabled
        && has_runtime_model_catalog(&entry.driver_kind)
        && entry.instance_id == active_instance_id
        && option.slug == active_model
        && option.is_unavailable
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Tab<'a> {
    Favorites,
    Instance(&'a str),
}

pub(crate) struct PickerInput<'a> {
    pub(crate) entries: &'a [ProviderEntry],
    pub(crate) settings: &'a Value,
    pub(crate) active: &'a ModelSelection,
    pub(crate) locked_provider: Option<&'a str>,
    pub(crate) locked_continuation_group: Option<&'a str>,
}

impl PickerInput<'_> {
    fn matches_lock(&self, driver: &str, group: Option<&str>) -> bool {
        match self.locked_provider {
            None => true,
            Some(locked) => {
                driver == locked
                    && self
                        .locked_continuation_group
                        .is_none_or(|key| group == Some(key))
            }
        }
    }

    /// Every model the picker may show, across instances, in instance order.
    pub(crate) fn flat_models(&self) -> Vec<PickerItem> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let active_slug = self.active_model_slug();
        for entry in self.entries {
            let preferences = ModelPreferences::from_settings(self.settings, &entry.instance_id);
            let selected = (entry.instance_id == self.active.instance_id).then_some(self.active.model.as_str());
            for model in model_options(entry, &preferences, selected) {
                let key = picker_model_key(&entry.instance_id, &model.slug);
                if seen.contains(&key)
                    || !should_include_option(entry, &model, &self.active.instance_id, &active_slug)
                {
                    continue;
                }
                seen.insert(key);
                out.push(PickerItem {
                    slug: model.slug,
                    name: model.name,
                    short_name: model.short_name,
                    sub_provider: model.sub_provider,
                    badge_new: model.badge_new,
                    instance_id: entry.instance_id.clone(),
                    driver_kind: entry.driver_kind.clone(),
                    instance_display_name: entry.display_name.clone(),
                    accent_color: entry.accent_color.clone(),
                    continuation_group_key: entry.continuation_group_key.clone(),
                    is_legacy: model.is_legacy,
                    is_unavailable: model.is_unavailable,
                });
            }
        }
        out
    }

    fn active_model_slug(&self) -> String {
        let entry = self.entries.iter().find(|entry| entry.instance_id == self.active.instance_id);
        let preferences = entry
            .map(|entry| ModelPreferences::from_settings(self.settings, &entry.instance_id))
            .unwrap_or_default();
        let options = entry
            .map(|entry| model_options(entry, &preferences, Some(&self.active.model)))
            .unwrap_or_default();
        resolve_selected_model(entry.map(|entry| entry.driver_kind.as_str()), &self.active.model, &options)
            .map(|model| model.slug)
            .unwrap_or_else(|| {
                if self.active.model == ANTIGRAVITY_DEFAULT_MODEL {
                    String::new()
                } else {
                    self.active.model.clone()
                }
            })
    }

    /// The tab the picker opens on: the active instance, or Favorites when one of the favorites
    /// can be picked.
    pub(crate) fn initial_tab(&self) -> Tab<'_> {
        let active_tab = Tab::Instance(&self.active.instance_id);
        if self.locked_provider.is_some() {
            return active_tab;
        }
        let favorites = favorites_from_settings(self.settings);
        let flat = self.flat_models();
        let has_pickable_favorite = favorites.iter().any(|(provider, model)| {
            flat.iter()
                .any(|item| &item.instance_id == provider && &item.slug == model)
        });
        if has_pickable_favorite {
            Tab::Favorites
        } else {
            active_tab
        }
    }

    pub(crate) fn instance_order(&self) -> Vec<&str> {
        self.entries.iter().map(|entry| entry.instance_id.as_str()).collect()
    }
}

/// `resolveModelPickerSelectedModel`.
pub(crate) fn resolve_selected_model(
    driver_kind: Option<&str>,
    model: &str,
    options: &[ProviderModel],
) -> Option<ProviderModel> {
    if driver_kind == Some("antigravity") && model == ANTIGRAVITY_DEFAULT_MODEL {
        let available: Vec<&ProviderModel> = options
            .iter()
            .filter(|option| option.slug != ANTIGRAVITY_DEFAULT_MODEL && !option.is_unavailable)
            .collect();
        return available
            .iter()
            .find(|option| option.aliases.iter().any(|alias| alias == ANTIGRAVITY_DEFAULT_MODEL))
            .or_else(|| available.iter().find(|option| option.is_default))
            .map(|option| (*option).clone());
    }
    options.iter().find(|option| option.slug == model).cloned()
}

/// `sortProviderModelItems`.
pub(crate) fn sort_picker_items(
    items: Vec<PickerItem>,
    favorite_keys: &HashSet<String>,
    group_favorites: bool,
    instance_order: &[&str],
) -> Vec<PickerItem> {
    let mut indexed: Vec<(usize, PickerItem)> = items.into_iter().enumerate().collect();
    indexed.sort_by_key(|(index, item)| {
        let favorite = group_favorites && favorite_keys.contains(&model_key(&item.instance_id, &item.slug));
        (
            !favorite,
            instance_order
                .iter()
                .position(|id| *id == item.instance_id)
                .unwrap_or(usize::MAX),
            *index,
        )
    });
    indexed.into_iter().map(|(_, item)| item).collect()
}

fn normalize_model_text(value: &str) -> String {
    normalize_search_query(value, None)
}

fn score_search_token(field: &str, token: &str, base: i64) -> Option<i64> {
    score_query_match(
        field,
        token,
        QueryMatch {
            exact_base: base,
            prefix_base: Some(base + 2),
            boundary_base: Some(base + 4),
            includes_base: Some(base + 6),
            fuzzy_base: (token.chars().count() >= 3).then_some(base + 100),
            ignore_position: true,
            ..QueryMatch::default()
        },
    )
}

/// `scoreModelPickerSearch`: lower is better, `None` when a token matches nothing.
pub(crate) fn score_model_search(item: &PickerItem, is_favorite: bool, query: &str) -> Option<i64> {
    let tokens: Vec<String> = normalize_model_text(query)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if tokens.is_empty() {
        return Some(0);
    }
    let joined = tokens.join(" ");
    let squash = |value: &str| normalize_model_text(value).split_whitespace().collect::<Vec<_>>().join(" ");
    if joined == squash(&item.name) || joined == squash(item.short_name.as_deref().unwrap_or("")) {
        return Some(-1000);
    }
    let combined = normalize_model_text(
        &[
            Some(item.name.as_str()),
            item.short_name.as_deref(),
            item.sub_provider.as_deref(),
            Some(item.driver_kind.as_str()),
            Some(item.instance_display_name.as_str()),
        ]
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" "),
    );
    let mut fields = vec![normalize_model_text(&item.name)];
    fields.extend(item.short_name.as_deref().map(normalize_model_text));
    fields.extend(item.sub_provider.as_deref().map(normalize_model_text));
    fields.push(normalize_model_text(&item.driver_kind));
    fields.push(normalize_model_text(&item.instance_display_name));
    fields.push(combined);
    fields.push(normalize_model_text(&item.slug));
    let mut score = 0;
    for token in &tokens {
        let best = fields
            .iter()
            .enumerate()
            .filter_map(|(index, field)| score_search_token(field, token, index as i64 * 10))
            .min()?;
        score += best;
    }
    Some(if is_favorite { score - 24 } else { score })
}

/// `rankModelPickerSearch`.
pub(crate) fn rank_search(
    items: Vec<PickerItem>,
    query: &str,
    favorite_keys: &HashSet<String>,
) -> Vec<PickerItem> {
    let mut ranked: Vec<(i64, bool, usize, PickerItem)> = items
        .into_iter()
        .enumerate()
        .filter_map(|(order, item)| {
            let favorite = favorite_keys.contains(&model_key(&item.instance_id, &item.slug));
            score_model_search(&item, favorite, query).map(|score| (score, favorite, order, item))
        })
        .collect();
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    ranked.into_iter().map(|entry| entry.3).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SubProviderSection {
    pub(crate) name: String,
    pub(crate) unavailable_reason: Option<String>,
    pub(crate) models: Vec<PickerItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PickerRow {
    Model(PickerItem),
    LegacyHeader { instance_id: String, count: usize, expanded: bool },
    SubProviderHeader { instance_id: String, name: String, unavailable_reason: Option<String>, expanded: bool },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PickerState {
    pub(crate) expanded_legacy: HashSet<String>,
    pub(crate) expanded_sub_providers: HashSet<(String, String)>,
}

/// The rows the picker draws for a tab and search query, in order.
pub(crate) fn picker_rows(
    input: &PickerInput<'_>,
    tab: Tab<'_>,
    query: &str,
    state: &PickerState,
) -> Vec<PickerRow> {
    let favorites = favorites_from_settings(input.settings);
    let favorite_keys: HashSet<String> = favorites
        .iter()
        .map(|(provider, model)| model_key(provider, model))
        .collect();
    let is_favorite = |item: &PickerItem| favorite_keys.contains(&model_key(&item.instance_id, &item.slug));
    let flat = input.flat_models();
    let is_searching = !query.trim().is_empty();
    if is_searching {
        let candidates: Vec<PickerItem> = flat
            .into_iter()
            .filter(|item| input.matches_lock(&item.driver_kind, item.continuation_group_key.as_deref()))
            .collect();
        return rank_search(candidates, query, &favorite_keys)
            .into_iter()
            .map(PickerRow::Model)
            .collect();
    }
    let in_tab: Vec<PickerItem> = flat
        .into_iter()
        .filter(|item| input.matches_lock(&item.driver_kind, item.continuation_group_key.as_deref()))
        .filter(|item| match tab {
            Tab::Favorites => is_favorite(item),
            Tab::Instance(id) => item.instance_id == id,
        })
        .collect();
    let order = input.instance_order();
    let filtered = sort_picker_items(
        in_tab,
        &favorite_keys,
        tab != Tab::Favorites,
        if tab == Tab::Favorites { &order } else { &[] },
    );
    let Tab::Instance(instance_id) = tab else {
        return filtered.into_iter().map(PickerRow::Model).collect();
    };
    let entry = input.entries.iter().find(|entry| entry.instance_id == instance_id);
    if let Some(sub_providers) = entry
        .and_then(|entry| entry.sub_providers.as_ref())
        .filter(|list| !list.is_empty())
    {
        let names: HashSet<&str> = sub_providers.iter().map(|sub| sub.name.as_str()).collect();
        let mut rows: Vec<PickerRow> = filtered
            .iter()
            .filter(|item| !names.contains(item.sub_provider.as_deref().unwrap_or("")))
            .cloned()
            .map(PickerRow::Model)
            .collect();
        for sub in sub_providers {
            let expanded = state
                .expanded_sub_providers
                .contains(&(instance_id.to_owned(), sub.name.clone()));
            rows.push(PickerRow::SubProviderHeader {
                instance_id: instance_id.to_owned(),
                name: sub.name.clone(),
                unavailable_reason: sub.unavailable_reason.clone(),
                expanded,
            });
            if expanded {
                rows.extend(
                    filtered
                        .iter()
                        .filter(|item| item.sub_provider.as_deref() == Some(sub.name.as_str()))
                        .cloned()
                        .map(PickerRow::Model),
                );
            }
        }
        return rows;
    }
    let (legacy, current): (Vec<PickerItem>, Vec<PickerItem>) = filtered
        .into_iter()
        .partition(|item| item.is_legacy && !is_favorite(item));
    let mut rows: Vec<PickerRow> = current.into_iter().map(PickerRow::Model).collect();
    if !legacy.is_empty() {
        let expanded = state.expanded_legacy.contains(instance_id);
        rows.push(PickerRow::LegacyHeader {
            instance_id: instance_id.to_owned(),
            count: legacy.len(),
            expanded,
        });
        if expanded {
            rows.extend(legacy.into_iter().map(PickerRow::Model));
        }
    }
    rows
}

/// The sidebar entries: enabled instances, with the ones outside a lock last.
pub(crate) fn sidebar_entries<'a>(input: &PickerInput<'a>) -> Vec<&'a ProviderEntry> {
    let enabled = input.entries.iter().filter(|entry| is_picker_visible(entry));
    if input.locked_provider.is_none() {
        return enabled.collect();
    }
    let (mut available, disabled): (Vec<_>, Vec<_>) = enabled
        .partition(|entry| input.matches_lock(&entry.driver_kind, entry.continuation_group_key.as_deref()));
    available.extend(disabled);
    available
}

/// The provider after or before `selected`, wrapping, with Favorites first.
pub(crate) fn adjacent_provider(
    entries: &[ProviderEntry],
    selected: Tab<'_>,
    direction: i32,
    disabled: &HashSet<String>,
    selectable_unavailable: &HashSet<String>,
) -> String {
    let mut providers: Vec<String> = vec!["favorites".to_owned()];
    providers.extend(
        entries
            .iter()
            .filter(|entry| {
                !disabled.contains(&entry.instance_id)
                    && (is_picker_ready(entry) || selectable_unavailable.contains(&entry.instance_id))
            })
            .map(|entry| entry.instance_id.clone()),
    );
    let current = match selected {
        Tab::Favorites => "favorites",
        Tab::Instance(id) => id,
    };
    let len = providers.len() as i32;
    let index = providers.iter().position(|id| id == current).map(|i| i as i32);
    let next = match index {
        None if direction == 1 => 0,
        None => len - 1,
        Some(index) => (index + direction + len) % len,
    };
    providers[next as usize].clone()
}

/// A summary of a provider's state for its row and the setup prompt.
pub(crate) fn provider_status_message(entry: &ProviderEntry) -> String {
    if let Some(message) = &entry.message {
        return message.clone();
    }
    if !entry.enabled {
        return format!("{} is disabled.", entry.display_name);
    }
    if !entry.installed {
        return format!("{} is not installed.", entry.display_name);
    }
    if entry.auth_status == "unauthenticated" {
        return format!("{} is not signed in.", entry.display_name);
    }
    match entry.status.as_str() {
        "ready" => format!("{} is ready.", entry.display_name),
        "warning" => format!("{} has a warning.", entry.display_name),
        _ => format!("{} is unavailable.", entry.display_name),
    }
}

/// The modes any of these providers supports; `None` when one reports none (all supported).
pub(crate) fn supported_runtime_modes(entry: Option<&ProviderEntry>) -> Option<Vec<RuntimeMode>> {
    let entry = entry?;
    (!entry.supported_runtime_modes.is_empty()).then(|| {
        RUNTIME_MODES
            .into_iter()
            .filter(|mode| entry.supported_runtime_modes.contains(mode))
            .collect()
    })
}

pub(crate) fn favorites_set(settings: &Value) -> HashSet<String> {
    favorites_from_settings(settings)
        .into_iter()
        .map(|(provider, model)| model_key(&provider, &model))
        .collect()
}

/// Entries grouped by instance id, for lookups.
pub(crate) fn by_instance(entries: &[ProviderEntry]) -> HashMap<&str, &ProviderEntry> {
    entries.iter().map(|entry| (entry.instance_id.as_str(), entry)).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn providers() -> Value {
        json!([
            {"instanceId": "codex", "driver": "codex", "enabled": true, "installed": true,
             "status": "ready", "auth": {"status": "authenticated"}, "availability": "available",
             "models": [
                {"slug": "gpt-5", "name": "GPT-5", "isCustom": false, "isDefault": true},
                {"slug": "gpt-4", "name": "GPT-4", "isCustom": false, "isLegacy": true},
                {"slug": "gpt-5-mini", "name": "GPT-5 Mini", "shortName": "Mini", "isCustom": false}
             ]},
            {"instanceId": "claudeAgent", "driver": "claudeAgent", "enabled": true, "installed": true,
             "status": "ready", "auth": {"status": "authenticated"},
             "supportedRuntimeModes": ["approval-required", "full-access"],
             "models": [
                {"slug": "claude-opus", "name": "Claude Opus", "isCustom": false, "isDefault": true},
                {"slug": "claude-haiku", "name": "Claude Haiku", "isCustom": false}
             ]},
            {"instanceId": "codex_work", "driver": "codex", "displayName": "Codex", "enabled": true,
             "installed": true, "status": "ready", "auth": {"status": "authenticated"},
             "models": [{"slug": "gpt-5", "name": "GPT-5", "isCustom": false}]},
            {"instanceId": "opencode", "driver": "opencode", "enabled": false, "installed": false,
             "status": "disabled", "auth": {"status": "unknown"}, "models": []}
        ])
    }

    fn entries() -> Vec<ProviderEntry> {
        sort_entries(entries_from_providers(&providers()))
    }

    #[test]
    fn entries_decode_names_defaults_and_modes() {
        let entries = entries();
        let ids: Vec<_> = entries.iter().map(|entry| entry.instance_id.as_str()).collect();
        assert_eq!(ids, ["codex", "codex_work", "claudeAgent", "opencode"]);
        assert_eq!(entries[0].display_name, "Codex");
        assert_eq!(entries[1].display_name, "Codex Work");
        assert_eq!(entries[2].display_name, "Claude");
        assert!(entries[0].is_default && !entries[1].is_default);
        assert_eq!(
            entries[2].supported_runtime_modes,
            [RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess]
        );
    }

    #[test]
    fn readiness_follows_status_enabled_and_retained_models() {
        let entries = entries();
        assert!(is_picker_ready(&entries[0]));
        assert!(!is_picker_ready(&entries[3]));
        let mut warned = entries[0].clone();
        warned.status = "warning".to_owned();
        warned.auth_status = "unknown".to_owned();
        assert!(!is_picker_ready(&warned));
        warned.models_retained = true;
        assert!(is_picker_ready(&warned));
        warned.models_retained = false;
        warned.auth_status = "authenticated".to_owned();
        warned.installed = true;
        assert!(is_picker_ready(&warned));
        warned.sub_providers = Some(vec![]);
        assert!(!is_picker_ready(&warned));
    }

    #[test]
    fn sub_provider_warnings_keep_the_healthy_backends() {
        let mut entry = entries()[0].clone();
        entry.status = "warning".to_owned();
        entry.sub_providers = Some(vec![
            SubProvider { name: "a".into(), unavailable_reason: None },
            SubProvider { name: "b".into(), unavailable_reason: Some("signed out".into()) },
        ]);
        entry.models[0].sub_provider = Some("a".into());
        assert!(is_picker_ready(&entry));
        entry.models[0].sub_provider = Some("b".into());
        assert!(!is_picker_ready(&entry));
    }

    #[test]
    fn default_selection_prefers_the_requested_then_the_first_healthy_instance() {
        let entries = entries();
        let claude = ModelSelection { instance_id: "claudeAgent".into(), model: "claude-haiku".into() };
        assert_eq!(resolve_default_selection(&entries, Some(&claude)), Some(claude));
        let missing = ModelSelection { instance_id: "opencode".into(), model: "x".into() };
        assert_eq!(
            resolve_default_selection(&entries, Some(&missing)),
            Some(ModelSelection { instance_id: "codex".into(), model: "gpt-5".into() })
        );
        assert_eq!(resolve_project_default_selection(&entries).map(|s| s.instance_id), Some("codex".into()));
        assert_eq!(resolve_default_selection(&[], None), None);
    }

    #[test]
    fn model_resolution_matches_slug_name_and_alias() {
        let models = vec![ProviderModel {
            slug: "gpt-5".into(),
            name: "GPT-5".into(),
            short_name: None,
            sub_provider: None,
            aliases: vec!["Five".into()],
            badge_new: false,
            is_custom: false,
            is_default: false,
            is_legacy: false,
            is_unavailable: false,
        }];
        assert_eq!(resolve_selectable_model("gpt-5", &models).as_deref(), Some("gpt-5"));
        assert_eq!(resolve_selectable_model(" gpt-5 ", &models).as_deref(), Some("gpt-5"));
        assert_eq!(resolve_selectable_model("five", &models).as_deref(), Some("gpt-5"));
        assert_eq!(resolve_selectable_model("gpt", &models), None);
        assert_eq!(resolve_selectable_model("  ", &models), None);
    }

    #[test]
    fn preferences_hide_and_reorder_builtin_models_and_keep_custom_ones() {
        let entries = entries();
        let settings = json!({"providerModelPreferences": {"codex": {
            "hiddenModels": ["gpt-4"], "modelOrder": ["gpt-5-mini", "gpt-5"]}}});
        let preferences = ModelPreferences::from_settings(&settings, "codex");
        let slugs: Vec<_> = model_options(&entries[0], &preferences, None)
            .into_iter()
            .map(|model| model.slug)
            .collect();
        assert_eq!(slugs, ["gpt-5-mini", "gpt-5"]);
    }

    #[test]
    fn a_runtime_catalog_that_omits_the_selected_model_keeps_it_as_unavailable() {
        let entries = entries();
        let options = model_options(&entries[0], &ModelPreferences::default(), Some("gpt-7"));
        let last = options.last().unwrap();
        assert_eq!((last.slug.as_str(), last.is_unavailable), ("gpt-7", true));
        let options = model_options(&entries[2], &ModelPreferences::default(), Some("mystery"));
        assert!(options.iter().all(|model| model.slug != "mystery"));
    }

    fn active() -> ModelSelection {
        ModelSelection { instance_id: "codex".into(), model: "gpt-5".into() }
    }

    #[test]
    fn rows_list_the_selected_instance_with_legacy_models_collapsed() {
        let entries = entries();
        let settings = json!({});
        let active = active();
        let input = PickerInput { entries: &entries, settings: &settings, active: &active, locked_provider: None, locked_continuation_group: None };
        assert_eq!(input.initial_tab(), Tab::Instance("codex"));
        let rows = picker_rows(&input, Tab::Instance("codex"), "", &PickerState::default());
        assert_eq!(rows.len(), 3);
        assert!(matches!(&rows[2], PickerRow::LegacyHeader { count: 1, expanded: false, .. }));
        let mut state = PickerState::default();
        state.expanded_legacy.insert("codex".into());
        let rows = picker_rows(&input, Tab::Instance("codex"), "", &state);
        assert_eq!(rows.len(), 4);
        assert!(matches!(&rows[3], PickerRow::Model(item) if item.slug == "gpt-4"));
    }

    #[test]
    fn favorites_open_first_and_group_ahead_of_other_models() {
        let entries = entries();
        let settings = json!({"favorites": [{"provider": "claudeAgent", "model": "claude-haiku"}]});
        let active = active();
        let input = PickerInput { entries: &entries, settings: &settings, active: &active, locked_provider: None, locked_continuation_group: None };
        assert_eq!(input.initial_tab(), Tab::Favorites);
        let rows = picker_rows(&input, Tab::Favorites, "", &PickerState::default());
        assert!(matches!(&rows[..], [PickerRow::Model(item)] if item.slug == "claude-haiku"));
        let rows = picker_rows(&input, Tab::Instance("claudeAgent"), "", &PickerState::default());
        assert!(matches!(&rows[0], PickerRow::Model(item) if item.slug == "claude-haiku"));
    }

    #[test]
    fn a_locked_provider_limits_every_view_to_its_driver() {
        let entries = entries();
        let settings = json!({});
        let active = active();
        let input = PickerInput { entries: &entries, settings: &settings, active: &active, locked_provider: Some("codex"), locked_continuation_group: None };
        let rows = picker_rows(&input, Tab::Instance("claudeAgent"), "", &PickerState::default());
        assert!(rows.is_empty());
        let rows = picker_rows(&input, Tab::Instance("codex"), "opus", &PickerState::default());
        assert!(rows.is_empty());
        let sidebar: Vec<_> = sidebar_entries(&input).iter().map(|entry| entry.instance_id.as_str()).collect();
        assert_eq!(sidebar, ["codex", "codex_work", "claudeAgent"]);
    }

    #[test]
    fn search_ranks_exact_names_first_across_instances() {
        let entries = entries();
        let settings = json!({});
        let active = active();
        let input = PickerInput { entries: &entries, settings: &settings, active: &active, locked_provider: None, locked_continuation_group: None };
        let rows = picker_rows(&input, Tab::Instance("codex"), "mini", &PickerState::default());
        assert!(matches!(&rows[0], PickerRow::Model(item) if item.slug == "gpt-5-mini"));
        let rows = picker_rows(&input, Tab::Instance("codex"), "claude opus", &PickerState::default());
        assert!(matches!(&rows[0], PickerRow::Model(item) if item.slug == "claude-opus"));
        assert!(picker_rows(&input, Tab::Instance("codex"), "zzzz", &PickerState::default()).is_empty());
    }

    #[test]
    fn sub_provider_backends_list_as_collapsible_sections() {
        let mut entries = entries();
        entries[0].sub_providers = Some(vec![
            SubProvider { name: "east".into(), unavailable_reason: None },
            SubProvider { name: "west".into(), unavailable_reason: Some("signed out".into()) },
        ]);
        entries[0].models[0].sub_provider = Some("east".into());
        let settings = json!({});
        let active = active();
        let input = PickerInput { entries: &entries, settings: &settings, active: &active, locked_provider: None, locked_continuation_group: None };
        let mut state = PickerState::default();
        let rows = picker_rows(&input, Tab::Instance("codex"), "", &state);
        assert!(matches!(&rows[2], PickerRow::SubProviderHeader { name, expanded: false, .. } if name == "east"));
        state.expanded_sub_providers.insert(("codex".into(), "east".into()));
        let rows = picker_rows(&input, Tab::Instance("codex"), "", &state);
        assert!(rows.iter().any(|row| matches!(row, PickerRow::Model(item) if item.slug == "gpt-5")));
        assert!(rows.iter().any(|row| matches!(row, PickerRow::SubProviderHeader { name, unavailable_reason: Some(_), .. } if name == "west")));
    }

    #[test]
    fn provider_cycling_wraps_through_favorites_and_skips_disabled_instances() {
        let entries = entries();
        let none = HashSet::new();
        assert_eq!(adjacent_provider(&entries, Tab::Favorites, 1, &none, &none), "codex");
        assert_eq!(adjacent_provider(&entries, Tab::Favorites, -1, &none, &none), "claudeAgent");
        assert_eq!(adjacent_provider(&entries, Tab::Instance("claudeAgent"), 1, &none, &none), "favorites");
        let disabled: HashSet<String> = ["codex_work".to_owned()].into();
        assert_eq!(adjacent_provider(&entries, Tab::Instance("codex"), 1, &disabled, &none), "claudeAgent");
    }

    #[test]
    fn picker_keys_round_trip_instance_ids_containing_colons() {
        let key = picker_model_key("a:b", "slug:with:colons");
        assert_eq!(parse_picker_model_key(&key), Some(("a:b".into(), "slug:with:colons".into())));
        assert_eq!(parse_picker_model_key("legacy-models:x"), None);
        assert_eq!(parse_picker_model_key("model:99:short"), None);
    }

    #[test]
    fn antigravity_default_resolves_to_its_alias_or_default_model() {
        let options = vec![
            ProviderModel { slug: "flash".into(), name: "Flash".into(), short_name: None, sub_provider: None,
                aliases: vec![ANTIGRAVITY_DEFAULT_MODEL.into()], badge_new: false, is_custom: false,
                is_default: false, is_legacy: false, is_unavailable: false },
        ];
        let resolved = resolve_selected_model(Some("antigravity"), ANTIGRAVITY_DEFAULT_MODEL, &options);
        assert_eq!(resolved.map(|model| model.slug), Some("flash".into()));
        assert_eq!(resolve_selected_model(Some("codex"), "missing", &options), None);
    }

    #[test]
    fn status_messages_explain_why_a_provider_cannot_run() {
        let mut entry = entries()[0].clone();
        assert_eq!(provider_status_message(&entry), "Codex is ready.");
        entry.installed = false;
        assert_eq!(provider_status_message(&entry), "Codex is not installed.");
        entry.message = Some("Custom".into());
        assert_eq!(provider_status_message(&entry), "Custom");
    }
}
