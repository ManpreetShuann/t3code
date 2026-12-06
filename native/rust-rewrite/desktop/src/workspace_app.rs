//! Native, read-only view for the separately started local workspace service.

use gpui::{
    App, Application, Bounds, Context, Entity, FocusHandle, KeyDownEvent, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, rgba, size,
};

use crate::{
    appearance::{self, Appearance},
    composer,
    files_panel::{CloseRequested, Panel, PreviewRequested},
    thread::{LocalWorkspace, WorkspaceEntryKind},
};

struct WorkspaceView {
    client: LocalWorkspace,
    panel: Entity<Panel>,
    reload_focus: FocusHandle,
    appearance_focus: [FocusHandle; 3],
    manifest: ManifestLoad,
}

#[derive(Default)]
struct ManifestLoad {
    generation: u64,
    busy: bool,
}

impl ManifestLoad {
    fn begin(&mut self) -> Option<u64> {
        if self.busy {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.busy = true;
        Some(self.generation)
    }

    fn finish(&mut self, generation: u64) -> bool {
        if !self.busy || self.generation != generation {
            return false;
        }
        self.busy = false;
        true
    }

    fn accepts_preview(&self, generation: u64) -> bool {
        !self.busy && self.generation == generation
    }
}

impl WorkspaceView {
    fn load_manifest(&mut self, refresh: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.manifest.begin() else {
            return;
        };
        if refresh {
            self.panel.update(cx, |panel, cx| panel.begin_refresh(cx));
            window.focus(&self.reload_focus);
        } else {
            self.panel.update(cx, |panel, cx| panel.set_loading(cx));
            self.panel.read(cx).focus(window);
        }
        cx.notify();
        let client = self.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { client.workspace_entries() });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.manifest.finish(generation) {
                    view.panel.update(cx, |panel, cx| {
                        if refresh {
                            panel.finish_refresh(result, cx);
                        } else {
                            panel.set_result(result, cx);
                        }
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn load_file(&mut self, event: &PreviewRequested, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let path = event.path.clone();
        let request = event.request_id;
        let generation = self.manifest.generation;
        if !self.manifest.accepts_preview(generation) {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { client.workspace_preview(&path) });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                if view.manifest.accepts_preview(generation) {
                    view.panel.update(cx, |panel, cx| {
                        panel.set_preview_result(request, result, cx)
                    });
                }
            });
        })
        .detach();
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let reload = div()
            .id("workspace-reload")
            .track_focus(&self.reload_focus)
            .tab_stop(true)
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(if self.reload_focus.is_focused(window) {
                rgb(palette.action)
            } else {
                rgb(palette.composer_surface)
            })
            .bg(rgb(palette.composer_surface))
            .when(self.manifest.busy, |button| button.opacity(0.64))
            .when(!self.manifest.busy, |button| button.cursor_pointer())
            .text_sm()
            .child(if self.manifest.busy {
                "Loading…"
            } else {
                "Reload"
            })
            .on_click(cx.listener(|view, _, window, cx| view.load_manifest(true, window, cx)))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                if !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && matches!(event.keystroke.key.as_str(), "enter" | "space")
                {
                    view.load_manifest(true, window, cx);
                    cx.stop_propagation();
                }
            }));
        div()
            .id("approved-local-workspace")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(rgb(palette.canvas))
            .text_color(rgb(palette.foreground))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgba(palette.border_rgba))
                    .flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child("Approved local project")
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(appearance::selector(cx, window, &self.appearance_focus))
                            .child(reload),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(self.panel.clone()),
            )
    }
}

/// Exercise the same manifest and file-preview transport as the window.
/// Do not write the approved file name or contents to stdout.
pub fn check(client: &LocalWorkspace) -> Result<(), &'static str> {
    let entries = client.workspace_entries()?;
    let path = entries
        .iter()
        .find(|entry| entry.kind == WorkspaceEntryKind::File)
        .ok_or("The approved workspace did not return any files.")?;
    client.workspace_preview(&path.path)?;
    println!("Read approved local workspace files through the native client.");
    Ok(())
}

pub fn run(client: LocalWorkspace, appearance: Appearance) {
    Application::new().run(move |cx: &mut App| {
        appearance::install(cx, appearance);
        composer::bind(cx);
        let bounds = Bounds::centered(None, size(px(700.), px(640.)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("T3 Code — Approved Files".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                appearance::follow_window(window, cx);
                cx.new(|cx| {
                    let panel = cx.new(Panel::new_local);
                    cx.subscribe_in(
                        &panel,
                        window,
                        |_: &mut WorkspaceView, _, _: &CloseRequested, window, cx| {
                            window.remove_window();
                            cx.quit();
                        },
                    )
                    .detach();
                    cx.subscribe_in(
                        &panel,
                        window,
                        |view: &mut WorkspaceView, _, request: &PreviewRequested, _, cx| {
                            view.load_file(request, cx);
                        },
                    )
                    .detach();
                    let mut view = WorkspaceView {
                        client,
                        panel,
                        reload_focus: cx.focus_handle(),
                        appearance_focus: std::array::from_fn(|_| cx.focus_handle()),
                        manifest: ManifestLoad::default(),
                    };
                    view.load_manifest(false, window, cx);
                    view
                })
            },
        );
        match opened {
            Ok(_) => cx.activate(true),
            Err(_) => {
                eprintln!("Could not open the native workspace window.");
                std::process::exit(1);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_refresh_rejects_duplicate_activations_and_old_callbacks() {
        let mut manifest = ManifestLoad::default();
        let initial = manifest.begin().unwrap();
        assert_eq!(manifest.begin(), None);
        assert!(!manifest.accepts_preview(initial));
        assert!(manifest.finish(initial));
        assert!(manifest.accepts_preview(initial));
        assert!(!manifest.finish(initial));

        let refresh = manifest.begin().unwrap();
        assert_ne!(refresh, initial);
        assert!(!manifest.finish(initial));
        assert!(!manifest.accepts_preview(initial));
        assert!(!manifest.accepts_preview(refresh));
        assert_eq!(manifest.begin(), None);

        assert!(manifest.finish(refresh));
        assert!(manifest.accepts_preview(refresh));
        assert!(!manifest.accepts_preview(initial));
    }
}
