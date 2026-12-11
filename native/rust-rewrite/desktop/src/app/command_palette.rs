//! The command palette overlay, after `CommandPalette.tsx`.
//!
//! Which groups and rows it shows, and how a query filters them, are
//! `logic::palette`. This file gathers the live threads and projects into
//! that shape and draws the rows. Nothing here has been seen on a screen.

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, KeyDownEvent, Render,
    Subscription, Window, deferred, div, prelude::*, px, rgba,
};

use crate::{
    composer::{Composer, SendRequested},
    live::{server_config::ServerConfig, store::LiveStore},
};

use super::{
    key_event::{base_context, platform},
    logic::{
        keybindings::shortcut_label_for_command,
        palette::{
            self, Action, Group, ProjectInfo, RECENT_THREAD_LIMIT, Row, SearchInput, ThreadInfo,
        },
    },
    theme::{METRICS, Theme, current},
};

/// `CommandPalette.tsx` `CommandDialogPopup`: `max-w-xl`, and the list is capped at 18rem.
pub(crate) struct Layout {
    pub(crate) width: f32,
    pub(crate) top: f32,
    pub(crate) list_height: f32,
    pub(crate) backdrop: u32,
}

pub(crate) const LAYOUT: Layout = Layout {
    width: 576.,
    top: 96.,
    list_height: 288.,
    backdrop: 0x00000052,
};

pub(crate) struct Run(pub(crate) Action);

pub(crate) struct CommandPalette {
    store: Entity<LiveStore>,
    config: Entity<ServerConfig>,
    search: Entity<Composer>,
    settings_pages: Vec<(&'static str, &'static str)>,
    open: bool,
    highlighted: usize,
    message_query: String,
    message_hits: Vec<palette::Item>,
    message_task: Option<gpui::Task<()>>,
    message_error: bool,
    messages_only: bool,
    scroll: gpui::ScrollHandle,
    reveal: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Run> for CommandPalette {}

struct Data {
    root: Vec<Group>,
    projects: Vec<palette::Item>,
    threads: Vec<palette::Item>,
    settings: Vec<palette::Item>,
}

impl CommandPalette {
    pub(crate) fn new(
        store: Entity<LiveStore>,
        config: Entity<ServerConfig>,
        settings_pages: Vec<(&'static str, &'static str)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| Composer::with_placeholder("Search commands, threads and projects…", true, cx));
        let subscriptions = vec![
            cx.observe(&search, |palette, _, cx| {
                palette.highlighted = 0;
                palette.reveal = true;
                palette.search_messages(cx);
                cx.notify();
            }),
            cx.observe(&store, |palette, _, cx| {
                if palette.open {
                    cx.notify();
                }
            }),
            cx.subscribe(&search, |palette, _, _: &SendRequested, cx| palette.run_highlighted(cx)),
        ];
        Self {
            store,
            config,
            search,
            settings_pages,
            open: false,
            highlighted: 0,
            message_query: String::new(),
            message_hits: Vec::new(),
            message_task: None,
            message_error: false,
            messages_only: false,
            scroll: gpui::ScrollHandle::new(),
            reveal: false,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open { self.close(cx); return; }
        self.open = true;
        if self.open {
            self.highlighted = 0;
            self.search.update(cx, |search, cx| {
                search.set_draft("", cx);
                search.focus(window);
            });
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.message_query.clear();
        self.message_task = None;
        self.message_error = false;
        self.message_hits.clear();
        self.messages_only = false;
        cx.notify();
    }

    pub(crate) fn toggle_messages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open && self.messages_only {
            self.close(cx);
            return;
        }
        if !self.open { self.toggle(window, cx); }
        self.messages_only = true;
        self.reveal = true;
        self.highlighted = 0;
        cx.notify();
    }

    fn search_messages(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).draft().trim().to_owned();
        if !self.open || self.message_query == query { return; }
        self.message_task = None;
        self.message_hits.clear();
        self.message_error = false;
        self.message_query = query.clone();
        if query.chars().count() < 2 { return; }
        let Some(client) = self.store.read(cx).client() else {
            self.message_error = true;
            return;
        };
        self.message_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
            let result = client.request("orchestration.searchThreads",
                serde_json::json!({"query": query, "limit": 20})).recv().await;
            let _ = this.update(cx, |view, cx| {
                if !view.open || view.message_query != query { return; }
                view.message_task = None;
                view.message_error = result.is_err();
                if let Ok(response) = result {
                    let shell = &view.store.read(cx).shell;
                    view.message_hits = response["matches"].as_array().into_iter().flatten()
                        .filter_map(|hit| {
                            let thread = shell.thread(hit["threadId"].as_str()?)?;
                            let project = shell.project(&thread.project_id)?;
                            if project.archived_at.is_some() || thread.archived_at.is_some() { return None; }
                            let message = hit["messageId"].as_str()?;
                            Some(palette::Item {
                                value: format!("message-{}-{message}", thread.id),
                                title: hit["snippet"].as_str()?.split_whitespace().collect::<Vec<_>>().join(" "),
                                description: Some(format!("{} · {}", project.title, thread.title)),
                                action: Action::OpenMessage {
                                    thread_id: thread.id.clone(), message_id: message.to_owned(), query: query.clone(),
                                },
                                search_terms: Vec::new(), secondary: false, shortcut_command: None,
                            })
                        }).collect();
                }
                cx.notify();
            });
        }));
    }

    fn data(&self, cx: &gpui::App) -> Data {
        let store = self.store.read(cx);
        let projects: Vec<ProjectInfo> = store
            .shell
            .projects()
            .iter()
            .map(|project| ProjectInfo {
                id: project.id.clone(),
                title: project.title.clone(),
            })
            .collect();
        let title_of = |id: &str| {
            projects
                .iter()
                .find(|project| project.id == id)
                .map(|project| project.title.clone())
        };
        let mut threads: Vec<_> = store.shell.threads().iter().collect();
        threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let infos: Vec<ThreadInfo> = threads
            .iter()
            .map(|thread| ThreadInfo {
                id: thread.id.clone(),
                title: thread.title.clone(),
                project_title: title_of(&thread.project_id),
                branch: thread
                    .raw
                    .get("branch")
                    .and_then(|branch| branch.as_str())
                    .map(str::to_owned),
                is_current: store.selected.as_deref() == Some(thread.id.as_str()),
            })
            .collect();
        let active_project = store
            .selected
            .as_deref()
            .and_then(|id| store.shell.thread(id))
            .map(|thread| thread.project_id.clone())
            .or_else(|| projects.first().map(|project| project.id.clone()));
        let all = palette::thread_items(&infos);
        let recent: Vec<_> = all.iter().take(RECENT_THREAD_LIMIT).cloned().collect();
        Data {
            root: palette::root_groups(
                palette::action_items(&projects, active_project.as_deref()),
                palette::with_jump_shortcuts(recent),
            ),
            projects: palette::project_items(&projects),
            threads: all,
            settings: palette::settings_items(&self.settings_pages),
        }
    }

    fn groups(&self, cx: &gpui::App) -> Vec<Group> {
        let data = self.data(cx);
        let query = self.search.read(cx).draft().to_owned();
        let mut groups = palette::filter_groups(
            &SearchInput {
                root: &data.root,
                projects: &data.projects,
                threads: &data.threads,
                settings: &data.settings,
            },
            &query,
        );
        if self.messages_only { groups.clear(); }
        if !self.message_hits.is_empty() {
            groups.push(Group { value: "messages".into(), label: "Messages".into(), items: self.message_hits.clone() });
        }
        groups
    }

    fn run_highlighted(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let groups = self.groups(cx);
        if let Some(item) = palette::item_at(&groups, self.highlighted) {
            let action = item.action.clone();
            self.close(cx);
            cx.emit(Run(action));
        }
    }

    fn row(&self, row: Row, theme: Theme, cx: &Context<Self>) -> AnyElement {
        match row {
            Row::Label { key, label, first } => div()
                .id(gpui::SharedString::from(key))
                .px_2()
                .pt(px(if first { 4. } else { 8. }))
                .pb_1()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(label)
                .into_any_element(),
            Row::Item { key, item, item_index } => {
                let highlighted = item_index == self.highlighted;
                let hint = item.shortcut_command.and_then(|command| {
                    let config = self.config.read(cx);
                    shortcut_label_for_command(
                        &config.snapshot.rules,
                        command,
                        platform(),
                        &base_context(),
                    )
                });
                let action = item.action.clone();
                div()
                    .id(gpui::SharedString::from(key))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py(px(6.))
                    .rounded(px(METRICS.radius_md))
                    .text_size(px(METRICS.text_sm))
                    .when(highlighted, |row| {
                        row.bg(rgba(theme.accent))
                            .text_color(rgba(theme.accent_foreground))
                    })
                    .cursor_pointer()
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .when(matches!(&action, Action::OpenMessage { .. }), |row| row.flex_col().gap_1())
                            .when(!matches!(&action, Action::OpenMessage { .. }), |row| row.items_center().gap_2())
                            .child(div().truncate().child(item.title.clone()))
                            .children(item.description.clone().map(|description| {
                                div()
                                    .truncate()
                                    .text_size(px(METRICS.text_xs))
                                    .text_color(rgba(theme.muted_foreground))
                                    .child(description)
                            })),
                    )
                    .children(hint.map(|hint| {
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(hint)
                    }))
                    .on_click(cx.listener(move |palette, _, _, cx| {
                        palette.close(cx);
                        cx.emit(Run(action.clone()));
                    }))
                    .into_any_element()
            }
        }
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let theme = current(cx);
        let groups = self.groups(cx);
        let count = palette::item_count(&groups);
        let rows = palette::rows(&groups);
        if std::mem::take(&mut self.reveal) {
            if let Some(index) = rows.iter().position(|row| matches!(row, Row::Item { item_index, .. } if *item_index == self.highlighted)) {
                self.scroll.scroll_to_item(index);
            }
        }
        let rows: Vec<AnyElement> = rows
            .into_iter()
            .map(|row| self.row(row, theme, cx))
            .collect();
        let empty = rows.is_empty();
        let empty_text = if self.message_task.is_some() { "Searching messages…" }
            else if self.message_error { "Message search unavailable." }
            else if self.messages_only && self.message_query.chars().count() < 2 { "Type at least two characters to search messages." }
            else { "No matches." };
        deferred(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(LAYOUT.top))
                .bg(rgba(LAYOUT.backdrop))
                .occlude()
                .on_key_down(cx.listener(move |palette, event: &KeyDownEvent, _, cx| {
                    let handled = match event.keystroke.key.as_str() {
                        "escape" => {
                            palette.close(cx);
                            true
                        }
                        "down" => {
                            palette.reveal = true;
                            palette.highlighted = palette::step(palette.highlighted, count, true);
                            cx.notify();
                            true
                        }
                        "up" => {
                            palette.reveal = true;
                            palette.highlighted = palette::step(palette.highlighted, count, false);
                            cx.notify();
                            true
                        }
                        _ => false,
                    };
                    if handled {
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(LAYOUT.width))
                        .rounded(px(METRICS.radius_xl))
                        .border_1()
                        .border_color(rgba(theme.border))
                        .bg(rgba(theme.popover))
                        .text_color(rgba(theme.popover_foreground))
                        .shadow_lg()
                        .on_mouse_down_out(cx.listener(|palette, _, _, cx| palette.close(cx)))
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .border_b_1()
                                .border_color(rgba(theme.border))
                                .when(self.messages_only, |row| row.child(div().text_size(px(METRICS.text_xs))
                                    .text_color(rgba(theme.primary)).child("Search messages")))
                                .child(self.search.clone()),
                        )
                        .child(
                            div()
                                .id("palette-list")
                                .track_scroll(&self.scroll)
                                .flex()
                                .flex_col()
                                .max_h(px(LAYOUT.list_height))
                                .overflow_y_scroll()
                                .p_1()
                                .children(rows)
                                .when(empty, |list| {
                                    list.child(
                                        div()
                                            .px_2()
                                            .py_3()
                                            .text_size(px(METRICS.text_sm))
                                            .font_weight(FontWeight::NORMAL)
                                            .text_color(rgba(theme.muted_foreground))
                                            .child(empty_text),
                                    )
                                }),
                        ),
                ),
        )
        .with_priority(2)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::LAYOUT;

    #[test]
    fn the_dialog_is_max_w_xl_with_an_eighteen_rem_list() {
        assert_eq!(LAYOUT.width, 36. * 16.);
        assert_eq!(LAYOUT.list_height, 18. * 16.);
    }
}
