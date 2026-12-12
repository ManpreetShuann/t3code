//! Device-only Color scheme setting from `/_chat/settings/appearance`.
//!
//! This first slice applies the native light/dark palette to this window.
//! Native built-in palette selection is stored with the device settings.

mod editor;
mod swatch;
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
    swatches: swatch::Swatches,
    editor: Option<editor::Editor>,
    problem: Option<String>,
}

impl Screen for View {
    const ID: &'static str = "settings-appearance";
    const TITLE: &'static str = "Appearance";

    fn open(_: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            focus: std::array::from_fn(|_| cx.focus_handle()),
            swatches: swatch::build(),
            editor: None,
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

    fn choose_palette(&mut self, half: Option<bool>, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let patch = match half {
            Some(true) => serde_json::json!({"nativeDarkTheme":id}),
            Some(false) => serde_json::json!({"nativeLightTheme":id}),
            None => serde_json::json!({"nativeLightTheme":id, "nativeDarkTheme":id}),
        };
        self.change(patch, cx);
        let mode = appearance::selected(cx);
        theme::install(cx, Theme::of(mode, window.appearance()));
        window.refresh();
    }

    fn library(&self, theme: Theme, selected: [&str; 2], cx: &mut Context<Self>) -> AnyElement {
        let controls = self.theme_controls(theme, cx);
        let cards = theme::BUILTINS.chunks(2).map(|pair| {
            div().flex().gap_2().children(pair.iter().map(|&(id, name, light, dark)| {
                let index = theme::BUILTINS.iter().position(|entry| entry.0 == id).unwrap();
                let swatch = |night: bool| {
                    let image = self.swatches[index][night as usize].clone();
                    div().id((id, night as usize)).size(px(68.)).flex().items_center().justify_center()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.choose_palette(Some(night), id, window, cx);
                            cx.stop_propagation();
                        }))
                        .rounded_full().when(selected[night as usize] == id, |s| s.border_2().border_color(rgba(theme.ring)))
                        .child(div().size(px(56.)).rounded_full().bg(rgba(theme.background))
                            .flex().items_center().justify_center()
                            .child(gpui::img(image).size(px(52.))))
                        .relative().when(selected[night as usize] == id, |s| s.child(
                            div().absolute().bottom(px(2.)).right(px(2.)).size(px(17.)).rounded_full()
                            .bg(rgba(theme.background)).text_xs().flex().items_center().justify_center()
                            .shadow_sm().child(if night { "☾" } else { "☼" })))
                };
                div().id(id).flex().flex_col().flex_1().min_w_0().gap(px(9.)).p_3()
                    .h(px(126.)).bg(rgba(widgets::alpha(theme.card, 0.6))).rounded(px(12.)).border_1()
                    .border_color(rgba(widgets::alpha(theme.border,0.6))).cursor_pointer()
                    .tab_stop(true).hover(|s| s.bg(rgba(theme.accent)))
                    .focus(|s| s.border_color(rgba(theme.ring)))
                    .child(div().flex().gap(px(10.)).justify_center().child(swatch(false)).child(swatch(true)))
                    .child(div().flex().items_center().justify_between().text_sm().child(name)
                        .child(div().id(SharedString::from(format!("duplicate-{id}"))).cursor_pointer()
                            .tooltip(|_,cx|cx.new(|_|widgets::Hint("Duplicate theme")).into())
                            .child(crate::app::icons::icon(crate::app::icons::Icon::Copy,16.,theme.icon_muted))
                            .on_click(cx.listener(move |view,_,window,cx|{
                                let night=Theme::of(appearance::selected(cx),window.appearance())==DARK;
                                view.start_editor(if night{dark}else{light}, &format!("{name} copy"),window,cx);
                                cx.stop_propagation();
                            }))))
                    .on_click(cx.listener(move |view, _, window, cx| view.choose_palette(None, id, window, cx)))
                    .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                        if activation_key(&event.keystroke.key, event.is_held, event.keystroke.modifiers.number_of_modifiers() != 0) {
                            view.choose_palette(None, id, window, cx);
                            cx.stop_propagation();
                        }
                    }))
            }).collect::<Vec<_>>())
        }).collect::<Vec<_>>();
        div().flex().flex_col().gap_2()
            .child(controls)
            .children(cards).into_any_element()
    }

    fn tile(&self, i: usize, active: Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (mode, id, caption) = MODES[i];
        let saved = crate::app::client_settings::current(cx);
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
            .p(px(if selected { 7. } else { 8. }))
            .bg(rgba(if selected { widgets::alpha(active.accent, 0.3) } else { widgets::alpha(active.card, 0.6) }))
            .hover(|style| style.bg(rgba(active.accent)))
            .cursor_pointer()
            .child(
                div()
                    .flex()
                    .w_full()
                    .h(px(140.))
                    .rounded(px(METRICS.radius_md))
                    .border_1()
                    .border_color(rgba(active.border))
                    .overflow_hidden()
                    .children(preview_palettes(mode).iter().map(|&base| {
                        let id = theme::palette_id(saved.values(), base == DARK);
                        let palette = theme::user::lookup(saved.values(),id,base == DARK).unwrap_or_else(||theme::resolve(base,id));
                        wireframe(palette, mode == Appearance::System, base == DARK)
                    })),
            )
            .child(
                div()
                    .flex()
                    .justify_center()
                    .line_height(px(16.))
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

fn wireframe(palette: Theme, split: bool, night: bool) -> impl IntoElement {
    use gpui::relative;
    let (canvas, sidebar, surface, accent, message, action) = if palette == LIGHT {
        (0xfcfcfcff, 0xfafafaff, 0xffffffff, 0xf4f4f5ff, 0xe4e4e7ff, 0x4f46e5ff)
    } else if palette == DARK {
        (0x0a0a0aff, 0x0f0f10ff, 0x121212ff, 0x27272aff, 0x27272aff, 0x8b9cffff)
    } else {
        (palette.background, palette.sidebar, palette.card, palette.accent, palette.message_surface, palette.primary)
    };
    let line = 0x7f7f7f40;
    let rect = |x, y, w, h, color| div().absolute().left(relative(x)).top(relative(y))
        .w(relative(w)).h(relative(h)).rounded_md().bg(rgba(color));
    let pane = div().absolute().top_0().h_full().w(relative(if split { 2. } else { 1. }))
        .when(split && night, |pane| pane.right_0())
        .bg(rgba(canvas))
        .child(rect(0., 0., 0.22, 1., sidebar).rounded_none().border_r_1().border_color(rgba(line)))
        .child(rect(0.03, 0.08, 0.16, 0.08, surface).border_1().border_color(rgba(line)))
        .child(rect(0.03, 0.22, 0.16, 0.07, accent))
        .child(rect(0.03, 0.32, 0.16, 0.07, message).opacity(0.7))
        .child(rect(0.03, 0.42, 0.16, 0.07, message).opacity(0.5))
        .child(rect(0.48, 0.11, 0.24, 0.09, message))
        .child(rect(0.27, 0.28, 0.34, 0.05, line))
        .child(rect(0.27, 0.38, 0.26, 0.05, line))
        .child(rect(0.26, 0.77, 0.68, 0.15, surface).border_1().border_color(rgba(line))
            .child(rect(0.03, 0.37, 0.32, 0.26, line).opacity(0.7))
            .child(div().absolute().right_1().top_1().size(px(12.)).rounded_full().bg(rgba(action))))
        .child(rect(0.75, 0.08, 0.2, 0.46, surface).rounded_lg().border_1().border_color(rgba(line))
            .shadow_sm().children([0x34d399ff, action, 0xfbbf24ff].into_iter().enumerate().map(|(i, color)| {
                div().absolute().left(relative(0.11)).top(relative(0.1 + i as f32 * 0.3))
                    .w(relative(0.78)).h(relative(0.20)).flex().items_center().gap_1()
                    .child(div().size(px(3.)).rounded_full().bg(rgba(color)).opacity(0.55))
                    .child(div().h(px(4.)).w(relative(0.52)).rounded_sm().bg(rgba(line)))
            })));
    div().relative().flex_1().h_full().overflow_hidden().child(pane)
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
        let group = div().flex().flex_col().gap_3()
            .child(div().flex().items_center().px_4().h(px(28.))
                .text_size(px(METRICS.text_base)).font_weight(FontWeight::BOLD).child("Color scheme"))
            .child(div().flex().w_full().gap_3()
                .children((0..MODES.len()).map(|i| self.tile(i, active, window, cx))))
            .into_any_element();
        let palette = [theme::palette_id(&saved, false), theme::palette_id(&saved, true)];
        let sections = vec![widgets::device_scope(active), group, self.library(active, palette, cx), interface];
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
