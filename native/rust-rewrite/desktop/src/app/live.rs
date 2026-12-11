//! The live chat: the main area and the sidebar's thread list, drawn from the
//! `LiveStore` that follows the real server.
//!
//! The original is `ChatView` with the composer under the transcript, and
//! `Sidebar.tsx`'s project and thread list. This is a smaller port of both:
//! text rows, no markdown, diffs or attachments yet. Every state shown here
//! comes from server data; nothing is synthetic. Nothing in this file has been
//! seen on a screen.

use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, Render, Subscription, Task, Window, div,
    prelude::*, px, rgba,
};

use crate::{
    appearance::LAYOUT,
    composer::{Composer, SendRequested},
    live::{
        commands::ThreadAction,
        shell::ThreadEntry,
        store::{LiveStore, Status},
    },
};

use super::{
    chat::transcript::Transcript,
    theme::{self, METRICS, Theme},
    widgets,
};

pub(crate) struct LiveMain {
    store: Entity<LiveStore>,
    chat: Entity<Composer>,
    pairing: Entity<Composer>,
    rename: Entity<Composer>,
    renaming: bool,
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
        let pairing =
            cx.new(|cx| Composer::with_placeholder("Paste the pairing link or code", false, cx));
        let rename = cx.new(|cx| Composer::with_placeholder("Thread title", false, cx));
        let transcript = cx.new(|cx| Transcript::new(store.clone(), cx));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&chat, |view, _, _: &SendRequested, cx| view.send(cx)),
            cx.subscribe(&pairing, |view, _, _: &SendRequested, cx| view.pair(cx)),
            cx.subscribe(&rename, |view, _, _: &SendRequested, cx| {
                view.apply_rename(cx)
            }),
        ];
        Self {
            store,
            chat,
            pairing,
            rename,
            renaming: false,
            compose_project: None,
            transcript,
            _subscriptions: subscriptions,
        }
    }

    /// The sidebar's per-project new-thread button: open the empty composer for it.
    pub(crate) fn start_thread_in(&mut self, project_id: String, cx: &mut Context<Self>) {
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
        let task = self.store.update(cx, |store, cx| {
            if store.selected.is_some() {
                store.send_message(text, cx)
            } else if let Some(project) = project {
                store.new_thread(project, Some(text), cx)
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

    fn header(&self, entry: &ThreadEntry, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let pinned = entry.is_pinned();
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
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .h(px(LAYOUT.topbar_height))
            .px(px(LAYOUT.header_gutter))
            .border_b_1()
            .border_color(rgba(theme.border))
            .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(rgba(dot)))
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
            .children(branch.map(|branch| {
                div()
                    .px_2()
                    .rounded(px(METRICS.radius_sm))
                    .border_1()
                    .border_color(rgba(theme.border))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(branch)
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
                !store.shell.projects().is_empty(),
            )
        };
        let root = div()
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
        let header = match (&selected, &entry) {
            (Some(_), Some(entry)) => Some(self.header(entry, theme, cx)),
            _ => None,
        };
        root.children(banner)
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
                    .p_3()
                    .when(!has_project, |bar| bar.opacity(0.5))
                    .child(self.chat.clone()),
            )
    }
}
