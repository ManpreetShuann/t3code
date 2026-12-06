//! `settings-general`, from apps/web/src/routes/_chat.settings.general.tsx,
//! which renders `GeneralSettingsPanel` in
//! apps/web/src/components/settings/SettingsPanels.tsx.
//!
//! Four sections, in the original's order: Notifications, Sidebar,
//! Confirmations, Display. Every title comes from
//! components/settings/settingsSearch.ts, every description from the panel
//! itself, and every default from `ClientSettingsSchema` in
//! packages/contracts/src/settings.ts.
//!
//! Gaps worth knowing before you extend this screen:
//! - Each row on this page is a *device* setting in the original, kept by the
//!   browser, not by the server. `server.getSettings` carries none of them, so
//!   the values below start at the contract's defaults and a change lives
//!   until the window closes. The screen still calls `server.getSettings`,
//!   because the original greys every control out when the environment cannot
//!   answer, and that is the state this reply decides.
//! - A select shows its chosen option but opens no menu; the original's reset
//!   buttons and inheritance markers are not drawn.

use gpui::{AnyElement, Context, IntoElement, Render, Window, div, prelude::*, px, rgba};
use serde_json::json;

use crate::app::{
    AppState, Screen,
    theme::{self, METRICS, Theme},
    widgets,
};

/// The rows this page owns, with the contract's decoding defaults.
/// packages/contracts/src/settings.ts `ClientSettingsSchema`.
struct DeviceSettings {
    notification_mode: &'static str,
    in_app_notifications: bool,
    project_grouping: bool,
    project_order: &'static str,
    working_shelf: bool,
    confirm_unpin: bool,
    confirm_archive: bool,
    confirm_delete: bool,
    confirm_terminal_close: bool,
    quit_shortcut: &'static str,
    language: &'static str,
    timestamp_format: &'static str,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            // NOTIFICATION_MODE_LABELS in apps/web/src/threadNotifications.ts.
            notification_mode: "Off",
            in_app_notifications: false,
            // DEFAULT_SIDEBAR_PROJECT_GROUPING_MODE is "repository", and
            // isProjectGroupingEnabled calls anything but "separate" enabled.
            project_grouping: true,
            // SIDEBAR_PROJECT_SORT_ORDER_LABELS for "updated_at".
            project_order: "Last user message",
            working_shelf: true,
            confirm_unpin: false,
            confirm_archive: false,
            confirm_delete: true,
            confirm_terminal_close: true,
            // QUIT_CONFIRMATION_MODE_LABELS for "hold".
            quit_shortcut: "Hold",
            // SUPPORTED_LOCALES holds the default "en".
            language: "English",
            // TIMESTAMP_FORMAT_LABELS for "locale".
            timestamp_format: "System default",
        }
    }
}

/// Which switch a click flips. The original addresses each row by the same id.
#[derive(Clone, Copy)]
enum Toggle {
    InAppNotifications,
    ProjectGrouping,
    WorkingShelf,
    ConfirmUnpin,
    ConfirmArchive,
    ConfirmDelete,
    ConfirmTerminalClose,
}

enum Environment {
    Reading,
    Ready,
    Unavailable(String),
}

pub(crate) struct View {
    settings: DeviceSettings,
    environment: Environment,
}

impl View {
    fn value(&self, toggle: Toggle) -> bool {
        match toggle {
            Toggle::InAppNotifications => self.settings.in_app_notifications,
            Toggle::ProjectGrouping => self.settings.project_grouping,
            Toggle::WorkingShelf => self.settings.working_shelf,
            Toggle::ConfirmUnpin => self.settings.confirm_unpin,
            Toggle::ConfirmArchive => self.settings.confirm_archive,
            Toggle::ConfirmDelete => self.settings.confirm_delete,
            Toggle::ConfirmTerminalClose => self.settings.confirm_terminal_close,
        }
    }

    fn flip(&mut self, toggle: Toggle) {
        let field = match toggle {
            Toggle::InAppNotifications => &mut self.settings.in_app_notifications,
            Toggle::ProjectGrouping => &mut self.settings.project_grouping,
            Toggle::WorkingShelf => &mut self.settings.working_shelf,
            Toggle::ConfirmUnpin => &mut self.settings.confirm_unpin,
            Toggle::ConfirmArchive => &mut self.settings.confirm_archive,
            Toggle::ConfirmDelete => &mut self.settings.confirm_delete,
            Toggle::ConfirmTerminalClose => &mut self.settings.confirm_terminal_close,
        };
        *field = !*field;
    }

    fn switch_row(
        &self,
        theme: Theme,
        id: &'static str,
        title: &str,
        description: &str,
        toggle: Toggle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checked = self.value(toggle);
        let control = div()
            .id(id)
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, _, cx| {
                view.flip(toggle);
                cx.notify();
            }))
            .child(widgets::switch(theme, checked));
        widgets::settings_row(theme, title, description, control)
    }

    fn notice(&self, theme: Theme) -> Option<AnyElement> {
        // settingsLayout.tsx SettingsUnavailableGroup: one line above the rows
        // saying why the controls below cannot be changed.
        let Environment::Unavailable(reason) = &self.environment else {
            return None;
        };
        Some(
            div()
                .flex()
                .gap_2()
                .px_4()
                .py_2()
                .rounded(px(METRICS.radius_lg))
                .bg(rgba(theme.warning_surface))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.warning_foreground))
                .child(format!("Settings are read-only here. {reason}"))
                .into_any_element(),
        )
    }
}

impl Screen for View {
    const ID: &'static str = "settings-general";
    const TITLE: &'static str = "General";

    fn open(app: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let Some(client) = app.client.clone() else {
            return Self {
                settings: DeviceSettings::default(),
                environment: Environment::Unavailable("The server is not connected.".into()),
            };
        };
        let call = client.request("server.getSettings", json!({}));
        cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.environment = match answer {
                    Ok(_) => Environment::Ready,
                    Err(error) => Environment::Unavailable(error.message()),
                };
                cx.notify();
            });
        })
        .detach();
        Self {
            settings: DeviceSettings::default(),
            environment: Environment::Reading,
        }
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let settings = &self.settings;
        let notifications = widgets::settings_section(
            theme,
            "Notifications",
            vec![
                widgets::settings_row(
                    theme,
                    "Thread notifications",
                    "System alerts when a thread finishes, fails, or needs input or approval. Applies to this device while T3 Code is open.",
                    widgets::select(theme, settings.notification_mode, 224.),
                ),
                self.switch_row(
                    theme,
                    "in-app-notifications",
                    "In-app notifications",
                    "Show a toast when another thread finishes, fails, or needs input or approval while this app has focus.",
                    Toggle::InAppNotifications,
                    cx,
                ),
            ],
        )
        .into_any_element();
        let sidebar = widgets::settings_section(
            theme,
            "Sidebar",
            vec![
                self.switch_row(
                    theme,
                    "project-grouping",
                    "Project grouping",
                    "Combine matching repositories across environments.",
                    Toggle::ProjectGrouping,
                    cx,
                ),
                widgets::settings_row(
                    theme,
                    "Project order",
                    "Order of projects in the sidebar project picker and command palette.",
                    widgets::select(theme, settings.project_order, 176.),
                ),
                self.switch_row(
                    theme,
                    "working-shelf",
                    "Working section",
                    "Fold working and monitoring threads into a Working section. They return to the top of the inbox when they need you. The boring sidebar in Labs has no Working section.",
                    Toggle::WorkingShelf,
                    cx,
                ),
            ],
        )
        .into_any_element();
        let confirmations = widgets::settings_section(
            theme,
            "Confirmations",
            vec![
                self.switch_row(
                    theme,
                    "unpin-confirmation",
                    "Unpin confirmation",
                    "Ask before unpinning a thread from the pinned section.",
                    Toggle::ConfirmUnpin,
                    cx,
                ),
                self.switch_row(
                    theme,
                    "archive-confirmation",
                    "Archive confirmation",
                    "Require a second click on the inline archive action before a thread is archived.",
                    Toggle::ConfirmArchive,
                    cx,
                ),
                self.switch_row(
                    theme,
                    "delete-confirmation",
                    "Delete confirmation",
                    "Ask before deleting a thread and its chat history.",
                    Toggle::ConfirmDelete,
                    cx,
                ),
                self.switch_row(
                    theme,
                    "terminal-close-confirmation",
                    "Terminal close confirmation",
                    "Ask before closing terminals and stopping their running processes.",
                    Toggle::ConfirmTerminalClose,
                    cx,
                ),
                // The original shows this row in the desktop app only, which
                // this native window is.
                widgets::settings_row(
                    theme,
                    "Quit shortcut",
                    "Hold mode also quits on two quick presses.",
                    widgets::select(theme, settings.quit_shortcut, 160.),
                ),
            ],
        )
        .into_any_element();
        let display = widgets::settings_section(
            theme,
            "Display",
            vec![
                widgets::settings_row(
                    theme,
                    "Language",
                    "System default follows your browser or OS language.",
                    widgets::select(theme, settings.language, 160.),
                ),
                widgets::settings_row(
                    theme,
                    "Time format",
                    "System default follows your browser or OS clock preference.",
                    widgets::select(theme, settings.timestamp_format, 160.),
                ),
            ],
        )
        .into_any_element();
        let sections = self
            .notice(theme)
            .into_iter()
            .chain([notifications, sidebar, confirmations, display])
            .collect();
        widgets::settings_page(theme, sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_switch_starts_at_the_contracts_default_and_flips_on_its_own() {
        let mut view = View {
            settings: DeviceSettings::default(),
            environment: Environment::Ready,
        };
        let defaults = [
            (Toggle::InAppNotifications, false),
            (Toggle::ProjectGrouping, true),
            (Toggle::WorkingShelf, true),
            (Toggle::ConfirmUnpin, false),
            (Toggle::ConfirmArchive, false),
            (Toggle::ConfirmDelete, true),
            (Toggle::ConfirmTerminalClose, true),
        ];
        for (toggle, expected) in defaults {
            assert_eq!(view.value(toggle), expected);
        }
        view.flip(Toggle::ConfirmDelete);
        assert!(!view.value(Toggle::ConfirmDelete));
        for (toggle, expected) in defaults {
            if !matches!(toggle, Toggle::ConfirmDelete) {
                assert_eq!(view.value(toggle), expected, "one flip moved another row");
            }
        }
    }
}
