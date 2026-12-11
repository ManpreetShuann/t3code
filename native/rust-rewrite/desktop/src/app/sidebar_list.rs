//! The sidebar's project and thread list with its archived view, row menu and snooze, after
//! `Sidebar.tsx`. What it lists and offers is `logic::sidebar`. Nothing here has been seen on a screen.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, MouseButton, Render, SharedString,
    Subscription, Window, div, prelude::*, px, rgba,
};

use crate::{
    appearance::LAYOUT,
    composer::{Composer, SendRequested},
    live::{commands::ThreadAction, store::LiveStore},
};

use super::{
    logic::{
        sidebar::{self, MenuAction, MenuItem, Row},
        sidebar_drag::{self, Member},
        snooze,
    },
    theme::{METRICS, Theme, current},
};

pub(crate) struct Open(pub(crate) String);
pub(crate) struct NewThread(pub(crate) String);

/// `Sidebar.tsx` row height and the pill dot.
pub(crate) const ROW_HEIGHT: f32 = 32.;
pub(crate) const PROJECT_ROW_HEIGHT: f32 = 28.;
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
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe(&custom, |list, _, _: &SendRequested, cx| list.submit_custom(cx)),
        ];
        Self {
            store,
            archived: false,
            menu: None,
            custom,
            problem: None,
            presets: snooze::DEFAULT_PRESETS.to_vec(),
            _subscriptions: subscriptions,
        }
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

    fn thread_row(
        &self,
        row: Row,
        project_id: String,
        siblings: Rc<Vec<Row>>,
        selected: bool,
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
        let item = div()
            .id(SharedString::from(format!("thread-{}", row.id)))
            .flex()
            .items_center()
            .gap_1()
            .px(px(LAYOUT.sidebar_row_inset))
            .h(px(ROW_HEIGHT))
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .cursor_pointer()
            .when(selected, |el| el.bg(rgba(theme.sidebar_row_selected)))
            .hover(|style| style.bg(rgba(theme.sidebar_row_hover)))
            .child(div().flex_1().min_w_0().overflow_hidden().child(row.title.clone()))
            .when(row.pinned, |el| el.child(div().text_xs().child("★")))
            .when_some(row.snoozed.clone(), |el, label| {
                el.child(
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.sidebar_muted_foreground))
                        .child(format!("⏾ {label}")),
                )
            })
            .when_some(row.pill, |el, pill| {
                el.child(
                    div()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.sidebar_muted_foreground))
                        .child(pill.label),
                )
            })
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
            .child(item)
            .children(menu_open.then(|| self.menu_view(theme, cx)).flatten())
            .into_any_element()
    }
}

impl Render for SidebarList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = current(cx);
        let (groups, selected) = {
            let store = self.store.read(cx);
            (
                sidebar::groups(&store.shell, "", self.archived, snooze::system_clock().now_ms),
                store.selected.clone(),
            )
        };
        let archived = self.archived;
        let empty = groups.is_empty();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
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
                    .child(if archived { "← Back to threads" } else { "Archived threads" })
                    .on_click(cx.listener(|list, _, _, cx| {
                        list.archived = !list.archived;
                        list.menu = None;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("live-sidebar")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_1()
                    .children(groups.into_iter().map(|group| {
                        let new_id = group.project_id.clone();
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .px(px(LAYOUT.sidebar_row_inset))
                                    .h(px(PROJECT_ROW_HEIGHT))
                                    .text_size(px(METRICS.text_xs))
                                    .text_color(rgba(theme.sidebar_muted_foreground))
                                    .child(div().flex_1().min_w_0().overflow_hidden().child(group.title))
                                    .when(!archived, |el| {
                                        el.child(
                                            div()
                                                .id(SharedString::from(format!("new-thread-{}", group.project_id)))
                                                .cursor_pointer()
                                                .px_1()
                                                .hover(|style| {
                                                    style.text_color(rgba(theme.sidebar_foreground))
                                                })
                                                .child("+")
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    cx.emit(NewThread(new_id.clone()));
                                                })),
                                        )
                                    }),
                            )
                            .children({
                                let project_id = group.project_id.clone();
                                let siblings = Rc::new(group.rows.clone());
                                group
                                    .rows
                                    .into_iter()
                                    .map(|row| {
                                        let active = selected.as_deref() == Some(row.id.as_str());
                                        self.thread_row(row, project_id.clone(), siblings.clone(), active, theme, cx)
                                    })
                                    .collect::<Vec<_>>()
                            })
                    }))
                    .when(empty, |el| {
                        el.child(
                            div()
                                .px(px(LAYOUT.sidebar_row_inset))
                                .py_2()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.sidebar_muted_foreground))
                                .child(if archived { "No archived threads" } else { "No projects yet" }),
                        )
                    }),
            )
    }
}
