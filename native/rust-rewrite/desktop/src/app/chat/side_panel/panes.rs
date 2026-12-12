//! Terminal surfaces follow the active pane independently from the active tab.
use super::super::panel_tabs::{MAX_PANES, terminal_label};
use super::*;
use gpui::prelude::FluentBuilder;

impl SidePanel {
    pub(super) fn next_id(&self) -> String {
        next_terminal_id(
            self.tabs.terminal_ids().chain(
                self.groups
                    .values()
                    .flat_map(|group| group.panes().iter().map(String::as_str)),
            ),
        )
    }

    pub(super) fn attach_group(&mut self, tab: &str, window: &mut Window, cx: &mut Context<Self>) {
        let group = self
            .groups
            .entry(tab.to_owned())
            .or_insert_with(|| TerminalGroup::new(tab.to_owned()))
            .clone();
        for id in group.panes() {
            if !self.terminals.contains_key(id) {
                self.spawn_terminal(id.clone(), cx);
            }
        }
        if let Some(terminal) = self.terminals.get(group.active()) {
            terminal.read(cx).focus(window);
        }
    }

    pub(super) fn split(
        &mut self,
        vertical: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Tab::Terminal(tab)) = self.tabs.active().cloned() else {
            return false;
        };
        let id = self.next_id();
        let Some(group) = self.groups.get_mut(&tab) else {
            return false;
        };
        if !self.terminals.contains_key(group.active()) || !group.split(id, vertical) {
            return false;
        }
        self.open_tab(Tab::Terminal(tab), window, cx);
        true
    }

    pub(super) fn cycle(
        &mut self,
        next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Tab::Terminal(tab)) = self.tabs.active() else {
            return false;
        };
        let Some(group) = self.groups.get(tab) else {
            return false;
        };
        let panes: Vec<_> = self
            .tabs
            .terminal_ids()
            .filter_map(|tab| self.groups.get(tab).map(|group| (tab, group)))
            .flat_map(|(tab, group)| group.panes().iter().map(move |id| (tab, id)))
            .collect();
        let Some(index) = panes
            .iter()
            .position(|(_, id)| id.as_str() == group.active())
        else {
            return false;
        };
        let delta = if next { 1 } else { panes.len() - 1 };
        let (tab, pane) = panes[(index + delta) % panes.len()];
        let tab = tab.to_owned();
        let pane = pane.clone();
        if let Some(group) = self.groups.get_mut(&tab) {
            group.activate(&pane);
        }
        self.open_tab(Tab::Terminal(tab), window, cx);
        true
    }

    pub(super) fn request_close(
        &mut self,
        tab: Tab,
        pane: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(tab, Tab::Terminal(_))
            && crate::app::client_settings::current(cx).values()["confirmTerminalClose"]
                .as_bool()
                .unwrap_or(true)
        {
            self.closing = Some((tab, pane));
            self.menu = false;
            cx.notify();
            return;
        }
        self.finish_close(tab, pane, window, cx);
    }

    pub(super) fn stop_pty(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(terminal) = self.terminals.remove(id) {
            terminal.update(cx, |terminal, cx| terminal.close(cx));
        }
    }

    fn finish_close(
        &mut self,
        tab: Tab,
        pane: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.closing = None;
        let was_active = self.tabs.active() == Some(&tab);
        if let (Tab::Terminal(key), Some(pane)) = (&tab, &pane)
            && let Some(group) = self.groups.get_mut(key)
            && group.close(pane)
        {
            self.stop_pty(pane, cx);
        } else {
            self.close_tab(tab, cx);
        }
        if was_active && let Some(active) = self.tabs.active().cloned() {
            self.open_tab(active, window, cx);
        }
        cx.notify();
    }

    pub(super) fn close_prompt(&self, theme: Theme, cx: &Context<Self>) -> Option<AnyElement> {
        let (tab, pane) = self.closing.clone()?;
        let label = pane
            .as_deref()
            .map(terminal_label)
            .unwrap_or_else(|| match &tab {
                Tab::Terminal(id) if self.groups.contains_key(id) => self.groups[id]
                    .panes()
                    .iter()
                    .map(|id| terminal_label(id))
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => tab.label(),
            });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .bg(rgba(theme.card))
                .text_size(px(METRICS.text_xs))
                .child(format!(
                    "Close {label}? This stops running processes and clears their history."
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            div()
                                .id("cancel-terminal-close")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .child("Cancel")
                                .on_click(cx.listener(|panel, _, _, cx| {
                                    panel.closing = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id("confirm-terminal-close")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .rounded(px(METRICS.radius_md))
                                .bg(rgba(theme.error_surface))
                                .text_color(rgba(theme.error_foreground))
                                .child("Close")
                                .on_click(cx.listener(move |panel, _, window, cx| {
                                    panel.finish_close(tab.clone(), pane.clone(), window, cx);
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn terminal_body(&self, tab: &str, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let Some(group) = self.groups.get(tab) else {
            return div().into_any_element();
        };
        let can_split =
            group.panes().len() < MAX_PANES && self.terminals.contains_key(group.active());
        let split_button = |id: &'static str, label: &'static str, vertical: bool| {
            tool(id, label, if vertical { Icon::Rows3 } else { Icon::Columns2 }, theme, false, false)
                .when(!can_split, |b| b.opacity(0.5))
                .when(can_split, |b| {
                    b.cursor_pointer()
                        .hover(|s| s.bg(rgba(theme.accent)))
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            panel.split(vertical, window, cx);
                        }))
                })
        };
        let controls = div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(30.))
            .flex_shrink_0()
            .text_size(px(METRICS.text_xs))
            .text_color(rgba(theme.muted_foreground))
            .child(div().flex_1().child(if group.panes().len() == MAX_PANES {
                "Maximum of 4 terminals"
            } else {
                ""
            }))
            .child(split_button("split-right", "Split terminal right", false))
            .child(split_button("split-down", "Split terminal down", true));
        let panes = div()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .when(group.vertical, |panes| panes.flex_col())
            .children(group.panes().iter().map(|id| {
                let tab_id = tab.to_owned();
                let pane_id = id.clone();
                let close_tab = Tab::Terminal(tab.to_owned());
                let close_id = id.clone();
                let active = id == group.active();
                let terminal = self.terminals.get(id);
                let label = terminal
                    .map(|term| term.read(cx).label())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| terminal_label(id));
                div()
                    .id(SharedString::from(format!("pty-{id}")))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .when(group.panes().len() > 1, |pane| pane.border_1()
                        .border_color(rgba(if active { theme.ring } else { theme.border })))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |panel, _, window, cx| {
                            if let Some(group) = panel.groups.get_mut(&tab_id) {
                                group.activate(&pane_id);
                            }
                            if let Some(pty) = panel.terminals.get(&pane_id) {
                                pty.read(cx).focus(window);
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(24.))
                            .flex_shrink_0()
                            .px_2()
                            .gap_2()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .bg(rgba(theme.card))
                            .child(icon(Icon::Terminal, 12., theme.icon_muted))
                            .child(div().flex_1().truncate().child(label))
                            .child(
                                div()
                                    .id(SharedString::from(format!("close-pty-{id}")))
                                    .p_1()
                                    .rounded(px(METRICS.radius_sm))
                                    .hover(|s| s.bg(rgba(theme.accent)))
                                    .cursor_pointer()
                                    .child(icon(Icon::X, 12., theme.icon_muted))
                                    .on_click(cx.listener(move |panel, _, window, cx| {
                                        panel.request_close(
                                            close_tab.clone(),
                                            Some(close_id.clone()),
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(terminal.map_or_else(
                        || {
                            div()
                                .p_2()
                                .text_size(px(METRICS.text_sm))
                                .child("Open a thread with a workspace to start a terminal.")
                                .into_any_element()
                        },
                        |terminal| terminal.clone().into_any_element(),
                    ))
            }));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(controls)
            .child(panes)
            .into_any_element()
    }
}
