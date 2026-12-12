//! The handful of original components every screen reuses.
//!
//! Each one names the file it comes from. A screen composes these instead of
//! writing its own paddings and colours, so two screens built by two people
//! still look like one app. Add one here only when a second screen needs it.

use gpui::{AnyElement, FontWeight, IntoElement, Styled, div, prelude::*, px, rgba};

use super::{
    icons::{Icon, icon},
    theme::{METRICS, Theme},
};
use std::time::Instant;

pub(crate) fn alpha(color: u32, opacity: f32) -> u32 {
    (color & 0xffffff00) | ((color & 255) as f32 * opacity).round() as u32
}

pub(crate) fn device_scope(theme: Theme) -> AnyElement {
        // The native client currently stores these preferences at device scope.
        let scope = |label: &'static str| div().id(label)
            .tooltip(|_, cx| cx.new(|_| Hint("These preferences apply across this device.")).into())
            .flex().items_center().h(px(28.)).pl(px(9.)).pr(px(18.))
            .rounded(px(METRICS.radius_lg)).border_1().border_color(rgba(theme.input))
            .bg(rgba(theme.popover)).text_color(rgba(theme.foreground)).child(label);
        div().relative().top(px(-1.)).flex().flex_wrap().items_center().gap(px(5.)).px_4().line_height(px(20.))
            .text_size(px(METRICS.text_sm)).text_color(rgba(theme.muted_foreground))
            .child("Applying settings for").child(scope("All projects"))
            .child("across").child(scope("All environments")).into_any_element()
}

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
                .max_w(px(896.))
                .flex_shrink_0()
                .mx_auto()
                .px(px(30.))
                .pt_6()
                .pb_12()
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
                .flex()
                .items_center()
                .min_h(px(28.))
                .text_size(px(METRICS.text_base))
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(theme.foreground))
                .child(title.to_owned()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(px(METRICS.radius_xl))
                .border_1()
                .border_color(rgba(alpha(theme.border, 0.6)))
                .bg(rgba(alpha(theme.card, 0.4)))
                .children(rows.into_iter().enumerate().map(|(index, row)| {
                    div()
                        .when(index + 1 < count, |row| {
                            row.border_b_1()
                                .border_color(rgba(alpha(theme.border, 0.5)))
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
        .flex_wrap()
        .gap_x_8()
        .gap_y_3()
        .px_4()
        .py_3()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(220.))
                .gap_1()
                .child(
                    div()
                        .text_size(px(METRICS.text_sm))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(theme.foreground))
                        .child(title.to_owned()),
                )
                .when(!description.is_empty(), |label| {
                    label.child(
                        div()
                            .max_w(px(672.))
                            .line_height(px(18.))
                            .text_size(px(METRICS.text_xs))
                            .text_color(rgba(theme.muted_foreground))
                            .child(description.to_owned()),
                    )
                }),
        )
        .child(div().flex().flex_shrink_0().items_center().child(control))
        .into_any_element()
}

/// components/ui/switch.tsx at its desktop size: a 30x18 track with a 14px thumb.
pub(crate) fn switch(theme: Theme, checked: bool) -> impl IntoElement {
    Switch { theme, checked }
}

#[derive(IntoElement)]
struct Switch {
    theme: Theme,
    checked: bool,
}

struct Slide {
    from: f32,
    target: f32,
    started: Instant,
}

impl Slide {
    fn value(&self, ms: f32) -> f32 {
        let t = (self.started.elapsed().as_secs_f32() * 1000. / ms).min(1.);
        self.from + (self.target - self.from) * (1. - (1. - t).powi(3))
    }
}

impl gpui::RenderOnce for Switch {
    fn render(self, window: &mut gpui::Window, _: &mut gpui::App) -> impl IntoElement {
        let theme = self.theme;
        let target = if self.checked { 1. } else { 0. };
        // The enclosing control supplies the stable row id. Start at rest on mount.
        let (position, tint) = window.with_global_id("switch-slide".into(), |id, window| {
            window.with_element_state(id, |state: Option<Slide>, window| {
                let mut state = state.unwrap_or(Slide {
                    from: target,
                    target,
                    started: Instant::now(),
                });
                if state.target != target {
                    state = Slide {
                        from: state.value(150.),
                        target,
                        started: Instant::now(),
                    };
                }
                if state.from != target && state.started.elapsed().as_millis() < 200 {
                    window.request_animation_frame();
                }
                ((state.value(150.), state.value(200.)), state)
            })
        });
        let mix = |a: u32, b: u32| {
            let mut color = 0u32;
            for shift in [0u32, 8, 16, 24] {
                let x = ((a >> shift) & 255) as f32;
                let y = ((b >> shift) & 255) as f32;
                color |= ((x + (y - x) * tint).round() as u32) << shift;
            }
            color
        };
        let off = if theme.background >> 24 < 128 {
            theme.muted_foreground
        } else {
            theme.background
        };
        div()
            .w(px(30.))
            .h(px(18.))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgba(mix(theme.input, theme.primary)))
            .flex()
            .items_center()
            .child(
                div()
                    .ml(px(2. + 12. * position))
                    .size(px(14.))
                    .rounded_full()
                    .bg(rgba(mix(off, theme.background))),
            )
    }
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
        .h(px(28.))
        .px(px(9.))
        .rounded(px(METRICS.radius_lg))
        .border_1()
        .border_color(rgba(theme.input))
        .bg(rgba(if theme.background >> 24 < 128 {
            alpha(theme.input, 0.32)
        } else {
            theme.background
        }))
        .hover(|s| s.border_color(rgba(theme.icon_muted)))
        .text_size(px(METRICS.text_sm))
        .text_color(rgba(theme.foreground))
        .child(div().min_w_0().truncate().child(label.to_owned()))
        .child(icon(Icon::ChevronDown, 14., theme.icon_muted))
}

/// components/ui/button.tsx, the `default` and `outline` variants at `size="sm"`.
pub(crate) fn button(theme: Theme, label: &str, primary: bool) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(28.))
        .px(px(9.))
        .rounded(px(METRICS.radius_lg))
        .border_1()
        .border_color(rgba(if primary { theme.primary } else { theme.input }))
        .bg(rgba(if primary {
            theme.primary
        } else {
            theme.background
        }))
        .hover(|s| {
            if primary {
                s.opacity(0.9)
            } else {
                s.bg(rgba(theme.accent))
            }
        })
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
                .max_w(px(672.))
                .line_height(px(18.))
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

pub(crate) struct Hint(pub &'static str);

impl gpui::Render for Hint {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = crate::app::theme::current(cx);
        div()
            .px_2()
            .py_1()
            .rounded(px(METRICS.radius_md))
            .bg(rgba(theme.foreground))
            .text_color(rgba(theme.background))
            .text_size(px(METRICS.text_xs))
            .shadow_sm()
            .child(self.0)
    }
}
