//! The branch strip under the composer, after `BranchToolbar.tsx` and
//! `BranchPicker.tsx`: the checkout's branch, and a picker over the project's
//! refs that checks one out with `vcs.switchRef`.
//!
//! With no thread open the strip also chooses where the new thread works: the
//! checkout, or a new worktree cut from the picked base ref (the first message
//! then goes through `orchestration.launchThread`). A pull request reference
//! typed in the picker prepares its branch locally or in a worktree.
//!
//! Not ported: other machines, repository choice for multi-repository
//! worktrees, a previous worktree, and linking the pull request to the thread.
//! A ref that lives in another worktree is listed but not selectable. Nothing
//! here has been seen on a screen.

mod git_actions;
use super::icons::{Icon, icon};

use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, KeyDownEvent, Render, Subscription,
    Task, Window, deferred, div, prelude::*, px, rgba,
};
use serde_json::{Value, json};

use crate::{composer::Composer, live::store::LiveStore};

use super::{
    logic::{
        branch_toolbar::{
            EnvMode, PreviousWorktreeSeed, Ref, dedupe_remote_branches_with_local_matches,
            previous_worktree_label, resolve_previous_worktree_seed,
            resolve_branch_trigger_label, resolve_default_worktree_base_branch,
            resolve_local_checkout_branch_mismatch, sanitize_new_ref_name,
            should_include_branch_picker_item,
        },
        new_thread_workspace::{
            PullRequest, PullRequestMode, Workspace, prepare_pull_request_payload,
            prepared_workspace, resolve_pull_request_payload,
        },
        pull_request_ref::parse_reference,
    },
    theme::{METRICS, Theme, current},
};

/// `BranchToolbar.tsx`: the picker lists at most this many refs per read.
const REF_LIMIT: u64 = 100;
const PICKER_WIDTH: f32 = 320.;
const PICKER_MAX_HEIGHT: f32 = 288.;

/// A pull request reference being resolved and then prepared.
struct PullPrompt {
    reference: String,
    pull: Option<PullRequest>,
    busy: Option<PullRequestMode>,
    error: Option<String>,
}

/// A row of the picker: the pull request typed in, a ref, or a new ref named by the query.
#[derive(Clone)]
enum Row {
    PullRequest(String),
    Ref(Ref),
    Create(String),
}

pub(crate) struct BranchStrip {
    store: Entity<LiveStore>,
    search: Entity<Composer>,
    git: git_actions::GitActions,
    project: Option<String>,
    loaded_for: Option<String>,
    refs: Vec<Ref>,
    is_repo: bool,
    open: bool,
    workspace_open: bool,
    /// With no thread open: the checkout, or a new worktree for the first message.
    env_mode: EnvMode,
    draft_default: Option<(String, bool)>,
    base_ref: Option<Ref>,
    prepared: Option<Workspace>,
    previous: Option<PreviousWorktreeSeed>,
    pull: Option<PullPrompt>,
    notice: Option<String>,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl BranchStrip {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| Composer::with_placeholder("Search refs", true, cx));
        let subscriptions = vec![
            cx.observe(&store, |strip, _, cx| strip.reload_if_moved(cx)),
            cx.observe(&search, |_, _, cx| cx.notify()),
        ];
        let mut strip = Self {
            store,
            search,
            git: git_actions::GitActions::new(cx),
            project: None,
            loaded_for: None,
            refs: Vec::new(),
            is_repo: false,
            open: false,
            workspace_open: false,
            env_mode: EnvMode::Local,
            draft_default: None,
            base_ref: None,
            prepared: None,
            previous: None,
            pull: None,
            notice: None,
            task: None,
            _subscriptions: subscriptions,
        };
        strip.reload_if_moved(cx);
        strip
    }

    pub(crate) fn set_project(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        if self.project != project {
            self.forget_draft_workspace();
        }
        self.project = project;
        self.reload_if_moved(cx);
    }

    fn forget_draft_workspace(&mut self) {
        self.workspace_open = false;
        self.draft_default = None;
        self.env_mode = EnvMode::Local;
        self.base_ref = None;
        self.prepared = None;
        self.previous = None;
        self.pull = None;
    }

    fn drafting(&self, cx: &gpui::App) -> bool {
        self.store.read(cx).selected.is_none()
    }

    /// Never fall back to the local checkout when a worktree was requested.
    pub(crate) fn workspace_ready(&self, cx: &gpui::App) -> bool {
        !self.choosing_base(cx) || self.workspace(cx).is_some()
    }

    /// Where the first message of a new thread should work, when not in the project's checkout.
    pub(crate) fn workspace(&self, cx: &gpui::App) -> Option<Workspace> {
        if !self.drafting(cx) {
            return None;
        }
        if let Some(prepared) = &self.prepared {
            return Some(prepared.clone());
        }
        if self.env_mode != EnvMode::Worktree {
            return None;
        }
        let base = self.base_ref.as_ref().map(|base| base.name.clone()).or_else(|| {
            resolve_default_worktree_base_branch(&self.refs)
        })?;
        let start_from_origin = self.base_ref.as_ref().is_some_and(|base| base.is_remote);
        Some(Workspace::NewWorktree { base_ref: base, start_from_origin })
    }

    /// The checkout the open thread runs in, else the project's root.
    fn cwd(&self, cx: &gpui::App) -> Option<String> {
        let store = self.store.read(cx);
        let thread = store.selected.as_deref().and_then(|id| store.shell.thread(id));
        let worktree = thread
            .and_then(|thread| thread.raw.get("worktreePath"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        worktree.or_else(|| {
            let id = thread
                .map(|thread| thread.project_id.clone())
                .or_else(|| self.project.clone())
                .or_else(|| store.shell.sidebar().first().map(|group| group.project.id.clone()))?;
            store.shell.project(&id).map(|project| project.workspace_root.clone())
        })
    }

    fn reload_if_moved(&mut self, cx: &mut Context<Self>) {
        if !self.drafting(cx) {
            self.forget_draft_workspace();
        } else {
            let shell = &self.store.read(cx).shell;
            let project = match &self.project {
                Some(id) => shell.project(id),
                None => shell.sidebar().first().map(|group| group.project),
            };
            let default = project.map(|p| (p.id.clone(), p.default_env_mode.as_deref() == Some("worktree")));
            // Preserve a manual choice across unrelated shell events.
            if default != self.draft_default {
                self.forget_draft_workspace();
                if default.as_ref().is_some_and(|(_, worktree)| *worktree) {
                    self.env_mode = EnvMode::Worktree;
                }
                self.draft_default = default;
                cx.notify();
            }
        }
        let cwd = self.cwd(cx);
        if cwd != self.loaded_for {
            self.reload(cwd, cx);
            if self.auto_pull_enabled(cx) {
                self.refresh_git(cx);
            }
        }
    }

    fn reload(&mut self, cwd: Option<String>, cx: &mut Context<Self>) {
        if self.loaded_for != cwd {
            self.git = git_actions::GitActions::new(cx);
            self.open = false;
            self.notice = None;
            self.pull = None;
            self.refs.clear();
            self.is_repo = false;
            self.task = None;
        }
        self.loaded_for = cwd.clone();
        let (Some(cwd), Some(client)) = (cwd, self.store.read(cx).client()) else {
            self.refs.clear();
            self.is_repo = false;
            cx.notify();
            return;
        };
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request("vcs.listRefs", json!({"cwd": cwd, "limit": REF_LIMIT}))
                .recv()
                .await;
            let _ = this.update(cx, |strip, cx| {
                if strip.loaded_for.as_deref() != Some(cwd.as_str()) {
                    return;
                }
                match reply {
                    Ok(reply) => {
                        strip.is_repo = reply.get("isRepo").and_then(Value::as_bool).unwrap_or(false);
                        strip.refs = reply
                            .get("refs")
                            .and_then(Value::as_array)
                            .map(|refs| refs.iter().filter_map(Ref::from_json).collect())
                            .unwrap_or_default();
                    }
                    Err(error) => {
                        strip.refs.clear();
                        strip.is_repo = false;
                        strip.notice = Some(error.message());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn checkout(&mut self, target: Ref, cx: &mut Context<Self>) {
        let (Some(cwd), Some(client)) = (self.loaded_for.clone(), self.store.read(cx).client())
        else {
            return;
        };
        self.open = false;
        self.notice = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request("vcs.switchRef", json!({"cwd": cwd, "refName": target.name}))
                .recv()
                .await;
            let _ = this.update(cx, |strip, cx| {
                if let Err(error) = reply {
                    strip.notice = Some(error.message());
                }
                strip.reload(Some(cwd), cx);
            });
        }));
        cx.notify();
    }

    fn current_branch(&self) -> Option<&str> {
        self.refs
            .iter()
            .find(|candidate| candidate.current && !candidate.is_remote)
            .map(|candidate| candidate.name.as_str())
    }

    /// Whether the picker chooses a worktree's base ref instead of checking one out.
    fn choosing_base(&self, cx: &gpui::App) -> bool {
        self.drafting(cx) && self.env_mode == EnvMode::Worktree && self.prepared.is_none()
    }

    fn pick(&mut self, target: Ref, cx: &mut Context<Self>) {
        if self.choosing_base(cx) {
            self.base_ref = Some(target);
            self.open = false;
            cx.notify();
        } else {
            self.checkout(target, cx);
        }
    }

    /// The project's latest other worktree, offered after "New worktree" while drafting.
    fn previous_seed(&self, cx: &gpui::App) -> Option<PreviousWorktreeSeed> {
        let project = self.project.as_deref()?;
        let store = self.store.read(cx);
        let threads: Vec<&Value> = store
            .shell
            .threads()
            .into_iter()
            .filter(|thread| thread.project_id == project)
            .map(|thread| &thread.raw)
            .collect();
        resolve_previous_worktree_seed(&threads, None)
    }

    pub(crate) fn shortcut(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_repo || self.git.busy() || self.pull.is_some() { return false; }
        match command {
            "composer.branch" if self.prepared.is_none() => {
                self.workspace_open = false;
                self.open = !self.open;
                if self.open {
                    self.search.update(cx, |search, cx| {
                        search.set_draft("", cx);
                        search.focus(window);
                    });
                }
                cx.notify();
            }
            "composer.workspace" if self.drafting(cx) => self.cycle_env_mode(cx),
            "composer.previousWorktree" if self.drafting(cx) => {
                let Some(seed) = self.previous_seed(cx) else { return false; };
                self.set_env_mode(EnvMode::Worktree, cx);
                self.prepared = Some(Workspace::ExistingWorktree {
                    path: seed.worktree_path.clone(),
                    branch: seed.branch.clone(),
                });
                self.previous = Some(seed);
            }
            _ => return false,
        }
        true
    }

    fn workspace_menu(&self, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let mut choices = vec![
            (Icon::Folder, EnvMode::Local.label().to_owned(), self.prepared.is_none() && self.env_mode == EnvMode::Local),
            (Icon::FolderGit2, EnvMode::Worktree.label().to_owned(), self.prepared.is_none() && self.env_mode == EnvMode::Worktree),
        ];
        if let Some(seed) = self.previous_seed(cx) {
            choices.push((Icon::FolderOpen, previous_worktree_label(&seed), self.previous.is_some()));
        }
        let rows = choices.into_iter().enumerate().map(|(n,(glyph, label, selected))| {
            div().id(("workspace-choice", n)).flex().items_center().gap_2().px_2().py_1()
                .rounded(px(METRICS.radius_md)).cursor_pointer()
                .hover(|b| b.bg(rgba(theme.accent)))
                .child(icon(glyph, 14., theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when(selected, |row| row.child(icon(Icon::Check, 14., theme.foreground)))
                .on_click(cx.listener(move |strip, _, window, cx| {
                    strip.workspace_open = false;
                    match n {
                        0 => strip.set_env_mode(EnvMode::Local, cx),
                        1 => strip.set_env_mode(EnvMode::Worktree, cx),
                        _ => { strip.shortcut("composer.previousWorktree", window, cx); }
                    }
                    cx.notify();
                }))
        });
        deferred(div().absolute().bottom(px(30.)).left_0().w(px(232.)).p_1()
            .rounded(px(METRICS.radius_lg)).shadow_lg().border_1().border_color(rgba(theme.border))
            .bg(rgba(theme.popover)).text_color(rgba(theme.popover_foreground))
            .text_size(px(METRICS.text_sm)).occlude()
            .on_mouse_down_out(cx.listener(|strip, _, _, cx| {
                strip.workspace_open = false;
                cx.notify();
            }))
            .children(rows)).with_priority(1).into_any_element()
    }

    /// Current checkout, then a new worktree, then the previous one when there is one.
    fn cycle_env_mode(&mut self, cx: &mut Context<Self>) {
        if self.env_mode == EnvMode::Worktree && self.prepared.is_none() {
            if let Some(seed) = self.previous_seed(cx) {
                self.prepared = Some(Workspace::ExistingWorktree {
                    path: seed.worktree_path.clone(),
                    branch: seed.branch.clone(),
                });
                self.previous = Some(seed);
                cx.notify();
                return;
            }
        }
        let next = if self.env_mode == EnvMode::Local { EnvMode::Worktree } else { EnvMode::Local };
        self.set_env_mode(next, cx);
    }

    fn set_env_mode(&mut self, mode: EnvMode, cx: &mut Context<Self>) {
        self.workspace_open = false;
        self.env_mode = mode;
        self.prepared = None;
        self.previous = None;
        self.base_ref = None;
        cx.notify();
    }

    fn create_ref(&mut self, raw: &str, cx: &mut Context<Self>) {
        let name = sanitize_new_ref_name(raw);
        let (Some(cwd), Some(client)) = (self.loaded_for.clone(), self.store.read(cx).client())
        else {
            return;
        };
        if name.is_empty() {
            return;
        }
        self.open = false;
        self.notice = None;
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request(
                    "vcs.createRef",
                    json!({"cwd": cwd, "refName": name, "switchRef": true}),
                )
                .recv()
                .await;
            let _ = this.update(cx, |strip, cx| {
                if let Err(error) = reply {
                    strip.notice = Some(error.message());
                }
                strip.reload(Some(cwd), cx);
            });
        }));
        cx.notify();
    }

    fn start_pull(&mut self, reference: String, cx: &mut Context<Self>) {
        let (Some(cwd), Some(client)) = (self.loaded_for.clone(), self.store.read(cx).client())
        else {
            return;
        };
        self.open = false;
        self.pull = Some(PullPrompt {
            reference: reference.clone(),
            pull: None,
            busy: None,
            error: None,
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request("git.resolvePullRequest", resolve_pull_request_payload(&cwd, &reference))
                .recv()
                .await;
            let _ = this.update(cx, |strip, cx| {
                let Some(prompt) = strip.pull.as_mut().filter(|prompt| prompt.reference == reference)
                else {
                    return;
                };
                match reply {
                    Ok(reply) => match PullRequest::from_reply(&reply) {
                        Some(pull) => prompt.pull = Some(pull),
                        None => prompt.error = Some("The server answered with no pull request.".into()),
                    },
                    Err(error) => prompt.error = Some(error.message()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn prepare_pull(&mut self, mode: PullRequestMode, cx: &mut Context<Self>) {
        let (Some(cwd), Some(client)) = (self.loaded_for.clone(), self.store.read(cx).client())
        else {
            return;
        };
        let Some(prompt) = self.pull.as_mut().filter(|prompt| prompt.busy.is_none()) else {
            return;
        };
        prompt.busy = Some(mode);
        prompt.error = None;
        let reference = prompt.reference.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request(
                    "git.preparePullRequestThread",
                    prepare_pull_request_payload(&cwd, &reference, mode),
                )
                .recv()
                .await;
            let _ = this.update(cx, |strip, cx| {
                match reply {
                    Ok(reply) => {
                        strip.pull = None;
                        if mode == PullRequestMode::Worktree {
                            strip.prepared = prepared_workspace(&reply);
                        }
                        if reply.get("isOnPullRequestHead").and_then(Value::as_bool) == Some(false) {
                            strip.notice = Some(
                                "Local changes kept the checkout from reaching the pull request head."
                                    .into(),
                            );
                        }
                        strip.reload(Some(cwd), cx);
                    }
                    Err(error) => {
                        if let Some(prompt) = strip.pull.as_mut() {
                            prompt.busy = None;
                            prompt.error = Some(error.message());
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn rows(&self, query: &str, cx: &gpui::App) -> Vec<Row> {
        let trimmed = query.trim();
        let normalized = trimmed.to_lowercase();
        let reference = parse_reference(trimmed).filter(|_| self.pull.is_none());
        let listed = dedupe_remote_branches_with_local_matches(&self.refs);
        let new_name = sanitize_new_ref_name(trimmed);
        let can_create = !self.choosing_base(cx)
            && !trimmed.is_empty()
            && !listed.iter().any(|candidate| candidate.name == new_name);
        reference
            .map(Row::PullRequest)
            .into_iter()
            .chain(
                listed
                    .into_iter()
                    .filter(|candidate| {
                        should_include_branch_picker_item(&candidate.name, &normalized, None, None)
                    })
                    .map(Row::Ref),
            )
            .chain(can_create.then(|| Row::Create(trimmed.to_owned())))
            .collect()
    }

    fn picker(&self, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let query = self.search.read(cx).draft().to_owned();
        let rows = self.rows(&query, cx).into_iter().enumerate().map(|(index, row)| {
            let base = div()
                .id(("branch-ref", index))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py(px(6.))
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.foreground));
            match row {
                Row::PullRequest(reference) => base
                    .hover(|row| row.bg(rgba(theme.accent)))
                    .cursor_pointer()
                    .child(icon(Icon::GitPullRequest, 14., theme.muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().child(format!("Checkout pull request {reference}")))
                    .on_click(cx.listener(move |strip, _, _, cx| strip.start_pull(reference.clone(), cx))),
                Row::Create(name) => base
                    .hover(|row| row.bg(rgba(theme.accent)))
                    .cursor_pointer()
                    .child(icon(Icon::Plus, 14., theme.muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().child(format!(
                        "Create new ref \"{}\"",
                        sanitize_new_ref_name(&name)
                    )))
                    .on_click(cx.listener(move |strip, _, _, cx| strip.create_ref(&name, cx))),
                Row::Ref(candidate) => {
                    let elsewhere = candidate.worktree_path.is_some() && !candidate.current;
                    let target = candidate.clone();
                    base.text_color(rgba(if elsewhere {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    }))
                    .when(candidate.current, |row| row.bg(rgba(theme.accent)))
                    .when(!elsewhere, |row| {
                        row.hover(|row| row.bg(rgba(theme.accent))).cursor_pointer()
                    })
                    .child(icon(Icon::GitBranch, 14., theme.muted_foreground))
                    .child(div().flex_1().min_w_0().truncate().child(candidate.name.clone()))
                    .children(candidate.is_default.then(|| {
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child("default")
                    }))
                    .children(elsewhere.then(|| {
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child("in a worktree")
                    }))
                    .children(candidate.current.then(|| icon(Icon::Check, 14., theme.foreground)))
                    .on_click(cx.listener(move |strip, _, _, cx| {
                        if !elsewhere && (!target.current || strip.choosing_base(cx)) {
                            strip.pick(target.clone(), cx);
                        }
                    }))
                }
            }
        });
        deferred(
            div()
                .absolute()
                .bottom(px(32.))
                .left_0()
                .w(px(PICKER_WIDTH))
                .rounded(px(METRICS.radius_lg))
                .border_1()
                .border_color(rgba(theme.border))
                .bg(rgba(theme.popover))
                .text_color(rgba(theme.popover_foreground))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|strip, _, _, cx| {
                    strip.open = false;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|strip, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        strip.open = false;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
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
                        .id("branch-list")
                        .flex()
                        .flex_col()
                        .max_h(px(PICKER_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .p_1()
                        .children(rows),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn pull_prompt(&self, theme: Theme, cx: &Context<Self>) -> Option<AnyElement> {
        let prompt = self.pull.as_ref()?;
        let drafting = self.drafting(cx);
        let action = |id: &'static str, label: &'static str, mode: PullRequestMode| {
            div()
                .id(id)
                .px_2()
                .h(px(24.))
                .flex()
                .items_center()
                .rounded(px(METRICS.radius_md))
                .border_1()
                .border_color(rgba(theme.border))
                .text_size(px(METRICS.text_xs))
                .when(prompt.busy.is_none() && prompt.pull.is_some(), |button| {
                    button.hover(|button| button.bg(rgba(theme.accent))).cursor_pointer()
                })
                .when(prompt.busy == Some(mode), |button| button.bg(rgba(theme.accent)))
                .child(label)
                .on_click(cx.listener(move |strip, _, _, cx| {
                    if strip.pull.as_ref().is_some_and(|prompt| prompt.pull.is_some()) {
                        strip.prepare_pull(mode, cx);
                    }
                }))
        };
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(METRICS.text_xs))
                .child(div().text_color(rgba(theme.foreground)).child(match &prompt.pull {
                    Some(pull) => format!("{} · {}", pull.summary(), pull.route()),
                    None if prompt.error.is_some() => format!("Pull request {}", prompt.reference),
                    None => format!("Resolving {}…", prompt.reference),
                }))
                .child(action("pull-local", "Check out here", PullRequestMode::Local))
                .when(drafting, |row| {
                    row.child(action("pull-worktree", "New worktree", PullRequestMode::Worktree))
                })
                .child(
                    div()
                        .id("pull-cancel")
                        .cursor_pointer()
                        .text_color(rgba(theme.muted_foreground))
                        .child("Cancel")
                        .on_click(cx.listener(|strip, _, _, cx| {
                            strip.pull = None;
                            cx.notify();
                        })),
                )
                .children(prompt.error.clone().map(|error| {
                    div().text_color(rgba(theme.error)).child(error)
                }))
                .into_any_element(),
        )
    }
}

impl Render for BranchStrip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_repo {
            if self.choosing_base(cx) {
                return div().id("fallback-local").text_size(px(METRICS.text_xs))
                    .text_color(rgba(current(cx).muted_foreground)).cursor_pointer()
                    .child("Worktree unavailable · Use local checkout")
                    .on_click(cx.listener(|strip, _, _, cx| strip.set_env_mode(EnvMode::Local, cx)))
                    .into_any_element();
            }
            return div().into_any_element();
        }
        let theme = current(cx);
        let drafting = self.drafting(cx);
        let (selected_branch, worktree) = {
            let store = self.store.read(cx);
            let thread = store.selected.as_deref().and_then(|id| store.shell.thread(id));
            (
                thread
                    .and_then(|thread| thread.raw.get("branch"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                thread
                    .and_then(|thread| thread.raw.get("worktreePath"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            )
        };
        let choosing_base = self.choosing_base(cx);
        let base = self.base_ref.clone().or_else(|| {
            resolve_default_worktree_base_branch(&self.refs).and_then(|name| {
                self.refs.iter().find(|candidate| candidate.name == name).cloned()
            })
        });
        let label = if choosing_base {
            resolve_branch_trigger_label(
                None,
                EnvMode::Worktree,
                base.as_ref().map(|base| base.name.as_str()),
                base.as_ref().map(|base| base.is_remote),
                base.as_ref().is_some_and(|base| base.is_remote),
            )
        } else if let Some(Workspace::ExistingWorktree { branch, .. }) = &self.prepared {
            branch.clone().unwrap_or_else(|| "Select ref".to_owned())
        } else {
            self.current_branch().unwrap_or("Select ref").to_owned()
        };
        let mismatch = resolve_local_checkout_branch_mismatch(
            EnvMode::Local,
            worktree.as_deref(),
            selected_branch.as_deref(),
            self.current_branch(),
        );
        let env_label = if worktree.is_some() {
            "Current worktree".to_owned()
        } else if let Some(seed) = &self.previous {
            previous_worktree_label(seed)
        } else if self.prepared.is_some() {
            "Pull request worktree".to_owned()
        } else {
            self.env_mode.label().to_owned()
        };
        let env_icon = if worktree.is_some() || self.env_mode == EnvMode::Worktree {
            Icon::FolderGit2
        } else {
            Icon::Folder
        };
        let env_button = div()
            .id("env-mode")
            .flex().items_center().gap_1().h(px(24.)).px(px(7.))
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_xs))
            .text_color(rgba(theme.muted_foreground))
            .child(icon(env_icon, 12., theme.muted_foreground))
            .child(div().max_w(px(180.)).truncate().child(env_label))
            .when(drafting, |button| {
                button
                    .when(self.workspace_open, |b| b.bg(rgba(theme.accent)))
                    .hover(|button| button.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
                    .active(|b| b.opacity(0.8))
                    .cursor_pointer()
                    .child(icon(Icon::ChevronDown, 12., theme.muted_foreground))
                    .on_click(cx.listener(|strip, _, _, cx| {
                        strip.open = false;
                        strip.workspace_open = !strip.workspace_open;
                        cx.notify();
                    }))
            });
        let button = div()
            .id("branch-trigger")
            .flex()
            .items_center()
            .gap_1()
            .h(px(24.))
            .px(px(7.))
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_xs))
            .text_color(rgba(theme.muted_foreground))
            .hover(|button| button.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
            .cursor_pointer()
            .when(self.open, |b| b.bg(rgba(theme.accent)))
            .active(|b| b.opacity(0.8))
            .child(icon(Icon::GitBranch, 12., theme.muted_foreground))
            .child(div().truncate().max_w(px(172.)).child(label))
            .child(icon(Icon::ChevronDown, 12., theme.muted_foreground))
            .on_click(cx.listener(move |strip, _, window, cx| {
                strip.shortcut("composer.branch", window, cx);
            }));
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .child(div().relative().child(env_button).when(drafting && self.workspace_open, |anchor| {
                anchor.child(self.workspace_menu(theme, cx))
            }))
            .child(div().relative().child(button).when(self.open, |anchor| {
                anchor.child(self.picker(theme, cx))
            }))
            .children(self.pull_prompt(theme, cx))
            .children(mismatch.map(|(thread, checkout)| {
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.warning_foreground))
                    .child(format!("Thread was on {thread}; checkout is on {checkout}"))
            }))
            .children(self.notice.clone().map(|notice| {
                div()
                    .text_size(px(METRICS.text_xs))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(rgba(theme.error))
                    .child(notice)
            }))
            .child(div().flex_1())
            .when(self.pull.is_none() && self.prepared.is_none() && !choosing_base, |row| {
                row.child(self.git_control(theme, cx))
            })
            .into_any_element()
    }
}
