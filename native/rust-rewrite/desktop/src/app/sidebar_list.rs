//! The sidebar's project and thread list with its archived view, row menu and snooze, after
//! `Sidebar.tsx`. What it lists and offers is `logic::sidebar`. Nothing here has been seen on a screen.

mod rows;

use std::{collections::HashSet, rc::Rc};
use gpui::{Animation, AnimationExt as _};

use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, MouseButton, Render, SharedString,
    Subscription, Window, div, prelude::*, px, rgba,
};

use crate::{
    appearance::LAYOUT,
    composer::{Composer, SendRequested},
    live::{commands::{self, ThreadAction}, store::LiveStore},
};

use super::{
    icons::{Icon, icon},
    logic::{
        sidebar::{self, MenuAction, MenuItem, Row, Shelf},
        sidebar_drag::{self, Member},
        snooze,
    },
    theme::{METRICS, Theme, current},
};

pub(crate) struct Open(pub(crate) String);
pub(crate) struct NewThread(pub(crate) String);

/// `Sidebar.tsx` row height and the pill dot.
pub(crate) const ROW_HEIGHT: f32 = 32.;
pub(crate) const PROJECT_ROW_HEIGHT: f32 = 32.;
pub(crate) const MENU_ROW_HEIGHT: f32 = 28.;

/// A thread row being dragged: it can drop on another row of its project.
struct DraggedThread {
    id: String,
    project_id: String,
    title: SharedString,
}

impl Render for DraggedThread {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        div()
            .px_2()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .rounded(px(METRICS.radius_md))
            .border_1()
            .border_color(rgba(theme.sidebar_border))
            .bg(rgba(theme.sidebar_control_surface))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.sidebar_foreground))
            .child(self.title.clone())
    }
}

struct OpenMenu {
    row: Row,
    confirm_delete: bool,
    custom: bool,
}

pub(crate) struct SidebarList {
    store: Entity<LiveStore>,
    archived: bool,
    projects_open: bool,
    scope: Option<String>,
    collapsed: HashSet<String>,
    expanded_shelves: HashSet<(String, Shelf)>,
    _clock: gpui::Task<()>,
    project_menu: Option<String>,
    removal: Option<(String, bool)>,
    create_folder: bool,
    project_name: Entity<Composer>,
    updating: bool,
    project_error: Option<String>,
    folder: Entity<Composer>,
    adding: bool,
    saving: bool,
    add_error: Option<String>,
    menu: Option<OpenMenu>,
    custom: Entity<Composer>,
    problem: Option<String>,
    presets: Vec<snooze::PresetSetting>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Open> for SidebarList {}
impl EventEmitter<NewThread> for SidebarList {}

impl SidebarList {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let custom = cx.new(|cx| Composer::with_placeholder("90m, 2h, 1d or 2026-03-12 09:30", true, cx));
        let folder = cx.new(|cx| Composer::with_placeholder("Folder on server", false, cx));
        let project_name = cx.new(|cx| Composer::with_placeholder("Project name", false, cx));
        let subscriptions = vec![
            cx.subscribe(&project_name, |list, _, _: &SendRequested, cx| list.save_name(cx)),
            cx.subscribe(&folder, |list, _, _: &SendRequested, cx| list.add_project(cx)),
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&custom, |list, _, _: &SendRequested, cx| list.submit_custom(cx)),
        ];
        Self {
            store,
            archived: false,
            projects_open: false,
            scope: None,
            collapsed: HashSet::new(),
            expanded_shelves: HashSet::new(),
            _clock: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(60)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() { break; }
                }
            }),
            project_menu: None,
            removal: None,
            create_folder: false,
            project_name,
            updating: false,
            project_error: None,
            folder,
            adding: false,
            saving: false,
            add_error: None,
            menu: None,
            custom,
            problem: None,
            presets: snooze::DEFAULT_PRESETS.to_vec(),
            _subscriptions: subscriptions,
        }
    }

    fn save_name(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.project_menu.clone() else { return; };
        let name = self.project_name.read(cx).draft().trim().to_owned();
        if name.is_empty() {
            self.project_error = Some("Enter a project name.".into());
            cx.notify();
            return;
        }
        self.update_project(commands::project_rename(&commands::new_id(), &id, &name), cx);
    }

    fn update_project(&mut self, change: serde_json::Value, cx: &mut Context<Self>) {
        if self.updating { return; }
        let Some(actions) = self.store.read(cx).actions() else {
            self.project_error = Some("Reconnect to the server and try again.".into());
            cx.notify();
            return;
        };
        self.removal = None;
        let archive = (change["archived"] == true || change["type"] == "project.delete")
            .then(|| change["projectId"].as_str().map(str::to_owned)).flatten();
        self.updating = true;
        self.project_error = None;
        self.project_name.update(cx, |input, cx| input.set_pending(true, false, cx));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = actions.mutate_project(change).await;
            let _ = this.update(cx, |list, cx| {
                list.updating = false;
                list.project_name.update(cx, |input, cx| input.set_pending(false, false, cx));
                match result {
                    Ok(_) => {
                        list.removal = None;
                        list.project_menu = None;
                        if let Some(project) = archive {
                            list.store.update(cx, |store, cx| {
                                if store.selected.as_deref().and_then(|id| store.shell.thread(id))
                                    .is_some_and(|thread| thread.project_id == project) {
                                    store.clear_selection(cx);
                                }
                            });
                        }
                    }
                    Err(error) => list.project_error = Some(error),
                }
                cx.notify();
            });
        }).detach();
    }

    fn project_controls(&self, id: String, pinned: bool, path: String, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let Some(project) = store.shell.project(&id) else { return div().into_any_element() };
        let auto_pull = project.auto_pull;
        let auto_id = id.clone();
        let archive_id = id.clone();
        let remove_id = id.clone();
        let mode = project.default_env_mode.as_deref();
        let count = store.shell.threads().iter().chain(store.shell.archived_threads())
            .filter(|thread| thread.project_id == id).count();
        let confirming = self.removal.as_ref().filter(|(target, _)| target == &id).map(|(_, delete)| *delete);
        let action = |name: &'static str, label: &'static str| div().id(name)
            .px_2().py_1().rounded(px(METRICS.radius_sm)).cursor_pointer()
            .hover(|style| style.bg(rgba(theme.accent))).child(label);
        if let Some(delete) = confirming {
            let explanation = if delete {
                format!("Remove {} and permanently delete all its threads, including archived threads? {count} loaded. Files on disk are kept.", project.title)
            } else {
                format!("Archive {} and hide its threads? Restore it from Archive at any time.", project.title)
            };
            return div().flex().flex_col().gap_2().p_2().rounded(px(METRICS.radius_lg))
                .border_1().border_color(rgba(theme.border)).bg(rgba(theme.card))
                .text_size(px(METRICS.text_xs))
                .child(explanation)
                .child(div().flex().gap_1()
                    .child(action("cancel-removal", "Cancel").on_click(cx.listener(|list, _, _, cx| {
                        list.removal = None;
                        cx.notify();
                    })))
                    .child(action("confirm-removal", if delete { "Remove permanently" } else { "Archive" })
                        .text_color(rgba(if delete { theme.error } else { theme.primary }))
                        .on_click(cx.listener(move |list, _, _, cx| {
                            if list.removal.as_ref() != Some(&(id.clone(), delete)) { return; }
                            let change = if delete {
                                let mut change = commands::project_delete(&commands::new_id(), &id);
                                change["force"] = serde_json::Value::Bool(true);
                                change
                            } else {
                                commands::project_flag(&commands::new_id(), &id, "archived", true)
                            };
                            list.update_project(change, cx);
                        }))))
                .children(self.project_error.clone().map(|message| div().text_color(rgba(theme.error)).child(message)))
                .into_any_element();
        }
        let workspace = |key: &'static str, label: &'static str, value: Option<&'static str>| {
            let target = id.clone();
            action(key, label)
                .when(mode == value, |item| item.bg(rgba(theme.accent)).text_color(rgba(theme.primary)))
                .on_click(cx.listener(move |list, _, _, cx| {
                    list.update_project(serde_json::json!({
                        "type":"project.update", "projectId":target, "commandId":commands::new_id(),
                        "defaultThreadEnvMode":value,
                    }), cx);
                }))
        };
        let workspace_options = div().flex().gap_1().flex_wrap()
            .child(workspace("default-env", "Default", None))
            .child(workspace("local-env", "Local", Some("local")))
            .child(workspace("worktree-env", "Worktree", Some("worktree")));
        div().flex().flex_col().gap_1().p_2().rounded(px(METRICS.radius_lg))
            .border_1().border_color(rgba(theme.border)).bg(rgba(theme.card))
            .text_size(px(METRICS.text_xs))
            .child(self.project_name.clone())
            .child(div().text_color(rgba(theme.muted_foreground)).overflow_hidden().child(path.clone()))
            .child(div().flex().items_center().gap_1()
                .child(action("rename-project", if self.updating { "Saving…" } else { "Save" })
                    .text_color(rgba(theme.primary)).on_click(cx.listener(|list, _, _, cx| list.save_name(cx))))
                .child(action("pin-project", if pinned { "Unpin" } else { "Pin" })
                    .on_click(cx.listener(move |list, _, _, cx| {
                        list.update_project(commands::project_flag(&commands::new_id(), &id, "pinned", !pinned), cx);
                    })))
                .child(action("copy-project-path", "Copy path")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
                    }))))
            .child(div().mt_1().text_color(rgba(theme.muted_foreground)).child("New thread workspace"))
            .child(workspace_options)
            .child(action("project-auto-pull", if auto_pull { "Auto-pull enabled" } else { "Auto-pull disabled" })
                .on_click(cx.listener(move |list, _, _, cx| {
                    list.update_project(commands::project_flag(&commands::new_id(), &auto_id, "autoPull", !auto_pull), cx);
                })))
            .child(div().flex().flex_wrap().gap_1()
                .child(action("archive-project", "Archive…")
                    .on_click(cx.listener(move |list, _, _, cx| {
                        if list.updating { return; }
                        list.removal = Some((archive_id.clone(), false));
                        cx.notify();
                    })))
                .child(action("remove-project", "Remove…").text_color(rgba(theme.error))
                    .on_click(cx.listener(move |list, _, _, cx| {
                        if list.updating { return; }
                        list.removal = Some((remove_id.clone(), true));
                        cx.notify();
                    }))))
            .children(self.project_error.clone().map(|message| div().text_color(rgba(theme.error)).child(message)))
            .into_any_element()
    }

    fn add_project(&mut self, cx: &mut Context<Self>) {
        if !self.adding || self.saving { return; }
        let path = self.folder.read(cx).draft().trim().to_owned();
        let Some(title) = project_title(&path) else {
            self.add_error = Some("Enter a project folder path.".into());
            cx.notify();
            return;
        };
        let store = self.store.read(cx);
        let Some(actions) = store.actions() else {
            self.add_error = Some("Reconnect to the server and try again.".into());
            cx.notify();
            return;
        };
        let existing = store.shell.projects().iter()
            .filter(|p| p.workspace_root == path)
            .min_by_key(|p| p.archived_at.is_some())
            .map(|p| (p.id.clone(), p.archived_at.is_some()));
        let create = self.create_folder;
        self.saving = true;
        self.add_error = None;
        self.folder.update(cx, |field, cx| field.set_pending(true, false, cx));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match existing {
                Some((id, false)) => Ok(id),
                Some((id, true)) => actions.mutate_project(commands::project_flag(
                    &commands::new_id(), &id, "archived", false,
                )).await.map(|_| id),
                None if create => {
                    let id = commands::new_id();
                    let mut change = commands::project_create(&commands::new_id(), &id, &title, &path);
                    change["createWorkspaceRootIfMissing"] = serde_json::Value::Bool(true);
                    actions.mutate_project(change).await.map(|_| id)
                }
                None => actions.add_project(&title, &path).await,
            };
            let _ = this.update(cx, |list, cx| {
                list.saving = false;
                list.folder.update(cx, |field, cx| field.set_pending(false, result.is_ok(), cx));
                match result {
                    Ok(id) => {
                        list.adding = false;
                        list.archived = false;
                        list.collapsed.remove(&id);
                        list.scope = None;
                        list.projects_open = false;
                        cx.emit(NewThread(id));
                    }
                    Err(error) => list.add_error = Some(error),
                }
                cx.notify();
            });
        }).detach();
    }

    pub(crate) fn scoped_project(&self) -> Option<String> {
        self.scope.clone()
    }

    pub(crate) fn toggle_projects(&mut self, cx: &mut Context<Self>) {
        if self.updating || self.saving { return; }
        self.projects_open = !self.projects_open;
        self.project_menu = None;
        self.removal = None;
        self.archived = false;
        self.menu = None;
        cx.notify();
    }

    pub(crate) fn open_folder_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding {
            self.folder.read(cx).focus(window);
        } else {
            self.toggle_folder(window, cx);
        }
    }

    fn toggle_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving { return; }
        self.create_folder = false;
        self.adding = !self.adding;
        self.add_error = None;
        if self.adding {
            let root = self.store.read(cx).local_workspace()
                .and_then(|path| path.to_str()).unwrap_or_default().to_owned();
            self.folder.update(cx, |field, cx| {
                field.set_draft(&root, cx);
                field.focus(window);
            });
        }
        cx.notify();
    }

    fn project_form(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let local = self.store.read(cx).local_workspace().is_some();
        div().flex().flex_col().gap_2().py_1()
            .text_size(px(METRICS.text_xs)).text_color(rgba(theme.sidebar_foreground))
            .child(div().id("add-project").cursor_pointer().flex().items_center().gap_2()
                .px_2().h(px(32.)).rounded(px(METRICS.radius_md)).text_size(px(METRICS.text_sm))
                .child(icon(if self.adding { Icon::X } else { Icon::Plus }, 14., theme.sidebar_icon))
                .hover(|s| s.bg(rgba(theme.sidebar_control_surface)))
                .child(if self.adding { "Cancel" } else { "Add project" })
                .on_click(cx.listener(|list, _, window, cx| {
                    list.toggle_folder(window, cx);
                })))
            .when(self.adding, |el| el
                .child(self.folder.clone())
                .child(div().id("create-project-folder").cursor_pointer()
                    .child(if self.create_folder { "☑ Create folder if missing" } else { "☐ Create folder if missing" })
                    .on_click(cx.listener(|list, _, _, cx| {
                        if list.saving { return; }
                        list.create_folder = !list.create_folder;
                        cx.notify();
                    })))
                .child(div().flex().gap_3()
                    .when(local && !self.saving, |row| row.child(
                        div().id("browse-project").cursor_pointer().child("Browse…")
                            .on_click(cx.listener(|_, _, _, cx| {
                                let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: false, directories: true, multiple: false, prompt: None,
                                });
                                cx.spawn(async move |this, cx| {
                                    let result = picked.await;
                                    let _ = this.update(cx, |list, cx| {
                                        if !list.adding || list.saving { return; }
                                        match result {
                                            Ok(Ok(None)) => return,
                                            Ok(Ok(Some(paths))) => {
                                                if let Some(path) = paths.first().and_then(|p| p.to_str()) {
                                                    list.folder.update(cx, |field, cx| field.set_draft(path, cx));
                                                    list.add_error = None;
                                                } else {
                                                    list.add_error = Some("Choose a folder with a UTF-8 path.".into());
                                                }
                                            }
                                            _ => list.add_error = Some("Enter the folder path manually.".into()),
                                        }
                                        cx.notify();
                                    });
                                }).detach();
                            }))))
                    .child(div().id("confirm-project").cursor_pointer()
                        .child(if self.saving { "Adding…" } else { "Open folder" })
                        .on_click(cx.listener(|list, _, _, cx| list.add_project(cx)))))
                .when_some(self.add_error.clone(), |el, error| el.child(
                    div().text_color(rgba(theme.error_foreground)).child(error))))
            .into_any_element()
    }

    fn load_presets(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            if let Ok(settings) = client.request("server.getSettings", serde_json::json!({})).recv().await {
                let presets = snooze::presets_from_settings(&settings);
                let _ = this.update(cx, |list, cx| {
                    if list.presets != presets {
                        list.presets = presets;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn snooze_until(&mut self, thread_id: String, until_ms: i64, cx: &mut Context<Self>) {
        let until = snooze::format_iso(until_ms);
        self.store
            .update(cx, |store, cx| store.snooze_thread(thread_id, Some(until), cx))
            .detach();
        self.menu = None;
        cx.notify();
    }

    fn submit_custom(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = &self.menu else {
            return;
        };
        let text = self.custom.read(cx).draft().to_owned();
        match sidebar::parse_custom_snooze(&text, snooze::system_clock()) {
            Some(until) => {
                let id = menu.row.id.clone();
                self.problem = None;
                self.snooze_until(id, until, cx);
            }
            None => {
                self.problem = Some("Enter a future time such as 90m, 2h, 1d or 2026-03-12 09:30.".into());
                cx.notify();
            }
        }
    }

    fn choose(&mut self, row: &Row, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        let id = row.id.clone();
        let thread = |action: ThreadAction, list: &mut Self, cx: &mut Context<Self>| {
            list.store
                .update(cx, |store, cx| store.thread_action(action, id.clone(), cx))
                .detach();
            list.menu = None;
            cx.notify();
        };
        match action {
            MenuAction::Pin => thread(ThreadAction::Pin, self, cx),
            MenuAction::Unpin => thread(ThreadAction::Unpin, self, cx),
            MenuAction::Settle => thread(ThreadAction::Settle, self, cx),
            MenuAction::Unsettle => {
                let command = serde_json::json!({
                    "type": "thread.unsettle", "commandId": commands::new_id(),
                    "threadId": row.id, "reason": "user",
                });
                self.store.update(cx, |store, cx| store.dispatch_in_order(vec![command], cx)).detach();
                self.menu = None;
                cx.notify();
            }
            MenuAction::MarkUnread => thread(ThreadAction::MarkUnread, self, cx),
            MenuAction::Archive => thread(ThreadAction::Archive, self, cx),
            MenuAction::Unarchive => thread(ThreadAction::Unarchive, self, cx),
            MenuAction::Snooze(preset) => {
                let clock = snooze::system_clock();
                let shown = snooze::resolve_presets(&self.presets, clock);
                if let Some(picked) = snooze::pick_preset(&shown, &preset.id, &self.presets, clock)
                {
                    self.snooze_until(id, picked.snoozed_until, cx);
                } else {
                    self.problem = Some("That snooze time has passed. Choose another time.".into());
                    cx.notify();
                }
            }
            MenuAction::Unsnooze => {
                self.store
                    .update(cx, |store, cx| store.snooze_thread(id, None, cx))
                    .detach();
                self.menu = None;
                cx.notify();
            }
            MenuAction::SnoozeCustom => {
                if let Some(menu) = &mut self.menu {
                    menu.custom = true;
                }
                self.custom.update(cx, |field, cx| {
                    field.set_draft("", cx);
                    field.focus(window);
                });
                cx.notify();
            }
            MenuAction::Delete => {
                let confirmed = self.menu.as_ref().is_some_and(|menu| menu.confirm_delete);
                if confirmed {
                    self.store
                        .update(cx, |store, cx| store.delete_thread(id, cx))
                        .detach();
                    self.menu = None;
                } else if let Some(menu) = &mut self.menu {
                    menu.confirm_delete = true;
                }
                cx.notify();
            }
        }
    }

    fn menu_row(&self, row: &Row, item: MenuItem, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let confirm = self.menu.as_ref().is_some_and(|menu| menu.confirm_delete);
        let label = if item.action == MenuAction::Delete && confirm {
            "Confirm delete".to_owned()
        } else {
            item.label.clone()
        };
        let owner = row.clone();
        let action = item.action.clone();
        div()
            .id(SharedString::from(format!("menu-{}-{}", row.id, item.label)))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(MENU_ROW_HEIGHT))
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_xs))
            .cursor_pointer()
            .when(item.destructive, |el| el.text_color(rgba(theme.error_foreground)))
            .hover(|style| style.bg(rgba(theme.sidebar_row_hover)))
            .child(div().flex_1().child(label))
            .child(
                div()
                    .text_color(rgba(theme.sidebar_muted_foreground))
                    .child(item.hint.clone()),
            )
            .on_click(cx.listener(move |list, _, window, cx| {
                list.choose(&owner, action.clone(), window, cx);
            }))
            .into_any_element()
    }

    fn menu_view(&self, theme: Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let presets = snooze::resolve_presets(&self.presets, snooze::system_clock());
        let items = sidebar::thread_menu(&menu.row, &presets);
        let custom = menu.custom;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_px()
                .mx_1()
                .p_1()
                .rounded(px(METRICS.radius_md))
                .border_1()
                .border_color(rgba(theme.sidebar_border))
                .bg(rgba(theme.sidebar_control_surface))
                .children(
                    items
                        .into_iter()
                        .map(|item| self.menu_row(&menu.row, item, theme, cx)),
                )
                .when(custom, |el| {
                    el.child(div().px_2().py_1().child(self.custom.clone()))
                })
                .when_some(self.problem.clone(), |el, problem| {
                    el.child(
                        div()
                            .px_2()
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.error_foreground))
                            .child(problem),
                    )
                })
                .into_any_element(),
        )
    }

    /// A thread dropped on another row of its project: pin, move within the pins, or unpin.
    fn drop_thread(&mut self, dragged: &DraggedThread, target: &Row, siblings: &[Member<'_>], cx: &mut Context<Self>) {
        let steps = sidebar_drag::plan_drop(siblings, &dragged.id, &target.id);
        if steps.is_empty() {
            return;
        }
        let commands = steps
            .iter()
            .map(|step| step.command(&crate::live::commands::new_id()))
            .collect();
        self.store
            .update(cx, |store, cx| store.dispatch_in_order(commands, cx))
            .detach();
    }

    fn project_rows(
        &self,
        project: String,
        rows: Vec<Row>,
        selected: Option<&str>,
        multiline: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut elements = Vec::new();
        let siblings = Rc::new(rows.clone());
        let inbox = project.is_empty();
        let multiple = rows.first().zip(rows.last()).is_some_and(|(a,b)| a.shelf != b.shelf);
        for section in rows.chunk_by(|a,b| a.shelf == b.shelf) {
            let shelf = section[0].shelf;
            let collapsible = !self.archived && matches!(shelf, Shelf::Working | Shelf::Settled | Shelf::Snoozed);
            let key = (project.clone(), shelf);
            let expanded = !collapsible || self.expanded_shelves.contains(&key);
            if !self.archived && (multiple || shelf != Shelf::Inbox) && !(inbox && shelf == Shelf::Inbox) {
                elements.push(div()
                    .id(SharedString::from(format!("shelf-{}-{}", project, shelf.label())))
                    .flex().items_center().gap_1().h(px(25.)).px_2().mt_1()
                    .text_size(px(METRICS.text_xs)).text_color(rgba(theme.sidebar_muted_foreground))
                    .when(collapsible, |header| header.cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme.sidebar_foreground)))
                        .child(icon(if expanded { Icon::ChevronDown } else { Icon::ChevronRight }, 12., theme.sidebar_icon))
                        .on_click(cx.listener(move |list, _, _, cx| {
                            if !list.expanded_shelves.remove(&key) { list.expanded_shelves.insert(key.clone()); }
                            cx.notify();
                        })))
                    .child(shelf.label())
                    .child(section.len().to_string()).into_any_element());
            }
            for row in section {
                let active = selected == Some(row.id.as_str());
                if expanded || active || self.menu.as_ref().is_some_and(|menu| menu.row.id == row.id) {
                    let project_id = if inbox {
                        self.store.read(cx).shell.thread(&row.id).map(|thread| thread.project_id.clone()).unwrap_or_default()
                    } else { project.clone() };
                    let card = inbox && matches!(shelf, Shelf::Inbox | Shelf::Working | Shelf::Pinned);
                    elements.push(self.thread_row(row.clone(), project_id, siblings.clone(), active, card, multiline, theme, cx));
                }
            }
        }
        elements
    }

    fn thread_row(
        &self,
        row: Row,
        project_id: String,
        siblings: Rc<Vec<Row>>,
        selected: bool,
        card: bool,
        multiline: bool,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = row.id.clone();
        let dragged = DraggedThread {
            id: row.id.clone(),
            project_id: project_id.clone(),
            title: row.title.clone().into(),
        };
        let drop_target = row.clone();
        let drop_project = project_id.clone();
        let siblings_for_drop = siblings.clone();
        let menu_row = row.clone();
        let menu_open = self.menu.as_ref().is_some_and(|menu| menu.row.id == row.id);
        let group = SharedString::from(format!("thread-{}", row.id));
        let body = self.row_body(&row, &project_id, card, multiline, group.clone(), theme, cx);
        let item = div()
            .id(group.clone())
            .group(group)
            .flex()
            .items_center()
            .px(px(LAYOUT.sidebar_row_inset))
            .when(card, |el| el.py(px(LAYOUT.sidebar_inset)))
            .when(!card, |el| el.h(px(if multiline && row.branch.is_some() { 50. } else { ROW_HEIGHT })))
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(if row.settled && !selected {theme.sidebar_muted_foreground} else {theme.sidebar_foreground}))
            .cursor_pointer()
            .when(selected, |el| el.bg(rgba(theme.sidebar_row_active)))
            .when(!selected, |el| el.hover(|style| style.bg(rgba(theme.sidebar_row_hover)).text_color(rgba(theme.sidebar_foreground))))
            .child(body)
            .when(!self.archived, |el| {
                el.on_drag(dragged, |dragged, _, _, cx| {
                    cx.new(|_| DraggedThread {
                        id: dragged.id.clone(),
                        project_id: dragged.project_id.clone(),
                        title: dragged.title.clone(),
                    })
                })
                .drag_over::<DraggedThread>(move |style, dragged, _, _| {
                    if dragged.project_id == project_id {
                        style.bg(rgba(theme.sidebar_row_hover))
                    } else {
                        style
                    }
                })
                .on_drop(cx.listener(move |list, dragged: &DraggedThread, _, cx| {
                    if dragged.project_id != drop_project {
                        return;
                    }
                    let members: Vec<Member<'_>> = siblings_for_drop
                        .iter()
                        .filter(|row| list.store.read(cx).shell.thread(&row.id).is_some_and(|t| t.project_id == drop_project))
                        .map(|row| Member { id: &row.id, pinned: row.pinned, key: row.pin_order_key.as_deref() })
                        .collect();
                    list.drop_thread(dragged, &drop_target, &members, cx);
                }))
            })
            .on_click(cx.listener(move |list, _, _, cx| {
                list.menu = None;
                cx.emit(Open(open.clone()));
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |list, _, _, cx| {
                    list.problem = None;
                    list.load_presets(cx);
                    list.menu = Some(OpenMenu {
                        row: menu_row.clone(),
                        confirm_delete: false,
                        custom: false,
                    });
                    cx.notify();
                }),
            );
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .when(card, |el| el.py(px(2.)))
            .child(item)
            .children(menu_open.then(|| self.menu_view(theme, cx)).flatten())
            .with_animation(SharedString::from(format!("sidebar-entry-{}-{:?}", row.id, row.shelf)),
                Animation::new(std::time::Duration::from_millis(150)).with_easing(|t| 1. - (1. - t).powi(2)),
                move |el,t| el.relative().top(px((1. - t) * if card { 40. } else { ROW_HEIGHT })).opacity(t))
            .into_any_element()
    }
}

impl Render for SidebarList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let settings = super::client_settings::current(cx);
        let values = settings.values();
        let working_shelf = values["sidebarWorkingShelfEnabled"].as_bool().unwrap_or(true);
        let folders = values["boringSidebarEnabled"] == true;
        let multiline = folders && values["boringSidebarMultilineRows"] == true;
        let (mut groups, selected) = {
            let store = self.store.read(cx);
            (
                sidebar::groups(&store.shell, "", self.archived, snooze::system_clock().now_ms),
                store.selected.clone(),
            )
        };
        if !self.archived {
            for group in &mut groups {
                sidebar::arrange(&mut group.rows, working_shelf, folders);
            }
        }
        let archived = self.archived;
        let hidden: Vec<_> = self.store.read(cx).shell.projects().iter()
            .filter(|p| archived && p.archived_at.is_some())
            .map(|p| (p.id.clone(), p.title.clone())).collect();
        let empty = groups.is_empty() && hidden.is_empty();
        if self.scope.as_deref().is_some_and(|id| !archived && !groups.iter().any(|g| g.project_id == id)) {
            self.scope = None;
        }
        let picker = self.projects_open && !archived;
        let inbox = !picker && !folders && !archived;
        if !picker && !archived {
            groups.retain(|g| self.scope.as_ref().is_none_or(|id| id == &g.project_id));
        }
        let mut cards = Vec::new();
        if inbox {
            let mut rows: Vec<_> = groups.drain(..).flat_map(|group| group.rows).collect();
            sidebar::arrange(&mut rows, working_shelf, false);
            if !empty && rows.is_empty() {
                cards.push(div().py_6().text_center().text_color(rgba(theme.sidebar_muted_foreground))
                    .text_size(px(METRICS.text_xs)).child("No active threads").into_any_element());
            }
            cards.extend(self.project_rows(String::new(), rows, selected.as_deref(), false, theme, cx));
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .when(!archived && (picker || self.adding), |col| col.child(self.project_form(theme, cx)))
            .when(picker && self.scope.is_some(), |col| col.child(
                div().id("all-projects").px_2().py_1().text_size(px(METRICS.text_sm))
                    .rounded(px(METRICS.radius_md)).cursor_pointer().hover(|s|s.bg(rgba(theme.sidebar_row_hover)))
                    .child("All projects").on_click(cx.listener(|list,_,_,cx| {
                        list.scope = None;
                        list.toggle_projects(cx);
                    }))
            ))
            .when(archived || !empty || picker, |col| col.child(
                div()
                    .id("sidebar-archived-toggle")
                    .flex()
                    .items_center()
                    .px(px(LAYOUT.sidebar_row_inset))
                    .h(px(PROJECT_ROW_HEIGHT))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.sidebar_muted_foreground))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme.sidebar_foreground)))
                    .gap_2()
                    .child(icon(if archived { Icon::ChevronLeft } else { Icon::RotateCcw }, 14., theme.sidebar_icon))
                    .child(if archived { "Back to threads" } else { "Archive" })
                    .on_click(cx.listener(|list, _, _, cx| {
                        if list.updating { return; }
                        list.removal = None;
                        list.project_menu = None;
                        list.project_error = None;
                        list.projects_open = false;
                        list.archived = !list.archived;
                        list.menu = None;
                        cx.notify();
                    })),
            ))
            .child(
                div()
                    .id("live-sidebar")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(!inbox, |el| el.gap_1())
                    .children(cards)
                    .children(if archived { self.project_error.clone() } else { None }
                        .map(|e| div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.error)).child(e)))
                    .children(hidden.into_iter().map(|(id, title)| {
                        div().flex().items_center().gap_2().px_2().py_1()
                            .text_size(px(METRICS.text_xs))
                            .child(icon(Icon::Folder, 14., theme.sidebar_icon))
                            .child(div().flex_1().min_w_0().overflow_hidden().child(title))
                            .child(div().id(SharedString::from(format!("restore-project-{id}")))
                                .cursor_pointer().text_color(rgba(theme.primary)).child("Restore")
                                .on_click(cx.listener(move |list, _, _, cx| {
                                    list.update_project(commands::project_flag(
                                        &commands::new_id(), &id, "archived", false,
                                    ), cx);
                                })))
                    }))
                    .children(groups.into_iter().map(|group| {
                        let new_id = group.project_id.clone();
                        let toggle_id = new_id.clone();
                        let edit_id = new_id.clone();
                        let title = group.title.clone();
                        let collapsed = self.collapsed.contains(&new_id);
                        let project = self.store.read(cx).shell.project(&new_id);
                        let pinned = project.is_some_and(|p| p.pinned_at.is_some());
                        let controls = project.filter(|_| self.project_menu.as_ref() == Some(&new_id))
                            .map(|p| p.workspace_root.clone())
                            .map(|path| self.project_controls(new_id.clone(), pinned, path, theme, cx));
                        div()
                            .flex()
                            .flex_col().flex_shrink_0()
                            .child(
                                div().group("project-row")
                                    .flex().rounded(px(METRICS.radius_md)).hover(|s|s.bg(rgba(theme.sidebar_row_hover)))
                                    .items_center()
                                    .px(px(LAYOUT.sidebar_row_inset))
                                    .h(px(PROJECT_ROW_HEIGHT))
                                    .text_size(px(METRICS.text_xs))
                                    .text_color(rgba(theme.sidebar_muted_foreground))
                                    .gap(px(10.)).when(!picker, |el|el.mt_2())
                                    .child(div().id(SharedString::from(format!("project-{toggle_id}")))
                                        .flex().flex_1().gap_2().items_center().min_w_0().overflow_hidden().cursor_pointer()
                                        .text_size(px(METRICS.text_sm)).font_weight(gpui::FontWeight::MEDIUM).text_color(rgba(theme.sidebar_foreground))
                                        .child(icon(Icon::Folder, 16., if pinned { theme.primary } else { theme.sidebar_icon }))
                                        .child(div().flex_1().min_w_0().truncate().child(group.title))
                                        .when(collapsed && !picker && !group.rows.is_empty(), |el|el.child(
                                            div().text_size(px(METRICS.text_xs)).text_color(rgba(theme.sidebar_muted_foreground)).child(group.rows.len().to_string())))
                                        .on_click(cx.listener(move |list, _, _, cx| {
                                            if picker {
                                                list.scope = Some(toggle_id.clone());
                                                list.toggle_projects(cx);
                                                return;
                                            }
                                            if !list.collapsed.remove(&toggle_id) { list.collapsed.insert(toggle_id.clone()); }
                                            cx.notify();
                                        })))
                                    .when(!archived, |el| el.child(
                                        div().id(SharedString::from(format!("edit-project-{edit_id}")))
                                            .size(px(22.)).flex().items_center().justify_center().rounded(px(METRICS.radius_sm))
                                            .when(!picker, |el| el.invisible().group_hover("project-row", |s|s.visible()))
                                            .cursor_pointer().child("•••")
                                            .hover(|s| s.text_color(rgba(theme.sidebar_foreground)))
                                            .on_click(cx.listener(move |list, _, window, cx| {
                                                if list.updating { return; }
                                                list.removal = None;
                                                list.project_error = None;
                                                if list.project_menu.as_ref() == Some(&edit_id) {
                                                    list.project_menu = None;
                                                } else {
                                                    list.project_menu = Some(edit_id.clone());
                                                    list.project_name.update(cx, |input, cx| {
                                                        input.set_draft(&title, cx);
                                                        input.focus(window);
                                                    });
                                                }
                                                cx.notify();
                                            }))))
                                    .when(!archived, |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!("new-thread-{}", group.project_id)))
                                                .cursor_pointer()
                                                .size(px(22.)).flex().items_center().justify_center().rounded(px(METRICS.radius_sm))
                                                .when(!picker, |el| el.invisible().group_hover("project-row", |s|s.visible()))
                                                .hover(|style| {
                                                    style.text_color(rgba(theme.sidebar_foreground))
                                                })
                                                .child(icon(Icon::Plus, 15., theme.sidebar_icon))
                                                .on_click(cx.listener(move |list, _, _, cx| {
                                                    list.projects_open = false;
                                                    list.scope = Some(new_id.clone()).filter(|_|picker || list.scope.is_some());
                                                    list.collapsed.remove(&new_id);
                                                    cx.notify();
                                                    cx.emit(NewThread(new_id.clone()));
                                                })),
                                        )
                                    })
                                    .when(!picker, |el| el.child(icon(if collapsed {Icon::ChevronRight} else {Icon::ChevronDown}, 12., theme.sidebar_icon))),
                            )
                            .children(controls)
                            .when(!picker && !collapsed, |container| container.children(self.project_rows(
                                group.project_id, group.rows, selected.as_deref(), multiline, theme, cx,
                            )))
                    }))
                    .when(empty, |el| {
                        el.child(
                            div()
                                .px(px(LAYOUT.sidebar_row_inset))
                                .py_6().text_center().flex().flex_col().items_center().gap_2()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.sidebar_muted_foreground))
                                .child(div().opacity(0.6).child(if archived { "No archived projects or threads" } else { "No projects yet" }))
                                .when(!archived && !picker && !self.adding, |col| col.child(
                                    div().id("empty-add-project").cursor_pointer().tab_stop(true)
                                        .flex().items_center().gap(px(6.)).px(px(10.)).h(px(26.)).text_size(px(METRICS.text_2xs))
                                        .rounded_md().border_1().border_color(rgba(theme.sidebar_border))
                                        .hover(|s| s.bg(rgba(theme.sidebar_row_hover)))
                                        .child(icon(Icon::Plus, 12., theme.sidebar_icon)).child("Add project")
                                        .on_click(cx.listener(|list, _, window, cx| list.toggle_folder(window, cx)))
                                )),
                        )
                    }),
            )
    }
}

// The server may use a different path separator from the desktop.
fn project_title(path: &str) -> Option<String> {
    let name = path.trim().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next()?;
    (!matches!(name, "" | "." | "..")).then(|| name.to_owned())
}

#[test]
fn project_titles_use_the_server_folder_name() {
    assert_eq!(project_title("/work/Team App/").as_deref(), Some("Team App"));
    assert_eq!(project_title(r"C:\src\Demo").as_deref(), Some("Demo"));
    assert_eq!(project_title("  "), None);
    assert_eq!(project_title("/"), None);
}
