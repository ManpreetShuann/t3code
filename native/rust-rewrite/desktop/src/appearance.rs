//! Standard launch-thread appearance from the pinned web renderer
//! (manpreets-code 02d727552763da9f5440b9c96271f8152dae2454). These are
//! semantic sRGB projections, not a theme engine or screenshot evidence.

use gpui::{
    App, FocusHandle, Global, IntoElement, KeyDownEvent, Window, div, prelude::*, rgb, rgba,
};

/// Opaque 0xRRGGBB unless a field name ends in `_rgba` (0xRRGGBBAA).
#[allow(dead_code)] // Some semantic roles are deliberately reserved for wiring subsequent controls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Palette {
    pub(crate) canvas: u32,
    pub(crate) foreground: u32,
    pub(crate) muted: u32,
    pub(crate) border_rgba: u32,
    pub(crate) sidebar: u32,
    pub(crate) sidebar_foreground: u32,
    pub(crate) sidebar_muted: u32,
    pub(crate) sidebar_active: u32,
    pub(crate) user_message: u32,
    pub(crate) composer_surface: u32,
    pub(crate) composer_outline_rgba: u32,
    pub(crate) action: u32,
    pub(crate) action_foreground: u32,
    pub(crate) selection_rgba: u32,
    pub(crate) error: u32,
    pub(crate) info: u32,
    pub(crate) positive: u32,
    pub(crate) warning: u32,
}

pub(crate) const DARK: Palette = Palette {
    // apps/web/src/index.css :root @variant dark and
    // apps/web/src/themePalette.ts getStandardPaintedThemeColors().
    canvas: 0x000000,
    foreground: 0xf5f5f5, // Tailwind neutral-100, also the shared semantic text color.
    muted: 0xa3a3a3,      // Tailwind neutral-400.
    border_rgba: 0xffffff14, // white at 8%, rounded to a byte.
    // apps/web/src/index.css [data-app-sidebar] @variant dark.
    sidebar: 0x000000,
    sidebar_foreground: 0xf1f3f7,
    sidebar_muted: 0xa3a3a3,
    // SidebarThreadRow's active-row bg-sidebar-row-active. Approximate its
    // 11% foreground mix over black without the CSS contrast control.
    sidebar_active: 0x1b1b1b,
    user_message: 0x1e1e1e, // getStandardPaintedThemeColors dark messageSurface.
    // ComposerSurface.tsx dark glass uses --surface-raised from index.css.
    // Approximate that base as opaque; browser blur and 80% opacity aren't represented.
    composer_surface: 0x111111, // sRGB mix: 97% neutral-950 (#0a0a0a), 3% white.
    composer_outline_rgba: 0xffffff0d, // ComposerSurface dark outline: 5% white.
    // index.css --message-action/--ring use --primary: oklch(0.571 0.21 264).
    // Rounded to sRGB bytes; also the shared T3_CODE_DARK_THEME_COLORS action/focus.
    action: 0x346bf1,
    action_foreground: 0xffffff,
    // Native text selection approximation using the same focus hue at 35%.
    // The browser uses its text selection painting, not this exact role.
    selection_rgba: 0x346bf159,
    // Preserve the existing native dark status and unified diff hues.
    error: 0xfca5a5,
    info: 0x93c5fd,
    positive: 0x86efac,
    warning: 0xfacc15,
};

const LIGHT: Palette = Palette {
    // apps/web/src/index.css :root and [data-app-sidebar]; zinc-25,
    // zinc-900, zinc-500, and zinc-200 rounded to sRGB.
    canvas: 0xfcfcfc,
    foreground: 0x18181b,
    muted: 0x71717b,
    border_rgba: 0xe4e4e7ff,
    sidebar: 0xfafafa,
    sidebar_foreground: 0x18181b,
    sidebar_muted: 0x71717b,
    sidebar_active: 0xffffff,
    user_message: 0xebebed, // themePalette.ts painted web override, not the shared mobile color.
    // ComposerSurface.tsx light glass uses --card and black at 8% outline.
    // As with dark, the blended glass/shadow is not represented here.
    composer_surface: 0xffffff,
    composer_outline_rgba: 0x00000014,
    // Rounded sRGB, shared standard light action/focus.
    action: 0x1b4ed8,
    action_foreground: 0xffffff,
    // Native approximation; keep selected text dark and legible on the canvas.
    selection_rgba: 0x1b4ed833,
    // index.css --{error,info,success,warning}-foreground (700 shades).
    error: 0xc10007,
    info: 0x1447e6,
    positive: 0x007a55,
    warning: 0xbb4d00,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, clap::ValueEnum)]
pub(crate) enum Appearance {
    #[default]
    Dark,
    Light,
}

impl Appearance {
    pub(crate) const fn palette(self) -> Palette {
        match self {
            Self::Dark => DARK,
            Self::Light => LIGHT,
        }
    }
}

struct ActiveAppearance(Appearance);
impl Global for ActiveAppearance {}

pub(crate) fn install(cx: &mut App, appearance: Appearance) {
    cx.set_global(ActiveAppearance(appearance));
}

fn selected(cx: &App) -> Appearance {
    cx.try_global::<ActiveAppearance>()
        .map_or(Appearance::default(), |active| active.0)
}

pub(crate) fn current(cx: &App) -> Palette {
    selected(cx).palette()
}

fn toggle(cx: &mut App, window: &mut Window) {
    let next = opposite(selected(cx));
    install(cx, next);
    // Some subviews, notably the composer and Files, are cached independently.
    window.refresh();
}

const fn opposite(mode: Appearance) -> Appearance {
    match mode {
        Appearance::Dark => Appearance::Light,
        Appearance::Light => Appearance::Dark,
    }
}

pub(crate) fn toggle_control(cx: &App, window: &Window, focus: &FocusHandle) -> impl IntoElement {
    let mode = selected(cx);
    let palette = mode.palette();
    div()
        .id("switch-native-appearance")
        .track_focus(focus)
        .tab_stop(true)
        .min_w_0()
        .px_2()
        .py_1()
        .text_xs()
        .rounded_md()
        .border_1()
        .border_color(if focus.is_focused(window) {
            rgb(palette.action)
        } else {
            rgba(0)
        })
        .text_color(rgb(palette.foreground))
        .bg(rgb(palette.composer_surface))
        .cursor_pointer()
        .child(match mode {
            Appearance::Dark => "Light theme",
            Appearance::Light => "Dark theme",
        })
        .on_click(|_, window, cx| toggle(cx, window))
        .on_key_down(|event: &KeyDownEvent, window, cx| {
            if !event.is_held
                && event.keystroke.modifiers.number_of_modifiers() == 0
                && matches!(event.keystroke.key.as_str(), "enter" | "space")
            {
                toggle(cx, window);
                cx.stop_propagation();
            }
        })
}

/// Logical pixels at the original default 16px root size (before display scaling).
#[allow(dead_code)] // Keep paired responsive values visible even on the initial fixed-width shell.
pub(crate) struct LaunchLayout {
    pub(crate) sidebar_default: f32,
    pub(crate) content_min: f32,
    pub(crate) topbar_height: f32,
    pub(crate) header_gutter: f32,
    pub(crate) header_gutter_wide: f32,
    pub(crate) sidebar_inset: f32,
    pub(crate) sidebar_row_inset: f32,
    pub(crate) lane_max: f32,
    pub(crate) lane_gutter: f32,
    pub(crate) lane_gutter_wide: f32,
    pub(crate) wide_breakpoint: f32,
    pub(crate) composer_radius: f32,
}

pub(crate) const LAYOUT: LaunchLayout = LaunchLayout {
    // apps/web/src/components/threadSidebarWidth.ts default width and main minimum.
    sidebar_default: 256.0,
    content_min: 640.0,
    // apps/web/src/index.css --workspace-topbar-height; ChatView.tsx [data-chat-header]
    // Electron branch px-3 sm:px-5 (no OS-native control inset here).
    topbar_height: 52.0,
    header_gutter: 12.0,
    header_gutter_wide: 20.0,
    // index.css --sidebar-content-inset and --sidebar-row-content-inset.
    sidebar_inset: 8.0,
    sidebar_row_inset: 10.0,
    // index.css --chat-content-max-width, .chat-composer-lane, and
    // [data-chat-canvas] .messages-timeline-scroll with zero dynamic lane insets.
    lane_max: 736.0,
    lane_gutter: 12.0,
    lane_gutter_wide: 48.0,
    wide_breakpoint: 640.0,
    composer_radius: 16.0, // ComposerSurface.tsx rounded-2xl, standard Tailwind radius.
};

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(rgb: u32) -> f64 {
        fn linear(byte: u32) -> f64 {
            let channel = f64::from(byte) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear((rgb >> 16) & 0xff)
            + 0.7152 * linear((rgb >> 8) & 0xff)
            + 0.0722 * linear(rgb & 0xff)
    }

    fn contrast(foreground: u32, surface: u32) -> f64 {
        let a = luminance(foreground);
        let b = luminance(surface);
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn standard_modes_keep_distinct_web_painted_tokens() {
        assert_eq!(Appearance::default(), Appearance::Dark);
        let dark = Appearance::Dark.palette();
        let light = Appearance::Light.palette();
        assert_eq!(dark.canvas, 0x000000);
        assert_eq!(dark.user_message, 0x1e1e1e);
        assert_eq!(dark.composer_outline_rgba, 0xffffff0d);
        assert_eq!(light.canvas, 0xfcfcfc);
        assert_eq!(light.user_message, 0xebebed);
        assert_eq!(light.composer_outline_rgba, 0x00000014);
        assert!(luminance(dark.foreground) > luminance(dark.canvas));
        assert!(luminance(light.foreground) < luminance(light.canvas));
    }

    #[test]
    fn foregrounds_and_statuses_keep_contrast_on_their_primary_surfaces() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let p = appearance.palette();
            for (text, surface) in [
                (p.foreground, p.canvas),
                (p.foreground, p.user_message),
                (p.foreground, p.composer_surface),
                (p.muted, p.canvas),
                (p.muted, p.composer_surface),
                (p.sidebar_foreground, p.sidebar),
                (p.sidebar_muted, p.sidebar),
                (p.sidebar_foreground, p.sidebar_active),
                (p.action_foreground, p.action),
                (p.error, p.canvas),
                (p.info, p.canvas),
                (p.positive, p.canvas),
                (p.warning, p.canvas),
            ] {
                assert!(
                    contrast(text, surface) >= 4.5,
                    "{appearance:?} foreground {text:#x} on {surface:#x}: {}",
                    contrast(text, surface)
                );
            }
        }
    }
}

#[cfg(test)]
#[test]
fn appearance_toggle_round_trips_without_persisting() {
    assert_eq!(opposite(Appearance::Dark), Appearance::Light);
    assert_eq!(opposite(opposite(Appearance::Light)), Appearance::Light);
}
