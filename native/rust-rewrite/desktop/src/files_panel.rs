//! Native Files tab for the isolated sample workspace. File previews are
//! read-only fixture responses; paths never become OS paths.

use std::collections::{BTreeMap, BTreeSet};

use gpui::{
    Context, EventEmitter, FocusHandle, KeyDownEvent, Window, div, prelude::*, px, rgb, rgba,
};

use crate::{
    appearance::DARK,
    thread::{WorkspaceEntry, WorkspaceEntryKind as Kind, WorkspacePreview},
};

const MAX_ROWS: usize = 64;
const MAX_PATH_BYTES: usize = 256;
const MAX_DEPTH: usize = 8;
const INVALID: &str = "The preview received invalid file metadata.";

#[derive(Clone, Copy, Debug)]
pub struct CloseRequested;

#[derive(Clone, Debug)]
pub struct PreviewRequested {
    pub path: String,
    pub request_id: u64,
}

pub struct Panel {
    focus: FocusHandle,
    state: LoadState,
    preview: PreviewSelection,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PreviewTab {
    #[default]
    Content,
    Diff,
}

enum PreviewState {
    Loading,
    Failed(&'static str),
    Ready(WorkspacePreview),
}

struct SelectedPreview {
    path: String,
    request_id: u64,
    state: PreviewState,
    tab: PreviewTab,
}

#[derive(Default)]
struct PreviewSelection {
    latest_request: u64,
    selected: Option<SelectedPreview>,
}

impl PreviewSelection {
    fn select(&mut self, path: Option<&str>) -> Option<PreviewRequested> {
        let Some(path) = path else {
            self.selected = None;
            return None;
        };
        if self.selected.as_ref().is_some_and(|selected| {
            selected.path == path && !matches!(selected.state, PreviewState::Failed(_))
        }) {
            return None;
        }
        self.latest_request += 1;
        self.selected = Some(SelectedPreview {
            path: path.to_owned(),
            request_id: self.latest_request,
            tab: PreviewTab::Content,
            state: PreviewState::Loading,
        });
        Some(PreviewRequested {
            path: path.to_owned(),
            request_id: self.latest_request,
        })
    }

    fn apply(&mut self, request_id: u64, result: Result<WorkspacePreview, &'static str>) -> bool {
        let Some(selected) = self.selected.as_mut() else {
            return false;
        };
        if selected.request_id != request_id || !matches!(selected.state, PreviewState::Loading) {
            return false;
        }
        selected.state = match result {
            Ok(preview) if preview.path == selected.path => PreviewState::Ready(preview),
            Ok(_) => PreviewState::Failed("The preview did not match the selected sample file."),
            Err(error) => PreviewState::Failed(error),
        };
        true
    }

    fn set_tab(&mut self, tab: PreviewTab) -> bool {
        if let Some(selected) = &mut self.selected
            && selected.tab != tab
        {
            selected.tab = tab;
            return true;
        }
        false
    }
}

enum LoadState {
    Loading,
    Failed(&'static str),
    Ready(Tree),
}

struct Node {
    kind: Kind,
    ignored: bool,
    children: Vec<String>,
}

struct Tree {
    nodes: BTreeMap<String, Node>,
    root: Vec<String>,
    expanded: BTreeSet<String>,
    cursor: Option<String>,
    selected: Option<String>,
}

impl Tree {
    fn new(entries: Vec<WorkspaceEntry>) -> Result<Self, &'static str> {
        if entries.len() > MAX_ROWS {
            return Err(INVALID);
        }
        let mut nodes = BTreeMap::new();
        for WorkspaceEntry {
            path,
            kind,
            ignored,
        } in entries
        {
            if !valid_path(&path)
                || nodes
                    .insert(
                        path,
                        Node {
                            kind,
                            ignored,
                            children: Vec::new(),
                        },
                    )
                    .is_some()
            {
                return Err(INVALID);
            }
        }
        let paths: Vec<_> = nodes.keys().cloned().collect();
        let (directories, files): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|path| matches!(nodes[path].kind, Kind::Directory));
        let mut root = Vec::new();
        for path in directories.into_iter().chain(files) {
            if let Some((parent, _)) = path.rsplit_once('/') {
                let parent = nodes.get_mut(parent).ok_or(INVALID)?;
                if !matches!(parent.kind, Kind::Directory) {
                    return Err(INVALID);
                }
                parent.children.push(path);
            } else {
                root.push(path);
            }
        }
        let cursor = root.first().cloned();
        Ok(Self {
            nodes,
            root,
            expanded: BTreeSet::new(),
            cursor,
            selected: None,
        })
    }

    fn visible(&self) -> Vec<(&str, &Node, usize)> {
        let mut rows = Vec::with_capacity(self.nodes.len());
        self.append_visible(&self.root, 0, &mut rows);
        rows
    }

    fn append_visible<'a>(
        &'a self,
        paths: &'a [String],
        level: usize,
        rows: &mut Vec<(&'a str, &'a Node, usize)>,
    ) {
        for path in paths {
            let node = &self.nodes[path];
            rows.push((path, node, level));
            if self.expanded.contains(path) {
                self.append_visible(&node.children, level + 1, rows);
            }
        }
    }

    fn activate(&mut self, path: &str) -> bool {
        let Some(node) = self.nodes.get(path) else {
            return false;
        };
        self.cursor = Some(path.to_owned());
        match node.kind {
            Kind::Directory => {
                if self.expanded.remove(path) {
                    if self.selected.as_deref().is_some_and(|current| {
                        current
                            .strip_prefix(path)
                            .is_some_and(|suffix| suffix.starts_with('/'))
                    }) {
                        self.selected = None;
                        return true;
                    }
                } else {
                    self.expanded.insert(path.to_owned());
                }
            }
            Kind::File => {
                self.selected = Some(path.to_owned());
                return true;
            }
        }
        false
    }

    fn move_cursor(&mut self, forward: bool) {
        let rows = self.visible();
        let Some(first) = rows.first() else {
            return;
        };
        let current = self
            .cursor
            .as_deref()
            .and_then(|key| rows.iter().position(|(path, ..)| *path == key));
        let next = match current {
            Some(index) if forward => rows[(index + 1).min(rows.len() - 1)].0,
            Some(index) => rows[index.saturating_sub(1)].0,
            None => first.0,
        };
        self.cursor = Some(next.to_owned());
    }

    fn activate_cursor(&mut self) -> bool {
        self.cursor.clone().is_some_and(|path| self.activate(&path))
    }
}

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && path.split('/').count() <= MAX_DEPTH
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
}

impl Panel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            state: LoadState::Loading,
            preview: PreviewSelection::default(),
        }
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    pub fn set_loading(&mut self, cx: &mut Context<Self>) {
        self.state = LoadState::Loading;
        self.preview.selected = None;
        cx.notify();
    }

    pub fn set_result(
        &mut self,
        result: Result<Vec<WorkspaceEntry>, &'static str>,
        cx: &mut Context<Self>,
    ) {
        self.preview.selected = None;
        self.state = match result.and_then(Tree::new) {
            Ok(tree) => LoadState::Ready(tree),
            Err(text) => LoadState::Failed(text),
        };
        cx.notify();
    }

    pub fn set_preview_result(
        &mut self,
        request_id: u64,
        result: Result<WorkspacePreview, &'static str>,
        cx: &mut Context<Self>,
    ) {
        if self.preview.apply(request_id, result) {
            cx.notify();
        }
    }

    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        let path = match &self.state {
            LoadState::Ready(tree) => tree.selected.as_deref(),
            _ => None,
        };
        if let Some(request) = self.preview.select(path) {
            cx.emit(request);
        }
    }

    fn keydown(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.control || k.modifiers.platform || k.modifiers.alt || k.modifiers.shift {
            return;
        }
        if k.key == "escape" {
            if !event.is_held {
                cx.emit(CloseRequested);
            }
            cx.stop_propagation();
            return;
        }
        if self.preview.selected.is_some() && matches!(k.key.as_str(), "left" | "right") {
            if self.preview.set_tab(if k.key == "left" {
                PreviewTab::Content
            } else {
                PreviewTab::Diff
            }) {
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let LoadState::Ready(tree) = &mut self.state else {
            return;
        };
        match k.key.as_str() {
            "up" => tree.move_cursor(false),
            "down" => tree.move_cursor(true),
            "enter" | "space" => {
                if !event.is_held && tree.activate_cursor() {
                    self.sync_preview(cx);
                }
            }
            _ => return,
        }
        cx.notify();
        cx.stop_propagation();
    }
}

impl EventEmitter<CloseRequested> for Panel {}
impl EventEmitter<PreviewRequested> for Panel {}

fn preview_message(message: &'static str, color: u32) -> gpui::Div {
    div()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(rgb(color))
        .child(message)
}

fn diff_line_color(line: &str) -> u32 {
    if line.starts_with("diff --git ") || line.starts_with("--- ") || line.starts_with("+++ ") {
        DARK.muted
    } else if line.starts_with("@@") {
        0x93c5fd
    } else if line.starts_with('+') {
        0x86efac
    } else if line.starts_with('-') {
        0xfca5a5
    } else {
        DARK.foreground
    }
}

fn preview_text(text: &str, tab: PreviewTab, request_id: u64) -> impl IntoElement {
    let diff = tab == PreviewTab::Diff;
    div()
        .id(gpui::SharedString::from(format!(
            "fixture-file-preview:{request_id}:{}",
            if diff { "diff" } else { "content" }
        )))
        .flex_1()
        .min_h_0()
        .overflow_x_scroll()
        .overflow_y_scroll()
        .px_3()
        .py_2()
        .font_family("monospace")
        .text_xs()
        .children(text.lines().enumerate().map(|(index, line)| {
            div()
                .flex()
                .gap_2()
                .whitespace_nowrap()
                .child(
                    div()
                        .w(px(28.0))
                        .flex_shrink_0()
                        .text_right()
                        .text_color(rgb(DARK.muted))
                        .child((index + 1).to_string()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(if diff {
                            diff_line_color(line)
                        } else {
                            DARK.foreground
                        }))
                        .child(line.to_owned()),
                )
        }))
}

fn preview_area(
    selected: &SelectedPreview,
    ignored: bool,
    cx: &mut Context<Panel>,
) -> impl IntoElement {
    let body = match &selected.state {
        PreviewState::Loading => {
            preview_message("Loading sample preview…", DARK.muted).into_any_element()
        }
        PreviewState::Failed(error) => div()
            .child(preview_message(error, 0xfca5a5))
            .child(
                div()
                    .id("fixture-file-preview-retry")
                    .px_3()
                    .pb_2()
                    .cursor_pointer()
                    .text_xs()
                    .child("Retry")
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.focus(window);
                        view.sync_preview(cx);
                        cx.notify();
                    })),
            )
            .into_any_element(),
        PreviewState::Ready(preview) => match selected.tab {
            PreviewTab::Content if preview.text.is_empty() => {
                preview_message("This sample file is empty.", DARK.muted).into_any_element()
            }
            PreviewTab::Content => {
                preview_text(&preview.text, selected.tab, selected.request_id).into_any_element()
            }
            PreviewTab::Diff => match preview.diff.as_deref() {
                Some(diff) if !diff.is_empty() => {
                    preview_text(diff, selected.tab, selected.request_id).into_any_element()
                }
                _ => preview_message("No changes in this sample file.", DARK.muted)
                    .into_any_element(),
            },
        },
    };
    div()
        .border_t_1()
        .border_color(rgba(DARK.border_rgba))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .px_3()
                .pt_2()
                .flex_shrink_0()
                .truncate()
                .text_sm()
                .child(if ignored {
                    format!("{} · ignored by Git", selected.path)
                } else {
                    selected.path.clone()
                }),
        )
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .gap_2()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(rgba(DARK.border_rgba))
                .children(
                    [
                        (PreviewTab::Content, "fixture-file-content-tab", "Content ‹"),
                        (PreviewTab::Diff, "fixture-file-diff-tab", "Diff ›"),
                    ]
                    .into_iter()
                    .map(|(tab, id, name)| {
                        let active = selected.tab == tab;
                        div()
                            .id(id)
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(if active { DARK.foreground } else { DARK.muted }))
                            .when(active, |el| el.bg(rgb(DARK.sidebar_active)))
                            .hover(|el| el.bg(rgb(DARK.sidebar_active)))
                            .child(name)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.focus(window);
                                if view.preview.set_tab(tab) {
                                    cx.notify();
                                }
                            }))
                    })
                    .collect::<Vec<_>>(),
                ),
        )
        .child(body)
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let content = match &self.state {
            LoadState::Loading => div()
                .p_3()
                .text_color(rgb(DARK.muted))
                .child("Loading sample files…"),
            LoadState::Failed(error) => div().p_3().text_color(rgb(0xfca5a5)).child(*error),
            LoadState::Ready(tree) if tree.nodes.is_empty() => {
                div().p_3().text_color(rgb(DARK.muted)).child("No files.")
            }
            LoadState::Ready(tree) => div().flex().flex_col().flex_1().min_h_0().child(
                div()
                    .id("fixture-files-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .py_1()
                    .children(tree.visible().into_iter().map(|(path, node, level)| {
                        let path = path.to_owned();
                        let active = tree.selected.as_deref() == Some(path.as_str());
                        let keyboard = focused && tree.cursor.as_deref() == Some(path.as_str());
                        let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
                        let glyph = match node.kind {
                            Kind::Directory if tree.expanded.contains(&path) => "▾",
                            Kind::Directory => "▸",
                            Kind::File => "·",
                        };
                        div()
                            .id(gpui::SharedString::from(format!("fixture-file:{path}")))
                            .flex()
                            .items_center()
                            .gap_2()
                            .pl(px(8.0 + level as f32 * 13.0))
                            .pr_2()
                            .py_1()
                            .text_sm()
                            .text_color(rgb(if node.ignored {
                                DARK.muted
                            } else {
                                DARK.foreground
                            }))
                            .when(active, |row| row.bg(rgb(DARK.sidebar_active)))
                            .when(keyboard, |row| row.bg(rgba(DARK.selection_rgba)))
                            .hover(|row| row.bg(rgb(DARK.sidebar_active)))
                            .cursor_pointer()
                            .child(div().w(px(12.0)).text_color(rgb(DARK.muted)).child(glyph))
                            .child(div().truncate().child(name))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if let LoadState::Ready(tree) = &mut view.state
                                    && tree.activate(&path)
                                {
                                    view.sync_preview(cx);
                                }
                                view.focus(window);
                                cx.notify();
                            }))
                    })),
            ),
        };
        let selected = self.preview.selected.as_ref().and_then(|preview| {
            if let LoadState::Ready(tree) = &self.state {
                tree.nodes
                    .get(&preview.path)
                    .map(|node| preview_area(preview, node.ignored, cx).into_any_element())
            } else {
                None
            }
        });
        div()
            .id("fixture-files-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::keydown))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(rgb(DARK.canvas))
            .text_color(rgb(DARK.foreground))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgba(DARK.border_rgba))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Files"),
                    )
                    .child(
                        div()
                            .id("fixture-files-close")
                            .text_xs()
                            .text_color(rgb(DARK.muted))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CloseRequested)))
                            .child("Close"),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .text_xs()
                    .text_color(rgb(DARK.muted))
                    .child("Sample workspace · read-only"),
            )
            .child(content)
            .children(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: Kind) -> WorkspaceEntry {
        WorkspaceEntry {
            path: path.into(),
            kind,
            ignored: false,
        }
    }

    fn tree() -> Tree {
        Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/lib.rs", Kind::File),
            entry("README.md", Kind::File),
        ])
        .expect("valid fixture")
    }

    #[test]
    fn expands_and_selects_only_supplied_metadata() {
        let mut tree = tree();
        assert_eq!(
            tree.visible().iter().map(|row| row.0).collect::<Vec<_>>(),
            ["src", "README.md"]
        );
        tree.activate_cursor();
        assert_eq!(
            tree.visible()
                .iter()
                .map(|row| (row.0, row.2))
                .collect::<Vec<_>>(),
            [("src", 0), ("src/lib.rs", 1), ("README.md", 0)]
        );
        tree.move_cursor(true);
        tree.activate_cursor();
        assert_eq!(tree.selected.as_deref(), Some("src/lib.rs"));
        tree.activate("src");
        assert_eq!(tree.selected, None);
        tree.activate("../secret");
        assert_eq!(tree.selected, None);
    }

    fn sample_preview(path: &str) -> WorkspacePreview {
        WorkspacePreview {
            path: path.into(),
            text: "Example text\n".into(),
            diff: None,
        }
    }

    #[test]
    fn changing_selection_discards_stale_results_even_for_the_same_path() {
        let mut preview = PreviewSelection::default();
        let old = preview.select(Some("README.md")).unwrap();
        assert_eq!(old.path, "README.md");
        assert!(preview.select(Some("README.md")).is_none());
        assert!(preview.select(None).is_none());
        assert!(!preview.apply(old.request_id, Ok(sample_preview("README.md"))));

        let src = preview.select(Some("src/lib.rs")).unwrap();
        let current = preview.select(Some("README.md")).unwrap();
        assert_ne!(current.request_id, old.request_id);
        assert!(!preview.apply(src.request_id, Err("old error")));
        assert!(!preview.apply(old.request_id, Ok(sample_preview("README.md"))));
        assert!(preview.apply(current.request_id, Ok(sample_preview("README.md"))));
        assert!(!preview.apply(current.request_id, Err("duplicate result")));
        assert!(preview.select(Some("README.md")).is_none());
    }

    #[test]
    fn wrong_path_fails_and_retry_has_new_generation() {
        let mut preview = PreviewSelection::default();
        let initial = preview.select(Some("README.md")).unwrap();
        assert!(preview.set_tab(PreviewTab::Diff));
        assert!(!preview.set_tab(PreviewTab::Diff));
        assert!(preview.apply(initial.request_id, Ok(sample_preview("src/lib.rs"))));
        let selected = preview.selected.as_ref().unwrap();
        assert!(matches!(selected.state, PreviewState::Failed(_)));

        let retry = preview.select(Some("README.md")).unwrap();
        assert!(retry.request_id > initial.request_id);
        assert!(matches!(
            preview.selected.as_ref().unwrap().tab,
            PreviewTab::Content
        ));
        assert!(preview.apply(retry.request_id, Ok(sample_preview("README.md"))));
    }

    #[test]
    fn unified_diff_header_is_not_an_added_or_removed_line() {
        assert_eq!(diff_line_color("--- a/README.md"), DARK.muted);
        assert_eq!(diff_line_color("+++ b/README.md"), DARK.muted);
        assert_eq!(diff_line_color("@@ -1 +1,2 @@"), 0x93c5fd);
        assert_eq!(diff_line_color("+New"), 0x86efac);
        assert_eq!(diff_line_color("-Old"), 0xfca5a5);
        assert_eq!(diff_line_color(" Context"), DARK.foreground);
    }

    #[test]
    fn blocks_untrusted_or_impossible_tree_shapes() {
        for path in [
            "",
            "/outside",
            "src/../outside",
            ".git/config",
            "C:x",
            "a\\b",
            "src/a\0b",
        ] {
            assert!(Tree::new(vec![entry(path, Kind::File)]).is_err());
        }
        assert!(Tree::new(vec![entry("missing/file", Kind::File)]).is_err());
        assert!(
            Tree::new(vec![
                entry("file", Kind::File),
                entry("file/child", Kind::File)
            ])
            .is_err()
        );
        assert!(
            Tree::new(vec![
                entry("same", Kind::File),
                entry("same", Kind::Directory)
            ])
            .is_err()
        );
        assert!(
            Tree::new(
                (0..=MAX_ROWS)
                    .map(|i| entry(&i.to_string(), Kind::File))
                    .collect()
            )
            .is_err()
        );
    }
}
