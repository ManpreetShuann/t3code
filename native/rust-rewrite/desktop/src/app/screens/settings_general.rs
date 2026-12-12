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
//! Device settings are stored in client-settings.json. Server readiness
//! determines whether the controls are enabled.

use gpui::{
    AnyElement, Context, FocusHandle, IntoElement, KeyDownEvent, Render, Window, div, prelude::*,
    px, rgba,
};
use serde_json::json;

use crate::app::{
    AppState, Screen,
    theme::{self, METRICS, Theme},
    widgets,
};

/// The rows this page owns, with the contract's decoding defaults.
/// packages/contracts/src/settings.ts `ClientSettingsSchema`.
struct DeviceSettings {
    in_app_notifications: bool,
    project_grouping: bool,
    working_shelf: bool,
    confirm_unpin: bool,
    confirm_archive: bool,
    confirm_delete: bool,
    confirm_terminal_close: bool,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            in_app_notifications: false,
            // DEFAULT_SIDEBAR_PROJECT_GROUPING_MODE is "repository", and
            // isProjectGroupingEnabled calls anything but "separate" enabled.
            project_grouping: true,
            working_shelf: true,
            confirm_unpin: false,
            confirm_archive: false,
            confirm_delete: true,
            confirm_terminal_close: true,
        }
    }
}

#[derive(Clone, Copy)]
struct Choice {
    key: &'static str,
    options: &'static [(&'static str, &'static str)],
    default: &'static str,
    width: f32,
}

const NOTIFICATIONS: Choice = Choice {
    key: "notificationMode", width: 224., default: "off",
    options: &[
        ("off", "Off"), ("notifications", "Notifications only"),
        ("sound", "Sound only"), ("notifications-and-sound", "Notifications with sound"),
    ],
};
const PROJECT_ORDER: Choice = Choice {
    key: "sidebarProjectSortOrder", width: 176., default: "updated_at",
    options: &[("updated_at", "Last user message"), ("created_at", "Created at"), ("manual", "Manual")],
};
const QUIT: Choice = Choice {
    key: "confirmQuit", width: 160., default: "hold",
    options: &[("direct", "Direct"), ("hold", "Hold"), ("double-click", "Double press")],
};
const LANGUAGE: Choice = Choice {
    key: "language", width: 160., default: "en",
    options: &[
        ("system", "System default"), ("en", "English"), ("de", "Deutsch"),
        ("es", "Español"), ("fr", "Français"), ("ja", "日本語"), ("ko", "한국어"),
        ("pl", "Polski"), ("pt-BR", "Português (Brasil)"), ("ru", "Русский"),
        ("sv", "Svenska"), ("zh", "中文（简体）"),
    ],
};
const CHOICES: [Choice; 4] = [NOTIFICATIONS, PROJECT_ORDER, QUIT, LANGUAGE];

impl Choice {
    fn selected(self, saved: &serde_json::Value) -> (&'static str, &'static str) {
        let value = match (self.key, saved.get(self.key)) {
            ("confirmQuit", Some(serde_json::Value::Bool(false))) => "direct",
            (_, Some(serde_json::Value::String(value))) => value.as_str(),
            _ => self.default,
        };
        self.options.iter().copied().find(|(key, _)| *key == value)
            .unwrap_or_else(|| self.options.iter().copied()
                .find(|(key, _)| *key == if self.key == "language" { "system" } else { self.default })
                .expect("choice fallback exists"))
    }
}

#[test]
fn general_choices_decode_and_reset_each_renderer_value() {
    for choice in CHOICES {
        assert_eq!(choice.selected(&json!({})).0, choice.default);
        for &(key, label) in choice.options {
            let saved = json!({choice.key: key});
            assert_eq!(choice.selected(&saved), (key, label));
            let expected = if key == choice.default { json!({}) } else { json!({choice.key: choice.default}) };
            assert_eq!(defaults_patch(&saved), expected);
        }
    }
    assert_eq!(QUIT.selected(&json!({"confirmQuit":false})).1, "Direct");
    assert_eq!(LANGUAGE.selected(&json!({"language":"unknown"})).1, "System default");
}

/// Which switch a click flips. The original addresses each row by the same id.
#[derive(Clone, Copy)]
#[repr(usize)]
enum Toggle {
    InAppNotifications,
    ProjectGrouping,
    WorkingShelf,
    ConfirmUnpin,
    ConfirmArchive,
    ConfirmDelete,
    ConfirmTerminalClose,
}

impl Toggle {
    const ALL: [Self; 7] = [
        Self::InAppNotifications,
        Self::ProjectGrouping,
        Self::WorkingShelf,
        Self::ConfirmUnpin,
        Self::ConfirmArchive,
        Self::ConfirmDelete,
        Self::ConfirmTerminalClose,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::InAppNotifications => "inAppNotificationsEnabled",
            Self::ProjectGrouping => "sidebarProjectGroupingMode",
            Self::WorkingShelf => "sidebarWorkingShelfEnabled",
            Self::ConfirmUnpin => "confirmThreadUnpin",
            Self::ConfirmArchive => "confirmThreadArchive",
            Self::ConfirmDelete => "confirmThreadDelete",
            Self::ConfirmTerminalClose => "confirmTerminalClose",
        }
    }

    /// The client setting's JSON for a switch position. Grouping is a mode,
    /// the others are booleans.
    fn stored(self, on: bool) -> serde_json::Value {
        match self {
            Self::ProjectGrouping => json!(if on { "repository" } else { "separate" }),
            _ => json!(on),
        }
    }

    fn has_reset(self) -> bool {
        matches!(
            self,
            Self::ConfirmUnpin
                | Self::ConfirmArchive
                | Self::ConfirmDelete
                | Self::ConfirmTerminalClose
        )
    }
}

enum Environment {
    Reading,
    Ready,
    Unavailable(String),
}

/// Original TimestampFormat literals in GeneralSettingsPanel menu order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TimeFormat {
    #[default]
    System,
    TwelveHour,
    TwentyFourHour,
}

impl TimeFormat {
    const ALL: [Self; 3] = [Self::System, Self::TwelveHour, Self::TwentyFourHour];

    fn persist(self, cx: &mut gpui::App) {
        let format = match self {
            Self::System => "locale",
            Self::TwelveHour => "12-hour",
            Self::TwentyFourHour => "24-hour",
        };
        if let Err(error) = crate::app::client_settings::update(cx, &json!({"timestampFormat": format})) {
            eprintln!("Could not save time format: {error}");
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::System => "System default",
            Self::TwelveHour => "12-hour",
            Self::TwentyFourHour => "24-hour",
        }
    }

    fn step(self, forward: bool) -> Self {
        let index = self as usize;
        Self::ALL[if forward {
            (index + 1) % Self::ALL.len()
        } else {
            (index + Self::ALL.len() - 1) % Self::ALL.len()
        }]
    }
}

#[derive(Default)]
struct TimeFormatSelect {
    selected: TimeFormat,
    highlighted: Option<TimeFormat>,
}

impl TimeFormatSelect {
    fn toggle(&mut self, environment: &Environment) {
        if environment.allows_changes() {
            self.highlighted = self.highlighted.is_none().then_some(self.selected);
        }
    }

    fn choose(&mut self, value: TimeFormat, environment: &Environment) {
        if environment.allows_changes() && self.highlighted.take().is_some() {
            self.selected = value;
        }
    }

    /// Returns whether the key belongs to this control. In particular, Tab
    /// dismisses the list but is left for GPUI's normal focus traversal.
    fn key(&mut self, key: &str, held: bool, modified: bool, environment: &Environment) -> bool {
        if !environment.allows_changes() || held || (modified && key != "tab") {
            return false;
        }
        match key {
            "enter" | "space" => {
                if let Some(value) = self.highlighted {
                    self.choose(value, environment);
                } else {
                    self.toggle(environment);
                }
            }
            "up" | "down" => {
                self.highlighted = Some(
                    self.highlighted
                        .map_or(self.selected, |value| value.step(key == "down")),
                );
            }
            "escape" if self.highlighted.is_some() => self.highlighted = None,
            "tab" => {
                self.highlighted = None;
                return false;
            }
            _ => return false,
        }
        true
    }
}

const SWITCH_COUNT: usize = Toggle::ConfirmTerminalClose as usize + 1;

impl Environment {
    fn allows_changes(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

pub(crate) struct View {
    settings: DeviceSettings,
    dropdown: super::settings_more::Dropdown,
    environment: Environment,
    switch_focus: [FocusHandle; SWITCH_COUNT],
    reset_focus: [FocusHandle; SWITCH_COUNT],
    time_format: TimeFormatSelect,
    time_format_focus: FocusHandle,
}

/// Restore only preferences owned by native device settings. Server values,
/// credentials and unrelated keys in the shared file must stay untouched.
pub(crate) fn defaults_patch(saved: &serde_json::Value) -> serde_json::Value {
    use crate::app::logic::{appearance_interface::Row, server_settings::PAGES};
    let mut patch = json!({});
    let defaults = DeviceSettings::default();
    for toggle in Toggle::ALL {
        let default = toggle.stored(defaults.value(toggle));
        if saved.get(toggle.key()).is_some_and(|current| current != &default) {
            patch[toggle.key()] = default;
        }
    }
    for choice in CHOICES {
        if saved.get(choice.key).is_some_and(|value| value != choice.default) {
            patch[choice.key] = json!(choice.default);
        }
    }
    for (key, default) in [("timestampFormat", "locale"), ("nativeTheme", "t3-code"), ("nativeLightTheme", "t3-code"), ("nativeDarkTheme", "t3-code")] {
        if saved.get(key).is_some_and(|value| value != default) {
            patch[key] = json!(default);
        }
    }
    for row in Row::ALL {
        if !row.is_default(saved) {
            crate::app::client_settings::merge(&mut patch, &row.reset());
        }
    }
    for field in PAGES.iter().flat_map(|page| page.sections).flat_map(|section| section.fields) {
        if field.local && !field.is_default(saved) {
            crate::app::client_settings::merge(&mut patch, &field.reset_patch());
        }
    }
    patch
}

#[test]
fn restore_changes_only_owned_device_preferences() {
    let mut saved = json!({"confirmThreadDelete":false, "nativeTheme":"grove",
        "enableAgentDeviceAccess":true, "other":"keep", "diffLayout":"split"});
    let patch = defaults_patch(&saved);
    assert_eq!(patch, json!({"confirmThreadDelete":true, "nativeTheme":"t3-code", "diffLayout":"stacked"}));
    crate::app::client_settings::merge(&mut saved, &patch);
    assert_eq!(defaults_patch(&saved), json!({}));
}

impl DeviceSettings {
    /// The saved device settings over the defaults.
    fn from_client(values: &serde_json::Value) -> Self {
        let mut settings = Self::default();
        for toggle in Toggle::ALL {
            let saved = match (toggle, values.get(toggle.key())) {
                (Toggle::ProjectGrouping, Some(mode)) => mode.as_str().map(|mode| mode != "separate"),
                (_, Some(flag)) => flag.as_bool(),
                _ => None,
            };
            if let Some(saved) = saved {
                *settings.field(toggle) = saved;
            }
        }
        settings
    }

    fn persist(&self, toggle: Toggle, cx: &mut gpui::App) {
        let patch = json!({ toggle.key(): toggle.stored(self.value(toggle)) });
        if let Err(error) = crate::app::client_settings::update(cx, &patch) {
            eprintln!("device settings were not saved: {error}");
        }
    }

    fn field(&mut self, toggle: Toggle) -> &mut bool {
        match toggle {
            Toggle::InAppNotifications => &mut self.in_app_notifications,
            Toggle::ProjectGrouping => &mut self.project_grouping,
            Toggle::WorkingShelf => &mut self.working_shelf,
            Toggle::ConfirmUnpin => &mut self.confirm_unpin,
            Toggle::ConfirmArchive => &mut self.confirm_archive,
            Toggle::ConfirmDelete => &mut self.confirm_delete,
            Toggle::ConfirmTerminalClose => &mut self.confirm_terminal_close,
        }
    }

    fn value(&self, toggle: Toggle) -> bool {
        match toggle {
            Toggle::InAppNotifications => self.in_app_notifications,
            Toggle::ProjectGrouping => self.project_grouping,
            Toggle::WorkingShelf => self.working_shelf,
            Toggle::ConfirmUnpin => self.confirm_unpin,
            Toggle::ConfirmArchive => self.confirm_archive,
            Toggle::ConfirmDelete => self.confirm_delete,
            Toggle::ConfirmTerminalClose => self.confirm_terminal_close,
        }
    }

    fn can_reset(&self, toggle: Toggle, environment: &Environment) -> bool {
        environment.allows_changes()
            && toggle.has_reset()
            && self.value(toggle) != Self::default().value(toggle)
    }

    fn reset(&mut self, toggle: Toggle, environment: &Environment) -> bool {
        if !self.can_reset(toggle, environment) {
            return false;
        }
        // These settings are booleans, so flipping the one dirty field
        // restores its default without touching any other row.
        self.flip(toggle, environment)
    }

    fn flip(&mut self, toggle: Toggle, environment: &Environment) -> bool {
        if !environment.allows_changes() {
            return false;
        }
        let field = self.field(toggle);
        *field = !*field;
        true
    }
}

fn activation_key(key: &str, held: bool, modified: bool) -> bool {
    !held && !modified && matches!(key, "enter" | "space")
}

impl View {
    fn choice(&self, choice: Choice, saved: &serde_json::Value, theme: Theme, cx: &Context<Self>) -> AnyElement {
        use crate::app::icons::{Icon, icon};
        let writable = self.environment.allows_changes();
        let (current, label) = choice.selected(saved);
        let options = choice.options.iter().map(|&(value, name)| {
            (name.to_owned(), json!({choice.key: value}))
        }).collect();
        let menu = super::settings_more::choice_menu(
            choice.key, options, label.to_owned(), choice.width, writable, theme, self.dropdown,
            |view: &mut Self| &mut view.dropdown, Self::save_choice, cx,
        );
        if current == choice.default || !writable { return menu; }
        let reset = div().id(gpui::SharedString::from(format!("reset-{}", choice.key)))
            .focusable().tab_stop(true).cursor_pointer().p_1().rounded_md()
            .hover(|s| s.bg(rgba(theme.accent)))
            .focus(|s| s.bg(rgba(theme.accent)))
            .child(icon(Icon::RotateCcw, 14., theme.icon_muted))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.save_choice(json!({choice.key: choice.default}), cx);
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                if activation_key(&event.keystroke.key, event.is_held, event.keystroke.modifiers.number_of_modifiers() != 0) {
                    view.save_choice(json!({choice.key: choice.default}), cx);
                    cx.stop_propagation();
                }
            }));
        div().flex().items_center().gap_2().child(reset).child(menu).into_any_element()
    }

    fn save_choice(&mut self, patch: serde_json::Value, cx: &mut Context<Self>) {
        if !self.environment.allows_changes() { return; }
        if let Err(error) = crate::app::client_settings::update(cx, &patch) {
            eprintln!("Could not save device preference: {error}");
        }
        cx.notify();
    }

    fn reset_confirmation(
        &mut self,
        toggle: Toggle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.settings.reset(toggle, &self.environment) {
            return false;
        }
        self.settings.persist(toggle, cx);
        // The reset button disappears after applying the default. Keep
        // keyboard focus in the same row on its stable switch instead.
        window.focus(&self.switch_focus[toggle as usize]);
        cx.notify();
        true
    }

    fn switch_row(
        &self,
        theme: Theme,
        id: &'static str,
        title: &str,
        description: &str,
        toggle: Toggle,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checked = self.settings.value(toggle);
        let focus = &self.switch_focus[toggle as usize];
        let click_focus = focus.clone();
        let enabled = self.environment.allows_changes();
        let control = div()
            .id(id)
            .rounded_full()
            .when(enabled && focus.is_focused(window), |control| {
                control.shadow(vec![gpui::BoxShadow {
                    color: rgba(theme.ring).into(),
                    spread_radius: px(2.),
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                }])
            })
            .when(!enabled, |control| control.opacity(0.64))
            .when(enabled, |control| {
                control
                    .track_focus(focus)
                    .tab_stop(true)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if view.settings.flip(toggle, &view.environment) {
                            view.settings.persist(toggle, cx);
                            window.focus(&click_focus);
                            cx.notify();
                        }
                    }))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                        if activation_key(
                            &event.keystroke.key,
                            event.is_held,
                            event.keystroke.modifiers.number_of_modifiers() != 0,
                        ) && view.settings.flip(toggle, &view.environment)
                        {
                            view.settings.persist(toggle, cx);
                            cx.notify();
                            cx.stop_propagation();
                        }
                    }))
            })
            .child(widgets::switch(theme, checked));
        let reset = self.settings.can_reset(toggle, &self.environment).then(|| {
            let reset_focus = &self.reset_focus[toggle as usize];
            div()
                .id(("reset-general-confirmation", toggle as usize))
                .track_focus(reset_focus)
                .tab_stop(true)
                .cursor_pointer()
                .rounded(px(METRICS.radius_md))
                .border_1()
                .border_color(rgba(if reset_focus.is_focused(window) {
                    theme.ring
                } else {
                    theme.border
                }))
                .px_2()
                .py_1()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.foreground))
                .hover(|button| button.bg(rgba(theme.accent)))
                .child("Reset to default")
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.reset_confirmation(toggle, window, cx);
                }))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if activation_key(
                        &event.keystroke.key,
                        event.is_held,
                        event.keystroke.modifiers.number_of_modifiers() != 0,
                    ) && view.reset_confirmation(toggle, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
        });
        widgets::settings_row(
            theme,
            title,
            description,
            div()
                .flex()
                .items_center()
                .gap_2()
                .children(reset)
                .child(control),
        )
    }

    fn time_format_control(
        &self,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let enabled = self.environment.allows_changes();
        let focus = self.time_format_focus.clone();
        let focused = enabled && focus.is_focused(window);
        let highlighted = enabled.then_some(self.time_format.highlighted).flatten();
        let trigger = div()
            .id("general-time-format-trigger")
            .rounded(px(METRICS.radius_md))
            .when(focused, |control| {
                control.shadow(vec![gpui::BoxShadow {
                    color: rgba(theme.ring).into(),
                    spread_radius: px(2.),
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                }])
            })
            .when(!enabled, |control| control.opacity(0.64))
            .when(enabled, |control| {
                control
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        window.focus(&focus);
                        view.time_format.toggle(&view.environment);
                        cx.notify();
                    }))
            })
            .child(widgets::select(
                theme,
                self.time_format.selected.label(),
                160.,
            ));
        div()
            .id("general-time-format")
            .flex()
            .flex_col()
            .gap_1()
            .when(enabled, |control| {
                control
                    .track_focus(&self.time_format_focus)
                    .tab_stop(true)
                    .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                        if view.time_format.highlighted.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                        let previous = view.time_format.highlighted;
                        let selected = view.time_format.selected;
                        if view.time_format.key(
                            &event.keystroke.key,
                            event.is_held,
                            event.keystroke.modifiers.number_of_modifiers() != 0,
                            &view.environment,
                        ) {
                            cx.notify();
                            cx.stop_propagation();
                            if selected != view.time_format.selected { view.time_format.selected.persist(cx); }
                        } else if previous != view.time_format.highlighted {
                            cx.notify();
                        }
                    }))
            })
            .child(trigger)
            .children(highlighted.map(|highlighted| {
                div()
                    .w(px(160.))
                    .p_1()
                    .rounded(px(METRICS.radius_md))
                    .border_1()
                    .border_color(rgba(theme.input))
                    .bg(rgba(theme.popover))
                    .children(TimeFormat::ALL.map(|value| {
                        let active = value == highlighted;
                        div()
                            .id(("general-time-format-option", value as usize))
                            .px_2()
                            .py_1()
                            .rounded(px(METRICS.radius_md))
                            .text_size(px(METRICS.text_sm))
                            .text_color(rgba(if active {
                                theme.accent_foreground
                            } else {
                                theme.foreground
                            }))
                            .when(active, |option| option.bg(rgba(theme.accent)))
                            .hover(|option| {
                                option
                                    .bg(rgba(theme.accent))
                                    .text_color(rgba(theme.accent_foreground))
                            })
                            .cursor_pointer()
                            .child(value.label())
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.time_format.choose(value, &view.environment);
                                view.time_format.selected.persist(cx);
                                cx.notify();
                            }))
                    }))
            }))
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
        let switch_focus = std::array::from_fn(|_| cx.focus_handle());
        let reset_focus = std::array::from_fn(|_| cx.focus_handle());
        let time_format_focus = cx.focus_handle();
        let client_settings = crate::app::client_settings::current(cx);
        let saved = DeviceSettings::from_client(client_settings.values());
        let time_format = TimeFormatSelect {
            selected: match client_settings.values()["timestampFormat"].as_str() {
                Some("24-hour") => TimeFormat::TwentyFourHour,
                Some("12-hour") => TimeFormat::TwelveHour,
                _ => TimeFormat::System,
            },
            highlighted: None,
        };
        let Some(client) = app.client.clone() else {
            return Self {
                settings: saved,
                dropdown: None,
                environment: Environment::Unavailable("The server is not connected.".into()),
                switch_focus,
                reset_focus,
                time_format,
                time_format_focus,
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
            settings: saved,
            dropdown: None,
            environment: Environment::Reading,
            switch_focus,
            reset_focus,
            time_format,
            time_format_focus,
        }
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let settings = crate::app::client_settings::current(cx);
        let notifications = widgets::settings_section(
            theme,
            "Notifications",
            vec![
                widgets::settings_row(
                    theme,
                    "Thread notifications",
                    "System alerts when a thread finishes, fails, or needs input or approval. Applies to this device while T3 Code is open.",
                    self.choice(NOTIFICATIONS, settings.values(), theme, cx),
                ),
                self.switch_row(
                    theme,
                    "in-app-notifications",
                    "In-app notifications",
                    "Show a toast when another thread finishes, fails, or needs input or approval while this app has focus.",
                    Toggle::InAppNotifications,
                    window,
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
                    window,
                    cx,
                ),
                widgets::settings_row(
                    theme,
                    "Project order",
                    "Order of projects in the sidebar project picker and command palette.",
                    self.choice(PROJECT_ORDER, settings.values(), theme, cx),
                ),
                self.switch_row(
                    theme,
                    "working-shelf",
                    "Working section",
                    "Fold working and monitoring threads into a Working section. They return to the top of the inbox when they need you. The boring sidebar in Labs has no Working section.",
                    Toggle::WorkingShelf,
                    window,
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
                    window,
                    cx,
                ),
                self.switch_row(
                    theme,
                    "archive-confirmation",
                    "Archive confirmation",
                    "Require a second click on the inline archive action before a thread is archived.",
                    Toggle::ConfirmArchive,
                    window,
                    cx,
                ),
                self.switch_row(
                    theme,
                    "delete-confirmation",
                    "Delete confirmation",
                    "Ask before deleting a thread and its chat history.",
                    Toggle::ConfirmDelete,
                    window,
                    cx,
                ),
                self.switch_row(
                    theme,
                    "terminal-close-confirmation",
                    "Terminal close confirmation",
                    "Ask before closing terminals and stopping their running processes.",
                    Toggle::ConfirmTerminalClose,
                    window,
                    cx,
                ),
                // The original shows this row in the desktop app only, which
                // this native window is.
                widgets::settings_row(
                    theme,
                    "Quit shortcut",
                    "Hold mode also quits on two quick presses.",
                    self.choice(QUIT, settings.values(), theme, cx),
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
                    self.choice(LANGUAGE, settings.values(), theme, cx),
                ),
                widgets::settings_row(
                    theme,
                    "Time format",
                    "System default follows your browser or OS clock preference.",
                    self.time_format_control(theme, window, cx),
                ),
            ],
        )
        .into_any_element();
        let sections = self
            .notice(theme)
            .into_iter()
            .chain([widgets::device_scope(theme), notifications, sidebar, confirmations, display])
            .collect();
        widgets::settings_page(theme, sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_device_settings_override_the_defaults() {
        let saved = DeviceSettings::from_client(&json!({
            "inAppNotificationsEnabled": true,
            "sidebarProjectGroupingMode": "separate",
            "confirmThreadDelete": false,
        }));
        assert!(saved.in_app_notifications && !saved.project_grouping && !saved.confirm_delete);
        assert!(saved.working_shelf && saved.confirm_terminal_close);
        assert_eq!(Toggle::ProjectGrouping.stored(false), json!("separate"));
        assert_eq!(Toggle::ConfirmArchive.stored(true), json!(true));
    }

    #[test]
    fn time_format_menu_preserves_original_labels_and_keyboard_commit() {
        let ready = Environment::Ready;
        let mut menu = TimeFormatSelect::default();
        assert_eq!(
            TimeFormat::ALL.map(TimeFormat::label),
            ["System default", "12-hour", "24-hour"]
        );
        assert_eq!(menu.selected, TimeFormat::System);
        assert!(menu.key("enter", false, false, &ready));
        assert!(menu.key("up", false, false, &ready));
        assert_eq!(menu.highlighted, Some(TimeFormat::TwentyFourHour));
        assert!(menu.key("enter", false, false, &ready));
        assert_eq!(menu.selected, TimeFormat::TwentyFourHour);
        assert_eq!(menu.highlighted, None);
        menu.toggle(&ready);
        menu.choose(TimeFormat::System, &ready);
        assert_eq!(menu.selected, TimeFormat::System);
    }

    #[test]
    fn time_format_cancel_and_read_only_do_not_change_selection() {
        let ready = Environment::Ready;
        let mut menu = TimeFormatSelect::default();
        assert!(menu.key("down", false, false, &ready));
        assert!(menu.key("down", false, false, &ready));
        assert!(menu.key("escape", false, false, &ready));
        assert_eq!(menu.selected, TimeFormat::System);
        assert_eq!(menu.highlighted, None);
        menu.toggle(&ready);
        assert!(!menu.key("tab", false, true, &ready));
        assert_eq!(menu.highlighted, None);
        let disabled = Environment::Reading;
        menu.toggle(&disabled);
        assert!(!menu.key("enter", false, false, &disabled));
        menu.choose(TimeFormat::TwelveHour, &disabled);
        assert_eq!(menu.selected, TimeFormat::System);
        assert_eq!(menu.highlighted, None);
    }

    #[test]
    fn every_switch_starts_at_the_contracts_default_and_flips_on_its_own() {
        let mut settings = DeviceSettings::default();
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
            assert_eq!(settings.value(toggle), expected);
        }
        assert!(settings.flip(Toggle::ConfirmDelete, &Environment::Ready));
        assert!(!settings.value(Toggle::ConfirmDelete));
        for (toggle, expected) in defaults {
            if !matches!(toggle, Toggle::ConfirmDelete) {
                assert_eq!(
                    settings.value(toggle),
                    expected,
                    "one flip moved another row"
                );
            }
        }
    }

    #[test]
    fn read_only_settings_reject_switch_mutation() {
        let mut settings = DeviceSettings::default();
        for environment in [
            Environment::Reading,
            Environment::Unavailable("offline".into()),
        ] {
            assert!(!settings.flip(Toggle::ConfirmDelete, &environment));
            assert!(settings.value(Toggle::ConfirmDelete));
        }
    }

    #[test]
    fn resets_only_a_dirty_confirmation_to_its_own_default() {
        let mut settings = DeviceSettings::default();
        let ready = Environment::Ready;
        let confirmations = [
            Toggle::ConfirmUnpin,
            Toggle::ConfirmArchive,
            Toggle::ConfirmDelete,
            Toggle::ConfirmTerminalClose,
        ];
        assert!(settings.flip(Toggle::WorkingShelf, &ready));
        assert!(!settings.can_reset(Toggle::WorkingShelf, &ready));
        assert!(!settings.reset(Toggle::WorkingShelf, &ready));
        for toggle in confirmations {
            assert!(!settings.can_reset(toggle, &ready));
            assert!(!settings.reset(toggle, &ready));
            assert!(settings.flip(toggle, &ready));
            assert!(settings.can_reset(toggle, &ready));
        }
        for (index, toggle) in confirmations.into_iter().enumerate() {
            assert!(settings.reset(toggle, &ready));
            assert!(!settings.can_reset(toggle, &ready));
            for (other, remaining) in confirmations.into_iter().zip(0..) {
                assert_eq!(settings.can_reset(other, &ready), remaining > index);
            }
        }
        assert!(!settings.value(Toggle::WorkingShelf));
    }

    #[test]
    fn reset_is_hidden_and_cannot_mutate_unavailable_settings() {
        let mut settings = DeviceSettings::default();
        let toggle = Toggle::ConfirmDelete;
        assert!(settings.flip(toggle, &Environment::Ready));
        for environment in [
            Environment::Reading,
            Environment::Unavailable("offline".into()),
        ] {
            assert!(!settings.can_reset(toggle, &environment));
            assert!(!settings.reset(toggle, &environment));
            assert!(!settings.value(toggle));
        }
    }

    #[test]
    fn only_unmodified_nonrepeating_activation_keys_toggle() {
        for key in ["space", "enter"] {
            assert!(activation_key(key, false, false));
            assert!(!activation_key(key, true, false));
            assert!(!activation_key(key, false, true));
        }
        assert!(!activation_key("tab", false, false));
        assert!(!activation_key("escape", false, false));
    }
}
