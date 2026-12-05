//! Small native find surface for the loaded transcript and optional older pages.
//! The caller owns search state, pagination, matching, and scrolling.

use gpui::{
    AnyElement, Context, Div, Entity, FocusHandle, KeyDownEvent, Stateful, Window, div, prelude::*,
    px, rgb, rgba,
};

use crate::{Preview, appearance, composer::Composer};

#[derive(Clone, Copy)]
pub(crate) enum HistoryState {
    Loaded,
    Available,
    Loading,
    Complete,
    Failed(&'static str),
}

impl HistoryState {
    const fn status(self) -> &'static str {
        match self {
            Self::Loaded | Self::Available | Self::Failed(_) => "Loaded messages",
            Self::Loading => "Loading older messages…",
            Self::Complete => "All test messages",
        }
    }

    const fn action(self) -> Option<&'static str> {
        match self {
            Self::Available => Some("Include older"),
            Self::Failed(_) => Some("Retry older"),
            Self::Loaded | Self::Loading | Self::Complete => None,
        }
    }

    const fn error(self) -> Option<&'static str> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    focus: &FocusHandle,
    window: &Window,
    cx: &Context<Preview>,
    action: impl Fn(&mut Preview, &mut Window, &mut Context<Preview>) + Copy + 'static,
) -> Stateful<Div> {
    let colors = appearance::current(cx);
    div()
        .id(id)
        .track_focus(focus)
        .tab_stop(enabled)
        .flex_shrink_0()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(if focus.is_focused(window) {
            rgb(colors.action)
        } else {
            rgba(0)
        })
        .text_color(rgb(if enabled {
            colors.foreground
        } else {
            colors.muted
        }))
        .text_xs()
        .child(label)
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|el| el.bg(rgb(colors.sidebar_active)))
                .on_click(cx.listener(move |view, _, window, cx| action(view, window, cx)))
                .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                    if !event.is_held
                        && event.keystroke.modifiers.number_of_modifiers() == 0
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        action(view, window, cx);
                        cx.stop_propagation();
                    }
                }))
        })
}

/// Controls are ordered previous, next, close, then include/retry older.
/// Keeping the handles in the backing view preserves keyboard focus.
pub(crate) fn bar(
    input: Entity<Composer>,
    label: String,
    has_matches: bool,
    history: HistoryState,
    controls: &[FocusHandle; 4],
    window: &Window,
    cx: &mut Context<Preview>,
) -> AnyElement {
    let colors = appearance::current(cx);
    let previous = button(
        "thread-find-previous",
        "Previous",
        has_matches,
        &controls[0],
        window,
        cx,
        |view, _, cx| view.step_thread_find(true, cx),
    );
    let next = button(
        "thread-find-next",
        "Next",
        has_matches,
        &controls[1],
        window,
        cx,
        |view, _, cx| view.step_thread_find(false, cx),
    );
    let close = button(
        "thread-find-close",
        "Close",
        true,
        &controls[2],
        window,
        cx,
        |view, window, cx| view.close_thread_find(window, cx),
    );
    let older = history.action().map(|label| {
        button(
            "thread-find-include-older",
            label,
            true,
            &controls[3],
            window,
            cx,
            |view, window, cx| {
                // Loading removes this control. Keep keyboard focus on a
                // stable element rather than leaving it on a hidden button.
                view.thread_find_input.read(cx).focus(window);
                view.expand_find_history(cx);
            },
        )
    });
    div()
        .id("thread-find-bar")
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgba(colors.border_rgba))
        .bg(rgb(colors.composer_surface))
        .text_color(rgb(colors.foreground))
        .child(
            div()
                .flex()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(div().flex().flex_1().min_w(px(96.)).child(input))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .gap_1()
                        .child(
                            div()
                                .id("thread-find-count")
                                .text_xs()
                                .text_color(rgb(if !has_matches && !label.is_empty() {
                                    colors.error
                                } else {
                                    colors.muted
                                }))
                                .child(label),
                        )
                        .child(previous)
                        .child(next)
                        .child(close),
                ),
        )
        .child(
            div()
                .flex()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id("thread-find-scope")
                        .text_xs()
                        .text_color(rgb(colors.muted))
                        .child(history.status()),
                )
                .children(older),
        )
        .children(history.error().map(|error| {
            div()
                .id("thread-find-history-error")
                .min_w_0()
                .text_xs()
                .text_color(rgb(colors.error))
                .child(error)
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::HistoryState;

    #[test]
    fn history_action_only_appears_for_available_or_failed_pages() {
        for state in [
            HistoryState::Loaded,
            HistoryState::Loading,
            HistoryState::Complete,
        ] {
            assert_eq!(state.action(), None);
            assert_eq!(state.error(), None);
        }
        assert_eq!(HistoryState::Available.action(), Some("Include older"));
        let failed = HistoryState::Failed("Older messages unavailable");
        assert_eq!(failed.action(), Some("Retry older"));
        assert_eq!(failed.error(), Some("Older messages unavailable"));
        assert_eq!(failed.status(), "Loaded messages");
        assert_eq!(HistoryState::Complete.status(), "All test messages");
    }
}
