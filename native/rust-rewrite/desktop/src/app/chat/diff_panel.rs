//! The diff panel beside the transcript: DiffPanel.tsx's checkpoint scopes.
//!
//! It shows one scope at a time, a single turn (`orchestration.getTurnDiff`
//! from the turn before to the turn) or every turn (`getFullThreadDiff`),
//! as stacked or split rows, with per-file collapse, line wrapping, a
//! whitespace switch, refresh and a copy-path button. The git scopes the
//! original also offers (uncommitted changes, commits, comparison refs) need
//! git RPCs the desktop client does not call yet.

use std::collections::HashSet;

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Scope {
    Turn(u64),
    All(u64),
}

enum Load {
    Idle,
    Loading,
    Ready(Vec<FileDiff>),
    Failed(String),
}

/// The request for a scope, as DiffPanel.tsx sends it.
pub(crate) fn request_for(thread_id: &str, scope: Scope, ignore_whitespace: bool) -> (&'static str, Value) {
    let mut payload = match scope {
        Scope::Turn(count) => json!({
            "threadId": thread_id,
            "fromTurnCount": count.saturating_sub(1),
            "toTurnCount": count,
        }),
        Scope::All(count) => json!({"threadId": thread_id, "toTurnCount": count}),
    };
    if ignore_whitespace {
        payload["ignoreWhitespace"] = json!(true);
    }
    let tag = match scope {
        Scope::Turn(_) => "orchestration.getTurnDiff",
        Scope::All(_) => "orchestration.getFullThreadDiff",
    };
    (tag, payload)
}

/// The patch text of a reply: the single `diff`, or the repositories' diffs in order.
pub(crate) fn diff_text(reply: &Value) -> String {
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
    fetch: Option<Task<()>>,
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
            fetch: None,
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

    pub(crate) fn open(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = Some(scope);
        self.collapsed.clear();
        self.refresh(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.scope else {
            return;
        };
        let (client, thread_id) = {
            let store = self.store.read(cx);
            (store.client(), store.selected.clone())
        };
        let (Some(client), Some(thread_id)) = (client, thread_id) else {
            self.load = Load::Failed("The server is not connected.".into());
            cx.notify();
            return;
        };
        let (tag, payload) = request_for(&thread_id, scope, self.ignore_whitespace);
        self.load = Load::Loading;
        self.fetch = Some(cx.spawn(async move |this, cx| {
            let reply = client.request(tag, payload).recv().await;
            let _ = this.update(cx, |panel, cx| {
                if panel.scope != Some(scope) {
                    return;
                }
                panel.load = match reply {
                    Ok(reply) => Load::Ready(diff::parse(&diff_text(&reply))),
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
            .when_active(active, theme)
            .on_click(cx.listener(move |panel, _, _, cx| panel.open(scope, cx)))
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
        widgets::ghost(id, label, theme)
            .when_active(on, theme)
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
            .child(div().text_size(px(METRICS.text_2xs)).text_color(rgba(theme.muted_foreground)).child(if collapsed { "\u{25b8}" } else { "\u{25be}" }))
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
        let scope = self.scope;
        let mut chips: Vec<AnyElement> = Vec::new();
        if let Some(latest) = latest {
            chips.push(self.chip("diff-scope", "All turns".into(), matches!(scope, Some(Scope::All(_))), theme, Scope::All(latest), cx));
        }
        for turn in turns.iter().rev().take(8) {
            chips.push(self.chip("diff-scope", format!("Turn {turn}"), scope == Some(Scope::Turn(*turn)), theme, Scope::Turn(*turn), cx));
        }
        let controls = vec![
            self.toggle("diff-stacked", "Stacked", !self.split, theme, cx, |panel, cx| {
                panel.split = false;
                cx.notify();
            }),
            self.toggle("diff-split", "Split", self.split, theme, cx, |panel, cx| {
                panel.split = true;
                cx.notify();
            }),
            self.toggle("diff-wrap", "Wrap", self.wrap, theme, cx, |panel, cx| {
                panel.wrap = !panel.wrap;
                cx.notify();
            }),
            self.toggle("diff-whitespace", "Hide whitespace", self.ignore_whitespace, theme, cx, |panel, cx| {
                panel.ignore_whitespace = !panel.ignore_whitespace;
                panel.refresh(cx);
            }),
            self.toggle("diff-refresh", "Refresh", false, theme, cx, |panel, cx| panel.refresh(cx)),
            self.toggle("diff-close", "Close", false, theme, cx, |panel, cx| panel.close(cx)),
        ];
        let content: AnyElement = match &self.load {
            Load::Idle | Load::Loading => note(theme, "Loading checkpoint diff\u{2026}"),
            Load::Failed(message) => div()
                .px(px(12.))
                .py(px(8.))
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.error))
                .child(message.clone())
                .into_any_element(),
            Load::Ready(files) if files.is_empty() => note(theme, "No net changes in this selection."),
            Load::Ready(files) => {
                let (additions, deletions) = diff::totals(files);
                let summary = div()
                    .flex()
                    .gap_2()
                    .px(px(12.))
                    .py(px(6.))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(format!("{} {}", files.len(), if files.len() == 1 { "file changed" } else { "files changed" }))
                    .child(div().text_color(rgba(theme.success)).child(format!("+{additions}")))
                    .child(div().text_color(rgba(theme.error)).child(format!("\u{2212}{deletions}")));
                let mut column = div().flex().flex_col().child(summary);
                for (index, file) in files.iter().enumerate() {
                    column = column.child(self.file(index, file, theme, dark, &fonts, window, cx));
                }
                column.into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .w(px(520.))
            .flex_shrink_0()
            .min_h_0()
            .border_l_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.background))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(8.))
                    .border_b_1()
                    .border_color(rgba(theme.border))
                    .child(div().px(px(4.)).text_size(px(METRICS.text_sm)).font_weight(FontWeight::MEDIUM).child("Changes"))
                    .child(div().flex().flex_wrap().gap(px(2.)).children(chips))
                    .child(div().flex().flex_wrap().gap(px(2.)).children(controls)),
            )
            .child(div().id("diff-scroll").flex_1().min_h_0().overflow_y_scroll().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_diffs_against_the_turn_before_and_all_turns_against_the_start() {
        let (tag, body) = request_for("t1", Scope::Turn(3), false);
        assert_eq!(tag, "orchestration.getTurnDiff");
        assert_eq!(body, json!({"threadId": "t1", "fromTurnCount": 2, "toTurnCount": 3}));
        let (tag, body) = request_for("t1", Scope::All(5), true);
        assert_eq!(tag, "orchestration.getFullThreadDiff");
        assert_eq!(body, json!({"threadId": "t1", "toTurnCount": 5, "ignoreWhitespace": true}));
        assert_eq!(request_for("t1", Scope::Turn(1), false).1["fromTurnCount"], 0);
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
