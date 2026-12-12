//! The original web app's design tokens, as sRGB values GPUI can paint.
//!
//! Screens name a token, never a colour. Each field is one CSS custom property
//! from apps/web/src/index.css: `background` is `--background`,
//! `sidebar_row_hover` is `--sidebar-row-hover`, and so on. Light is `:root`,
//! dark is its `@variant dark` block, and the `sidebar_*` fields come from
//! `[data-app-sidebar]`, which the real sidebar paints with. The original's
//! `--contrast-*` wrappers are the identity at the default contrast settings.
//!
//! The values are generated, not typed by hand: `tools/theme_tokens.py --rust`
//! resolves the oklch palette entries and the `color-mix()` expressions and
//! prints the two tables below, ready to paste. Re-run it after changing
//! index.css, and `tools/theme_tokens.py --check` to find out whether you have
//! to: it fails when either table here has drifted from the stylesheet.
//!
//! Every field is 0xRRGGBBAA, so a screen writes `rgba(theme.foreground)`.

pub(crate) mod user;
use gpui::{App, Global, SharedString, WindowAppearance};

use crate::appearance::Appearance;

#[allow(dead_code)] // The whole token set ships at once; screens arrive one by one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Theme {
    pub(crate) background: u32,
    pub(crate) foreground: u32,
    pub(crate) card: u32,
    pub(crate) card_foreground: u32,
    pub(crate) popover: u32,
    pub(crate) popover_foreground: u32,
    pub(crate) surface_raised: u32,
    pub(crate) primary: u32,
    pub(crate) primary_foreground: u32,
    pub(crate) secondary: u32,
    pub(crate) secondary_foreground: u32,
    pub(crate) muted: u32,
    pub(crate) muted_foreground: u32,
    pub(crate) secondary_label: u32,
    pub(crate) placeholder: u32,
    pub(crate) icon_muted: u32,
    pub(crate) accent: u32,
    pub(crate) accent_foreground: u32,
    pub(crate) border: u32,
    pub(crate) input: u32,
    pub(crate) ring: u32,
    pub(crate) error: u32,
    pub(crate) error_foreground: u32,
    pub(crate) error_surface: u32,
    pub(crate) success: u32,
    pub(crate) success_foreground: u32,
    pub(crate) warning: u32,
    pub(crate) warning_foreground: u32,
    pub(crate) warning_surface: u32,
    pub(crate) info: u32,
    pub(crate) info_foreground: u32,
    pub(crate) message_surface: u32,
    pub(crate) message_foreground: u32,
    pub(crate) code_background: u32,
    pub(crate) code_foreground: u32,
    pub(crate) sidebar: u32,
    pub(crate) sidebar_foreground: u32,
    pub(crate) sidebar_muted_foreground: u32,
    pub(crate) sidebar_control_surface: u32,
    pub(crate) sidebar_row_hover: u32,
    pub(crate) sidebar_row_active: u32,
    pub(crate) sidebar_row_selected: u32,
    pub(crate) sidebar_border: u32,
    pub(crate) sidebar_icon: u32,
}

pub(crate) const DARK: Theme = Theme {
    background: 0x000000ff,
    foreground: 0xf5f5f5ff,
    card: 0x111111ff,
    card_foreground: 0xf5f5f5ff,
    popover: 0x111111ff,
    popover_foreground: 0xf5f5f5ff,
    surface_raised: 0x111111ff,
    primary: 0x346bf1ff,
    primary_foreground: 0xffffffff,
    secondary: 0xffffff08,
    secondary_foreground: 0xf5f5f5ff,
    muted: 0xffffff08,
    muted_foreground: 0xa1a1a1ff,
    secondary_label: 0x8f8f8fff,
    placeholder: 0xa1a1a1ff,
    icon_muted: 0xa1a1a1ff,
    accent: 0xffffff0a,
    accent_foreground: 0xf5f5f5ff,
    border: 0xffffff14,
    input: 0xffffff1c,
    ring: 0x346bf1ff,
    error: 0xfb414aff,
    error_foreground: 0xff6467ff,
    error_surface: 0xfb414a29,
    success: 0x00bc7dff,
    success_foreground: 0x00d492ff,
    warning: 0xfe9a00ff,
    warning_foreground: 0xffb900ff,
    warning_surface: 0xfe9a0029,
    info: 0x2b7fffff,
    info_foreground: 0x51a2ffff,
    message_surface: 0x1e1e1eff,
    message_foreground: 0xf5f5f5ff,
    code_background: 0x101010ff,
    code_foreground: 0xf5f5f5ff,
    sidebar: 0x000000ff,
    sidebar_foreground: 0xf1f3f7ff,
    sidebar_muted_foreground: 0xa3a3a3ff,
    sidebar_control_surface: 0x0a0a0aff,
    sidebar_row_hover: 0xf1f3f714,
    sidebar_row_active: 0xf1f3f71c,
    sidebar_row_selected: 0xf1f3f712,
    sidebar_border: 0xffffff14,
    sidebar_icon: 0x8b8b8bff,
};

pub(crate) const LIGHT: Theme = Theme {
    background: 0xfcfcfcff,
    foreground: 0x18181bff,
    card: 0xffffffff,
    card_foreground: 0x18181bff,
    popover: 0xffffffff,
    popover_foreground: 0x18181bff,
    surface_raised: 0xffffff33,
    primary: 0x1b4ed8ff,
    primary_foreground: 0xffffffff,
    secondary: 0xfafafaff,
    secondary_foreground: 0x27272aff,
    muted: 0xfafafaff,
    muted_foreground: 0x71717bff,
    secondary_label: 0x71717bff,
    placeholder: 0x71717bff,
    icon_muted: 0x71717bff,
    accent: 0xf4f4f5ff,
    accent_foreground: 0x18181bff,
    border: 0xe4e4e7ff,
    input: 0xd4d4d8ff,
    ring: 0x1b4ed8ff,
    error: 0xfb2c36ff,
    error_foreground: 0xc10007ff,
    error_surface: 0xfb2c3614,
    success: 0x00bc7dff,
    success_foreground: 0x007a55ff,
    warning: 0xfe9a00ff,
    warning_foreground: 0xbb4d00ff,
    warning_surface: 0xfe9a0014,
    info: 0x2b7fffff,
    info_foreground: 0x1447e6ff,
    message_surface: 0xebebedff,
    message_foreground: 0x18181bff,
    code_background: 0xffffffff,
    code_foreground: 0x18181bff,
    sidebar: 0xfafafaff,
    sidebar_foreground: 0x18181bff,
    sidebar_muted_foreground: 0x71717bff,
    sidebar_control_surface: 0xf4f4f5ff,
    sidebar_row_hover: 0xfcfcfcff,
    sidebar_row_active: 0xffffffff,
    sidebar_row_selected: 0xffffffff,
    sidebar_border: 0xe4e4e7ff,
    sidebar_icon: 0x86858eff,
};

/// Type scale and radii from apps/web/src/index.css and Tailwind's defaults,
/// in logical pixels at the original's 16px root size. Layout distances live in
/// `appearance::LAYOUT`, which the original's own measurements already cover.
#[allow(dead_code)] // As with the tokens: the whole scale ships before every screen uses it.
pub(crate) struct Metrics {
    pub(crate) text_2xs: f32,
    pub(crate) text_xs: f32,
    pub(crate) text_sm: f32,
    pub(crate) text_base: f32,
    pub(crate) text_lg: f32,
    pub(crate) radius_sm: f32,
    pub(crate) radius_md: f32,
    pub(crate) radius_lg: f32,
    pub(crate) radius_xl: f32,
    pub(crate) radius_2xl: f32,
}

pub(crate) const METRICS: Metrics = Metrics {
    // index.css @theme inline --text-2xs, then Tailwind's own text sizes.
    text_2xs: 11.0,
    text_xs: 12.0,
    text_sm: 14.0,
    text_base: 16.0,
    text_lg: 18.0,
    // index.css --radius: 0.5rem, and the --radius-* steps derived from it.
    radius_sm: 4.0,
    radius_md: 6.0,
    radius_lg: 8.0,
    radius_xl: 12.0,
    radius_2xl: 16.0,
};

/// apps/web/src/appearanceFonts.ts DEFAULT_SANS_FONT_STACK, in its order, with
/// the Linux names the stack's `system-ui` and `sans-serif` resolve to. A
/// browser walks the stack and takes the first family it has; GPUI names one
/// family, so `family` walks it against the fonts this machine carries.
pub(crate) const SANS_STACK: &[&str] = &[
    "Inter Variable",
    "Inter",
    "Segoe UI",
    "SF Pro Text",
    "Helvetica Neue",
    "Noto Sans",
    "DejaVu Sans",
];

/// DEFAULT_CODE_FONT_STACK. Its comment warns that `ui-monospace` maps to a
/// proportional font on some engines, so these are concrete names too.
#[allow(dead_code)] // Ships with the sans stack; the first screen showing code uses it.
pub(crate) const MONO_STACK: &[&str] = &[
    "SF Mono",
    "SFMono-Regular",
    "Menlo",
    "Consolas",
    "Liberation Mono",
    "DejaVu Sans Mono",
];

/// The first family of `stack` this machine carries, or None to leave GPUI's
/// own default in place. Call it when the window opens, not inside a render:
/// it reads the whole font list.
pub(crate) fn family(cx: &App, stack: &[&str]) -> Option<SharedString> {
    // GPUI also advertises fallback names (including Segoe UI on Linux).
    // A missing family silently resolves to the regular fallback even for bold.
    let fonts = cx.text_system();
    let installed = fonts.all_font_names();
    stack
        .iter()
        .copied()
        .find(|wanted| {
            if !installed.iter().any(|have| have == wanted) {
                return false;
            }
            let id = fonts.resolve_font(&gpui::font((*wanted).to_owned()));
            fonts.get_font_for_id(id).is_some_and(|font| font.family.as_ref() == *wanted)
        })
        .map(|found| SharedString::from(found.to_owned()))
}

impl Theme {
    pub(crate) const fn of(appearance: Appearance, window: WindowAppearance) -> Self {
        match appearance {
            Appearance::Dark => DARK,
            Appearance::Light => LIGHT,
            Appearance::System => match window {
                WindowAppearance::Light | WindowAppearance::VibrantLight => LIGHT,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => DARK,
            },
        }
    }
}

#[derive(Clone, Copy)]
struct ActiveTheme(Theme);

include!("theme_data.rs");

pub(crate) fn resolve(base: Theme, id: &str) -> Theme {
    BUILTINS.iter().find(|entry| entry.0 == id)
        .map_or(base, |entry| if base == LIGHT { entry.2 } else { entry.3 })
}

pub(crate) fn palette_id(saved: &serde_json::Value, dark: bool) -> &str {
    let key = if dark { "nativeDarkTheme" } else { "nativeLightTheme" };
    saved[key].as_str().or_else(|| saved["nativeTheme"].as_str())
        .filter(|id| BUILTINS.iter().any(|entry| entry.0 == *id) || user::lookup(saved,id,dark).is_some()).unwrap_or("t3-code")
}

#[test]
fn appearance_halves_override_a_previously_paired_theme() {
    let saved = serde_json::json!({"nativeTheme":"ocean", "nativeDarkTheme":"iris"});
    assert_eq!(palette_id(&saved, false), "ocean");
    assert_eq!(palette_id(&saved, true), "iris");
}

pub(crate) fn custom(cx: &App) -> Option<Theme> {
    let theme = cx.try_global::<ActiveTheme>()?.0;
    (theme != LIGHT && theme != DARK).then_some(theme)
}

#[test]
fn builtins_resolve_both_modes_and_ignore_unknown_ids() {
    assert_eq!(BUILTINS.len(), 6);
    for &(id, _, light, dark) in BUILTINS {
        assert_eq!(resolve(LIGHT, id), light);
        assert_eq!(resolve(DARK, id), dark);
        assert_ne!(light, dark);
    }
    assert_eq!(resolve(DARK, "missing"), DARK);
}

impl Global for ActiveTheme {}

/// Install the theme every screen in this window reads.
pub(crate) fn install(cx: &mut App, theme: Theme) {
    let saved = super::client_settings::current(cx);
    let id = palette_id(saved.values(), theme == DARK);
    cx.set_global(ActiveTheme(user::lookup(saved.values(), id, theme == DARK).unwrap_or_else(|| resolve(theme, id))));
}

/// The tokens for this window. Call it once per render and keep the value.
pub(crate) fn current(cx: &App) -> Theme {
    cx.try_global::<ActiveTheme>().map_or(DARK, |active| active.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: u32) -> f64 {
        fn linear(byte: u32) -> f64 {
            let channel = f64::from(byte) / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear((color >> 24) & 0xff)
            + 0.7152 * linear((color >> 16) & 0xff)
            + 0.0722 * linear((color >> 8) & 0xff)
    }

    fn contrast(foreground: u32, surface: u32) -> f64 {
        let (text, back) = (luminance(foreground), luminance(surface));
        (text.max(back) + 0.05) / (text.min(back) + 0.05)
    }

    #[test]
    fn the_tokens_match_the_originals_resolved_css_values() {
        // Spot checks against apps/web/src/index.css, so a regenerated table
        // that drifts from the original fails here rather than on a screenshot.
        assert_eq!(DARK.background, 0x000000ff); // --background: #000
        assert_eq!(DARK.border, 0xffffff14); // --alpha(white / 8%)
        assert_eq!(DARK.message_surface, 0x1e1e1eff); // 92% neutral-950, 8% white
        assert_eq!(LIGHT.background, 0xfcfcfcff); // --color-zinc-25
        assert_eq!(LIGHT.foreground, 0x18181bff); // --color-zinc-900
        assert_eq!(LIGHT.border, 0xe4e4e7ff); // --color-zinc-200
        assert_eq!(LIGHT.message_surface, 0xebebedff); // 55% zinc-200, 45% zinc-100
    }

    #[test]
    fn text_tokens_stay_readable_on_the_surfaces_they_sit_on() {
        for theme in [DARK, LIGHT] {
            for (text, surface) in [
                (theme.foreground, theme.background),
                (theme.muted_foreground, theme.background),
                (theme.card_foreground, theme.card),
                (theme.sidebar_foreground, theme.sidebar),
                (theme.sidebar_muted_foreground, theme.sidebar),
                (theme.primary_foreground, theme.primary),
                (theme.message_foreground, theme.message_surface),
                (theme.error_foreground, theme.background),
                (theme.success_foreground, theme.background),
                (theme.warning_foreground, theme.background),
                (theme.info_foreground, theme.background),
            ] {
                assert!(
                    contrast(text, surface) >= 4.5,
                    "{text:#010x} on {surface:#010x} is only {:.2}:1",
                    contrast(text, surface)
                );
            }
        }
    }

    #[test]
    fn the_system_theme_follows_the_window_and_the_others_never_do() {
        for (window, expected) in [
            (WindowAppearance::Light, LIGHT),
            (WindowAppearance::VibrantLight, LIGHT),
            (WindowAppearance::Dark, DARK),
            (WindowAppearance::VibrantDark, DARK),
        ] {
            assert_eq!(Theme::of(Appearance::System, window), expected);
            assert_eq!(Theme::of(Appearance::Dark, window), DARK);
            assert_eq!(Theme::of(Appearance::Light, window), LIGHT);
        }
    }
}
