//! Small native find surface for the already-loaded transcript. The caller
//! owns search state, matching, scrolling and focus restoration.

use gpui::{
    AnyElement, Context, Div, Entity, FocusHandle, KeyDownEvent, Stateful, Window, div, prelude::*,
    px, rgb, rgba,
};

use crate::{Preview, appearance, composer::Composer};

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

/// Controls are ordered previous, next and close. Keeping the handles in the
/// backing view preserves keyboard focus across query and count changes.
pub(crate) fn bar(
    input: Entity<Composer>,
    label: String,
    has_matches: bool,
    controls: &[FocusHandle; 3],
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
                .id("thread-find-scope")
                .text_xs()
                .text_color(rgb(colors.muted))
                .child("Loaded messages"),
        )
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
        .into_any_element()
}
