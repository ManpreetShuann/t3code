//! Checkout-scoped Git actions, using the same status and progress frames as
//! GitActionsControl. Auto-pull requires an enabled project and a clean default checkout behind its upstream.
use super::*;
use crate::{
    app::icons::{Icon, icon},
    live::commands::new_id,
    rpc::{RpcError, StreamEvent},
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Pull,
    Commit,
    Push,
    CommitPush,
    CreatePr,
    CommitPushPr,
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Pull => "pull",
            Self::Commit => "commit",
            Self::Push => "push",
            Self::CommitPush => "commit_push",
            Self::CreatePr => "create_pr",
            Self::CommitPushPr => "commit_push_pr",
        }
    }

    fn commits(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }

    fn pr(self) -> bool {
        matches!(self, Self::CreatePr | Self::CommitPushPr)
    }
}

pub(super) struct GitActions {
    open: bool,
    loading: bool,
    progress: Option<String>,
    report: Option<Result<String, String>>,
    status: Option<Value>,
    selected: BTreeSet<String>,
    message: Entity<Composer>,
    base: Entity<Composer>,
    title: Entity<Composer>,
    body: Entity<Composer>,
    pr: bool,
    refresh: Option<Task<()>>,
}

impl GitActions {
    pub(super) fn new(cx: &mut Context<BranchStrip>) -> Self {
        Self {
            open: false,
            loading: false,
            progress: None,
            report: None,
            status: None,
            selected: BTreeSet::new(),
            message: cx.new(|cx| Composer::multiline("Commit message", cx)),
            base: cx.new(|cx| Composer::with_placeholder("Base branch", false, cx)),
            title: cx.new(|cx| Composer::with_placeholder("Pull request title", false, cx)),
            body: cx.new(|cx| Composer::multiline("Description (optional)", cx)),
            pr: false,
            refresh: None,
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.progress.is_some()
    }

    fn lock_fields(&self, pending: bool, cx: &mut Context<BranchStrip>) {
        for field in [&self.message, &self.base, &self.title, &self.body] {
            field.update(cx, |input, cx| input.set_pending(pending, false, cx));
        }
    }

    fn branch(&self) -> Option<&str> {
        self.status.as_ref()?.get("refName")?.as_str()
    }

    fn payload(&self, action: Action, cwd: &str, cx: &gpui::App) -> Result<Value, String> {
        let branch = self.branch().ok_or("Check out a branch first.")?;
        let mut body = json!({"cwd": cwd, "expectedBranch": branch});
        if action != Action::Pull {
            body["action"] = json!(action.name());
            body["actionId"] = json!(new_id());
        }
        if action.commits() {
            let message = self.message.read(cx).draft().trim();
            if message.is_empty() {
                return Err("Enter a commit message.".into());
            }
            if self.selected.is_empty() {
                return Err("Select files to commit.".into());
            }
            if self
                .selected
                .iter()
                .any(|path| path.trim() != path || path.ends_with('/'))
            {
                return Err("Select individual files without leading or trailing spaces.".into());
            }
            body["commitMessage"] = json!(message);
            body["filePaths"] = json!(self.selected);
        }
        if action.pr() {
            let title = self.title.read(cx).draft().trim();
            let base = self.base.read(cx).draft().trim();
            let description = self.body.read(cx).draft().trim();
            if title.is_empty() || base.is_empty() || base == branch {
                return Err(
                    "Choose a different base branch and enter a pull request title.".into(),
                );
            }
            body["prTitle"] = json!(title);
            body["baseBranch"] = json!(base);
            if !description.is_empty() {
                body["prBody"] = json!(description);
            }
        }
        Ok(body)
    }
}

fn detail(error: RpcError) -> String {
    if let RpcError::Failed(value) = &error
        && let Some(text) = value.get("detail").and_then(Value::as_str)
    {
        return text.to_owned();
    }
    error.message()
}

fn result_label(result: &Value) -> String {
    if let Some(url) = result["pr"]["url"].as_str() {
        return format!("Pull request · {url}");
    }
    if result["push"]["status"] == "skipped_up_to_date" {
        return "Already up to date.".into();
    }
    if result["commit"]["status"] == "skipped_no_changes" && result["push"]["status"] != "pushed" {
        return "No changes to commit.".into();
    }
    result["toast"]["title"]
        .as_str()
        .unwrap_or("Git action complete.")
        .to_owned()
}

fn can_auto_pull(status: &Value) -> bool {
    status["isRepo"] == true
        && status["hasUpstream"] == true
        && status["isDefaultRef"] == true
        && status["hasWorkingTreeChanges"] == false
        && status["aheadCount"] == 0
        && status["behindCount"].as_u64().is_some_and(|n| n > 0)
        && status["refName"].as_str().is_some_and(|name| !name.is_empty())
}

impl BranchStrip {
    pub(super) fn auto_pull_enabled(&self, cx: &gpui::App) -> bool {
        let store = self.store.read(cx);
        let project = if let Some(id) = store.selected.as_deref() {
            store.shell.thread(id).and_then(|thread| store.shell.project(&thread.project_id))
        } else if let Some(id) = self.project.as_deref() {
            store.shell.project(id)
        } else {
            store.shell.sidebar().first().map(|group| group.project)
        };
        project.is_some_and(|p| p.auto_pull && p.archived_at.is_none()
            && self.loaded_for.as_deref() == Some(p.workspace_root.as_str()))
    }

    pub(super) fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.read_git_status(true, cx);
    }

    fn read_git_status(&mut self, allow_pull: bool, cx: &mut Context<Self>) {
        let (Some(cwd), Some(client)) = (self.loaded_for.clone(), self.store.read(cx).client())
        else {
            self.git.report = Some(Err("Reconnect to refresh the checkout.".into()));
            cx.notify();
            return;
        };
        self.git.loading = true;
        self.git.refresh = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request("vcs.refreshStatus", json!({"cwd": cwd}))
                .recv()
                .await;
            let _ = this.update(cx, |strip, cx| {
                if strip.loaded_for.as_ref() != Some(&cwd) {
                    return;
                }
                strip.git.loading = false;
                match reply {
                    Ok(status) => {
                        if strip.git.branch() != status["refName"].as_str() {
                            strip.git.selected.clear();
                        }
                        let files = status["workingTree"]["files"].as_array();
                        strip.git.selected.retain(|path| {
                            files.is_some_and(|files| {
                                files.iter().any(|file| file["path"].as_str() == Some(path))
                            })
                        });
                        let pull = allow_pull && can_auto_pull(&status) && strip.auto_pull_enabled(cx);
                        strip.git.status = Some(status);
                        if pull {
                            strip.start_git_action(Action::Pull, true, cx);
                        }
                    }
                    Err(error) => {
                        strip.git.status = None;
                        strip.git.report = Some(Err(detail(error)));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn git_action(&mut self, action: Action, cx: &mut Context<Self>) {
        self.start_git_action(action, false, cx);
    }

    fn start_git_action(&mut self, action: Action, automatic: bool, cx: &mut Context<Self>) {
        if self.git.busy() || self.git.loading || (!automatic && !self.git.open) {
            return;
        }
        let (Some(cwd), Some(client)) = (self.loaded_for.clone(), self.store.read(cx).client())
        else {
            self.git.report = Some(Err("Reconnect before running a Git action.".into()));
            cx.notify();
            return;
        };
        if self.cwd(cx).as_ref() != Some(&cwd) {
            return;
        }
        let mut payload = match self.git.payload(action, &cwd, cx) {
            Ok(payload) => payload,
            Err(error) => {
                self.git.report = Some(Err(error));
                cx.notify();
                return;
            }
        };
        self.git.report = None;
        if automatic {
            payload["automatic"] = json!(true);
        }
        self.git.progress = Some(
            if action == Action::Pull {
                "Pulling…"
            } else {
                "Starting…"
            }
            .into(),
        );
        self.git.lock_fields(true, cx);
        cx.notify();
        // The mutation continues if the popover closes. Never replay writes on reconnect.
        cx.spawn(async move |this, cx| {
            let outcome = if action == Action::Pull {
                client.request("vcs.pull", payload).recv().await.map(|result| {
                    if result["status"] == "skipped_up_to_date" { "Already up to date.".to_owned() }
                    else { format!("Pulled {}", result["upstreamRef"].as_str().unwrap_or("upstream")) }
                }).map_err(detail)
            } else {
                let stream = client.stream("git.runStackedAction", payload);
                loop {
                    match stream.next().await {
                        StreamEvent::Chunk(frame) => match frame["kind"].as_str() {
                            Some("phase_started") => {
                                let label = frame["label"].as_str().unwrap_or("Working…").to_owned();
                                let _ = this.update(cx, |strip, cx| {
                                    if strip.loaded_for.as_ref() == Some(&cwd) && strip.git.busy() {
                                        strip.git.progress = Some(label);
                                        cx.notify();
                                    }
                                });
                            }
                            Some("action_finished") => break Ok(result_label(&frame["result"])),
                            Some("action_failed") => break Err(frame["message"].as_str().unwrap_or("Git action failed.").to_owned()),
                            _ => {}
                        },
                        StreamEvent::End(Err(error)) => break Err(detail(error)),
                        StreamEvent::End(Ok(())) => break Err("The server ended the action without a result. Refresh before retrying.".into()),
                    }
                }
            };
            let _ = this.update(cx, |strip, cx| {
                if strip.loaded_for.as_ref() != Some(&cwd) || !strip.git.busy() { return; }
                strip.git.progress = None;
                strip.git.lock_fields(false, cx);
                if outcome.is_ok() {
                    if action.commits() {
                        strip.git.message.update(cx, |input, cx| input.set_draft("", cx));
                        strip.git.selected.clear();
                    }
                    if action.pr() {
                        strip.git.pr = false;
                        for field in [&strip.git.title, &strip.git.body] {
                            field.update(cx, |input, cx| input.set_draft("", cx));
                        }
                    }
                }
                strip.git.report = Some(outcome);
                strip.read_git_status(false, cx);
                strip.reload(Some(cwd), cx);
            });
        }).detach();
    }

    pub(super) fn git_control(&self, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let label = self.git.progress.clone().unwrap_or_else(|| "Git".into());
        div()
            .relative()
            .child(
                div()
                    .id("git-actions")
                    .flex()
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .px_2()
                    .h(px(28.))
                    .rounded(px(METRICS.radius_md))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .hover(|s| s.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
                    .child(icon(Icon::GitBranch, 14., theme.icon_muted))
                    .child(label)
                    .child(icon(Icon::ChevronDown, 13., theme.icon_muted))
                    .on_click(cx.listener(|strip, _, _, cx| {
                        strip.open = false;
                        strip.git.open = !strip.git.open;
                        if strip.git.open && !strip.git.busy() {
                            strip.git.report = None;
                            strip.refresh_git(cx);
                        }
                        cx.notify();
                    })),
            )
            .when(self.git.open, |el| el.child(self.git_panel(theme, cx)))
            .into_any_element()
    }

    fn git_panel(&self, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let git = &self.git;
        let status = git.status.as_ref().unwrap_or(&Value::Null);
        let files = status["workingTree"]["files"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let ready = !git.busy() && !git.loading && git.branch().is_some();
        let count = |key: &str| status[key].as_u64().unwrap_or(0);
        let button = |id: &'static str, label: String, enabled: bool| {
            div()
                .id(id)
                .px_2()
                .h(px(27.))
                .flex()
                .items_center()
                .rounded(px(METRICS.radius_md))
                .bg(rgba(theme.accent))
                .text_size(px(METRICS.text_xs))
                .child(label)
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                })
                .when(!enabled, |el| el.opacity(0.45))
        };
        let action = |name: &'static str, label: &'static str, command: Action| {
            button(name, label.into(), ready).when(ready, |el| {
                el.on_click(cx.listener(move |strip, _, _, cx| strip.git_action(command, cx)))
            })
        };
        let mut panel = div()
            .absolute()
            .bottom(px(32.))
            .right_0()
            .w(px(370.))
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .rounded(px(METRICS.radius_lg))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.popover))
            .shadow_lg()
            .text_color(rgba(theme.popover_foreground))
            .text_size(px(METRICS.text_xs))
            .occlude()
            .on_mouse_down_out(cx.listener(|strip, _, _, cx| {
                strip.git.open = false;
                cx.notify();
            }))
            .on_key_down(cx.listener(|strip, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    strip.git.open = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(Icon::GitBranch, 15., theme.icon_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(
                                git.branch()
                                    .unwrap_or(if git.loading {
                                        "Reading checkout…"
                                    } else {
                                        "No branch"
                                    })
                                    .to_owned(),
                            ),
                    )
                    .child(format!(
                        "↑ {}   ↓ {}",
                        count("aheadCount"),
                        count("behindCount")
                    ))
                    .child(
                        button("git-refresh", "Refresh".into(), !git.busy() && !git.loading)
                            .on_click(cx.listener(|strip, _, _, cx| {
                                if !strip.git.busy() && !strip.git.loading {
                                    strip.git.report = None;
                                    strip.refresh_git(cx);
                                }
                            })),
                    ),
            );
        if git.status.is_some() {
            panel = panel.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(action("git-pull", "Pull", Action::Pull))
                    .child(action("git-push", "Push", Action::Push))
                    .child(
                        button(
                            "git-pr",
                            if git.pr {
                                "Back to commit".into()
                            } else {
                                "Pull request…".into()
                            },
                            !git.busy(),
                        )
                        .on_click(cx.listener(|strip, _, window, cx| {
                            if strip.git.busy() {
                                return;
                            }
                            strip.git.pr = !strip.git.pr;
                            if strip.git.pr {
                                let base = strip
                                    .refs
                                    .iter()
                                    .find(|candidate| candidate.is_default && !candidate.is_remote)
                                    .map(|candidate| candidate.name.clone());
                                if let Some(base) = base
                                    && strip.git.base.read(cx).draft().is_empty()
                                {
                                    strip
                                        .git
                                        .base
                                        .update(cx, |input, cx| input.set_draft(&base, cx));
                                }
                                strip.git.title.read(cx).focus(window);
                            }
                            cx.notify();
                        })),
                    ),
            );
            if files.is_empty() {
                panel = panel.child(
                    div()
                        .text_color(rgba(theme.muted_foreground))
                        .child("No working tree changes"),
                );
            } else {
                let selected = git.selected.len();
                let all = selected == files.len();
                panel = panel
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(format!("{selected} of {} selected", files.len()))
                            .child(
                                button(
                                    "git-select",
                                    if all {
                                        "Clear all".into()
                                    } else {
                                        "Select all".into()
                                    },
                                    ready,
                                )
                                .when(ready, |el| {
                                    el.on_click(cx.listener(move |strip, _, _, cx| {
                                        strip.git.selected.clear();
                                        if !all
                                            && let Some(files) =
                                                strip.git.status.as_ref().and_then(|s| {
                                                    s["workingTree"]["files"].as_array()
                                                })
                                        {
                                            strip.git.selected.extend(files.iter().filter_map(
                                                |f| f["path"].as_str().map(str::to_owned),
                                            ));
                                        }
                                        cx.notify();
                                    }))
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("git-files")
                            .flex()
                            .flex_col()
                            .max_h(px(if git.pr { 95. } else { 165. }))
                            .overflow_y_scroll()
                            .children(files.iter().enumerate().filter_map(|(ix, file)| {
                                let path = file["path"].as_str()?.to_owned();
                                let checked = git.selected.contains(&path);
                                Some(
                                    div()
                                        .id(("git-file", ix))
                                        .flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_2()
                                        .px_1()
                                        .h(px(25.))
                                        .rounded(px(METRICS.radius_sm))
                                        .hover(|s| s.bg(rgba(theme.accent)))
                                        .child(
                                            div()
                                                .size(px(14.))
                                                .rounded(px(3.))
                                                .border_1()
                                                .border_color(rgba(theme.input))
                                                .when(checked, |el| {
                                                    el.bg(rgba(theme.primary)).child(icon(
                                                        Icon::Check,
                                                        12.,
                                                        theme.primary_foreground,
                                                    ))
                                                }),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().truncate().child(path.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_color(rgba(theme.success))
                                                .child(format!("+{}", file["insertions"])),
                                        )
                                        .child(
                                            div()
                                                .text_color(rgba(theme.error))
                                                .child(format!("-{}", file["deletions"])),
                                        )
                                        .when(ready, |el| {
                                            el.cursor_pointer().on_click(cx.listener(
                                                move |strip, _, _, cx| {
                                                    if !strip.git.selected.remove(&path) {
                                                        strip.git.selected.insert(path.clone());
                                                    }
                                                    cx.notify();
                                                },
                                            ))
                                        }),
                                )
                            })),
                    )
                    .child(git.message.clone());
                if !git.pr {
                    panel = panel.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(action("git-commit", "Commit", Action::Commit))
                            .child(action(
                                "git-commit-push",
                                "Commit and push",
                                Action::CommitPush,
                            )),
                    );
                }
            }
            if git.pr {
                panel = panel
                    .child(git.base.clone())
                    .child(git.title.clone())
                    .child(git.body.clone())
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(action(
                                "git-create-pr",
                                "Push and open PR",
                                Action::CreatePr,
                            ))
                            .when(!files.is_empty(), |el| {
                                el.child(action(
                                    "git-commit-pr",
                                    "Commit, push and open PR",
                                    Action::CommitPushPr,
                                ))
                            }),
                    );
            }
        }
        if let Some(progress) = &git.progress {
            panel = panel.child(
                div()
                    .text_color(rgba(theme.muted_foreground))
                    .child(progress.clone()),
            );
        }
        if let Some(report) = &git.report {
            let (text, color) = match report {
                Ok(text) => (text, theme.success),
                Err(text) => (text, theme.error),
            };
            panel = panel.child(
                div()
                    .id("git-report")
                    .max_h(px(80.))
                    .overflow_y_scroll()
                    .text_color(rgba(color))
                    .child(text.clone()),
            );
        }
        deferred(panel).with_priority(1).into_any_element()
    }
}

#[test]
fn automatic_pull_needs_a_clean_default_branch_behind_its_upstream() {
    let good = json!({"refName":"main","hasUpstream":true,"isDefaultRef":true,"isRepo":true,
        "hasWorkingTreeChanges":false,"aheadCount":0,"behindCount":1});
    assert!(can_auto_pull(&good));
    for (field,value) in [("isDefaultRef",json!(false)),("hasUpstream",json!(false)),
        ("hasWorkingTreeChanges",json!(true)),("behindCount",json!(0)),("aheadCount",json!(1)),("refName",Value::Null)] {
        let mut blocked = good.clone();
        blocked[field] = value;
        assert!(!can_auto_pull(&blocked));
    }
}
