//! The project choice above the composer while no thread is open, after the draft hero's project
//! dropdown (`DraftHeroHeadline.tsx`). Nothing here has been seen on a screen.

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Entity, EventEmitter, FontWeight, IntoElement, Render, Subscription,
    Window, deferred, div, prelude::*, px, rgba,
};

use crate::{composer::{Composer, MenuKey}, live::store::LiveStore};

use super::{
    icons::{icon, Icon},
    logic::project_picker::{Entry, current as current_entry, filter},
    theme::{METRICS, Theme, current},
};

const PICKER_WIDTH: f32 = 288.;
const PICKER_MAX_HEIGHT: f32 = 288.;

pub(crate) struct ProjectPicked(pub(crate) String);

pub(crate) struct ProjectPicker {
    store: Entity<LiveStore>,
    search: Entity<Composer>,
    chosen: Option<String>,
    open: bool,
    highlighted: usize,
    scroll: gpui::ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ProjectPicked> for ProjectPicker {}

impl ProjectPicker {
    pub(crate) fn new(store: Entity<LiveStore>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            let mut input = Composer::with_placeholder("Search projects...", true, cx);
            input.set_menu_keys(true);
            input
        });
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.observe(&search, |picker, _, cx| {
                picker.highlighted = 0;
                picker.scroll.scroll_to_item(0);
                cx.notify();
            }),
            cx.subscribe(&search, |picker, _, key: &MenuKey, cx| {
                if !picker.open { return; }
                let matches = filter(&picker.entries(cx), picker.search.read(cx).draft());
                match key {
                    MenuKey::Accept => {
                        if let Some(entry) = matches.get(picker.highlighted) {
                            picker.pick(entry.id.clone(), cx);
                        }
                    }
                    MenuKey::Dismiss => picker.open = false,
                    MenuKey::Previous | MenuKey::Next => {
                        picker.highlighted = super::logic::palette::step(picker.highlighted, matches.len(), *key == MenuKey::Next);
                        picker.scroll.scroll_to_item(picker.highlighted);
                    }
                }
                cx.notify();
            }),
        ];
        Self {
            store,
            search,
            chosen: None,
            open: false,
            highlighted: 0,
            scroll: gpui::ScrollHandle::new(),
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

    fn list(&self, height: f32, entries: &[Entry], chosen: Option<&str>, theme: Theme, cx: &Context<Self>) -> AnyElement {
        let query = self.search.read(cx).draft().to_owned();
        let filtered = filter(entries, &query);
        let empty = filtered.is_empty();
        let rows = filtered.into_iter().enumerate().map(|(index, entry)| {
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
                .flex_shrink_0()
                .when(self.highlighted == index, |row| row.bg(rgba(theme.accent)))
                .hover(|row| row.bg(rgba(theme.accent)))
                .cursor_pointer()
                .child(icon(Icon::Folder,16.,theme.icon_muted))
                .on_mouse_move(cx.listener(move |picker,_,_,cx| {
                    if picker.highlighted != index {
                        picker.highlighted = index;
                        cx.notify();
                    }
                }))
                .child(div().flex_1().min_w_0().truncate().child(entry.title.clone()))
                .when(chosen == Some(entry.id.as_str()), |row| row.child(icon(Icon::Check,15.,theme.icon_muted)))
                .on_click(cx.listener(move |picker, _, _, cx| picker.pick(id.clone(), cx)))
        });
        deferred(
            div()
                .absolute()
                .bottom_full()
                .mb_1()
                .left(gpui::relative(0.5))
                .ml(px(-PICKER_WIDTH * 0.5))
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
                .child(
                    div()
                        .flex().items_center().gap_2().px_3().py_1()
                        .child(icon(Icon::Search, 16.,theme.icon_muted))
                        .border_b_1()
                        .border_color(rgba(theme.border))
                        .child(div().flex_1().min_w_0().child(self.search.clone())),
                )
                .child(
                    div()
                        .id("project-list")
                        .flex()
                        .flex_col()
                        .track_scroll(&self.scroll)
                        .max_h(px((height * 0.33).min(PICKER_MAX_HEIGHT)))
                        .overflow_y_scroll()
                        .p_1()
                        .children(rows)
                        .when(empty, |list| list.child(div().p_3().text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground)).child("No projects found."))),
                )
                .with_animation("project-picker-pop", Animation::new(std::time::Duration::from_millis(150)).with_easing(gpui::ease_in_out),
                    |popup, progress| popup.opacity(progress).mb(px(4.*progress))),
        )
        .with_priority(1)
        .into_any_element()
    }
}

impl Render for ProjectPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries(cx);
        let Some(shown) = current_entry(&entries, self.chosen.as_deref()).cloned() else {
            return div().into_any_element();
        };
        let theme = current(cx);
        let several = entries.len() > 1;
        let width: f32 = window.viewport_size().width.into();
        let height: f32 = window.viewport_size().height.into();
        let inline = width >= 1024. && height > 448. && shown.title.chars().count() <= 22;
        let button = div()
            .id("project-trigger")
            .flex()
            .items_center()
            .gap_1()
            .h(px(if inline { 40. } else { 30. }))
            .max_w(px((width * 0.40).min(355.)))
            .when(several, |button| button.px_2())
            .rounded(px(METRICS.radius_md))
            .font_weight(FontWeight::MEDIUM)
            .text_size(px(if inline { 30. } else { 16. }))
            .text_color(rgba(theme.foreground))
            .when(several, |button| {
                button.hover(|button| button.bg(rgba(theme.accent))).cursor_pointer()
            })
            .child(div().min_w_0().truncate().child(shown.title.clone()))
            .when(several, |b| b.child(icon(Icon::ChevronDown, 16.,theme.icon_muted)))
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
            .flex().items_center().justify_center().w_full().min_w_0().gap_2()
            .when(!inline, |row| row.flex_col())
            .mb(px(if height > 448. { 20. } else { 0. }))
            .text_color(rgba(theme.foreground))
            .when(height > 448., |row| row.child(div()
                .text_size(px(if width >= 640. { 30. } else { 24. }))
                .font_weight(FontWeight::NORMAL)
                .child(if inline { "What should we build in" } else { "What should we build?" })))
            .child(div().relative().flex().min_w_0().items_center().child(button)
                .when(inline, |anchor| anchor.child(div().text_size(px(30.)).child("?")))
                .when(self.open && several, |anchor| {
                    anchor.child(self.list(height, &entries, Some(&shown.id), theme, cx))
                }))
            .into_any_element()
    }
}
