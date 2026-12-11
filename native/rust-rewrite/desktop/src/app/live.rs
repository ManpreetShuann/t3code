//! The live chat: the main area and the sidebar's thread list, drawn from the
//! `LiveStore` that follows the real server.
//!
//! The original is `ChatView` with the composer under the transcript, and
//! `Sidebar.tsx`'s project and thread list. This is a smaller port of both:
//! text rows, no markdown, diffs or attachments yet. Every state shown here
//! comes from server data; nothing is synthetic. Nothing in this file has been
//! seen on a screen.

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, KeyDownEvent, IntoElement, Render, ScrollHandle, Subscription, Task,
    Window, div, prelude::*, px, rgba,
};

use crate::{
    appearance::LAYOUT,
    composer::{Composer, SendRequested},
    live::{
        commands::ThreadAction,
        server_config::ServerConfig,
        shell::ThreadEntry,
        store::{LiveStore, Status},
        thread::{RowKind, TranscriptRow},
    },
};

use super::{
    command_palette::{CommandPalette, Run},
    composer_bar::{ComposerBar, SendClicked},
    key_event,
    logic::{keybindings::resolve_command, palette::Action},
    screens,
    theme::{self, METRICS, Theme},
    widgets,
};

/// Asks the shell to open a settings page, by the screen's id.
pub(crate) struct OpenSettingsRequested(pub(crate) String);

impl EventEmitter<OpenSettingsRequested> for LiveMain {}

fn settings_pages() -> Vec<(&'static str, &'static str)> {
    use crate::app::Screen;
    vec![
        (screens::settings_general::View::TITLE, screens::settings_general::View::ID),
        (screens::settings_appearance::View::TITLE, screens::settings_appearance::View::ID),
        (screens::settings_keybindings::View::TITLE, screens::settings_keybindings::View::ID),
        (screens::settings_source_control::View::TITLE, screens::settings_source_control::View::ID),
        (screens::settings_worktrees::View::TITLE, screens::settings_worktrees::View::ID),
        (screens::settings_maintenance::View::TITLE, screens::settings_maintenance::View::ID),
    ]
}

pub(crate) struct LiveMain {
    store: Entity<LiveStore>,
    chat: Entity<Composer>,
    bar: Entity<ComposerBar>,
    config: Entity<ServerConfig>,
    palette: Entity<CommandPalette>,
    pairing: Entity<Composer>,
    rename: Entity<Composer>,
    renaming: bool,
    /// Where a first message goes while no thread is open.
    compose_project: Option<String>,
    scroll: ScrollHandle,
    shown_rows: usize,
    _subscriptions: Vec<Subscription>,
}

impl LiveMain {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| {
            Composer::project_chat(
                "Ask anything, @tag files/folders, or use / to show available commands",
                cx,
            )
        });
        let config = cx.new(|cx| ServerConfig::new(store.clone(), cx));
        let bar = cx.new(|cx| ComposerBar::new(store.clone(), config.clone(), chat.clone(), cx));
        let palette = cx.new(|cx| {
            CommandPalette::new(store.clone(), config.clone(), settings_pages(), cx)
        });
        let pairing =
            cx.new(|cx| Composer::with_placeholder("Paste the pairing link or code", false, cx));
        let rename = cx.new(|cx| Composer::with_placeholder("Thread title", false, cx));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&chat, |view, _, _: &SendRequested, cx| view.send(cx)),
            cx.subscribe(&bar, |view, _, _: &SendClicked, cx| view.send(cx)),
            cx.subscribe(&palette, |view, _, Run(action): &Run, cx| view.run_palette(action, cx)),
            cx.subscribe(&pairing, |view, _, _: &SendRequested, cx| view.pair(cx)),
            cx.subscribe(&rename, |view, _, _: &SendRequested, cx| {
                view.apply_rename(cx)
            }),
        ];
        Self {
            store,
            chat,
            bar,
            config,
            palette,
            pairing,
            rename,
            renaming: false,
            compose_project: None,
            scroll: ScrollHandle::new(),
            shown_rows: 0,
            _subscriptions: subscriptions,
        }
    }

    fn run_palette(&mut self, action: &Action, cx: &mut Context<Self>) {
        match action {
            Action::NewThread { project_id } => self.start_thread_in(project_id.clone(), cx),
            Action::OpenThread { thread_id } => {
                self.compose_project = None;
                self.store
                    .update(cx, |store, cx| store.select_thread(thread_id.clone(), cx));
            }
            Action::OpenSettings { screen_id } => cx.emit(OpenSettingsRequested(screen_id.clone())),
        }
    }

    /// An app-wide shortcut from the keybinding rules. True when one ran.
    pub(crate) fn handle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let rules = self.config.read(cx).snapshot.rules.clone();
        let context = key_event::base_context().with("editableFocus", true);
        let Some(command) = resolve_command(
            &key_event::from_gpui(event),
            &rules,
            key_event::platform(),
            &context,
            None,
        ) else {
            return false;
        };
        match command.as_str() {
            "commandPalette.toggle" => {
                self.palette.update(cx, |palette, cx| palette.toggle(window, cx));
                true
            }
            "chat.newLocal" => {
                let Some(project) = self.project_for_new_thread(cx) else {
                    return false;
                };
                self.start_thread_in(project, cx);
                self.chat.update(cx, |chat, _| chat.focus(window));
                true
            }
            other => match crate::app::logic::keybindings::thread_jump_index(other) {
                Some(index) => {
                    let id = {
                        let store = self.store.read(cx);
                        store
                            .shell
                            .sidebar()
                            .into_iter()
                            .flat_map(|group| group.threads)
                            .nth(index)
                            .map(|thread| thread.id.clone())
                    };
                    match id {
                        Some(id) => {
                            self.run_palette(&Action::OpenThread { thread_id: id }, cx);
                            true
                        }
                        None => false,
                    }
                }
                None => false,
            },
        }
    }

    /// The sidebar's per-project new-thread button: open the empty composer for it.
    pub(crate) fn start_thread_in(&mut self, project_id: String, cx: &mut Context<Self>) {
        self.bar
            .update(cx, |bar, cx| bar.set_compose_project(Some(project_id.clone()), cx));
        self.compose_project = Some(project_id);
        self.renaming = false;
        self.store.update(cx, |store, cx| store.clear_selection(cx));
        cx.notify();
    }

    fn project_for_new_thread(&self, cx: &Context<Self>) -> Option<String> {
        let store = self.store.read(cx);
        self.compose_project
            .clone()
            .filter(|id| store.shell.project(id).is_some())
            .or_else(|| {
                store
                    .shell
                    .sidebar()
                    .first()
                    .map(|group| group.project.id.clone())
            })
    }

    fn finish(
        &mut self,
        composer: Entity<Composer>,
        task: Task<Result<(), String>>,
        cx: &mut Context<Self>,
    ) {
        composer.update(cx, |input, cx| input.set_pending(true, false, cx));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |_, cx| {
                composer.update(cx, |input, cx| input.set_pending(false, result.is_ok(), cx));
            });
        })
        .detach();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if !self.chat.read(cx).can_send() {
            return;
        }
        let text = self.chat.read(cx).draft().to_owned();
        let project = self.project_for_new_thread(cx);
        let options = self.bar.read(cx).options_for_send(cx);
        self.bar.update(cx, |bar, cx| bar.sent(cx));
        let task = self.store.update(cx, |store, cx| {
            if store.selected.is_some() {
                store.send_composed(text, options, cx)
            } else if let Some(project) = project {
                store.new_thread_composed(project, text, options, cx)
            } else {
                Task::ready(Err("Add a project to the server first.".to_owned()))
            }
        });
        self.finish(self.chat.clone(), task, cx);
    }

    fn pair(&mut self, cx: &mut Context<Self>) {
        let input = self.pairing.read(cx).draft().to_owned();
        self.store
            .update(cx, |store, cx| store.submit_pairing(&input, cx));
        self.pairing
            .update(cx, |input, cx| input.set_pending(false, true, cx));
    }

    fn apply_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.store.read(cx).selected.clone() else {
            return;
        };
        let title = self.rename.read(cx).draft().to_owned();
        let task = self
            .store
            .update(cx, |store, cx| store.rename_thread(id, title, cx));
        self.renaming = false;
        self.finish(self.rename.clone(), task, cx);
        cx.notify();
    }

    fn act(&mut self, action: ThreadAction, cx: &mut Context<Self>) {
        let Some(id) = self.store.read(cx).selected.clone() else {
            return;
        };
        self.store
            .update(cx, |store, cx| store.thread_action(action, id, cx))
            .detach();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.store.read(cx).selected.clone() else {
            return;
        };
        self.store
            .update(cx, |store, cx| store.delete_thread(id, cx))
            .detach();
    }

    fn start_rename(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = true;
        self.rename.update(cx, |input, cx| {
            input.set_draft(title, cx);
            input.focus(window);
        });
        cx.notify();
    }

    fn action_button(
        &self,
        id: &'static str,
        label: &str,
        theme: Theme,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .cursor_pointer()
            .child(widgets::button(theme, label, false))
            .on_click(cx.listener(move |view, _, window, cx| on_click(view, window, cx)))
            .into_any_element()
    }

    fn pairing_prompt(
        &self,
        reason: &str,
        origin: &str,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .px_8()
            .child(
                div()
                    .text_size(px(METRICS.text_lg))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Pair this device"),
            )
            .child(
                div()
                    .max_w(px(520.))
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(theme.muted_foreground))
                    .child(format!(
                        "{reason} The server at {origin} prints a pairing link when it starts."
                    )),
            )
            .child(
                div()
                    .flex()
                    .w(px(520.))
                    .gap_2()
                    .child(self.pairing.clone())
                    .child(
                        div()
                            .id("pair-submit")
                            .cursor_pointer()
                            .child(widgets::button(theme, "Pair", true))
                            .on_click(cx.listener(|view, _, _, cx| view.pair(cx))),
                    ),
            )
            .into_any_element()
    }

    fn message_row(&self, row: &TranscriptRow, theme: Theme) -> AnyElement {
        let text = if row.streaming {
            format!("{}▍", row.text)
        } else {
            row.text.clone()
        };
        match row.kind {
            RowKind::User => div()
                .flex()
                .justify_end()
                .child(
                    div()
                        .max_w(px(560.))
                        .px_3()
                        .py_2()
                        .rounded(px(METRICS.radius_lg))
                        .bg(rgba(theme.message_surface))
                        .text_color(rgba(theme.message_foreground))
                        .text_size(px(METRICS.text_sm))
                        .child(text),
                )
                .into_any_element(),
            RowKind::Assistant => div()
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.foreground))
                .child(text)
                .into_any_element(),
            RowKind::Error => div()
                .px_3()
                .py_2()
                .rounded(px(METRICS.radius_md))
                .bg(rgba(theme.error_surface))
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.error_foreground))
                .child(if text.is_empty() {
                    row.detail
                        .clone()
                        .unwrap_or_else(|| "Something failed.".to_owned())
                } else {
                    text
                })
                .into_any_element(),
            RowKind::Command | RowKind::FileChange => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(format!(
                            "{} ({})",
                            row.item_type.replace('_', " "),
                            row.status
                        )),
                )
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(METRICS.radius_md))
                        .bg(rgba(theme.code_background))
                        .text_color(rgba(theme.code_foreground))
                        .text_size(px(METRICS.text_xs))
                        .child(match &row.detail {
                            Some(detail) if !detail.is_empty() => format!("{text}\n{detail}"),
                            _ => text,
                        }),
                )
                .into_any_element(),
            RowKind::Reasoning | RowKind::Plan | RowKind::Notice | RowKind::Activity => div()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(if text.is_empty() {
                    row.item_type.replace('_', " ")
                } else {
                    text
                })
                .into_any_element(),
        }
    }

    fn header(&self, entry: &ThreadEntry, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let pinned = entry.is_pinned();
        let title = entry.title.clone();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(px(LAYOUT.topbar_height))
            .px(px(LAYOUT.header_gutter))
            .border_b_1()
            .border_color(rgba(theme.border))
            .child(if self.renaming {
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .child(self.rename.clone())
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(px(METRICS.text_sm))
                    .font_weight(FontWeight::MEDIUM)
                    .child(entry.title.clone())
                    .into_any_element()
            })
            .child(
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(entry.status.clone()),
            )
            .child(self.action_button(
                "thread-rename",
                "Rename",
                theme,
                move |view, window, cx| view.start_rename(&title, window, cx),
                cx,
            ))
            .child(self.action_button(
                "thread-pin",
                if pinned { "Unpin" } else { "Pin" },
                theme,
                move |view, _, cx| {
                    view.act(
                        if pinned {
                            ThreadAction::Unpin
                        } else {
                            ThreadAction::Pin
                        },
                        cx,
                    );
                },
                cx,
            ))
            .child(self.action_button(
                "thread-archive",
                "Archive",
                theme,
                |view, _, cx| view.act(ThreadAction::Archive, cx),
                cx,
            ))
            .child(self.action_button(
                "thread-delete",
                "Delete",
                theme,
                |view, _, cx| view.delete(cx),
                cx,
            ))
            .into_any_element()
    }

    fn banner(&self, status: &Status, theme: Theme) -> Option<AnyElement> {
        let text = match status {
            Status::Reconnecting { attempt, reason } => {
                format!("Reconnecting (attempt {attempt}): {reason}")
            }
            _ => return None,
        };
        Some(
            div()
                .px_4()
                .py_1()
                .bg(rgba(theme.warning_surface))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.warning_foreground))
                .child(text)
                .into_any_element(),
        )
    }
}

impl Render for LiveMain {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let (status, origin, notice, selected, entry, rows, working, has_project) = {
            let store = self.store.read(cx);
            let entry = store
                .selected
                .as_deref()
                .and_then(|id| store.shell.thread(id))
                .cloned();
            let rows = store
                .thread
                .as_ref()
                .map(|thread| thread.rows())
                .unwrap_or_default();
            let working = store
                .thread
                .as_ref()
                .and_then(|thread| thread.active_run_status().map(str::to_owned));
            (
                store.status.clone(),
                store.origin.clone(),
                store.notice.clone(),
                store.selected.clone(),
                entry,
                rows,
                working,
                !store.shell.projects().is_empty(),
            )
        };
        let root = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgba(theme.background));
        match &status {
            Status::NeedsPairing(reason) => {
                return root.child(self.pairing_prompt(reason, &origin, theme, cx));
            }
            Status::Starting => {
                return root.child(widgets::empty_hero(
                    theme,
                    "Connecting…",
                    &format!("Reaching {origin}."),
                    Vec::new(),
                ));
            }
            _ => {}
        }
        let banner = self.banner(&status, theme);
        if rows.len() != self.shown_rows {
            self.shown_rows = rows.len();
            self.scroll.scroll_to_bottom();
        }
        let header = match (&selected, &entry) {
            (Some(_), Some(entry)) => Some(self.header(entry, theme, cx)),
            _ => None,
        };
        let empty_message = if selected.is_some() {
            "Send a message to start the conversation."
        } else if has_project {
            "Select a thread in the sidebar, or write the first message of a new one."
        } else {
            "This server has no projects yet."
        };
        root.child(self.palette.clone())
            .children(banner)
            .children(header)
            .child(
                div()
                    .id("live-transcript")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_4()
                    .py_4()
                    .gap_3()
                    .when(rows.is_empty(), |list| {
                        list.child(
                            div()
                                .text_size(px(METRICS.text_sm))
                                .text_color(rgba(theme.muted_foreground))
                                .child(empty_message),
                        )
                    })
                    .children(rows.iter().map(|row| self.message_row(row, theme)))
                    .when_some(working, |list, run| {
                        list.child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.muted_foreground))
                                .child(format!("Run {run}…")),
                        )
                    }),
            )
            .children(notice.map(|notice| {
                div()
                    .px_4()
                    .py_1()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.error))
                    .child(notice)
            }))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .when(!has_project, |bar| bar.opacity(0.5))
                    .child(self.bar.clone()),
            )
    }
}
