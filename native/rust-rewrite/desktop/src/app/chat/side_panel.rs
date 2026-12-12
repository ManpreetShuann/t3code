//! The right-hand panel beside the transcript: RightPanelTabs.tsx's tab strip
//! hosting the diff, the files browser, the thread's pull request and linked
//! items, and terminals.
//!
//! The panel belongs to the selected thread; switching threads closes its
//! tabs (terminals keep running on the server).

mod panes;
pub(super) mod controls;
use controls::tool;
use gpui::{Animation, AnimationExt};
use std::time::Duration;

use std::collections::HashMap;

use gpui::{
    AnyElement, AppContext, Context, DragMoveEvent, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px, rgba,
};

use crate::{
    app::{
        icons::{Icon, icon},
        theme::{self, METRICS, Theme},
    },
    live::store::LiveStore,
};

use super::{
    diff_panel::{DiffPanel, Scope},
    files_panel::{FilesPanel, workspace_of},
    linked_panel::{Kind, LinkedPanel},
    panel_tabs::{DEFAULT_WIDTH, Tab, Tabs, TerminalGroup, clamp_width, next_terminal_id},
    terminal::Terminal,
};

pub(crate) struct SidePanel {
    store: Entity<LiveStore>,
    tabs: Tabs,
    thread: Option<String>,
    menu: bool,
    width: f32,
    hidden: bool,
    maximized: bool,
    diff: Entity<DiffPanel>,
    files: Option<Entity<FilesPanel>>,
    pull_request: Option<Entity<LinkedPanel>>,
    linked: Option<Entity<LinkedPanel>>,
    terminals: HashMap<String, Entity<Terminal>>,
    groups: HashMap<String, TerminalGroup>,
    closing: Option<(Tab, Option<String>)>,
    _subscriptions: Vec<Subscription>,
}

struct ResizeDrag;

struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl SidePanel {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|_| DiffPanel::new(store.clone()));
        let subscriptions = vec![cx.observe(&diff, |_, _, cx| cx.notify()), cx.observe(&store, |panel, _, cx| {
            if panel.follow_thread(cx) {
                cx.notify();
            }
        })];
        Self { store, tabs: Tabs::default(), thread: None, menu: false, width: DEFAULT_WIDTH, hidden: false, maximized: false, diff, files: None, pull_request: None, linked: None, terminals: HashMap::new(), groups: HashMap::new(), closing: None, _subscriptions: subscriptions }
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.hidden && self.tabs.is_open()
    }

    pub(crate) fn terminal_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.is_open() && self.terminals.values().any(|terminal| terminal.read(cx).is_focused(window))
    }

    pub(crate) fn maximized(&self) -> bool {
        self.is_open() && self.maximized
    }

    // Hiding the panel preserves every tab, including the running PTY.
    pub(crate) fn command(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.follow_thread(cx);
        let active = self.tabs.active().cloned();
        let visible = self.is_open();
        match command {
            "terminal.new" => self.new_terminal(window, cx),
            "terminal.split" | "terminal.splitVertical" if visible => {
                self.split(command == "terminal.splitVertical", window, cx);
            }
            "terminal.previous" | "terminal.next" if visible => {
                return self.cycle(command == "terminal.next", window, cx);
            }
            "terminal.close" if visible => {
                let Some(Tab::Terminal(tab)) = active else { return false; };
                let pane = self.groups.get(&tab).map(|group| group.active().to_owned());
                self.request_close(Tab::Terminal(tab), pane, window, cx);
            }
            "rightPanel.close" if visible => {
                if let Some(tab) = active { self.request_close(tab, None, window, cx); }
            }
            "rightPanel.toggleMaximized" if visible => self.maximized = !self.maximized,
            "rightPanel.new" if visible => self.menu = !self.menu,
            "rightPanel.toggle" if visible => self.hidden = true,
            "rightPanel.toggle" => self.open_tab(active.unwrap_or(Tab::Files), window, cx),
            "terminal.toggle" if visible && matches!(active, Some(Tab::Terminal(_))) => self.hidden = true,
            "terminal.toggle" => {
                let terminal = self.tabs.tabs().iter().find(|t| matches!(t, Tab::Terminal(_))).cloned();
                if let Some(tab) = terminal { self.open_tab(tab, window, cx); }
                else { self.new_terminal(window, cx); }
            }
            "filePicker.toggle" => {
                self.open_tab(Tab::Files, window, cx);
                if let Some(files) = &self.files {
                    files.update(cx, |view, cx| view.focus_search(window, cx));
                }
            }
            "diff.toggle" if visible && active == Some(Tab::Diff) => self.hidden = true,
            "diff.toggle" => self.open_tab(Tab::Diff, window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(crate) fn show_diff(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.follow_thread(cx);
        self.hidden = false;
        self.tabs.open(Tab::Diff);
        self.diff.update(cx, |panel, cx| panel.open(scope, cx));
        self.menu = false;
        cx.notify();
    }

    /// Resets the tabs when another thread is selected; true when it did.
    fn resize(&mut self, pointer_x: f32, window: &Window, cx: &mut Context<Self>) {
        let viewport: f32 = window.viewport_size().width.into();
        self.width = clamp_width(viewport - pointer_x, viewport, viewport);
        cx.notify();
    }

    fn follow_thread(&mut self, cx: &mut Context<Self>) -> bool {
        let selected = self.store.read(cx).selected.clone();
        if self.thread == selected {
            return false;
        }
        self.thread = selected;
        self.tabs.clear();
        self.hidden = false;
        self.maximized = false;
        self.files = None;
        self.pull_request = None;
        self.linked = None;
        self.terminals.clear();
        self.groups.clear();
        self.closing = None;
        self.diff.update(cx, |panel, cx| panel.close(cx));
        true
    }

    pub(crate) fn open_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_thread(cx);
        self.hidden = false;
        self.closing = None;
        self.menu = false;
        match &tab {
            Tab::Diff => {
                if !self.diff.read(cx).is_open() {
                    self.diff.update(cx, |panel, cx| panel.open(Scope::Uncommitted, cx));
                }
            }
            Tab::Files => {
                if self.files.is_none() {
                    let store = self.store.clone();
                    self.files = Some(cx.new(|cx| FilesPanel::new(store, cx)));
                }
            }
            Tab::PullRequest => {
                if self.pull_request.is_none() {
                    let store = self.store.clone();
                    self.pull_request = Some(cx.new(|cx| LinkedPanel::new(store, Kind::PullRequest, cx)));
                }
            }
            Tab::Linked => {
                if self.linked.is_none() {
                    let store = self.store.clone();
                    self.linked = Some(cx.new(|cx| LinkedPanel::new(store, Kind::Linked, cx)));
                }
            }
            Tab::Terminal(id) => self.attach_group(id, window, cx),
        }
        self.tabs.open(tab);
        cx.notify();
    }

    fn spawn_terminal(&mut self, id: String, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let (thread, cwd) = {
            let state = store.read(cx);
            (state.selected.clone(), workspace_of(state).map(|(cwd, _)| cwd))
        };
        let (Some(thread), Some(cwd)) = (thread, cwd) else { return };
        let terminal = cx.new(|cx| Terminal::new(store, thread, id.clone(), cwd, cx));
        self.terminals.insert(id, terminal);
    }

    pub(crate) fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_thread(cx);
        let id = self.next_id();
        self.open_tab(Tab::Terminal(id), window, cx);
    }

    fn close_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        match &tab {
            Tab::Diff => self.diff.update(cx, |panel, cx| panel.close(cx)),
            Tab::Files => self.files = None,
            Tab::PullRequest => self.pull_request = None,
            Tab::Linked => self.linked = None,
            Tab::Terminal(id) => {
                if let Some(group) = self.groups.remove(id) {
                    for pane in group.panes() { self.stop_pty(pane, cx); }
                }
            }
        }
        self.tabs.close(&tab);
        if !self.tabs.is_open() { self.maximized = false; }
        cx.notify();
    }

    fn strip(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let active = self.tabs.active().cloned();
        let tabs: Vec<AnyElement> = self
            .tabs
            .tabs()
            .iter()
            .cloned()
            .map(|tab| {
                let selected = active.as_ref() == Some(&tab);
                let id = SharedString::from(format!("panel-tab-{}", tab.label()));
                let glyph = match &tab {
                    Tab::Diff => Icon::FileDiff,
                    Tab::Files => Icon::Files,
                    Tab::PullRequest => Icon::GitPullRequest,
                    Tab::Linked => Icon::ListTodo,
                    Tab::Terminal(_) => Icon::TerminalSquare,
                };
                let close = tab.clone();
                let middle_close = tab.clone();
                let activate = tab.clone();
                let color = if selected { theme.foreground } else { theme.muted_foreground };
                div()
                    .id(id)
                    .group("panel-tab").flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .h(px(24.))
                    .max_w(px(144.))
                    .pl(px(6.))
                    .pr(px(8.))
                    .rounded(px(METRICS.radius_md))
                    .cursor_pointer()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(color))
                    .when_selected(selected, theme)
                    .child(
                        div()
                            .id(SharedString::from(format!("panel-tab-close-{}", tab.label())))
                            .relative().flex().flex_shrink_0().items_center().justify_center()
                            .size(px(16.))
                            .rounded(px(METRICS.radius_sm))
                            .hover(move |style| style.bg(rgba(theme.muted)))
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                cx.stop_propagation();
                                panel.request_close(close.clone(), None, window, cx);
                            }))
                            .child(div().flex().group_hover("panel-tab", |s| s.opacity(0.))
                                .child(icon(glyph, 12., color)))
                            .child(div().absolute().top(px(2.)).left(px(2.)).flex().opacity(0.)
                                .group_hover("panel-tab", |s| s.opacity(1.))
                                .child(icon(Icon::X, 12., theme.foreground))),
                    )
                    .child(div().min_w_0().truncate().child(tab.label()))
                    .on_mouse_up(gpui::MouseButton::Middle, cx.listener(move |panel, _, window, cx| {
                        cx.stop_propagation();
                        panel.request_close(middle_close.clone(), None, window, cx);
                    }))
                    .on_click(cx.listener(move |panel, _, window, cx| panel.open_tab(activate.clone(), window, cx)))
                    .into_any_element()
            })
            .collect();
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(52.))
            .pl(px(8.))
            .pr(px(12.))
            .flex_shrink_0()
            .child(div().id("panel-tab-scroll").flex().flex_1().min_w_0().items_center().gap_1()
                .overflow_x_scroll().children(tabs))
            .child(tool("panel-tab-add", "Add panel surface", Icon::Plus, theme, self.menu, false)
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.menu = !panel.menu;
                    cx.notify();
                })))
            .child(tool("panel-maximize", if self.maximized { "Restore panel" } else { "Maximize panel" },
                if self.maximized { Icon::Minimize2 } else { Icon::Maximize2 }, theme, false, false)
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.maximized = !panel.maximized;
                    cx.notify();
                })))
            .child(tool("panel-hide", "Hide right panel", Icon::PanelRightClose, theme, false, false)
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.hidden = true;
                    panel.menu = false;
                    cx.notify();
                })))
            .into_any_element()
    }

    fn menu(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let entries: [(&'static str, Icon, &'static str); 5] = [
            ("Diff", Icon::FileDiff, "D"),
            ("Files", Icon::Files, "F"),
            ("Pull request", Icon::GitPullRequest, ""),
            ("Linked items", Icon::ListTodo, ""),
            ("Terminal", Icon::Terminal, "T"),
        ];
        div()
            .absolute()
            .top(px(45.))
            .right(px(70.))
            .w(px(210.))
            .shadow_lg()
            .py(px(4.))
            .rounded(px(METRICS.radius_lg))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.popover))
            .text_color(rgba(theme.popover_foreground))
            .text_size(px(METRICS.text_sm))
            .occlude()
            .on_mouse_down_out(cx.listener(|panel, _, _, cx| {
                panel.menu = false;
                cx.notify();
            }))
            .children(entries.into_iter().map(|(label, glyph, key)| {
                div()
                    .id(SharedString::from(format!("panel-add-{label}")))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mx(px(4.))
                    .px(px(8.))
                    .h(px(28.))
                    .rounded(px(METRICS.radius_md))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgba(theme.accent)))
                    .on_click(cx.listener(move |panel, _, window, cx| match label {
                        "Diff" => panel.open_tab(Tab::Diff, window, cx),
                        "Files" => panel.open_tab(Tab::Files, window, cx),
                        "Pull request" => panel.open_tab(Tab::PullRequest, window, cx),
                        "Linked items" => panel.open_tab(Tab::Linked, window, cx),
                        _ => panel.new_terminal(window, cx),
                    }))
                    .child(icon(glyph, 14., theme.muted_foreground))
                    .child(div().flex_1().child(label))
                    .child(div().text_size(px(METRICS.text_2xs)).text_color(rgba(theme.muted_foreground)).child(key))
            }))
            .with_animation("panel-menu-enter", Animation::new(Duration::from_millis(120))
                .with_easing(gpui::ease_out_quint()), |menu, t| menu.opacity(t).top(px(41. + 4. * t)))
            .into_any_element()
    }
}

trait SelectedTab {
    fn when_selected(self, selected: bool, theme: Theme) -> Self;
}

impl SelectedTab for gpui::Stateful<gpui::Div> {
    fn when_selected(self, selected: bool, theme: Theme) -> Self {
        if selected {
            self.bg(rgba(theme.accent))
        } else {
            self.hover(move |style| style.bg(rgba(super::style::with_alpha(theme.accent, 0.6))).text_color(rgba(theme.foreground)))
        }
    }
}

impl Render for SidePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_thread(cx);
        let theme = theme::current(cx);
        let body: AnyElement = match self.tabs.active() {
            Some(Tab::Diff) => self.diff.clone().into_any_element(),
            Some(Tab::Files) => match &self.files {
                Some(files) => files.clone().into_any_element(),
                None => div().into_any_element(),
            },
            Some(Tab::PullRequest) => self.pull_request.clone().map_or_else(|| div().into_any_element(), |panel| panel.into_any_element()),
            Some(Tab::Linked) => self.linked.clone().map_or_else(|| div().into_any_element(), |panel| panel.into_any_element()),
            Some(Tab::Terminal(id)) => self.terminal_body(id, theme, cx),
            None => div().into_any_element(),
        };
        let menu = self.menu.then(|| self.menu(theme, cx));
        div()
            .relative()
            .flex()
            .flex_col()
            .w(if self.maximized { gpui::relative(1.).into() } else { gpui::Length::from(px(self.width)) })
            .flex_shrink_0()
            .on_drag_move(cx.listener(|panel, event: &DragMoveEvent<ResizeDrag>, window, cx| {
                panel.resize(event.event.position.x.into(), window, cx);
            }))
            .min_h_0()
            .border_l_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.background))
            .child(
                div()
                    .id("side-panel-resize")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-3.))
                    .w(px(6.))
                    .cursor_col_resize()
                    .on_drag(ResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost)),
            )
            .child(self.strip(theme, cx))
            .children(self.close_prompt(theme, cx))
            .child(div().flex().flex_1().min_h_0().min_w_0().child(body))
            .children(menu)
    }
}
