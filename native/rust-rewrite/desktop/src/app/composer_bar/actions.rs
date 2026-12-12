//! Desktop-sized ComposerPrimaryActions. Animate the painted circle inside a
//! fixed hit target so hover does not move the neighbouring controls.
use super::*;
use gpui::{Animation, AnimationExt, AppContext};
use std::time::Duration;

pub(super) use crate::app::widgets::Hint;

impl ComposerBar {
    fn round_action(
        &self,
        id: &'static str,
        hint: &'static str,
        delivery: Option<Delivery>,
        enabled: bool,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let hovered = enabled && self.hovered_action == Some(id);
        let bg = match delivery {
            None => theme.error,
            Some(_) if !enabled => (theme.foreground & 0xffffff00) | 0x1f,
            Some(Delivery::Queue) => theme.secondary,
            _ => theme.primary,
        };
        let fg = match delivery {
            None => 0xffffffff,
            Some(_) if !enabled => theme.muted_foreground,
            Some(Delivery::Queue) => theme.secondary_foreground,
            _ => theme.primary_foreground,
        };
        let glyph = match delivery {
            None => div()
                .size(px(8.))
                .rounded(px(1.5))
                .bg(rgba(fg))
                .into_any_element(),
            Some(Delivery::Auto) => icon(Icon::ArrowUp, 16., fg).into_any_element(),
            Some(Delivery::Queue) => icon(Icon::ListPlus, 16., fg).into_any_element(),
            Some(Delivery::Steer) => icon(Icon::CornerUpRight, 16., fg).into_any_element(),
        };
        let circle = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(rgba(bg))
            .when(enabled, |b| b.shadow_xs())
            .child(glyph);
        let circle = if hovered {
            circle
                .with_animation(
                    ("composer-zoom", delivery.map_or(3, |d| d as usize)),
                    Animation::new(Duration::from_millis(150)),
                    |b, t| b.size(px(BAR.send_height * (1. + 0.05 * (1. - (1. - t).powi(3))))),
                )
                .into_any_element()
        } else {
            circle.size(px(BAR.send_height)).into_any_element()
        };
        div()
            .id(id)
            .size(px(BAR.send_height))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .items_center()
            .tooltip(move |_, cx| cx.new(|_| Hint(hint)).into())
            .when(enabled, |b| {
                b.cursor_pointer()
                    .active(|b| b.opacity(0.78))
                    .on_hover(cx.listener(move |bar, inside: &bool, _, cx| {
                        if *inside {
                            bar.hovered_action = Some(id);
                        } else if bar.hovered_action == Some(id) {
                            bar.hovered_action = None;
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |bar, _, _, cx| {
                        if let Some(delivery) = delivery {
                            if bar.editor.read(cx).can_send() {
                                cx.emit(SendClicked(delivery));
                            }
                        } else if let Some(id) = bar.store.read(cx).selected.clone() {
                            bar.store
                                .update(cx, |store, cx| {
                                    store.thread_action(ThreadAction::Stop, id, cx)
                                })
                                .detach();
                        }
                    }))
            })
            .child(circle)
            .into_any_element()
    }

    pub(super) fn primary_action(
        &self,
        running: bool,
        can_send: bool,
        theme: Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        if running && can_send {
            return div()
                .flex()
                .items_center()
                .gap_2()
                .child(self.round_action(
                    "composer-queue",
                    "Queue message",
                    Some(Delivery::Queue),
                    true,
                    theme,
                    cx,
                ))
                .child(self.round_action(
                    "composer-steer",
                    "Steer current turn",
                    Some(Delivery::Steer),
                    true,
                    theme,
                    cx,
                ))
                .into_any_element();
        }
        if running {
            self.round_action("composer-stop", "Interrupt", None, true, theme, cx)
        } else {
            self.round_action(
                "composer-primary",
                "Send message",
                Some(Delivery::Auto),
                can_send,
                theme,
                cx,
            )
        }
    }
}
