//! The chat layout: the sidebar beside the screen the app opened on.
//!
//! The original is apps/web/src/routes/_chat.tsx with
//! components/AppSidebarLayout.tsx around it: a fixed-width sidebar whose
//! header holds the thread search and the new-thread action, and a main area
//! the route fills. Only the shell lives here. What goes in the main area is
//! the screen's business, and screen files never edit this one.

use gpui::{
    AnyElement, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, Render, SharedString,
    Subscription, Window, div, prelude::*, px, rgba,
};

use crate::appearance::{self, Appearance, LAYOUT};

use super::{
    AppState, DEFAULT_SCREEN, SAMPLE_THREAD_SCREEN, Screen,
    live::{LiveMain, OpenSettingsRequested},
    registry::OpenScreen,
    screens,
    theme::{self, METRICS, Theme},
    widgets,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsPage {
    General,
    Appearance,
    Keybindings,
    SourceControl,
    Worktrees,
    Maintenance,
}

impl SettingsPage {
    fn from_id(id: &str) -> Option<Self> {
        [
            Self::General,
            Self::Appearance,
            Self::Keybindings,
            Self::SourceControl,
            Self::Worktrees,
            Self::Maintenance,
        ]
        .into_iter()
        .find(|page| page.screen_id() == id)
    }

    fn screen_id(self) -> &'static str {
        match self {
            Self::General => screens::settings_general::View::ID,
            Self::Appearance => screens::settings_appearance::View::ID,
            Self::Keybindings => screens::settings_keybindings::View::ID,
            Self::SourceControl => screens::settings_source_control::View::ID,
            Self::Worktrees => screens::settings_worktrees::View::ID,
            Self::Maintenance => screens::settings_maintenance::View::ID,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::General => "General Settings",
            Self::Appearance => "Appearance",
            Self::Keybindings => "Keybindings",
            Self::SourceControl => "Source control",
            Self::Worktrees => "Worktrees",
            Self::Maintenance => "Maintenance",
        }
    }

    fn button_id(self) -> &'static str {
        match self {
            Self::General => "sidebar-general-settings",
            Self::Appearance => "sidebar-appearance",
            Self::Keybindings => "sidebar-keybindings",
            Self::SourceControl => "sidebar-source-control",
            Self::Worktrees => "sidebar-worktrees",
            Self::Maintenance => "sidebar-maintenance",
        }
    }
}

/// The base route stays mounted while moving between settings pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Navigation {
    settings: Option<SettingsPage>,
    sample: bool,
}

impl Navigation {
    fn initial(id: &str, fixture_preview: bool) -> (&str, Self) {
        let settings = SettingsPage::from_id(id);
        let sample = fixture_preview && id == SAMPLE_THREAD_SCREEN;
        let primary = if settings.is_some() || sample {
            DEFAULT_SCREEN
        } else {
            id
        };
        (primary, Self { settings, sample })
    }

    fn toggle_settings(&mut self, page: SettingsPage) {
        self.settings = (self.settings != Some(page)).then_some(page);
    }

    fn toggle_sample(&mut self, sample_available: bool) {
        self.sample = sample_available && (!self.sample || self.settings.is_some());
        self.settings = None;
    }
}

pub(crate) struct Shell {
    app: AppState,
    navigation: Navigation,
    appearance_screen: Option<OpenScreen>,
    general_screen: Option<OpenScreen>,
    keybindings_screen: Option<OpenScreen>,
    source_control_screen: Option<OpenScreen>,
    worktrees_screen: Option<OpenScreen>,
    maintenance_screen: Option<OpenScreen>,
    sample_screen: Option<OpenScreen>,
    appearance_focus: FocusHandle,
    general_focus: FocusHandle,
    keybindings_focus: FocusHandle,
    source_control_focus: FocusHandle,
    worktrees_focus: FocusHandle,
    maintenance_focus: FocusHandle,
    sample_focus: FocusHandle,
    _appearance_observer: Subscription,
    live_main: Option<Entity<LiveMain>>,
    _live_observer: Option<Subscription>,
    screen: Option<OpenScreen>,
    unknown: Option<String>,
    /// Resolved once here so that no render reads the machine's font list.
    sans: Option<SharedString>,
}

impl Shell {
    /// Open the shell on one screen. An id no screen owns leaves a short
    /// notice in the main area, listing what the registry does hold.
    pub(crate) fn open(
        app: &AppState,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sans = theme::family(cx, theme::SANS_STACK);
        let (primary_id, navigation) = if app.live.is_some() {
            Navigation::initial(DEFAULT_SCREEN, false)
        } else {
            Navigation::initial(id, app.fixture_preview)
        };
        let mut live_observer = None;
        let live_main = app.live.as_ref().map(|store| {
            live_observer = Some(cx.observe(store, |_, _, cx| cx.notify()));
            cx.new(|cx| LiveMain::new(store.clone(), cx))
        });
        let screen = match &live_main {
            Some(main) => Some(OpenScreen {
                title: screens::home::View::TITLE,
                view: main.clone().into(),
            }),
            None => screens::open(primary_id, app, window, cx),
        };
        let unknown = screen.is_none().then(|| primary_id.to_owned());
        let sample_screen = if navigation.sample {
            screens::open(SAMPLE_THREAD_SCREEN, app, window, cx)
        } else {
            None
        };
        let mut appearance_screen = None;
        let mut general_screen = None;
        let mut keybindings_screen = None;
        let mut source_control_screen = None;
        let mut worktrees_screen = None;
        let mut maintenance_screen = None;
        if let Some(page) = navigation.settings {
            let entry = screens::open(page.screen_id(), app, window, cx);
            match page {
                SettingsPage::Appearance => appearance_screen = entry,
                SettingsPage::General => general_screen = entry,
                SettingsPage::Keybindings => keybindings_screen = entry,
                SettingsPage::SourceControl => source_control_screen = entry,
                SettingsPage::Worktrees => worktrees_screen = entry,
                SettingsPage::Maintenance => maintenance_screen = entry,
            }
        }
        let observer = cx.observe_window_appearance(window, |_, window, cx| {
            if appearance::selected(cx) == Appearance::System {
                theme::install(cx, Theme::of(Appearance::System, window.appearance()));
                window.refresh();
                cx.notify();
            }
        });
        let appearance_focus = cx.focus_handle();
        let general_focus = cx.focus_handle();
        let keybindings_focus = cx.focus_handle();
        let source_control_focus = cx.focus_handle();
        let worktrees_focus = cx.focus_handle();
        let maintenance_focus = cx.focus_handle();
        let sample_focus = cx.focus_handle();
        window.focus(match navigation.settings {
            Some(SettingsPage::General) => &general_focus,
            Some(SettingsPage::Appearance) => &appearance_focus,
            Some(SettingsPage::Keybindings) => &keybindings_focus,
            Some(SettingsPage::SourceControl) => &source_control_focus,
            Some(SettingsPage::Worktrees) => &worktrees_focus,
            Some(SettingsPage::Maintenance) => &maintenance_focus,
            None if navigation.sample => &sample_focus,
            None => &appearance_focus,
        });

        if let Some(main) = &live_main {
            cx.subscribe_in(
                main,
                window,
                |shell, _, event: &OpenSettingsRequested, window, cx| {
                    if let Some(page) = SettingsPage::from_id(&event.0)
                        && shell.navigation.settings != Some(page)
                    {
                        shell.toggle_settings(page, window, cx);
                    }
                },
            )
            .detach();
        }

        Self {
            app: app.clone(),
            screen,
            unknown,
            navigation,
            appearance_screen,
            general_screen,
            keybindings_screen,
            source_control_screen,
            worktrees_screen,
            maintenance_screen,
            sample_screen,
            appearance_focus,
            general_focus,
            keybindings_focus,
            source_control_focus,
            worktrees_focus,
            maintenance_focus,
            sample_focus,
            _appearance_observer: observer,
            live_main,
            _live_observer: live_observer,
            sans,
        }
    }

    fn base(&self) -> Option<&OpenScreen> {
        if self.navigation.sample {
            self.sample_screen.as_ref()
        } else {
            self.screen.as_ref()
        }
    }

    fn current(&self) -> Option<&OpenScreen> {
        match self.navigation.settings {
            Some(SettingsPage::Appearance) => self.appearance_screen.as_ref(),
            Some(SettingsPage::General) => self.general_screen.as_ref(),
            Some(SettingsPage::Keybindings) => self.keybindings_screen.as_ref(),
            Some(SettingsPage::SourceControl) => self.source_control_screen.as_ref(),
            Some(SettingsPage::Worktrees) => self.worktrees_screen.as_ref(),
            Some(SettingsPage::Maintenance) => self.maintenance_screen.as_ref(),
            None => self.base(),
        }
    }

    fn settings_focus(&self, page: SettingsPage) -> &FocusHandle {
        match page {
            SettingsPage::Appearance => &self.appearance_focus,
            SettingsPage::General => &self.general_focus,
            SettingsPage::Keybindings => &self.keybindings_focus,
            SettingsPage::SourceControl => &self.source_control_focus,
            SettingsPage::Worktrees => &self.worktrees_focus,
            SettingsPage::Maintenance => &self.maintenance_focus,
        }
    }

    fn toggle_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.app.fixture_preview {
            return;
        }
        if self.sample_screen.is_none() {
            self.sample_screen = screens::open(SAMPLE_THREAD_SCREEN, &self.app, window, cx);
        }
        self.navigation.toggle_sample(self.sample_screen.is_some());
        window.focus(&self.sample_focus);
        cx.notify();
    }

    fn toggle_settings(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        let opening = self.navigation.settings != Some(page);
        if let Some(store) = &self.app.live {
            self.app.client = store.read(cx).client();
        }
        let reconnect = opening && self.app.live.is_some();
        let entry = match page {
            SettingsPage::Appearance => &mut self.appearance_screen,
            SettingsPage::General => &mut self.general_screen,
            SettingsPage::Keybindings => &mut self.keybindings_screen,
            SettingsPage::SourceControl => &mut self.source_control_screen,
            SettingsPage::Worktrees => &mut self.worktrees_screen,
            SettingsPage::Maintenance => &mut self.maintenance_screen,
        };
        if entry.is_none() || reconnect {
            *entry = screens::open(page.screen_id(), &self.app, window, cx);
        }
        if entry.is_some() {
            self.navigation.toggle_settings(page);
        }
        window.focus(self.settings_focus(page));
        cx.notify();
    }

    fn settings_button(
        &self,
        page: SettingsPage,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.settings_focus(page);
        let label = if self.navigation.settings == Some(page) {
            match self.base().map(|screen| screen.title) {
                Some(screens::home::View::TITLE) => "Back to chat".to_owned(),
                Some(title) => format!("Back to {title}"),
                None => "Back".to_owned(),
            }
        } else {
            page.label().to_owned()
        };
        div()
            .id(page.button_id())
            .track_focus(focus)
            .tab_stop(true)
            .flex()
            .items_center()
            .h(px(32.))
            .px_2()
            .rounded(px(METRICS.radius_md))
            .border_1()
            .border_color(rgba(if focus.is_focused(window) {
                theme.ring
            } else {
                0
            }))
            .text_size(px(METRICS.text_sm))
            .hover(|style| style.bg(rgba(theme.accent)))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |shell, _, window, cx| {
                shell.toggle_settings(page, window, cx);
            }))
            .on_key_down(cx.listener(move |shell, event: &KeyDownEvent, window, cx| {
                if key_intent(event) == Some(KeyIntent::Activate) {
                    shell.toggle_settings(page, window, cx);
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }

    fn open_thread(&mut self, id: String, cx: &mut Context<Self>) {
        self.navigation.settings = None;
        if let Some(store) = &self.app.live {
            store.update(cx, |store, cx| store.select_thread(id, cx));
        }
        cx.notify();
    }

    fn new_thread_in(&mut self, project_id: Option<String>, cx: &mut Context<Self>) {
        self.navigation.settings = None;
        if let (Some(main), Some(project_id)) = (&self.live_main, project_id) {
            main.update(cx, |main, cx| main.start_thread_in(project_id, cx));
        }
        cx.notify();
    }

    /// The sidebar's projects and their threads, from the live shell stream.
    fn live_threads(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(store) = &self.app.live else {
            return div().into_any_element();
        };
        let (groups, selected) = {
            let store = store.read(cx);
            let groups: Vec<_> = store
                .shell
                .sidebar()
                .into_iter()
                .map(|group| {
                    let threads: Vec<_> = group
                        .threads
                        .iter()
                        .map(|thread| {
                            (
                                thread.id.clone(),
                                thread.title.clone(),
                                thread.is_pinned(),
                                thread.is_running(),
                            )
                        })
                        .collect();
                    (
                        group.project.id.clone(),
                        group.project.title.clone(),
                        threads,
                    )
                })
                .collect();
            (groups, store.selected.clone())
        };
        let empty = groups.is_empty();
        let list = div()
            .id("live-sidebar")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .children(groups.into_iter().map(|(project_id, title, threads)| {
                let new_id = project_id.clone();
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px(px(LAYOUT.sidebar_row_inset))
                            .h(px(28.))
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.sidebar_muted_foreground))
                            .child(div().flex_1().min_w_0().overflow_hidden().child(title))
                            .child(
                                div()
                                    .id(SharedString::from(format!("new-thread-{project_id}")))
                                    .cursor_pointer()
                                    .px_1()
                                    .hover(|style| style.text_color(rgba(theme.sidebar_foreground)))
                                    .child("+")
                                    .on_click(cx.listener(move |shell, _, _, cx| {
                                        shell.new_thread_in(Some(new_id.clone()), cx);
                                    })),
                            ),
                    )
                    .children(threads.into_iter().map(|(id, title, pinned, running)| {
                        let open = id.clone();
                        let active = selected.as_deref() == Some(id.as_str())
                            && self.navigation.settings.is_none();
                        div()
                            .id(SharedString::from(format!("thread-{id}")))
                            .flex()
                            .items_center()
                            .gap_1()
                            .px(px(LAYOUT.sidebar_row_inset))
                            .h(px(32.))
                            .rounded(px(METRICS.radius_md))
                            .text_size(px(METRICS.text_sm))
                            .cursor_pointer()
                            .when(active, |row| row.bg(rgba(theme.sidebar_row_selected)))
                            .hover(|style| style.bg(rgba(theme.sidebar_row_hover)))
                            .child(div().flex_1().min_w_0().overflow_hidden().child(title))
                            .when(pinned, |row| row.child(div().text_xs().child("★")))
                            .when(running, |row| row.child(div().text_xs().child("●")))
                            .on_click(cx.listener(move |shell, _, _, cx| {
                                shell.open_thread(open.clone(), cx);
                            }))
                    }))
            }));
        if empty {
            list.child(
                div()
                    .px(px(LAYOUT.sidebar_row_inset))
                    .py_2()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.sidebar_muted_foreground))
                    .child("No projects yet"),
            )
            .into_any_element()
        } else {
            list.into_any_element()
        }
    }

    fn sidebar(&self, theme: Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let icon_button = |glyph: &str| {
            div()
                .flex()
                .size(px(32.))
                .items_center()
                .justify_center()
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.sidebar_icon))
                .child(glyph.to_owned())
        };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(LAYOUT.sidebar_default))
            .h_full()
            .bg(rgba(theme.sidebar))
            .border_r_1()
            .border_color(rgba(theme.sidebar_border))
            .text_color(rgba(theme.sidebar_foreground))
            .child(
                // sidebar/SidebarThreadHeader.tsx: the search field, the project
                // scope button and the new-thread button on one row.
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p(px(LAYOUT.sidebar_inset))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .h(px(32.))
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded(px(METRICS.radius_md))
                            .text_size(px(METRICS.text_sm))
                            .text_color(rgba(theme.sidebar_muted_foreground))
                            .child(div().text_color(rgba(theme.sidebar_icon)).child("⌕"))
                            .child("Search"),
                    )
                    .child(icon_button("❑"))
                    .child(icon_button("✎")),
            )
            .child(
                // Sidebar.tsx's thread list. The threads themselves are a screen
                // of their own; the shell only keeps their place.
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .px(px(LAYOUT.sidebar_inset))
                    .child(if self.app.live.is_some() {
                        self.live_threads(theme, cx)
                    } else if self.app.fixture_preview {
                        div()
                            .id("sidebar-sample-thread")
                            .track_focus(&self.sample_focus)
                            .tab_stop(true)
                            .rounded(px(METRICS.radius_md))
                            .border_1()
                            .border_color(rgba(if self.sample_focus.is_focused(window) {
                                theme.ring
                            } else {
                                0
                            }))
                            .px(px(LAYOUT.sidebar_row_inset))
                            .py_2()
                            .text_size(px(METRICS.text_sm))
                            .hover(|style| style.bg(rgba(theme.accent)))
                            .cursor_pointer()
                            .child(
                                if self.navigation.sample && self.navigation.settings.is_none() {
                                    "Back from sample"
                                } else {
                                    "Open sample thread"
                                },
                            )
                            .on_click(cx.listener(|shell, _, window, cx| {
                                shell.toggle_sample(window, cx);
                            }))
                            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                                if key_intent(event) == Some(KeyIntent::Activate) {
                                    shell.toggle_sample(window, cx);
                                    cx.stop_propagation();
                                }
                            }))
                            .into_any_element()
                    } else {
                        div()
                            .px(px(LAYOUT.sidebar_row_inset))
                            .py_2()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.sidebar_muted_foreground))
                            .child("No threads yet")
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .p(px(LAYOUT.sidebar_inset))
                    .border_t_1()
                    .border_color(rgba(theme.sidebar_border))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(self.settings_button(SettingsPage::General, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Appearance, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Keybindings, theme, window, cx))
                    .child(self.settings_button(SettingsPage::SourceControl, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Worktrees, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Maintenance, theme, window, cx)),
            )
    }

    fn topbar(&self, theme: Theme) -> impl IntoElement {
        let title = self.current().map_or("T3 Code", |screen| screen.title);
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .h(px(LAYOUT.topbar_height))
            .px(px(LAYOUT.header_gutter))
            .border_b_1()
            .border_color(rgba(theme.border))
            .text_size(px(METRICS.text_sm))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgba(theme.foreground))
            .child(title.to_owned())
    }

    fn body(&self, theme: Theme) -> AnyElement {
        match self.current() {
            Some(screen) => screen.view.clone().into_any_element(),
            None => widgets::empty_hero(
                theme,
                &format!(
                    "No screen is registered as {}",
                    self.unknown.as_deref().unwrap_or("")
                ),
                &format!("The registry holds {}.", screens::ids().join(", ")),
                Vec::new(),
            )
            .into_any_element(),
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div()
            .id("app-shell")
            .flex()
            .size_full()
            .min_h_0()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .when_some(self.sans.clone(), |shell, sans| shell.font_family(sans))
            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                if let Some(main) = shell.live_main.clone()
                    && main.update(cx, |main, cx| main.handle_key(event, window, cx))
                {
                    cx.stop_propagation();
                    return;
                }
                match key_intent(event) {
                    Some(KeyIntent::Next) => window.focus_next(),
                    Some(KeyIntent::Previous) => window.focus_prev(),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(self.sidebar(theme, window, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(self.topbar(theme))
                    .child(self.body(theme)),
            )
    }
}

#[derive(Debug, PartialEq, Eq)]
enum KeyIntent {
    Activate,
    Next,
    Previous,
}

fn key_intent(event: &KeyDownEvent) -> Option<KeyIntent> {
    let key = &event.keystroke;
    if event.is_held {
        return None;
    }
    match (
        key.key.as_str(),
        key.modifiers.number_of_modifiers(),
        key.modifiers.shift,
    ) {
        ("space" | "enter", 0, false) => Some(KeyIntent::Activate),
        ("tab", 0, false) => Some(KeyIntent::Next),
        ("tab", 1, true) => Some(KeyIntent::Previous),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_switching_preserves_the_primary_route() {
        let (primary, mut nav) = Navigation::initial("settings-providers", false);
        assert_eq!(primary, "settings-providers");
        assert_eq!(nav.settings, None);
        nav.toggle_settings(SettingsPage::General);
        assert_eq!(nav.settings, Some(SettingsPage::General));
        nav.toggle_settings(SettingsPage::Appearance);
        assert_eq!(nav.settings, Some(SettingsPage::Appearance));
        nav.toggle_settings(SettingsPage::Appearance);
        assert_eq!(nav.settings, None);
        assert!(!nav.sample);
    }

    #[test]
    fn direct_settings_launch_uses_home_but_fixture_sample_can_return() {
        for page in [
            SettingsPage::General,
            SettingsPage::Appearance,
            SettingsPage::SourceControl,
            SettingsPage::Worktrees,
            SettingsPage::Maintenance,
        ] {
            let (primary, mut nav) = Navigation::initial(page.screen_id(), false);
            assert_eq!(primary, DEFAULT_SCREEN);
            assert_eq!(nav.settings, Some(page));
            nav.toggle_settings(page);
            assert_eq!(nav.settings, None);

            let (primary, mut nav) = Navigation::initial(SAMPLE_THREAD_SCREEN, true);
            assert_eq!(primary, DEFAULT_SCREEN);
            assert!(nav.sample);
            nav.toggle_settings(page);
            nav.toggle_settings(page);
            assert!(nav.sample);
            nav.toggle_settings(page);
            nav.toggle_sample(true);
            assert_eq!(nav.settings, None);
            assert!(nav.sample);
            nav.toggle_sample(true);
            assert!(!nav.sample);
        }
        assert!(!Navigation::initial(SAMPLE_THREAD_SCREEN, false).1.sample);
    }

    #[test]
    fn keyboard_navigation_preserves_modified_shortcuts() {
        for (input, expected) in [
            ("enter", Some(KeyIntent::Activate)),
            ("space", Some(KeyIntent::Activate)),
            ("tab", Some(KeyIntent::Next)),
            ("shift-tab", Some(KeyIntent::Previous)),
            ("ctrl-tab", None),
            ("cmd-enter", None),
            ("shift-space", None),
        ] {
            let mut event = KeyDownEvent {
                keystroke: gpui::Keystroke::parse(input).unwrap(),
                is_held: false,
            };
            assert_eq!(key_intent(&event), expected, "{input}");
            event.is_held = true;
            assert_eq!(key_intent(&event), None);
        }
    }
}
