//! The project choice above the composer while no thread is open, after the draft hero's project
//! dropdown (`DraftHeroHeadline.tsx`). Nothing here has been seen on a screen.

use gpui::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, KeyDownEvent, Render, Subscription,
    Window, deferred, div, prelude::*, px, rgba,
};

use crate::{composer::Composer, live::store::LiveStore};

use super::{
    logic::project_picker::{Entry, current as current_entry, filter},
    theme::{METRICS, Theme, current},
};

const PICKER_WIDTH: f32 = 320.;
const PICKER_MAX_HEIGHT: f32 = 288.;

pub(crate) struct ProjectPicked(pub(crate) String);

pub(crate) struct ProjectPicker {
    store: Entity<LiveStore>,
    search: Entity<Composer>,
    chosen: Option<String>,
    open: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ProjectPicked> for ProjectPicker {}

impl ProjectPicker {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| Composer::with_placeholder("Search projects", true, cx));
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&search, |_, _, cx| cx.notify()),
        ];
        Self {
            store,
            search,
            chosen: None,
            open: false,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn set_chosen(&mut self, project: Option<String>, cx: &mut Context<Self>) {
        self.chosen = project;
        cx.notify();
    }

    fn entries(&self, cx: &gpui::App) -> Vec<Entry> {
        self.store
            .read(cx)
            .shell
            .sidebar()
            .iter()
            .map(|group| Entry::new(&group.project.id, &group.project.title, &group.project.workspace_root))
            .collect()
    }

    fn pick(&mut self, id: String, cx: &mut Context<Self>) {
        self.chosen = Some(id.clone());
        self.open = false;
        cx.emit(ProjectPicked(id));
        cx.notify();
    }

    fn list(&self, entries: &[Entry], chosen: Option<&str>, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let query = self.search.read(cx).draft().to_owned();
        let rows = filter(entries, &query).into_iter().enumerate().map(|(index, entry)| {
            let id = entry.id.clone();
            div()
                .id(("project-pick", index))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py(px(6.))
                .rounded(px(METRICS.radius_md))
                .text_size(px(METRICS.text_sm))
                .when(chosen == Some(entry.id.as_str()), |row| row.bg(rgba(theme.accent)))
                .hover(|row| row.bg(rgba(theme.accent)))
                .cursor_pointer()
                .child(div().flex_none().child(entry.title.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(entry.path.clone()),
                )
                .on_click(cx.listener(move |picker, _, _, cx| picker.pick(id.clone(), cx)))
        });
        deferred(
            div()
                .absolute()
                .top(px(30.))
                .left_0()
                .w(px(PICKER_WIDTH))
                .rounded(px(METRICS.radius_lg))
                .border_1()
                .border_color(rgba(theme.border))
                .bg(rgba(theme.popover))
                .text_color(rgba(theme.popover_foreground))
                .shadow_lg()
                .occlude()
                .on_mouse_down_out(cx.listener(|picker, _, _, cx| {
                    picker.open = false;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|picker, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        picker.open = false;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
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
                        .id("project-list")
                        .flex()
                        .flex_col()
                        .max_h(px(PICKER_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .p_1()
                        .children(rows),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }
}

impl Render for ProjectPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries(cx);
        let Some(shown) = current_entry(&entries, self.chosen.as_deref()).cloned() else {
            return div().into_any_element();
        };
        let theme = current(cx);
        let several = entries.len() > 1;
        let button = div()
            .id("project-trigger")
            .flex()
            .items_center()
            .gap_1()
            .h(px(28.))
            .px_2()
            .rounded(px(METRICS.radius_md))
            .text_size(px(METRICS.text_sm))
            .text_color(rgba(theme.foreground))
            .when(several, |button| {
                button.hover(|button| button.bg(rgba(theme.accent))).cursor_pointer()
            })
            .child(format!("{}{}", shown.title, if several { " ⌄" } else { "" }))
            .on_click(cx.listener(move |picker, _, window, cx| {
                if picker.store.read(cx).shell.sidebar().len() < 2 {
                    return;
                }
                picker.open = !picker.open;
                if picker.open {
                    picker.search.update(cx, |search, cx| {
                        search.set_draft("", cx);
                        search.focus(window);
                    });
                }
                cx.notify();
            }));
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_1()
            .child(
                div()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child("New thread in"),
            )
            .child(div().relative().child(button).when(self.open && several, |anchor| {
                anchor.child(self.list(&entries, Some(&shown.id), theme, cx))
            }))
            .into_any_element()
    }
}
