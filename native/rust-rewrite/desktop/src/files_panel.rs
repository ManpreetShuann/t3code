//! Native Files tab for the isolated workspace metadata fixture. Paths never
//! become OS paths; selecting a file reveals metadata rather than reading it.

use std::collections::{BTreeMap, BTreeSet};

use gpui::{
    Context, EventEmitter, FocusHandle, KeyDownEvent, Window, div, prelude::*, px, rgb, rgba,
};

use crate::{
    appearance::DARK,
    thread::{WorkspaceEntry, WorkspaceEntryKind as Kind},
};

const MAX_ROWS: usize = 64;
const MAX_PATH_BYTES: usize = 256;
const MAX_DEPTH: usize = 8;
const INVALID: &str = "The preview received invalid file metadata.";

#[derive(Clone, Copy, Debug)]
pub struct CloseRequested;

pub struct Panel {
    focus: FocusHandle,
    state: LoadState,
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

    fn activate(&mut self, path: &str) {
        let Some(node) = self.nodes.get(path) else {
            return;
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
                    }
                } else {
                    self.expanded.insert(path.to_owned());
                }
            }
            Kind::File => self.selected = Some(path.to_owned()),
        }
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

    fn activate_cursor(&mut self) {
        if let Some(path) = self.cursor.clone() {
            self.activate(&path);
        }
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
        }
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    pub fn set_loading(&mut self, cx: &mut Context<Self>) {
        self.state = LoadState::Loading;
        cx.notify();
    }

    pub fn set_result(
        &mut self,
        result: Result<Vec<WorkspaceEntry>, &'static str>,
        cx: &mut Context<Self>,
    ) {
        self.state = match result.and_then(Tree::new) {
            Ok(tree) => LoadState::Ready(tree),
            Err(text) => LoadState::Failed(text),
        };
        cx.notify();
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
        let LoadState::Ready(tree) = &mut self.state else {
            return;
        };
        match k.key.as_str() {
            "up" => tree.move_cursor(false),
            "down" => tree.move_cursor(true),
            "enter" | "space" => {
                if !event.is_held {
                    tree.activate_cursor();
                }
            }
            _ => return,
        }
        cx.notify();
        cx.stop_propagation();
    }
}

impl EventEmitter<CloseRequested> for Panel {}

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
                                if let LoadState::Ready(tree) = &mut view.state {
                                    tree.activate(&path);
                                }
                                view.focus(window);
                                cx.notify();
                            }))
                    })),
            ),
        };
        let selected = match &self.state {
            LoadState::Ready(tree) => tree.selected.as_ref().and_then(|path| {
                tree.nodes
                    .get(path)
                    .map(|node| (path.clone(), node.ignored))
            }),
            _ => None,
        };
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
                    .child("Sample workspace · metadata only"),
            )
            .child(content)
            .children(selected.map(|(path, ignored)| {
                div()
                    .border_t_1()
                    .border_color(rgba(DARK.border_rgba))
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().child(path))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(DARK.muted))
                            .child(if ignored {
                                "File · ignored by Git · content not loaded"
                            } else {
                                "File · content not loaded"
                            }),
                    )
            }))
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
