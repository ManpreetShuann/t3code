//! Measurements of the chat surfaces, from the original's stylesheet and
//! Tailwind classes, in logical pixels at the 16px root.
//!
//! `MARKDOWN` is pinned against `fixtures/markdown_css.json`, which
//! `tools/chat_css_tokens.mjs` reads out of `apps/web/src/index.css`. The
//! rest are Tailwind classes in the component named beside each value, which
//! have no stylesheet to extract from.

use gpui::{App, Global, SharedString};

use crate::app::theme::{self, MONO_STACK, SANS_STACK, Theme};

use super::markdown::Alert;

pub(crate) struct MarkdownMetrics {
    pub(crate) h1: f32,
    pub(crate) h2: f32,
    pub(crate) h3: f32,
    pub(crate) h4: f32,
    pub(crate) heading_margin_top: f32,
    pub(crate) heading_margin_bottom: f32,
    pub(crate) heading_line_height: f32,
    pub(crate) block_margin: f32,
    pub(crate) list_gutter: f32,
    pub(crate) list_item_gap: f32,
    pub(crate) inline_code_radius: f32,
    pub(crate) inline_code_size_em: f32,
    pub(crate) pre_radius: f32,
    pub(crate) pre_padding_y: f32,
    pub(crate) pre_padding_x: f32,
    pub(crate) quote_gutter: f32,
    pub(crate) table_font_size: f32,
    pub(crate) table_cell_padding_y: f32,
    pub(crate) table_cell_padding_x: f32,
    pub(crate) table_cell_max_width: f32,
}

/// index.css `.chat-markdown` and its headings, lists, quotes, code and tables.
pub(crate) const MARKDOWN: MarkdownMetrics = MarkdownMetrics {
    h1: 20.0,
    h2: 18.0,
    h3: 16.0,
    h4: 14.0,
    heading_margin_top: 20.0,
    heading_margin_bottom: 8.0,
    heading_line_height: 1.3,
    block_margin: 10.4,
    list_gutter: 20.0,
    list_item_gap: 4.0,
    inline_code_radius: 4.0,
    inline_code_size_em: 0.85,
    pre_radius: 8.0,
    pre_padding_y: 12.8,
    pre_padding_x: 14.4,
    quote_gutter: 12.8,
    table_font_size: 14.0,
    table_cell_padding_y: 7.2,
    table_cell_padding_x: 12.0,
    table_cell_max_width: 384.0,
};

/// ChatMarkdown.tsx root: `text-sm leading-relaxed`.
pub(crate) const PROSE_SIZE: f32 = 14.0;
pub(crate) const PROSE_LINE_HEIGHT: f32 = 1.625;
/// `text-foreground/[calc(90%+...)]` with the default contrast boost of 0.
pub(crate) const PROSE_FOREGROUND_ALPHA: f32 = 0.9;
/// `--font-size-code`, `DEFAULT_CODE_FONT_SIZE`.
pub(crate) const CODE_SIZE: f32 = 13.0;
/// MarkdownCodeBlockFrame `leading-snug`.
pub(crate) const CODE_LINE_HEIGHT: f32 = 1.375;
/// MarkdownCodeBlockFrame header `text-2xs`.
pub(crate) const CODE_HEADER_SIZE: f32 = 11.0;

/// A message row's lane: index.css `--chat-content-max-width` and the lane gutters.
pub(crate) const USER_BUBBLE_MAX_FRACTION: f32 = 0.8;
/// TimelineUserMessageRow bubble `rounded-2xl p-3`.
pub(crate) const USER_BUBBLE_RADIUS: f32 = 16.0;
pub(crate) const USER_BUBBLE_PADDING: f32 = 12.0;
/// A grouped bubble's joined corner, `rounded-tr-md` / `rounded-br-md`.
pub(crate) const USER_BUBBLE_JOINED_RADIUS: f32 = 6.0;
/// WorkLog `min-h-6` and the 24px icon box.
pub(crate) const WORK_ROW_HEIGHT: f32 = 24.0;
pub(crate) const WORK_ICON_BOX: f32 = 24.0;
pub(crate) const WORK_ICON_SIZE: f32 = 16.;
pub(crate) const WORK_ROW_GAP: f32 = 6.0;
/// WorkLogDetails `ms-7`: the detail lines up under the label.
pub(crate) const WORK_DETAIL_INDENT: f32 = 28.0;

/// `rgba(color)` with its alpha multiplied, for the original's `/NN` opacity suffixes.
pub(crate) fn with_alpha(color: u32, factor: f32) -> u32 {
    let alpha = f32::from((color & 0xff) as u8) * factor.clamp(0.0, 1.0);
    (color & 0xffff_ff00) | alpha.round() as u32
}

/// `color-mix(in srgb, over p%, under)` for two opaque-or-not colours: the
/// source-over blend the original's `bg-x/NN` surfaces produce on `under`.
pub(crate) fn blend(over: u32, under: u32) -> u32 {
    let channel = |shift: u32, alpha: f32| {
        let top = f32::from(((over >> shift) & 0xff) as u8);
        let bottom = f32::from(((under >> shift) & 0xff) as u8);
        (top * alpha + bottom * (1.0 - alpha)).round() as u32
    };
    let alpha = f32::from((over & 0xff) as u8) / 255.0;
    (channel(24, alpha) << 24) | (channel(16, alpha) << 16) | (channel(8, alpha) << 8) | 0xff
}

/// Whether the active theme is the dark one: the surface it paints on is dark.
pub(crate) fn is_dark(theme: &Theme) -> bool {
    let channel = |shift: u32| f32::from(((theme.background >> shift) & 0xff) as u8) / 255.0;
    0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8) < 0.5
}

/// ChatMarkdown.tsx `GITHUB_ALERT_PRESENTATIONS`, as Tailwind 500/70 borders and
/// 600 (light) / 400 (dark) titles. `Insight` is the theme's info colour.
pub(crate) struct AlertColors {
    pub(crate) border: u32,
    pub(crate) title_light: u32,
    pub(crate) title_dark: u32,
}

pub(crate) fn alert_colors(alert: Alert) -> AlertColors {
    let colors = |border: u32, light: u32, dark: u32| AlertColors {
        border: with_alpha(border, 0.7),
        title_light: light,
        title_dark: dark,
    };
    match alert {
        Alert::Note => colors(0x3b82f6ff, 0x2563ebff, 0x60a5faff),
        Alert::Tip => colors(0x10b981ff, 0x059669ff, 0x34d399ff),
        Alert::Important => colors(0xa855f7ff, 0x9333eaff, 0xc084fcff),
        Alert::Warning => colors(0xf59e0bff, 0xd97706ff, 0xf59e0bff),
        Alert::Caution => colors(0xef4444ff, 0xdc2626ff, 0xf87171ff),
    }
}

/// `@pierre/diffs` row colours: the surface mixed 88% (light) or 80% (dark)
/// with the addition or deletion base, which are `--success` and
/// `--destructive`. The original mixes in Lab; this mixes in sRGB.
pub(crate) struct DiffColors {
    pub(crate) surface: u32,
    pub(crate) add_background: u32,
    pub(crate) delete_background: u32,
    pub(crate) add_text: u32,
    pub(crate) delete_text: u32,
}

pub(crate) fn diff_colors(theme: &Theme, dark: bool) -> DiffColors {
    let surface = blend(theme.code_background, theme.background);
    let weight = if dark { 0.20 } else { 0.12 };
    DiffColors {
        surface,
        add_background: blend(with_alpha(theme.success, weight), surface),
        delete_background: blend(with_alpha(theme.error, weight), surface),
        add_text: theme.success,
        delete_text: theme.error,
    }
}

/// The two families the chat paints with, resolved once against the fonts installed.
#[derive(Clone)]
pub(crate) struct ChatFonts {
    pub(crate) sans: Option<SharedString>,
    pub(crate) mono: SharedString,
    /// `--font-size-code` at the saved Code font size.
    pub(crate) code_size: f32,
}

struct FontsGlobal(ChatFonts);

impl Global for FontsGlobal {}

pub(crate) fn fonts(cx: &mut App) -> ChatFonts {
    let code_size = crate::app::logic::appearance_interface::Row::FontSizeCode
        .value(crate::app::client_settings::current(cx).values())
        .as_f64()
        .map_or(CODE_SIZE, |size| size as f32);
    if let Some(found) = cx.try_global::<FontsGlobal>() {
        return ChatFonts { code_size, ..found.0.clone() };
    }
    let fonts = ChatFonts {
        sans: theme::family(cx, SANS_STACK),
        mono: theme::family(cx, MONO_STACK).unwrap_or_else(|| "monospace".into()),
        code_size,
    };
    cx.set_global(FontsGlobal(fonts.clone()));
    fonts
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn the_markdown_metrics_are_the_stylesheets() {
        let css: Value = serde_json::from_str(include_str!("fixtures/markdown_css.json"))
            .expect("the fixture is JSON");
        let number = |key: &str| css[key].as_f64().unwrap_or_else(|| panic!("{key}")) as f32;
        let pair = |key: &str, index: usize| {
            css[key][index].as_f64().unwrap_or_else(|| panic!("{key}")) as f32
        };
        assert_eq!(MARKDOWN.h1, number("h1"));
        assert_eq!(MARKDOWN.h2, number("h2"));
        assert_eq!(MARKDOWN.h3, number("h3"));
        assert_eq!(MARKDOWN.h4, number("h4"));
        assert_eq!(MARKDOWN.heading_margin_top, pair("heading_margin", 0));
        assert_eq!(MARKDOWN.heading_margin_bottom, pair("heading_margin", 2));
        assert_eq!(MARKDOWN.heading_line_height, number("heading_line_height"));
        assert_eq!(MARKDOWN.block_margin, number("block_margin"));
        assert_eq!(MARKDOWN.list_gutter, number("list_gutter"));
        assert_eq!(MARKDOWN.list_item_gap, number("list_item_gap"));
        assert_eq!(MARKDOWN.inline_code_radius, number("inline_code_radius"));
        assert_eq!(MARKDOWN.inline_code_size_em, number("inline_code_size_em"));
        assert_eq!(MARKDOWN.pre_radius, number("pre_radius"));
        assert_eq!(MARKDOWN.pre_padding_y, pair("pre_padding", 0));
        assert_eq!(MARKDOWN.pre_padding_x, pair("pre_padding", 1));
        assert_eq!(MARKDOWN.quote_gutter, number("quote_gutter"));
        assert_eq!(MARKDOWN.table_font_size, number("table_font_size"));
        assert_eq!(MARKDOWN.table_cell_padding_y, pair("table_cell_padding", 0));
        assert_eq!(MARKDOWN.table_cell_padding_x, pair("table_cell_padding", 1));
        assert_eq!(MARKDOWN.table_cell_max_width, number("table_cell_max_width"));
        assert_eq!(css["heading_weight"], 600);
        assert_eq!(css["strong_weight"], 700);
    }

    #[test]
    fn the_theme_is_dark_by_the_luminance_of_its_background() {
        assert!(is_dark(&theme::DARK));
        assert!(!is_dark(&theme::LIGHT));
    }

    #[test]
    fn alerts_use_tailwinds_500_border_at_70_and_600_400_titles() {
        let note = alert_colors(Alert::Note);
        assert_eq!(note.border, 0x3b82f6b3);
        assert_eq!((note.title_light, note.title_dark), (0x2563ebff, 0x60a5faff));
        assert_eq!(alert_colors(Alert::Warning).title_dark, 0xf59e0bff);
    }

    #[test]
    fn diff_rows_mix_the_surface_with_the_base_at_the_originals_weights() {
        let dark = diff_colors(&theme::DARK, true);
        let light = diff_colors(&theme::LIGHT, false);
        let distance = |color: u32, base: u32| {
            [24u32, 16, 8]
                .iter()
                .map(|shift| (((color >> shift) & 0xff) as i32 - ((base >> shift) & 0xff) as i32).abs())
                .sum::<i32>()
        };
        for (colors, theme) in [(&dark, &theme::DARK), (&light, &theme::LIGHT)] {
            assert!(distance(colors.add_background, colors.surface) > 0);
            assert!(distance(colors.add_background, theme.success) < distance(colors.surface, theme.success));
            assert!(distance(colors.delete_background, theme.error) < distance(colors.surface, theme.error));
        }
        assert_eq!(dark.add_background & 0xff, 0xff);
    }

    #[test]
    fn alpha_scaling_and_blending_follow_the_css_opacity_suffix() {
        assert_eq!(with_alpha(0xe4e4e7ff, 0.7), 0xe4e4e7b3);
        assert_eq!(with_alpha(0xffffff1c, 0.32), 0xffffff09);
        assert_eq!(blend(0xffffff80, 0x000000ff), 0x808080ff);
        assert_eq!(blend(0x11223344, 0x11223344 | 0xff), 0x112233ff);
    }
}
