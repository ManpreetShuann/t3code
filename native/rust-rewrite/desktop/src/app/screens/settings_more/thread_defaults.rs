mod snooze_editor;
pub(super) use snooze_editor::SnoozeEditor;

use super::*;
use crate::app::logic::model_picker::{ModelSelection, is_picker_ready};

impl View {
    pub(super) fn thread_defaults(&mut self, theme: Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let writable = self.can_write(&json!({}));
        let directory = div()
            .flex()
            .items_center()
            .w(px(288.))
            .h(px(28.))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(rgba(theme.input))
            .bg(rgba(theme.muted))
            .when(writable, |el| el.child(self.base_directory.clone()))
            .when(!writable, |el| {
                el.text_sm().opacity(0.6).child(
                    self.settings["addProjectBaseDirectory"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned(),
                )
            });
        let host = Field {
            id: "ghq-clone-layout",
            path: &["ghqCloneLayout"],
            kind: Kind::Switch(false),
            description: None,
            local: false,
        };
        let projects = widgets::settings_section(
            theme,
            "New projects",
            vec![
                widgets::settings_row(
                    theme,
                    "Add project starts in",
                    "Leave empty to use \"~/\" when the Add Project browser opens.",
                    directory,
                ),
                widgets::settings_row(
                    theme,
                    &host.title(),
                    &host.description(&self.settings),
                    self.control(host, writable, theme, cx),
                ),
            ],
        );
        let models = |key: &'static str| {
            let mut choices = vec![("Default".to_owned(), json!({(key): null}))];
            let current = ModelSelection::from_json(&self.settings[key]);
            let mut label = "Default".to_owned();
            if let Some(config) = &self.providers {
                for provider in config
                    .read(cx)
                    .snapshot
                    .providers
                    .iter()
                    .filter(|p| is_picker_ready(p))
                {
                    for model in &provider.models {
                        let choice = ModelSelection {
                            instance_id: provider.instance_id.clone(),
                            model: model.slug.clone(),
                        };
                        let name = format!("{} · {}", provider.display_name, model.name);
                        if current.as_ref() == Some(&choice) {
                            label = name.clone();
                        }
                        choices.push((name, json!({(key):choice.to_json()})));
                    }
                }
            }
            if choices.len() == 1 {
                return div()
                    .text_sm().opacity(0.5)
                    .text_color(rgba(theme.muted_foreground))
                    .child(
                        current.map_or("No providers available".to_owned(), |selection| {
                            selection.model
                        }),
                    )
                    .into_any_element();
            }
            self.choice(key, choices, label, false, writable, theme, cx)
        };
        let permissions = Field {
            id: "default-permissions",
            path: &["defaultRuntimeMode"],
            kind: Kind::Choice {
                options: &[
                    ("approval-required", "Approval required", ""),
                    ("auto-accept-edits", "Auto-accept edits", ""),
                    ("auto", "Auto", ""),
                    ("full-access", "Full access", ""),
                ],
                default: "full-access",
            },
            description: None,
            local: false,
        };
        let workspace = self.choice(
            "default-workspace",
            vec![
                ("Inherit".into(), json!({"defaultThreadEnvMode": null})),
                ("Local".into(), json!({"defaultThreadEnvMode":"local"})),
                (
                    "Worktree".into(),
                    json!({"defaultThreadEnvMode":"worktree"}),
                ),
            ],
            match self.settings["defaultThreadEnvMode"].as_str() {
                Some("local") => "Local",
                Some("worktree") => "Worktree",
                _ => "Inherit",
            }
            .to_owned(),
            false,
            writable,
            theme,
            cx,
        );
        let threads = widgets::settings_section(
            theme,
            "New threads",
            vec![
                widgets::settings_row(
                    theme,
                    "Model",
                    "Default model for new threads. Projects can override it.",
                    models("defaultModelSelection"),
                ),
                widgets::settings_row(
                    theme,
                    "Fallback model",
                    "Used for new threads when the default model's provider is out of usage.",
                    models("fallbackModelSelection"),
                ),
                widgets::settings_row(
                    theme,
                    "Permissions",
                    "Default permissions for new threads. Projects can override them.",
                    self.control(permissions, writable, theme, cx),
                ),
                widgets::settings_row(
                    theme,
                    "Workspace",
                    "Where new threads start. Projects and their t3.json can override it.",
                    workspace,
                ),
            ],
        );
        vec![projects.into_any_element(), threads.into_any_element(), self.snooze_section(theme, cx)]
    }
}
