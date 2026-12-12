//! The files tab: the workspace tree with search, and an editable preview of
//! one file (FileBrowserPanel.tsx and FilePreviewPanel.tsx).
//!
//! Listings, searches and reads go to `projects.listEntries`,
//! `projects.searchEntries` and `projects.readFile`; `files` holds the logic.

mod editor;
mod raster;
use super::side_panel::controls::tool;

use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, StyledText, Subscription, Task, UniformListScrollHandle, Window,
    div, px, rgba, uniform_list, img, ObjectFit, StyledImage,
};
use serde_json::Value;

use crate::{
    app::{
        icons::{Icon, icon},
        theme::{self, METRICS, Theme},
    },
    composer::Composer,
    live::store::LiveStore,
    rpc::RpcError,
};

use super::{
    files::{self, Crumb, Entry, Line, Preview, Tree},
    markdown, markdown_view,
    style::{self, CODE_SIZE, ChatFonts, with_alpha},
    syntax::SyntaxPalette,
    widgets,
};

const ROW_HEIGHT: f32 = 26.;
const LINE_HEIGHT: f32 = 20.;

enum Opened {
    Loading(String),
    Raster { path: String, raster: raster::Raster },
    Ready { preview: Preview, lines: Rc<Vec<Line>> },
    Failed { path: String, message: String },
}

struct Results {
    query: String,
    entries: Vec<Entry>,
    truncated: bool,
    failed: Option<String>,
}

pub(crate) struct FilesPanel {
    store: Entity<LiveStore>,
    workspace: Option<(String, String)>,
    tree: Tree,
    search: Entity<Composer>,
    asked: String,
    results: Option<Results>,
    opened: Option<Opened>,
    markdown_blocks: Option<Vec<markdown::Block>>,
    show_source: bool,
    read_task: Option<Task<()>>,
    edit: Option<editor::Edit>,
    error: Option<String>,
    preview_scroll: UniformListScrollHandle,
    tasks: Vec<Task<()>>,
    search_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The directory a thread works in and the name of its project.
pub(crate) fn workspace_of(store: &LiveStore) -> Option<(String, String)> {
    let thread = store.selected.as_deref().and_then(|id| store.shell.thread(id))?;
    let project = store.shell.project(&thread.project_id)?;
    let cwd = thread
        .raw
        .get("worktreePath")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map_or_else(|| project.workspace_root.clone(), str::to_owned);
    Some((cwd, project.title.clone()))
}

fn failure_message(error: &RpcError) -> String {
    if let RpcError::Failed(body) = error
        && let Some(message) = files::read_failure(body)
    {
        return message.to_owned();
    }
    error.message()
}

impl FilesPanel {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| Composer::with_placeholder("Search files", false, cx));
        let subscriptions = vec![cx.observe(&search, |view, _, cx| view.query_changed(cx))];
        Self {
            store,
            workspace: None,
            tree: Tree::default(),
            search,
            asked: String::new(),
            results: None,
            opened: None,
            markdown_blocks: None,
            show_source: false,
            read_task: None,
            edit: None,
            error: None,
            preview_scroll: UniformListScrollHandle::new(),
            tasks: Vec::new(),
            search_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Follows the open thread: a different workspace starts a fresh tree.
    fn follow_workspace(&mut self, cx: &mut Context<Self>) {
        let current = workspace_of(self.store.read(cx));
        if current == self.workspace {
            return;
        }
        self.remember_edit(cx);
        self.edit = None;
        self.workspace = current;
        self.tree = Tree::default();
        self.results = None;
        self.opened = None;
        self.read_task = None;
        self.markdown_blocks = None;
        self.error = None;
        self.tasks.clear();
        self.search_task = None;
        self.asked.clear();
        self.load_directory(String::new(), cx);
        self.query_changed(cx);
    }

    fn call(&mut self, request: (&'static str, Value), cx: &mut Context<Self>, done: impl FnOnce(&mut Self, Result<Value, RpcError>, &mut Context<Self>) + 'static) {
        let Some(client) = self.store.read(cx).client() else {
            done(self, Err(RpcError::Closed), cx);
            return;
        };
        let (tag, payload) = request;
        let task = cx.spawn(async move |this, cx| {
            let reply = client.request(tag, payload).recv().await;
            let _ = this.update(cx, |view, cx| {
                done(view, reply, cx);
                cx.notify();
            });
        });
        self.tasks.push(task);
    }

    fn load_directory(&mut self, directory: String, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.workspace.clone() else { return };
        self.tree.start_loading(&directory);
        let request = files::list_request(&cwd, &directory);
        self.call(request, cx, move |view, reply, _| match reply {
            Ok(reply) => {
                view.error = None;
                view.tree.finish(&directory, files::parse_listing(&reply, &directory));
            }
            Err(error) => {
                view.tree.fail(&directory);
                view.error = Some(failure_message(&error));
            }
        });
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        for directory in self.tree.invalidate() {
            self.load_directory(directory, cx);
        }
        self.error = None;
        cx.notify();
    }

    fn toggle_directory(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.tree.toggle(path) {
            self.load_directory(path.to_owned(), cx);
        }
        cx.notify();
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.tree.all_expanded() {
            self.tree.collapse_all();
        } else {
            for path in self.tree.expand_all() {
                self.load_directory(path, cx);
            }
        }
        cx.notify();
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).draft().trim().to_owned();
        if query == self.asked {
            return;
        }
        self.asked = query.clone();
        self.search_task = None;
        if query.is_empty() {
            self.results = None;
            cx.notify();
            return;
        }
        let Some((cwd, _)) = self.workspace.clone() else { return };
        let Some(client) = self.store.read(cx).client() else { return };
        let (tag, payload) = files::search_request(&cwd, &query);
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let reply = client.request(tag, payload).recv().await;
            let _ = this.update(cx, |view, cx| {
                if view.asked != query {
                    return;
                }
                view.results = Some(match reply {
                    Ok(reply) => {
                        let (entries, truncated) = files::parse_search(&reply);
                        Results { query, entries, truncated, failed: None }
                    }
                    Err(error) => Results { query, entries: Vec::new(), truncated: false, failed: Some(failure_message(&error)) },
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_file(&mut self, path: String, dark: bool, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.workspace.clone() else { return };
        self.markdown_blocks = None;
        self.show_source = false;
        self.preview_scroll = UniformListScrollHandle::new();
        self.opened = Some(Opened::Loading(path.clone()));
        let Some(client) = self.store.read(cx).client() else {
            self.opened = Some(Opened::Failed { path, message: "Reconnect to read files.".into() });
            return;
        };
        let (tag, mut payload) = files::read_request(&cwd, &path);
        payload["imagePreview"] = Value::Bool(true);
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let reply = client.request(tag, payload).recv().await;
            let opened = match reply {
                Ok(reply) if reply.get("imageBase64").is_some() => {
                    match cx.background_executor().spawn(async move { raster::decode(reply) }).await {
                        Ok(raster) => Opened::Raster { path, raster },
                        Err(error) => Opened::Failed { path, message: error.into() },
                    }
                }
                Ok(reply) => match files::parse_preview(&path, &reply) {
                    Some(preview) => {
                        let palette = SyntaxPalette::for_dark(dark);
                        let runs = markdown_view::code_runs(&files::language_of(&path), &preview.text, &palette, dark);
                        let lines = Rc::new(files::split_lines(&preview.text, &runs, files::PREVIEW_LINE_LIMIT));
                        Opened::Ready { preview, lines }
                    }
                    None => Opened::Failed { path, message: "The server sent a file this client cannot read.".into() },
                },
                Err(error) => Opened::Failed { path, message: failure_message(&error) },
            };
            let _ = this.update(cx, |view, cx| {
                if let Opened::Ready { preview, .. } = &opened
                    && files::is_markdown(&preview.path)
                    && preview.text.len() <= 128 * 1024
                {
                    view.markdown_blocks = Some(markdown::parse(&preview.text, false));
                }
                view.opened = Some(opened);
                cx.notify();
            });
        }));
    }

    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_edit(cx);
        self.edit = None;
        self.close_file(cx);
        self.search.read(cx).focus(window);
    }

    fn close_file(&mut self, cx: &mut Context<Self>) {
        self.opened = None;
        self.read_task = None;
        self.markdown_blocks = None;
        cx.notify();
    }

    fn entry_row(id: SharedString, depth: usize, glyph: Icon, name: String, detail: Option<String>, faded: bool, loading: bool, theme: Theme) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(ROW_HEIGHT))
            .pl(px(8. + 12. * depth as f32))
            .pr(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(rgba(theme.accent)))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(if faded { with_alpha(theme.foreground, 0.5) } else { theme.foreground }))
            .child(icon(glyph, 14., theme.muted_foreground))
            .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
            .children(detail.map(|detail| div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(detail)))
            .children(loading.then(|| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("\u{2026}")))
    }

    fn header(&mut self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let all = self.tree.all_expanded();
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .h(px(36.))
            .mb(px(4.))
            .flex_shrink_0()
            .px(px(8.))
            .child(tool("files-refresh", "Refresh files", Icon::RefreshCw, theme, false, self.tree.is_loading(""))
                .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(METRICS.radius_md))
                    .bg(rgba(with_alpha(theme.muted, 0.5)))
                    .child(icon(Icon::Search, 14., theme.muted_foreground))
                    .child(div().flex_1().min_w_0().child(self.search.clone())),
            )
            .children(self.tree.rows().iter().any(|row| row.directory).then(|| {
                tool("files-expand", if all { "Collapse all folders" } else { "Expand all folders" },
                    if all { Icon::ChevronsDownUp } else { Icon::ChevronsUpDown }, theme, false, false)
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_all(cx)))
            }))
            .into_any_element()
    }

    fn tree_body(&mut self, theme: Theme, dark: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut column = div().id("files-tree").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().py(px(4.));
        if let Some(results) = &self.results {
            let rows: Vec<(Entry, String)> = results.entries.iter().map(|entry| (entry.clone(), files::parent_of(&entry.path).to_owned())).collect();
            if let Some(message) = &results.failed {
                column = column.child(div().p(px(12.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message.clone()));
            } else if rows.is_empty() {
                column = column.child(div().px(px(12.)).py(px(16.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(format!("No files match \u{201c}{}\u{201d}.", results.query)));
            }
            for (entry, parent) in rows {
                let path = entry.path.clone();
                let directory = entry.directory;
                let row = Self::entry_row(SharedString::from(format!("hit-{path}")), 0, if directory { Icon::Folder } else { Icon::File }, files::name_of(&path).to_owned(), (!parent.is_empty()).then_some(parent), entry.ignored, false, theme)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if directory {
                            view.search.update(cx, |search, cx| search.set_draft("", cx));
                        } else {
                            view.open_file(path.clone(), dark, cx);
                        }
                        cx.notify();
                    }));
                column = column.child(row);
            }
            if results.truncated {
                column = column.child(div().px(px(12.)).py(px(8.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("Showing the first results. Narrow the search to see more."));
            }
            return column.into_any_element();
        }
        let rows = self.tree.rows();
        if rows.is_empty() {
            let message = if self.tree.is_loading("") { "Loading files\u{2026}" } else { "No files in this workspace." };
            return column.child(div().px(px(12.)).py(px(16.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(message)).into_any_element();
        }
        for row in rows {
            let path = row.path.clone();
            let glyph = match (row.directory, row.expanded) {
                (true, true) => Icon::FolderOpen,
                (true, false) => Icon::Folder,
                _ => Icon::File,
            };
            let directory = row.directory;
            let element = Self::entry_row(SharedString::from(format!("node-{path}")), row.depth, glyph, row.name.clone(), None, row.ignored, row.loading, theme)
                .on_click(cx.listener(move |view, _, _, cx| {
                    if directory {
                        view.toggle_directory(&path, cx);
                    } else {
                        view.open_file(path.clone(), dark, cx);
                        cx.notify();
                    }
                }));
            column = column.child(element);
        }
        column.into_any_element()
    }

    fn crumbs(&self, path: &str, theme: Theme) -> AnyElement {
        let project = self.workspace.as_ref().map_or("", |(_, project)| project.as_str());
        let crumbs: Vec<Crumb> = files::breadcrumbs(project, path);
        let last = crumbs.len().saturating_sub(1);
        let mut row = div().flex().items_center().gap(px(4.)).min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(METRICS.text_sm));
        for (index, crumb) in crumbs.into_iter().enumerate() {
            if index > 0 {
                row = row.child(icon(Icon::ChevronRight, 12., theme.muted_foreground));
            }
            row = row.child(div().text_color(rgba(if index == last { theme.foreground } else { theme.muted_foreground })).child(crumb.label));
        }
        row.into_any_element()
    }

    fn preview_body(&mut self, window: &mut Window, theme: Theme, dark: bool, fonts: &ChatFonts, cx: &mut Context<Self>) -> AnyElement {
        let back = widgets::ghost("files-back", "Files", theme).on_click(cx.listener(|view, _, _, cx| view.close_file(cx)));
        let (title, body, meta): (String, AnyElement, String) = match self.opened.as_ref() {
            Some(Opened::Loading(path)) => (path.clone(), div().p(px(12.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child("Loading\u{2026}").into_any_element(), String::new()),
            Some(Opened::Failed { path, message }) => (path.clone(), div().p(px(12.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message.clone()).into_any_element(), String::new()),
            Some(Opened::Raster { path, raster }) => (
                path.clone(),
                div().flex_1().min_h_0().min_w_0().p_3().overflow_hidden()
                    .child(img(raster.image.clone()).size_full().object_fit(ObjectFit::Contain))
                    .into_any_element(),
                raster.meta.clone(),
            ),
            Some(Opened::Ready { preview, .. }) if !self.show_source && self.markdown_blocks.is_some() => {
                let look = markdown_view::Look::new(theme, fonts.clone(), theme.foreground);
                let body = markdown_view::render(&format!("file-markdown-{}", preview.path),
                    self.markdown_blocks.as_deref().unwrap_or_default(), &look, window, cx);
                (preview.path.clone(), div().id("markdown-preview").flex_1().min_h_0()
                    .overflow_y_scroll().p_3().child(body).into_any_element(), style_bytes(preview.bytes))
            }
            Some(Opened::Ready { preview, lines }) => {
                let lines = lines.clone();
                let count = lines.len();
                let width = files::gutter_width(count) as f32 * CODE_SIZE * 0.6 + 12.;
                let palette = SyntaxPalette::for_dark(dark);
                let mono = fonts.mono.clone();
                let list = uniform_list("file-lines", count, move |range, _, _: &mut App| {
                    range
                        .filter_map(|index| lines.get(index).map(|line| (index, line)))
                        .map(|(index, line)| {
                            let mut position = 0;
                            let highlights: Vec<_> = line
                                .runs
                                .iter()
                                .map(|(len, color)| {
                                    let range = position..position + len;
                                    position += len;
                                    (range, gpui::HighlightStyle { color: Some(rgba(*color).into()), ..Default::default() })
                                })
                                .collect();
                            div()
                                .flex()
                                .h(px(LINE_HEIGHT))
                                .font_family(mono.clone())
                                .text_size(px(CODE_SIZE))
                                .child(div().w(px(width)).flex_shrink_0().pr(px(8.)).flex().justify_end().text_color(rgba(theme.muted_foreground)).child((index + 1).to_string()))
                                .child(div().whitespace_nowrap().text_color(rgba(palette.foreground)).child(if line.text.is_empty() {
                                    div().into_any_element()
                                } else {
                                    StyledText::new(line.text.clone()).with_highlights(highlights).into_any_element()
                                }))
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(self.preview_scroll.clone())
                .flex_1()
                .min_h_0();
                let mut meta = format!("{}", style_bytes(preview.bytes));
                if preview.truncated || count >= files::PREVIEW_LINE_LIMIT {
                    meta.push_str(" \u{b7} truncated");
                }
                if preview.read_only {
                    meta.push_str(" \u{b7} read only");
                }
                (preview.path.clone(), list.into_any_element(), meta)
            }
            None => (String::new(), div().into_any_element(), String::new()),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(40.))
                    .flex_shrink_0()
                    .px(px(8.))
                    .border_b_1()
                    .border_color(rgba(with_alpha(theme.border, 0.6)))
                    .child(back)
                    .child(div().flex_1().min_w_0().child(self.crumbs(&title, theme)))
                    .children(self.markdown_blocks.is_some().then(|| widgets::ghost("file-markdown-mode", if self.show_source { "Preview" } else { "Source" }, theme)
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.show_source = !panel.show_source;
                            cx.notify();
                        }))))
                    .children(self.can_edit().then(|| widgets::ghost("edit-file", if self.has_draft(&title, cx) { "Resume draft" } else { "Edit" }, theme)
                        .on_click(cx.listener(|panel, _, window, cx| panel.start_edit(window, cx)))))
                    .children((!meta.is_empty()).then(|| div().flex_shrink_0().text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground)).child(meta))),
            )
            .child(div().flex().flex_col().flex_1().min_h_0().py(px(4.)).bg(rgba(theme.background)).child(body))
            .into_any_element()
    }
}

fn style_bytes(bytes: u64) -> String {
    super::timeline::attachment_size(bytes)
}

impl Render for FilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_workspace(cx);
        let theme = theme::current(cx);
        let dark = style::is_dark(&theme);
        let fonts = style::fonts(cx);
        let root = div().flex().flex_col().flex_1().min_h_0().min_w_0().bg(rgba(theme.background)).text_color(rgba(theme.foreground));
        if self.workspace.is_none() {
            return root.child(div().p(px(16.)).text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground)).child("Open a thread to browse its files.")).into_any_element();
        }
        if let Some(editor) = self.editor_body(theme, &fonts, dark, cx) {
            return root.child(editor).into_any_element();
        }
        if self.opened.is_some() {
            return root.child(self.preview_body(window, theme, dark, &fonts, cx)).into_any_element();
        }
        let header = self.header(theme, cx);
        let body = self.tree_body(theme, dark, cx);
        root.child(header)
            .children(self.error.clone().map(|message| div().px(px(12.)).py(px(8.)).text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(message)))
            .child(body)
            .font_weight(FontWeight::NORMAL)
            .into_any_element()
    }
}
