//! Focusable, single-line GPUI test composer using the platform text-input handler.

use crate::appearance::{self, LAYOUT};
use std::{collections::VecDeque, ops::Range};

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, KeyBinding, MouseButton, Pixels, Point, ShapedLine, SharedString,
    TextRun, UTF16Selection, Window, actions, canvas, div, fill, point, prelude::*, px, rgb, rgba,
    size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::thread::MAX_DRAFT_BYTES;

actions!(
    test_composer,
    [
        Submit,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        EraseWordLeft,
        EraseWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        SelectAll,
        Backspace,
        Delete,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo
    ]
);

// Match the pinned web composer's platform editor affordances. GPUI does
// not inherit Chromium's default word-editing commands in this view.
#[cfg(target_os = "macos")]
const WORD_MODIFIER: &str = "alt";
#[cfg(not(target_os = "macos"))]
const WORD_MODIFIER: &str = "ctrl";

pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", Submit, Some("TestComposer")),
        KeyBinding::new("left", Left, Some("TestComposer")),
        KeyBinding::new("right", Right, Some("TestComposer")),
        KeyBinding::new("shift-left", SelectLeft, Some("TestComposer")),
        KeyBinding::new("shift-right", SelectRight, Some("TestComposer")),
        KeyBinding::new("home", Home, Some("TestComposer")),
        KeyBinding::new("end", End, Some("TestComposer")),
        KeyBinding::new("shift-home", SelectHome, Some("TestComposer")),
        KeyBinding::new("shift-end", SelectEnd, Some("TestComposer")),
        KeyBinding::new("backspace", Backspace, Some("TestComposer")),
        KeyBinding::new("delete", Delete, Some("TestComposer")),
        KeyBinding::new("secondary-a", SelectAll, Some("TestComposer")),
        KeyBinding::new("secondary-c", Copy, Some("TestComposer")),
        KeyBinding::new("secondary-x", Cut, Some("TestComposer")),
        KeyBinding::new("secondary-v", Paste, Some("TestComposer")),
        KeyBinding::new("secondary-z", Undo, Some("TestComposer")),
        KeyBinding::new("secondary-shift-z", Redo, Some("TestComposer")),
        KeyBinding::new(
            &format!("{WORD_MODIFIER}-left"),
            WordLeft,
            Some("TestComposer"),
        ),
        KeyBinding::new(
            &format!("{WORD_MODIFIER}-right"),
            WordRight,
            Some("TestComposer"),
        ),
        KeyBinding::new(
            &format!("{WORD_MODIFIER}-shift-left"),
            SelectWordLeft,
            Some("TestComposer"),
        ),
        KeyBinding::new(
            &format!("{WORD_MODIFIER}-shift-right"),
            SelectWordRight,
            Some("TestComposer"),
        ),
        KeyBinding::new(
            &format!("{WORD_MODIFIER}-backspace"),
            EraseWordLeft,
            Some("TestComposer"),
        ),
        KeyBinding::new(
            &format!("{WORD_MODIFIER}-delete"),
            EraseWordRight,
            Some("TestComposer"),
        ),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("ctrl-y", Redo, Some("TestComposer"))]);
    // Chromium's macOS text editing binds Command+Left/Right to the line
    // edges and Shift extends the selection. Ctrl remains word navigation
    // on the other supported platforms.
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-left", Home, Some("TestComposer")),
        KeyBinding::new("cmd-right", End, Some("TestComposer")),
        KeyBinding::new("cmd-shift-left", SelectHome, Some("TestComposer")),
        KeyBinding::new("cmd-shift-right", SelectEnd, Some("TestComposer")),
    ]);
}

pub struct SendRequested;

pub struct Composer {
    focus: FocusHandle,
    placeholder: SharedString,
    allow_empty: bool,
    text: String,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    history: DraftHistory,
    layout: Option<(ShapedLine, Point<Pixels>, Bounds<Pixels>)>,
    locked: bool,
}

impl EventEmitter<SendRequested> for Composer {}

impl Composer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_placeholder("Type a test message…", false, cx)
    }

    pub fn with_placeholder(
        label: &'static str,
        allow_empty: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            placeholder: label.into(),
            allow_empty,
            text: String::new(),
            anchor: 0,
            caret: 0,
            marked: None,
            history: DraftHistory::default(),
            layout: None,
            locked: false,
        }
    }

    pub fn focus(&self, window: &mut Window) {
        self.focus.focus(window);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    pub fn draft(&self) -> &str {
        &self.text
    }

    pub fn set_draft(&mut self, value: &str, cx: &mut Context<Self>) {
        self.text.clear();
        self.text.push_str(value);
        self.anchor = self.text.len();
        self.caret = self.anchor;
        self.marked = None;
        self.history = DraftHistory::default();
        self.layout = None;
        cx.notify();
    }

    /// Re-select the current Find query without replacing text or interrupting IME.
    pub fn select_for_find(&mut self, cx: &mut Context<Self>) {
        if selection_shortcut(self.locked, self.marked.is_some()) == SelectionShortcut::Edit {
            self.select_entire_draft(cx);
        }
    }

    pub fn can_send(&self) -> bool {
        !self.locked && self.marked.is_none() && (self.allow_empty || !self.text.trim().is_empty())
    }

    pub fn set_pending(&mut self, pending: bool, clear: bool, cx: &mut Context<Self>) {
        self.locked = pending;
        if clear {
            self.text.clear();
            self.caret = 0;
            self.anchor = 0;
            self.marked = None;
            self.history = DraftHistory::default();
            self.layout = None;
        }
        cx.notify();
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn move_to(&mut self, position: usize, extend: bool, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        (self.anchor, self.caret) = moved_selection(self.anchor, position, extend);
        cx.notify();
    }

    fn take_selection_shortcut(&self, cx: &mut Context<Self>) -> bool {
        match selection_shortcut(self.locked, self.marked.is_some()) {
            SelectionShortcut::Edit => true,
            SelectionShortcut::Ime => {
                // Let the platform handle the key while the IME has marked text.
                cx.propagate();
                false
            }
            SelectionShortcut::Locked => false,
        }
    }

    fn line_edge(&mut self, end: bool, extend: bool, cx: &mut Context<Self>) {
        if !self.take_selection_shortcut(cx) {
            return;
        }
        self.move_to(line_target(&self.text, end), extend, cx);
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.take_selection_shortcut(cx) {
            self.select_entire_draft(cx);
        }
    }

    fn select_entire_draft(&mut self, cx: &mut Context<Self>) {
        self.anchor = 0;
        self.caret = self.text.len();
        cx.notify();
    }

    fn adjacent(&self, forward: bool) -> usize {
        if forward {
            self.text
                .grapheme_indices(true)
                .find_map(|(index, _)| (index > self.caret).then_some(index))
                .unwrap_or(self.text.len())
        } else {
            self.text
                .grapheme_indices(true)
                .rev()
                .find_map(|(index, _)| (index < self.caret).then_some(index))
                .unwrap_or(0)
        }
    }

    fn arrow(&mut self, forward: bool, extend: bool, cx: &mut Context<Self>) {
        if !self.take_selection_shortcut(cx) {
            return;
        }
        let selected = self.selection();
        let position = if !extend && !selected.is_empty() {
            if forward {
                selected.end
            } else {
                selected.start
            }
        } else {
            self.adjacent(forward)
        };
        self.move_to(position, extend, cx);
    }

    fn word_edit(&mut self, forward: bool, extend: bool, erase: bool, cx: &mut Context<Self>) {
        if !self.take_selection_shortcut(cx) {
            return;
        }
        let selected = self.selection();
        if erase {
            let range = if selected.is_empty() {
                let target = word_target(&self.text, self.caret, forward, false);
                target.min(self.caret)..target.max(self.caret)
            } else {
                selected
            };
            if !range.is_empty() {
                self.replace(range, "", cx);
            }
        } else {
            let target = if !extend && !selected.is_empty() {
                if forward {
                    selected.end
                } else {
                    selected.start
                }
            } else {
                word_target(&self.text, self.caret, forward, !cfg!(target_os = "macos"))
            };
            self.move_to(target, extend, cx);
        }
    }

    fn draft_snapshot(&self) -> DraftSnapshot {
        DraftSnapshot {
            text: self.text.clone(),
            anchor: self.anchor,
            caret: self.caret,
        }
    }

    fn history_step(&mut self, redo: bool, cx: &mut Context<Self>) {
        if !self.take_selection_shortcut(cx) {
            return;
        }
        let current = self.draft_snapshot();
        let Some(snapshot) = self.history.step(current, redo) else {
            return;
        };
        self.text = snapshot.text;
        self.anchor = snapshot.anchor;
        self.caret = snapshot.caret;
        self.layout = None;
        cx.notify();
    }

    fn replace(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        let before = self.draft_snapshot();
        self.replace_raw(range, text, cx);
        self.history.finish_edit(before, &self.text);
    }

    fn replace_raw(
        &mut self,
        range: Range<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Range<usize> {
        let text = text.replace(['\r', '\n', '\t'], " ");
        let room = MAX_DRAFT_BYTES.saturating_sub(self.text.len() - range.len());
        let mut bytes = room.min(text.len());
        while !text.is_char_boundary(bytes) {
            bytes -= 1;
        }
        self.text.replace_range(range.clone(), &text[..bytes]);
        let end = range.start + bytes;
        self.caret = end;
        self.anchor = end;
        self.layout = None;
        self.marked = None;
        cx.notify();
        range.start..end
    }

    fn erase(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.take_selection_shortcut(cx) {
            return;
        }
        let mut range = self.selection();
        if range.is_empty() {
            let adjacent = self.adjacent(forward);
            range = adjacent.min(self.caret)..adjacent.max(self.caret);
        }
        self.replace(range, "", cx);
    }

    fn copy(&mut self, cut: bool, cx: &mut Context<Self>) {
        if cut && !self.take_selection_shortcut(cx) {
            return;
        }
        let range = self.selection();
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.text[range.clone()].to_owned(),
            ));
            if cut {
                self.replace(range, "", cx);
            }
        }
    }

    fn edit_range(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| self.bytes_for_utf16(range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection())
    }

    fn bytes_for_utf16(&self, range: Range<usize>) -> Range<usize> {
        let start = from_utf16(&self.text, range.start);
        start..from_utf16(&self.text, range.end).max(start)
    }

    fn to_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.text[..range.start].encode_utf16().count()
            ..self.text[..range.end].encode_utf16().count()
    }
}

const DRAFT_HISTORY_LIMIT: usize = 32;

#[derive(Debug, Eq, PartialEq)]
struct DraftSnapshot {
    text: String,
    anchor: usize,
    caret: usize,
}

#[derive(Default)]
struct DraftHistory {
    undo: VecDeque<DraftSnapshot>,
    redo: VecDeque<DraftSnapshot>,
    composition_start: Option<DraftSnapshot>,
}

impl DraftHistory {
    fn push_bounded(list: &mut VecDeque<DraftSnapshot>, snapshot: DraftSnapshot) {
        if list.len() == DRAFT_HISTORY_LIMIT {
            list.pop_front();
        }
        list.push_back(snapshot);
    }

    fn start_composition(&mut self, before: DraftSnapshot) {
        self.composition_start.get_or_insert(before);
    }

    fn finish_composition(&mut self, text: &str) {
        if let Some(before) = self.composition_start.take() {
            self.finish_edit(before, text);
        }
    }

    fn finish_edit(&mut self, before: DraftSnapshot, text: &str) {
        let before = self.composition_start.take().unwrap_or(before);
        // A canceled composition or a no-op at an input boundary must not
        // consume a redo step or add a synthetic edit.
        if before.text != text {
            Self::push_bounded(&mut self.undo, before);
            self.redo.clear();
        }
    }

    fn step(&mut self, current: DraftSnapshot, redo: bool) -> Option<DraftSnapshot> {
        let (source, destination) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let snapshot = source.pop_back()?;
        Self::push_bounded(destination, current);
        Some(snapshot)
    }
}

fn moved_selection(anchor: usize, position: usize, extend: bool) -> (usize, usize) {
    (if extend { anchor } else { position }, position)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectionShortcut {
    Edit,
    Ime,
    Locked,
}

fn selection_shortcut(locked: bool, marked: bool) -> SelectionShortcut {
    match (locked, marked) {
        (true, _) => SelectionShortcut::Locked,
        (false, true) => SelectionShortcut::Ime,
        (false, false) => SelectionShortcut::Edit,
    }
}

fn line_target(text: &str, end: bool) -> usize {
    // The native preview is single line; offsets are UTF-8 byte positions.
    if end { text.len() } else { 0 }
}

fn word_target(text: &str, caret: usize, forward: bool, next_start: bool) -> usize {
    if !forward {
        // Word begins inside Unicode text are byte offsets, never UTF-16
        // indexes; compare them without slicing at the supplied caret.
        text.unicode_word_indices()
            .take_while(|(start, _)| *start < caret)
            .last()
            .map_or(0, |(start, _)| start)
    } else {
        text.unicode_word_indices()
            .map(|(start, word)| {
                if next_start {
                    start
                } else {
                    start + word.len()
                }
            })
            .find(|offset| *offset > caret)
            .unwrap_or(text.len())
    }
}

fn from_utf16(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > offset {
            return byte;
        }
    }
    text.len()
}

impl EntityInputHandler for Composer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.bytes_for_utf16(range);
        *actual = Some(self.to_utf16(range.clone()));
        Some(self.text[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        (ignore_disabled || !self.locked).then(|| UTF16Selection {
            range: self.to_utf16(self.selection()),
            reversed: self.caret < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|range| self.to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        self.history.finish_composition(&self.text);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.locked {
            self.replace(self.edit_range(range), text, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked {
            return;
        }
        if self.history.composition_start.is_none() {
            let before = self.draft_snapshot();
            self.history.start_composition(before);
        }
        let inserted = self.replace_raw(self.edit_range(range), text, cx);
        if let Some(selection) = selection {
            let inserted_text = &self.text[inserted.clone()];
            self.anchor = inserted.start + from_utf16(inserted_text, selection.start);
            self.caret = inserted.start + from_utf16(inserted_text, selection.end);
        }
        self.marked = (!inserted.is_empty()).then_some(inserted);
        if self.marked.is_none() {
            self.history.finish_composition(&self.text);
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (line, origin, _) = self.layout.as_ref()?;
        let range = self.bytes_for_utf16(range);
        let a = origin.x + line.x_for_index(range.start);
        let b = origin.x + line.x_for_index(range.end);
        Some(Bounds::from_corners(
            point(a.min(b), bounds.top()),
            point(a.max(b), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (line, origin, bounds) = self.layout.as_ref()?;
        bounds.localize(&position)?;
        let offset = line
            .closest_index_for_x(position.x - origin.x)
            .min(self.text.len());
        Some(self.text[..offset].encode_utf16().count())
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let entity = cx.entity();
        let paint_entity = entity.clone();
        div()
            .id("test-composer")
            .key_context("TestComposer")
            .track_focus(&self.focus)
            .tab_stop(true)
            .flex_1()
            .min_w_0()
            .h(px(38.))
            .p_2()
            .overflow_hidden()
            .rounded(px(LAYOUT.composer_radius))
            .border_1()
            .border_color(rgba(if self.focus.is_focused(window) {
                (palette.action << 8) | 0xff
            } else {
                palette.composer_outline_rgba
            }))
            .bg(rgb(palette.composer_surface))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|input, event: &gpui::MouseDownEvent, window, cx| {
                    input.focus.focus(window);
                    if let Some((line, origin, _)) = &input.layout {
                        let offset = line
                            .closest_index_for_x(event.position.x - origin.x)
                            .min(input.text.len());
                        input.move_to(offset, event.modifiers.shift, cx);
                    }
                }),
            )
            .on_action(cx.listener(|input, _: &Submit, _, cx| {
                if input.can_send() {
                    cx.emit(SendRequested);
                } else if input.marked.is_some() {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|input, _: &Left, _, cx| input.arrow(false, false, cx)))
            .on_action(cx.listener(|input, _: &Right, _, cx| input.arrow(true, false, cx)))
            .on_action(cx.listener(|input, _: &SelectLeft, _, cx| input.arrow(false, true, cx)))
            .on_action(cx.listener(|input, _: &SelectRight, _, cx| input.arrow(true, true, cx)))
            .on_action(
                cx.listener(|input, _: &WordLeft, _, cx| input.word_edit(false, false, false, cx)),
            )
            .on_action(
                cx.listener(|input, _: &WordRight, _, cx| input.word_edit(true, false, false, cx)),
            )
            .on_action(cx.listener(|input, _: &SelectWordLeft, _, cx| {
                input.word_edit(false, true, false, cx)
            }))
            .on_action(cx.listener(|input, _: &SelectWordRight, _, cx| {
                input.word_edit(true, true, false, cx)
            }))
            .on_action(cx.listener(|input, _: &EraseWordLeft, _, cx| {
                input.word_edit(false, false, true, cx)
            }))
            .on_action(cx.listener(|input, _: &EraseWordRight, _, cx| {
                input.word_edit(true, false, true, cx)
            }))
            .on_action(cx.listener(|input, _: &Home, _, cx| input.line_edge(false, false, cx)))
            .on_action(cx.listener(|input, _: &End, _, cx| input.line_edge(true, false, cx)))
            .on_action(cx.listener(|input, _: &SelectHome, _, cx| input.line_edge(false, true, cx)))
            .on_action(cx.listener(|input, _: &SelectEnd, _, cx| input.line_edge(true, true, cx)))
            .on_action(cx.listener(|input, _: &SelectAll, _, cx| input.select_all(cx)))
            .on_action(cx.listener(|input, _: &Backspace, _, cx| input.erase(false, cx)))
            .on_action(cx.listener(|input, _: &Delete, _, cx| input.erase(true, cx)))
            .on_action(cx.listener(|input, _: &Copy, _, cx| input.copy(false, cx)))
            .on_action(cx.listener(|input, _: &Cut, _, cx| input.copy(true, cx)))
            .on_action(cx.listener(|input, _: &Undo, _, cx| input.history_step(false, cx)))
            .on_action(cx.listener(|input, _: &Redo, _, cx| input.history_step(true, cx)))
            .on_action(cx.listener(|input, _: &Paste, window, cx| {
                if !input.take_selection_shortcut(cx) {
                    return;
                }
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    input.replace_text_in_range(None, &text, window, cx);
                }
            }))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let input = entity.read(cx);
                        let style = window.text_style();
                        let empty = input.text.is_empty();
                        let text: SharedString = if empty {
                            input.placeholder.clone()
                        } else {
                            input.text.clone().into()
                        };
                        let runs = [TextRun {
                            len: text.len(),
                            font: style.font(),
                            color: if empty {
                                rgb(palette.muted).into()
                            } else {
                                style.color
                            },
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        }];
                        let line = window.text_system().shape_line(
                            text,
                            style.font_size.to_pixels(window.rem_size()),
                            &runs,
                            None,
                        );
                        let caret_x = line.x_for_index(input.caret);
                        let scroll = (caret_x - bounds.size.width + px(2.)).max(px(0.));
                        (
                            line,
                            point(bounds.left() - scroll, bounds.top()),
                            input.selection(),
                            input.caret,
                            input.focus.clone(),
                        )
                    },
                    move |bounds, (line, origin, selected, caret, focus), window, cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, paint_entity.clone()),
                            cx,
                        );
                        if focus.is_focused(window) && !selected.is_empty() {
                            let a = origin.x + line.x_for_index(selected.start);
                            let b = origin.x + line.x_for_index(selected.end);
                            window.paint_quad(fill(
                                Bounds::from_corners(
                                    point(a.min(b), bounds.top()),
                                    point(a.max(b), bounds.bottom()),
                                ),
                                rgba(palette.selection_rgba),
                            ));
                        }
                        let _ = line.paint(origin, window.line_height(), window, cx);
                        if focus.is_focused(window) && selected.is_empty() {
                            let left = origin.x + line.x_for_index(caret);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left, bounds.top()),
                                    size(px(1.), bounds.size.height),
                                ),
                                rgb(palette.foreground),
                            ));
                        }
                        paint_entity
                            .update(cx, |input, _| input.layout = Some((line, origin, bounds)));
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DRAFT_HISTORY_LIMIT, DraftHistory, DraftSnapshot, SelectionShortcut, from_utf16,
        line_target, moved_selection, selection_shortcut, word_target,
    };

    fn snapshot(text: &str, anchor: usize, caret: usize) -> DraftSnapshot {
        assert!(text.is_char_boundary(anchor));
        assert!(text.is_char_boundary(caret));
        DraftSnapshot {
            text: text.to_owned(),
            anchor,
            caret,
        }
    }

    #[test]
    fn undo_and_redo_restore_unicode_text_and_selection_direction() {
        let mut history = DraftHistory::default();
        history.finish_edit(snapshot("a😀b", 5, 1), "aéb");
        let before = history.step(snapshot("aéb", 3, 3), false).unwrap();
        assert_eq!(before, snapshot("a😀b", 5, 1));
        assert_eq!(history.step(before, true), Some(snapshot("aéb", 3, 3)));
    }

    #[test]
    fn history_is_bounded_and_new_changes_discard_redo() {
        let mut history = DraftHistory::default();
        for index in 0..=DRAFT_HISTORY_LIMIT {
            let previous = index.to_string();
            history.finish_edit(snapshot(&previous, 0, 0), &(index + 1).to_string());
        }
        assert_eq!(history.undo.len(), DRAFT_HISTORY_LIMIT);
        assert_eq!(history.undo.front(), Some(&snapshot("1", 0, 0)));
        let before = history.step(snapshot("33", 2, 2), false).unwrap();
        assert_eq!(before.text, "32");
        history.finish_edit(before, "a new edit");
        assert!(history.step(snapshot("a new edit", 10, 10), true).is_none());
    }

    #[test]
    fn multiple_ime_updates_are_one_edit_with_original_selection() {
        let mut history = DraftHistory::default();
        history.start_composition(snapshot("one two", 4, 7));
        history.start_composition(snapshot("one t", 5, 5));
        history.finish_composition("one 東京");
        let settled = snapshot("one 東京", 10, 10);
        let before = history.step(settled, false).unwrap();
        assert_eq!(before, snapshot("one two", 4, 7));
        assert!(history.step(before, false).is_none());
    }

    #[test]
    fn canceled_composition_and_no_op_edit_keep_redo() {
        let mut history = DraftHistory::default();
        history.finish_edit(snapshot("", 0, 0), "😀");
        let before = history.step(snapshot("😀", 4, 4), false).unwrap();
        history.start_composition(before);
        history.finish_composition("");
        history.finish_edit(snapshot("", 0, 0), "");
        assert_eq!(
            history.step(snapshot("", 0, 0), true),
            Some(snapshot("😀", 4, 4))
        );
    }

    #[test]
    fn final_replacement_commits_pending_composition_in_one_undo_step() {
        let mut history = DraftHistory::default();
        history.start_composition(snapshot("a", 1, 1));
        history.finish_edit(snapshot("a e", 3, 3), "a é");
        let original = history.step(snapshot("a é", 4, 4), false).unwrap();
        assert_eq!(original, snapshot("a", 1, 1));
        assert!(history.step(original, false).is_none());
    }

    #[test]
    fn line_edges_collapse_or_extend_selection_on_utf8_boundaries() {
        let text = " é🦀";
        let anchor = " é".len();
        for (end, expected) in [(false, 0), (true, text.len())] {
            let target = line_target(text, end);
            assert_eq!(target, expected);
            assert!(text.is_char_boundary(target));
            assert_eq!(moved_selection(anchor, target, false), (target, target));
            assert_eq!(moved_selection(anchor, target, true), (anchor, target));
        }
        assert_eq!(line_target("", true), 0);
    }

    #[test]
    fn selection_shortcuts_respect_marked_ime_and_read_only_state() {
        assert_eq!(selection_shortcut(false, false), SelectionShortcut::Edit);
        assert_eq!(selection_shortcut(false, true), SelectionShortcut::Ime);
        assert_eq!(selection_shortcut(true, false), SelectionShortcut::Locked);
        assert_eq!(selection_shortcut(true, true), SelectionShortcut::Locked);
    }

    #[test]
    fn word_boundaries_preserve_combining_text_and_skip_separators() {
        let text = "cafe\u{301}, 👩‍💻  déjà";
        let first_end = "cafe\u{301}".len();
        let second_start = text.find("déjà").unwrap();
        assert_eq!(word_target(text, 2, true, false), first_end);
        assert_eq!(word_target(text, 2, true, true), second_start);
        assert_eq!(word_target(text, first_end, true, true), second_start);
        assert_eq!(word_target(text, second_start, false, false), 0);
        assert_eq!(word_target(text, text.len(), false, false), second_start);
        assert_eq!(word_target(text, first_end, true, false), text.len());
    }

    #[test]
    fn empty_and_non_word_drafts_stay_on_valid_boundaries() {
        for text in ["", " — 🦀 ", "   "] {
            assert_eq!(word_target(text, 0, false, false), 0);
            assert_eq!(word_target(text, 0, true, false), text.len());
            assert_eq!(word_target(text, 0, true, true), text.len());
        }
    }

    #[test]
    fn offsets_never_split_a_utf8_character() {
        for (units, bytes) in [(0, 0), (1, 1), (2, 1), (3, 5), (4, 6), (100, 6)] {
            assert_eq!(from_utf16("a😀b", units), bytes);
        }
    }
}
