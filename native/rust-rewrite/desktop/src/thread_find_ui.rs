//! Small native find surface for the loaded transcript and optional older pages.
//! The caller owns search state, pagination, matching, and scrolling.

use gpui::{
    AnyElement, Context, Div, Entity, FocusHandle, KeyDownEvent, Stateful, Window, div, prelude::*,
    px, rgb, rgba,
};

use crate::{
    Preview, appearance,
    composer::{Composer, Submit},
};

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

    const fn loading(self) -> bool {
        matches!(self, Self::Loading)
    }

    const fn can_step(self, has_matches: bool) -> bool {
        has_matches && !self.loading()
    }

    const fn can_request_older(self, composing: bool) -> bool {
        !composing && self.action().is_some()
    }

    const fn blocks_query_step(self, input_focused: bool, composing: bool) -> bool {
        self.loading() && input_focused && !composing
    }

    const fn error(self) -> Option<&'static str> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }
}

fn find_step_key(key: &str, shift: bool, modifier_count: u8) -> bool {
    key == "enter" && (modifier_count == 0 || shift && modifier_count == 1)
}

fn step_if_settled(view: &mut Preview, backwards: bool, cx: &mut Context<Preview>) {
    if view
        .find_history_state()
        .can_step(view.thread_find.has_matches())
    {
        view.step_thread_find(backwards, cx);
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
    let counting = history.loading();
    let can_step = history.can_step(has_matches);
    let count_is_error = !counting && !has_matches && !label.is_empty();
    let label = if counting {
        "Searching…".into()
    } else {
        label
    };
    let previous = button(
        "thread-find-previous",
        "Previous",
        can_step,
        &controls[0],
        window,
        cx,
        |view, _, cx| step_if_settled(view, true, cx),
    );
    let next = button(
        "thread-find-next",
        "Next",
        can_step,
        &controls[1],
        window,
        cx,
        |view, _, cx| step_if_settled(view, false, cx),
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
                let input = view.thread_find_input.read(cx);
                if !view.thread_find_open
                    || !view
                        .find_history_state()
                        .can_request_older(input.is_composing())
                {
                    return;
                }
                // Loading removes this control. Keep keyboard focus on a
                // stable element rather than leaving it on a hidden button.
                input.focus(window);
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
        .capture_action(cx.listener(move |view, _: &Submit, window, cx| {
            let input = view.thread_find_input.read(cx);
            if view
                .find_history_state()
                .blocks_query_step(input.is_focused(window), input.is_composing())
            {
                // GPUI dispatches bound actions before raw key listeners.
                // Use live state: pending can change before the next paint.
                cx.stop_propagation();
            }
        }))
        .capture_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
            let input = view.thread_find_input.read(cx);
            let modifiers = event.keystroke.modifiers;
            if view
                .find_history_state()
                .blocks_query_step(input.is_focused(window), input.is_composing())
                && find_step_key(
                    event.keystroke.key.as_str(),
                    modifiers.shift,
                    modifiers.number_of_modifiers(),
                )
            {
                // Shift+Enter is handled as a raw key by the surrounding
                // chat; don't step while the older-page count is unsettled.
                cx.stop_propagation();
            }
        }))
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
                                .text_color(rgb(if count_is_error {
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
    use super::{HistoryState, find_step_key};

    #[test]
    fn unsettled_history_disables_match_steps_without_consuming_other_keys() {
        assert!(!HistoryState::Loading.can_step(true));
        assert!(!HistoryState::Loaded.can_step(false));
        assert!(HistoryState::Loaded.can_step(true));
        assert!(HistoryState::Available.can_step(true));
        assert!(HistoryState::Failed("Older messages unavailable").can_step(true));
        assert!(HistoryState::Complete.can_step(true));

        assert!(find_step_key("enter", false, 0));
        assert!(find_step_key("enter", true, 1));
        assert!(!find_step_key("enter", false, 1));
        assert!(!find_step_key("enter", true, 2));
        assert!(!find_step_key("escape", false, 0));
        assert!(!find_step_key("tab", false, 0));
    }

    #[test]
    fn live_loading_invalidates_a_rendered_action_and_only_blocks_focused_query_navigation() {
        let rendered = HistoryState::Available;
        assert!(rendered.can_request_older(false));
        assert!(!rendered.can_request_older(true));
        assert!(!rendered.blocks_query_step(true, false));

        let pending = HistoryState::Loading;
        assert!(!pending.can_request_older(false));
        assert!(!pending.can_step(true));
        assert!(pending.blocks_query_step(true, false));
        assert!(!pending.blocks_query_step(false, false));
        assert!(!pending.blocks_query_step(true, true));

        let failure = HistoryState::Failed("Older history unavailable");
        assert!(failure.can_request_older(false));
        assert!(!failure.blocks_query_step(true, false));
    }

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
