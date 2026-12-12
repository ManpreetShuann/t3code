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
    More,
    Work,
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
            Self::Providers,
            Self::Connections,
            Self::More,
            Self::Work,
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
            Self::Providers => screens::settings_providers::View::ID,
            Self::Connections => screens::settings_connections::View::ID,
            Self::More => screens::settings_more::View::ID,
            Self::Work => screens::work::View::ID,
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
            Self::Providers => "Providers",
            Self::Connections => "Environments",
            Self::More => "More settings",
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
            Self::More => "sidebar-more-settings",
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
    more_focus: FocusHandle,
    work_focus: FocusHandle,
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
            let entry = screens::open(page.screen_id(), app, window, cx);
            match page {
                SettingsPage::Appearance => appearance_screen = entry,
                SettingsPage::General => general_screen = entry,
                SettingsPage::Keybindings => keybindings_screen = entry,
                SettingsPage::SourceControl => source_control_screen = entry,
                SettingsPage::Worktrees => worktrees_screen = entry,
                SettingsPage::Maintenance => maintenance_screen = entry,
                SettingsPage::Providers => providers_screen = entry,
                SettingsPage::Connections => connections_screen = entry,
                SettingsPage::More => more_screen = entry,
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
        let more_focus = cx.focus_handle();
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
            Some(SettingsPage::More) => &more_focus,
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
            Some(SettingsPage::More) => self.more_screen.as_ref(),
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
            SettingsPage::More => &self.more_focus,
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
            SettingsPage::More => &mut self.more_screen,
            SettingsPage::Work => &mut self.work_screen,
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
        let label = if self.live_main.is_none() && self.navigation.settings == Some(page) {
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
            .when(self.navigation.settings == Some(page), |el| el.bg(rgba(theme.sidebar_row_selected)))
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
                SettingsPage::More => Icon::Ellipsis,
                SettingsPage::Work => Icon::CalendarClock,
            }, 16., theme.sidebar_icon))
            .child(label)
            .on_click(cx.listener(move |shell, _, window, cx| {
                if shell.live_main.is_some() && shell.navigation.settings == Some(page) { return; }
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
    fn live_threads(&self) -> AnyElement {
        match &self.sidebar_list {
            Some(list) => list.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn sidebar(&self, theme: Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.live_main.is_some();
        if live && self.navigation.settings.is_some() {
            return div().id("settings-navigation").flex().flex_col().flex_shrink_0()
                .w(px(LAYOUT.sidebar_default)).h_full().overflow_y_scroll()
                .bg(rgba(theme.sidebar)).border_r_1().border_color(rgba(theme.sidebar_border))
                .text_color(rgba(theme.sidebar_foreground)).p_3().gap_1()
                .child(div().id("settings-back").flex().items_center().gap_2().h(px(40.)).px_2()
                    .rounded(px(METRICS.radius_md)).cursor_pointer().text_size(px(METRICS.text_sm))
                    .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                    .child(icon(Icon::ChevronLeft, 16., theme.sidebar_icon)).child("Back to chat")
                    .on_click(cx.listener(|shell, _, _, cx| {
                        shell.navigation.settings = None;
                        cx.notify();
                    })))
                .child(div().h(px(1.)).bg(rgba(theme.sidebar_border)).my_2())
                .children([SettingsPage::General, SettingsPage::Providers, SettingsPage::Appearance,
                    SettingsPage::Keybindings, SettingsPage::SourceControl, SettingsPage::Worktrees,
                    SettingsPage::Connections, SettingsPage::Maintenance, SettingsPage::More, SettingsPage::Work]
                    .into_iter().map(|page| self.settings_button(page, theme, window, cx)))
                .into_any_element();
        }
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
                            .bg(rgba(theme.sidebar_control_surface)).child(icon(Icon::Search, 15., theme.sidebar_icon))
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
                    .when(live, |footer| footer.child(
                        div().id("open-settings").flex().items_center().h(px(36.)).px_2().gap_2()
                            .cursor_pointer().rounded(px(METRICS.radius_md)).text_size(px(METRICS.text_sm))
                            .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                            .child(icon(Icon::Settings, 16., theme.sidebar_icon))
                            .child(div().flex_1().child("Settings"))
                            .child(icon(Icon::ChevronRight, 14., theme.sidebar_icon))
                            .on_click(cx.listener(|shell, _, window, cx| shell.toggle_settings(SettingsPage::General, window, cx)))))
                    .when(!live, |footer| footer
                    .child(self.settings_button(SettingsPage::General, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Providers, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Appearance, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Keybindings, theme, window, cx))
                    .child(self.settings_button(SettingsPage::SourceControl, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Worktrees, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Connections, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Maintenance, theme, window, cx))
                    .child(self.settings_button(SettingsPage::More, theme, window, cx))
                    .child(self.settings_button(SettingsPage::Work, theme, window, cx)))
            ).into_any_element()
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
            .capture_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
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
                match key_intent(event) {
                    Some(KeyIntent::Next) => window.focus_next(),
                    Some(KeyIntent::Previous) => window.focus_prev(),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when(!self.sidebar_hidden || self.navigation.settings.is_some(), |row| row.child(self.sidebar(theme, window, cx)))
            .when(self.sidebar_hidden && self.navigation.settings.is_none(), |row| row.child(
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
                    .when(self.live_main.is_none() || self.navigation.settings.is_some(), |body| body.child(self.topbar(theme)))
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
        let (primary, mut nav) = Navigation::initial("settings-secrets", false);
        assert_eq!(primary, "settings-secrets");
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
