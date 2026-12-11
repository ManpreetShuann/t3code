//! The Appearance contrast setting applied to the design tokens.
//!
//! `applyAppearanceContrast` (appearanceContrast.ts) turns the setting into
//! `--appearance-contrast-base`, `-boost` and `-border-boost`, and index.css
//! wraps each token in a `--contrast-*` `color-mix()`. Text tokens mix toward
//! their surface in oklab and then toward black (light) or white (dark);
//! border and hover tokens mix with transparent in sRGB and then toward the
//! foreground. At 100 every token is unchanged.

use super::theme::Theme;

#[derive(Clone, Copy)]
struct Rgba(f64, f64, f64, f64);

fn unpack(color: u32) -> Rgba {
    let byte = |shift: u32| f64::from((color >> shift) & 0xff) / 255.0;
    Rgba(byte(24), byte(16), byte(8), byte(0))
}

fn pack(color: Rgba) -> u32 {
    let byte = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    (byte(color.0) << 24) | (byte(color.1) << 16) | (byte(color.2) << 8) | byte(color.3)
}

fn to_linear(channel: f64) -> f64 {
    if channel <= 0.04045 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(channel: f64) -> f64 {
    if channel <= 0.003_130_8 { channel * 12.92 } else { 1.055 * channel.powf(1.0 / 2.4) - 0.055 }
}

fn to_oklab(color: Rgba) -> [f64; 3] {
    let (r, g, b) = (to_linear(color.0), to_linear(color.1), to_linear(color.2));
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
    ]
}

fn from_oklab(lab: [f64; 3], alpha: f64) -> Rgba {
    let l = (lab[0] + 0.396_337_777_4 * lab[1] + 0.215_803_757_3 * lab[2]).powi(3);
    let m = (lab[0] - 0.105_561_345_8 * lab[1] - 0.063_854_172_8 * lab[2]).powi(3);
    let s = (lab[0] - 0.089_484_177_5 * lab[1] - 1.291_485_548 * lab[2]).powi(3);
    Rgba(
        to_srgb(4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s),
        to_srgb(-1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s),
        to_srgb(-0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s),
        alpha,
    )
}

/// `color-mix(in oklab, a share%, b)`.
fn mix_oklab(a: u32, b: u32, share: f64) -> u32 {
    if share >= 1.0 {
        return a;
    }
    let (first, second) = (unpack(a), unpack(b));
    let (x, y) = (to_oklab(first), to_oklab(second));
    let lab = [0, 1, 2].map(|index| x[index] * share + y[index] * (1.0 - share));
    pack(from_oklab(lab, first.3 * share + second.3 * (1.0 - share)))
}

/// `color-mix(in srgb, a share%, b)` with premultiplied alpha.
fn mix_srgb(a: u32, b: u32, share: f64) -> u32 {
    if share >= 1.0 {
        return a;
    }
    let (first, second) = (unpack(a), unpack(b));
    let alpha = first.3 * share + second.3 * (1.0 - share);
    if alpha <= 0.0 {
        return 0;
    }
    let channel = |x: f64, y: f64| (x * first.3 * share + y * second.3 * (1.0 - share)) / alpha;
    pack(Rgba(channel(first.0, second.0), channel(first.1, second.1), channel(first.2, second.2), alpha))
}

/// `a` at `base`, then `target` at `boost`, both in oklab over `surface`.
fn text(color: u32, surface: u32, target: u32, base: f64, boost: f64) -> u32 {
    mix_oklab(mix_oklab(color, surface, base), target, 1.0 - boost)
}

/// `a` at `base` over transparent, then `foreground` at `boost`, in sRGB.
fn line(color: u32, foreground: u32, base: f64, boost: f64) -> u32 {
    mix_srgb(mix_srgb(color, 0, base), foreground, 1.0 - boost)
}

impl Theme {
    fn is_dark(&self) -> bool {
        let channel = |shift: u32| to_linear(f64::from((self.background >> shift) & 0xff) / 255.0);
        0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8) < 0.18
    }

    /// The tokens at an Appearance contrast of 50 to 200 percent.
    pub(crate) fn with_contrast(self, contrast: i64) -> Self {
        if contrast == 100 {
            return self;
        }
        let base = (contrast.min(100) as f64) / 100.0;
        let boost = ((contrast - 100).max(0) as f64) / 100.0;
        let border_boost = boost / 4.0;
        let target = if self.is_dark() { 0xffff_ffff } else { 0x0000_00ff };
        let words = |color: u32, surface: u32| text(color, surface, target, base, boost);
        let lines = |color: u32, foreground: u32| line(color, foreground, base, border_boost);
        Theme {
            foreground: words(self.foreground, self.background),
            muted_foreground: words(self.muted_foreground, self.background),
            placeholder: words(self.placeholder, self.background),
            secondary_label: words(self.secondary_label, self.background),
            icon_muted: words(self.icon_muted, self.background),
            card_foreground: words(self.card_foreground, self.card),
            popover_foreground: words(self.popover_foreground, self.popover),
            accent_foreground: words(self.accent_foreground, self.accent),
            secondary_foreground: words(self.secondary_foreground, self.secondary),
            message_foreground: words(self.message_foreground, self.message_surface),
            sidebar_foreground: words(self.sidebar_foreground, self.sidebar),
            sidebar_muted_foreground: words(self.sidebar_muted_foreground, self.sidebar),
            ring: text(self.ring, self.background, target, base, border_boost),
            border: lines(self.border, self.foreground),
            input: lines(self.input, self.foreground),
            accent: lines(self.accent, self.foreground),
            sidebar_border: lines(self.sidebar_border, self.sidebar_foreground),
            sidebar_row_hover: lines(self.sidebar_row_hover, self.sidebar_foreground),
            sidebar_row_active: lines(self.sidebar_row_active, self.sidebar_foreground),
            sidebar_row_selected: lines(self.sidebar_row_selected, self.sidebar_foreground),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::theme::{DARK, LIGHT};

    #[test]
    fn the_default_contrast_changes_nothing() {
        assert_eq!(DARK.with_contrast(100), DARK);
        assert_eq!(LIGHT.with_contrast(100), LIGHT);
    }

    #[test]
    fn oklab_midpoint_of_white_and_black_is_the_known_grey() {
        assert_eq!(mix_oklab(0xffff_ffff, 0x0000_00ff, 0.5) >> 8, 0x63_6363);
    }

    #[test]
    fn lowering_contrast_pulls_text_toward_the_surface() {
        let dim = DARK.with_contrast(50);
        let channel = |color: u32| (color >> 24) & 0xff;
        assert!(channel(dim.foreground) < channel(DARK.foreground));
        assert!(channel(dim.foreground) > channel(DARK.background));
        assert_eq!(dim.background, DARK.background);
        assert!(dim.border & 0xff < DARK.border & 0xff || DARK.border & 0xff == 0xff);
    }

    #[test]
    fn full_boost_reaches_the_target_and_stays_opaque() {
        assert_eq!(LIGHT.with_contrast(200).foreground, 0x0000_00ff);
        assert_eq!(DARK.with_contrast(200).foreground, 0xffff_ffff);
        assert_eq!(DARK.with_contrast(200).muted_foreground, 0xffff_ffff);
        let stronger = DARK.with_contrast(200);
        assert!(stronger.border & 0xff >= DARK.border & 0xff);
    }
}
