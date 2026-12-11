//! Small controls the transcript shares: the ghost button, a copy button that
//! says "Copied" for a moment, and a toggle that remembers its state.
//!
//! The original draws these with lucide icons (`CopyIcon`, `CheckIcon`,
//! `WrapTextIcon`); the desktop client has no icon assets, so they carry words.

use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, ElementId, Entity, FontWeight,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px, rgba,
};

use crate::app::theme::{METRICS, Theme};

use super::style::with_alpha;

const FLASH: Duration = Duration::from_millis(1500);

/// `true` for a moment after `trigger`, then back to `false`.
pub(crate) struct Flash(pub(crate) bool);

impl Flash {
    pub(crate) fn trigger(&mut self, cx: &mut Context<Self>) {
        self.0 = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            let _ = this.update(cx, |flash, cx| {
                flash.0 = false;
                cx.notify();
            });
        })
        .detach();
    }
}

/// `ghost-muted` `icon-xs`: a quiet control that lights up on hover.
pub(crate) fn ghost(id: impl Into<SharedString>, label: &str, theme: Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(ElementId::from(id.into()))
        .flex()
        .items_center()
        .justify_center()
        .h(px(24.))
        .px(px(6.))
        .rounded(px(METRICS.radius_md))
        .cursor_pointer()
        .text_size(px(METRICS.text_2xs))
        .text_color(rgba(with_alpha(theme.muted_foreground, 1.0)))
        .hover(move |style| {
            style
                .bg(rgba(with_alpha(theme.accent, 1.0)))
                .text_color(rgba(theme.foreground))
        })
        .child(label.to_owned())
}

/// Copies `text` to the clipboard and reads "Copied" for a moment.
pub(crate) fn copy_button(
    id: impl Into<SharedString>,
    text: String,
    theme: Theme,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let id: SharedString = id.into();
    let flash: Entity<Flash> = window.use_keyed_state(id.clone(), cx, |_, _| Flash(false));
    let copied = flash.read(cx).0;
    ghost(id, if copied { "Copied" } else { "Copy" }, theme)
        .when_copied(copied, theme)
        .on_click(move |_: &ClickEvent, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            flash.update(cx, |flash, cx| flash.trigger(cx));
        })
        .into_any_element()
}

trait WhenCopied {
    fn when_copied(self, copied: bool, theme: Theme) -> Self;
}

impl WhenCopied for gpui::Stateful<gpui::Div> {
    fn when_copied(self, copied: bool, theme: Theme) -> Self {
        if copied {
            self.text_color(rgba(theme.success)).font_weight(FontWeight::MEDIUM)
        } else {
            self
        }
    }
}

/// A boolean that survives re-renders, keyed by `id`.
pub(crate) fn flag(
    id: impl Into<SharedString>,
    initial: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Flag> {
    window.use_keyed_state(id.into(), cx, move |_, _| Flag(initial))
}

pub(crate) struct Flag(pub(crate) bool);

impl Flag {
    pub(crate) fn toggle(&mut self, cx: &mut Context<Self>) {
        self.0 = !self.0;
        cx.notify();
    }
}
