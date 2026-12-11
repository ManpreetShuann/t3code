//! The controls under the composer's text field: the model picker, the
//! runtime-mode menu, the plan toggle and the Send/Stop button.
//!
//! The original is `ComposerControlsBar` / `ComposerFooterControls` /
//! `ComposerPrimaryActions` around `ModelPickerContent`. Which rows the picker
//! lists, how a search ranks them and what each control shows come from
//! `logic::model_picker` and `logic::compose_state`, which are tested against
//! the original's behaviour; this file only draws them. Nothing here has been
//! seen on a screen.

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, KeyDownEvent, Render,
    Subscription, Window, deferred, div, prelude::*, px, rgba,
};

use crate::{
    composer::Composer,
    live::{
        commands::ThreadAction,
        compose::ComposeOptions,
        server_config::ServerConfig,
        store::LiveStore,
    },
};

use super::{
    logic::{
        compose_state::{Effective, effective},
        model_picker::{
            ModelSelection, PickerInput, PickerRow, PickerState, Tab, is_picker_ready,
            picker_rows, sidebar_entries,
        },
    },
    theme::{METRICS, Theme, current},
};

/// Sizes taken from the original's class names.
pub(crate) struct Bar {
    /// `ComposerPrimaryActions.tsx`: the send pill is `h-7` (28px) and `px-4`.
    pub(crate) send_height: f32,
    pub(crate) send_padding: f32,
    /// `ComposerPrimaryActions.tsx`: `gap-2` between the footer's actions.
    pub(crate) gap: f32,
    /// `ModelPickerContent.tsx`: the list is `max-h-86.5` (346px).
    pub(crate) picker_height: f32,
    pub(crate) picker_width: f32,
    pub(crate) picker_sidebar_width: f32,
    /// `ComposerPermissionsSection`: the permissions popup is `w-72`.
    pub(crate) runtime_menu_width: f32,
    pub(crate) control_height: f32,
}

pub(crate) const BAR: Bar = Bar {
    send_height: 28.,
    send_padding: 16.,
    gap: 8.,
    picker_height: 346.,
    picker_width: 520.,
    picker_sidebar_width: 132.,
    runtime_menu_width: 288.,
    control_height: 28.,
};

pub(crate) struct SendClicked;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Closed,
    Model,
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TabChoice {
    Favorites,
    Instance(String),
}

pub(crate) struct ComposerBar {
    store: Entity<LiveStore>,
    config: Entity<ServerConfig>,
    editor: Entity<Composer>,
    search: Entity<Composer>,
    chosen: ComposeOptions,
    menu: Menu,
    tab: TabChoice,
    picker: PickerState,
    shown_thread: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SendClicked> for ComposerBar {}

impl ComposerBar {
    pub(crate) fn new(
        store: Entity<LiveStore>,
        config: Entity<ServerConfig>,
        editor: Entity<Composer>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| Composer::with_placeholder("Search models", true, cx));
        let subscriptions = vec![
            cx.observe(&store, |bar, store, cx| {
                let selected = store.read(cx).selected.clone();
                if selected != bar.shown_thread {
                    bar.shown_thread = selected;
                    bar.chosen = ComposeOptions::default();
                    bar.menu = Menu::Closed;
                }
                cx.notify();
            }),
            cx.observe(&config, |_, _, cx| cx.notify()),
            cx.observe(&editor, |_, _, cx| cx.notify()),
            cx.observe(&search, |_, _, cx| cx.notify()),
        ];
        Self {
            store,
            config,
            editor,
            search,
            chosen: ComposeOptions::default(),
            menu: Menu::Closed,
            tab: TabChoice::Favorites,
            picker: PickerState::default(),
            shown_thread: None,
            _subscriptions: subscriptions,
        }
    }

    fn effective(&self, cx: &gpui::App) -> Effective {
        let store = self.store.read(cx);
        let thread = store
            .selected
            .as_deref()
            .and_then(|id| store.shell.thread(id))
            .map(|entry| &entry.raw);
        let config = self.config.read(cx);
        effective(
            &config.snapshot.providers,
            &config.snapshot.settings,
            thread,
            &self.chosen,
        )
    }

    /// What a send carries. A new thread sends the model shown, so the
    /// button and the thread agree; an open thread changes only what the
    /// user chose.
    pub(crate) fn options_for_send(&self, cx: &gpui::App) -> ComposeOptions {
        let mut options = self.chosen.clone();
        if self.store.read(cx).selected.is_none() && options.model.is_none() {
            options.model = self.effective(cx).selection;
        }
        options
    }

    fn open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu == Menu::Model {
            self.menu = Menu::Closed;
        } else {
            let eff = self.effective(cx);
            let config = self.config.read(cx);
            self.tab = match eff.selection.as_ref() {
                Some(active) => {
                    let input = PickerInput {
                        entries: &config.snapshot.providers,
                        settings: &config.snapshot.settings,
                        active,
                        locked_provider: None,
                        locked_continuation_group: None,
                    };
                    match input.initial_tab() {
                        Tab::Favorites => TabChoice::Favorites,
                        Tab::Instance(id) => TabChoice::Instance(id.to_owned()),
                    }
                }
                None => TabChoice::Favorites,
            };
            self.search.update(cx, |search, cx| search.set_draft("", cx));
            self.menu = Menu::Model;
            self.search.update(cx, |search, _| search.focus(window));
        }
        cx.notify();
    }

    fn toggle(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == menu { Menu::Closed } else { menu };
        cx.notify();
    }

    fn button(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        theme: Theme,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(BAR.control_height))
            .px_2()
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.muted_foreground))
            .when(active, |button| {
                button
                    .bg(rgba(theme.accent))
                    .text_color(rgba(theme.foreground))
            })
            .hover(|button| button.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |bar, _, window, cx| on_click(bar, window, cx)))
            .into_any_element()
    }

    fn popover(theme: Theme, width: f32) -> gpui::Div {
        div()
            .absolute()
            .bottom(px(BAR.control_height + 8.))
            .left_0()
            .w(px(width))
            .rounded(px(METRICS.radius_lg))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.popover))
            .text_color(rgba(theme.popover_foreground))
            .shadow_lg()
            .occlude()
    }

    fn model_picker(&self, eff: &Effective, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let config = self.config.read(cx);
        let query = self.search.read(cx).draft().to_owned();
        let Some(active) = eff.selection.as_ref() else {
            return div().into_any_element();
        };
        let input = PickerInput {
            entries: &config.snapshot.providers,
            settings: &config.snapshot.settings,
            active,
            locked_provider: None,
            locked_continuation_group: None,
        };
        let tab = match &self.tab {
            TabChoice::Favorites => Tab::Favorites,
            TabChoice::Instance(id) => Tab::Instance(id),
        };
        let rows = picker_rows(&input, tab, &query, &self.picker);
        let searching = !query.trim().is_empty();
        let show_provider = searching || self.tab == TabChoice::Favorites;

        let mut tabs = vec![
            self.tab_button("tab-favorites", "★ Favorites".to_owned(), self.tab == TabChoice::Favorites, true, TabChoice::Favorites, theme, cx),
        ];
        for entry in sidebar_entries(&input) {
            tabs.push(self.tab_button(
                "tab-instance",
                entry.display_name.clone(),
                self.tab == TabChoice::Instance(entry.instance_id.clone()),
                is_picker_ready(entry),
                TabChoice::Instance(entry.instance_id.clone()),
                theme,
                cx,
            ));
        }
        let tabs = tabs
            .into_iter()
            .enumerate()
            .map(|(index, tab)| div().id(("picker-tab", index)).child(tab));

        let list = rows.into_iter().enumerate().map(|(index, row)| match row {
            PickerRow::Model(item) => {
                let selected =
                    item.instance_id == active.instance_id && item.slug == active.model;
                let choice = ModelSelection {
                    instance_id: item.instance_id.clone(),
                    model: item.slug.clone(),
                };
                div()
                    .id(("picker-model", index))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(px(METRICS.radius_md))
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(if item.is_unavailable {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    }))
                    .when(selected, |row| row.bg(rgba(theme.accent)))
                    .hover(|row| row.bg(rgba(theme.accent)))
                    .cursor_pointer()
                    .child(div().flex_1().min_w_0().child(item.name.clone()))
                    .when(item.badge_new, |row| {
                        row.child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.info_foreground))
                                .child("New"),
                        )
                    })
                    .when(show_provider, |row| {
                        row.child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.muted_foreground))
                                .child(item.instance_display_name.clone()),
                        )
                    })
                    .when(selected, |row| row.child("✓"))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        bar.chosen.model = Some(choice.clone());
                        bar.menu = Menu::Closed;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            PickerRow::LegacyHeader {
                instance_id,
                count,
                expanded,
            } => div()
                .id(("picker-legacy", index))
                .px_2()
                .py_1()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .cursor_pointer()
                .child(format!(
                    "{} Legacy models ({count})",
                    if expanded { "▾" } else { "▸" }
                ))
                .on_click(cx.listener(move |bar, _, _, cx| {
                    if !bar.picker.expanded_legacy.remove(&instance_id) {
                        bar.picker.expanded_legacy.insert(instance_id.clone());
                    }
                    cx.notify();
                }))
                .into_any_element(),
            PickerRow::SubProviderHeader {
                instance_id,
                name,
                unavailable_reason,
                expanded,
            } => {
                let key = (instance_id, name.clone());
                div()
                    .id(("picker-sub", index))
                    .px_2()
                    .py_1()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .cursor_pointer()
                    .child(format!(
                        "{} {name}{}",
                        if expanded { "▾" } else { "▸" },
                        unavailable_reason
                            .map(|reason| format!(" ({reason})"))
                            .unwrap_or_default()
                    ))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        if !bar.picker.expanded_sub_providers.remove(&key) {
                            bar.picker.expanded_sub_providers.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        });

        let empty = (list.len() == 0).then(|| {
            div()
                .px_2()
                .py_2()
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.muted_foreground))
                .child(if searching {
                    "No matching models."
                } else {
                    "No models here yet."
                })
        });

        deferred(
            Self::popover(theme, BAR.picker_width)
                .h(px(BAR.picker_height))
                .flex()
                .on_mouse_down_out(cx.listener(|bar, _, _, cx| {
                    bar.menu = Menu::Closed;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|bar, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        bar.menu = Menu::Closed;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .w(px(BAR.picker_sidebar_width))
                        .p_1()
                        .gap_1()
                        .border_r_1()
                        .border_color(rgba(theme.border))
                        .children(tabs),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .border_b_1()
                                .border_color(rgba(theme.border))
                                .child(self.search.clone()),
                        )
                        .child(
                            div()
                                .id("picker-list")
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p_1()
                                .children(list)
                                .children(empty),
                        ),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn tab_button(
        &self,
        id: &'static str,
        label: String,
        selected: bool,
        enabled: bool,
        choice: TabChoice,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(if enabled {
                theme.foreground
            } else {
                theme.muted_foreground
            }))
            .when(!enabled, |tab| tab.opacity(0.64))
            .when(selected, |tab| tab.bg(rgba(theme.accent)))
            .when(enabled, |tab| {
                tab.hover(|tab| tab.bg(rgba(theme.accent))).cursor_pointer()
            })
            .child(label)
            .on_click(cx.listener(move |bar, _, _, cx| {
                if enabled {
                    bar.tab = choice.clone();
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    fn runtime_menu(&self, eff: &Effective, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let rows = eff.runtime_choices.iter().copied().enumerate().map(|(index, mode)| {
            let selected = mode == eff.runtime;
            div()
                .id(("runtime-mode", index))
                .flex()
                .flex_col()
                .px_2()
                .py_1()
                .rounded(px(METRICS.radius_md))
                .when(selected, |row| row.bg(rgba(theme.accent)))
                .hover(|row| row.bg(rgba(theme.accent)))
                .cursor_pointer()
                .child(
                    div()
                        .text_size(px(METRICS.text_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .child(mode.label()),
                )
                .child(
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(mode.description()),
                )
                .on_click(cx.listener(move |bar, _, _, cx| {
                    bar.chosen.runtime_mode = Some(mode);
                    bar.menu = Menu::Closed;
                    cx.notify();
                }))
        });
        deferred(
            Self::popover(theme, BAR.runtime_menu_width)
                .p_1()
                .on_mouse_down_out(cx.listener(|bar, _, _, cx| {
                    bar.menu = Menu::Closed;
                    cx.notify();
                }))
                .children(rows),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn primary_action(
        &self,
        running: bool,
        can_send: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let stop = running && !can_send;
        div()
            .id("composer-primary")
            .flex()
            .items_center()
            .h(px(BAR.send_height))
            .px(px(BAR.send_padding))
            .rounded_full()
            .text_size(px(METRICS.text_sm))
            .font_weight(FontWeight::MEDIUM)
            .bg(rgba(if stop { theme.error } else { theme.primary }))
            .text_color(rgba(theme.primary_foreground))
            .when(!stop && !can_send, |button| button.opacity(0.5))
            .when(stop || can_send, |button| button.cursor_pointer())
            .child(if stop { "Stop" } else { "Send" })
            .on_click(cx.listener(move |bar, _, _, cx| {
                if stop {
                    let Some(id) = bar.store.read(cx).selected.clone() else {
                        return;
                    };
                    bar.store
                        .update(cx, |store, cx| {
                            store.thread_action(ThreadAction::Stop, id, cx)
                        })
                        .detach();
                } else if can_send {
                    cx.emit(SendClicked);
                }
            }))
            .into_any_element()
    }
}

impl Render for ComposerBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let eff = self.effective(cx);
        let running = self
            .store
            .read(cx)
            .thread
            .as_ref()
            .is_some_and(|thread| thread.active_run_status().is_some());
        let can_send = self.editor.read(cx).can_send();
        let model_ready = eff.selection.is_some();

        let model_button = self.button(
            "composer-model",
            format!("{} ⌄", eff.model_label),
            self.menu == Menu::Model,
            theme,
            |bar, window, cx| {
                if bar.effective(cx).selection.is_some() {
                    bar.open_model_picker(window, cx);
                }
            },
            cx,
        );
        let runtime_button = self.button(
            "composer-runtime",
            format!("{} ⌄", eff.runtime.label()),
            self.menu == Menu::Runtime,
            theme,
            |bar, _, cx| bar.toggle(Menu::Runtime, cx),
            cx,
        );
        let plan_button = eff.show_plan_toggle.then(|| {
            let planning = eff.interaction == super::logic::composer_logic::InteractionMode::Plan;
            self.button(
                "composer-plan",
                if planning { "Plan" } else { "Chat" }.to_owned(),
                planning,
                theme,
                move |bar, _, cx| {
                    let current = bar.effective(cx).interaction;
                    bar.chosen.interaction_mode = Some(current.toggled());
                    cx.notify();
                },
                cx,
            )
        });

        div()
            .flex()
            .items_center()
            .gap(px(BAR.gap))
            .px_1()
            .child(
                div()
                    .relative()
                    .child(model_button)
                    .when(self.menu == Menu::Model && model_ready, |anchor| {
                        anchor.child(self.model_picker(&eff, theme, cx))
                    }),
            )
            .child(
                div()
                    .relative()
                    .child(runtime_button)
                    .when(self.menu == Menu::Runtime, |anchor| {
                        anchor.child(self.runtime_menu(&eff, theme, cx))
                    }),
            )
            .children(plan_button)
            .child(div().flex_1())
            .child(self.primary_action(running, can_send, theme, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::BAR;

    #[test]
    fn the_sizes_are_the_originals() {
        assert_eq!((BAR.send_height, BAR.send_padding), (28., 16.));
        assert_eq!(BAR.picker_height, 86.5 * 4.);
        assert_eq!(BAR.runtime_menu_width, 18. * 16.);
    }
}
