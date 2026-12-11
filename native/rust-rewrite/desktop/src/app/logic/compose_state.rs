//! What the composer's controls show: the model, runtime mode and interaction
//! mode in force for the open thread (or a thread about to be created), after
//! the user's own choices, the thread's values and the server defaults, in that
//! order. The original derives the same in `ChatComposer` from the draft store,
//! the thread and the settings.

use serde_json::Value;

use super::{
    composer_logic::{
        InteractionMode, RUNTIME_MODES, RuntimeMode, resolve_compatible_runtime_mode,
    },
    model_picker::{
        ModelSelection, ProviderEntry, resolve_default_selection, supported_runtime_modes,
    },
};
use crate::live::compose::ComposeOptions;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Effective {
    pub(crate) selection: Option<ModelSelection>,
    pub(crate) model_label: String,
    pub(crate) runtime: RuntimeMode,
    pub(crate) runtime_choices: Vec<RuntimeMode>,
    pub(crate) interaction: InteractionMode,
    pub(crate) show_plan_toggle: bool,
}

fn model_label(entries: &[ProviderEntry], selection: &ModelSelection) -> String {
    entries
        .iter()
        .find(|entry| entry.instance_id == selection.instance_id)
        .and_then(|entry| entry.models.iter().find(|model| model.slug == selection.model))
        .map(|model| model.short_name.clone().unwrap_or_else(|| model.name.clone()))
        .unwrap_or_else(|| selection.model.clone())
}

pub(crate) fn effective(
    entries: &[ProviderEntry],
    settings: &Value,
    thread: Option<&Value>,
    chosen: &ComposeOptions,
) -> Effective {
    let from_thread = thread
        .and_then(|thread| thread.get("modelSelection"))
        .and_then(ModelSelection::from_json);
    let from_settings = settings
        .get("defaultModelSelection")
        .and_then(ModelSelection::from_json);
    let selection = chosen
        .model
        .clone()
        .or(from_thread)
        .or_else(|| resolve_default_selection(entries, from_settings.as_ref()));
    let entry = selection
        .as_ref()
        .and_then(|selection| entries.iter().find(|entry| entry.instance_id == selection.instance_id));
    let wire_mode = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .and_then(RuntimeMode::from_wire)
    };
    let wanted = chosen
        .runtime_mode
        .or_else(|| wire_mode(thread.and_then(|thread| thread.get("runtimeMode"))))
        .or_else(|| wire_mode(settings.get("defaultRuntimeMode")))
        .unwrap_or(RuntimeMode::FullAccess);
    let supported = supported_runtime_modes(entry);
    let (runtime_choices, runtime) = resolve_compatible_runtime_mode(wanted, supported.as_deref());
    let interaction = chosen
        .interaction_mode
        .or_else(|| {
            match thread
                .and_then(|thread| thread.get("interactionMode"))
                .and_then(Value::as_str)
            {
                Some("plan") => Some(InteractionMode::Plan),
                Some("default") => Some(InteractionMode::Default),
                _ => None,
            }
        })
        .unwrap_or(InteractionMode::Default);
    Effective {
        model_label: selection
            .as_ref()
            .map(|selection| model_label(entries, selection))
            .unwrap_or_else(|| "Select model".to_owned()),
        selection,
        runtime,
        runtime_choices: if runtime_choices.is_empty() {
            RUNTIME_MODES.to_vec()
        } else {
            runtime_choices
        },
        interaction,
        show_plan_toggle: entry.is_none_or(|entry| entry.show_interaction_mode_toggle),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::app::logic::model_picker::entries_from_providers;

    fn entries() -> Vec<ProviderEntry> {
        entries_from_providers(&json!([
            {"instanceId": "codex", "driver": "codex", "enabled": true, "installed": true,
             "status": "ready", "auth": {"status": "authenticated"},
             "models": [{"slug": "gpt-5", "name": "GPT-5", "shortName": "5", "isCustom": false}]},
            {"instanceId": "claudeAgent", "driver": "claudeAgent", "enabled": true,
             "installed": true, "status": "ready", "auth": {"status": "authenticated"},
             "models": [{"slug": "sonnet", "name": "Claude Sonnet", "isCustom": false}]}
        ]))
    }

    #[test]
    fn choices_win_over_the_thread_and_the_thread_over_the_defaults() {
        let entries = entries();
        let settings = json!({
            "defaultModelSelection": {"instanceId": "codex", "model": "gpt-5"},
            "defaultRuntimeMode": "approval-required"
        });
        let none = effective(&entries, &settings, None, &ComposeOptions::default());
        assert_eq!(none.model_label, "5");
        assert_eq!(none.runtime, RuntimeMode::ApprovalRequired);
        assert_eq!(none.interaction, InteractionMode::Default);

        let thread = json!({
            "modelSelection": {"instanceId": "claudeAgent", "model": "sonnet"},
            "runtimeMode": "auto", "interactionMode": "plan"
        });
        let open = effective(&entries, &settings, Some(&thread), &ComposeOptions::default());
        assert_eq!(open.model_label, "Claude Sonnet");
        assert_eq!(open.runtime, RuntimeMode::Auto);
        assert_eq!(open.interaction, InteractionMode::Plan);

        let chosen = ComposeOptions {
            model: Some(ModelSelection { instance_id: "codex".into(), model: "gpt-5".into() }),
            runtime_mode: Some(RuntimeMode::FullAccess),
            interaction_mode: Some(InteractionMode::Default),
            ..Default::default()
        };
        let both = effective(&entries, &settings, Some(&thread), &chosen);
        assert_eq!(both.model_label, "5");
        assert_eq!(both.runtime, RuntimeMode::FullAccess);
        assert_eq!(both.interaction, InteractionMode::Default);
    }

    #[test]
    fn no_providers_leave_the_model_unselected_and_every_mode_offered() {
        let state = effective(&[], &json!({}), None, &ComposeOptions::default());
        assert_eq!(state.selection, None);
        assert_eq!(state.model_label, "Select model");
        assert_eq!(state.runtime, RuntimeMode::FullAccess);
        assert_eq!(state.runtime_choices, RUNTIME_MODES.to_vec());
    }
}
