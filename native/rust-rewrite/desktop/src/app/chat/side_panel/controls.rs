//! Shared icon buttons for the right panel and its nested toolbars.
use super::*;
use gpui::{Animation, AnimationExt, Transformation, percentage};
use std::time::Duration;

struct Hint(String);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        div().bg(rgba(theme.popover)).text_color(rgba(theme.popover_foreground))
            .border_1().border_color(rgba(theme.border)).rounded(px(METRICS.radius_md))
            .shadow_md().px_2().py_1().text_size(px(METRICS.text_xs))
            .child(self.0.clone())
    }
}

pub(in crate::app::chat) fn tool(
    id: &'static str, label: &str, glyph: Icon, theme: Theme, selected: bool, spinning: bool,
) -> gpui::Stateful<gpui::Div> {
    let label = label.to_owned();
    let color = if selected { theme.foreground } else { theme.muted_foreground };
    let button = div().id(id).flex().flex_shrink_0().size(px(26.)).items_center().justify_center()
        .rounded(px(METRICS.radius_md)).cursor_pointer()
        .tooltip(move |_, cx| cx.new(|_| Hint(label.clone())).into());
    let button = if selected { button.bg(rgba(theme.accent)) } else { button };
    let glyph = icon(glyph, 14., color);
    let glyph = if spinning {
        glyph.with_animation(SharedString::from(format!("{id}-spin")),
            Animation::new(Duration::from_millis(900)).repeat(),
            |glyph, delta| glyph.with_transformation(Transformation::rotate(percentage(delta))))
            .into_any_element()
    } else {
        glyph.into_any_element()
    };
    button.hover(|s| s.bg(rgba(theme.accent))).active(|s| s.bg(rgba(theme.muted))).child(glyph)
}
