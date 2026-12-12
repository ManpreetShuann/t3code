//! Sample the two radial layers from packages/shared/src/themePreview.ts
//! in sRGB, then blur once and retain the images for the view's lifetime.
use super::*;
use image::{Frame, Rgba, RgbaImage};
use std::sync::Arc;

pub(super) type Swatches = Vec<[Arc<gpui::RenderImage>; 2]>;

fn render(canvas: u32, accent: u32, action: u32, night: bool) -> Arc<gpui::RenderImage> {
    let target = if night {
        0x09090bff_u32
    } else {
        0xffffffff_u32
    };
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let pixels = RgbaImage::from_fn(52, 52, |x, y| {
        let coord = |v: u32| {
            let pos = ((v as f32 + 0.5) / 52. - 0.5) / 1.1 + 0.5;
            if night { 1. - pos } else { pos }
        };
        let (x, y) = (coord(x), coord(y));
        let d = (x - 0.72).hypot(y - 0.22) / 0.72_f32.hypot(0.78);
        let middle = if night { 0.62 } else { 0.72 };
        let a = if d < 0.28 {
            mix(1., middle, d / 0.28)
        } else {
            middle * ((0.58 - d) / 0.30).max(0.)
        };
        let b = 0.45 * (1. - (x - 0.18).hypot(y - 0.82) / (0.55 * 0.82_f32.hypot(0.82))).max(0.);
        let channel = |shift: u32| {
            let read = |c: u32| ((c >> shift) & 255) as f32;
            mix(
                mix(mix(read(target), read(canvas), 0.8), read(action), b),
                read(accent),
                a,
            )
            .round() as u8
        };
        Rgba([channel(8), channel(16), channel(24), 255])
    });
    let mut bitmap = image::imageops::blur(&pixels, 3.);
    for (x, y, p) in bitmap.enumerate_pixels_mut() {
        let r = (x as f32 - 25.5).hypot(y as f32 - 25.5);
        p[3] = (255. * (26.5 - r).clamp(0., 1.)) as u8;
    }
    Arc::new(gpui::RenderImage::new(vec![Frame::new(bitmap)]))
}

pub(super) fn build() -> Swatches {
    theme::BUILTINS
        .iter()
        .enumerate()
        .map(|(i, &(_, _, light, dark))| {
            std::array::from_fn(|j| {
                let palette = [light, dark][j];
                let (canvas, accent) = if i == 0 {
                    [(0xfcfcfcff, 0xf4f4f5ff), (0x0a0a0aff, 0x1c1c1fff)][j]
                } else {
                    (palette.background, palette.primary)
                };
                render(canvas, accent, theme::PREVIEW_ACTIONS[i][j], j == 1)
            })
        })
        .collect()
}
