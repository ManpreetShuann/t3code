//! The live chat: the main area and the sidebar's thread list, drawn from the
//! `LiveStore` that follows the real server.
//!
use super::icons::{Icon, icon};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, KeyDownEvent, Render,
    Subscription, Task, Window, div, prelude::*, px, rgba,
};

use crate::{
    appearance::LAYOUT,
    composer::{Composer, SendRequested},
    live::{
        commands::ThreadAction,
        server_config::ServerConfig,
        shell::ThreadEntry,
        store::{LiveStore, Status},
    },
};

use super::{
    chat::transcript::Transcript,
    command_palette::{CommandPalette, Run},
    composer_bar::{ComposerBar, ProjectChosen, SendClicked},
    key_event,
    logic::{keybindings::resolve_command, pairing_copy, palette::Action},
    screens,
    theme::{self, METRICS, Theme},
    widgets,
};

/// Asks the shell to open a settings page, by the screen's id.
pub(crate) struct OpenSettingsRequested(pub(crate) String);

impl EventEmitter<OpenSettingsRequested> for LiveMain {}
pub(crate) struct ToggleSidebar;
impl EventEmitter<ToggleSidebar> for LiveMain {}
pub(crate) struct AddProjectRequested;
impl EventEmitter<AddProjectRequested> for LiveMain {}

fn settings_pages() -> Vec<(&'static str, &'static str)> {
    use crate::app::Screen;
    vec![
        (screens::settings_general::View::TITLE, screens::settings_general::View::ID),
        (screens::settings_providers::View::TITLE, screens::settings_providers::View::ID),
        (screens::settings_appearance::View::TITLE, screens::settings_appearance::View::ID),
        (screens::settings_keybindings::View::TITLE, screens::settings_keybindings::View::ID),
        (screens::settings_source_control::View::TITLE, screens::settings_source_control::View::ID),
        (screens::settings_worktrees::View::TITLE, screens::settings_worktrees::View::ID),
        (screens::settings_connections::View::TITLE, screens::settings_connections::View::ID),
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
    renaming: Option<String>,
    actions_for: Option<String>,
    confirming_delete: bool,
    /// Where a first message goes while no thread is open.
    compose_project: Option<String>,
    transcript: Entity<Transcript>,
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
            cx.new(|cx| Composer::with_placeholder(pairing_copy::PLACEHOLDER, false, cx));
        let rename = cx.new(|cx| Composer::with_placeholder("Thread title", false, cx));
        let transcript = cx.new(|cx| Transcript::new(store.clone(), cx));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&chat, |view, _, _: &SendRequested, cx| view.send_from_enter(cx)),
            cx.subscribe(&bar, |view, _, SendClicked(delivery): &SendClicked, cx| view.send(*delivery, cx)),
            cx.subscribe(&bar, |view, _, ProjectChosen(id): &ProjectChosen, _| view.compose_project = Some(id.clone())),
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
            renaming: None,
            actions_for: None,
            confirming_delete: false,
            compose_project: None,
            transcript,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn focus_chat(&self, window: &mut Window, cx: &gpui::App) {
        self.chat.read(cx).focus(window);
    }

    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette.read(cx).is_open() {
            self.palette.update(cx, |palette, cx| palette.toggle(window, cx));
        }
    }

    fn run_palette(&mut self, action: &Action, cx: &mut Context<Self>) {
        match action {
            Action::NewThread { project_id } => self.start_thread_in(project_id.clone(), cx),
            Action::OpenMessage { thread_id, message_id, query } => {
                self.compose_project = None;
                self.store.update(cx, |store, cx| store.select_thread(thread_id.clone(), cx));
                self.transcript.update(cx, |view, cx| view.show_match(thread_id, message_id, query, cx));
            }
            Action::OpenThread { thread_id } => {
                self.compose_project = None;
                self.store
                    .update(cx, |store, cx| store.select_thread(thread_id.clone(), cx));
            }
            Action::OpenSettings { screen_id } => cx.emit(OpenSettingsRequested(screen_id.clone())),
        }
    }

    pub(crate) fn terminal_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.transcript.read(cx).terminal_focused(window, cx)
    }

    /// An app-wide shortcut from the keybinding rules. True when one ran.
    pub(crate) fn handle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key == "escape" && self.transcript.update(cx, |view, cx| view.close_find(cx)) {
            self.focus_chat(window, cx);
            return true;
        }
        if event.keystroke.key == "escape" && (self.actions_for.is_some() || self.renaming.is_some()) {
            self.actions_for = None;
            self.renaming = None;
            self.confirming_delete = false;
            self.focus_chat(window, cx);
            cx.notify();
            return true;
        }
        let rules = self.config.read(cx).snapshot.rules.clone();
        let context = key_event::base_context()
            .with("editableFocus", true)
            .with("composerFocus", self.chat.read(cx).is_focused(window))
            .with("terminalFocus", self.transcript.read(cx).terminal_focused(window, cx))
            .with("rightPanelOpen", self.transcript.read(cx).panel_open(cx));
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
            "thread.steerQueuedMessage" => self.transcript.update(cx, |view, cx| view.send_next_queued(event.is_held, cx)),
            "thread.editQueuedMessage" => self.transcript.update(cx, |view, cx| view.edit_last_queued(window, cx)),
            "navigation.back" | "navigation.forward" =>
                self.store.update(cx, |store, cx| store.navigate(command == "navigation.forward", cx)),
            "composer.mode" | "composer.workspace" | "composer.branch" | "composer.previousWorktree" =>
                self.bar.update(cx, |bar, cx| bar.shortcut(&command, window, cx)),
            "projectSearch.toggle" => {
                self.palette.update(cx, |palette, cx| palette.toggle_messages(window, cx));
                true
            }
            "commandPalette.toggle" => {
                self.palette.update(cx, |palette, cx| palette.toggle(window, cx));
                true
            }
            "chat.find" if self.store.read(cx).selected.is_some() => {
                self.transcript.update(cx, |view, cx| view.open_find(window, cx));
                true
            }
            "sidebar.toggle" => {
                cx.emit(ToggleSidebar);
                true
            }
            "modelPicker.toggle" => {
                self.bar.update(cx, |bar, cx| bar.open_model_picker(window, cx));
                true
            }
            "terminal.split" | "terminal.splitVertical" | "terminal.new" | "terminal.close" | "terminal.next" | "terminal.previous"
            | "terminal.toggle" | "diff.toggle" | "rightPanel.toggle" | "rightPanel.close"
            | "rightPanel.toggleMaximized" | "filePicker.toggle" | "rightPanel.new" => {
                if self.store.read(cx).thread.is_none() { return false; }
                let handled = self.transcript.update(cx, |view, cx| view.panel_command(&command, window, cx));
                if handled && !self.transcript.read(cx).panel_open(cx) { self.focus_chat(window, cx); }
                handled
            }
            "chat.new" | "chat.newLocal" => {
                let store = self.store.read(cx);
                let current = store.selected.as_deref().and_then(|id| store.shell.thread(id))
                    .map(|entry| entry.project_id.clone());
                let Some(project) = current.or_else(|| self.project_for_new_thread(cx)) else {
                    cx.emit(AddProjectRequested);
                    return true;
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
        self.renaming = None;
        self.store.update(cx, |store, cx| store.clear_selection(cx));
        cx.notify();
    }

    fn project_for_new_thread(&self, cx: &Context<Self>) -> Option<String> {
        let store = self.store.read(cx);
        // The create response can precede its shell update. Never send a
        // draft to a different project while the requested one is loading.
        if let Some(id) = &self.compose_project {
            return store.shell.project(id)
                .filter(|project| project.archived_at.is_none())
                .map(|project| project.id.clone());
        }
        store.shell.sidebar().first().map(|group| group.project.id.clone())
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

    fn send_from_enter(&mut self, cx: &mut Context<Self>) {
        let running = self
            .store
            .read(cx)
            .thread
            .as_ref()
            .is_some_and(|thread| thread.active_run_status().is_some());
        self.send(crate::app::logic::attachments::delivery_for_enter(running), cx);
    }

    fn send(&mut self, delivery: crate::app::logic::attachments::Delivery, cx: &mut Context<Self>) {
        if self.bar.update(cx, |bar, cx| bar.consume_local_command(cx)) { return; }
        if !self.chat.read(cx).can_send() {
            return;
        }
        let text = self.chat.read(cx).draft().to_owned();
        let project = self.project_for_new_thread(cx);
        if self.store.read(cx).selected.is_none() && project.is_none() {
            self.store.update(cx, |store, cx| {
                store.notice = Some("Choose an available project before sending.".into());
                cx.notify();
            });
            return;
        }
        if !self.bar.read(cx).workspace_ready(cx) {
            self.store.update(cx, |store, cx| {
                store.notice = Some("Choose a base branch for the new worktree or switch to Local.".into());
                cx.notify();
            });
            return;
        }
        let mut options = self.bar.read(cx).options_for_send(cx);
        options.delivery = delivery;
        let draft_key = self.bar.read(cx).draft_key();
        let submitted = text.clone();
        let files: Vec<_> = options.attachments.iter().map(|item| item.key).collect();
        let task = self.store.update(cx, |store, cx| {
            if store.selected.is_some() {
                store.send_composed(text, options, cx)
            } else if let Some(project) = project {
                store.new_thread_composed(project, text, options, cx)
            } else {
                Task::ready(Err("Add a project to the server first.".to_owned()))
            }
        });
        self.chat.update(cx, |input, cx| input.set_pending(true, false, cx));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                let clear = result.is_ok() && view.bar.update(cx, |bar, cx| {
                    bar.accepted(&draft_key, &submitted, &files, cx)
                });
                view.chat.update(cx, |input, cx| input.set_pending(false, clear, cx));
                if result.is_err() {
                    view.store.update(cx, |store, cx| store.finish(&result, cx));
                }
            });
        }).detach();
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
        if self.renaming.as_ref() != Some(&id) { return; }
        let title = self.rename.read(cx).draft().to_owned();
        let task = self
            .store
            .update(cx, |store, cx| store.rename_thread(id, title, cx));
        self.renaming = None;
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
        self.renaming = self.store.read(cx).selected.clone();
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
        let compact = match id {
            "thread-changes" => Some((Icon::FileDiff, "Changes")),
            "thread-files" => Some((Icon::Files, "Files")),
            "thread-terminal" => Some((Icon::Terminal, "Terminal")),
            "thread-actions" => Some((Icon::Ellipsis, "Thread actions")),
            _ => None,
        };
        div()
            .id(id)
            .cursor_pointer()
            .flex().items_center().h(px(30.)).gap_2().px_2()
            .rounded(px(METRICS.radius_md)).text_size(px(METRICS.text_xs))
            .text_color(rgba(if id == "thread-delete" { theme.error } else { theme.muted_foreground }))
            .hover(|style| style.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
            .active(|s| s.opacity(0.75))
            .when_some(compact, |el, (glyph, hint)| el.w(px(30.)).px_0().justify_center()
                .tooltip(move |_, cx| cx.new(|_| widgets::Hint(hint)).into())
                .child(icon(glyph, 16., theme.icon_muted)))
            .when(compact.is_none(), |el| el.child(label.to_owned()))
            .on_click(cx.listener(move |view, _, window, cx| on_click(view, window, cx)))
            .into_any_element()
    }

    fn pairing_prompt(
        &self,
        reason: &str,
        _origin: &str,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let note = |text: &str| {
            div()
                .w_full()
                .rounded(px(METRICS.radius_md))
                .border_1()
                .border_color(rgba(theme.border))
                .px_3()
                .py_3()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .child(text.to_owned())
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(px(520.))
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(METRICS.text_lg))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(pairing_copy::TITLE),
                            )
                            .child(
                                div()
                                    .text_size(px(METRICS.text_sm))
                                    .text_color(rgba(theme.muted_foreground))
                                    .child(pairing_copy::DESCRIPTION),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(METRICS.text_sm))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(pairing_copy::LABEL),
                            )
                            .child(self.pairing.clone()),
                    )
                    .when(pairing_copy::is_failure(reason), |column| {
                        column.child(
                            div()
                                .w_full()
                                .rounded(px(METRICS.radius_md))
                                .border_1()
                                .border_color(rgba(theme.error))
                                .bg(rgba(theme.error_surface))
                                .px_3()
                                .py_2()
                                .text_size(px(METRICS.text_sm))
                                .text_color(rgba(theme.error))
                                .child(reason.to_owned()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("pair-submit")
                                    .cursor_pointer()
                                    .child(widgets::button(theme, pairing_copy::SUBMIT, true))
                                    .on_click(cx.listener(|view, _, _, cx| view.pair(cx))),
                            )
                            .child(
                                div()
                                    .id("pair-reload")
                                    .cursor_pointer()
                                    .child(widgets::button(theme, pairing_copy::RELOAD, false))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.store.update(cx, |store, cx| store.restart(cx));
                                    })),
                            ),
                    )
                    .child(note(pairing_copy::METHODS)),
            )
            .into_any_element()
    }

    fn header(&self, entry: &ThreadEntry, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let pinned = entry.is_pinned();
        let expanded = self.actions_for.as_deref() == Some(entry.id.as_str());
        let thread_id = entry.id.clone();
        let title = entry.title.clone();
        let (connected, reconnecting) = {
            let store = self.store.read(cx);
            (matches!(store.status, Status::Connected), matches!(store.status, Status::Reconnecting { .. }))
        };
        let dot = if connected {
            theme.success
        } else if reconnecting {
            theme.warning
        } else {
            theme.error
        };
        let branch = entry
            .raw
            .get("branch")
            .and_then(|branch| branch.as_str())
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned);
        let has_changes = self.transcript.read(cx).has_changes(cx);
        let toolbar = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(px(LAYOUT.topbar_height))
            .px(px(LAYOUT.header_gutter))
            .border_b_1()
            .border_color(rgba(theme.border))
            .children([false, true].into_iter().map(|forward| {
                let enabled = self.store.read(cx).can_navigate(forward);
                div().id(if forward { "thread-forward" } else { "thread-back" })
                    .flex().items_center().justify_center().size(px(23.)).rounded(px(6.))
                    .when(!enabled, |button| button.opacity(0.35))
                    .when(enabled, |button| button.cursor_pointer().hover(|s| s.bg(rgba(theme.accent)))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.store.update(cx, |store, cx| store.navigate(forward, cx));
                        })))
                    .child(icon(if forward { Icon::ChevronRight } else { Icon::ChevronLeft }, 15., theme.icon_muted))
            }))
            .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(rgba(dot)))
            .child(if self.renaming.as_deref() == Some(entry.id.as_str()) {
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
            .children(branch.map(|branch| {
                div()
                    .px_2()
                    .rounded(px(METRICS.radius_sm))
                    .border_1()
                    .border_color(rgba(theme.border))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .flex().items_center().gap_1().max_w(px(155.)).overflow_hidden()
                    .child(icon(Icon::GitBranch, 13., theme.icon_muted)).child(branch)
            }))
            .child(
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(entry.status.clone()),
            )
            .children(has_changes.then(|| {
                self.action_button(
                    "thread-changes",
                    "Changes",
                    theme,
                    |view, _, cx| {
                        view.transcript.update(cx, |transcript, cx| transcript.open_thread_diff(cx));
                    },
                    cx,
                )
            }))
            .children(has_changes.then(|| {
                self.action_button(
                    "thread-files",
                    "Files",
                    theme,
                    |view, window, cx| view.transcript.update(cx, |transcript, cx| transcript.open_files(window, cx)),
                    cx,
                )
            }))
            .children(has_changes.then(|| {
                self.action_button(
                    "thread-terminal",
                    "Terminal",
                    theme,
                    |view, window, cx| view.transcript.update(cx, |transcript, cx| transcript.open_terminal(window, cx)),
                    cx,
                )
            }))
            .child(self.action_button("thread-actions", if expanded { "Close" } else { "More…" }, theme,
                move |view, _, cx| {
                    view.confirming_delete = false;
                    view.actions_for = (!expanded).then(|| thread_id.clone());
                    cx.notify();
                }, cx));
        div().flex().flex_col().flex_shrink_0().child(toolbar)
            .when(expanded, |header| header.child(
                div().flex().items_center().justify_end().gap_1().px_3().py_1()
                    .bg(rgba(theme.card)).border_b_1().border_color(rgba(theme.border))
            .child(self.action_button("thread-find", "Find", theme, |view, window, cx| {
                view.actions_for = None;
                view.transcript.update(cx, |t, cx| t.open_find(window, cx));
            }, cx))
            .child(self.action_button(
                "thread-rename",
                "Rename",
                theme,
                move |view, window, cx| { view.actions_for = None; view.start_rename(&title, window, cx); },
                cx,
            ))
            .child(self.action_button(
                "thread-pin",
                if pinned { "Unpin" } else { "Pin" },
                theme,
                move |view, _, cx| {
                    view.actions_for = None;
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
                |view, _, cx| { view.actions_for = None; view.act(ThreadAction::Archive, cx); },
                cx,
            ))
            .child(self.action_button(
                "thread-delete",
                if self.confirming_delete { "Delete permanently" } else { "Delete" },
                theme,
                |view, _, cx| {
                    if view.confirming_delete {
                        view.actions_for = None;
                        view.delete(cx);
                    }
                    view.confirming_delete = !view.confirming_delete;
                    cx.notify();
                },
                cx,
            ))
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
        let (status, origin, notice, selected, entry, has_project) = {
            let store = self.store.read(cx);
            let entry = store
                .selected
                .as_deref()
                .and_then(|id| store.shell.thread(id))
                .cloned();
            (
                store.status.clone(),
                store.origin.clone(),
                store.notice.clone(),
                store.selected.clone(),
                entry,
                store.shell.projects().iter().any(|p| p.archived_at.is_none()),
            )
        };
        if self.renaming != selected { self.renaming = None; }
        if self.actions_for != selected {
            self.actions_for = None;
            self.confirming_delete = false;
        }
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
        if !has_project && selected.is_none() && matches!(status, Status::Connected) {
            return root.child(self.palette.clone()).child(
                div().flex().flex_col().flex_1().items_center().justify_center().gap_1()
                    .pt(px(LAYOUT.topbar_height))
                    .child(div().text_size(px(30.)).line_height(px(36.)).font_weight(FontWeight::BOLD)
                        .child("What should we work on?"))
                    .child(div().text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground))
                        .child("Add a project to start your first thread."))
                    .child(div().id("welcome-project").cursor_pointer().mt(px(24.))
                        .flex().items_center().gap_1().h(px(28.)).px(px(9.)).rounded(px(METRICS.radius_md))
                        .bg(rgba(theme.primary)).text_color(rgba(theme.primary_foreground))
                        .text_size(px(METRICS.text_sm)).font_weight(FontWeight::MEDIUM)
                        .hover(|s| s.opacity(0.9)).active(|s|s.opacity(0.78))
                        .child(icon(Icon::Plus, 16., theme.primary_foreground)).child("Add project")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AddProjectRequested))))
                    .children(notice.map(|text| div().text_color(rgba(theme.error)).child(text)))
            );
        }
        let device = crate::app::client_settings::current(cx);
        let width = match device.values()["chatWidth"].as_str() {
            Some("wide") => Some(1152.),
            Some("full") => None,
            _ => Some(LAYOUT.lane_max),
        };
        let header = match (&selected, &entry) {
            (Some(_), Some(entry)) => Some(self.header(entry, theme, cx)),
            _ => None,
        };
        root.child(self.palette.clone())
            .children(banner)
            .children(header)
            .child(self.transcript.clone())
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
                    .items_center()
                    .child(div().w_full().when_some(width, |el,w| el.max_w(px(w))).child(self.bar.clone())),
            )
            .when(selected.is_none() && has_project, |col| col.child(div().flex_1().min_h_0()))
    }
}
