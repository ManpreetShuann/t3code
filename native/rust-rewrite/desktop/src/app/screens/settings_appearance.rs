//! Device-only Color scheme setting from `/_chat/settings/appearance`.
//!
//! This first slice applies the native light/dark palette to this window.
//! Native built-in palette selection is stored with the device settings.

use gpui::{
    AnyElement, Context, FocusHandle, SharedString, FontWeight, IntoElement, KeyDownEvent, Render, Window,
    WindowAppearance, div, prelude::*, px, rgba,
};

use crate::{
    app::{
        AppState, Screen,
        logic::appearance_interface::Row,
        theme::{self, DARK, LIGHT, METRICS, Theme},
        widgets,
    },
    appearance::{self, Appearance},
};

const MODES: [(Appearance, &str, &str); 3] = [
    (Appearance::System, "appearance-follow-system", "System"),
    (Appearance::Light, "appearance-use-light", "Light"),
    (Appearance::Dark, "appearance-use-dark", "Dark"),
];

pub(crate) struct View {
    focus: [FocusHandle; 3],
    problem: Option<String>,
}

impl Screen for View {
    const ID: &'static str = "settings-appearance";
    const TITLE: &'static str = "Appearance";

    fn open(_: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: std::array::from_fn(|_| cx.focus_handle()),
            problem: None,
        }
    }
}

impl View {
    fn choose(&mut self, mode: Appearance, window: &mut Window, cx: &mut Context<Self>) {
        appearance::select(cx, window, mode);
        theme::install(cx, Theme::of(mode, window.appearance()));
        window.refresh();
        cx.notify();
    }

    fn change(&mut self, patch: serde_json::Value, cx: &mut Context<Self>) {
        self.problem = crate::app::client_settings::update(cx, &patch).err();
        cx.notify();
    }

    /// Numbers step with the arrows, choices cycle on click, and Reset appears once a row differs.
    fn interface_row(&self, row: Row, saved: &serde_json::Value, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = row.id();
        let stepper = |name: &'static str, glyph: &'static str, forward: bool, cx: &mut Context<Self>| {
            let saved = saved.clone();
            div()
                .id(SharedString::from(format!("{id}-{name}")))
                .cursor_pointer()
                .px_2()
                .text_color(rgba(theme.muted_foreground))
                .child(glyph)
                .on_click(cx.listener(move |view, _, _, cx| view.change(row.step(&saved, forward), cx)))
        };
        let numeric = matches!(row, Row::Contrast | Row::GlassOpacity | Row::PanelAnimation);
        let control = div()
            .flex()
            .items_center()
            .gap_2()
            .when(!row.is_default(saved), |control| {
                control.child(
                    div()
                        .id(SharedString::from(format!("{id}-reset")))
                        .cursor_pointer()
                        .text_size(px(METRICS.text_xs))
                        .text_color(rgba(theme.muted_foreground))
                        .child("Reset")
                        .on_click(cx.listener(move |view, _, _, cx| view.change(row.reset(), cx))),
                )
            })
            .when(numeric, |control| control.child(stepper("less", "−", false, cx)))
            .child(
                div()
                    .id(SharedString::from(format!("{id}-value")))
                    .cursor_pointer()
                    .min_w(px(96.))
                    .text_size(px(METRICS.text_sm))
                    .child(row.label(saved))
                    .when(!numeric, |value| {
                        let saved = saved.clone();
                        value.on_click(cx.listener(move |view, _, _, cx| view.change(row.step(&saved, true), cx)))
                    }),
            )
            .when(numeric, |control| control.child(stepper("more", "+", true, cx)));
        widgets::settings_row(theme, row.title(), row.description(), control)
    }

    fn choose_palette(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.change(serde_json::json!({"nativeTheme":id}), cx);
        let mode = appearance::selected(cx);
        theme::install(cx, Theme::of(mode, window.appearance()));
        window.refresh();
    }

    fn library(&self, theme: Theme, selected: &str, cx: &mut Context<Self>) -> AnyElement {
        let cards = theme::BUILTINS.chunks(2).map(|pair| {
            div().flex().gap_2().children(pair.iter().map(|&(id, name, light, dark)| {
                let swatch = |palette: Theme| {
                    let gradient = gpui::linear_gradient(40.,
                        gpui::linear_color_stop(rgba(palette.background), 0.12),
                        gpui::linear_color_stop(rgba(palette.primary), 1.));
                    div().size(px(68.)).flex().items_center().justify_center()
                        .rounded_full().when(selected == id, |s| s.border_2().border_color(rgba(theme.ring)))
                        .child(div().size(px(56.)).rounded_full().bg(gradient)
                            .border_2().border_color(rgba(theme.background)))
                };
                div().id(id).flex().flex_col().flex_1().min_w_0().gap_3().p_3()
                    .h(px(126.)).bg(rgba(theme.muted)).rounded(px(12.)).border_1()
                    .border_color(rgba(theme.border)).cursor_pointer()
                    .tab_stop(true).hover(|s| s.bg(rgba(theme.accent)))
                    .focus(|s| s.border_color(rgba(theme.ring)))
                    .child(div().flex().gap_2().justify_center().child(swatch(light)).child(swatch(dark)))
                    .child(div().text_sm().child(name))
                    .on_click(cx.listener(move |view, _, window, cx| view.choose_palette(id, window, cx)))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        if activation_key(&event.keystroke.key, event.is_held, event.keystroke.modifiers.number_of_modifiers() != 0) {
                            view.choose_palette(id, window, cx);
                            cx.stop_propagation();
                        }
                    }))
            }).collect::<Vec<_>>())
        }).collect::<Vec<_>>();
        div().flex().flex_col().gap_2()
            .child(div().flex().h(px(28.)).items_center().px_4().font_weight(FontWeight::SEMIBOLD).child("Themes"))
            .children(cards).into_any_element()
    }

    fn tile(&self, i: usize, active: Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (mode, id, caption) = MODES[i];
        let focus = &self.focus[i];
        let click_focus = focus.clone();
        let selected = appearance::selected(cx) == mode;
        let focused = focus.is_focused(window);
        let (border, focus_outline) = tile_rings(active, selected, focused);

        div()
            .id(id)
            .track_focus(focus)
            .tab_stop(true)
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .rounded(px(12.))
            .border(if selected { px(2.) } else { px(1.) })
            .border_color(rgba(border))
            .p(px(8.))
            .bg(rgba(if selected { active.background } else { active.muted }))
            .hover(|style| style.bg(rgba(active.accent)))
            .cursor_pointer()
            .child(
                div()
                    .flex()
                    .w_full()
                    .h(px(138.))
                    .rounded(px(METRICS.radius_md))
                    .border_1()
                    .border_color(rgba(active.border))
                    .overflow_hidden()
                    .children(preview_palettes(mode).iter().copied().map(wireframe)),
            )
            .child(
                div()
                    .flex()
                    .justify_center()
                    .text_size(px(METRICS.text_xs))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(if selected {
                        active.foreground
                    } else {
                        active.muted_foreground
                    }))
                    .child(caption),
            )
            .when_some(focus_outline, |tile, color| {
                tile.child(
                    div()
                        .absolute()
                        .inset(px(5.))
                        .rounded(px(7.))
                        .border(px(2.))
                        .border_color(rgba(color))
                        .opacity(0.6),
                )
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&click_focus);
                view.choose(mode, window, cx);
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if activation_key(
                    &event.keystroke.key,
                    event.is_held,
                    event.keystroke.modifiers.number_of_modifiers() != 0,
                ) {
                    view.choose(mode, window, cx);
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }
}

// ThemeSettings.tsx uses ordinary pressed buttons: focus and selection
// are independent, so tabbing onto the active tile must show both rings.
fn tile_rings(theme: Theme, selected: bool, focused: bool) -> (u32, Option<u32>) {
    (
        if selected { theme.ring } else { theme.border },
        focused.then_some(theme.foreground),
    )
}

/// Visible fallback for the original pressed-button semantics. The selected
/// mode is not inferred from the ring or from the effective palette.
fn color_scheme_status(mode: Appearance, platform: WindowAppearance) -> &'static str {
    match mode {
        Appearance::Light => "Selected: Light",
        Appearance::Dark => "Selected: Dark",
        Appearance::System => match platform {
            WindowAppearance::Light | WindowAppearance::VibrantLight => {
                "Selected: System (currently Light)"
            }
            WindowAppearance::Dark | WindowAppearance::VibrantDark => {
                "Selected: System (currently Dark)"
            }
        },
    }
}

fn activation_key(key: &str, held: bool, modified: bool) -> bool {
    !held && !modified && matches!(key, "enter" | "space")
}

fn preview_palettes(mode: Appearance) -> &'static [Theme] {
    match mode {
        Appearance::System => &[LIGHT, DARK],
        Appearance::Light => &[LIGHT],
        Appearance::Dark => &[DARK],
    }
}

fn wireframe(theme: Theme) -> impl IntoElement {
    let line = |width, color| div().h(px(4.)).w(px(width)).rounded_full().bg(rgba(color));
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .bg(rgba(theme.background))
        .child(
            div()
                .flex()
                .flex_col()
                .w_1_3()
                .flex_shrink_0()
                .min_w_0()
                .overflow_hidden()
                .gap(px(8.))
                .p(px(7.))
                .border_r_1()
                .border_color(rgba(theme.sidebar_border))
                .bg(rgba(theme.sidebar))
                .children([
                    line(19., theme.sidebar_muted_foreground),
                    line(12., theme.sidebar_control_surface),
                    line(16., theme.sidebar_control_surface),
                ]),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap(px(10.))
                .p(px(8.))
                .child(line(26., theme.muted_foreground))
                .child(
                    div().flex().justify_end().child(
                        div()
                            .h(px(18.))
                            .w_2_3()
                            .rounded_md()
                            .bg(rgba(theme.message_surface)),
                    ),
                )
                .child(line(19., theme.muted_foreground))
                .child(div().flex_1())
                .child(
                    div()
                        .h(px(19.))
                        .w_full()
                        .rounded_md()
                        .border_1()
                        .border_color(rgba(theme.input))
                        .bg(rgba(theme.surface_raised)),
                ),
        )
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = theme::current(cx);

        let saved = crate::app::client_settings::current(cx).values().clone();
        let interface = widgets::settings_section(
            active,
            "Interface",
            Row::ALL.iter().map(|row| self.interface_row(*row, &saved, active, cx)).collect(),
        )
        .into_any_element();
        let group = div().flex().flex_col().gap(px(10.))
            .child(div().flex().items_center().px_4().h(px(28.))
                .text_size(px(METRICS.text_base)).font_weight(FontWeight::SEMIBOLD).child("Color scheme"))
            .child(div().flex().w_full().gap_3()
                .children((0..MODES.len()).map(|i| self.tile(i, active, window, cx))))
            .into_any_element();
        let palette = saved["nativeTheme"].as_str().unwrap_or("t3-code");
        let mut sections = vec![widgets::device_scope(active), group, self.library(active, palette, cx), interface];
        if let Some(problem) = &self.problem {
            sections.push(
                div()
                    .px_4()
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(active.error))
                    .child(problem.clone())
                    .into_any_element(),
            );
        }
        widgets::settings_page(active, sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_selected_mode_even_when_system_palette_matches() {
        for platform in [WindowAppearance::Light, WindowAppearance::VibrantLight] {
            assert_eq!(
                color_scheme_status(Appearance::System, platform),
                "Selected: System (currently Light)"
            );
            assert_eq!(
                color_scheme_status(Appearance::Dark, platform),
                "Selected: Dark"
            );
        }
        for platform in [WindowAppearance::Dark, WindowAppearance::VibrantDark] {
            assert_eq!(
                color_scheme_status(Appearance::System, platform),
                "Selected: System (currently Dark)"
            );
            assert_eq!(
                color_scheme_status(Appearance::Light, platform),
                "Selected: Light"
            );
        }
    }

    #[test]
    fn modes_follow_original_order_and_system_previews_both_halves() {
        assert!(crate::app::screen_ids().contains(&View::ID));
        assert_eq!(
            MODES.map(|(mode, _, _)| mode),
            [Appearance::System, Appearance::Light, Appearance::Dark,]
        );
        assert_eq!(preview_palettes(Appearance::System), &[LIGHT, DARK]);
        assert_eq!(preview_palettes(Appearance::Light), &[LIGHT]);
        assert_eq!(preview_palettes(Appearance::Dark), &[DARK]);
    }

    #[test]
    fn only_unmodified_initial_enter_and_space_activate() {
        assert!(activation_key("enter", false, false));
        assert!(activation_key("space", false, false));
        assert!(!activation_key("space", true, false));
        assert!(!activation_key("enter", false, true));
        assert!(!activation_key("tab", false, false));
    }

    #[test]
    fn focus_outline_preserves_the_active_tile_ring() {
        for theme in [LIGHT, DARK] {
            assert_eq!(tile_rings(theme, false, false), (theme.border, None));
            assert_eq!(tile_rings(theme, true, false), (theme.ring, None));
            assert_eq!(
                tile_rings(theme, false, true),
                (theme.border, Some(theme.foreground))
            );
            assert_eq!(
                tile_rings(theme, true, true),
                (theme.ring, Some(theme.foreground))
            );
        }
    }

    #[test]
    fn system_resolves_os_changes_without_overriding_explicit_modes() {
        assert_eq!(
            Theme::of(Appearance::System, WindowAppearance::Light),
            LIGHT
        );
        assert_eq!(Theme::of(Appearance::System, WindowAppearance::Dark), DARK);
        assert_eq!(Theme::of(Appearance::Dark, WindowAppearance::Light), DARK);
        assert_eq!(Theme::of(Appearance::Light, WindowAppearance::Dark), LIGHT);
    }
}
