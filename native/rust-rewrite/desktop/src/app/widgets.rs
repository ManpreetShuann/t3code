//! The handful of original components every screen reuses.
//!
//! Each one names the file it comes from. A screen composes these instead of
//! writing its own paddings and colours, so two screens built by two people
//! still look like one app. Add one here only when a second screen needs it.

use gpui::{AnyElement, FontWeight, IntoElement, Styled, div, prelude::*, px, rgba};

use super::theme::{METRICS, Theme};

/// components/settings/settingsLayout.tsx `SettingsPageContainer`: one scrolling
/// column of sections, centred at the readable page width.
pub(crate) fn settings_page(theme: Theme, sections: Vec<AnyElement>) -> impl IntoElement {
    div()
        .id("settings-page")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .bg(rgba(theme.background))
        .text_color(rgba(theme.foreground))
        .child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .max_w(px(768.))
                .mx_auto()
                .px_4()
                .py_6()
                .gap_8()
                .children(sections),
        )
}

/// components/settings/settingsLayout.tsx `SettingsSection`: a semibold heading
/// over one rounded group of rows.
pub(crate) fn settings_section(
    theme: Theme,
    title: &str,
    rows: Vec<AnyElement>,
) -> impl IntoElement {
    let count = rows.len();
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .px_4()
                .text_size(px(METRICS.text_base))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgba(theme.foreground))
                .child(title.to_owned()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(METRICS.radius_xl))
                .border_1()
                .border_color(rgba(theme.border))
                .bg(rgba(theme.card))
                .children(rows.into_iter().enumerate().map(|(index, row)| {
                    div()
                        .when(index + 1 < count, |row| {
                            row.border_b_1().border_color(rgba(theme.border))
                        })
                        .child(row)
                })),
        )
}

/// components/settings/settingsLayout.tsx `SettingsRow`: title and description
/// on the left, the control on the right.
pub(crate) fn settings_row(
    theme: Theme,
    title: &str,
    description: &str,
    control: impl IntoElement,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_8()
        .px_4()
        .py_3()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_size(px(METRICS.text_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(theme.foreground))
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .max_w(px(512.))
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child(description.to_owned()),
                ),
        )
        .child(div().flex().flex_shrink_0().items_center().child(control))
        .into_any_element()
}

/// components/ui/switch.tsx at its desktop size: a 30x18 track with a 14px thumb.
pub(crate) fn switch(theme: Theme, checked: bool) -> impl IntoElement {
    div()
        .w(px(30.))
        .h(px(18.))
        .p(px(2.))
        .rounded_full()
        .flex()
        .items_center()
        .when(!checked, |track| track.bg(rgba(theme.input)))
        .when(checked, |track| {
            track.justify_end().bg(rgba(theme.primary))
        })
        .child(
            div()
                .size(px(14.))
                .rounded_full()
                .bg(rgba(if checked {
                    theme.background
                } else {
                    theme.muted_foreground
                })),
        )
}

/// components/ui/select.tsx `SelectTrigger` at `size="sm"`: a bordered control
/// showing the chosen option's label.
pub(crate) fn select(theme: Theme, label: &str, width: f32) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .w(px(width))
        .h(px(32.))
        .px(px(11.))
        .rounded(px(METRICS.radius_md))
        .border_1()
        .border_color(rgba(theme.input))
        .bg(rgba(theme.popover))
        .text_size(px(METRICS.text_sm))
        .text_color(rgba(theme.foreground))
        .child(div().min_w_0().child(label.to_owned()))
        .child(
            div()
                .text_size(px(METRICS.text_xs))
                .text_color(rgba(theme.icon_muted))
                .child("⌄"),
        )
}

/// components/ui/button.tsx, the `default` and `outline` variants at `size="sm"`.
pub(crate) fn button(theme: Theme, label: &str, primary: bool) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(32.))
        .px(px(11.))
        .rounded(px(METRICS.radius_md))
        .border_1()
        .border_color(rgba(if primary { theme.primary } else { theme.input }))
        .bg(rgba(if primary { theme.primary } else { theme.popover }))
        .text_size(px(METRICS.text_sm))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(if primary {
            theme.primary_foreground
        } else {
            theme.foreground
        }))
        .child(label.to_owned())
}

/// components/ui/empty.tsx at `size="hero"`: a centred title, one line of
/// explanation, and the actions under them.
pub(crate) fn empty_hero(
    theme: Theme,
    title: &str,
    description: &str,
    actions: Vec<AnyElement>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .bg(rgba(theme.background))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .w_full()
                .max_w(px(512.))
                .px_8()
                .py(px(48.))
                .gap_2()
                .child(
                    div()
                        .text_size(px(METRICS.text_lg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(theme.foreground))
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_size(px(METRICS.text_sm))
                        .text_color(rgba(theme.muted_foreground))
                        .child(description.to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .mt(px(24.))
                        .children(actions),
                ),
        )
}
