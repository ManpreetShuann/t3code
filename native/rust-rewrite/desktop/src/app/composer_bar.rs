//! The controls under the composer's text field: the model picker, the
//! runtime-mode menu, the plan toggle and the Send/Stop button.
//!
//! The original is `ComposerControlsBar` / `ComposerFooterControls` /
//! `ComposerPrimaryActions` around `ModelPickerContent`. Which rows the picker
//! lists, how a search ranks them and what each control shows come from
//! `logic::model_picker` and `logic::compose_state`, which are tested against
//! the original's behaviour; this file only draws them. Nothing here has been
//! seen on a screen.

mod preview;

use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, KeyDownEvent, Render,
    Subscription, Task, Window, deferred, div, prelude::*, px, relative, rgba,
};
use serde_json::json;

use crate::{
    composer::{Composer, MenuKey, PastedContent},
    live::{
        config::ConfigStore,
        drafts::{DraftBook, key_for},
        commands::ThreadAction,
        compose::ComposeOptions,
        server_config::ServerConfig,
        store::LiveStore,
    },
};

use super::{
    branch_picker::BranchStrip,
    project_picker::{ProjectPicked, ProjectPicker},
    logic::{
        attachments::{self, Attachment, Delivery},
        compose_state::{Effective, effective},
        composer_logic::{BuiltinAvailability, SlashKind, Trigger, TriggerKind, detect_trigger, is_clear_command, parse_side_chat_command},
        composer_menu::{self, MenuItem, ProviderContext, Selection},
        model_picker::{
            ModelSelection, PickerInput, PickerRow, PickerState, Tab, is_picker_ready,
            picker_rows, sidebar_entries,
        },
    },
    theme::{METRICS, Theme, current},
};

/// Sizes taken from the original's class names.
pub(crate) struct Bar {
    /// `ComposerPrimaryActions.tsx`: the send pill is `h-7` (28px) and `px-4`.
    pub(crate) send_height: f32,
    pub(crate) send_padding: f32,
    /// `ComposerPrimaryActions.tsx`: `gap-2` between the footer's actions.
    pub(crate) gap: f32,
    /// `ModelPickerContent.tsx`: the list is `max-h-86.5` (346px).
    pub(crate) picker_height: f32,
    pub(crate) picker_width: f32,
    pub(crate) picker_sidebar_width: f32,
    /// `ComposerPermissionsSection`: the permissions popup is `w-72`.
    pub(crate) runtime_menu_width: f32,
    pub(crate) control_height: f32,
}

pub(crate) const BAR: Bar = Bar {
    send_height: 28.,
    send_padding: 16.,
    gap: 8.,
    picker_height: 346.,
    picker_width: 520.,
    picker_sidebar_width: 132.,
    runtime_menu_width: 288.,
    control_height: 28.,
};

pub(crate) struct SendClicked(pub(crate) Delivery);

/// The project chosen for the next new thread.
pub(crate) struct ProjectChosen(pub(crate) String);

/// `ComposerCommandMenu.tsx`: the menu's height is capped; rows are `text-xs`.
pub(crate) const MENTION_MENU_MAX_HEIGHT: f32 = 280.;
/// `useComposerMenuItems.ts`: how many workspace entries one `@` search asks for.
const PATH_SEARCH_LIMIT: u64 = 80;

struct Mention {
    trigger: Trigger,
    items: Vec<MenuItem>,
    highlight: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Closed,
    Model,
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TabChoice {
    Favorites,
    Instance(String),
}

pub(crate) struct ComposerBar {
    store: Entity<LiveStore>,
    config: Entity<ServerConfig>,
    editor: Entity<Composer>,
    search: Entity<Composer>,
    chosen: ComposeOptions,
    menu: Menu,
    tab: TabChoice,
    picker: PickerState,
    shown_thread: Option<String>,
    branch: Entity<BranchStrip>,
    project_picker: Entity<ProjectPicker>,
    mention: Option<Mention>,
    dismissed: Option<usize>,
    path_query: Option<(String, String)>,
    fresh_drafts: std::collections::HashSet<String>,
    menu_scroll: gpui::ScrollHandle,
    path_items: Vec<MenuItem>,
    path_task: Option<Task<()>>,
    project: Option<String>,
    focus_search: bool,
    drafts: DraftBook,
    draft_dir: Option<std::path::PathBuf>,
    draft_key: String,
    draft_save: Option<Task<()>>,
    file_drafts: std::collections::HashMap<String, Vec<Attachment>>,
    preview: Option<(u64, preview::Preview)>,
    next_attachment: u64,
    attach_problem: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SendClicked> for ComposerBar {}
impl EventEmitter<ProjectChosen> for ComposerBar {}

impl ComposerBar {
    pub(crate) fn new(
        store: Entity<LiveStore>,
        config: Entity<ServerConfig>,
        editor: Entity<Composer>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| Composer::with_placeholder("Search models", true, cx));
        let draft_dir = ConfigStore::default_location().map(|config| config.directory().to_path_buf());
        let drafts = draft_dir.as_deref().map(DraftBook::load).unwrap_or_default();
        let draft_key = key_for(None, None);
        let restored = drafts.get(&draft_key).to_owned();
        if !restored.is_empty() {
            editor.update(cx, |editor, cx| editor.set_draft(&restored, cx));
        }
        let branch = cx.new(|cx| BranchStrip::new(store.clone(), cx));
        let project_picker = cx.new(|cx| ProjectPicker::new(store.clone(), cx));
        let subscriptions = vec![
            cx.observe(&store, |bar, store, cx| {
                let selected = store.read(cx).selected.clone();
                if selected != bar.shown_thread {
                    bar.shown_thread = selected;
                    let files = std::mem::take(&mut bar.chosen.attachments);
                    bar.chosen = ComposeOptions { attachments: files, ..ComposeOptions::default() };
                    bar.menu = Menu::Closed;
                    bar.switch_draft(cx);
                }
                cx.notify();
            }),
            cx.observe(&config, |bar, _, cx| {
                bar.refresh_mention(cx);
                cx.notify();
            }),
            cx.observe(&editor, |bar, _, cx| {
                bar.remember_draft(cx);
                bar.refresh_mention(cx);
                cx.notify();
            }),
            cx.observe(&search, |_, _, cx| cx.notify()),
            cx.subscribe(&editor, |bar, _, key: &MenuKey, cx| bar.menu_key(*key, cx)),
            cx.subscribe(&editor, |bar, _, pasted: &PastedContent, cx| bar.pasted(pasted.clone(), cx)),
            cx.subscribe(&project_picker, |bar, _, ProjectPicked(id): &ProjectPicked, cx| {
                bar.set_compose_project(Some(id.clone()), cx);
                cx.emit(ProjectChosen(id.clone()));
            }),
        ];
        editor.update(cx, |editor, _| editor.set_paste_attachments(true));
        Self {
            store,
            config,
            editor,
            search,
            chosen: ComposeOptions::default(),
            menu: Menu::Closed,
            tab: TabChoice::Favorites,
            picker: PickerState::default(),
            shown_thread: None,
            branch,
            project_picker,
            mention: None,
            dismissed: None,
            path_query: None,
            fresh_drafts: Default::default(),
            menu_scroll: gpui::ScrollHandle::new(),
            path_items: Vec::new(),
            path_task: None,
            project: None,
            focus_search: false,
            drafts,
            draft_dir,
            draft_key,
            draft_save: None,
            file_drafts: Default::default(),
            preview: None,
            next_attachment: 1,
            attach_problem: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn workspace_ready(&self, cx: &gpui::App) -> bool {
        self.branch.read(cx).workspace_ready(cx)
    }

    fn sync_attachments(&mut self, cx: &mut Context<Self>) {
        let files = &self.chosen.attachments;
        if self.preview.as_ref().is_some_and(|(key, _)| !files.iter().any(|file| file.key == *key)) {
            self.preview = None;
        }
        self.editor.update(cx, |editor, _| editor.set_has_attachments(!files.is_empty()));
        cx.notify();
    }

    fn add_attachment(&mut self, build: impl FnOnce(u64, &[Attachment]) -> Attachment, cx: &mut Context<Self>) {
        let key = self.next_attachment;
        self.next_attachment += 1;
        let candidate = build(key, &self.chosen.attachments);
        match attachments::admit(&self.chosen.attachments, candidate) {
            Ok(attachment) => {
                self.chosen.attachments.push(attachment);
                self.attach_problem = None;
                self.sync_attachments(cx);
            }
            Err(problem) => self.attach_problem = Some(problem),
        }
        cx.notify();
    }

    pub(crate) fn attach_paths(&mut self, paths: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        let mut problem = None;
        for path in paths {
            let size = match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => meta.len(),
                _ => {
                    problem = Some(format!("Choose a readable file instead of {}.", path.display()));
                    continue;
                }
            };
            self.add_attachment(|key, _| attachments::from_path(key, path, size), cx);
            if let Some(error) = self.attach_problem.take() { problem = Some(error); }
        }
        self.attach_problem = problem;
        cx.notify();
    }

    fn pasted(&mut self, content: PastedContent, cx: &mut Context<Self>) {
        match content {
            PastedContent::Image { mime, bytes } => {
                self.add_attachment(|key, existing| attachments::from_pasted_image(key, mime, bytes, existing), cx)
            }
            PastedContent::Text(text) => {
                self.add_attachment(|key, existing| attachments::from_pasted_text(key, text, existing), cx)
            }
        }
    }

    fn pick_files(&mut self, cx: &mut Context<Self>) {
        let draft = self.draft_key.clone();
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                let _ = this.update(cx, |bar, cx| {
                    if draft == bar.draft_key { bar.attach_paths(paths, cx); }
                });
            }
        })
        .detach();
    }

    fn attachment_chips(&self, theme: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chosen.attachments.is_empty() && self.attach_problem.is_none() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_1()
                .children(self.chosen.attachments.iter().map(|attachment| {
                    let key = attachment.key;
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .h(px(BAR.control_height))
                        .rounded(px(METRICS.radius_md))
                        .border_1()
                        .border_color(rgba(theme.border))
                        .text_size(px(METRICS.text_xs))
                        .child(div().id(gpui::SharedString::from(format!("preview-attachment-{key}")))
                            .max_w(px(180.)).truncate().cursor_pointer().hover(|s| s.text_color(rgba(theme.primary)))
                            .child(attachment.name.clone())
                            .on_click(cx.listener(move |bar, _, _, cx| bar.toggle_preview(key, cx))))
                        .child(
                            div()
                                .text_color(rgba(theme.muted_foreground))
                                .child(attachments::size_label(attachment.size)),
                        )
                        .child(
                            div()
                                .id(gpui::SharedString::from(format!("remove-attachment-{key}")))
                                .cursor_pointer()
                                .px_1()
                                .text_color(rgba(theme.muted_foreground))
                                .hover(|style| style.text_color(rgba(theme.foreground)))
                                .child("×")
                                .on_click(cx.listener(move |bar, _, _, cx| {
                                    bar.chosen.attachments.retain(|a| a.key != key);
                                    bar.attach_problem = None;
                                    bar.sync_attachments(cx);
                                })),
                        )
                }))
                .when(self.chosen.attachments.len() > 1, |row| row.child(
                    div().id("remove-all-attachments").cursor_pointer()
                        .text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground))
                        .child("Remove all").on_click(cx.listener(|bar, _, _, cx| {
                            bar.chosen.attachments.clear();
                            bar.attach_problem = None;
                            bar.sync_attachments(cx);
                        }))))
                .when_some(self.attach_problem.clone(), |row, problem| {
                    row.child(
                        div()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.error_foreground))
                            .child(problem),
                    )
                })
                .into_any_element(),
        )
    }

    /// The project a new thread would start in, for `@` searches before a thread exists.
    pub(crate) fn set_compose_project(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        self.branch
            .update(cx, |branch, cx| branch.set_project(project.clone(), cx));
        self.project_picker
            .update(cx, |picker, cx| picker.set_chosen(project.clone(), cx));
        self.project = project;
        self.switch_draft(cx);
    }

    /// Keep the text of the draft being left and show the one for the open
    /// thread (or the new-thread target).
    fn switch_draft(&mut self, cx: &mut Context<Self>) {
        let key = key_for(self.shown_thread.as_deref(), self.project.as_deref());
        if key == self.draft_key {
            return;
        }
        let leaving = self.editor.read(cx).draft().to_owned();
        self.drafts.set(&self.draft_key, &leaving);
        // File handles and pasted bytes stay in memory and never enter the draft JSON.
        let files = std::mem::take(&mut self.chosen.attachments);
        if !files.is_empty() {
            self.file_drafts.insert(self.draft_key.clone(), files);
        }
        self.chosen.attachments = self.file_drafts.remove(&key).unwrap_or_default();
        self.attach_problem = None;
        self.sync_attachments(cx);
        self.draft_key = key;
        let restored = self.drafts.get(&self.draft_key).to_owned();
        self.editor.update(cx, |editor, cx| editor.set_draft(&restored, cx));
        self.save_drafts(cx);
    }

    pub(crate) fn draft_key(&self) -> String {
        self.draft_key.clone()
    }

    /// The user can switch threads while the server accepts a send. Only
    /// clear the submitted draft, leaving new text and attachments alone.
    pub(crate) fn accepted(&mut self, key: &str, text: &str, files: &[u64], cx: &mut Context<Self>) -> bool {
        if parse_side_chat_command(text).is_none() {
            self.fresh_drafts.remove(key);
        }
        if self.drafts.get(key) == text && self.drafts.set(key, "") {
            self.save_drafts(cx);
        }
        if key != self.draft_key {
            if let Some(saved) = self.file_drafts.get_mut(key) {
                saved.retain(|item| !files.contains(&item.key));
                if saved.is_empty() { self.file_drafts.remove(key); }
            }
            return false;
        }
        self.chosen.attachments.retain(|item| !files.contains(&item.key));
        self.attach_problem = None;
        self.sync_attachments(cx);
        self.editor.read(cx).draft() == text
    }

    fn remember_draft(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).draft().to_owned();
        if self.drafts.set(&self.draft_key, &text) {
            self.save_drafts(cx);
        }
    }

    /// Debounced: only the last change in half a second is written.
    fn save_drafts(&mut self, cx: &mut Context<Self>) {
        let Some(directory) = self.draft_dir.clone() else {
            return;
        };
        let book = self.drafts.clone();
        self.draft_save = Some(cx.spawn(async move |_, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let _ = cx
                .background_executor()
                .spawn(async move { book.save(&directory) })
                .await;
        }));
    }

    fn workspace_root(&self, cx: &gpui::App) -> Option<String> {
        let store = self.store.read(cx);
        if store.selected.is_some() {
            return super::chat::files_panel::workspace_of(store).map(|(path, _)| path);
        }
        if let Some(project) = &self.project {
            return store.shell.project(project).map(|p| p.workspace_root.clone());
        }
        store.shell.sidebar().first().map(|group| group.project.workspace_root.clone())
    }

    fn availability(&self, cx: &gpui::App) -> BuiltinAvailability {
        let thread = self.store.read(cx).thread.as_ref();
        let side_chat_available = thread.is_some_and(|model| {
            let detail = model.thread();
            detail["id"].is_string() && detail["lineage"]["sideChat"] != true
                && detail["lineage"]["relationshipToParent"] != "subagent"
                && detail["delegatedFrom"].is_null()
        });
        let fresh_session_available = thread.is_some_and(|model| {
            model.messages().next().is_some()
                && !model.runtime_requests().any(|r| r["status"] == "pending")
        });
        BuiltinAvailability { side_chat_available, side_chat_disabled_reason: None, fresh_session_available }
    }

    pub(crate) fn shortcut(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if command == "composer.mode" {
            self.toggle(Menu::Runtime, cx);
            return true;
        }
        self.branch.update(cx, |strip, cx| strip.shortcut(command, window, cx))
    }

    /// A pasted command must follow the same local route as a menu selection.
    pub(crate) fn consume_local_command(&mut self, cx: &mut Context<Self>) -> bool {
        let editor = self.editor.read(cx);
        if !editor.can_send() { return false; }
        let draft = editor.draft().trim();
        let clear = is_clear_command(draft);
        let model = draft.eq_ignore_ascii_case("/model");
        let side = parse_side_chat_command(draft).is_some();
        if !clear && !model && !side { return false; }
        let available = self.availability(cx);
        let problem = if clear && (!available.fresh_session_available || !self.chosen.attachments.is_empty()) {
            Some("Use /clear on its own in a conversation with messages and no pending questions.")
        } else if side && !available.side_chat_available {
            Some("Open a main thread to start a side chat.")
        } else { None };
        if let Some(message) = problem {
            self.store.update(cx, |store, cx| {
                store.notice = Some(message.into());
                cx.notify();
            });
            return true;
        }
        if side { return false; }
        self.editor.update(cx, |editor, cx| editor.set_draft("", cx));
        if clear { self.fresh_drafts.insert(self.draft_key.clone()); }
        if model {
            self.menu = Menu::Model;
            self.focus_search = true;
        }
        self.refresh_mention(cx);
        cx.notify();
        true
    }

    fn mention_items(&self, trigger: &Trigger, eff: &Effective, cx: &gpui::App) -> Vec<MenuItem> {
        match trigger.kind {
            TriggerKind::Path => {
                if self.path_query.as_ref().is_some_and(|(_, q)| q == &trigger.query) {
                    self.path_items.clone()
                } else {
                    Vec::new()
                }
            }
            TriggerKind::SlashCommand | TriggerKind::Skill => {
                let config = self.config.read(cx);
                let entry = eff.selection.as_ref().and_then(|selection| {
                    config
                        .snapshot
                        .providers
                        .iter()
                        .find(|entry| entry.instance_id == selection.instance_id)
                });
                let availability = self.availability(cx);
                composer_menu::provider_items(
                    trigger,
                    &ProviderContext {
                        provider: entry.map_or("", |entry| entry.driver_kind.as_str()),
                        skills: entry.map_or(&[], |entry| entry.skills.as_slice()),
                        slash_commands: entry.map_or(&[], |entry| entry.slash_commands.as_slice()),
                        show_skills_in_slash_menu: true,
                        availability: &availability,
                    },
                )
            }
            TriggerKind::PullRequest => Vec::new(),
        }
    }

    /// Recompute the open trigger and its items, start the `@` search when
    /// its query changed, and tell the editor whether the menu owns the arrow keys.
    fn refresh_mention(&mut self, cx: &mut Context<Self>) {
        let (text, caret) = {
            let editor = self.editor.read(cx);
            (editor.draft().to_owned(), editor.caret())
        };
        let trigger = detect_trigger(&text, caret);
        if self.dismissed.is_some() && trigger.as_ref().map(|t| t.range_start) != self.dismissed {
            self.dismissed = None;
        }
        let trigger = trigger.filter(|t| Some(t.range_start) != self.dismissed);
        let path_key = trigger.as_ref().filter(|t| t.kind == TriggerKind::Path)
            .and_then(|t| Some((self.workspace_root(cx)?, t.query.clone())));
        if self.path_query != path_key {
            self.path_task = None;
            self.path_items.clear();
            self.path_query = path_key.clone();
            if let Some((root, query)) = path_key { self.search_paths(root, query, cx); }
        }
        self.mention = trigger.map(|trigger| {
            let eff = self.effective(cx);
            let items = self.mention_items(&trigger, &eff, cx);
            let highlight = self
                .mention
                .as_ref()
                .filter(|previous| previous.trigger.range_start == trigger.range_start)
                .map_or(0, |previous| previous.highlight)
                .min(items.len().saturating_sub(1));
            Mention {
                trigger,
                items,
                highlight,
            }
        });
        let owns_keys = self.mention.as_ref().is_some_and(|mention| !mention.items.is_empty());
        self.editor.update(cx, |editor, _| editor.set_menu_keys(owns_keys));
    }

    fn search_paths(&mut self, root: String, query: String, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else { return; };
        self.path_task = Some(cx.spawn(async move |this, cx| {
            let reply = client
                .request(
                    "projects.searchEntries",
                    json!({"cwd": root, "query": query, "limit": PATH_SEARCH_LIMIT}),
                )
                .recv()
                .await;
            let _ = this.update(cx, |bar, cx| {
                if bar.path_query.as_ref() == Some(&(root, query)) {
                    bar.path_items = reply.map(|reply| composer_menu::path_items(&reply)).unwrap_or_default();
                    bar.refresh_mention(cx);
                    cx.notify();
                }
            });
        }));
    }

    fn menu_key(&mut self, key: MenuKey, cx: &mut Context<Self>) {
        let Some(mention) = self.mention.as_mut() else {
            return;
        };
        let count = mention.items.len();
        match key {
            MenuKey::Next if count > 0 => mention.highlight = (mention.highlight + 1) % count,
            MenuKey::Previous if count > 0 => {
                mention.highlight = (mention.highlight + count - 1) % count;
            }
            MenuKey::Accept => {
                let index = mention.highlight;
                self.choose_mention(index, cx);
            }
            MenuKey::Dismiss => {
                self.dismissed = Some(mention.trigger.range_start);
                self.mention = None;
                self.editor.update(cx, |editor, _| editor.set_menu_keys(false));
            }
            _ => {}
        }
        if let Some(menu) = &self.mention {
            self.menu_scroll.scroll_to_item(menu.highlight);
        }
        cx.notify();
    }

    fn choose_mention(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(mention) = self.mention.as_ref() else {
            return;
        };
        let Some(item) = mention.items.get(index) else {
            return;
        };
        let draft = self.editor.read(cx).draft().to_owned();
        if detect_trigger(&draft, self.editor.read(cx).caret()).as_ref() != Some(&mention.trigger) {
            return;
        }
        if matches!(item, MenuItem::Slash(command) if command.kind == SlashKind::Builtin("clear")) {
            if self.availability(cx).fresh_session_available {
                let range = mention.trigger.range_start..mention.trigger.range_end;
                self.fresh_drafts.insert(self.draft_key.clone());
                self.editor.update(cx, |editor, cx| editor.replace_range(range, "", cx));
                self.refresh_mention(cx);
                cx.notify();
            }
            return;
        }
        let Some(selection) = composer_menu::select(&draft, &mention.trigger, item) else {
            return;
        };
        let (range, text) = match &selection {
            Selection::Replace { start, end, text } => (*start..*end, text.clone()),
            Selection::OpenModelPicker { start, end } => (*start..*end, String::new()),
        };
        self.editor
            .update(cx, |editor, cx| editor.replace_range(range, &text, cx));
        if matches!(selection, Selection::OpenModelPicker { .. }) && self.effective(cx).selection.is_some() {
            self.menu = Menu::Model;
            self.focus_search = true;
        }
        self.refresh_mention(cx);
    }

    fn mention_menu(&self, theme: Theme, cx: &Context<Self>) -> Option<AnyElement> {
        let mention = self.mention.as_ref()?;
        let rows: Vec<AnyElement> = mention
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let highlighted = index == mention.highlight;
                div()
                    .id(("mention-item", index))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py(px(6.))
                    .rounded(px(METRICS.radius_md))
                    .when(highlighted, |row| row.bg(rgba(theme.accent)))
                    .hover(|row| row.bg(rgba(theme.accent)))
                    .cursor_pointer()
                    .child(
                        div()
                            .max_w(relative(0.45))
                            .flex_shrink_0()
                            .truncate()
                            .text_size(px(METRICS.text_xs))
                            .font_weight(FontWeight::MEDIUM)
                            .child(item.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.secondary_label))
                            .child(item.description()),
                    )
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        bar.choose_mention(index, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty().then(|| {
            div()
                .px_3()
                .py_2()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.secondary_label))
                .child(composer_menu::empty_state(
                    mention.trigger.kind,
                    &mention.trigger.query,
                ))
        });
        Some(
            deferred(
                div()
                    .id("mention-menu")
                    .track_scroll(&self.menu_scroll)
                    .absolute()
                    .bottom(relative(1.))
                    .left_0()
                    .right_0()
                    .mb_1()
                    .max_h(px(MENTION_MENU_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .p_1()
                    .rounded(px(METRICS.radius_lg))
                    .border_1()
                    .border_color(rgba(theme.border))
                    .bg(rgba(theme.popover))
                    .text_color(rgba(theme.popover_foreground))
                    .shadow_lg()
                    .occlude()
                    .children(rows)
                    .children(empty),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn effective(&self, cx: &gpui::App) -> Effective {
        let store = self.store.read(cx);
        let thread = store
            .selected
            .as_deref()
            .and_then(|id| store.shell.thread(id))
            .map(|entry| &entry.raw);
        let config = self.config.read(cx);
        effective(
            &config.snapshot.providers,
            &config.snapshot.settings,
            thread,
            &self.chosen,
        )
    }

    /// What a send carries. A new thread sends the model shown, so the
    /// button and the thread agree; an open thread changes only what the
    /// user chose.
    pub(crate) fn options_for_send(&self, cx: &gpui::App) -> ComposeOptions {
        let mut options = self.chosen.clone();
        if self.store.read(cx).selected.is_none() && options.model.is_none() {
            options.model = self.effective(cx).selection;
        }
        options.workspace = self.branch.read(cx).workspace(cx);
        options.fresh_context = self.fresh_drafts.contains(&self.draft_key);
        options
    }

    pub(crate) fn open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu == Menu::Model {
            self.menu = Menu::Closed;
        } else {
            let eff = self.effective(cx);
            let config = self.config.read(cx);
            self.tab = match eff.selection.as_ref() {
                Some(active) => {
                    let input = PickerInput {
                        entries: &config.snapshot.providers,
                        settings: &config.snapshot.settings,
                        active,
                        locked_provider: None,
                        locked_continuation_group: None,
                    };
                    match input.initial_tab() {
                        Tab::Favorites => TabChoice::Favorites,
                        Tab::Instance(id) => TabChoice::Instance(id.to_owned()),
                    }
                }
                None => TabChoice::Favorites,
            };
            self.search.update(cx, |search, cx| search.set_draft("", cx));
            self.menu = Menu::Model;
            self.search.update(cx, |search, _| search.focus(window));
        }
        cx.notify();
    }

    fn toggle(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == menu { Menu::Closed } else { menu };
        cx.notify();
    }

    fn button(
        &self,
        id: &'static str,
        label: String,
        active: bool,
        theme: Theme,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(BAR.control_height))
            .px_2()
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.muted_foreground))
            .when(active, |button| {
                button
                    .bg(rgba(theme.accent))
                    .text_color(rgba(theme.foreground))
            })
            .hover(|button| button.bg(rgba(theme.accent)).text_color(rgba(theme.foreground)))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |bar, _, window, cx| on_click(bar, window, cx)))
            .into_any_element()
    }

    fn popover(theme: Theme, width: f32) -> gpui::Div {
        div()
            .absolute()
            .bottom(px(BAR.control_height + 8.))
            .left_0()
            .w(px(width))
            .rounded(px(METRICS.radius_lg))
            .border_1()
            .border_color(rgba(theme.border))
            .bg(rgba(theme.popover))
            .text_color(rgba(theme.popover_foreground))
            .shadow_lg()
            .occlude()
    }

    fn model_picker(&self, eff: &Effective, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let config = self.config.read(cx);
        let query = self.search.read(cx).draft().to_owned();
        let Some(active) = eff.selection.as_ref() else {
            return div().into_any_element();
        };
        let input = PickerInput {
            entries: &config.snapshot.providers,
            settings: &config.snapshot.settings,
            active,
            locked_provider: None,
            locked_continuation_group: None,
        };
        let tab = match &self.tab {
            TabChoice::Favorites => Tab::Favorites,
            TabChoice::Instance(id) => Tab::Instance(id),
        };
        let rows = picker_rows(&input, tab, &query, &self.picker);
        let searching = !query.trim().is_empty();
        let show_provider = searching || self.tab == TabChoice::Favorites;

        let mut tabs = vec![
            self.tab_button("tab-favorites", "★ Favorites".to_owned(), self.tab == TabChoice::Favorites, true, TabChoice::Favorites, theme, cx),
        ];
        for entry in sidebar_entries(&input) {
            tabs.push(self.tab_button(
                "tab-instance",
                entry.display_name.clone(),
                self.tab == TabChoice::Instance(entry.instance_id.clone()),
                is_picker_ready(entry),
                TabChoice::Instance(entry.instance_id.clone()),
                theme,
                cx,
            ));
        }
        let tabs = tabs
            .into_iter()
            .enumerate()
            .map(|(index, tab)| div().id(("picker-tab", index)).child(tab));

        let list = rows.into_iter().enumerate().map(|(index, row)| match row {
            PickerRow::Model(item) => {
                let selected =
                    item.instance_id == active.instance_id && item.slug == active.model;
                let choice = ModelSelection {
                    instance_id: item.instance_id.clone(),
                    model: item.slug.clone(),
                };
                div()
                    .id(("picker-model", index))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(px(METRICS.radius_md))
                    .text_size(px(METRICS.text_sm))
                    .text_color(rgba(if item.is_unavailable {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    }))
                    .when(selected, |row| row.bg(rgba(theme.accent)))
                    .hover(|row| row.bg(rgba(theme.accent)))
                    .cursor_pointer()
                    .child(div().flex_1().min_w_0().child(item.name.clone()))
                    .when(item.badge_new, |row| {
                        row.child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.info_foreground))
                                .child("New"),
                        )
                    })
                    .when(show_provider, |row| {
                        row.child(
                            div()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.muted_foreground))
                                .child(item.instance_display_name.clone()),
                        )
                    })
                    .when(selected, |row| row.child("✓"))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        bar.chosen.model = Some(choice.clone());
                        bar.menu = Menu::Closed;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            PickerRow::LegacyHeader {
                instance_id,
                count,
                expanded,
            } => div()
                .id(("picker-legacy", index))
                .px_2()
                .py_1()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.muted_foreground))
                .cursor_pointer()
                .child(format!(
                    "{} Legacy models ({count})",
                    if expanded { "▾" } else { "▸" }
                ))
                .on_click(cx.listener(move |bar, _, _, cx| {
                    if !bar.picker.expanded_legacy.remove(&instance_id) {
                        bar.picker.expanded_legacy.insert(instance_id.clone());
                    }
                    cx.notify();
                }))
                .into_any_element(),
            PickerRow::SubProviderHeader {
                instance_id,
                name,
                unavailable_reason,
                expanded,
            } => {
                let key = (instance_id, name.clone());
                div()
                    .id(("picker-sub", index))
                    .px_2()
                    .py_1()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .cursor_pointer()
                    .child(format!(
                        "{} {name}{}",
                        if expanded { "▾" } else { "▸" },
                        unavailable_reason
                            .map(|reason| format!(" ({reason})"))
                            .unwrap_or_default()
                    ))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        if !bar.picker.expanded_sub_providers.remove(&key) {
                            bar.picker.expanded_sub_providers.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
        });

        let empty = (list.len() == 0).then(|| {
            div()
                .px_2()
                .py_2()
                .text_size(px(METRICS.text_sm))
                .text_color(rgba(theme.muted_foreground))
                .child(if searching {
                    "No matching models."
                } else {
                    "No models here yet."
                })
        });

        deferred(
            Self::popover(theme, BAR.picker_width)
                .h(px(BAR.picker_height))
                .flex()
                .on_mouse_down_out(cx.listener(|bar, _, _, cx| {
                    bar.menu = Menu::Closed;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|bar, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        bar.menu = Menu::Closed;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .w(px(BAR.picker_sidebar_width))
                        .p_1()
                        .gap_1()
                        .border_r_1()
                        .border_color(rgba(theme.border))
                        .children(tabs),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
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
                                .id("picker-list")
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p_1()
                                .children(list)
                                .children(empty),
                        ),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn tab_button(
        &self,
        id: &'static str,
        label: String,
        selected: bool,
        enabled: bool,
        choice: TabChoice,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(if enabled {
                theme.foreground
            } else {
                theme.muted_foreground
            }))
            .when(!enabled, |tab| tab.opacity(0.64))
            .when(selected, |tab| tab.bg(rgba(theme.accent)))
            .when(enabled, |tab| {
                tab.hover(|tab| tab.bg(rgba(theme.accent))).cursor_pointer()
            })
            .child(label)
            .on_click(cx.listener(move |bar, _, _, cx| {
                if enabled {
                    bar.tab = choice.clone();
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    fn runtime_menu(&self, eff: &Effective, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let rows = eff.runtime_choices.iter().copied().enumerate().map(|(index, mode)| {
            let selected = mode == eff.runtime;
            div()
                .id(("runtime-mode", index))
                .flex()
                .flex_col()
                .px_2()
                .py_1()
                .rounded(px(METRICS.radius_md))
                .when(selected, |row| row.bg(rgba(theme.accent)))
                .hover(|row| row.bg(rgba(theme.accent)))
                .cursor_pointer()
                .child(
                    div()
                        .text_size(px(METRICS.text_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .child(mode.label()),
                )
                .child(
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(mode.description()),
                )
                .on_click(cx.listener(move |bar, _, _, cx| {
                    bar.chosen.runtime_mode = Some(mode);
                    bar.menu = Menu::Closed;
                    cx.notify();
                }))
        });
        deferred(
            Self::popover(theme, BAR.runtime_menu_width)
                .p_1()
                .on_mouse_down_out(cx.listener(|bar, _, _, cx| {
                    bar.menu = Menu::Closed;
                    cx.notify();
                }))
                .children(rows),
        )
        .with_priority(1)
        .into_any_element()
    }

    fn send_button(
        id: &'static str,
        label: &'static str,
        delivery: Delivery,
        primary: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(BAR.send_height))
            .px(px(BAR.send_padding))
            .rounded_full()
            .text_size(px(METRICS.text_sm))
            .font_weight(FontWeight::MEDIUM)
            .bg(rgba(if primary { theme.primary } else { theme.secondary }))
            .text_color(rgba(if primary { theme.primary_foreground } else { theme.secondary_foreground }))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(SendClicked(delivery))))
            .into_any_element()
    }

    fn primary_action(
        &self,
        running: bool,
        can_send: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if running && can_send {
            return div()
                .flex()
                .items_center()
                .gap_1()
                .child(Self::send_button("composer-queue", "Queue", Delivery::Queue, false, theme, cx))
                .child(Self::send_button("composer-steer", "Steer", Delivery::Steer, true, theme, cx))
                .into_any_element();
        }
        let stop = running && !can_send;
        div()
            .id("composer-primary")
            .flex()
            .items_center()
            .h(px(BAR.send_height))
            .px(px(BAR.send_padding))
            .rounded_full()
            .text_size(px(METRICS.text_sm))
            .font_weight(FontWeight::MEDIUM)
            .bg(rgba(if stop { theme.error } else { theme.primary }))
            .text_color(rgba(theme.primary_foreground))
            .when(!stop && !can_send, |button| button.opacity(0.5))
            .when(stop || can_send, |button| button.cursor_pointer())
            .child(if stop { "Stop" } else { "Send" })
            .on_click(cx.listener(move |bar, _, _, cx| {
                if stop {
                    let Some(id) = bar.store.read(cx).selected.clone() else {
                        return;
                    };
                    bar.store
                        .update(cx, |store, cx| {
                            store.thread_action(ThreadAction::Stop, id, cx)
                        })
                        .detach();
                } else if can_send {
                    cx.emit(SendClicked(Delivery::Auto));
                }
            }))
            .into_any_element()
    }
}

impl Render for ComposerBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let eff = self.effective(cx);
        let running = self
            .store
            .read(cx)
            .thread
            .as_ref()
            .is_some_and(|thread| thread.active_run_status().is_some());
        let can_send = self.editor.read(cx).can_send();
        let model_ready = eff.selection.is_some();

        let model_button = self.button(
            "composer-model",
            format!("{} ⌄", eff.model_label),
            self.menu == Menu::Model,
            theme,
            |bar, window, cx| {
                if bar.effective(cx).selection.is_some() {
                    bar.open_model_picker(window, cx);
                }
            },
            cx,
        );
        let runtime_button = self.button(
            "composer-runtime",
            format!("{} ⌄", eff.runtime.label()),
            self.menu == Menu::Runtime,
            theme,
            |bar, _, cx| bar.toggle(Menu::Runtime, cx),
            cx,
        );
        let plan_button = eff.show_plan_toggle.then(|| {
            let planning = eff.interaction == super::logic::composer_logic::InteractionMode::Plan;
            self.button(
                "composer-plan",
                if planning { "Plan" } else { "Chat" }.to_owned(),
                planning,
                theme,
                move |bar, _, cx| {
                    let current = bar.effective(cx).interaction;
                    bar.chosen.interaction_mode = Some(current.toggled());
                    cx.notify();
                },
                cx,
            )
        });

        let chips = self.attachment_chips(theme, cx);
        let attach_button = self.button(
            "composer-attach",
            "+".to_owned(),
            false,
            theme,
            |bar, _, cx| bar.pick_files(cx),
            cx,
        );
        let mention_menu = self.mention_menu(theme, cx);
        if std::mem::take(&mut self.focus_search) {
            self.search.update(cx, |search, _| search.focus(window));
        }
        let controls = div()
            .flex()
            .items_center()
            .gap(px(BAR.gap))
            .px_1()
            .child(attach_button)
            .child(
                div()
                    .relative()
                    .child(model_button)
                    .when(self.menu == Menu::Model && model_ready, |anchor| {
                        anchor.child(self.model_picker(&eff, theme, cx))
                    }),
            )
            .child(
                div()
                    .relative()
                    .child(runtime_button)
                    .when(self.menu == Menu::Runtime, |anchor| {
                        anchor.child(self.runtime_menu(&eff, theme, cx))
                    }),
            )
            .children(plan_button)
            .child(div().flex_1())
            .child(self.primary_action(running, can_send, theme, cx));
        div()
            .relative()
            .flex()
            .flex_col()
            .gap_2()
            .on_drop(cx.listener(|bar, paths: &gpui::ExternalPaths, _, cx| {
                bar.attach_paths(paths.paths().to_vec(), cx);
            }))
            .children(mention_menu)
            .when(self.fresh_drafts.contains(&self.draft_key), |bar| bar.child(
                div().flex().items_center().gap_2().px_2().py_1()
                    .text_size(px(METRICS.text_xs)).text_color(rgba(theme.muted_foreground))
                    .child(div().flex_1().child("Next message starts a fresh session. Earlier messages stay visible."))
                    .child(div().id("cancel-fresh-session").cursor_pointer().text_color(rgba(theme.primary))
                        .child("Cancel").on_click(cx.listener(|bar, _, _, cx| {
                            bar.fresh_drafts.remove(&bar.draft_key);
                            cx.notify();
                        })))
            ))
            .when(self.shown_thread.is_none(), |root| root.child(self.project_picker.clone()))
            .child(div().flex().flex_col().gap_2().p_2()
                .rounded(px(16.)).bg(rgba(theme.card)).border_1()
                .border_color(rgba(if self.editor.read(cx).is_focused(window) { theme.ring } else { theme.border }))
                .child(self.editor.clone())
                .children(self.preview_element(theme, cx))
                .children(chips)
                .child(controls))
            .child(self.branch.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::BAR;

    #[test]
    fn the_sizes_are_the_originals() {
        assert_eq!((BAR.send_height, BAR.send_padding), (28., 16.));
        assert_eq!(BAR.picker_height, 86.5 * 4.);
        assert_eq!(BAR.runtime_menu_width, 18. * 16.);
    }
}
