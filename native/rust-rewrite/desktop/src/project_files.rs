//! An independent, launch-approved Files surface. It has no project/chat
//! identifiers, session cookies, composer references, or write operations.
//! Comparison uses the same separate launch capability, never chat or the
//! project index inventory. Only an explicit selected-file action starts it.

use gpui::{
    Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, Window, div, prelude::*, px, rgb,
    rgba,
};

use crate::{
    appearance::{self, Palette},
    files_panel::{CloseRequested, CompareRequested, Panel, PreviewRequested, files_find_chord},
    thread::LocalWorkspace,
};

pub(super) struct Dismiss;
#[derive(Default)]
struct ReadEpoch {
    generation: u64,
    open: bool,
    preview: Option<SelectedPreview>,
    comparison: Option<ActiveComparison>,
}

struct SelectedPreview {
    request_id: u64,
    path: String,
    loaded: bool,
}

struct ActiveComparison {
    request_id: u64,
    in_flight: bool,
}

impl ReadEpoch {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.preview = None;
        self.comparison = None;
    }

    fn opened(&mut self) -> u64 {
        self.open = true;
        self.invalidate();
        self.generation
    }

    fn closed(&mut self) {
        self.open = false;
        self.invalidate();
    }

    fn matches(&self, generation: u64) -> bool {
        self.open && self.generation == generation
    }

    fn begin_preview(&mut self, request: &PreviewRequested) -> Option<u64> {
        if !self.open {
            return None;
        }
        self.preview = Some(SelectedPreview {
            request_id: request.request_id,
            path: request.path.clone(),
            loaded: false,
        });
        self.comparison = None;
        Some(self.generation)
    }

    fn finish_preview(
        &mut self,
        generation: u64,
        request_id: u64,
        returned_path: Option<&str>,
    ) -> bool {
        if !self.matches(generation) {
            return false;
        }
        let Some(preview) = self
            .preview
            .as_mut()
            .filter(|preview| preview.request_id == request_id)
        else {
            return false;
        };
        preview.loaded = returned_path == Some(preview.path.as_str());
        true
    }

    fn has_ready_preview(&self, request: &CompareRequested) -> bool {
        self.preview.as_ref().is_some_and(|preview| {
            preview.loaded
                && preview.request_id == request.preview_request_id
                && preview.path == request.path
        })
    }

    fn begin_comparison(&mut self, enabled: bool, request: &CompareRequested) -> Option<u64> {
        if !enabled
            || !self.open
            || !self.has_ready_preview(request)
            || self.comparison.as_ref().is_some_and(|attempt| {
                attempt.in_flight || attempt.request_id == request.request_id
            })
        {
            return None;
        }
        self.comparison = Some(ActiveComparison {
            request_id: request.request_id,
            in_flight: true,
        });
        Some(self.generation)
    }

    fn finish_comparison(&mut self, generation: u64, request: &CompareRequested) -> bool {
        if !self.matches(generation) || !self.has_ready_preview(request) {
            return false;
        }
        let Some(attempt) = self
            .comparison
            .as_mut()
            .filter(|attempt| attempt.in_flight && attempt.request_id == request.request_id)
        else {
            return false;
        };
        attempt.in_flight = false;
        true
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
        if client.git_compare_enabled() {
            panel.update(cx, |panel, cx| panel.enable_git_compare(cx));
        }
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
        cx.subscribe_in(
            &panel,
            window,
            |view: &mut Self, _, request: &CompareRequested, _, cx| view.compare(request, cx),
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

    pub(super) fn open(&mut self, search: bool, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.read.opened();
        self.panel.update(cx, |panel, cx| panel.set_loading(cx));
        self.panel.read(cx).focus(window);
        let search_focus_from = if search { window.focused(cx) } else { None };
        self.load_manifest(generation, false, search_focus_from, window, cx);
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.read.open {
            return;
        }
        let generation = self.read.opened();
        self.panel.update(cx, |panel, cx| panel.begin_refresh(cx));
        self.reload_focus.focus(window);
        self.load_manifest(generation, true, None, window, cx);
    }

    fn load_manifest(
        &self,
        generation: u64,
        refresh: bool,
        search_focus_from: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.workspace_entries() });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.read.matches(generation) {
                    view.panel.update(cx, |panel, cx| {
                        if refresh {
                            panel.finish_refresh(result, cx);
                        } else {
                            panel.set_result(result, cx);
                        }
                    });
                    if search_focus_from
                        .as_ref()
                        .is_some_and(|focus| focus.is_focused(window))
                    {
                        view.panel.update(cx, |panel, cx| {
                            panel.focus_search(window, cx);
                        });
                    }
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
        let Some(generation) = self.read.begin_preview(request) else {
            return;
        };
        let request_id = request.request_id;
        let path = request.path.clone();
        let client = self.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.workspace_preview(&path) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                let returned_path = result
                    .as_ref()
                    .ok()
                    .filter(|preview| preview.diff.is_none())
                    .map(|preview| preview.path.as_str());
                if view
                    .read
                    .finish_preview(generation, request_id, returned_path)
                {
                    view.panel.update(cx, |panel, cx| {
                        panel.set_preview_result(request_id, result, cx)
                    });
                }
            });
        })
        .detach();
    }

    fn compare(&mut self, request: &CompareRequested, cx: &mut Context<Self>) {
        // The panel owns click/key admission. Its selection can change
        // between emitting an event and this subscription dispatch.
        if !self.panel.read(cx).is_current_compare(request) {
            return;
        }
        let Some(generation) = self
            .read
            .begin_comparison(self.client.git_compare_enabled(), request)
        else {
            return;
        };
        let client = self.client.clone();
        let request = request.clone();
        let path = request.path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.compare_approved_git_index(&path) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                // Synchronous HTTP cannot always be interrupted by a close.
                // Completion may settle only the exact still-current action.
                if view.read.finish_comparison(generation, &request) {
                    view.panel.update(cx, |panel, cx| {
                        panel.set_compare_result(&request, result, cx);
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
                // The tree/preview owns its own keys and IME. From the
                // sibling header controls, route only Files panel commands.
                if !view.reload_focus.is_focused(window) && !view.close_focus.is_focused(window) {
                    return;
                }
                if files_find_chord(event) {
                    if view
                        .panel
                        .update(cx, |panel, cx| panel.focus_search(window, cx))
                    {
                        cx.stop_propagation();
                    }
                } else if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && event.keystroke.key == "escape"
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
    use super::{CompareRequested, PreviewRequested, ReadEpoch};

    #[test]
    fn header_find_accepts_only_a_fresh_exact_platform_chord() {
        let event = |key, is_held| gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held,
        };
        assert!(super::files_find_chord(&event("secondary-f", false)));
        assert!(!super::files_find_chord(&event("secondary-f", true)));
        for key in [
            "f",
            "secondary-k",
            "secondary-shift-f",
            "secondary-alt-f",
            "escape",
        ] {
            assert!(!super::files_find_chord(&event(key, false)), "{key}");
        }
    }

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

    fn preview(path: &str, id: u64) -> PreviewRequested {
        PreviewRequested {
            path: path.into(),
            request_id: id,
        }
    }

    fn compare(path: &str, preview_id: u64, id: u64) -> CompareRequested {
        CompareRequested {
            path: path.into(),
            preview_request_id: preview_id,
            request_id: id,
        }
    }

    #[test]
    fn only_an_enabled_exact_loaded_selection_can_start_one_comparison() {
        let mut read = ReadEpoch::default();
        let request = compare("src/active.rs", 6, 7);
        assert_eq!(read.begin_comparison(true, &request), None);
        let generation = read.opened();
        assert_eq!(
            read.begin_preview(&preview("src/active.rs", 6)),
            Some(generation)
        );
        assert_eq!(read.begin_comparison(true, &request), None);
        assert!(read.finish_preview(generation, 6, Some("src/other.rs")));
        assert_eq!(read.begin_comparison(true, &request), None);
        assert!(read.finish_preview(generation, 6, Some("src/active.rs")));
        assert_eq!(read.begin_comparison(false, &request), None);
        assert_eq!(
            read.begin_comparison(true, &compare("src/other.rs", 6, 7)),
            None
        );
        assert_eq!(
            read.begin_comparison(true, &compare("src/active.rs", 5, 7)),
            None
        );
        assert_eq!(read.begin_comparison(true, &request), Some(generation));
        assert_eq!(
            read.begin_comparison(true, &compare("src/active.rs", 6, 8)),
            None
        );
        assert!(!read.finish_comparison(generation, &compare("src/active.rs", 6, 8)));
        assert!(read.finish_comparison(generation, &request));
        assert!(!read.finish_comparison(generation, &request));
        assert_eq!(read.begin_comparison(true, &request), None);
        assert_eq!(
            read.begin_comparison(true, &compare("src/active.rs", 6, 8)),
            Some(generation)
        );
    }

    #[test]
    fn selection_reload_and_close_reject_old_completions_even_for_the_same_file() {
        let mut read = ReadEpoch::default();
        let old = read.opened();
        read.begin_preview(&preview("src/same.rs", 1));
        assert!(read.finish_preview(old, 1, Some("src/same.rs")));
        let original = compare("src/same.rs", 1, 3);
        assert_eq!(read.begin_comparison(true, &original), Some(old));

        read.begin_preview(&preview("src/same.rs", 2));
        assert!(!read.finish_comparison(old, &original));
        assert!(!read.finish_preview(old, 1, Some("src/same.rs")));
        assert!(read.finish_preview(old, 2, Some("src/same.rs")));
        let replacement = compare("src/same.rs", 2, 4);
        assert_eq!(read.begin_comparison(true, &replacement), Some(old));

        let reloaded = read.opened();
        assert!(!read.finish_comparison(old, &replacement));
        assert!(!read.finish_preview(old, 2, Some("src/same.rs")));
        read.begin_preview(&preview("src/same.rs", 5));
        assert!(read.finish_preview(reloaded, 5, Some("src/same.rs")));
        let latest = compare("src/same.rs", 5, 6);
        assert_eq!(read.begin_comparison(true, &latest), Some(reloaded));
        read.closed();
        assert!(!read.finish_comparison(reloaded, &latest));
        assert_ne!(read.opened(), reloaded);
        assert!(!read.finish_comparison(reloaded, &latest));
    }
}
