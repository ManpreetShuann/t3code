//! The diff panel beside the transcript: DiffPanel.tsx's checkpoint scopes.
//!
//! It shows one scope at a time: a single turn (`orchestration.getTurnDiff`),
//! every turn (`getFullThreadDiff`), or git state (`review.getDiffPreview` for
//! uncommitted changes, the branch range or one commit), as stacked or split
//! rows with per-file collapse, line wrapping, a whitespace switch, refresh and
//! a copy-path button. Comparison refs and review comments are not ported.

use std::collections::HashSet;
use super::side_panel::controls::tool;
use crate::app::icons::{Icon, icon};

use gpui::{
    AnyElement, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Task, Window, div, px, rgba,
};
use serde_json::{Value, json};

use crate::{
    app::theme::{self, METRICS, Theme},
    live::store::LiveStore,
};

use super::{
    diff::{self, Change, FileDiff, Line, LineKind},
    style::{self, CODE_SIZE, ChatFonts, with_alpha},
    syntax::{self, SyntaxPalette},
    widgets,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Scope {
    Turn(u64),
    All(u64),
    /// The working tree against HEAD, from `review.getDiffPreview`.
    Uncommitted,
    /// This branch against its base.
    Branch,
    Commit(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Commit {
    pub(crate) sha: String,
    pub(crate) subject: String,
}

pub(crate) fn commits_request(cwd: &str) -> (&'static str, Value) {
    ("review.getBranchCommits", json!({"cwd": cwd}))
}

pub(crate) fn parse_commits(reply: &Value) -> Vec<Commit> {
    reply
        .get("commits")
        .and_then(Value::as_array)
        .map(|commits| {
            commits
                .iter()
                .filter_map(|commit| {
                    Some(Commit {
                        sha: commit.get("sha")?.as_str()?.to_owned(),
                        subject: commit.get("subject").and_then(Value::as_str).unwrap_or("").to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

enum Load {
    Idle,
    Loading,
    Ready(Vec<FileDiff>, DiffSummary),
    Failed(String),
}

#[derive(Debug, PartialEq, Eq)]
struct DiffSummary {
    count: usize,
    additions: u64,
    deletions: u64,
    truncated: bool,
}

impl DiffSummary {
    fn from_reply(reply: &Value, parsed: &[FileDiff]) -> Self {
        let sources = reply["sources"].as_array();
        let truncated = reply["truncated"] == true
            || sources.is_some_and(|rows| rows.iter().any(|row| row["truncated"] == true));
        // A bounded patch may end halfway through a hunk. Use complete Git
        // statistics when available, falling back to parsed lines on older servers.
        let totals = sources.filter(|rows| !rows.is_empty()).and_then(|rows| {
            rows.iter().try_fold((0usize, 0u64, 0u64), |acc, source| {
                source["files"].as_array()?.iter().try_fold(acc, |(count, added, removed), file| {
                    Some((count + 1, added.checked_add(file["additions"].as_u64()?)?,
                        removed.checked_add(file["deletions"].as_u64()?)?))
                })
            })
        });
        let (count, additions, deletions) = totals.unwrap_or_else(|| {
            let (added, removed) = diff::totals(parsed);
            (parsed.len(), u64::from(added), u64::from(removed))
        });
        Self { count, additions, deletions, truncated }
    }
}

/// The request for a scope, as DiffPanel.tsx sends it.
pub(crate) fn request_for(thread_id: &str, cwd: &str, scope: &Scope, ignore_whitespace: bool) -> (&'static str, Value) {
    let mut payload = match scope {
        Scope::Turn(count) => json!({
            "threadId": thread_id,
            "fromTurnCount": count.saturating_sub(1),
            "toTurnCount": count,
        }),
        Scope::All(count) => json!({"threadId": thread_id, "toTurnCount": count}),
        Scope::Uncommitted => json!({"cwd": cwd, "sourceKind": "working-tree"}),
        Scope::Branch => json!({"cwd": cwd, "sourceKind": "branch-range"}),
        Scope::Commit(sha) => json!({"cwd": cwd, "commitSha": sha}),
    };
    if ignore_whitespace {
        payload["ignoreWhitespace"] = json!(true);
    }
    let tag = match scope {
        Scope::Turn(_) => "orchestration.getTurnDiff",
        Scope::All(_) => "orchestration.getFullThreadDiff",
        Scope::Uncommitted | Scope::Branch | Scope::Commit(_) => "review.getDiffPreview",
    };
    (tag, payload)
}

/// The patch text of a reply: the single `diff`, or the repositories' diffs in order.
pub(crate) fn diff_text(reply: &Value) -> String {
    if let Some(sources) = reply.get("sources").and_then(Value::as_array) {
        return sources
            .iter()
            .filter_map(|source| source.get("diff").and_then(Value::as_str))
            .filter(|diff| !diff.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
    }
    let repositories: Vec<&str> = reply
        .get("repositories")
        .and_then(Value::as_array)
        .map(|repositories| {
            repositories
                .iter()
                .filter_map(|repository| repository.get("diff").and_then(Value::as_str))
                .filter(|diff| !diff.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    if repositories.is_empty() {
        reply.get("diff").and_then(Value::as_str).unwrap_or("").to_owned()
    } else {
        repositories.join("\n")
    }
}

pub(crate) struct DiffPanel {
    store: Entity<LiveStore>,
    scope: Option<Scope>,
    load: Load,
    split: bool,
    wrap: bool,
    ignore_whitespace: bool,
    collapsed: HashSet<String>,
    collapse_on_load: bool,
    fetch: Option<Task<()>>,
    commits: Vec<Commit>,
    commits_fetch: Option<Task<()>>,
}

impl DiffPanel {
    pub(crate) fn new(store: Entity<LiveStore>) -> Self {
        Self {
            store,
            scope: None,
            load: Load::Idle,
            split: false,
            wrap: false,
            ignore_whitespace: false,
            collapsed: HashSet::new(),
            collapse_on_load: false,
            fetch: None,
            commits: Vec::new(),
            commits_fetch: None,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.scope.is_some()
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.scope = None;
        self.load = Load::Idle;
        self.fetch = None;
        cx.notify();
    }

    pub(crate) fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }

    pub(crate) fn open(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let settings = crate::app::client_settings::current(cx);
        let values = settings.values();
        if self.scope.is_none() {
            self.split = values.get("diffLayout").and_then(Value::as_str) == Some("split");
            self.ignore_whitespace = values.get("diffIgnoreWhitespace").and_then(Value::as_bool).unwrap_or(true);
        }
        self.collapse_on_load = values.get("diffFilesCollapsed").and_then(Value::as_bool).unwrap_or(true);
        self.scope = Some(scope);
        self.collapsed.clear();
        if self.commits.is_empty() {
            self.load_commits(cx);
        }
        self.refresh(cx);
    }

    fn load_commits(&mut self, cx: &mut Context<Self>) {
        let (client, workspace) = {
            let store = self.store.read(cx);
            (store.client(), super::files_panel::workspace_of(store))
        };
        let (Some(client), Some((cwd, _))) = (client, workspace) else { return };
        let (tag, payload) = commits_request(&cwd);
        self.commits_fetch = Some(cx.spawn(async move |this, cx| {
            if let Ok(reply) = client.request(tag, payload).recv().await {
                let _ = this.update(cx, |panel, cx| {
                    panel.commits = parse_commits(&reply);
                    cx.notify();
                });
            }
        }));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let (client, thread_id, cwd) = {
            let store = self.store.read(cx);
            (store.client(), store.selected.clone(), super::files_panel::workspace_of(store).map(|(cwd, _)| cwd))
        };
        let (Some(client), Some(thread_id)) = (client, thread_id) else {
            self.load = Load::Failed("The server is not connected.".into());
            cx.notify();
            return;
        };
        let (tag, payload) = request_for(&thread_id, &cwd.unwrap_or_default(), &scope, self.ignore_whitespace);
        self.load = Load::Loading;
        self.fetch = Some(cx.spawn(async move |this, cx| {
            let reply = client.request(tag, payload).recv().await;
            let _ = this.update(cx, |panel, cx| {
                if panel.scope.as_ref() != Some(&scope) {
                    return;
                }
                panel.load = match reply {
                    Ok(reply) => {
                        let files = diff::parse(&diff_text(&reply));
                        if std::mem::take(&mut panel.collapse_on_load) {
                            panel.collapsed = files.iter().enumerate().map(|(index, file)| format!("{index}:{}", file.path())).collect();
                        }
                        let summary = DiffSummary::from_reply(&reply, &files);
                        Load::Ready(files, summary)
                    }
                    Err(error) => Load::Failed(error.message()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn turns(&self, cx: &Context<Self>) -> Vec<u64> {
        let mut turns: Vec<u64> = self
            .store
            .read(cx)
            .thread
            .as_ref()
            .map(|thread| {
                thread
                    .checkpoints()
                    .filter(|checkpoint| checkpoint.get("status").and_then(Value::as_str) == Some("ready"))
                    .filter_map(|checkpoint| checkpoint.get("appRunOrdinal").and_then(Value::as_u64))
                    .collect()
            })
            .unwrap_or_default();
        turns.sort_unstable();
        turns.dedup();
        turns
    }

    fn chip(&self, id: &'static str, label: String, active: bool, theme: Theme, scope: Scope, cx: &mut Context<Self>) -> AnyElement {
        widgets::ghost(SharedString::from(format!("{id}-{label}")), &label, theme)
            .flex_shrink_0().whitespace_nowrap().when_active(active, theme)
            .on_click(cx.listener(move |panel, _, _, cx| panel.open(scope.clone(), cx)))
            .into_any_element()
    }

    fn toggle(
        &self,
        id: &'static str,
        label: &str,
        on: bool,
        theme: Theme,
        cx: &mut Context<Self>,
        flip: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let glyph = match id {
            "diff-stacked" => Icon::Rows3,
            "diff-split" => Icon::Columns2,
            "diff-wrap" => Icon::TextWrap,
            "diff-whitespace" => Icon::Pilcrow,
            "diff-fold" if label == "Expand all files" => Icon::ChevronsUpDown,
            "diff-fold" => Icon::ChevronsDownUp,
            _ => Icon::RefreshCw,
        };
        tool(id, label, glyph, theme, on, id == "diff-refresh" && matches!(self.load, Load::Loading))
            .on_click(cx.listener(move |panel, _, _, cx| flip(panel, cx)))
            .into_any_element()
    }

    fn file(&self, index: usize, file: &FileDiff, theme: Theme, dark: bool, fonts: &ChatFonts, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("{index}:{}", file.path());
        let collapsed = self.collapsed.contains(&key);
        let colors = style::diff_colors(&theme, dark);
        let toggle_key = key.clone();
        let tag = match file.change {
            Change::Added => "added",
            Change::Deleted => "deleted",
            Change::Renamed => "renamed",
            Change::Modified => "",
        };
        let header = div()
            .id(SharedString::from(format!("diff-file-{key}")))
            .flex()
            .items_center()
            .gap_2()
            .h(px(32.))
            .px(px(12.))
            .cursor_pointer()
            .bg(rgba(theme.card))
            .on_click(cx.listener(move |panel, _, _, cx| {
                if !panel.collapsed.remove(&toggle_key) {
                    panel.collapsed.insert(toggle_key.clone());
                }
                cx.notify();
            }))
            .child(icon(if collapsed { Icon::ChevronRight } else { Icon::ChevronDown }, 14., theme.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .font_family(fonts.mono.clone())
                    .text_size(px(METRICS.text_xs))
                    .child(if file.change == Change::Renamed {
                        format!("{} \u{2192} {}", file.old_path, file.new_path)
                    } else {
                        file.path().to_owned()
                    }),
            )
            .children((!tag.is_empty()).then(|| {
                div().text_size(px(METRICS.text_2xs)).text_color(rgba(theme.muted_foreground)).child(tag)
            }))
            .child(div().text_size(px(METRICS.text_2xs)).text_color(rgba(colors.add_text)).child(format!("+{}", file.additions)))
            .child(div().text_size(px(METRICS.text_2xs)).text_color(rgba(colors.delete_text)).child(format!("\u{2212}{}", file.deletions)))
            .child(widgets::copy_button(format!("diff-copy-{key}"), file.path().to_owned(), theme, window, cx));
        let mut body = div().flex().flex_col();
        if !collapsed {
            if file.binary {
                body = body.child(note(theme, "Binary file not shown."));
            } else if file.hunks.is_empty() {
                body = body.child(note(theme, "No textual changes."));
            }
            let extension = file.path().rsplit_once('.').map_or("", |(_, extension)| extension);
            for hunk in &file.hunks {
                body = body.child(
                    div()
                        .px(px(12.))
                        .py(px(2.))
                        .font_family(fonts.mono.clone())
                        .text_size(px(METRICS.text_2xs))
                        .text_color(rgba(theme.muted_foreground))
                        .bg(rgba(with_alpha(theme.info, 0.08)))
                        .child(hunk.header.clone()),
                );
                if self.split {
                    for row in diff::split_rows(hunk) {
                        body = body.child(
                            div()
                                .flex()
                                .child(half(row.left.as_ref(), true, extension, theme, dark, fonts, self.wrap))
                                .child(half(row.right.as_ref(), false, extension, theme, dark, fonts, self.wrap)),
                        );
                    }
                } else {
                    for line in &hunk.lines {
                        body = body.child(stacked(line, extension, theme, dark, fonts, self.wrap));
                    }
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(rgba(theme.border))
            .child(header)
            .child(body)
            .into_any_element()
    }
}

fn note(theme: Theme, text: &str) -> AnyElement {
    div()
        .px(px(12.))
        .py(px(8.))
        .text_size(px(METRICS.text_xs))
        .text_color(rgba(theme.muted_foreground))
        .child(text.to_owned())
        .into_any_element()
}

trait WhenActive {
    fn when_active(self, active: bool, theme: Theme) -> Self;
}

impl WhenActive for gpui::Stateful<gpui::Div> {
    fn when_active(self, active: bool, theme: Theme) -> Self {
        if active {
            self.bg(rgba(theme.accent)).text_color(rgba(theme.foreground))
        } else {
            self
        }
    }
}

fn line_background(kind: LineKind, theme: &Theme, dark: bool) -> Option<u32> {
    let colors = style::diff_colors(theme, dark);
    match kind {
        LineKind::Add => Some(colors.add_background),
        LineKind::Delete => Some(colors.delete_background),
        LineKind::Context | LineKind::Note => None,
    }
}

fn code(line: &Line, extension: &str, theme: Theme, dark: bool, fonts: &ChatFonts, wrap: bool) -> AnyElement {
    let palette = SyntaxPalette::for_dark(dark);
    let runs = super::markdown_view::code_runs(extension, &line.text, &palette, dark);
    let mut position = 0;
    let mut spans = div()
        .flex_1()
        .min_w_0()
        .font_family(fonts.mono.clone())
        .text_size(px(CODE_SIZE))
        .line_height(px(20.))
        .text_color(rgba(if line.kind == LineKind::Note { theme.muted_foreground } else { palette.foreground }));
    if !wrap {
        spans = spans.whitespace_nowrap().overflow_hidden();
    }
    let mut highlights = Vec::new();
    for (len, color) in runs {
        highlights.push((position..position + len, gpui::HighlightStyle { color: Some(rgba(color).into()), ..Default::default() }));
        position += len;
    }
    spans
        .child(gpui::StyledText::new(line.text.clone()).with_highlights(highlights))
        .into_any_element()
}

fn number(value: Option<u32>, theme: Theme, fonts: &ChatFonts) -> AnyElement {
    div()
        .w(px(44.))
        .flex_shrink_0()
        .pr(px(8.))
        .flex()
        .justify_end()
        .font_family(fonts.mono.clone())
        .text_size(px(METRICS.text_2xs))
        .line_height(px(20.))
        .text_color(rgba(theme.muted_foreground))
        .child(value.map_or(String::new(), |value| value.to_string()))
        .into_any_element()
}

fn sign(kind: LineKind) -> &'static str {
    match kind {
        LineKind::Add => "+",
        LineKind::Delete => "\u{2212}",
        LineKind::Context | LineKind::Note => " ",
    }
}

fn stacked(line: &Line, extension: &str, theme: Theme, dark: bool, fonts: &ChatFonts, wrap: bool) -> AnyElement {
    let row = div()
        .flex()
        .items_start()
        .child(number(line.old_number, theme, fonts))
        .child(number(line.new_number, theme, fonts))
        .child(div().w(px(14.)).flex_shrink_0().font_family(fonts.mono.clone()).text_size(px(CODE_SIZE)).line_height(px(20.)).text_color(rgba(theme.muted_foreground)).child(sign(line.kind)))
        .child(code(line, extension, theme, dark, fonts, wrap));
    match line_background(line.kind, &theme, dark) {
        Some(background) => row.bg(rgba(background)),
        None => row,
    }
    .into_any_element()
}

fn half(line: Option<&Line>, left: bool, extension: &str, theme: Theme, dark: bool, fonts: &ChatFonts, wrap: bool) -> AnyElement {
    let side = div().flex().items_start().flex_1().min_w_0().overflow_hidden();
    let Some(line) = line else {
        return side.into_any_element();
    };
    let row = side
        .child(number(if left { line.old_number } else { line.new_number }, theme, fonts))
        .child(code(line, extension, theme, dark, fonts, wrap));
    match line_background(line.kind, &theme, dark) {
        Some(background) => row.bg(rgba(background)),
        None => row,
    }
    .into_any_element()
}

impl Render for DiffPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let dark = style::is_dark(&theme);
        let fonts = style::fonts(cx);
        let turns = self.turns(cx);
        let latest = turns.last().copied();
        let scope = self.scope.clone();
        let mut chips: Vec<AnyElement> = Vec::new();
        chips.push(self.chip("diff-scope", "Uncommitted".into(), scope == Some(Scope::Uncommitted), theme, Scope::Uncommitted, cx));
        chips.push(self.chip("diff-scope", "Branch".into(), scope == Some(Scope::Branch), theme, Scope::Branch, cx));
        if let Some(latest) = latest {
            chips.push(self.chip("diff-scope", "All turns".into(), matches!(scope, Some(Scope::All(_))), theme, Scope::All(latest), cx));
        }
        for turn in turns.iter().rev().take(8) {
            chips.push(self.chip("diff-scope", format!("Turn {turn}"), scope == Some(Scope::Turn(*turn)), theme, Scope::Turn(*turn), cx));
        }
        let commit_chips: Vec<AnyElement> = self
            .commits
            .clone()
            .into_iter()
            .take(8)
            .map(|commit| {
                let label = format!("{} {}", commit.sha.chars().take(7).collect::<String>(), commit.subject);
                let active = scope == Some(Scope::Commit(commit.sha.clone()));
                self.chip("diff-commit", label, active, theme, Scope::Commit(commit.sha), cx)
            })
            .collect();
        let mut controls = vec![self.toggle("diff-refresh", "Refresh diff", false, theme, cx, |panel, cx| panel.refresh(cx))];
        if let Load::Ready(files, _) = &self.load {
            if !files.is_empty() {
                let all = files.iter().enumerate().all(|(i, file)| self.collapsed.contains(&format!("{i}:{}", file.path())));
                controls.push(self.toggle("diff-fold", if all { "Expand all files" } else { "Collapse all files" }, false, theme, cx, move |panel, cx| {
                    if let Load::Ready(files, _) = &panel.load {
                        panel.collapsed.clear();
                        if !all {
                            panel.collapsed.extend(files.iter().enumerate().map(|(i, file)| format!("{i}:{}", file.path())));
                        }
                        cx.notify();
                    }
                }));
            }
        }
        controls.extend([
            self.toggle("diff-stacked", "Stacked view", !self.split, theme, cx, |panel, cx| {
                panel.split = false;
                cx.notify();
            }),
            self.toggle("diff-split", "Split view", self.split, theme, cx, |panel, cx| {
                panel.split = true;
                cx.notify();
            }),
            self.toggle("diff-wrap", "Wrap lines", self.wrap, theme, cx, |panel, cx| {
                panel.wrap = !panel.wrap;
                cx.notify();
            }),
            self.toggle("diff-whitespace", "Hide whitespace", self.ignore_whitespace, theme, cx, |panel, cx| {
                panel.ignore_whitespace = !panel.ignore_whitespace;
                panel.refresh(cx);
            }),
        ]);
        let content: AnyElement = match &self.load {
            Load::Idle | Load::Loading => note(theme, "Loading diff\u{2026}"),
            Load::Failed(message) => div()
                .px(px(12.))
                .py(px(8.))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.error))
                .child(message.clone())
                .into_any_element(),
            Load::Ready(files, stats) if files.is_empty() && stats.count == 0 && !stats.truncated => note(theme, "No net changes in this selection."),
            Load::Ready(files, stats) => {
                let DiffSummary { count, additions, deletions, .. } = *stats;
                let summary = div()
                    .flex()
                    .gap_2()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(format!("{} {}", count, if count == 1 { "file changed" } else { "files changed" }))
                    .child(div().text_color(rgba(theme.success)).child(format!("+{additions}")))
                    .child(div().text_color(rgba(theme.error)).child(format!("\u{2212}{deletions}")));
                let mut column = div().flex().flex_col().child(summary);
                if stats.truncated {
                    column = column.child(note(theme, "Partial preview. Some changes are omitted."));
                } else if files.is_empty() {
                    column = column.child(note(theme, "No patch available for these files."));
                }
                for (index, file) in files.iter().enumerate() {
                    column = column.child(self.file(index, file, theme, dark, &fonts, window, cx));
                }
                column.into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgba(theme.background))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(8.))
                    .border_b_1()
                    .border_color(rgba(theme.border))
                    .child(div().flex().items_center().gap_1().min_w_0()
                        .child(div().id("diff-scope-scroll").flex().flex_1().min_w_0().overflow_x_scroll().gap(px(2.)).children(chips))
                        .child(div().flex().flex_shrink_0().gap(px(2.)).children(controls)))
                    .children((!commit_chips.is_empty()).then(|| div().id("diff-commit-scroll").flex().min_w_0().overflow_x_scroll().gap(px(2.)).children(commit_chips))),
            )
            .child(div().id("diff-scroll").flex_1().min_h_0().overflow_y_scroll().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_diffs_against_the_turn_before_and_all_turns_against_the_start() {
        let (tag, body) = request_for("t1", "/w", &Scope::Turn(3), false);
        assert_eq!(tag, "orchestration.getTurnDiff");
        assert_eq!(body, json!({"threadId": "t1", "fromTurnCount": 2, "toTurnCount": 3}));
        let (tag, body) = request_for("t1", "/w", &Scope::All(5), true);
        assert_eq!(tag, "orchestration.getFullThreadDiff");
        assert_eq!(body, json!({"threadId": "t1", "toTurnCount": 5, "ignoreWhitespace": true}));
        assert_eq!(request_for("t1", "/w", &Scope::Turn(1), false).1["fromTurnCount"], 0);
    }

    #[test]
    fn git_scopes_ask_the_review_preview_for_the_workspace() {
        let (tag, body) = request_for("t1", "/w", &Scope::Uncommitted, true);
        assert_eq!(tag, "review.getDiffPreview");
        assert_eq!(body, json!({"cwd": "/w", "sourceKind": "working-tree", "ignoreWhitespace": true}));
        assert_eq!(request_for("t1", "/w", &Scope::Branch, false).1, json!({"cwd": "/w", "sourceKind": "branch-range"}));
        assert_eq!(request_for("t1", "/w", &Scope::Commit("abc".into()), false).1, json!({"cwd": "/w", "commitSha": "abc"}));
    }

    #[test]
    fn a_review_reply_carries_its_patch_in_the_sources() {
        let reply = json!({"cwd": "/w", "sources": [{"kind": "working-tree", "diff": "one"}, {"kind": "branch-range", "diff": " "}, {"kind": "commit", "diff": "two"}]});
        assert_eq!(diff_text(&reply), "one\ntwo");
        assert_eq!(diff_text(&json!({"sources": []})), "");
    }

    #[test]
    fn the_branch_commit_list_keeps_sha_and_subject() {
        let reply = json!({"commits": [{"sha": "a1", "subject": "Fix", "committedAt": "t"}, {"subject": "no sha"}], "truncated": false});
        assert_eq!(parse_commits(&reply), [Commit { sha: "a1".into(), subject: "Fix".into() }]);
        assert_eq!(commits_request("/w"), ("review.getBranchCommits", json!({"cwd": "/w"})));
    }

    #[test]
    fn the_reply_text_is_the_diff_or_every_repositorys_diff() {
        assert_eq!(diff_text(&json!({"diff": "a"})), "a");
        let many = json!({"diff": "ignored", "repositories": [{"name": "x", "diff": "one"}, {"name": "y", "diff": " "}, {"name": "z", "diff": "two"}]});
        assert_eq!(diff_text(&many), "one\ntwo");
        assert_eq!(diff_text(&json!({})), "");
    }

    #[test]
    fn syntax_runs_follow_the_file_extension() {
        let runs = super::super::markdown_view::code_runs("rs", "let x = 1;", &syntax::DARK, true);
        assert_eq!(runs.iter().map(|(len, _)| len).sum::<usize>(), 10);
        assert!(runs.len() > 1);
    }
}

#[test]
fn truncated_patch_uses_complete_file_counts() {
    let reply = json!({"sources":[{"truncated":true,"files":[
        {"path":"first","additions":25,"deletions":4},
        {"path":"second","additions":10,"deletions":0}
    ]}]});
    assert_eq!(DiffSummary::from_reply(&reply, &[]),
        DiffSummary { count: 2, additions: 35, deletions: 4, truncated: true });
}
