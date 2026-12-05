//! An independent, launch-approved Files surface. It has no project/chat
//! identifiers, session cookies, composer references, or write operations.

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, Window, div, prelude::*, px, rgb,
    rgba,
};

use crate::{
    appearance::{self, Palette},
    files_panel::{CloseRequested, Panel, PreviewRequested},
    thread::LocalWorkspace,
};

pub(super) struct Dismiss;
#[derive(Default)]
struct ReadEpoch {
    generation: u64,
    open: bool,
}

impl ReadEpoch {
    fn opened(&mut self) -> u64 {
        self.open = true;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn closed(&mut self) {
        self.open = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn matches(&self, generation: u64) -> bool {
        self.open && self.generation == generation
    }
}

pub(super) struct View {
    client: LocalWorkspace,
    panel: Entity<Panel>,
    read: ReadEpoch,
    reload_focus: FocusHandle,
    close_focus: FocusHandle,
}

impl EventEmitter<Dismiss> for View {}

impl View {
    pub(super) fn new(client: LocalWorkspace, window: &Window, cx: &mut Context<Self>) -> Self {
        let panel = cx.new(Panel::new_local);
        cx.subscribe_in(
            &panel,
            window,
            |_: &mut Self, _, _: &CloseRequested, _, cx| cx.emit(Dismiss),
        )
        .detach();
        cx.subscribe_in(
            &panel,
            window,
            |view: &mut Self, _, request: &PreviewRequested, _, cx| view.preview(request, cx),
        )
        .detach();
        Self {
            client,
            panel,
            read: ReadEpoch::default(),
            reload_focus: cx.focus_handle(),
            close_focus: cx.focus_handle(),
        }
    }

    pub(super) fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.read.opened();
        self.panel.update(cx, |panel, cx| panel.set_loading(cx));
        self.panel.read(cx).focus(window);
        self.load_manifest(generation, false, cx);
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.read.open {
            return;
        }
        let generation = self.read.opened();
        self.panel.update(cx, |panel, cx| panel.begin_refresh(cx));
        self.reload_focus.focus(window);
        self.load_manifest(generation, true, cx);
    }

    fn load_manifest(&self, generation: u64, refresh: bool, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.workspace_entries() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.read.matches(generation) {
                    view.panel.update(cx, |panel, cx| {
                        if refresh {
                            panel.finish_refresh(result, cx);
                        } else {
                            panel.set_result(result, cx);
                        }
                    });
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.read.closed();
        self.panel.update(cx, |panel, cx| panel.set_loading(cx));
        cx.notify();
    }

    fn preview(&mut self, request: &PreviewRequested, cx: &mut Context<Self>) {
        if !self.read.open {
            return;
        }
        let generation = self.read.generation;
        let request_id = request.request_id;
        let path = request.path.clone();
        let client = self.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.workspace_preview(&path) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.read.matches(generation) {
                    view.panel.update(cx, |panel, cx| {
                        panel.set_preview_result(request_id, result, cx)
                    });
                }
            });
        })
        .detach();
    }

    fn control(
        &self,
        label: &'static str,
        reload: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focus = if reload {
            &self.reload_focus
        } else {
            &self.close_focus
        };
        div()
            .id(label)
            .track_focus(focus)
            .tab_stop(true)
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if focus.is_focused(window) {
                rgb(palette.action)
            } else {
                rgba(0)
            })
            .bg(rgb(palette.composer_surface))
            .cursor_pointer()
            .text_sm()
            .child(label)
            .on_click(cx.listener(move |view, _, window, cx| {
                if reload {
                    view.reload(window, cx);
                } else {
                    cx.emit(Dismiss);
                }
            }))
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    if reload {
                        view.reload(window, cx);
                    } else {
                        cx.emit(Dismiss);
                    }
                    cx.stop_propagation();
                }
            }))
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        div()
            .id("native-launch-approved-files")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                // The panel owns Escape throughout search/tree focus, including
                // the IME case where it deliberately declines to handle Escape.
                if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && event.keystroke.key == "escape"
                    && (view.reload_focus.is_focused(window) || view.close_focus.is_focused(window))
                {
                    cx.emit(Dismiss);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .p_3()
                    .border_b_1()
                    .border_color(rgba(palette.border_rgba))
                    .flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child("Launch-approved Files")
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child("Read-only. Not linked to a project or chat."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.control("Reload files", true, palette, window, cx))
                            .child(self.control("Back to projects", false, palette, window, cx)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .max_w(px(940.))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(self.panel.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::ReadEpoch;

    #[test]
    fn approval_files_reads_are_only_current_in_the_active_surface() {
        let mut read = ReadEpoch::default();
        assert!(!read.matches(0));
        let open = read.opened();
        assert!(read.matches(open));
        let reload = read.opened();
        assert!(!read.matches(open));
        assert!(read.matches(reload));
        read.closed();
        assert!(!read.matches(reload));
        let reopened = read.opened();
        assert!(!read.matches(reload));
        assert!(read.matches(reopened));
    }
}
