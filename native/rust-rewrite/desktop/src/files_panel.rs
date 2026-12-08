//! Native Files panel for the sample or explicitly approved local workspace.
//! The view consumes relative paths and read-only content; it never opens files.

use std::collections::{BTreeMap, BTreeSet};

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, ScrollHandle, Window, div,
    prelude::*, px, rgb, rgba,
};

use crate::{
    appearance::{self, Palette},
    composer::{Composer, SendRequested},
    thread::{ApprovedGitComparison, WorkspaceEntry, WorkspaceEntryKind as Kind, WorkspacePreview},
};

const MAX_ROWS: usize = 64;
const MAX_PATH_BYTES: usize = 256;
const MAX_DEPTH: usize = 8;
const MAX_QUERY_BYTES: usize = MAX_PATH_BYTES;
const INVALID: &str = "The preview received invalid file metadata.";

#[derive(Clone, Copy, Debug)]
pub struct CloseRequested;

#[derive(Clone, Debug)]
pub struct PreviewRequested {
    pub path: String,
    pub request_id: u64,
}

#[derive(Clone, Debug)]
pub struct CompareRequested {
    pub path: String,
    pub preview_request_id: u64,
    pub request_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceMode {
    Sample,
    Local,
}

impl WorkspaceMode {
    fn preview_tab(self, requested: PreviewTab) -> PreviewTab {
        match self {
            Self::Sample => requested,
            Self::Local => PreviewTab::Content,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Sample => "Sample workspace · read-only",
            Self::Local => "Local workspace · read-only",
        }
    }

    fn loading_files(self) -> &'static str {
        match self {
            Self::Sample => "Loading sample files…",
            Self::Local => "Loading approved files…",
        }
    }

    fn no_files(self) -> &'static str {
        match self {
            Self::Sample => "No files.",
            Self::Local => "No approved files are available.",
        }
    }

    fn loading_preview(self) -> &'static str {
        match self {
            Self::Sample => "Loading sample preview…",
            Self::Local => "Loading file preview…",
        }
    }

    fn empty_file(self) -> &'static str {
        match self {
            Self::Sample => "This sample file is empty.",
            Self::Local => "This file is empty.",
        }
    }
}

pub struct Panel {
    mode: WorkspaceMode,
    focus: FocusHandle,
    search_focus: FocusHandle,
    expand_all_focus: FocusHandle,
    compare_focus: FocusHandle,
    copy_path_focus: FocusHandle,
    copy_preview_focus: FocusHandle,
    wrap_preview_focus: FocusHandle,
    reveal_file_focus: FocusHandle,
    preview_tabs_focus: FocusHandle,
    preview_body_focus: FocusHandle,
    git_compare_enabled: bool,
    breadcrumb_focus: [FocusHandle; MAX_DEPTH - 1],
    search_input: Entity<Composer>,
    tree_scroll: ScrollHandle,
    state: LoadState,
    refresh_tree: Option<Tree>,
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

#[derive(Default)]
enum Comparison {
    #[default]
    None,
    Loading(u64),
    Ready(ApprovedGitComparison),
    Failed(&'static str),
}

struct SelectedPreview {
    path: String,
    request_id: u64,
    state: PreviewState,
    tab: PreviewTab,
    comparison: Comparison,
    copied_path: bool,
    copied_preview: bool,
    wrap_preview: bool,
    content_scroll: ScrollHandle,
    diff_scroll: ScrollHandle,
}

#[derive(Clone, Copy)]
enum TextPreviewAction {
    Copy,
    Wrap,
}

impl SelectedPreview {
    fn scroll(&self, tab: PreviewTab) -> &ScrollHandle {
        match tab {
            PreviewTab::Content => &self.content_scroll,
            PreviewTab::Diff => &self.diff_scroll,
        }
    }

    fn loaded_text(&self) -> Option<&str> {
        if self.tab != PreviewTab::Content {
            return None;
        }
        let PreviewState::Ready(preview) = &self.state else {
            return None;
        };
        (preview.path == self.path
            && !preview.text.is_empty()
            && preview
                .text
                .chars()
                .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t')))
        .then_some(preview.text.as_str())
    }
}

#[derive(Default)]
struct PreviewSelection {
    latest_request: u64,
    latest_compare: u64,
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
            comparison: Comparison::None,
            copied_path: false,
            copied_preview: false,
            wrap_preview: false,
            content_scroll: ScrollHandle::new(),
            diff_scroll: ScrollHandle::new(),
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
            Ok(_) => PreviewState::Failed("The preview did not match the selected file."),
            Err(error) => PreviewState::Failed(error),
        };
        true
    }

    fn copy_relative_path(&mut self, request_id: u64, path: &str) -> Option<&str> {
        let selected = self.selected.as_mut()?;
        if selected.request_id != request_id || selected.path != path || !can_copy_path(path) {
            return None;
        }
        selected.copied_path = true;
        Some(selected.path.as_str())
    }

    fn text_action(
        &mut self,
        request: u64,
        path: &str,
        action: TextPreviewAction,
    ) -> Option<Option<String>> {
        let selected = self.selected.as_mut()?;
        if selected.request_id != request || selected.path != path {
            return None;
        }
        let text = selected.loaded_text()?;
        match action {
            TextPreviewAction::Copy => {
                let text = text.to_owned();
                selected.copied_preview = true;
                Some(Some(text))
            }
            TextPreviewAction::Wrap => {
                selected.wrap_preview = !selected.wrap_preview;
                Some(None)
            }
        }
    }

    fn begin_compare(
        &mut self,
        enabled: bool,
        path: &str,
        preview_request_id: u64,
    ) -> Option<CompareRequested> {
        let selected = self.selected.as_mut()?;
        if !enabled
            || selected.path != path
            || selected.request_id != preview_request_id
            || !matches!(selected.state, PreviewState::Ready(_))
            || matches!(selected.comparison, Comparison::Loading(_))
        {
            return None;
        }
        self.latest_compare = self.latest_compare.wrapping_add(1);
        let request_id = self.latest_compare;
        selected.comparison = Comparison::Loading(request_id);
        Some(CompareRequested {
            path: selected.path.clone(),
            preview_request_id,
            request_id,
        })
    }

    fn current_compare(&self, request: &CompareRequested) -> bool {
        self.selected.as_ref().is_some_and(|selected| {
            selected.path == request.path
                && selected.request_id == request.preview_request_id
                && matches!(selected.state, PreviewState::Ready(_))
                && matches!(selected.comparison, Comparison::Loading(id) if id == request.request_id)
        })
    }

    fn finish_compare(
        &mut self,
        request: &CompareRequested,
        result: Result<ApprovedGitComparison, &'static str>,
    ) -> bool {
        if !self.current_compare(request) {
            return false;
        }
        if let Some(selected) = self.selected.as_mut() {
            selected.comparison = match result {
                Ok(status) => Comparison::Ready(status),
                Err(error) => Comparison::Failed(error),
            };
        }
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

struct FilteredTree {
    query: String,
    shown: BTreeSet<String>,
    previous_cursor: Option<String>,
}

struct Tree {
    filtered: Option<FilteredTree>,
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
            filtered: None,
            nodes,
            root,
            expanded: BTreeSet::new(),
            cursor,
            selected: None,
        })
    }

    fn set_filter(&mut self, query: &str) -> bool {
        let query = query.trim();
        if query.is_empty() {
            let Some(filtered) = self.filtered.take() else {
                return false;
            };
            self.cursor = filtered.previous_cursor;
        } else {
            // Text input is already bounded; this additionally caps case
            // normalization and each comparison to the relative path budget.
            let query = if query.len() <= MAX_QUERY_BYTES {
                query.to_lowercase()
            } else {
                String::new()
            };
            if self.filtered.as_ref().is_some_and(|old| old.query == query) {
                return false;
            }
            let previous_cursor = self
                .filtered
                .take()
                .map_or_else(|| self.cursor.clone(), |old| old.previous_cursor);
            let mut shown = BTreeSet::new();
            if !query.is_empty() {
                for (path, _) in self.nodes.iter().filter(|(path, node)| {
                    node.kind == Kind::File && path.to_lowercase().contains(&query)
                }) {
                    let mut current = path.as_str();
                    loop {
                        shown.insert(current.to_owned());
                        let Some((parent, _)) = current.rsplit_once('/') else {
                            break;
                        };
                        current = parent;
                    }
                }
            }
            self.filtered = Some(FilteredTree {
                query,
                shown,
                previous_cursor,
            });
        }

        self.reconcile_visible();
        true
    }

    fn reconcile_visible(&mut self) {
        // A hidden selection must not keep a stale preview alive. Prefer the
        // first matching file as the cursor without selecting or reading it.
        let (cursor, selection_visible) = {
            let rows = self.visible();
            let selection_visible = self.selected.as_deref().is_some_and(|selection| {
                rows.iter()
                    .any(|(path, node, _)| *path == selection && node.kind == Kind::File)
            });
            let cursor = self.cursor.as_deref().filter(|current| {
                rows.iter().any(|(path, node, _)| {
                    current == path && (self.filtered.is_none() || node.kind == Kind::File)
                })
            });
            let cursor = cursor.or_else(|| {
                rows.iter().find_map(|(path, node, _)| {
                    (self.filtered.is_none() || node.kind == Kind::File).then_some(*path)
                })
            });
            (cursor.map(str::to_owned), selection_visible)
        };
        self.cursor = cursor;
        if !selection_visible {
            self.selected = None;
        }
    }

    fn restore_view(&mut self, previous: Self, query: &str) {
        let Tree {
            filtered,
            nodes,
            expanded,
            cursor,
            selected,
            ..
        } = previous;
        let same_kind = |path: &str| {
            nodes
                .get(path)
                .zip(self.nodes.get(path))
                .is_some_and(|(old, new)| old.kind == new.kind)
        };
        let cursor = cursor.filter(|path| same_kind(path));
        let unfiltered = match filtered {
            Some(filtered) => filtered.previous_cursor.filter(|path| same_kind(path)),
            None => cursor.clone(),
        };
        self.expanded = expanded
            .into_iter()
            .filter(|path| {
                self.nodes
                    .get(path)
                    .is_some_and(|node| node.kind == Kind::Directory)
            })
            .collect();
        self.cursor = unfiltered.or(self.cursor.take());
        self.selected = selected;
        self.set_filter(query);
        if self.filtered.is_some() && cursor.is_some() {
            self.cursor = cursor;
        }
        self.reconcile_visible();
    }

    fn is_expanded(&self, path: &str) -> bool {
        self.filtered.as_ref().map_or_else(
            || self.expanded.contains(path),
            |filter| {
                self.nodes[path]
                    .children
                    .iter()
                    .any(|child| filter.shown.contains(child))
            },
        )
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
            if self
                .filtered
                .as_ref()
                .is_some_and(|filter| !filter.shown.contains(path))
            {
                continue;
            }
            let node = &self.nodes[path];
            rows.push((path, node, level));
            if self.is_expanded(path) {
                self.append_visible(&node.children, level + 1, rows);
            }
        }
    }

    fn activate(&mut self, path: &str) -> bool {
        let Some(node) = self.nodes.get(path) else {
            return false;
        };
        if self
            .filtered
            .as_ref()
            .is_some_and(|filter| !filter.shown.contains(path) || node.kind == Kind::Directory)
        {
            return false;
        }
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

    // Like the original tree, bulk expansion leaves ignored folders for
    // explicit opening. Prune their whole subtree even if a loaded child
    // has no ignored marker of its own.
    fn bulk_expandable_paths(&self) -> impl Iterator<Item = &String> {
        self.nodes.iter().filter_map(|(path, node)| {
            (node.kind == Kind::Directory
                && !node.children.is_empty()
                && !node.ignored
                && !parent_paths(path).any(|ancestor| self.nodes[ancestor].ignored))
            .then_some(path)
        })
    }

    /// The action is hidden during search, which uses its own derived expansion.
    /// Empty directories do not affect whether all eligible folders are open.
    fn expand_all_action(&self) -> Option<bool> {
        if self.filtered.is_some() {
            return None;
        }
        let mut eligible = self.bulk_expandable_paths().peekable();
        if eligible.peek().is_none() {
            return (!self.expanded.is_empty()).then_some(false);
        }
        Some(eligible.any(|path| !self.expanded.contains(path)))
    }

    fn toggle_all_expansion(&mut self) -> bool {
        match self.expand_all_action() {
            None => return false,
            Some(true) => {
                let eligible: Vec<_> = self.bulk_expandable_paths().cloned().collect();
                self.expanded.extend(eligible);
            }
            Some(false) => {
                self.expanded.clear();
                if let Some((root, _)) =
                    self.cursor.as_deref().and_then(|path| path.split_once('/'))
                {
                    self.cursor = Some(root.to_owned());
                }
                if self
                    .selected
                    .as_ref()
                    .is_some_and(|path| path.contains('/'))
                {
                    self.selected = None;
                }
            }
        }
        true
    }

    fn can_reveal_filtered_selection(&self, path: &str) -> bool {
        self.selected.as_deref() == Some(path)
            && self
                .filtered
                .as_ref()
                .is_some_and(|filter| filter.shown.contains(path))
            && self
                .nodes
                .get(path)
                .is_some_and(|node| node.kind == Kind::File)
    }

    fn reveal_filtered_selection(&mut self, path: &str) -> bool {
        if !self.can_reveal_filtered_selection(path) {
            return false;
        }
        // Validated tree construction guarantees each ancestor is a loaded
        // directory. Expand only this branch before removing the filter, so
        // clearing search does not invalidate the selected preview.
        self.expanded.extend(parent_paths(path).map(str::to_owned));
        self.set_filter("");
        self.cursor = Some(path.to_owned());
        true
    }

    fn reveal_selected_ancestor(&mut self, file: &str, directory: &str) -> bool {
        if self.filtered.is_some()
            || self.selected.as_deref() != Some(file)
            || !parent_paths(file).any(|parent| parent == directory)
            || !self
                .nodes
                .get(directory)
                .is_some_and(|node| node.kind == Kind::Directory)
        {
            return false;
        }

        self.expanded.extend(
            parent_paths(directory)
                .chain([directory])
                .map(str::to_owned),
        );
        self.cursor = Some(directory.to_owned());
        // Move tree navigation to this folder without changing or reading the
        // currently selected file or retrying a failed preview.
        true
    }

    fn move_cursor(&mut self, forward: bool) {
        let rows: Vec<_> = self
            .visible()
            .into_iter()
            .filter(|(_, node, _)| self.filtered.is_none() || node.kind == Kind::File)
            .collect();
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

    fn move_to_edge(&mut self, end: bool) {
        let valid = |(_, node, _): &&(&str, &Node, usize)| {
            self.filtered.is_none() || node.kind == Kind::File
        };
        let rows = self.visible();
        let row = if end {
            rows.iter().rfind(valid)
        } else {
            rows.iter().find(valid)
        };
        if let Some((path, _, _)) = row {
            self.cursor = Some((*path).to_owned());
        }
    }

    /// Move among already-loaded paths. Return true only if collapsing a
    /// folder cleared the preview, so pure navigation never starts a read.
    fn move_horizontally(&mut self, right: bool) -> bool {
        if self.filtered.is_some() {
            return false;
        }
        let Some(path) = self.cursor.clone() else {
            return false;
        };
        let Some(node) = self.nodes.get(&path) else {
            return false;
        };
        if right {
            if let (Kind::Directory, Some(first)) = (node.kind, node.children.first()) {
                if self.expanded.contains(&path) {
                    self.cursor = Some(first.clone());
                } else {
                    self.expanded.insert(path);
                }
            }
        } else if node.kind == Kind::Directory && self.expanded.contains(&path) {
            return self.activate(&path);
        } else if let Some((parent, _)) = path.rsplit_once('/') {
            self.cursor = Some(parent.to_owned());
        }
        false
    }

    fn activate_cursor(&mut self) -> bool {
        self.cursor.clone().is_some_and(|path| self.activate(&path))
    }
}

fn parent_paths(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(offset, _)| &path[..offset])
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or_default()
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

// A clipboard action never supplies a root, resolves a path, or copies
// a spelling that could visually disguise its ordering.
fn can_copy_path(path: &str) -> bool {
    valid_path(path)
        && !path.chars().any(|ch| {
            matches!(
                ch,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
        })
}

impl Panel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_mode(WorkspaceMode::Sample, cx)
    }

    pub fn new_local(cx: &mut Context<Self>) -> Self {
        Self::with_mode(WorkspaceMode::Local, cx)
    }

    fn with_mode(mode: WorkspaceMode, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| Composer::with_placeholder("Search files…", true, cx));
        cx.observe(&search_input, |panel, _, cx| panel.apply_filter(cx))
            .detach();
        cx.subscribe(&search_input, |panel, _, _: &SendRequested, cx| {
            panel.activate_cursor(cx);
        })
        .detach();
        Self {
            mode,
            focus: cx.focus_handle(),
            search_focus: cx.focus_handle(),
            expand_all_focus: cx.focus_handle(),
            compare_focus: cx.focus_handle(),
            copy_path_focus: cx.focus_handle(),
            copy_preview_focus: cx.focus_handle(),
            wrap_preview_focus: cx.focus_handle(),
            reveal_file_focus: cx.focus_handle(),
            preview_tabs_focus: cx.focus_handle(),
            preview_body_focus: cx.focus_handle(),
            git_compare_enabled: false,
            breadcrumb_focus: std::array::from_fn(|_| cx.focus_handle()),
            search_input,
            tree_scroll: ScrollHandle::new(),
            state: LoadState::Loading,
            refresh_tree: None,
            preview: PreviewSelection::default(),
        }
    }

    /// Enable only for the separately approved local workspace capability.
    pub fn enable_git_compare(&mut self, cx: &mut Context<Self>) {
        self.git_compare_enabled = self.mode == WorkspaceMode::Local;
        cx.notify();
    }

    pub fn is_current_compare(&self, request: &CompareRequested) -> bool {
        self.git_compare_enabled && self.preview.current_compare(request)
    }

    pub fn set_compare_result(
        &mut self,
        request: &CompareRequested,
        result: Result<ApprovedGitComparison, &'static str>,
        cx: &mut Context<Self>,
    ) {
        if self.git_compare_enabled && self.preview.finish_compare(request, result) {
            cx.notify();
        }
    }

    fn request_compare(&mut self, path: &str, request_id: u64, cx: &mut Context<Self>) {
        if self.search_input.read(cx).is_composing() {
            return;
        }
        if let Some(request) =
            self.preview
                .begin_compare(self.git_compare_enabled, path, request_id)
        {
            cx.emit(request);
            cx.notify();
        }
    }

    fn close_requested(&mut self, cx: &mut Context<Self>) {
        if self.git_compare_enabled {
            self.preview.select(None);
        }
        cx.emit(CloseRequested);
    }

    fn copy_selected_relative_path(&mut self, request_id: u64, path: &str, cx: &mut Context<Self>) {
        if self.search_input.read(cx).is_composing()
            || !matches!(&self.state, LoadState::Ready(tree) if tree.selected.as_deref() == Some(path)
                && tree.nodes.get(path).is_some_and(|node| node.kind == Kind::File))
        {
            return;
        }
        if let Some(path) = self.preview.copy_relative_path(request_id, path) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.to_owned()));
            cx.notify();
        }
    }

    fn render_copy_path(
        &self,
        selected: &SelectedPreview,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !can_copy_path(&selected.path) {
            return None;
        }
        let path = selected.path.clone();
        let keyboard_path = path.clone();
        let request_id = selected.request_id;
        Some(
            div()
                .id("files-copy-relative-path")
                .track_focus(&self.copy_path_focus)
                .tab_stop(true)
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_md()
                .px_2()
                .py_1()
                .text_xs()
                .border_1()
                .border_color(if self.copy_path_focus.is_focused(window) {
                    rgb(palette.action)
                } else {
                    rgba(0)
                })
                .bg(rgb(palette.composer_surface))
                .child(if selected.copied_path {
                    "Path copied"
                } else {
                    "Copy relative path"
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    if !view.search_input.read(cx).is_composing() {
                        view.copy_path_focus.focus(window);
                        view.copy_selected_relative_path(request_id, &path, cx);
                    }
                }))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    if compare_activation(event) && !view.search_input.read(cx).is_composing() {
                        view.copy_selected_relative_path(request_id, &keyboard_path, cx);
                        cx.stop_propagation();
                    }
                })),
        )
    }

    fn activate_text_preview(
        &mut self,
        request: u64,
        path: &str,
        action: TextPreviewAction,
        cx: &mut Context<Self>,
    ) {
        if self.search_input.read(cx).is_composing()
            || !matches!(&self.state, LoadState::Ready(tree) if tree.selected.as_deref() == Some(path)
                && tree.nodes.get(path).is_some_and(|node| node.kind == Kind::File))
        {
            return;
        }
        if let Some(result) = self.preview.text_action(request, path, action) {
            if let Some(text) = result {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            cx.notify();
        }
    }

    fn render_text_preview_action(
        &self,
        selected: &SelectedPreview,
        action: TextPreviewAction,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        selected.loaded_text()?;
        let (id, label, focus) = match action {
            TextPreviewAction::Copy => (
                "files-copy-preview",
                if selected.copied_preview {
                    "Preview copied"
                } else {
                    "Copy preview"
                },
                &self.copy_preview_focus,
            ),
            TextPreviewAction::Wrap => (
                "files-wrap-preview",
                if selected.wrap_preview {
                    "Disable word wrap"
                } else {
                    "Enable word wrap"
                },
                &self.wrap_preview_focus,
            ),
        };
        let mouse_focus = focus.clone();
        let path = selected.path.clone();
        let key_path = path.clone();
        let request = selected.request_id;
        Some(
            div()
                .id(id)
                .track_focus(focus)
                .tab_stop(true)
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_md()
                .px_2()
                .py_1()
                .text_xs()
                .border_1()
                .border_color(if focus.is_focused(window) {
                    rgb(palette.action)
                } else {
                    rgba(0)
                })
                .bg(rgb(palette.composer_surface))
                .child(label)
                .on_click(cx.listener(move |view, _, window, cx| {
                    if !view.search_input.read(cx).is_composing() {
                        mouse_focus.focus(window);
                        view.activate_text_preview(request, &path, action, cx);
                    }
                }))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                    if compare_activation(event) && !view.search_input.read(cx).is_composing() {
                        view.activate_text_preview(request, &key_path, action, cx);
                        cx.stop_propagation();
                    }
                })),
        )
    }

    fn render_compare(
        &self,
        selected: &SelectedPreview,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if !self.git_compare_enabled || !matches!(selected.state, PreviewState::Ready(_)) {
            return None;
        }
        let path = selected.path.clone();
        let keyboard_path = path.clone();
        let preview_id = selected.request_id;
        let focus = self.compare_focus.clone();
        let (status, color) = match &selected.comparison {
            Comparison::None => (None, palette.muted),
            Comparison::Loading(_) => (Some("Comparing approved file bytes…"), palette.muted),
            Comparison::Failed(error) => (Some(*error), palette.error),
            Comparison::Ready(ApprovedGitComparison::Matches) => (
                Some("Approved file bytes match the indexed blob."),
                palette.positive,
            ),
            Comparison::Ready(ApprovedGitComparison::Different) => (
                Some("Approved file bytes differ from the indexed blob."),
                palette.foreground,
            ),
            Comparison::Ready(ApprovedGitComparison::NotIndexed) => {
                (Some("No indexed entry for this path."), palette.muted)
            }
            Comparison::Ready(ApprovedGitComparison::Unsupported) => (
                Some("This path cannot be compared in the preview."),
                palette.muted,
            ),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_1()
                .flex_shrink_0()
                .child(
                    div()
                        .id("approved-files-git-compare")
                        .track_focus(&self.compare_focus)
                        .tab_stop(true)
                        .rounded_md()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .cursor_pointer()
                        .border_1()
                        .border_color(if self.compare_focus.is_focused(window) {
                            rgb(palette.action)
                        } else {
                            rgba(0)
                        })
                        .bg(rgb(palette.composer_surface))
                        .child("Compare with index")
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if !view.search_input.read(cx).is_composing() {
                                focus.focus(window);
                                view.request_compare(&path, preview_id, cx);
                            }
                        }))
                        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, _, cx| {
                            if compare_activation(event) && !view.search_input.read(cx).is_composing() {
                                view.request_compare(&keyboard_path, preview_id, cx);
                                cx.stop_propagation();
                            }
                        })),
                )
                .child(div().text_xs().text_color(rgb(palette.muted)).child(
                    "Reads the approved file again and compares literal bytes. No Git filters or line-ending normalization.",
                ))
                .children(status.map(|text| div().text_xs().text_color(rgb(color)).child(text))),
        )
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state, LoadState::Ready(_)) || self.search_input.read(cx).is_composing() {
            return false;
        }
        self.search_input.read(cx).focus(window);
        self.search_input
            .update(cx, |input, cx| input.select_for_find(cx));
        true
    }

    pub fn set_loading(&mut self, cx: &mut Context<Self>) {
        self.state = LoadState::Loading;
        self.refresh_tree = None;
        self.tree_scroll = ScrollHandle::new();
        self.search_input
            .update(cx, |input, cx| input.set_draft("", cx));
        self.preview.selected = None;
        cx.notify();
    }

    pub fn set_result(
        &mut self,
        result: Result<Vec<WorkspaceEntry>, &'static str>,
        cx: &mut Context<Self>,
    ) {
        self.preview.selected = None;
        self.refresh_tree = None;
        self.state = match result.and_then(Tree::new) {
            Ok(tree) => LoadState::Ready(tree),
            Err(text) => LoadState::Failed(text),
        };
        cx.notify();
    }

    pub fn begin_refresh(&mut self, cx: &mut Context<Self>) {
        // Save navigation metadata only. Dropping the preview immediately
        // hides old bytes even if the new manifest or file cannot be read.
        if let LoadState::Ready(tree) = std::mem::replace(&mut self.state, LoadState::Loading) {
            self.refresh_tree = Some(tree);
        }
        self.preview.selected = None;
        self.tree_scroll = ScrollHandle::new();
        cx.notify();
    }

    pub fn finish_refresh(
        &mut self,
        result: Result<Vec<WorkspaceEntry>, &'static str>,
        cx: &mut Context<Self>,
    ) {
        let previous = self.refresh_tree.take();
        self.state = match result.and_then(Tree::new) {
            Ok(mut tree) => {
                let query = self.search_input.read(cx).draft();
                if let Some(previous) = previous {
                    tree.restore_view(previous, query);
                } else {
                    tree.set_filter(query);
                }
                LoadState::Ready(tree)
            }
            Err(error) => LoadState::Failed(error),
        };
        self.scroll_cursor();
        // This emits a new request only for the exact selected file if it
        // remains visible in the newly validated manifest.
        self.sync_preview(cx);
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

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let input = self.search_input.read(cx);
        if input.is_composing() {
            return;
        }
        let LoadState::Ready(tree) = &mut self.state else {
            return;
        };
        if !tree.set_filter(input.draft()) {
            return;
        }
        if tree.selected.is_none() {
            self.preview.select(None);
        }
        self.tree_scroll = ScrollHandle::new();
        self.scroll_cursor();
        cx.notify();
    }

    fn toggle_all_expansion(&mut self, cx: &mut Context<Self>) {
        if self.search_input.read(cx).is_composing() {
            return;
        }
        let LoadState::Ready(tree) = &mut self.state else {
            return;
        };
        if !tree.toggle_all_expansion() {
            return;
        }
        if tree.selected.is_none() {
            self.preview.select(None);
        }
        self.scroll_cursor();
        cx.notify();
    }

    fn reveal_breadcrumb(
        &mut self,
        request_id: u64,
        file: &str,
        directory: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_input.read(cx).is_composing()
            || !self
                .preview
                .selected
                .as_ref()
                .is_some_and(|selected| selected.request_id == request_id && selected.path == file)
        {
            return;
        }

        if let LoadState::Ready(tree) = &mut self.state
            && tree.reveal_selected_ancestor(file, directory)
        {
            self.focus(window);
            self.scroll_cursor();
            cx.notify();
        }
    }

    fn reveal_filtered_file(
        &mut self,
        request_id: u64,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.search_input.read(cx).is_composing()
            || !self
                .preview
                .selected
                .as_ref()
                .is_some_and(|selected| selected.request_id == request_id && selected.path == path)
        {
            return false;
        }
        let LoadState::Ready(tree) = &mut self.state else {
            return false;
        };
        if !tree.reveal_filtered_selection(path) {
            return false;
        }
        self.search_input
            .update(cx, |input, cx| input.set_draft("", cx));
        self.tree_scroll = ScrollHandle::new();
        self.scroll_cursor();
        self.focus(window);
        // No activation or sync_preview: preserve bytes, tabs and outstanding
        // state for this already-selected file, even after a failed read.
        cx.notify();
        true
    }

    fn render_reveal_file(
        &self,
        selected: &SelectedPreview,
        tree: &Tree,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if !tree.can_reveal_filtered_selection(&selected.path) {
            return None;
        }
        let request_id = selected.request_id;
        let path = selected.path.clone();
        let key_path = path.clone();
        Some(
            div()
                .id("fixture-file-reveal-in-tree")
                .track_focus(&self.reveal_file_focus)
                .tab_stop(true)
                .rounded_md()
                .px_2()
                .py_1()
                .text_xs()
                .border_1()
                .border_color(if self.reveal_file_focus.is_focused(window) {
                    rgb(palette.action)
                } else {
                    rgba(0)
                })
                .bg(rgb(palette.composer_surface))
                .cursor_pointer()
                .child("Reveal in tree")
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.reveal_filtered_file(request_id, &path, window, cx);
                }))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if compare_activation(event)
                        && view.reveal_filtered_file(request_id, &key_path, window, cx)
                    {
                        cx.stop_propagation();
                    }
                }))
                .into_any_element(),
        )
    }

    fn breadcrumbs(
        &self,
        selected: &SelectedPreview,
        tree: &Tree,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let enabled = tree.filtered.is_none();
        let request_id = selected.request_id;
        let folders = parent_paths(&selected.path)
            .filter(|path| {
                tree.nodes
                    .get(*path)
                    .is_some_and(|node| node.kind == Kind::Directory)
            })
            .zip(&self.breadcrumb_focus)
            .enumerate()
            .map(|(depth, (directory, focus))| {
                let label = basename(directory).to_owned();
                let crumb = if enabled {
                    let file = selected.path.clone();
                    let directory = directory.to_owned();
                    let key_file = file.clone();
                    let key_directory = directory.clone();
                    div()
                        .id(("fixture-file-breadcrumb", depth))
                        .track_focus(focus)
                        .tab_stop(true)
                        .border_1()
                        .border_color(if focus.is_focused(window) {
                            rgb(palette.action)
                        } else {
                            rgba(0)
                        })
                        .rounded_md()
                        .px_1()
                        .max_w(px(160.))
                        .truncate()
                        .text_color(rgb(palette.foreground))
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(palette.sidebar_active)))
                        .child(label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.reveal_breadcrumb(request_id, &file, &directory, window, cx);
                        }))
                        .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                            if !event.is_held
                                && event.keystroke.modifiers.number_of_modifiers() == 0
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                            {
                                view.reveal_breadcrumb(
                                    request_id,
                                    &key_file,
                                    &key_directory,
                                    window,
                                    cx,
                                );
                                cx.stop_propagation();
                            }
                        }))
                        .into_any_element()
                } else {
                    div()
                        .max_w(px(160.))
                        .truncate()
                        .child(label)
                        .into_any_element()
                };
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(crumb)
                    .child(div().text_color(rgb(palette.muted)).child("›"))
            });
        div()
            .px_3()
            .pt_2()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .text_sm()
            .children(folders)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(basename(&selected.path).to_owned()),
            )
    }

    fn scroll_cursor(&self) {
        if let LoadState::Ready(tree) = &self.state
            && let Some(cursor) = tree.cursor.as_deref()
            && let Some(index) = tree.visible().iter().position(|(path, ..)| *path == cursor)
        {
            self.tree_scroll.scroll_to_item(index);
        }
    }

    fn activate_cursor(&mut self, cx: &mut Context<Self>) -> bool {
        let (changed, selected_file) = if let LoadState::Ready(tree) = &mut self.state {
            let is_file = tree
                .cursor
                .as_deref()
                .and_then(|path| tree.nodes.get(path))
                .is_some_and(|node| node.kind == Kind::File);
            let changed = tree.activate_cursor();
            (changed, changed && is_file)
        } else {
            (false, false)
        };
        if changed {
            self.sync_preview(cx);
        }
        cx.notify();
        selected_file
    }

    fn keydown(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let search_focused = self.search_focus.contains_focused(window, cx);
        if search_focused && self.search_input.read(cx).is_composing() {
            return;
        }
        if files_find_chord(event) {
            if self.focus_search(window, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if k.modifiers.control || k.modifiers.platform || k.modifiers.alt || k.modifiers.shift {
            return;
        }
        if k.key == "escape" {
            if !event.is_held {
                if search_focused {
                    if self.search_input.read(cx).draft().is_empty() {
                        self.focus(window);
                        cx.notify();
                    } else {
                        self.search_input
                            .update(cx, |input, cx| input.set_draft("", cx));
                    }
                } else {
                    self.close_requested(cx);
                }
            }
            cx.stop_propagation();
            return;
        }
        if self.mode == WorkspaceMode::Sample && self.preview_tabs_focus.is_focused(window) {
            if self.preview.selected.is_some() && matches!(k.key.as_str(), "left" | "right") {
                if self.preview.set_tab(if k.key == "left" {
                    PreviewTab::Content
                } else {
                    PreviewTab::Diff
                }) {
                    cx.notify();
                }
                cx.stop_propagation();
            }
            return;
        }
        let tree_focused = self.focus.is_focused(window);
        if !tree_focused && !search_focused {
            return;
        }
        let LoadState::Ready(tree) = &mut self.state else {
            return;
        };
        match k.key.as_str() {
            "up" => tree.move_cursor(false),
            "down" => tree.move_cursor(true),
            "home" | "end" if tree_focused => tree.move_to_edge(k.key == "end"),
            "left" | "right" if tree_focused && tree.filtered.is_none() => {
                if tree.move_horizontally(k.key == "right") {
                    self.sync_preview(cx);
                }
            }
            "enter" | "space" if tree_focused => {
                if !event.is_held && self.activate_cursor(cx) && k.key == "enter" {
                    self.preview_body_focus.focus(window);
                }
            }
            _ => return,
        }
        self.scroll_cursor();
        cx.notify();
        cx.stop_propagation();
    }
}

pub(crate) fn files_find_chord(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.key == "f"
        && event.keystroke.modifiers.secondary()
        && event.keystroke.modifiers.number_of_modifiers() == 1
}

fn compare_activation(event: &KeyDownEvent) -> bool {
    !event.is_held
        && event.keystroke.modifiers.number_of_modifiers() == 0
        && matches!(event.keystroke.key.as_str(), "enter" | "space")
}

impl EventEmitter<CloseRequested> for Panel {}
impl EventEmitter<PreviewRequested> for Panel {}
impl EventEmitter<CompareRequested> for Panel {}

fn preview_message(message: &'static str, color: u32) -> gpui::Div {
    div()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(rgb(color))
        .child(message)
}

fn diff_line_color(line: &str, palette: Palette) -> u32 {
    if line.starts_with("diff --git ") || line.starts_with("--- ") || line.starts_with("+++ ") {
        palette.muted
    } else if line.starts_with("@@") {
        palette.info
    } else if line.starts_with('+') {
        palette.positive
    } else if line.starts_with('-') {
        palette.error
    } else {
        palette.foreground
    }
}

// Scroll offsets are negative in GPUI. No modifier or text command is
// consumed, so global Find and the panel's Escape behavior are unchanged.
fn preview_scroll_y(
    event: &KeyDownEvent,
    offset: gpui::Pixels,
    max: gpui::Pixels,
    page: gpui::Pixels,
) -> Option<gpui::Pixels> {
    if event.keystroke.modifiers.number_of_modifiers() != 0 {
        return None;
    }
    let y = match event.keystroke.key.as_str() {
        "up" => offset + px(18.),
        "down" => offset - px(18.),
        "pageup" => offset + page,
        "pagedown" => offset - page,
        "home" => px(0.),
        "end" => -max,
        _ => return None,
    };
    Some(y.max(-max).min(px(0.)))
}

fn preview_text(
    text: &str,
    tab: PreviewTab,
    request_id: u64,
    wrap: bool,
    scroll: &ScrollHandle,
    palette: Palette,
) -> impl IntoElement {
    let diff = tab == PreviewTab::Diff;
    div()
        .id(gpui::SharedString::from(format!(
            "fixture-file-preview:{request_id}:{}",
            if diff { "diff" } else { "content" }
        )))
        .flex_1()
        .min_h_0()
        .when(!wrap, |preview| preview.overflow_x_scroll())
        .overflow_y_scroll()
        .track_scroll(scroll)
        .px_3()
        .py_2()
        .font_family("monospace")
        .text_xs()
        .children(text.lines().enumerate().map(|(index, line)| {
            div()
                .flex()
                .gap_2()
                .when(!wrap, |row| row.whitespace_nowrap())
                .child(
                    div()
                        .w(px(28.0))
                        .flex_shrink_0()
                        .text_right()
                        .text_color(rgb(palette.muted))
                        .child((index + 1).to_string()),
                )
                .child(
                    div()
                        .when(wrap, |line| line.flex_1().min_w_0().whitespace_normal())
                        .when(!wrap, |line| line.flex_shrink_0())
                        .text_color(rgb(if diff {
                            diff_line_color(line, palette)
                        } else {
                            palette.foreground
                        }))
                        .child(line.to_owned()),
                )
        }))
}

struct PreviewFocus<'a> {
    tabs: Option<(&'a FocusHandle, bool)>,
    body: (&'a FocusHandle, bool),
}

fn preview_area(
    selected: &SelectedPreview,
    ignored: bool,
    breadcrumbs: gpui::Div,
    comparison: Option<gpui::Div>,
    palette: Palette,
    focus: PreviewFocus<'_>,
    cx: &mut Context<Panel>,
) -> impl IntoElement {
    let PreviewFocus {
        tabs: tabs_focus,
        body: body_focus,
    } = focus;
    let mode = if tabs_focus.is_some() {
        WorkspaceMode::Sample
    } else {
        WorkspaceMode::Local
    };
    let tab = mode.preview_tab(selected.tab);
    let body = match &selected.state {
        PreviewState::Loading => {
            preview_message(mode.loading_preview(), palette.muted).into_any_element()
        }
        PreviewState::Failed(error) => div()
            .child(preview_message(error, palette.error))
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
        PreviewState::Ready(preview) => match tab {
            PreviewTab::Content if preview.text.is_empty() => {
                preview_message(mode.empty_file(), palette.muted).into_any_element()
            }
            PreviewTab::Content => preview_text(
                &preview.text,
                tab,
                selected.request_id,
                selected.wrap_preview,
                selected.scroll(tab),
                palette,
            )
            .into_any_element(),
            PreviewTab::Diff => match preview.diff.as_deref() {
                Some(diff) if !diff.is_empty() => preview_text(
                    diff,
                    tab,
                    selected.request_id,
                    false,
                    selected.scroll(tab),
                    palette,
                )
                .into_any_element(),
                _ => preview_message("No changes in this sample file.", palette.muted)
                    .into_any_element(),
            },
        },
    };
    div()
        .border_t_1()
        .border_color(rgba(palette.border_rgba))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .child(breadcrumbs)
        .children(ignored.then(|| {
            div()
                .px_3()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child("Ignored by Git")
        }))
        .child(
            div()
                .id("files-preview-tabs")
                .when_some(tabs_focus, |tabs, (focus, _)| {
                    tabs.track_focus(focus).tab_stop(true)
                })
                .flex()
                .flex_shrink_0()
                .gap_2()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(if tabs_focus.is_some_and(|(_, focused)| focused) {
                    rgb(palette.action)
                } else {
                    rgba(palette.border_rgba)
                })
                .children(
                    [
                        (PreviewTab::Content, "fixture-file-content-tab", "Content ‹"),
                        (PreviewTab::Diff, "fixture-file-diff-tab", "Diff ›"),
                    ]
                    .into_iter()
                    .filter(|(tab, _, _)| mode.preview_tab(*tab) == *tab)
                    .map(|(tab, id, name)| {
                        let active = selected.tab == tab;
                        if mode == WorkspaceMode::Local {
                            return div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child("Content")
                                .into_any_element();
                        }
                        div()
                            .id(id)
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(if active {
                                palette.foreground
                            } else {
                                palette.muted
                            }))
                            .when(active, |el| el.bg(rgb(palette.sidebar_active)))
                            .hover(|el| el.bg(rgb(palette.sidebar_active)))
                            .child(name)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.preview_tabs_focus.focus(window);
                                if view.preview.set_tab(tab) {
                                    cx.notify();
                                }
                            }))
                            .into_any_element()
                    })
                    .collect::<Vec<_>>(),
                ),
        )
        .children(comparison)
        .child(
            div()
                .id("files-preview-body")
                .track_focus(body_focus.0)
                .tab_stop(true)
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .border_1()
                .border_color(if body_focus.1 {
                    rgb(palette.action)
                } else {
                    rgba(0)
                })
                .on_key_down(cx.listener(|panel, event: &KeyDownEvent, window, cx| {
                    if !panel.preview_body_focus.is_focused(window) {
                        return;
                    }
                    let Some(selected) = panel.preview.selected.as_ref() else {
                        return;
                    };
                    if !matches!(selected.state, PreviewState::Ready(_)) {
                        return;
                    }
                    let scroll = selected.scroll(panel.mode.preview_tab(selected.tab));
                    let mut offset = scroll.offset();
                    let max = scroll.max_offset().height;
                    let page = scroll.bounds().size.height;
                    if let Some(y) = preview_scroll_y(event, offset.y, max, page) {
                        offset.y = y;
                        scroll.set_offset(offset);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }))
                .child(body),
        )
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let focused =
            self.focus.is_focused(window) || self.search_focus.contains_focused(window, cx);
        let search = matches!(self.state, LoadState::Ready(_)).then(|| {
            let show_clear = !self.search_input.read(cx).draft().is_empty();
            div()
                .id("fixture-file-search")
                .track_focus(&self.search_focus)
                .px_3()
                .py_2()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(self.search_input.clone())
                .children(
                    match &self.state {
                        LoadState::Ready(tree) => tree.expand_all_action(),
                        _ => None,
                    }
                    .map(|expand| {
                        div()
                            .id("fixture-file-toggle-all-folders")
                            .tab_stop(true)
                            .track_focus(&self.expand_all_focus)
                            .border_1()
                            .border_color(if self.expand_all_focus.is_focused(window) {
                                rgb(palette.action)
                            } else {
                                rgba(0)
                            })
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(palette.foreground))
                            .cursor_pointer()
                            .child(if expand {
                                "Expand all folders"
                            } else {
                                "Collapse all folders"
                            })
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.expand_all_focus.focus(window);
                                panel.toggle_all_expansion(cx);
                            }))
                            .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                                if !event.is_held
                                    && event.keystroke.modifiers.number_of_modifiers() == 0
                                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                                {
                                    panel.toggle_all_expansion(cx);
                                    cx.stop_propagation();
                                }
                            }))
                    }),
                )
                .children(show_clear.then(|| {
                    div()
                        .id("fixture-file-search-clear")
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .cursor_pointer()
                        .on_click(cx.listener(|panel, _, window, cx| {
                            panel
                                .search_input
                                .update(cx, |input, cx| input.set_draft("", cx));
                            panel.search_input.read(cx).focus(window);
                        }))
                        .child("Clear")
                }))
                .into_any_element()
        });
        let content = match &self.state {
            LoadState::Loading => div()
                .p_3()
                .text_color(rgb(palette.muted))
                .child(self.mode.loading_files()),
            LoadState::Failed(error) => div().p_3().text_color(rgb(palette.error)).child(*error),
            LoadState::Ready(tree) if tree.nodes.is_empty() => div()
                .p_3()
                .text_color(rgb(palette.muted))
                .child(self.mode.no_files()),
            LoadState::Ready(tree)
                if tree
                    .filtered
                    .as_ref()
                    .is_some_and(|filter| filter.shown.is_empty()) =>
            {
                div()
                    .p_3()
                    .text_color(rgb(palette.muted))
                    .child("No matching files.")
            }
            LoadState::Ready(tree) => div().flex().flex_col().flex_1().min_h_0().child(
                div()
                    .id("fixture-files-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.tree_scroll)
                    .py_1()
                    .children(tree.visible().into_iter().map(|(path, node, level)| {
                        let path = path.to_owned();
                        let active = tree.selected.as_deref() == Some(path.as_str());
                        let keyboard = focused && tree.cursor.as_deref() == Some(path.as_str());
                        let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
                        let filter_directory =
                            tree.filtered.is_some() && node.kind == Kind::Directory;
                        let glyph = match node.kind {
                            Kind::Directory if tree.is_expanded(&path) => "▾",
                            Kind::Directory if filter_directory => "·",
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
                                palette.muted
                            } else {
                                palette.foreground
                            }))
                            .when(active, |row| row.bg(rgb(palette.sidebar_active)))
                            .when(keyboard, |row| row.bg(rgba(palette.selection_rgba)))
                            .child(
                                div()
                                    .w(px(12.0))
                                    .text_color(rgb(palette.muted))
                                    .child(glyph),
                            )
                            .child(div().truncate().child(name))
                            .when(!filter_directory, |row| {
                                row.hover(|row| row.bg(rgb(palette.sidebar_active)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        let (changed, selected_file) = match &mut view.state {
                                            LoadState::Ready(tree) => {
                                                let is_file = tree
                                                    .nodes
                                                    .get(&path)
                                                    .is_some_and(|node| node.kind == Kind::File);
                                                let changed = tree.activate(&path);
                                                (changed, changed && is_file)
                                            }
                                            _ => (false, false),
                                        };
                                        if changed {
                                            view.sync_preview(cx);
                                        }
                                        if selected_file {
                                            view.preview_body_focus.focus(window);
                                        } else {
                                            view.focus(window);
                                        }
                                        cx.notify();
                                    }))
                            })
                    })),
            ),
        };
        let selected = self.preview.selected.as_ref().and_then(|preview| {
            if let LoadState::Ready(tree) = &self.state {
                tree.nodes.get(&preview.path).map(|node| {
                    let breadcrumbs = self.breadcrumbs(preview, tree, palette, window, cx);
                    let reveal = self.render_reveal_file(preview, tree, palette, window, cx);
                    let copy_path = self.render_copy_path(preview, palette, window, cx);
                    let breadcrumbs = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .flex_shrink_0()
                        .pr_2()
                        .child(breadcrumbs)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .children(reveal)
                                .children(copy_path)
                                .children(self.render_text_preview_action(
                                    preview,
                                    TextPreviewAction::Copy,
                                    palette,
                                    window,
                                    cx,
                                ))
                                .children(self.render_text_preview_action(
                                    preview,
                                    TextPreviewAction::Wrap,
                                    palette,
                                    window,
                                    cx,
                                )),
                        );
                    let comparison = self.render_compare(preview, palette, window, cx);
                    preview_area(
                        preview,
                        node.ignored,
                        breadcrumbs,
                        comparison,
                        palette,
                        PreviewFocus {
                            tabs: (self.mode == WorkspaceMode::Sample).then_some((
                                &self.preview_tabs_focus,
                                self.preview_tabs_focus.is_focused(window),
                            )),
                            body: (
                                &self.preview_body_focus,
                                self.preview_body_focus.is_focused(window),
                            ),
                        },
                        cx,
                    )
                    .into_any_element()
                })
            } else {
                None
            }
        });
        div()
            .id("fixture-files-panel")
            .track_focus(&self.focus)
            .tab_stop(true)
            .on_key_down(cx.listener(Self::keydown))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgba(palette.border_rgba))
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
                            .text_color(rgb(palette.muted))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| view.close_requested(cx)))
                            .child("Close"),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .pt_2()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(self.mode.title()),
            )
            .children((self.mode == WorkspaceMode::Local).then(|| {
                div()
                    .px_3()
                    .pt_1()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Only explicitly approved files are shown.")
            }))
            .children(search)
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
    fn preview_keyboard_scroll_is_bounded_and_leaves_other_commands_alone() {
        let event = |key| KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
        };
        let move_to = |key, y| preview_scroll_y(&event(key), px(y), px(140.), px(70.));
        assert_eq!(move_to("down", -18.), Some(px(-36.)));
        assert_eq!(move_to("up", -2.), Some(px(0.)));
        assert_eq!(move_to("pagedown", -100.), Some(px(-140.)));
        assert_eq!(move_to("pageup", -95.), Some(px(-25.)));
        assert_eq!(move_to("home", -100.), Some(px(0.)));
        assert_eq!(move_to("end", 0.), Some(px(-140.)));
        assert_eq!(move_to("secondary-f", -55.), None);
        assert_eq!(move_to("escape", -55.), None);
    }

    #[test]
    fn tree_arrows_move_within_loaded_folders_without_activating_files() {
        let mut tree = tree();
        tree.move_to_edge(false);
        assert_eq!(tree.cursor.as_deref(), Some("src"));
        assert!(!tree.move_horizontally(true));
        assert!(tree.is_expanded("src"));
        assert_eq!(tree.cursor.as_deref(), Some("src"));
        assert!(!tree.move_horizontally(true));
        assert_eq!(tree.cursor.as_deref(), Some("src/lib.rs"));
        assert!(tree.selected.is_none());
        assert!(tree.activate_cursor());
        assert!(!tree.move_horizontally(false));
        assert_eq!(tree.cursor.as_deref(), Some("src"));
        assert_eq!(tree.selected.as_deref(), Some("src/lib.rs"));
        assert!(tree.move_horizontally(false));
        assert!(!tree.is_expanded("src"));
        assert!(tree.selected.is_none());
        tree.move_to_edge(true);
        assert_eq!(tree.cursor.as_deref(), Some("README.md"));
    }

    #[test]
    fn tree_edges_keep_search_file_only_and_arrows_leave_search_expansion_alone() {
        let mut tree = tree();
        tree.set_filter("lib");
        tree.move_to_edge(false);
        assert_eq!(tree.cursor.as_deref(), Some("src/lib.rs"));
        assert!(!tree.move_horizontally(false));
        assert_eq!(tree.cursor.as_deref(), Some("src/lib.rs"));
        assert!(tree.is_expanded("src"));
        tree.set_filter("");
        assert!(!tree.is_expanded("src"));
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
    fn refresh_restores_search_cursor_selection_and_still_valid_folder_expansion() {
        let mut previous = tree();
        previous.activate("src");
        assert!(previous.set_filter("lib"));
        assert!(previous.activate("src/lib.rs"));
        let mut refreshed = tree();
        refreshed.restore_view(previous, "lib");
        assert_eq!(refreshed.selected.as_deref(), Some("src/lib.rs"));
        assert_eq!(refreshed.cursor.as_deref(), Some("src/lib.rs"));
        assert!(refreshed.expanded.contains("src"));
        assert!(refreshed.set_filter(""));
        assert_eq!(refreshed.cursor.as_deref(), Some("src"));
    }

    #[test]
    fn refresh_does_not_select_a_replacement_or_hidden_file() {
        let previous = || {
            let mut old = tree();
            old.activate("src");
            assert!(old.activate("src/lib.rs"));
            old
        };
        let mut missing = Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/other.rs", Kind::File),
        ])
        .unwrap();
        missing.restore_view(previous(), "");
        assert!(missing.selected.is_none());
        assert!(missing.expanded.contains("src"));

        let mut new_kind = Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/lib.rs", Kind::Directory),
        ])
        .unwrap();
        new_kind.restore_view(previous(), "");
        assert!(new_kind.selected.is_none());

        let mut filtered = tree();
        filtered.restore_view(previous(), "readme");
        assert!(filtered.selected.is_none());
        assert_eq!(filtered.cursor.as_deref(), Some("README.md"));
    }

    #[test]
    fn expand_all_uses_loaded_folders_and_collapse_clears_hidden_selection() {
        let mut tree = Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/deep", Kind::Directory),
            entry("src/deep/lib.rs", Kind::File),
            entry("empty", Kind::Directory),
            entry("README.md", Kind::File),
        ])
        .unwrap();
        assert_eq!(tree.expand_all_action(), Some(true));
        assert!(tree.toggle_all_expansion());
        assert_eq!(tree.expand_all_action(), Some(false));
        assert!(tree.expanded.contains("src") && tree.expanded.contains("src/deep"));
        assert!(!tree.expanded.contains("empty"));
        assert!(tree.selected.is_none());
        assert!(tree.activate("src/deep/lib.rs"));
        assert!(tree.toggle_all_expansion());
        assert_eq!(tree.cursor.as_deref(), Some("src"));
        assert!(tree.selected.is_none());
        assert!(tree.expanded.is_empty());

        assert!(tree.activate("README.md"));
        assert!(tree.toggle_all_expansion());
        assert!(tree.toggle_all_expansion());
        assert_eq!(tree.selected.as_deref(), Some("README.md"));
        assert_eq!(tree.cursor.as_deref(), Some("README.md"));
    }

    #[test]
    fn bulk_expansion_skips_ignored_subtrees_but_manual_open_and_search_still_work() {
        let mut tree = Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/lib.rs", Kind::File),
            WorkspaceEntry {
                ignored: true,
                ..entry("src/generated", Kind::Directory)
            },
            entry("src/generated/deep", Kind::Directory),
            entry("src/generated/deep/report.txt", Kind::File),
        ])
        .unwrap();

        assert!(tree.toggle_all_expansion());
        assert!(tree.is_expanded("src"));
        assert!(!tree.is_expanded("src/generated"));
        assert!(!tree.is_expanded("src/generated/deep"));
        assert!(tree.selected.is_none());

        tree.activate("src/generated");
        assert!(tree.is_expanded("src/generated"));
        assert!(!tree.is_expanded("src/generated/deep"));
        assert!(tree.toggle_all_expansion());
        assert!(tree.expanded.is_empty());

        assert!(tree.set_filter("report.txt"));
        assert!(
            tree.visible()
                .iter()
                .any(|(path, _, _)| *path == "src/generated/deep/report.txt")
        );
        assert!(tree.selected.is_none());
        assert!(tree.set_filter(""));
        assert!(tree.expanded.is_empty());
    }

    #[test]
    fn an_ignored_only_tree_can_collapse_a_manually_opened_folder() {
        let mut tree = Tree::new(vec![
            WorkspaceEntry {
                ignored: true,
                ..entry("cache", Kind::Directory)
            },
            entry("cache/index", Kind::File),
        ])
        .unwrap();
        assert_eq!(tree.expand_all_action(), None);
        tree.activate("cache");
        assert!(tree.is_expanded("cache"));
        assert_eq!(tree.expand_all_action(), Some(false));
        assert!(tree.toggle_all_expansion());
        assert!(!tree.is_expanded("cache"));
        assert_eq!(tree.expand_all_action(), None);
    }

    #[test]
    fn folder_wide_action_does_not_touch_search_or_empty_directory_only_trees() {
        let mut tree = tree();
        assert!(tree.toggle_all_expansion());
        let expanded = tree.expanded.clone();
        assert!(tree.set_filter("lib.rs"));
        assert_eq!(tree.expand_all_action(), None);
        assert!(!tree.toggle_all_expansion());
        assert!(tree.set_filter(""));
        assert_eq!(tree.expanded, expanded);

        let mut empty = Tree::new(vec![entry("empty", Kind::Directory)]).unwrap();
        assert_eq!(empty.expand_all_action(), None);
        assert!(!empty.toggle_all_expansion());
    }

    #[test]
    fn reveal_filtered_selection_clears_search_and_keeps_exact_file_selected() {
        let mut tree = Tree::new(vec![
            entry("docs", Kind::Directory),
            entry("docs/open.md", Kind::File),
            entry("src", Kind::Directory),
            entry("src/nested", Kind::Directory),
            entry("src/nested/Échantillon.rs", Kind::File),
            entry("src/shadow", Kind::Directory),
            entry("src/shadow/Échantillon.rs", Kind::File),
        ])
        .unwrap();
        let target = "src/nested/Échantillon.rs";
        tree.activate("docs");
        assert!(tree.is_expanded("docs"));
        assert!(!tree.reveal_filtered_selection(target));
        assert!(tree.set_filter("ÉCHANTILLON"));
        assert!(!tree.reveal_filtered_selection(target)); // cursor alone does not admit
        assert!(tree.activate(target));
        assert!(!tree.reveal_filtered_selection("src/shadow/Échantillon.rs"));
        assert!(!tree.reveal_filtered_selection("../secret"));
        assert!(tree.reveal_filtered_selection(target));
        assert!(tree.filtered.is_none());
        assert_eq!(tree.selected.as_deref(), Some(target));
        assert_eq!(tree.cursor.as_deref(), Some(target));
        assert_eq!(
            tree.expanded,
            BTreeSet::from(["docs".to_owned(), "src".to_owned(), "src/nested".to_owned()])
        );
        assert!(tree.visible().iter().any(|(path, ..)| *path == target));
        assert!(!tree.reveal_filtered_selection(target));
    }

    #[test]
    fn breadcrumbs_reveal_only_loaded_ancestors_without_changing_file_selection() {
        let mut tree = Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/nested", Kind::Directory),
            entry("src/nested/Échantillon.rs", Kind::File),
            entry("src/other", Kind::Directory),
            entry("src-old", Kind::Directory),
        ])
        .unwrap();
        let file = "src/nested/Échantillon.rs";
        assert!(tree.activate(file));
        assert_eq!(
            parent_paths(file).collect::<Vec<_>>(),
            ["src", "src/nested"]
        );
        assert_eq!(basename(file), "Échantillon.rs");
        assert!(!tree.reveal_selected_ancestor(file, "src/other"));
        assert!(!tree.reveal_selected_ancestor(file, "src-old"));
        assert!(!tree.reveal_selected_ancestor(file, file));
        assert!(!tree.reveal_selected_ancestor(file, "../secret"));
        assert!(!tree.reveal_selected_ancestor("src/another.rs", "src"));

        assert!(tree.reveal_selected_ancestor(file, "src/nested"));
        assert_eq!(tree.cursor.as_deref(), Some("src/nested"));
        assert_eq!(tree.selected.as_deref(), Some(file));
        assert_eq!(
            tree.expanded.iter().cloned().collect::<Vec<_>>(),
            ["src", "src/nested"]
        );
        assert!(tree.reveal_selected_ancestor(file, "src"));
        assert_eq!(tree.cursor.as_deref(), Some("src"));
        assert_eq!(tree.selected.as_deref(), Some(file));

        assert!(tree.set_filter("Échantillon"));
        assert!(!tree.reveal_selected_ancestor(file, "src"));
        assert_eq!(tree.filtered.as_ref().unwrap().query, "échantillon");
        assert_eq!(tree.selected.as_deref(), Some(file));
    }

    #[test]
    fn search_matches_relative_paths_and_keeps_only_matching_ancestors() {
        let mut tree = Tree::new(vec![
            entry("src", Kind::Directory),
            entry("src/lib", Kind::Directory),
            entry("src/lib/a.rs", Kind::File),
            entry("src/lib/Échantillon.rs", Kind::File),
            entry("README.md", Kind::File),
            entry("z-empty", Kind::Directory),
        ])
        .expect("valid fixture");
        tree.activate_cursor();
        assert!(tree.expanded.contains("src"));
        assert!(!tree.expanded.contains("src/lib"));
        assert!(tree.set_filter(" LiB/éCHANTILLON "));
        assert_eq!(
            tree.visible().iter().map(|row| row.0).collect::<Vec<_>>(),
            ["src", "src/lib", "src/lib/Échantillon.rs"]
        );
        assert_eq!(tree.cursor.as_deref(), Some("src/lib/Échantillon.rs"));
        assert!(!tree.activate("src/lib/a.rs"));
        assert!(!tree.activate("src/lib"));
        assert!(tree.activate_cursor());
        assert_eq!(tree.selected.as_deref(), Some("src/lib/Échantillon.rs"));

        assert!(tree.set_filter("z-empty"));
        assert!(
            tree.visible().is_empty(),
            "empty directories are not file results"
        );
        assert!(tree.set_filter("no match"));
        assert!(tree.visible().is_empty());
        assert!(tree.cursor.is_none());
        assert!(tree.selected.is_none());
        assert!(!tree.activate_cursor());
        assert!(tree.set_filter(""));
        assert_eq!(
            tree.visible().iter().map(|row| row.0).collect::<Vec<_>>(),
            ["src", "src/lib", "z-empty", "README.md"]
        );
        assert_eq!(tree.cursor.as_deref(), Some("src"));
    }

    #[test]
    fn search_moves_over_files_and_preserves_a_visible_selection() {
        let mut tree = tree();
        tree.activate("README.md");
        assert!(tree.set_filter("."));
        assert_eq!(tree.cursor.as_deref(), Some("README.md"));
        assert_eq!(tree.selected.as_deref(), Some("README.md"));
        tree.move_cursor(false);
        assert_eq!(tree.cursor.as_deref(), Some("src/lib.rs"));
        tree.move_cursor(false);
        assert_eq!(tree.cursor.as_deref(), Some("src/lib.rs"));
        assert!(tree.set_filter(&"x".repeat(MAX_QUERY_BYTES + 1)));
        assert!(tree.visible().is_empty());
        assert!(tree.selected.is_none());
        assert!(tree.set_filter("  "));
        assert_eq!(tree.cursor.as_deref(), Some("README.md"));
    }

    #[test]
    fn local_workspace_only_presents_content() {
        assert!(WorkspaceMode::Local.preview_tab(PreviewTab::Content) == PreviewTab::Content);
        assert!(WorkspaceMode::Local.preview_tab(PreviewTab::Diff) == PreviewTab::Content);
        assert!(WorkspaceMode::Sample.preview_tab(PreviewTab::Diff) == PreviewTab::Diff);
    }

    #[test]
    fn text_preview_actions_use_only_loaded_content_for_the_exact_selection() {
        use TextPreviewAction::{Copy, Wrap};

        let mut preview = PreviewSelection::default();
        let first = preview.select(Some("a.txt")).unwrap();
        assert_eq!(preview.text_action(first.request_id, "a.txt", Copy), None);
        let mut content = sample_preview("a.txt");
        content.text = "  exact preview\n".into();
        content.diff = Some("not copied".into());
        assert!(preview.apply(first.request_id, Ok(content)));
        assert_eq!(preview.text_action(first.request_id, "b.txt", Copy), None);
        assert_eq!(
            preview.text_action(first.request_id, "a.txt", Copy),
            Some(Some("  exact preview\n".into()))
        );
        assert_eq!(
            preview.text_action(first.request_id, "a.txt", Wrap),
            Some(None)
        );
        assert!(preview.selected.as_ref().unwrap().wrap_preview);
        preview.selected.as_mut().unwrap().tab = PreviewTab::Diff;
        assert_eq!(preview.text_action(first.request_id, "a.txt", Copy), None);
        assert_eq!(preview.text_action(first.request_id, "a.txt", Wrap), None);

        let second = preview.select(Some("b.txt")).unwrap();
        assert!(!preview.selected.as_ref().unwrap().wrap_preview);
        assert_eq!(preview.text_action(first.request_id, "a.txt", Copy), None);
        let mut content = sample_preview("b.txt");
        content.text = "binary\0".into();
        assert!(preview.apply(second.request_id, Ok(content)));
        assert_eq!(preview.text_action(second.request_id, "b.txt", Copy), None);
        assert_eq!(preview.text_action(second.request_id, "b.txt", Wrap), None);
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
    fn approved_compare_requires_ready_exact_selection_and_ignores_late_results() {
        let mut preview = PreviewSelection::default();
        let original = preview.select(Some("file.txt")).unwrap();
        assert!(
            preview
                .begin_compare(true, "file.txt", original.request_id)
                .is_none()
        );
        assert!(preview.apply(original.request_id, Ok(sample_preview("file.txt"))));
        assert!(
            preview
                .begin_compare(false, "file.txt", original.request_id)
                .is_none()
        );
        assert!(
            preview
                .begin_compare(true, "other.txt", original.request_id)
                .is_none()
        );
        let compare = preview
            .begin_compare(true, "file.txt", original.request_id)
            .unwrap();
        assert!(
            preview
                .begin_compare(true, "file.txt", original.request_id)
                .is_none()
        );
        assert!(preview.finish_compare(&compare, Ok(ApprovedGitComparison::Matches)));
        assert!(!preview.finish_compare(&compare, Err("duplicate")));
        let repeated = preview
            .begin_compare(true, "file.txt", original.request_id)
            .unwrap();
        assert_ne!(compare.request_id, repeated.request_id);
        assert!(!preview.finish_compare(&compare, Ok(ApprovedGitComparison::Different)));
        preview.select(None);
        let reopened = preview.select(Some("file.txt")).unwrap();
        assert!(preview.apply(reopened.request_id, Ok(sample_preview("file.txt"))));
        let current = preview
            .begin_compare(true, "file.txt", reopened.request_id)
            .unwrap();
        assert!(!preview.finish_compare(&repeated, Ok(ApprovedGitComparison::Different)));
        assert!(preview.finish_compare(&current, Ok(ApprovedGitComparison::NotIndexed)));
    }

    #[test]
    fn copy_path_targets_only_the_exact_safe_relative_selection() {
        let mut preview = PreviewSelection::default();
        let path = "src/資料 and file.rs";
        let opened = preview.select(Some(path)).unwrap();
        assert_eq!(
            preview.copy_relative_path(opened.request_id, "README.md"),
            None
        );
        assert!(!preview.selected.as_ref().unwrap().copied_path);
        assert_eq!(
            preview.copy_relative_path(opened.request_id, path),
            Some(path)
        );
        assert!(preview.selected.as_ref().unwrap().copied_path);
        preview.select(None);
        let reopened = preview.select(Some(path)).unwrap();
        assert!(!preview.selected.as_ref().unwrap().copied_path);
        assert_eq!(preview.copy_relative_path(opened.request_id, path), None);
        assert_eq!(
            preview.copy_relative_path(reopened.request_id, path),
            Some(path)
        );
        for unsafe_path in [
            "/etc/hosts",
            "../outside",
            "bad\nname",
            "src/bidi\u{202e}rs",
            ".git/config",
        ] {
            let request = preview.select(Some(unsafe_path)).unwrap();
            assert_eq!(
                preview.copy_relative_path(request.request_id, unsafe_path),
                None
            );
        }
    }

    #[test]
    fn approved_compare_activation_only_takes_fresh_unmodified_enter_or_space() {
        let key = |name, is_held| {
            compare_activation(&KeyDownEvent {
                keystroke: gpui::Keystroke::parse(name).unwrap(),
                is_held,
            })
        };
        assert!(key("enter", false));
        assert!(key("space", false));
        assert!(!key("enter", true));
        assert!(!key("ctrl-enter", false));
        assert!(!key("shift-space", false));
        assert!(!key("escape", false));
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
        for palette in [
            appearance::Appearance::Dark.palette(),
            appearance::Appearance::Light.palette(),
        ] {
            assert_eq!(diff_line_color("--- a/README.md", palette), palette.muted);
            assert_eq!(diff_line_color("+++ b/README.md", palette), palette.muted);
            assert_eq!(diff_line_color("@@ -1 +1,2 @@", palette), palette.info);
            assert_eq!(diff_line_color("+New", palette), palette.positive);
            assert_eq!(diff_line_color("-Old", palette), palette.error);
            assert_eq!(diff_line_color(" Context", palette), palette.foreground);
        }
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
