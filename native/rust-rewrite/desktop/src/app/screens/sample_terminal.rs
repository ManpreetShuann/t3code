//! Inert, bundled terminal playback. This screen cannot open a terminal.
use crate::{
    app::{
        AppState, Screen,
        theme::{self, Theme},
    },
    terminal_fixture_output,
};
use gpui::{
    Context, FocusHandle, FontWeight, IntoElement, KeyDownEvent, Pixels, Render, ScrollHandle,
    Window, div, point, prelude::*, px, rgba,
};
use std::time::Duration;

const ROW_HEIGHT: f32 = 19.;
const REPLAY_STEP: Duration = Duration::from_millis(220);
fn keyboard_offset(
    key: &str,
    current: Pixels,
    maximum: Pixels,
    viewport: Pixels,
) -> Option<Pixels> {
    let next = match key {
        "up" => current + px(ROW_HEIGHT),
        "down" => current - px(ROW_HEIGHT),
        "pageup" => current + viewport,
        "pagedown" => current - viewport,
        "home" => px(0.),
        "end" => -maximum,
        _ => return None,
    };
    Some(next.max(-maximum).min(px(0.)))
}
fn foreground(theme: Theme, index: Option<u8>) -> u32 {
    match index {
        Some(1 | 9) => theme.error_foreground,
        Some(2 | 10) => theme.success_foreground,
        Some(3 | 11) => theme.warning_foreground,
        Some(4 | 6 | 12 | 14) => theme.info_foreground,
        Some(5 | 13) => theme.accent_foreground,
        Some(0 | 8) => theme.muted_foreground,
        _ => theme.foreground,
    }
}

pub(crate) struct View {
    replay_focus: FocusHandle,
    output_focus: FocusHandle,
    scroll: ScrollHandle,
    rows_shown: usize,
    replaying: bool,
}
impl View {
    fn replay(&mut self, cx: &mut Context<Self>) {
        let total = terminal_fixture_output::rows().len();
        if total == 0 || self.replaying {
            return;
        }
        self.rows_shown = 0;
        self.replaying = true;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
        let background = cx.background_executor().clone();
        cx.spawn(async move |view, cx| {
            for visible in 1..=total {
                background.timer(REPLAY_STEP).await;
                if view
                    .update(cx, |view, cx| {
                        view.rows_shown = visible;
                        view.replaying = visible != total;
                        view.scroll.scroll_to_bottom();
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }
}
impl Screen for View {
    const ID: &'static str = "sample-terminal";
    const TITLE: &'static str = "Terminal";
    fn open(_: &AppState, _: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            replay_focus: cx.focus_handle(),
            output_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            rows_shown: terminal_fixture_output::rows().len(),
            replaying: false,
        }
    }
}
impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let replay_focus = self.replay_focus.clone();
        let output_focus = self.output_focus.clone();
        let rows = terminal_fixture_output::rows();
        let replay = div()
            .id("bundled-terminal-replay")
            .track_focus(&self.replay_focus)
            .tab_stop(true)
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgba(if self.replay_focus.is_focused(window) {
                theme.ring
            } else {
                theme.border
            }))
            .text_size(px(12.))
            .child(if self.replaying {
                "Replaying output…"
            } else {
                "Replay sample"
            })
            .when(!self.replaying && !rows.is_empty(), |control| {
                control
                    .cursor_pointer()
                    .hover(|control| control.bg(rgba(theme.accent)))
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                window.focus(&replay_focus);
                view.replay(cx);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && matches!(event.keystroke.key.as_str(), "space" | "enter")
                {
                    view.replay(cx);
                    cx.stop_propagation();
                }
            }));
        let output = div()
            .id("bundled-terminal-output")
            .track_focus(&self.output_focus)
            .tab_stop(true)
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .overflow_x_scroll()
            .flex_1()
            .min_h_0()
            .p_3()
            .border_1()
            .border_color(rgba(if self.output_focus.is_focused(window) {
                theme.ring
            } else {
                theme.border
            }))
            .font_family("monospace")
            .text_size(px(13.))
            .line_height(px(ROW_HEIGHT))
            .on_click(cx.listener(move |_, _, window, _| {
                window.focus(&output_focus);
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers.number_of_modifiers() != 0 {
                    return;
                }
                let current = view.scroll.offset();
                if let Some(y) = keyboard_offset(
                    &event.keystroke.key,
                    current.y,
                    view.scroll.max_offset().height,
                    view.scroll.bounds().size.height,
                ) {
                    view.scroll.set_offset(point(current.x, y));
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .children(rows.iter().take(self.rows_shown).map(|line| {
                div()
                    .h(px(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .whitespace_nowrap()
                    .children(line.iter().map(|span| {
                        div()
                            .flex_none()
                            .text_color(rgba(foreground(theme, span.foreground)))
                            .when(span.bold, |piece| piece.font_weight(FontWeight::BOLD))
                            .child(span.text.clone())
                    }))
            }));
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2()
                    .bg(rgba(theme.surface_raised))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgba(theme.muted))
                            .text_size(px(12.))
                            .child("Terminal"),
                    )
                    .child(replay),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(rgba(theme.muted_foreground))
                    .child("Bundled output only. No shell or keyboard input."),
            )
            .child(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keyboard_scroll_uses_exact_bounds_and_no_text_commands() {
        let max = px(80.);
        let viewport = px(40.);
        assert_eq!(
            keyboard_offset("down", px(0.), max, viewport),
            Some(px(-19.))
        );
        assert_eq!(
            keyboard_offset("pagedown", px(-55.), max, viewport),
            Some(px(-80.))
        );
        assert_eq!(keyboard_offset("up", px(-5.), max, viewport), Some(px(0.)));
        assert_eq!(
            keyboard_offset("home", px(-70.), max, viewport),
            Some(px(0.))
        );
        assert_eq!(
            keyboard_offset("end", px(0.), max, viewport),
            Some(px(-80.))
        );
        assert_eq!(keyboard_offset("enter", px(0.), max, viewport), None);
        assert_eq!(keyboard_offset("a", px(0.), max, viewport), None);
    }
}
