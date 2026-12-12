//! Card, slim and folder variants of SidebarThreadRow.tsx.
use super::*;
use gpui::{Animation, AnimationExt as _, FontWeight};
use std::time::Duration;

fn status(row: &Row, theme: Theme) -> AnyElement {
    let base = div()
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(METRICS.text_xs))
        .text_color(rgba(theme.secondary_label));
    if let Some(label) = row.snoozed.as_ref() {
        return base
            .child(icon(Icon::RotateCcw, 12., theme.sidebar_icon))
            .child(label.clone())
            .into_any_element();
    }
    if let Some(pill) = row.pill {
        let (glyph, color) = match pill.label {
            "Failed" => (Icon::CircleAlert, theme.error),
            "Awaiting Input" => (Icon::MessageCircleQuestion, theme.warning),
            "Pending Approval" => (Icon::ShieldQuestion, theme.warning),
            _ => (Icon::CircleDot, theme.primary),
        };
        let mark = icon(glyph, 14., color);
        let mark = if pill.pulse {
            mark.with_animation(
                SharedString::from(format!("pulse-{}", row.id)),
                Animation::new(Duration::from_secs(2)).repeat(),
                |el, t| el.opacity(0.75 + 0.25 * (std::f32::consts::TAU * t).cos()),
            )
            .into_any_element()
        } else {
            mark.into_any_element()
        };
        return base
            .text_color(rgba(color))
            .font_weight(FontWeight::MEDIUM)
            .child(mark)
            .child(pill.label)
            .into_any_element();
    }
    base.child(row.activity.clone()).into_any_element()
}

impl SidebarList {
    pub(super) fn row_body(
        &self,
        row: &Row,
        project_id: &str,
        card: bool,
        multiline: bool,
        group: SharedString,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let store = self.store.read(cx);
        let project = store.shell.project(project_id);
        let thread = store.shell.thread(&row.id);
        let name = project.map(|p| p.title.clone()).unwrap_or_default();
        let provider = thread
            .and_then(|thread| thread.raw.pointer("/modelSelection/instanceId"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(METRICS.text_sm))
            .font_weight(if row.settled {
                FontWeight::NORMAL
            } else {
                FontWeight::MEDIUM
            })
            .child(row.title.clone());
        let quick = row.clone();
        let (glyph, action) = if row.archived {
            (Icon::Undo, MenuAction::Unarchive)
        } else if row.snoozed.is_some() {
            (Icon::RotateCcw, MenuAction::Unsnooze)
        } else if row.settled {
            (Icon::Undo, MenuAction::Unsettle)
        } else {
            (Icon::Check, MenuAction::Settle)
        };
        let slot = div()
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_end()
            .min_w(px(32.))
            .h(px(20.))
            .child(
                div()
                    .group_hover(group.clone(), |s| s.opacity(0.))
                    .child(status(row, theme)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("thread-action-{}", row.id)))
                    .absolute()
                    .right_0()
                    .w(px(26.))
                    .h(px(20.))
                    .flex()
                    .justify_center()
                    .items_center()
                    .rounded(px(METRICS.radius_sm))
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .hover(|s| s.bg(rgba(theme.sidebar_row_active)))
                    .child(icon(glyph, 14., theme.sidebar_icon))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |list, _, window, cx| {
                        cx.stop_propagation();
                        list.choose(&quick, action.clone(), window, cx);
                    })),
            );
        let line = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(20.))
            .min_w_0()
            .when(row.pinned, |line| {
                line.child(icon(Icon::CircleDot, 12., theme.sidebar_icon))
            });
        let mut body = div().flex().flex_col().justify_center().min_w_0().flex_1();
        if card {
            body = body
                .child(
                    line.child(icon(Icon::Folder, 16., theme.sidebar_icon))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(METRICS.text_xs))
                                .text_color(rgba(theme.secondary_label))
                                .child(name),
                        )
                        .child(slot),
                )
                .child(div().flex().items_center().h(px(20.)).mt_1().child(title));
            if let Some(provider) = provider {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .mt(px(2.))
                        .h(px(16.))
                        .text_color(rgba(theme.secondary_label))
                        .text_size(px(METRICS.text_xs))
                        .child(div().min_w_0().truncate().child(provider))
                        .child(icon(Icon::Bot, 14., theme.sidebar_icon)),
                );
            }
        } else {
            body = body.child(line.child(title).child(slot));
            if let Some(branch) = row.branch.as_ref().filter(|_| multiline) {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .mt(px(2.))
                        .h(px(16.))
                        .text_color(rgba(theme.secondary_label))
                        .text_size(px(METRICS.text_xs))
                        .child(icon(Icon::GitBranch, 12., theme.sidebar_icon))
                        .child(div().flex_1().min_w_0().truncate().child(branch.clone())),
                );
            }
        }
        body.into_any_element()
    }
}
