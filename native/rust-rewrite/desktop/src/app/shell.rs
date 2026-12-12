//! The chat layout: the sidebar beside the screen the app opened on.
//!
//! The original is apps/web/src/routes/_chat.tsx with
//! components/AppSidebarLayout.tsx around it: a fixed-width sidebar whose
//! header holds the thread search and the new-thread action, and a main area
//! the route fills. Only the shell lives here. What goes in the main area is
//! the screen's business, and screen files never edit this one.

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Entity, FocusHandle, FontWeight, KeyDownEvent, Render, SharedString,
    Subscription, Window, div, prelude::*, px, rgba,
};

use crate::composer::{Composer, MenuKey};
use crate::appearance::{self, Appearance, LAYOUT};

use super::{
    icons::{Icon, icon},
    AppState, DEFAULT_SCREEN, SAMPLE_THREAD_SCREEN, Screen,
    live::{AddProjectRequested, LiveMain, OpenSettingsRequested, ToggleSidebar},
    sidebar_list::{self, SidebarList},
    registry::OpenScreen,
    screens,
    theme::{self, METRICS, Theme},
    widgets,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsPage {
    General,
    Appearance,
    Keybindings,
    SourceControl,
    Worktrees,
    Maintenance,
    Providers,
    Connections,
    More(&'static str),
    Work,
}

impl SettingsPage {
    fn matching(query: &str) -> Vec<Self> {
        let query = query.to_lowercase();
        [
            (Self::General, "notifications confirmation sidebar project grouping"),
            (Self::Appearance, "theme fonts contrast glass width math animations"),
            (Self::More("chat"), "conversation"),
            (Self::More("diffs"), "changes"),
            (Self::Keybindings, "keyboard shortcuts"),
            (Self::More("voice"), "dictation microphone"),
            (Self::More("snap-shot"), "window capture screenshot"),
            (Self::Providers, "agents models"),
            (Self::More("threads"), "conversation"),
            (Self::More("browser"), "web"),
            (Self::More("devices"), "emulators simulators"),
            (Self::More("scheduled-tasks"), "schedule"),
            (Self::More("projects"), "repositories"),
            (Self::SourceControl, "git branch"),
            (Self::Worktrees, "git checkout"),
            (Self::Connections, "connections servers"),
            (Self::More("access"), "authorized clients pairing links"),
            (Self::More("secrets"), "password"),
            (Self::Maintenance, "cleanup"),
            (Self::More("labs"), "experimental"),
            (Self::More("about"), "version"),
            (Self::More("archived"), "archived threads"),
            (Self::More("tools"), "mcp"),
            (Self::More("maintenance"), "storage"),
            (Self::More("diagnostics"), "trace"),
            (Self::Work, "scheduled tasks"),
        ].into_iter().filter_map(|(page, terms)| {
            let text = format!("{} {terms}", page.label().to_lowercase());
            query.split_whitespace().all(|word| text.contains(word)).then_some(page)
        }).collect()
    }

    fn from_id(id: &str) -> Option<Self> {
        [
            Self::General,
            Self::Appearance,
            Self::Keybindings,
            Self::SourceControl,
            Self::Worktrees,
            Self::Maintenance,
            Self::Providers,
            Self::Connections,
            Self::More("threads"),
            Self::Work,
        ]
        .into_iter()
        .find(|page| page.screen_id() == id)
        .or_else(|| screens::settings_more::ROUTES.iter()
            .find(|entry| entry.0 == id).map(|entry| Self::More(entry.1)))
    }

    fn activate(self, entry: &mut Option<OpenScreen>, cx: &mut Context<Shell>) {
        if let Self::More(route) = self
            && let Some(screen) = entry.as_mut()
            && let Ok(view) = screen.view.clone().downcast::<screens::settings_more::View>()
        {
            screen.title = self.label();
            view.update(cx, |view, cx| view.go(route, cx));
        }
    }

    fn screen_id(self) -> &'static str {
        match self {
            Self::General => screens::settings_general::View::ID,
            Self::Appearance => screens::settings_appearance::View::ID,
            Self::Keybindings => screens::settings_keybindings::View::ID,
            Self::SourceControl => screens::settings_source_control::View::ID,
            Self::Worktrees => screens::settings_worktrees::View::ID,
            Self::Maintenance => screens::settings_maintenance::View::ID,
            Self::Providers => screens::settings_providers::View::ID,
            Self::Connections => screens::settings_connections::View::ID,
            Self::More(_) => screens::settings_more::View::ID,
            Self::Work => screens::work::View::ID,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Keybindings => "Keybindings",
            Self::SourceControl => "Source control & issues",
            Self::Worktrees => "Worktrees",
            Self::Maintenance => "Maintenance",
            Self::Providers => "Providers",
            Self::Connections => "Environments",
            Self::More("diffs") => "Diffs & pull requests",
            Self::More("archived") => "Archive",
            Self::More("maintenance") => "Storage cleanup",
            Self::More(route) => screens::settings_more::NAV.iter()
                .find(|(id, _)| *id == route).map_or("Settings", |(_, title)| *title),
            Self::Work => "Work",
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
            Self::Providers => "sidebar-providers",
            Self::Connections => "sidebar-connections",
            Self::More(route) => route,
            Self::Work => "sidebar-work",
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
    providers_screen: Option<OpenScreen>,
    connections_screen: Option<OpenScreen>,
    more_screen: Option<OpenScreen>,
    work_screen: Option<OpenScreen>,
    sample_screen: Option<OpenScreen>,
    appearance_focus: FocusHandle,
    general_focus: FocusHandle,
    keybindings_focus: FocusHandle,
    source_control_focus: FocusHandle,
    worktrees_focus: FocusHandle,
    maintenance_focus: FocusHandle,
    providers_focus: FocusHandle,
    connections_focus: FocusHandle,
    more_focus: std::collections::HashMap<&'static str, FocusHandle>,
    work_focus: FocusHandle,
    settings_search: Entity<Composer>,
    closing_settings: Option<std::time::Instant>,
    confirm_restore: bool,
    restore_error: Option<String>,
    search_index: usize,
    search_expanded: bool,
    settings_scroll: gpui::ScrollHandle,
    sample_focus: FocusHandle,
    _appearance_observer: Subscription,
    live_main: Option<Entity<LiveMain>>,
    sidebar_hidden: bool,
    sidebar_list: Option<Entity<SidebarList>>,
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
        let mut providers_screen = None;
        let mut connections_screen = None;
        let mut more_screen = None;
        let mut work_screen = None;
        if let Some(page) = navigation.settings {
            let mut entry = screens::open(page.screen_id(), app, window, cx);
            page.activate(&mut entry, cx);
            match page {
                SettingsPage::Appearance => appearance_screen = entry,
                SettingsPage::General => general_screen = entry,
                SettingsPage::Keybindings => keybindings_screen = entry,
                SettingsPage::SourceControl => source_control_screen = entry,
                SettingsPage::Worktrees => worktrees_screen = entry,
                SettingsPage::Maintenance => maintenance_screen = entry,
                SettingsPage::Providers => providers_screen = entry,
                SettingsPage::Connections => connections_screen = entry,
                SettingsPage::More(_) => more_screen = entry,
                SettingsPage::Work => work_screen = entry,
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
        let providers_focus = cx.focus_handle();
        let connections_focus = cx.focus_handle();
        let more_focus: std::collections::HashMap<_, _> = screens::settings_more::NAV.iter()
            .map(|(route, _)| (*route, cx.focus_handle())).collect();
        let work_focus = cx.focus_handle();
        let sample_focus = cx.focus_handle();
        window.focus(match navigation.settings {
            Some(SettingsPage::General) => &general_focus,
            Some(SettingsPage::Appearance) => &appearance_focus,
            Some(SettingsPage::Keybindings) => &keybindings_focus,
            Some(SettingsPage::SourceControl) => &source_control_focus,
            Some(SettingsPage::Worktrees) => &worktrees_focus,
            Some(SettingsPage::Maintenance) => &maintenance_focus,
            Some(SettingsPage::Providers) => &providers_focus,
            Some(SettingsPage::Connections) => &connections_focus,
            Some(SettingsPage::More(route)) => &more_focus[route],
            Some(SettingsPage::Work) => &work_focus,
            None if navigation.sample => &sample_focus,
            None => &appearance_focus,
        });

        let sidebar_list = app.live.as_ref().map(|store| {
            let list = cx.new(|cx| SidebarList::new(store.clone(), cx));
            cx.subscribe(&list, |shell, _, event: &sidebar_list::Open, cx| {
                shell.open_thread(event.0.clone(), cx);
            })
            .detach();
            cx.subscribe_in(&list, window, |shell, _, event: &sidebar_list::NewThread, window, cx| {
                shell.new_thread_in(Some(event.0.clone()), cx);
                if let Some(main) = &shell.live_main { main.read(cx).focus_chat(window, cx); }
            })
            .detach();
            list
        });

        if let Some(main) = &live_main {
            cx.subscribe(main, |shell, _, _: &ToggleSidebar, cx| {
                shell.sidebar_hidden = !shell.sidebar_hidden;
                cx.notify();
            }).detach();
            cx.subscribe_in(main, window, |shell, _, _: &AddProjectRequested, window, cx| {
                shell.sidebar_hidden = false;
                cx.notify();
                if let Some(list) = &shell.sidebar_list {
                    list.update(cx, |list, cx| list.open_folder_form(window, cx));
                }
            }).detach();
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

        let settings_search = cx.new(|cx| {
            let mut field = Composer::search("Search", cx);
            field.set_menu_keys(true);
            field
        });
        cx.observe(&settings_search, |shell, _, cx| {
            shell.search_index = 0;
            shell.settings_scroll.scroll_to_item(0);
            cx.notify();
        }).detach();
        cx.subscribe_in(&settings_search, window, |shell, field, key: &MenuKey, window, cx| {
            let matches = SettingsPage::matching(field.read(cx).draft());
            let count = matches.len();
            let filtering = !field.read(cx).draft().is_empty();
            match key {
                MenuKey::Dismiss => {
                    shell.search_expanded = false;
                    field.update(cx, |input, cx| input.set_draft("", cx));
                    if let Some(page) = shell.navigation.settings {
                        window.focus(shell.settings_focus(page));
                    }
                }
                _ if count == 0 || !filtering => return,
                MenuKey::Next => shell.search_index = (shell.search_index + 1) % count,
                MenuKey::Previous => shell.search_index = (shell.search_index + count - 1) % count,
                MenuKey::Accept => shell.select_setting(matches[shell.search_index % count], window, cx),
            }
            shell.settings_scroll.scroll_to_item(shell.search_index);
            cx.notify();
        }).detach();
        Self {
            settings_search,
            closing_settings: None,
            confirm_restore: false,
            restore_error: None,
            search_index: 0,
            search_expanded: false,
            settings_scroll: gpui::ScrollHandle::new(),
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
            providers_screen,
            connections_screen,
            more_screen,
            work_screen,
            sample_screen,
            appearance_focus,
            general_focus,
            keybindings_focus,
            source_control_focus,
            worktrees_focus,
            maintenance_focus,
            providers_focus,
            connections_focus,
            more_focus,
            work_focus,
            sample_focus,
            _appearance_observer: observer,
            live_main,
            sidebar_hidden: false,
            sidebar_list,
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
            Some(SettingsPage::Providers) => self.providers_screen.as_ref(),
            Some(SettingsPage::Connections) => self.connections_screen.as_ref(),
            Some(SettingsPage::More(_)) => self.more_screen.as_ref(),
            Some(SettingsPage::Work) => self.work_screen.as_ref(),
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
            SettingsPage::Providers => &self.providers_focus,
            SettingsPage::Connections => &self.connections_focus,
            SettingsPage::More(route) => &self.more_focus[route],
            SettingsPage::Work => &self.work_focus,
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

    pub(crate) fn show_settings(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.navigation.settings != Some(page) {
            self.toggle_settings(page, window, cx);
        }
    }

    fn toggle_settings(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.closing_settings = None;
        if self.navigation.settings == Some(page) {
            self.close_settings(window,cx);
            return;
        }
        self.confirm_restore = false;
        self.restore_error = None;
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
            SettingsPage::Providers => &mut self.providers_screen,
            SettingsPage::Connections => &mut self.connections_screen,
            SettingsPage::More(_) => &mut self.more_screen,
            SettingsPage::Work => &mut self.work_screen,
        };
        if entry.is_none() || reconnect {
            *entry = screens::open(page.screen_id(), &self.app, window, cx);
        }
        page.activate(entry, cx);
        if entry.is_some() {
            self.navigation.toggle_settings(page);
        }
        window.focus(self.settings_focus(page));
        cx.notify();
    }

    fn select_setting(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expanded = false;
        self.settings_search.update(cx, |input, cx| input.set_draft("", cx));
        if self.navigation.settings == Some(page) {
            window.focus(self.settings_focus(page));
            cx.notify();
        } else {
            self.toggle_settings(page, window, cx);
        }
    }

    fn settings_button(
        &self,
        page: SettingsPage,
        theme: Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.settings_focus(page);
        let label = page.label().to_owned();
        let field = self.settings_search.read(cx);
        let selected = if field.is_focused(window) && !field.draft().is_empty() {
            SettingsPage::matching(field.draft()).get(self.search_index) == Some(&page)
        } else {
            self.navigation.settings == Some(page)
        };
        div()
            .id(page.button_id())
            .when(f32::from(window.viewport_size().width) < 768. && !self.search_expanded, |el|
                el.tooltip(move |_, cx| cx.new(|_| super::widgets::Hint(page.label())).into()))
            .track_focus(focus)
            .tab_stop(true)
            .flex()
            .items_center()
            .flex_shrink_0().h(px(32.))
            .px(px(9.))
            .rounded(px(METRICS.radius_md))
            .border_1()
            .border_color(rgba(if !selected && focus.is_focused(window) {
                theme.ring
            } else {
                0
            }))
            .text_size(px(METRICS.text_sm))
            .hover(|style| style.bg(rgba(theme.accent)))
            .cursor_pointer()
            .when(selected, |el| el.bg(rgba(if theme.background >> 24 < 128 { 0xffffff08 } else { theme.sidebar_row_selected })).text_color(rgba(theme.foreground)))
            .gap_2()
            .child(icon(match page {
                SettingsPage::General => Icon::Settings2,
                SettingsPage::Appearance => Icon::Palette,
                SettingsPage::Keybindings => Icon::Keyboard,
                SettingsPage::SourceControl => Icon::GitBranch,
                SettingsPage::Worktrees => Icon::FolderTree,
                SettingsPage::Maintenance => Icon::Wrench,
                SettingsPage::Providers => Icon::Bot,
                SettingsPage::Connections => Icon::Server,
                SettingsPage::More("snap-shot") => Icon::ScanLine,
                SettingsPage::More("devices") => Icon::Smartphone,
                SettingsPage::More("access") => Icon::ShieldCheck,
                SettingsPage::More("chat") => Icon::MessageSquareText,
                SettingsPage::More("diffs") => Icon::FileDiff,
                SettingsPage::More("voice") => Icon::Mic,
                SettingsPage::More("threads") => Icon::MessagesSquare,
                SettingsPage::More("browser") => Icon::Globe,
                SettingsPage::More("scheduled-tasks") => Icon::CalendarClock,
                SettingsPage::More("projects") => Icon::PanelsTopLeft,
                SettingsPage::More("secrets") => Icon::KeyRound,
                SettingsPage::More("labs") => Icon::FlaskConical,
                SettingsPage::More("about") => Icon::Info,
                SettingsPage::More("archived") => Icon::Archive,
                SettingsPage::More(_) => Icon::Wrench,
                SettingsPage::Work => Icon::CalendarClock,
            }, 16., if selected { theme.foreground } else { theme.sidebar_icon }))
            .when(f32::from(window.viewport_size().width) >= 768. || self.search_expanded, |button| button.child(label))
            .on_click(cx.listener(move |shell, _, window, cx| {
                shell.select_setting(page, window, cx);
            }))
            .on_key_down(cx.listener(move |shell, event: &KeyDownEvent, window, cx| {
                if key_intent(event) == Some(KeyIntent::Activate) {
                    shell.select_setting(page, window, cx);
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
    fn live_threads(&self) -> AnyElement {
        match &self.sidebar_list {
            Some(list) => list.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn expand_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expanded = true;
        self.settings_search.read(cx).focus(window);
        cx.notify();
    }

    fn settings_sidebar(&self, theme: Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
            let compact = f32::from(window.viewport_size().width) < 768. && !self.search_expanded;
            let query = self.settings_search.read(cx).draft();
            let pages = SettingsPage::matching(query);
            let searching = !query.is_empty();
            div().id("settings-navigation").flex().flex_col().flex_shrink_0()
                .w(px(if compact { 56. } else { 240. })).h_full().overflow_hidden()
                .bg(rgba(if theme.background >> 24 < 128 { theme.surface_raised } else { theme.sidebar })).border_r_1().border_color(rgba(theme.border))
                .text_color(rgba((theme.sidebar_muted_foreground & 0xffffff00) | 0xcc)).p_2().gap_1()
                .child(div().id("settings-search-row").flex().items_center().gap_2().px_2().mb_1().flex_shrink_0()
                    .rounded(px(METRICS.radius_md)).hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                    .when(!searching && self.settings_search.read(cx).is_focused(window), |s| s.bg(rgba(theme.sidebar_row_hover)))
                    .child(icon(Icon::Search, 16., theme.sidebar_icon))
                    .when(compact, |row| row.h(px(32.)).cursor_pointer()
                        .on_click(cx.listener(|shell, _, window, cx| shell.expand_search(window, cx))))
                    .when(!compact, |row| row.child(div().flex_1().min_w_0().child(self.settings_search.clone())))
                    .when(!searching && !compact, |row| row.child(div().px_1().rounded_sm()
                        .text_xs().bg(rgba(theme.accent)).child("/")))
                    .when(searching, |row| row.child(div().id("clear-settings-search")
                        .cursor_pointer().p_1().rounded_md().hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                        .child(icon(Icon::X, 12., theme.sidebar_icon))
                        .on_click(cx.listener(|shell, _, window, cx| {
                            shell.settings_search.update(cx, |input, cx| {
                                input.set_draft("", cx);
                                input.focus(window);
                            });
                        })))))
                .child(div().id("settings-results").flex().flex_col().gap_1().flex_1().min_h_0()
                .overflow_y_scroll().track_scroll(&self.settings_scroll)
                .when(pages.is_empty(), |nav| nav.child(div().py_6().text_center().text_xs()
                    .text_color(rgba(theme.muted_foreground)).child("No settings found")))
                .children(pages.into_iter().flat_map(|page| {
                    let heading = match page {
                        SettingsPage::Providers => Some("Agents"),
                        SettingsPage::More("projects") => Some("Code"),
                        SettingsPage::Connections => Some("Connections"),
                        _ => None,
                    };
                    let header = heading.filter(|_| !searching && !compact).map(|name| div().flex_shrink_0()
                        .mt_3().h(px(16.)).line_height(px(16.)).px_2().text_xs().font_weight(FontWeight::MEDIUM)
                        .text_color(rgba((theme.sidebar_muted_foreground & 0xffffff00) | 0xcc)).child(name).into_any_element());
                    header.into_iter().chain(std::iter::once(self.settings_button(page, theme, window, cx)))
                })))
                .into_any_element()
    }

    fn sidebar(&self, theme: Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live_main.is_some();
        let dark = theme.background >> 24 < 128;
        // Approximate the 3.5% grain layer in index.css with its mean tint.
        let surface = rgba(theme.sidebar).blend(rgba(0x80808008));
        let artwork = cfg!(debug_assertions) && live;
        let ink = if artwork { 0xffffffff } else { theme.sidebar_foreground };
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w(px(LAYOUT.sidebar_default))
            .h_full()
            .bg(surface)
            .border_r_1()
            .border_color(rgba(theme.sidebar_border))
            .text_color(rgba(theme.sidebar_foreground))
            .when_some(self.app.live.clone(), |col, store| {
                col.child(div().relative().flex().flex_shrink_0().items_center()
                    .h(px(LAYOUT.topbar_height)).pl(px(52.)).gap_1()
                    .when(artwork, |row| row
                        .bg(gpui::linear_gradient(90.,
                            gpui::linear_color_stop(rgba(if dark { 0x122373ff } else { 0x143bd1ff }), 0.12),
                            gpui::linear_color_stop(rgba(if dark { 0x528ed7ff } else { 0x72c4feff }), 0.88)))
                        .child(div().absolute().inset_0().bg(gpui::linear_gradient(180.,
                            gpui::linear_color_stop(rgba(theme.sidebar & 0xffffff00), 0.38),
                            gpui::linear_color_stop(surface, 1.)))))
                    .child(div().text_sm().font_weight(FontWeight::BOLD).text_color(rgba(ink)).child("T3"))
                    .child(div().text_sm().text_color(rgba(ink)).opacity(0.75).child("Code"))
                    .children([false, true].into_iter().map(|forward| {
                        let enabled = store.read(cx).can_navigate(forward);
                        let store = store.clone();
                        div().id(if forward { "sidebar-forward" } else { "sidebar-back" })
                            .flex().items_center().justify_center().size(px(28.)).rounded_md()
                            .when(!enabled, |button| button.opacity(0.45))
                            .when(enabled, |button| button.cursor_pointer().tab_stop(true)
                                .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    store.update(cx, |store, cx| store.navigate(forward, cx));
                                })))
                            .child(icon(if forward { Icon::ArrowRight } else { Icon::ArrowLeft }, 14., ink))
                    })))
            })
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
                            .id("sidebar-search")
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
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme.sidebar_row_hover)))
                            .child(icon(Icon::Search, 15., theme.sidebar_icon))
                            .child("Search")
                            .on_click(cx.listener(|shell, _, window, cx| {
                                if let Some(main) = shell.live_main.clone() {
                                    main.update(cx, |main, cx| main.open_palette(window, cx));
                                }
                            })),
                    )
                    .when(live, |row| row.child(
                        div().id("project-scope").size(px(28.)).flex().items_center().justify_center()
                            .rounded(px(METRICS.radius_md)).cursor_pointer()
                            .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                            .tooltip(|_, cx| cx.new(|_| super::widgets::Hint("Projects")).into())
                            .child(icon(Icon::Folder, 16., theme.sidebar_icon))
                            .when(self.sidebar_list.as_ref().is_some_and(|list| list.read(cx).scoped_project().is_some()), |b|
                                b.relative().child(div().absolute().top_0().right_0().size(px(6.)).rounded_full().bg(rgba(theme.primary))))
                            .on_click(cx.listener(|shell, _, _, cx| {
                                if let Some(list) = &shell.sidebar_list {
                                    list.update(cx, |list,cx| list.toggle_projects(cx));
                                }
                            }))
                    ).child(
                        div().id("sidebar-new-thread").size(px(28.)).flex().items_center().justify_center()
                            .rounded(px(METRICS.radius_md)).cursor_pointer()
                            .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                            .tooltip(|_, cx| cx.new(|_| super::widgets::Hint("New thread")).into())
                            .child(icon(Icon::SquarePen, 16., theme.sidebar_foreground))
                            .on_click(cx.listener(|shell, _, window, cx| {
                                let target = shell.sidebar_list.as_ref().and_then(|list| list.read(cx).scoped_project()).or_else(|| shell.app.live.as_ref().and_then(|store| {
                                    let store = store.read(cx);
                                    store.selected.as_deref().and_then(|id| store.shell.thread(id))
                                        .map(|thread| thread.project_id.clone())
                                        .or_else(|| store.shell.sidebar().first().map(|g| g.project.id.clone()))
                                }));
                                if target.is_some() {
                                    shell.new_thread_in(target, cx);
                                    if let Some(main) = &shell.live_main { main.read(cx).focus_chat(window, cx); }
                                } else if let Some(list) = &shell.sidebar_list {
                                    list.update(cx, |list, cx| list.open_folder_form(window, cx));
                                }
                            })))) ,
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
                        self.live_threads()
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
                    .child(
                        div().id("open-settings").flex().items_center().h(px(36.)).px_2().gap_2()
                            .cursor_pointer().rounded(px(METRICS.radius_md)).text_size(px(METRICS.text_sm))
                            .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                            .child(icon(Icon::Settings, 16., theme.sidebar_icon))
                            .child(div().flex_1().child("Settings"))
                            .child(icon(Icon::ChevronRight, 14., theme.sidebar_icon))
                            .on_click(cx.listener(|shell, _, window, cx| shell.toggle_settings(SettingsPage::General, window, cx))))
            ).into_any_element()
    }

    fn close_settings(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.closing_settings.get_or_insert_with(std::time::Instant::now);
        cx.notify();
    }

    fn finish_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closing_settings = None;
        self.navigation.settings = None;
        self.confirm_restore = false;
        self.search_expanded = false;
        self.settings_search.update(cx, |input, cx| input.set_draft("", cx));
        if let Some(main) = &self.live_main {
            main.read(cx).focus_chat(window, cx);
        }
        cx.notify();
    }

    fn restore_control(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let saved = super::client_settings::current(cx);
        let patch = screens::settings_general::defaults_patch(saved.values());
        let enabled = patch != serde_json::json!({});
        div().id("restore-device").flex().items_center().gap_1().px_2().h(px(24.)).rounded_md()
            .text_xs().opacity(if enabled { 1. } else { 0.5 })
            .child(icon(Icon::RotateCcw, 14., theme.icon_muted))
            .child(if self.confirm_restore { "Confirm restore" } else { "Restore device defaults" })
            .when(enabled, |button| button.cursor_pointer().hover(|s| s.bg(rgba(theme.accent)))
                .on_click(cx.listener(move |shell, _, window, cx| {
                    if !shell.confirm_restore {
                        shell.confirm_restore = true;
                        cx.notify();
                        return;
                    }
                    shell.confirm_restore = false;
                    shell.restore_error = super::client_settings::update(cx, &patch).err();
                    let mode = appearance::selected(cx);
                    theme::install(cx, Theme::of(mode, window.appearance()));
                    shell.more_screen = None;
                    shell.appearance_screen = None;
                    shell.general_screen = screens::open(SettingsPage::General.screen_id(), &shell.app, window, cx);
                    window.refresh();
                    cx.notify();
                }))).into_any_element()
    }

    fn settings_modal(&self, page: SettingsPage, theme: Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let inset = if width >= 1024. { 40. } else if width >= 640. { 24. } else { 0. };
        let w = (width - inset * 2.).clamp(0., 1280.);
        let h = (f32::from(viewport.height) - inset * 2.).clamp(0., 960.);
        let header = div().flex().h(px(48.)).flex_shrink_0().items_center().gap_3().pl_5().pr_2()
            .border_b_1().border_color(rgba(theme.border)).text_sm()
            .text_color(rgba(theme.muted_foreground))
            .child("Settings").child("/")
            .child(div().flex_1().min_w_0().truncate().text_color(rgba(theme.foreground)).child(page.label()))
            .when(page == SettingsPage::General && width >= 768., |header| header.child(self.restore_control(theme, cx)))
            .child(div().id("close-settings").size(px(32.)).rounded_md().cursor_pointer()
                .flex().items_center().justify_center().hover(|s| s.bg(rgba(theme.accent)))
                .child(icon(Icon::X, 16., theme.icon_muted))
                .on_click(cx.listener(|shell, _, window, cx| shell.close_settings(window, cx))));
        let closing = self.closing_settings.is_some();
        let panel = div().id("settings-modal").flex().occlude().overflow_hidden()
            .bg(rgba(theme.background)).text_color(rgba(theme.foreground))
            .when(inset > 0., |panel| panel.rounded(px(16.)).border_1().border_color(rgba(theme.border)).shadow(vec![gpui::BoxShadow {
                color: gpui::hsla(0., 0., 0., 0.4), offset: gpui::point(px(0.), px(25.)),
                blur_radius: px(25.), spread_radius: px(-12.),
            }]))
            .child(self.settings_sidebar(theme, window, cx))
            .child(div().flex().flex_col().flex_1().min_w_0().min_h_0()
                .child(header)
                .when_some(self.restore_error.clone(), |body, error| body.child(div().text_xs()
                    .text_color(rgba(theme.error)).child(error)))
                .child(self.body(theme)))
            .with_animation(if closing { "settings-close" } else { "settings-open" }, Animation::new(std::time::Duration::from_millis(150))
                .with_easing(gpui::ease_out_quint()), move |panel, t| {
                    let t = if closing { 1. - t } else { t };
                    let scale = 0.985 + 0.015 * t;
                    panel.opacity(t).w(px(w * scale)).h(px(h * scale))
                });
        // Only popovers inside the dialog may defer drawing. Deferring the
        // dialog itself would nest deferred draws, which GPUI forbids.
        div().absolute().inset_0().flex().items_center().justify_center()
            .child(div().id("settings-scrim").absolute().inset_0().occlude()
                .bg(rgba((theme.background & 0xffffff00) | 0xe0))
                .on_click(cx.listener(|shell, _, window, cx| shell.close_settings(window, cx)))
                .with_animation(if closing { "scrim-close" } else { "scrim-open" },
                    Animation::new(std::time::Duration::from_millis(200)),
                    move |layer,t| layer.opacity(if closing { 1. - t } else { t })))
            .child(panel)
            .when(closing, |root| root.child(div().absolute().inset_0().occlude()))
            .into_any_element()
    }

    fn topbar(&self, theme: Theme) -> impl IntoElement {
        let title = self.base().map_or("T3 Code", |screen| screen.title);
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
        if let Some(start) = self.closing_settings {
            if self.navigation.settings.is_none() {
                self.closing_settings = None;
            } else if start.elapsed() >= std::time::Duration::from_millis(200) {
                self.finish_close(window, cx);
            } else {
                window.request_animation_frame();
            }
        }
        let theme = theme::current(cx);
        div()
            .id("app-shell")
            .flex()
            .size_full()
            .min_h_0()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .when_some(self.sans.clone(), |shell, sans| shell.font_family(sans))
            .capture_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                if shell.closing_settings.is_some() {
                    cx.stop_propagation();
                    return;
                }
                if shell.navigation.settings.is_none()
                    && let Some(main) = shell.live_main.clone()
                    && main.read(cx).terminal_focused(window, cx)
                    && main.update(cx, |main, cx| main.handle_key(event, window, cx))
                {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                if shell.navigation.settings.is_none()
                    && let Some(main) = shell.live_main.clone()
                    && main.update(cx, |main, cx| main.handle_key(event, window, cx))
                {
                    cx.stop_propagation();
                    return;
                }
                if shell.navigation.settings.is_some() && event.keystroke.modifiers.number_of_modifiers() == 0 {
                    match event.keystroke.key.as_str() {
                        "escape" => {
                            shell.close_settings(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        "/" => {
                            shell.expand_search(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        _ => {}
                    }
                }
                match key_intent(event) {
                    Some(KeyIntent::Next) => window.focus_next(),
                    Some(KeyIntent::Previous) => window.focus_prev(),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when(!self.sidebar_hidden, |row| row.child(self.sidebar(theme, window, cx)))
            .when(self.sidebar_hidden, |row| row.child(
                div().flex().h_full().px_1().pt_2().border_r_1().border_color(rgba(theme.sidebar_border))
                    .child(div().id("restore-sidebar").flex().items_center().justify_center().size(px(26.))
                        .cursor_pointer().rounded(px(6.)).hover(|s| s.bg(rgba(theme.accent)))
                        .child(icon(Icon::PanelLeft, 16., theme.sidebar_icon))
                        .on_click(cx.listener(|shell, _, _, cx| { shell.sidebar_hidden = false; cx.notify(); })))
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .when(self.live_main.is_none(), |body| body.child(self.topbar(theme)))
                    .child(match self.base() {
                        Some(base) => base.view.clone().into_any_element(),
                        None => self.body(theme),
                    }),
            )
            .when_some(self.navigation.settings, |root, page| root.child(self.settings_modal(page, theme, window, cx)))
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
        let (primary, mut nav) = Navigation::initial("sample-attachments", false);
        assert_eq!(primary, "sample-attachments");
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
    fn every_settings_alias_opens_its_own_section() {
        for &(id, route) in screens::settings_more::ROUTES {
            let (primary, nav) = Navigation::initial(id, false);
            assert_eq!(primary, DEFAULT_SCREEN);
            assert_eq!(nav.settings, Some(SettingsPage::More(route)));
        }
    }

    #[test]
    fn direct_settings_launch_uses_home_but_fixture_sample_can_return() {
        for page in [
            SettingsPage::General,
            SettingsPage::Appearance,
            SettingsPage::SourceControl,
            SettingsPage::Providers,
            SettingsPage::Worktrees,
            SettingsPage::Connections,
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


#[test]
fn settings_search_matches_labels_and_related_controls() {
    let pages = SettingsPage::matching("  ");
    for (id, _) in screens::settings_more::NAV {
        assert_eq!(pages.iter().filter(|page| **page == SettingsPage::More(id)).count(), 1);
    }
    assert_eq!(SettingsPage::matching("dictation"), [SettingsPage::More("voice")]);
    assert_eq!(SettingsPage::matching("THEME contrast"), [SettingsPage::Appearance]);
    assert_eq!(SettingsPage::matching("shortcuts"), [SettingsPage::Keybindings]);
    assert!(SettingsPage::matching("nonexistent").is_empty());
}
