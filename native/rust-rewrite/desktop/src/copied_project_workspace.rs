//! Reusable, opt-in read-only pane for one copied original project.
//! The owner supplies an independently approved frame and manages dismissal
//! and focus restoration. This pane does not own the ordinary app session.
use std::io::Read;

use gpui::{
    Context, FocusHandle, KeyDownEvent, ScrollHandle, SharedString, Window, div, point, prelude::*,
    px, rgb,
};
use t3_native_desktop::{
    persisted_navigation::Navigation,
    persisted_transcript::{SavedTranscript, TextRole},
};

#[path = "copied_project_workspace_bundle.rs"]
mod bundle;
use bundle::{Transcripts, check_bundle, read_bundle, selected_transcript};

const TRANSCRIPT_PAGE: usize = 16;

/// A validated body and its independently approved display scope. It has no
/// authority to access the original project, native catalog or composer.
pub(crate) struct CopiedWorkspaceInput {
    model: Navigation,
    transcripts: Transcripts,
}

impl CopiedWorkspaceInput {
    #[allow(
        dead_code,
        reason = "standalone catalog mode is used by the opt-in example"
    )]
    pub(crate) fn read_catalog(reader: impl Read, project: &str) -> Result<Self, &'static str> {
        Ok(Self {
            model: Navigation::read_frame(reader, project)?,
            transcripts: Transcripts::new(),
        })
    }

    pub(crate) fn read_approved_bundle(
        reader: impl Read,
        project: &str,
        approved_threads: &[String],
    ) -> Result<Self, &'static str> {
        let (model, transcripts) = read_bundle(reader, project, approved_threads)?;
        Ok(Self { model, transcripts })
    }

    /// Existing headless fixture acceptance, without displaying titles or text.
    #[allow(dead_code, reason = "used by the standalone headless example")]
    pub(crate) fn check(&mut self) -> Result<(), &'static str> {
        if !self.transcripts.is_empty() {
            check_bundle(&mut self.model, &self.transcripts)
        } else {
            check_catalog(&mut self.model)
        }
    }
}

fn check_catalog(model: &mut Navigation) -> Result<(), &'static str> {
    let rows = model.threads();
    if rows.len() < 2 {
        return Err("The headless navigation check needs two saved threads.");
    }
    let first = rows[0].id().to_owned();
    let second = rows[1].id().to_owned();
    let exact = |m: &Navigation, id: &str| m.selected_thread().is_some_and(|row| row.id() == id);
    if !select_by_key(model, "home", 0)
        || !exact(model, &first)
        || !select_by_key(model, "down", 0)
        || !exact(model, &second)
        || !model.back()
        || !exact(model, &first)
        || !model.forward()
        || !exact(model, &second)
        || !model.select_project()
        || model.selected_thread().is_some()
    {
        return Err("The read-only saved-thread navigation check did not settle.");
    }
    Ok(())
}

fn row_target(key: &str, modifiers: u8, current: Option<usize>, count: usize) -> Option<usize> {
    if modifiers != 0 || count == 0 {
        return None;
    }
    let last = count - 1;
    let current = current.filter(|&index| index < count);
    match key {
        "up" => Some(current.map_or(last, |index| index.saturating_sub(1))),
        "down" => Some(current.map_or(0, |index| (index + 1).min(last))),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

fn selected_row(model: &Navigation) -> Option<usize> {
    let id = model.selected_thread()?.id();
    model.threads().iter().position(|row| row.id() == id)
}

fn select_by_key(model: &mut Navigation, key: &str, modifiers: u8) -> bool {
    let Some(index) = row_target(key, modifiers, selected_row(model), model.threads().len()) else {
        return false;
    };
    let id = model.threads()[index].id().to_owned();
    let _ = model.select_thread(&id);
    // Consume recognized keys at an edge too, without adding a history visit.
    true
}

pub(crate) struct CopiedWorkspace {
    model: Navigation,
    focus: FocusHandle,
    scroll: ScrollHandle,
    transcripts: Transcripts,
    pane: TranscriptPane,
}

#[derive(Default)]
struct TranscriptPane {
    shown_thread: Option<String>,
    page: usize,
    scroll: ScrollHandle,
}

impl TranscriptPane {
    fn sync(&mut self, selected: Option<&SavedTranscript>) {
        let id = selected.map(SavedTranscript::thread_id);
        if self.shown_thread.as_deref() != id {
            self.shown_thread = id.map(str::to_owned);
            self.page = selected.map_or(0, |copy| page_count(copy.items().len()) - 1);
            self.scroll = ScrollHandle::new();
        }
    }
}

fn page_count(rows: usize) -> usize {
    rows.div_ceil(TRANSCRIPT_PAGE).max(1)
}

impl CopiedWorkspace {
    /// Construct the pane inside a caller-owned GPUI window. No input is
    /// read and no focus is taken until the outer view explicitly opens it.
    pub(crate) fn new(input: CopiedWorkspaceInput, cx: &mut Context<Self>) -> Self {
        Self {
            model: input.model,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            transcripts: input.transcripts,
            pane: TranscriptPane::default(),
        }
    }

    pub(crate) fn focus(&self, window: &mut Window) {
        self.focus.focus(window);
    }

    fn reveal_selection(&mut self) {
        self.pane
            .sync(selected_transcript(&self.model, &self.transcripts));
        if let Some(index) = selected_row(&self.model) {
            self.scroll.scroll_to_item(index);
        }
    }
}

impl Render for CopiedWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keyboard_focused = self.focus.is_focused(window);
        let selected = self.model.selected_thread().map(|thread| thread.id());
        let title = self.model.selected_title().to_owned();
        let project = self.model.project_title().to_owned();
        let rows = self
            .model
            .threads()
            .iter()
            .enumerate()
            .map(|(index, thread)| {
                let id = thread.id().to_owned();
                let title = thread.title().to_owned();
                let active = selected == Some(id.as_str());
                let focus = self.focus.clone();
                div()
                    .id(("copied-thread-row", index))
                    .cursor_pointer()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .min_w_0()
                    .bg(rgb(if active { 0x244159 } else { 0x141c28 }))
                    .border_1()
                    .border_color(rgb(if active && keyboard_focused {
                        0x9ed9ff
                    } else {
                        0x141c28
                    }))
                    .hover(|style| style.bg(rgb(0x294058)))
                    .child(div().truncate().child(title))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.model.select_thread(&id);
                        view.reveal_selection();
                        focus.focus(window);
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let transcript = self.render_transcript(cx);
        let message = if selected.is_some() {
            "No approved text copy for this thread. Its title is still available."
        } else {
            "Select a saved thread. This catalog opens without chat or write access."
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x101723))
            .text_color(rgb(0xecf2f8))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let m = event.keystroke.modifiers;
                if select_by_key(
                    &mut view.model,
                    &event.keystroke.key,
                    m.number_of_modifiers(),
                ) || view.model.history_shortcut(
                    &event.keystroke.key,
                    m.secondary(),
                    m.number_of_modifiers(),
                    event.is_held,
                ) {
                    view.reveal_selection();
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .h_12()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .bg(rgb(0x192432))
                    .child("Original project snapshot")
                    .child(div().text_sm().text_color(rgb(0x9eafc3)).child("Read only")),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .w(px(320.))
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .p_3()
                            .gap_2()
                            .bg(rgb(0x141c28))
                            .child(
                                div()
                                    .id("copied-project-root")
                                    .cursor_pointer()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgb(if selected.is_none() {
                                        0x244159
                                    } else {
                                        0x141c28
                                    }))
                                    .border_1()
                                    .border_color(rgb(if selected.is_none() && keyboard_focused {
                                        0x9ed9ff
                                    } else {
                                        0x141c28
                                    }))
                                    .child(div().truncate().child(project))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.model.select_project();
                                        view.reveal_selection();
                                        view.focus.focus(window);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .text_sm()
                                    .text_color(rgb(0x9eafc3))
                                    .child(format!("Saved threads · {}", rows.len()))
                                    .child(div().text_xs().child("↑ ↓ Browse · Home / End")),
                            )
                            .child(
                                div()
                                    .id("copied-project-rows")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .children(rows),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .p_6()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(nav_button("copied-back", "Back", false, cx))
                                    .child(nav_button("copied-forward", "Forward", true, cx)),
                            )
                            .child(div().text_2xl().truncate().child(title))
                            .children(
                                transcript.is_none().then(|| {
                                    div().text_sm().text_color(rgb(0xa7bad0)).child(message)
                                }),
                            )
                            .children(transcript),
                    ),
            )
    }
}

impl CopiedWorkspace {
    fn render_transcript(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let copy = selected_transcript(&self.model, &self.transcripts)?;
        let rows = copy.items();
        let pages = page_count(rows.len());
        let page = self.pane.page.min(pages - 1);
        let start = page * TRANSCRIPT_PAGE;
        let end = (start + TRANSCRIPT_PAGE).min(rows.len());
        let messages = rows[start..end].iter().map(|item| {
            let (label, panel) = match item.role() {
                TextRole::User => ("You", 0x22374b),
                TextRole::Assistant => ("Assistant", 0x202b37),
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded_md()
                .p_3()
                .bg(rgb(panel))
                .child(div().text_xs().text_color(rgb(0xa7bbd0)).child(label))
                .child(div().text_sm().child(item.text().to_owned()))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .children((page > 0).then(|| {
                            self.page_button("copy-older", "Older", false, copy.thread_id(), cx)
                        }))
                        .children((page + 1 < pages).then(|| {
                            self.page_button("copy-newer", "Newer", true, copy.thread_id(), cx)
                        }))
                        .child(div().text_xs().text_color(rgb(0x9eafc3)).child(format!(
                            "Saved text · Page {} of {}",
                            page + 1,
                            pages
                        ))),
                )
                .child(
                    div()
                        .id("copied-catalog-text")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .overflow_y_scroll()
                        .track_scroll(&self.pane.scroll)
                        .when(rows.is_empty(), |pane| {
                            pane.child("No settled local plain-text messages in this copy.")
                        })
                        .children(messages),
                ),
        )
    }

    fn page_button(
        &self,
        id: &'static str,
        title: &'static str,
        newer: bool,
        expected: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let expected = expected.to_owned();
        div()
            .id(id)
            .cursor_pointer()
            .rounded_md()
            .px_2()
            .py_1()
            .bg(rgb(0x243346))
            .hover(|style| style.bg(rgb(0x305071)))
            .child(title)
            .on_click(cx.listener(move |view, _, window, cx| {
                let Some(copy) = selected_transcript(&view.model, &view.transcripts)
                    .filter(|copy| copy.thread_id() == expected)
                else {
                    return;
                };
                let max = page_count(copy.items().len()) - 1;
                view.pane.page = if newer {
                    (view.pane.page + 1).min(max)
                } else {
                    view.pane.page.saturating_sub(1)
                };
                view.pane.scroll.set_offset(point(px(0.), px(0.)));
                view.focus.focus(window);
                cx.notify();
            }))
    }
}

fn nav_button(
    id: &'static str,
    label: impl Into<SharedString>,
    forward: bool,
    cx: &mut Context<CopiedWorkspace>,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(rgb(0x243346))
        .hover(|style| style.bg(rgb(0x305071)))
        .child(label.into())
        .on_click(cx.listener(move |view, _, window, cx| {
            let changed = if forward {
                view.model.forward()
            } else {
                view.model.back()
            };
            if changed {
                view.reveal_selection();
            }
            view.focus.focus(window);
            cx.notify();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_row_keys_are_unmodified_bounded_and_enter_from_project() {
        assert_eq!(row_target("down", 0, None, 3), Some(0));
        assert_eq!(row_target("up", 0, None, 3), Some(2));
        assert_eq!(row_target("home", 0, Some(2), 3), Some(0));
        assert_eq!(row_target("end", 0, Some(0), 3), Some(2));
        assert_eq!(row_target("up", 0, Some(0), 3), Some(0));
        assert_eq!(row_target("down", 0, Some(2), 3), Some(2));
        assert_eq!(row_target("down", 1, Some(0), 3), None);
        assert_eq!(row_target("end", 0, None, 0), None);
        assert_eq!(row_target("enter", 0, None, 3), None);
    }

    #[test]
    fn equal_titles_do_not_alias_navigation_or_edge_repeats() {
        let frame = br#"{"project":{"id":"project","title":"Saved"},"threads":[
            {"id":"a","projectId":"project","title":"Same"},
            {"id":"b","projectId":"project","title":"Same"}]}"#;
        let mut model = Navigation::from_frame(frame, "project").unwrap();
        assert!(select_by_key(&mut model, "end", 0));
        assert_eq!(model.selected_thread().unwrap().id(), "b");
        assert!(select_by_key(&mut model, "up", 0));
        assert_eq!(model.selected_thread().unwrap().id(), "a");
        assert!(select_by_key(&mut model, "up", 0));
        assert_eq!(selected_row(&model), Some(0));
        assert!(model.back());
        assert_eq!(model.selected_thread().unwrap().id(), "b");
    }
}
