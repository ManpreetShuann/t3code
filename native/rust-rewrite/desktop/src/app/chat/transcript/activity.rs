//! The web renderer sweeps a 4.5rem focus mask over visible work labels
//! in 30 steps over 2.2 seconds. Keep the text in one shaped run, using
//! byte-aligned color highlights rather than moving the baseline.
use super::*;
use gpui::{Animation, AnimationExt, HighlightStyle, StyledText};

fn focus(distance: f32) -> f32 {
    let d = distance.abs();
    if d < 10.8 {
        1. - 0.45 * d / 10.8
    } else if d < 25.2 {
        0.55 - 0.43 * (d - 10.8) / 14.4
    } else {
        0.12 * (1. - (d - 25.2) / 10.8).max(0.)
    }
}

pub(super) fn label(key: String, label: String, animate: bool, theme: Theme) -> AnyElement {
    if !animate || label.is_empty() || std::env::var_os("T3_REDUCED_MOTION").is_some() {
        return div().truncate().child(label).into_any_element();
    }
    let text = SharedString::from(label);
    let glyphs: Vec<_> = text.char_indices().take(160)
        .map(|(offset, c)| offset..offset+c.len_utf8()).collect();
    div().truncate().with_animation(SharedString::from(format!("focus-{key}")),
        Animation::new(Duration::from_millis(2200)).repeat(),
        move |element, t| {
            let center = (t * 30.).floor() / 30. * (glyphs.len() as f32 * 7. + 144.) - 36.;
            let highlights = glyphs.iter().enumerate().filter_map(|(i, range)| {
                let alpha = focus(i as f32 * 7. + 3.5 - center);
                (alpha > 0.).then(|| (range.clone(), HighlightStyle {
                    color: Some(rgba(with_alpha(theme.foreground,alpha)).into()),
                    ..Default::default()
                }))
            });
            element.child(StyledText::new(text.clone()).with_highlights(highlights))
        }).into_any_element()
}

#[test]
fn focus_mask_matches_the_renderer_stops() {
    for (offset, opacity) in [(0.,1.),(10.8,0.55),(25.2,0.12),(36.,0.),(48.,0.)] {
        assert!((focus(offset)-opacity).abs() < 0.0001);
        assert_eq!(focus(offset),focus(-offset));
    }
}
