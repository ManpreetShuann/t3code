//! The branch strip under the composer, after `BranchToolbar.tsx` and
//! `BranchPicker.tsx`: the checkout's branch, and a picker over the project's
//! refs that checks one out with `vcs.switchRef`.
//!
//! Not ported: New worktree mode and worktree launch, other machines, pull
//! request checkout and creating a ref. A ref that lives in another worktree is
//! listed but not selectable. Nothing here has been seen on a screen.

use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, KeyDownEvent, Render, Subscription,
    Task, Window, deferred, div, prelude::*, px, rgba,
};
use serde_json::{Value, json};

use crate::{composer::Composer, live::store::LiveStore};

use super::{
    logic::branch_toolbar::{
        Ref, dedupe_remote_branches_with_local_matches, resolve_local_checkout_branch_mismatch,
        should_include_branch_picker_item, EnvMode,
    },
    theme::{METRICS, Theme, current},
};

/// `BranchToolbar.tsx`: the picker lists at most this many refs per read.
const REF_LIMIT: u64 = 100;
const PICKER_WIDTH: f32 = 320.;
const PICKER_MAX_HEIGHT: f32 = 288.;

pub(crate) struct BranchStrip {
    store: Entity<LiveStore>,
    search: Entity<Composer>,
    project: Option<String>,
    loaded_for: Option<String>,
    refs: Vec<Ref>,
    is_repo: bool,
    open: bool,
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
            project: None,
            loaded_for: None,
            refs: Vec::new(),
            is_repo: false,
            open: false,
            notice: None,
            task: None,
            _subscriptions: subscriptions,
        };
        strip.reload_if_moved(cx);
        strip
    }

    pub(crate) fn set_project(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        self.project = project;
        self.reload_if_moved(cx);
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
                .or_else(|| store.shell.projects().first().map(|project| project.id.clone()))?;
            store.shell.project(&id).map(|project| project.workspace_root.clone())
        })
    }

    fn reload_if_moved(&mut self, cx: &mut Context<Self>) {
        let cwd = self.cwd(cx);
        if cwd != self.loaded_for {
            self.reload(cwd, cx);
        }
    }

    fn reload(&mut self, cwd: Option<String>, cx: &mut Context<Self>) {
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

    fn picker(&self, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let query = self.search.read(cx).draft().to_owned();
        let normalized = query.trim().to_lowercase();
        let visible: Vec<Ref> = dedupe_remote_branches_with_local_matches(&self.refs)
            .into_iter()
            .filter(|candidate| should_include_branch_picker_item(&candidate.name, &normalized, None, None))
            .collect();
        let rows = visible.into_iter().enumerate().map(|(index, candidate)| {
            let elsewhere = candidate.worktree_path.is_some() && !candidate.current;
            let target = candidate.clone();
            div()
                .id(("branch-ref", index))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py(px(6.))
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(if elsewhere {
                    theme.muted_foreground
                } else {
                    theme.foreground
                }))
                .when(candidate.current, |row| row.bg(rgba(theme.accent)))
                .when(!elsewhere, |row| {
                    row.hover(|row| row.bg(rgba(theme.accent))).cursor_pointer()
                })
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
                .children(candidate.current.then(|| div().child("✓")))
                .on_click(cx.listener(move |strip, _, _, cx| {
                    if !elsewhere && !target.current {
                        strip.checkout(target.clone(), cx);
                    }
                }))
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
}

impl Render for BranchStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_repo {
            return div().into_any_element();
        }
        let theme = current(cx);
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
        let label = self.current_branch().unwrap_or("Select ref").to_owned();
        let mismatch = resolve_local_checkout_branch_mismatch(
            EnvMode::Local,
            worktree.as_deref(),
            selected_branch.as_deref(),
            self.current_branch(),
        );
        let focus_search = self.open;
        let button = div()
            .id("branch-trigger")
            .flex()
            .items_center()
            .gap_1()
            .h(px(28.))
            .px_2()
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_xs))
            .text_color(rgba(theme.muted_foreground))
            .hover(|button| button.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
            .cursor_pointer()
            .child(format!("⎇ {label} ⌄"))
            .on_click(cx.listener(move |strip, _, window, cx| {
                strip.open = !strip.open;
                if strip.open {
                    strip.search.update(cx, |search, cx| {
                        search.set_draft("", cx);
                        search.focus(window);
                    });
                }
                cx.notify();
            }));
        let _ = (window, focus_search);
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_1()
            .child(
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(if worktree.is_some() {
                        "Current worktree"
                    } else {
                        EnvMode::Local.label()
                    }),
            )
            .child(div().relative().child(button).when(self.open, |anchor| {
                anchor.child(self.picker(theme, cx))
            }))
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
            .into_any_element()
    }
}
