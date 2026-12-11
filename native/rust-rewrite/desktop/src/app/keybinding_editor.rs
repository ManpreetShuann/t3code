//! The live keybindings editor, after `KeybindingsSettings.tsx`: the server's resolved rules,
//! recorded edits through `server.upsertKeybinding` and removal through `server.removeKeybinding`.
//! What a row holds and what is sent is `logic::keybinding_edit`. Nothing here has been seen on a screen.

use gpui::{
    AnyElement, Context, Entity, FocusHandle, IntoElement, KeyDownEvent, Render, SharedString,
    Subscription, Window, div, prelude::*, px, rgba,
};

use crate::{
    composer::Composer,
    live::{server_config::ServerConfig, store::LiveStore},
};

use super::{
    key_event::{from_gpui, platform},
    logic::keybinding_edit::{self, Row, Source},
    theme::{METRICS, Theme, current},
    widgets,
};

pub(crate) const UPSERT: &str = "server.upsertKeybinding";
pub(crate) const REMOVE: &str = "server.removeKeybinding";

pub(crate) struct KeybindingEditor {
    config: Entity<ServerConfig>,
    search: Entity<Composer>,
    recording: Option<Row>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl KeybindingEditor {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let config = cx.new(|cx| ServerConfig::new(store, cx));
        let search = cx.new(|cx| Composer::with_placeholder("Search keybindings", true, cx));
        let subscriptions = vec![
            cx.observe(&config, |_, _, cx| cx.notify()),
            cx.observe(&search, |_, _, cx| cx.notify()),
        ];
        Self {
            config,
            search,
            recording: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(row) = self.recording.clone() else {
            return;
        };
        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            self.recording = None;
            cx.notify();
            return;
        }
        let Some(key) = keybinding_edit::keybinding_from_event(&from_gpui(event), platform()) else {
            return;
        };
        let payload = keybinding_edit::upsert_payload(&row.command, &key, &row.when, Some(&row));
        self.config
            .update(cx, |config, cx| config.edit_keybinding(UPSERT, payload, cx));
        self.recording = None;
        cx.notify();
    }

    fn row(&self, row: Row, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let recording = self.recording.as_ref() == Some(&row);
        let id = format!("{}-{}-{}", row.command, row.key, row.when);
        let edit = row.clone();
        let remove = keybinding_edit::target(&row);
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(METRICS.text_sm)).child(row.command.clone()))
                    .when(!row.when.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.muted_foreground))
                                .child(format!("when {}", row.when)),
                        )
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("edit-{id}")))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(METRICS.radius_md))
                    .border_1()
                    .border_color(rgba(if recording { theme.ring } else { theme.border }))
                    .text_size(px(METRICS.text_xs))
                    .child(if recording {
                        "Press shortcut…".to_owned()
                    } else {
                        row.key.clone()
                    })
                    .on_click(cx.listener(move |editor, _, window, cx| {
                        editor.recording = Some(edit.clone());
                        window.focus(&editor.focus);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .w(px(56.))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(match row.source {
                        Source::Default => "Default",
                        Source::Custom => "Custom",
                        Source::Project => "Project",
                    }),
            )
            .child(
                div()
                    .id(SharedString::from(format!("remove-{id}")))
                    .cursor_pointer()
                    .px_2()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .hover(|style| style.text_color(rgba(theme.foreground)))
                    .child("Remove")
                    .on_click(cx.listener(move |editor, _, _, cx| {
                        let payload = remove.clone();
                        editor
                            .config
                            .update(cx, |config, cx| config.edit_keybinding(REMOVE, payload, cx));
                    })),
            )
            .into_any_element()
    }
}

impl Render for KeybindingEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let (rules, error) = {
            let config = self.config.read(cx);
            (config.snapshot.rules.clone(), config.error.clone())
        };
        let all = keybinding_edit::rows(&rules);
        let query = self.search.read(cx).draft().to_owned();
        let visible: Vec<Row> = keybinding_edit::filter_rows(&all, &query)
            .into_iter()
            .cloned()
            .collect();
        let empty = visible.is_empty();
        let mut sections = vec![
            widgets::settings_section(
                theme,
                "Keybindings",
                vec![
                    div().px_4().py_3().child(self.search.clone()).into_any_element(),
                    div()
                        .when_some(error, |el, error| {
                            el.px_4().py_2().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error_foreground)).child(error)
                        })
                        .into_any_element(),
                ],
            )
            .into_any_element(),
        ];
        let rows: Vec<AnyElement> = visible
            .into_iter()
            .map(|row| self.row(row, theme, cx))
            .collect();
        sections.push(
            widgets::settings_section(
                theme,
                if empty { "No keybindings match your search." } else { "Shortcuts" },
                rows,
            )
            .into_any_element(),
        );
        div()
            .id("keybinding-editor")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|editor, event: &KeyDownEvent, _, cx| {
                editor.key_down(event, cx);
            }))
            .child(widgets::settings_page(theme, sections))
    }
}
