//! The chat header's Git actions control (`components/GitActionsControl.tsx`):
//! a quick action button with a menu, a commit dialog with a file picker and
//! an optional feature branch, and the progress and result of
//! `git.runStackedAction` and `vcs.pull`.
//!
//! Gaps: no repository publish flow (the quick action explains instead), no
//! per-file diff preview in the dialog, no commit message generation toggle
//! (an empty message lets the server write one), results show inline rather
//! than as toasts, and the thread's branch is not rewritten after a feature
//! branch is created.

use gpui::{AnyElement, Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div, prelude::*, px, rgba};
use serde_json::{Value, json};

use super::files_panel::workspace_of;
use crate::{
    app::{
        icons::{Icon, icon},
        logic::git_actions::{self as logic, Action, Feed, Outcome, Progress, Quick, Run},
        theme::{self, METRICS, Theme},
        widgets,
    },
    composer::Composer,
    live::{commands::new_id, store::LiveStore},
    rpc::StreamEvent,
};

const WRITE_SCOPE: &str = "source-control:write";

struct Dialog {
    action: Action,
    files: Vec<(String, bool)>,
    feature_branch: bool,
    confirm_default: bool,
}

struct Running {
    label: String,
    progress: Progress,
    _task: Task<()>,
}

pub(crate) struct GitActions {
    store: Entity<LiveStore>,
    cwd: Option<String>,
    feed: Feed,
    watch: Option<Task<()>>,
    open: bool,
    dialog: Option<Dialog>,
    message: Entity<Composer>,
    running: Option<Running>,
    outcome: Option<Outcome>,
    problem: Option<String>,
    _subscription: Subscription,
}

impl GitActions {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| Composer::multiline("Commit message", cx));
        let subscription = cx.observe(&store, |view, _, cx| view.sync(cx));
        let mut view = Self {
            store,
            cwd: None,
            feed: Feed::default(),
            watch: None,
            open: false,
            dialog: None,
            message,
            running: None,
            outcome: None,
            problem: None,
            _subscription: subscription,
        };
        view.sync(cx);
        view
    }

    /// Follow the open thread's checkout.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let (client, cwd) = {
            let store = self.store.read(cx);
            (store.client(), workspace_of(store).map(|(cwd, _)| cwd))
        };
        if cwd == self.cwd {
            return;
        }
        self.cwd = cwd.clone();
        self.feed = Feed::default();
        self.open = false;
        self.dialog = None;
        self.outcome = None;
        self.problem = None;
        self.watch = None;
        let (Some(client), Some(cwd)) = (client, cwd) else {
            cx.notify();
            return;
        };
        let subscription = client.stream("subscribeVcsStatus", json!({"cwd": cwd, "includeRemote": true}));
        self.watch = Some(cx.spawn(async move |view, cx| {
            loop {
                match subscription.next().await {
                    StreamEvent::Chunk(chunk) => {
                        let alive = view.update(cx, |view, cx| {
                            match chunk.as_array() {
                                Some(events) => events.iter().for_each(|event| view.feed.apply(event)),
                                None => view.feed.apply(&chunk),
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    StreamEvent::End(_) => return,
                }
            }
        }));
        cx.notify();
    }

    fn writable(&self, cx: &gpui::App) -> bool {
        self.store.read(cx).client().is_some_and(|client| client.scopes().holds(WRITE_SCOPE))
    }

    fn start(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(status) = self.feed.status() else { return };
        self.open = true;
        self.outcome = None;
        if action.commits() {
            let files = status.files.iter().map(|file| (file.path.clone(), true)).collect();
            self.dialog = Some(Dialog { action, files, feature_branch: false, confirm_default: false });
        } else if logic::needs_default_branch_confirmation(action, status.is_default_ref) {
            self.dialog = Some(Dialog { action, files: Vec::new(), feature_branch: false, confirm_default: true });
        } else {
            self.run(action, false, Vec::new(), String::new(), cx);
        }
        cx.notify();
    }

    fn submit_dialog(&mut self, feature_branch: bool, cx: &mut Context<Self>) {
        let Some(dialog) = self.dialog.take() else { return };
        let message = self.message.read(cx).draft().to_owned();
        let all = dialog.files.len();
        let chosen: Vec<String> = dialog.files.iter().filter(|(_, on)| *on).map(|(path, _)| path.clone()).collect();
        let paths = if chosen.len() == all { Vec::new() } else { chosen };
        self.run(dialog.action, feature_branch, paths, message, cx);
    }

    fn run(&mut self, action: Action, feature_branch: bool, paths: Vec<String>, message: String, cx: &mut Context<Self>) {
        let (Some(client), Some(cwd)) = (self.store.read(cx).client(), self.cwd.clone()) else { return };
        let status = self.feed.status();
        let (thread_id, project_id) = {
            let store = self.store.read(cx);
            let thread = store.selected.as_deref().and_then(|id| store.shell.thread(id));
            (store.selected.clone(), thread.map(|thread| thread.project_id.clone()))
        };
        let action_id = new_id();
        let expected = status.as_ref().and_then(|status| status.ref_name.clone());
        let (tag, payload) = logic::run_request(&Run {
            action_id: &action_id,
            cwd: &cwd,
            action,
            commit_message: &message,
            feature_branch,
            expected_branch: expected.as_deref(),
            file_paths: &paths,
            thread_id: thread_id.as_deref(),
            project_id: project_id.as_deref(),
        });
        let subscription = client.stream(tag, payload);
        self.message.update(cx, |input, cx| input.set_draft("", cx));
        self.problem = None;
        let task = cx.spawn(async move |view, cx| {
            loop {
                match subscription.next().await {
                    StreamEvent::Chunk(chunk) => {
                        let alive = view.update(cx, |view, cx| {
                            if let Some(running) = &mut view.running {
                                match chunk.as_array() {
                                    Some(events) => events.iter().for_each(|event| running.progress.apply(event)),
                                    None => running.progress.apply(&chunk),
                                }
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                    }
                    StreamEvent::End(result) => {
                        let _ = view.update(cx, |view, cx| {
                            let done = view.running.take().and_then(|running| running.progress.done);
                            match (done, result) {
                                (Some(outcome), _) => view.outcome = Some(outcome),
                                (None, Err(error)) => view.outcome = Some(Outcome::Failed(error.message())),
                                (None, Ok(())) => {}
                            }
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        });
        self.running = Some(Running { label: action_label(action).to_owned(), progress: Progress::default(), _task: task });
        cx.notify();
    }

    fn pull(&mut self, cx: &mut Context<Self>) {
        let (Some(client), Some(cwd)) = (self.store.read(cx).client(), self.cwd.clone()) else { return };
        let call = client.request("vcs.pull", json!({"cwd": cwd}));
        let task = cx.spawn(async move |view, cx| {
            let answer = call.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.running = None;
                view.outcome = Some(match answer {
                    Ok(reply) => Outcome::Finished {
                        title: if reply.get("status").and_then(Value::as_str) == Some("skipped_up_to_date") { "Already up to date".into() } else { "Pulled latest changes".into() },
                        description: None,
                        url: None,
                        branch: None,
                    },
                    Err(error) => Outcome::Failed(error.message()),
                });
                cx.notify();
            });
        });
        let (_, _, label) = logic::pull_request();
        let mut progress = Progress::default();
        progress.label = Some(label.to_owned());
        self.running = Some(Running { label: "Pull".into(), progress, _task: task });
        self.open = true;
        self.outcome = None;
        cx.notify();
    }

    fn quick(&mut self, quick: Quick, cx: &mut Context<Self>) {
        match quick {
            Quick::Run(action) => self.start(action, cx),
            Quick::Pull => self.pull(cx),
            Quick::Publish => {
                self.problem = Some("Publishing a repository is not available in this client yet. Add an origin remote and push from a terminal.".into());
                self.open = true;
                cx.notify();
            }
            Quick::Hint(text) => {
                self.problem = Some(text);
                self.open = true;
                cx.notify();
            }
        }
    }
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::Commit => "Commit",
        Action::Push => "Push",
        Action::CreatePr => "Create PR",
        Action::CommitPush => "Commit & push",
        Action::CommitPushPr => "Commit, push & PR",
    }
}

impl GitActions {
    fn button(&self, id: impl Into<SharedString>, label: &str, primary: bool, theme: Theme, on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(id.into())
            .cursor_pointer()
            .child(widgets::button(theme, label, primary))
            .on_click(cx.listener(move |view, _, window, cx| on_click(view, window, cx)))
            .into_any_element()
    }

    fn panel(&mut self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.running.is_some();
        let status = self.feed.status();
        let term = status.as_ref().map_or(logic::Term::Cr, |status| logic::Term::for_provider(status.provider.as_deref()));
        let writable = self.writable(cx);
        let note = |text: String| div().px_3().py_2().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(text).into_any_element();
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(running) = &self.running {
            let mut lines = vec![note(format!("{}: {}", running.label, running.progress.status_line()))];
            if let Some(output) = &running.progress.last_output {
                lines.push(note(output.clone()));
            }
            rows.extend(lines);
        }
        match &self.outcome {
            Some(Outcome::Finished { title, description, url, .. }) => {
                rows.push(div().px_3().py_2().text_size(px(METRICS.text_sm)).text_color(rgba(theme.success)).child(title.clone()).into_any_element());
                if let Some(description) = description {
                    rows.push(note(description.clone()));
                }
                if let Some(url) = url.clone() {
                    rows.push(div().px_3().pb_2().child(self.button("git-open-pr", &format!("Open {}", term.short()), false, theme, move |_, _, cx| cx.open_url(&url), cx)).into_any_element());
                }
            }
            Some(Outcome::Failed(message)) => rows.push(div().px_3().py_2().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message.clone()).into_any_element()),
            None => {}
        }
        if let Some(problem) = &self.problem {
            rows.push(note(problem.clone()));
        }
        if let Some(dialog) = &self.dialog {
            rows.push(self.dialog_rows(dialog, status.as_ref(), term, theme, cx));
        } else if writable {
            for item in logic::menu_items(status.as_ref(), busy) {
                let reason = logic::disabled_reason(&item, status.as_ref(), busy);
                let action = item.action;
                let id = SharedString::from(format!("git-menu-{}", item.id));
                rows.push(
                    div()
                        .id(id)
                        .flex()
                        .flex_col()
                        .px_3()
                        .py_1()
                        .when(!item.disabled, |row| {
                            row.cursor_pointer().hover(move |style| style.bg(rgba(theme.accent))).on_click(cx.listener(move |view, _, _, cx| view.start(action, cx)))
                        })
                        .when(item.disabled, |row| row.opacity(0.5))
                        .child(div().text_size(px(METRICS.text_sm)).child(item.label.clone()))
                        .children(reason.map(|reason| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(reason)))
                        .into_any_element(),
                );
            }
        } else {
            rows.push(note("Changing source control needs the source-control:write scope.".into()));
        }
        div()
            .absolute()
            .top(px(34.))
            .right_0()
            .w(px(320.))
            .occlude()
            .flex()
            .flex_col()
            .py_1()
            .rounded(px(METRICS.radius_lg))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.popover))
            .text_color(rgba(theme.foreground))
            .children(rows)
            .into_any_element()
    }

    fn dialog_rows(&self, dialog: &Dialog, status: Option<&logic::Status>, term: logic::Term, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let branch = status.and_then(|status| status.ref_name.clone()).unwrap_or_default();
        let has_changes = status.is_some_and(|status| status.has_changes);
        let action = dialog.action;
        let mut column = div().flex().flex_col().gap_2().px_3().py_2();
        if dialog.confirm_default {
            let copy = logic::default_branch_copy(action, &branch, action.commits(), term);
            let reason = logic::feature_branch_unavailable(action, &branch, has_changes);
            column = column
                .child(div().text_size(px(METRICS.text_sm)).font_weight(gpui::FontWeight::MEDIUM).child(copy.title))
                .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(copy.description))
                .children(reason.clone().map(|reason| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(reason)))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(self.button("git-cancel", "Cancel", false, theme, |view, _, cx| view.cancel_dialog(cx), cx))
                        .when(reason.is_none(), |row| {
                            row.child(self.button("git-feature-branch", "Create a feature branch", false, theme, |view, _, cx| view.confirm_default(true, cx), cx))
                        })
                        .child(self.button("git-continue", &copy.continue_label, true, theme, |view, _, cx| view.confirm_default(false, cx), cx)),
                );
            return column.into_any_element();
        }
        column = column.child(div().text_size(px(METRICS.text_sm)).font_weight(gpui::FontWeight::MEDIUM).child(format!("{} on {branch}", action_label(action))));
        for (index, (path, on)) in dialog.files.iter().enumerate() {
            let on = *on;
            column = column.child(
                div()
                    .id(SharedString::from(format!("git-file-{index}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| view.toggle_file(index, cx)))
                    .child(div().size(px(12.)).flex_shrink_0().children(on.then(|| icon(Icon::Check, 12., theme.foreground))))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(METRICS.text_xs)).child(path.clone())),
            );
        }
        let selected = dialog.files.iter().any(|(_, on)| *on);
        let unavailable = logic::feature_branch_unavailable(action, &branch, has_changes);
        column = column
            .child(
                div()
                    .rounded(px(METRICS.radius_md))
                    .border_1()
                    .border_color(rgba(theme.border))
                    .px_2()
                    .py_1()
                    .child(self.message.clone()),
            )
            .child(div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("Leave the message empty to have one written for you."))
            .child(
                div()
                    .id("git-feature-toggle")
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(unavailable.is_none(), |row| row.cursor_pointer().on_click(cx.listener(|view, _, _, cx| view.toggle_feature_branch(cx))))
                    .when(unavailable.is_some(), |row| row.opacity(0.5))
                    .child(widgets::switch(theme, dialog.feature_branch))
                    .child(div().text_size(px(METRICS.text_xs)).child("New feature branch")),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(self.button("git-cancel", "Cancel", false, theme, |view, _, cx| view.cancel_dialog(cx), cx))
                    .when(selected || dialog.files.is_empty(), |row| {
                        row.child(self.button("git-submit", action_label(action), true, theme, |view, _, cx| view.submit_with_default_check(cx), cx))
                    }),
            );
        column.into_any_element()
    }

    fn cancel_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        cx.notify();
    }

    fn toggle_file(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some((_, on)) = self.dialog.as_mut().and_then(|dialog| dialog.files.get_mut(index)) {
            *on = !*on;
        }
        cx.notify();
    }

    fn toggle_feature_branch(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.dialog {
            dialog.feature_branch = !dialog.feature_branch;
        }
        cx.notify();
    }

    fn submit_with_default_check(&mut self, cx: &mut Context<Self>) {
        let default_ref = self.feed.status().is_some_and(|status| status.is_default_ref);
        let Some(dialog) = &mut self.dialog else { return };
        if logic::needs_default_branch_confirmation(dialog.action, default_ref) && !dialog.feature_branch && !dialog.confirm_default {
            dialog.confirm_default = true;
            cx.notify();
            return;
        }
        let feature = dialog.feature_branch;
        self.submit_dialog(feature, cx);
    }

    fn confirm_default(&mut self, feature_branch: bool, cx: &mut Context<Self>) {
        if let Some(dialog) = &mut self.dialog {
            dialog.feature_branch = feature_branch;
            dialog.confirm_default = false;
            if dialog.action.commits() {
                self.submit_dialog(feature_branch, cx);
                return;
            }
        }
        if let Some(dialog) = self.dialog.take() {
            self.run(dialog.action, feature_branch, Vec::new(), String::new(), cx);
        }
    }
}

impl Render for GitActions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let status = self.feed.status();
        let Some(status) = status else { return div().into_any_element() };
        let busy = self.running.is_some();
        let quick = logic::quick_action(Some(&status), busy);
        let kind = quick.kind.clone();
        let usable = self.writable(cx) && !quick.disabled;
        div()
            .relative()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("git-quick")
                    .when(usable, |element| element.cursor_pointer().on_click(cx.listener(move |view, _, _, cx| view.quick(kind.clone(), cx))))
                    .when(!usable, |element| element.opacity(0.6).cursor_pointer().on_click(cx.listener({
                        let kind = quick.kind.clone();
                        move |view, _, _, cx| {
                            if let Quick::Hint(_) = kind {
                                view.quick(kind.clone(), cx);
                            }
                        }
                    })))
                    .child(widgets::button(theme, &if busy { "Working\u{2026}".to_owned() } else { quick.label.clone() }, usable && !busy)),
            )
            .child(
                div()
                    .id("git-menu-toggle")
                    .flex()
                    .size(px(28.))
                    .items_center()
                    .justify_center()
                    .rounded(px(METRICS.radius_md))
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgba(theme.accent)))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.open = !view.open;
                        view.problem = None;
                        cx.notify();
                    }))
                    .child(icon(Icon::ChevronDown, 14., theme.muted_foreground)),
            )
            .when(self.open, |element| element.child(gpui::deferred(self.panel(theme, cx)).with_priority(10)))
            .into_any_element()
    }
}
