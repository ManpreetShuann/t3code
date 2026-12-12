//! Focusable GPUI editor with opt-in wrapped chat and platform text input.

use crate::appearance::{self, LAYOUT};
use std::{collections::VecDeque, ops::Range};

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, KeyBinding, KeyDownEvent, MouseButton, Pixels, Point, ShapedLine,
    SharedString, TextRun, UTF16Selection, Window, actions, canvas, div, fill, point, prelude::*,
    px, rgb, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::thread::MAX_DRAFT_BYTES;

actions!(
    test_composer,
    [
        Submit,
        NewLine,
        Up,
        Down,
        SelectUp,
        SelectDown,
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
        DraftStart,
        DraftEnd,
        SelectDraftStart,
        SelectDraftEnd,
        SelectAll,
        Backspace,
        Delete,
        Copy,
        Cut,
        Paste,
        PastePlain,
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
        KeyBinding::new(
            "enter",
            Submit,
            Some("TestComposer && !ProjectSendShortcut"),
        ),
        KeyBinding::new(
            "shift-enter",
            NewLine,
            Some("MultilineComposer && !ProjectSendShortcut"),
        ),
        KeyBinding::new("up", Up, Some("MultilineComposer && !MenuOpen")),
        KeyBinding::new("down", Down, Some("MultilineComposer && !MenuOpen")),
        KeyBinding::new("shift-up", SelectUp, Some("MultilineComposer")),
        KeyBinding::new("shift-down", SelectDown, Some("MultilineComposer")),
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
        // The original composer exposes this distinct command to bypass
        // attachment/rich clipboard import.
        KeyBinding::new("secondary-shift-v", PastePlain, Some("MultilineComposer")),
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
    // The original Tiptap composer binds macOS document boundaries directly
    // and inherits Chromium's Ctrl+Home/End elsewhere. Keep these in chat.
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("ctrl-home", DraftStart, Some("MultilineComposer")),
        KeyBinding::new("ctrl-end", DraftEnd, Some("MultilineComposer")),
        KeyBinding::new(
            "ctrl-shift-home",
            SelectDraftStart,
            Some("MultilineComposer"),
        ),
        KeyBinding::new("ctrl-shift-end", SelectDraftEnd, Some("MultilineComposer")),
    ]);
    // Chromium's macOS text editing binds Command+Left/Right to the line
    // edges and Shift extends the selection. Ctrl remains word navigation
    // on the other supported platforms.
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-left", Home, Some("TestComposer")),
        KeyBinding::new("cmd-right", End, Some("TestComposer")),
        KeyBinding::new("cmd-shift-left", SelectHome, Some("TestComposer")),
        KeyBinding::new("cmd-shift-right", SelectEnd, Some("TestComposer")),
        KeyBinding::new("cmd-up", DraftStart, Some("MultilineComposer")),
        KeyBinding::new("cmd-down", DraftEnd, Some("MultilineComposer")),
        KeyBinding::new("cmd-shift-up", SelectDraftStart, Some("MultilineComposer")),
        KeyBinding::new("cmd-shift-down", SelectDraftEnd, Some("MultilineComposer")),
    ]);
}

pub struct SendRequested;

/// A key the open mention/slash menu takes before the editor does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuKey {
    Next,
    Previous,
    Accept,
    Dismiss,
}

impl MenuKey {
    fn from_event(event: &KeyDownEvent) -> Option<Self> {
        let modifiers = event.keystroke.modifiers;
        if modifiers.number_of_modifiers() != 0 {
            return None;
        }
        match event.keystroke.key.as_str() {
            "down" => Some(Self::Next),
            "up" => Some(Self::Previous),
            "enter" | "tab" => Some(Self::Accept),
            "escape" => Some(Self::Dismiss),
            _ => None,
        }
    }
}

/// A plain arrow on the current opt-in chat editor's visual boundary.
/// The consumer rechecks this exact target before changing local input.
pub struct HistoryRequested {
    pub epoch: u64,
    pub older: bool,
    draft: String,
    caret: usize,
}

/// A per-window native Projects composer choice, not a server setting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SendShortcut {
    #[default]
    Enter,
    ModifierForMultiline,
    ModifierAlways,
}

impl SendShortcut {
    pub const CHOICES: [Self; 3] = [
        Self::Enter,
        Self::ModifierForMultiline,
        Self::ModifierAlways,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Enter => "Enter",
            Self::ModifierForMultiline if cfg!(target_os = "macos") => "⌘+Enter for multiline",
            Self::ModifierForMultiline => "Ctrl+Enter for multiline",
            Self::ModifierAlways if cfg!(target_os = "macos") => "⌘+Enter always",
            Self::ModifierAlways => "Ctrl+Enter always",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Enter => "Enter to send · Shift+Enter for a new line",
            Self::ModifierForMultiline if cfg!(target_os = "macos") => {
                "Enter sends one line · ⌘+Enter sends multiline · Shift+Enter adds a line"
            }
            Self::ModifierForMultiline => {
                "Enter sends one line · Ctrl+Enter sends multiline · Shift+Enter adds a line"
            }
            Self::ModifierAlways if cfg!(target_os = "macos") => {
                "⌘+Enter to send · Enter or Shift+Enter for a new line"
            }
            Self::ModifierAlways => "Ctrl+Enter to send · Enter or Shift+Enter for a new line",
        }
    }

    fn requires_modifier(self, draft: &str) -> bool {
        self == Self::ModifierAlways
            || (self == Self::ModifierForMultiline && draft.contains(['\r', '\n']))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectEnter {
    Send,
    NewLine,
    Consume,
    Propagate,
}

fn project_enter(
    shortcut: SendShortcut,
    draft: &str,
    event: &KeyDownEvent,
    composing: bool,
    locked: bool,
) -> ProjectEnter {
    let modifiers = event.keystroke.modifiers;
    if event.keystroke.key != "enter" || composing {
        return ProjectEnter::Propagate;
    }
    let count = modifiers.number_of_modifiers();
    let plain = count == 0;
    let modifier = count == 1 && modifiers.secondary();
    let shift = count == 1 && modifiers.shift;
    if !plain && !modifier && !shift {
        // Alternate/out-of-composer shortcuts are not native Send actions.
        return ProjectEnter::Propagate;
    }
    if event.is_held || locked {
        return ProjectEnter::Consume;
    }
    if shift || (plain && shortcut.requires_modifier(draft)) {
        ProjectEnter::NewLine
    } else if draft.trim().is_empty() {
        ProjectEnter::Consume
    } else {
        ProjectEnter::Send
    }
}

pub struct Composer {
    focus: FocusHandle,
    placeholder: SharedString,
    allow_empty: bool,
    multiline: bool,
    embedded_search: bool,
    file_editor: bool,
    send_shortcut: Option<SendShortcut>,
    text: String,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    history: DraftHistory,
    layout: Option<ComposerLayout>,
    first_visible_line: usize,
    display_rows: usize,
    upstream_caret: bool,
    vertical_column: Option<VerticalColumn>,
    pointer_selecting: bool,
    locked: bool,
    menu_keys: bool,
    paste_attachments: bool,
    has_attachments: bool,
    prompt_history_epoch: Option<u64>,
}

impl EventEmitter<SendRequested> for Composer {}
impl EventEmitter<MenuKey> for Composer {}

/// Clipboard content the composer hands to its owner as an attachment instead of inserting it.
#[derive(Clone, Debug)]
pub enum PastedContent {
    Image { mime: &'static str, bytes: Vec<u8> },
    Text(String),
}

impl EventEmitter<PastedContent> for Composer {}
impl EventEmitter<HistoryRequested> for Composer {}

pub(crate) const FILE_EDIT_LIMIT: usize = 128 * 1024;
pub(crate) struct FileEditRejected;
impl EventEmitter<FileEditRejected> for Composer {}

impl Composer {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_placeholder("Type a test message…", false, cx)
    }

    /// Opt in explicitly for a chat field; form inputs stay single-line.
    pub fn multiline(label: &'static str, cx: &mut Context<Self>) -> Self {
        let mut input = Self::with_placeholder(label, false, cx);
        input.multiline = true;
        input
    }

    /// A plain-text file has its own size limit and keeps Enter for newlines.
    pub(crate) fn file_editor(cx: &mut Context<Self>) -> Self {
        let mut input = Self::multiline("Empty file", cx);
        input.file_editor = true;
        input
    }

    pub fn project_chat(label: &'static str, cx: &mut Context<Self>) -> Self {
        let mut input = Self::multiline(label, cx);
        input.send_shortcut = Some(SendShortcut::Enter);
        input
    }

    pub fn send_shortcut(&self) -> SendShortcut {
        self.send_shortcut.unwrap_or_default()
    }

    pub fn set_send_shortcut(&mut self, shortcut: SendShortcut, cx: &mut Context<Self>) {
        if self.send_shortcut.is_some() && !self.locked && !self.is_composing() {
            self.send_shortcut = Some(shortcut);
            cx.notify();
        }
    }

    pub(crate) fn search(label: &'static str, cx: &mut Context<Self>) -> Self {
        let mut field = Self::with_placeholder(label, true, cx);
        field.embedded_search = true;
        field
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
            multiline: false,
            embedded_search: false,
            file_editor: false,
            send_shortcut: None,
            text: String::new(),
            anchor: 0,
            caret: 0,
            marked: None,
            history: DraftHistory::default(),
            layout: None,
            first_visible_line: 0,
            display_rows: 1,
            upstream_caret: false,
            vertical_column: None,
            pointer_selecting: false,
            locked: false,
            menu_keys: false,
            paste_attachments: false,
            has_attachments: false,
            prompt_history_epoch: None,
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

    /// While true, Up, Down, Enter, Tab and Escape go to the menu as `MenuKey` events.
    pub fn set_menu_keys(&mut self, active: bool) {
        self.menu_keys = active;
    }

    pub fn set_paste_attachments(&mut self, active: bool) {
        self.paste_attachments = active;
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Replace a byte range with the caret after it, as one undoable edit.
    pub fn replace_range(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if !self.locked && self.marked.is_none() && range.end <= self.text.len() {
            self.replace(range, text, cx);
        }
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
        self.upstream_caret = false;
        self.pointer_selecting = false;
        self.first_visible_line = 0;
        self.display_rows = 1;
        self.vertical_column = None;
        cx.notify();
    }

    /// Re-select the current Find query without replacing text or interrupting IME.
    pub fn select_for_find(&mut self, cx: &mut Context<Self>) {
        if selection_shortcut(self.locked, self.marked.is_some()) == SelectionShortcut::Edit {
            self.select_entire_draft(cx);
        }
    }

    /// Bind recall to the currently selected chat; all other editors remain opt-out.
    pub fn set_prompt_history_epoch(&mut self, epoch: Option<u64>) {
        self.prompt_history_epoch = epoch;
    }

    pub fn matches_prompt_history(&self, request: &HistoryRequested, window: &Window) -> bool {
        self.prompt_history_epoch == Some(request.epoch)
            && self.text == request.draft
            && self.caret == request.caret
            && self.is_focused(window)
            && self.prompt_history_edge(request.older)
    }

    fn prompt_history_edge(&self, older: bool) -> bool {
        if !self.multiline
            || self.locked
            || self.marked.is_some()
            || self.anchor != self.caret
            || self.pointer_selecting
            || self.text.len() > MAX_DRAFT_BYTES
        {
            return false;
        }
        let visual_row = self.layout.as_ref().map(|layout| {
            (
                layout.row_for_offset(self.caret, self.upstream_caret),
                layout.lines.len(),
            )
        });
        history_edge(visual_row, self.caret, self.text.len(), older)
    }

    fn vertical_history_or_move(&mut self, older: bool, window: &Window, cx: &mut Context<Self>) {
        let epoch = self
            .prompt_history_epoch
            .filter(|_| self.is_focused(window) && self.prompt_history_edge(older));
        // The subscriber may decline (no loaded history, a nonempty draft,
        // or a stale request). In that case preserve normal arrow movement.
        self.move_vertical(!older, false, cx);
        if let Some(epoch) = epoch {
            cx.emit(HistoryRequested {
                epoch,
                older,
                draft: self.text.clone(),
                caret: self.caret,
            });
        }
    }

    pub(crate) fn set_has_attachments(&mut self, has_attachments: bool) {
        self.has_attachments = has_attachments;
    }

    pub fn can_send(&self) -> bool {
        !self.locked && self.marked.is_none() && (self.allow_empty || self.has_attachments || !self.text.trim().is_empty())
    }

    pub fn set_pending(&mut self, pending: bool, clear: bool, cx: &mut Context<Self>) {
        self.locked = pending;
        self.pointer_selecting = false;
        if clear {
            self.text.clear();
            self.caret = 0;
            self.anchor = 0;
            self.marked = None;
            self.history = DraftHistory::default();
            self.layout = None;
            self.upstream_caret = false;
            self.first_visible_line = 0;
            self.display_rows = 1;
            self.vertical_column = None;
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
        self.move_to_row((position, false), extend, cx);
    }

    fn move_to_row(
        &mut self,
        (position, upstream): (usize, bool),
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        (self.anchor, self.caret) = moved_selection(self.anchor, position, extend);
        self.upstream_caret = upstream;
        self.vertical_column = None;
        cx.notify();
    }

    fn pointer_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window);
        self.pointer_selecting = false;
        if selection_shortcut(self.locked, self.marked.is_some()) != SelectionShortcut::Edit {
            return;
        }
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let (offset, upstream) = layout.offset_at(event.position);
        match pointer_click(self.multiline, event.modifiers.shift, event.click_count) {
            PointerClick::Caret => {
                self.move_to_row((offset, upstream), event.modifiers.shift, cx);
                self.pointer_selecting = self.multiline;
            }
            kind => {
                let line = layout.line_at(event.position.y);
                let hard = hard_lines(&self.text, true);
                let paragraph = &hard[line_index(&hard, line.bytes.start)];
                let range = match kind {
                    PointerClick::Token => {
                        let x = event.position.x - layout.origin_x;
                        let byte = line.shaped.index_for_x(x).unwrap_or(line.bytes.len());
                        token_range(
                            &self.text[paragraph.clone()],
                            line.bytes.start + byte - paragraph.start,
                        )
                        .map(|range| paragraph.start + range.start..paragraph.start + range.end)
                        .unwrap_or(offset..offset)
                    }
                    PointerClick::Line => line_selection(&self.text, paragraph.clone()),
                    PointerClick::Caret => unreachable!(),
                };
                self.move_to(range.start, false, cx);
                self.move_to(range.end, true, cx);
            }
        }
    }

    fn pointer_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pointer_selecting {
            return;
        }
        if !event.dragging()
            || !self.focus.is_focused(window)
            || selection_shortcut(self.locked, self.marked.is_some()) != SelectionShortcut::Edit
        {
            self.pointer_selecting = false;
            return;
        }
        if let Some(layout) = &self.layout {
            let target = layout.offset_at(event.position);
            if target != (self.caret, self.upstream_caret) {
                self.move_to_row(target, true, cx);
            }
        }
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
        if let Some(layout) = &self.layout {
            let row = layout.row_for_offset(self.caret, self.upstream_caret);
            let line = &layout.lines[row];
            let position = if end {
                line.bytes.end
            } else {
                line.bytes.start
            };
            self.move_to_row((position, end && line.soft_end), extend, cx);
        } else {
            self.move_to(
                line_target(&self.text, self.caret, self.multiline, end),
                extend,
                cx,
            );
        }
    }

    fn draft_edge(&mut self, end: bool, extend: bool, cx: &mut Context<Self>) {
        if self.multiline && self.take_selection_shortcut(cx) {
            self.move_to(draft_target(&self.text, end), extend, cx);
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        // Pending sends freeze text and undo history, not copying the visible draft.
        if can_select_pending_draft(self.locked, self.marked.is_some())
            || self.take_selection_shortcut(cx)
        {
            self.select_entire_draft(cx);
        }
    }

    fn select_entire_draft(&mut self, cx: &mut Context<Self>) {
        let range = entire_draft(&self.text);
        self.anchor = range.start;
        self.caret = range.end;
        self.upstream_caret = false;
        self.vertical_column = None;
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

    fn move_vertical(&mut self, down: bool, extend: bool, cx: &mut Context<Self>) {
        if !self.take_selection_shortcut(cx) {
            return;
        }
        let hard = self.layout.is_none().then(|| hard_lines(&self.text, true));
        let layout = self.layout.as_ref();
        let (current, total) = match (layout, &hard) {
            (Some(layout), _) => (
                layout.row_for_offset(self.caret, self.upstream_caret),
                layout.lines.len(),
            ),
            (_, Some(hard)) => (line_index(hard, self.caret), hard.len()),
            _ => return,
        };
        let Some(next) = adjacent_line(current, total, down) else {
            self.move_to(if down { self.text.len() } else { 0 }, extend, cx);
            return;
        };
        let row_range = layout
            .map(|layout| layout.lines[current].bytes.clone())
            .or_else(|| hard.as_ref().map(|hard| hard[current].clone()));
        let Some(row_range) = row_range else {
            return;
        };
        let column = self.vertical_column.unwrap_or_else(|| VerticalColumn {
            x: self
                .layout
                .as_ref()
                .filter(|layout| layout.shaped_range.contains(&current))
                .map(|layout| {
                    layout.lines[current]
                        .shaped
                        .x_for_index(self.caret - row_range.start)
                }),
            grapheme: self.text[row_range.start..self.caret]
                .graphemes(true)
                .count(),
        });
        let (target, upstream) = if let Some(layout) = &self.layout {
            let line = &layout.lines[next];
            let target = if let Some(x) = column.x
                && layout.shaped_range.contains(&next)
            {
                line.offset_for_x(x)
            } else {
                line.bytes.start
                    + grapheme_position(&self.text[line.bytes.clone()], column.grapheme)
            };
            (target, line.soft_end && target == line.bytes.end)
        } else {
            let Some(hard) = hard else { return };
            let line = &hard[next];
            (
                line.start + grapheme_position(&self.text[line.clone()], column.grapheme),
                false,
            )
        };
        self.move_to_row((target, upstream), extend, cx);
        self.vertical_column = Some(column);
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
        self.pointer_selecting = false;
        self.text = snapshot.text;
        self.anchor = snapshot.anchor;
        self.caret = snapshot.caret;
        self.layout = None;
        self.upstream_caret = false;
        self.vertical_column = None;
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
        self.pointer_selecting = false;
        let text = input_text(text, self.multiline);
        // A file paste must never silently replace a selection with a prefix.
        let limit = if self.file_editor { FILE_EDIT_LIMIT } else { MAX_DRAFT_BYTES };
        let room = limit.saturating_sub(self.text.len() - range.len());
        if self.file_editor && (text.len() > room || text.contains('\0')) {
            cx.emit(FileEditRejected);
            return self.caret..self.caret;
        }
        let mut bytes = room.min(text.len());
        while !text.is_char_boundary(bytes) {
            bytes -= 1;
        }
        self.text.replace_range(range.clone(), &text[..bytes]);
        let end = range.start + bytes;
        self.caret = end;
        self.anchor = end;
        self.layout = None;
        self.upstream_caret = false;
        self.vertical_column = None;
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

fn draft_target(text: &str, end: bool) -> usize {
    if end { text.len() } else { 0 }
}

fn entire_draft(text: &str) -> Range<usize> {
    0..text.len()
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

fn can_select_pending_draft(locked: bool, marked: bool) -> bool {
    locked && !marked
}

const VISIBLE_CHAT_LINES: usize = 5;

#[derive(Clone, Copy)]
struct VerticalColumn {
    x: Option<Pixels>,
    grapheme: usize,
}

struct ComposerLine {
    bytes: Range<usize>,
    soft_end: bool,
    hard_end: bool,
    shaped: ShapedLine,
}

impl ComposerLine {
    fn offset_for_x(&self, x: Pixels) -> usize {
        self.bytes.start + self.shaped.closest_index_for_x(x).min(self.bytes.len())
    }
}

struct ComposerLayout {
    lines: Vec<ComposerLine>,
    shaped_range: Range<usize>,
    bounds: Bounds<Pixels>,
    first_visible: usize,
    visible_rows: usize,
    row_height: Pixels,
    origin_x: Pixels,
}

impl ComposerLayout {
    fn visible_indices(&self) -> Range<usize> {
        self.first_visible..self.first_visible + self.visible_rows
    }

    fn row_top(&self, index: usize) -> Pixels {
        self.bounds.top() + self.row_height * (index - self.first_visible)
    }

    fn line_at(&self, y: Pixels) -> &ComposerLine {
        let row = ((y - self.bounds.top()) / self.row_height).floor() as usize;
        let index = self.first_visible + row.min(self.visible_rows - 1);
        &self.lines[index]
    }

    fn offset_at(&self, position: Point<Pixels>) -> (usize, bool) {
        let line = self.line_at(position.y);
        let byte = line.offset_for_x(position.x - self.origin_x);
        (byte, line.soft_end && byte == line.bytes.end)
    }

    fn row_for_offset(&self, byte: usize, upstream: bool) -> usize {
        row_for_offset(&self.lines, byte, upstream, |line| {
            (&line.bytes, line.soft_end)
        })
    }

    fn x_for_offset(&self, line: &ComposerLine, byte: usize) -> Pixels {
        self.origin_x + line.shaped.x_for_index(byte - line.bytes.start)
    }
}

#[derive(Debug, Eq, PartialEq)]
enum PointerClick {
    Caret,
    Token,
    Line,
}

fn pointer_click(multiline: bool, shift: bool, count: usize) -> PointerClick {
    match (multiline, shift, count) {
        (true, false, 2) => PointerClick::Token,
        (true, false, 3..) => PointerClick::Line,
        _ => PointerClick::Caret,
    }
}

fn token_range(line: &str, byte: usize) -> Option<Range<usize>> {
    // A click beyond the rendered text places the caret instead of
    // unexpectedly selecting the last word on the row.
    if byte >= line.len() {
        return None;
    }
    // UAX #29 also recognizes punctuation and whitespace fragments. Using
    // the enclosing fragment retains whole emoji/combining sequences.
    line.split_word_bound_indices().find_map(|(start, token)| {
        let end = start + token.len();
        (start <= byte && byte < end).then_some(start..end)
    })
}

fn line_selection(text: &str, line: Range<usize>) -> Range<usize> {
    // Include the hard break, if there is one, so copying/deleting the
    // selected row does the same thing even when its contents are empty.
    let end = line.end + usize::from(text.as_bytes().get(line.end) == Some(&b'\n'));
    line.start..end
}

fn input_text(text: &str, multiline: bool) -> String {
    if multiline {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.replace(['\r', '\n', '\t'], " ")
    }
}

fn hard_lines(text: &str, multiline: bool) -> Vec<Range<usize>> {
    if !multiline {
        return std::iter::once(0..text.len()).collect();
    }
    let mut start = 0;
    text.split('\n')
        .map(|line| {
            let end = start + line.len();
            let bytes = start..end;
            start = end + 1;
            bytes
        })
        .collect()
}

fn row_for_offset<T>(
    rows: &[T],
    byte: usize,
    upstream: bool,
    row: impl Fn(&T) -> (&Range<usize>, bool),
) -> usize {
    rows.partition_point(|value| {
        let (bytes, soft_end) = row(value);
        bytes.end < byte || (bytes.end == byte && soft_end && !upstream)
    })
    .min(rows.len() - 1)
}

fn wrapped_ranges(
    line: &str,
    start: usize,
    candidates: impl IntoIterator<Item = usize>,
) -> Vec<Range<usize>> {
    // A platform's glyph cluster boundary may fall inside a Unicode
    // grapheme. Keep graphemes intact, and guard against duplicate or
    // non-monotonic glyph indices from the shaping backend.
    let graphemes: Vec<_> = line.grapheme_indices(true).map(|(i, _)| i).collect();
    let mut current = 0;
    let mut ranges = Vec::new();
    for next in candidates {
        if next > current && next < line.len() && graphemes.binary_search(&next).is_ok() {
            ranges.push(start + current..start + next);
            current = next;
        }
    }
    ranges.push(start + current..start + line.len());
    ranges
}

fn line_index(lines: &[Range<usize>], byte: usize) -> usize {
    // A caret on an LF belongs to the previous line's end. The next byte
    // is the new line's start, including the empty trailing line.
    lines
        .partition_point(|line| line.end < byte)
        .min(lines.len() - 1)
}

fn first_visible_line(previous: usize, line: usize, total: usize, visible: usize) -> usize {
    let first = previous.min(total - visible);
    if line < first {
        line
    } else if line >= first + visible {
        line + 1 - visible
    } else {
        first
    }
}

fn history_edge(visual_row: Option<(usize, usize)>, caret: usize, end: usize, older: bool) -> bool {
    match visual_row {
        Some((row, total)) if row < total => {
            if older {
                row == 0
            } else {
                row + 1 == total
            }
        }
        Some(_) => false,
        None => caret == if older { 0 } else { end },
    }
}

fn adjacent_line(current: usize, total: usize, down: bool) -> Option<usize> {
    if down {
        (current + 1 < total).then_some(current + 1)
    } else {
        current.checked_sub(1)
    }
}

fn grapheme_position(line: &str, column: usize) -> usize {
    line.grapheme_indices(true)
        .nth(column)
        .map_or(line.len(), |(byte, _)| byte)
}

fn line_target(text: &str, caret: usize, multiline: bool, end: bool) -> usize {
    if !multiline {
        return if end { text.len() } else { 0 };
    }
    if end {
        text[caret..]
            .find('\n')
            .map_or(text.len(), |newline| caret + newline)
    } else {
        text[..caret].rfind('\n').map_or(0, |newline| newline + 1)
    }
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

fn clipboard_text(text: &str, multiline: bool) -> Option<&str> {
    // Match the original clipboard path; don't strip a literal U+FEFF
    // typed into the editor or appearing elsewhere in a pasted fragment.
    let text = if multiline {
        text.strip_prefix('\u{feff}').unwrap_or(text)
    } else {
        text
    };
    (!text.is_empty()).then_some(text)
}

fn shaped_chat_line(line: &str) -> SharedString {
    // Model tabs remain literal. Until visual tab stops land, a one-byte
    // display space retains byte offsets for hit testing, caret and IME.
    line.replace('\t', " ").into()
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
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = self.bytes_for_utf16(range);
        // An IME candidate window anchors to the first visible row in its
        // request, never to a box spanning unrelated rows.
        let (index, line) = if range.is_empty() {
            let index = layout.row_for_offset(
                range.start,
                range.start == self.caret && self.upstream_caret,
            );
            layout
                .visible_indices()
                .contains(&index)
                .then_some((index, &layout.lines[index]))?
        } else {
            layout.visible_indices().find_map(|index| {
                let line = &layout.lines[index];
                let content = line.bytes.end > range.start && line.bytes.start < range.end;
                let hard_end = line.hard_end && range.contains(&line.bytes.end);
                (content || hard_end).then_some((index, line))
            })?
        };
        let a = layout.x_for_offset(line, range.start.max(line.bytes.start));
        let b = layout.x_for_offset(line, range.end.min(line.bytes.end));
        let top = layout.row_top(index);
        Some(
            Bounds::from_corners(
                point(a.min(b), top),
                point(a.max(b), top + layout.row_height),
            )
            .intersect(&layout.bounds),
        )
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        layout.bounds.localize(&position)?;
        Some(
            self.text[..layout.offset_at(position).0]
                .encode_utf16()
                .count(),
        )
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = appearance::current(cx);
        let entity = cx.entity();
        let paint_entity = entity.clone();
        let extra_height = window.line_height() * (self.display_rows - 1);
        div()
            .id("test-composer")
            .key_context(if self.send_shortcut.is_some() && self.menu_keys {
                "TestComposer MultilineComposer ProjectSendShortcut MenuOpen"
            } else if self.send_shortcut.is_some() {
                "TestComposer MultilineComposer ProjectSendShortcut"
            } else if self.multiline {
                "TestComposer MultilineComposer"
            } else {
                "TestComposer"
            })
            .track_focus(&self.focus)
            .tab_stop(true)
            .flex_1()
            .min_w_0()
            .when(self.file_editor, |input| input.min_h_0())
            .when(!self.file_editor, |input| input.h(px(38.) + extra_height))
            .when(self.multiline && !self.file_editor, |input| input.flex_shrink_0())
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
            .when(self.embedded_search, |field| field.h(px(32.)).px_0().py_1()
                .text_sm().rounded_none().border_0().bg(rgba(0)))
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|input, event: &gpui::MouseDownEvent, window, cx| {
                    input.pointer_down(event, window, cx);
                }),
            )
            .on_mouse_move(
                cx.listener(|input, event: &gpui::MouseMoveEvent, window, cx| {
                    input.pointer_move(event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|input, _: &gpui::MouseUpEvent, _, _| {
                    input.pointer_selecting = false;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|input, _: &gpui::MouseUpEvent, _, _| {
                    input.pointer_selecting = false;
                }),
            )
            .on_key_down(cx.listener(|input, event: &KeyDownEvent, window, cx| {
                if input.menu_keys
                    && !input.is_composing()
                    && !event.is_held
                    && input.is_focused(window)
                    && let Some(key) = MenuKey::from_event(event)
                {
                    cx.emit(key);
                    cx.stop_propagation();
                    return;
                }
                let Some(shortcut) = input.send_shortcut else {
                    return;
                };
                if !input.is_focused(window) {
                    return;
                }
                match project_enter(
                    shortcut,
                    if input.has_attachments && input.text.trim().is_empty() { "attachment" } else { &input.text },
                    event,
                    input.is_composing(),
                    input.locked,
                ) {
                    ProjectEnter::Propagate => return,
                    ProjectEnter::Consume => {}
                    ProjectEnter::Send => cx.emit(SendRequested),
                    ProjectEnter::NewLine => input.replace(input.selection(), "\n", cx),
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|input, _: &Submit, _, cx| {
                if input.file_editor && input.take_selection_shortcut(cx) {
                    input.replace(input.selection(), "\n", cx);
                } else if !input.file_editor && input.can_send() {
                    cx.emit(SendRequested);
                } else if input.marked.is_some() {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|input, _: &NewLine, _, cx| {
                if input.multiline && input.take_selection_shortcut(cx) {
                    input.replace(input.selection(), "\n", cx);
                }
            }))
            .on_action(cx.listener(|input, _: &Up, window, cx| {
                input.vertical_history_or_move(true, window, cx);
            }))
            .on_action(cx.listener(|input, _: &Down, window, cx| {
                input.vertical_history_or_move(false, window, cx);
            }))
            .on_action(
                cx.listener(|input, _: &SelectUp, _, cx| input.move_vertical(false, true, cx)),
            )
            .on_action(
                cx.listener(|input, _: &SelectDown, _, cx| input.move_vertical(true, true, cx)),
            )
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
            .on_action(
                cx.listener(|input, _: &DraftStart, _, cx| input.draft_edge(false, false, cx)),
            )
            .on_action(cx.listener(|input, _: &DraftEnd, _, cx| input.draft_edge(true, false, cx)))
            .on_action(
                cx.listener(|input, _: &SelectDraftStart, _, cx| input.draft_edge(false, true, cx)),
            )
            .on_action(
                cx.listener(|input, _: &SelectDraftEnd, _, cx| input.draft_edge(true, true, cx)),
            )
            .on_action(cx.listener(|input, _: &SelectAll, _, cx| input.select_all(cx)))
            .on_action(cx.listener(|input, _: &Backspace, _, cx| input.erase(false, cx)))
            .on_action(cx.listener(|input, _: &Delete, _, cx| input.erase(true, cx)))
            .on_action(cx.listener(|input, _: &Copy, _, cx| input.copy(false, cx)))
            .on_action(cx.listener(|input, _: &Cut, _, cx| input.copy(true, cx)))
            .on_action(cx.listener(|input, _: &Undo, _, cx| input.history_step(false, cx)))
            .on_action(cx.listener(|input, _: &Redo, _, cx| input.history_step(true, cx)))
            .on_action(cx.listener(|input, _: &PastePlain, window, cx| {
                if input.take_selection_shortcut(cx)
                    && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && let Some(text) = clipboard_text(&text, input.multiline)
                {
                    input.replace_text_in_range(None, text, window, cx);
                }
            }))
            .on_action(cx.listener(|input, _: &Paste, window, cx| {
                if !input.take_selection_shortcut(cx) {
                    return;
                }
                if input.paste_attachments
                    && let Some(item) = cx.read_from_clipboard()
                {
                    let image = item.entries().iter().find_map(|entry| match entry {
                        gpui::ClipboardEntry::Image(image) => {
                            Some((image.format.mime_type(), image.bytes.clone()))
                        }
                        _ => None,
                    });
                    if let Some((mime, bytes)) = image {
                        cx.emit(PastedContent::Image { mime, bytes });
                        return;
                    }
                    if let Some(text) = item.text() {
                        let selected = input.selection();
                        let exceeds = input.text.chars().count() - input.text[selected].chars().count()
                            + text.chars().count()
                            > crate::app::logic::attachments::MAX_INPUT_CHARS;
                        if crate::app::logic::attachments::pasted_text_disposition(&text, true, exceeds)
                            == crate::app::logic::attachments::PasteDisposition::Attachment
                        {
                            cx.emit(PastedContent::Text(text));
                            return;
                        }
                    }
                }
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && let Some(text) = clipboard_text(&text, input.multiline)
                {
                    input.replace_text_in_range(None, text, window, cx);
                }
            }))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let input = entity.read(cx);
                        let style = window.text_style();
                        let font_size = style.font_size.to_pixels(window.rem_size());
                        let font = style.font();
                        let run_for = |text: &str, placeholder| TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: if placeholder {
                                rgb(palette.muted).into()
                            } else {
                                style.color
                            },
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let mut ranges = Vec::new();
                        for hard in hard_lines(&input.text, input.multiline) {
                            let content = &input.text[hard.clone()];
                            let mut soft = if input.multiline && !content.is_empty() {
                                let text = shaped_chat_line(content);
                                let run = run_for(text.as_ref(), false);
                                let lines = window.text_system().shape_text(
                                    text,
                                    font_size,
                                    &[run],
                                    Some((bounds.size.width - px(2.)).max(px(1.))),
                                    None,
                                );
                                let candidates = lines
                                    .as_ref()
                                    .ok()
                                    .and_then(|lines| lines.first())
                                    .into_iter()
                                    .flat_map(|line| {
                                        line.wrap_boundaries().iter().map(|boundary| {
                                            line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix]
                                                .index
                                        })
                                    });
                                wrapped_ranges(content, hard.start, candidates)
                            } else {
                                std::iter::once(hard.clone()).collect()
                            };
                            let last = soft.len() - 1;
                            ranges.extend(soft.drain(..).enumerate().map(|(i, bytes)| {
                                let soft_end = i < last;
                                let hard_end = !soft_end
                                    && input.text.as_bytes().get(bytes.end) == Some(&b'\n');
                                (bytes, soft_end, hard_end)
                            }));
                        }
                        let active_line = row_for_offset(
                            &ranges,
                            input.caret,
                            input.upstream_caret,
                            |(bytes, soft_end, _)| (bytes, *soft_end),
                        );
                        let desired_rows = if input.file_editor {
                            (bounds.size.height / window.line_height()).floor().max(1.) as usize
                        } else {
                            ranges.len().min(VISIBLE_CHAT_LINES)
                        }.min(ranges.len());
                        // The outer height changes next frame. Until then, follow
                        // the caret and expose hit/IME bounds only for allocated rows.
                        let visible_rows = desired_rows.min(input.display_rows);
                        let first_visible = first_visible_line(
                            input.first_visible_line,
                            active_line,
                            ranges.len(),
                            visible_rows,
                        );
                        // Shape the viewport and one adjacent row in each
                        // direction for vertical navigation. Keep only byte
                        // ranges for the rest of a large pasted draft.
                        let shaped_range = first_visible.saturating_sub(1)
                            ..(first_visible + visible_rows + 1).min(ranges.len());
                        let lines: Vec<_> = ranges
                            .into_iter()
                            .enumerate()
                            .map(|(index, (bytes, soft_end, hard_end))| {
                                if !shaped_range.contains(&index) {
                                    return ComposerLine {
                                        bytes,
                                        soft_end,
                                        hard_end,
                                        shaped: ShapedLine::default(),
                                    };
                                }
                                let text: SharedString = if input.text.is_empty() {
                                    input.placeholder.clone()
                                } else if input.multiline {
                                    shaped_chat_line(&input.text[bytes.clone()])
                                } else {
                                    input_text(&input.text[bytes.clone()], false).into()
                                };
                                let shaped = if text.is_empty() {
                                    ShapedLine::default()
                                } else {
                                    let run = run_for(text.as_ref(), input.text.is_empty());
                                    window
                                        .text_system()
                                        .shape_line(text, font_size, &[run], None)
                                };
                                ComposerLine {
                                    bytes,
                                    soft_end,
                                    hard_end,
                                    shaped,
                                }
                            })
                            .collect();
                        let caret_x = lines[active_line]
                            .shaped
                            .x_for_index(input.caret - lines[active_line].bytes.start);
                        let scroll = (caret_x - bounds.size.width + px(2.)).max(px(0.));
                        // Keep normal line height on the first frame after wrapping
                        // changes. The next frame adjusts the outer composer height.
                        let row_height = if input.multiline {
                            window.line_height()
                        } else {
                            bounds.size.height
                        };
                        let layout = ComposerLayout {
                            lines,
                            shaped_range,
                            bounds,
                            first_visible,
                            visible_rows,
                            row_height,
                            origin_x: bounds.left() - scroll,
                        };
                        (
                            layout,
                            input.selection(),
                            input.caret,
                            active_line,
                            input.focus.clone(),
                            desired_rows,
                        )
                    },
                    move |bounds,
                          (layout, selected, caret, active_line, focus, desired_rows),
                          window,
                          cx| {
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, paint_entity.clone()),
                            cx,
                        );
                        let focused = focus.is_focused(window);
                        for index in layout.visible_indices() {
                            let line = &layout.lines[index];
                            let top = layout.row_top(index);
                            let origin = point(layout.origin_x, top);
                            if focused && !selected.is_empty() {
                                let start = selected.start.max(line.bytes.start);
                                let end = selected.end.min(line.bytes.end);
                                let newline_selected =
                                    line.hard_end && selected.contains(&line.bytes.end);
                                if start < end || newline_selected {
                                    let a = layout.x_for_offset(line, start);
                                    let b = layout.x_for_offset(line, end);
                                    window.paint_quad(fill(
                                        Bounds::from_corners(
                                            point(a.min(b), top),
                                            point(
                                                a.max(b)
                                                    + if newline_selected {
                                                        px(4.)
                                                    } else {
                                                        px(0.)
                                                    },
                                                top + layout.row_height,
                                            ),
                                        ),
                                        rgba(palette.selection_rgba),
                                    ));
                                }
                            }
                            let _ = line.shaped.paint(origin, window.line_height(), window, cx);
                            if focused && index == active_line && selected.is_empty() {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(layout.x_for_offset(line, caret), top),
                                        size(px(1.), layout.row_height),
                                    ),
                                    rgb(palette.foreground),
                                ));
                            }
                        }
                        let resize = paint_entity.update(cx, |input, _| {
                            let resize = input.display_rows != desired_rows;
                            input.display_rows = desired_rows;
                            input.first_visible_line = layout.first_visible;
                            input.layout = Some(layout);
                            resize
                        });
                        if resize {
                            let entity = paint_entity.downgrade();
                            window.on_next_frame(move |_, cx| {
                                let _ = entity.update(cx, |_, cx| cx.notify());
                            });
                        }
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_send_shortcut_preserves_logical_lines_ime_and_modifier_scope() {
        use super::{ProjectEnter as Result, SendShortcut as Mode, project_enter};
        use gpui::{KeyDownEvent, Keystroke, Modifiers};

        let event = |key: &str, modifiers, is_held| KeyDownEvent {
            keystroke: Keystroke {
                modifiers,
                key: key.into(),
                key_char: None,
            },
            is_held,
        };
        let plain = event("enter", Modifiers::default(), false);
        let secondary = Modifiers {
            control: !cfg!(target_os = "macos"),
            platform: cfg!(target_os = "macos"),
            ..Modifiers::default()
        };
        let modified = event("enter", secondary, false);
        let shift = event(
            "enter",
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            false,
        );
        assert_eq!(Mode::default(), Mode::Enter);
        for (mode, draft, plain_decision) in [
            (Mode::Enter, "one line", Result::Send),
            (Mode::Enter, "two\nlines", Result::Send),
            (
                Mode::ModifierForMultiline,
                "visually wrapped text",
                Result::Send,
            ),
            (Mode::ModifierForMultiline, "two\nlines", Result::NewLine),
            (Mode::ModifierForMultiline, "two\rlines", Result::NewLine),
            (Mode::ModifierAlways, "one line", Result::NewLine),
        ] {
            assert_eq!(
                project_enter(mode, draft, &plain, false, false),
                plain_decision
            );
            assert_eq!(
                project_enter(mode, draft, &modified, false, false),
                Result::Send
            );
            assert_eq!(
                project_enter(mode, draft, &shift, false, false),
                Result::NewLine
            );
            assert_eq!(
                project_enter(mode, draft, &plain, true, false),
                Result::Propagate
            );
            assert_eq!(
                project_enter(mode, draft, &modified, false, true),
                Result::Consume
            );
        }
        assert_eq!(
            project_enter(Mode::Enter, " ", &plain, false, false),
            Result::Consume
        );
        assert_eq!(
            project_enter(Mode::ModifierAlways, "", &plain, false, false),
            Result::NewLine
        );
        assert_eq!(
            project_enter(
                Mode::Enter,
                "draft",
                &event("enter", secondary, true),
                false,
                false
            ),
            Result::Consume
        );
        for modifiers in [
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            Modifiers {
                shift: true,
                ..secondary
            },
            Modifiers {
                control: true,
                platform: true,
                ..Modifiers::default()
            },
            Modifiers {
                function: true,
                ..Modifiers::default()
            },
        ] {
            assert_eq!(
                project_enter(
                    Mode::Enter,
                    "draft",
                    &event("enter", modifiers, false),
                    false,
                    false
                ),
                Result::Propagate
            );
        }
        assert_eq!(
            project_enter(
                Mode::Enter,
                "draft",
                &event("a", secondary, false),
                false,
                false
            ),
            Result::Propagate
        );
    }

    use super::{
        DRAFT_HISTORY_LIMIT, DraftHistory, DraftSnapshot, PointerClick, SelectionShortcut,
        adjacent_line, can_select_pending_draft, clipboard_text, draft_target, entire_draft,
        first_visible_line, from_utf16, grapheme_position, hard_lines, history_edge, input_text,
        line_index, line_selection, line_target, moved_selection, pointer_click, row_for_offset,
        selection_shortcut, shaped_chat_line, token_range, word_target, wrapped_ranges,
    };

    #[test]
    fn history_edges_follow_wrapped_visual_rows_and_safe_pre_layout_bounds() {
        assert!(history_edge(Some((0, 3)), 3, 12, true));
        assert!(!history_edge(Some((0, 3)), 3, 12, false));
        assert!(!history_edge(Some((1, 3)), 7, 12, true));
        assert!(!history_edge(Some((1, 3)), 7, 12, false));
        assert!(history_edge(Some((2, 3)), 10, 12, false));
        assert!(history_edge(Some((0, 1)), 4, 12, true));
        assert!(history_edge(Some((0, 1)), 4, 12, false));
        assert!(!history_edge(Some((0, 0)), 0, 0, true));
        assert!(history_edge(None, 0, 12, true));
        assert!(!history_edge(None, 3, 12, true));
        assert!(history_edge(None, 12, 12, false));
        assert!(!history_edge(None, 11, 12, false));
    }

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
    fn pointer_clicks_leave_forms_and_shift_in_caret_mode() {
        assert_eq!(pointer_click(false, false, 2), PointerClick::Caret);
        assert_eq!(pointer_click(true, true, 2), PointerClick::Caret);
        assert_eq!(pointer_click(true, false, 1), PointerClick::Caret);
        assert_eq!(pointer_click(true, false, 2), PointerClick::Token);
        assert_eq!(pointer_click(true, false, 3), PointerClick::Line);
    }

    #[test]
    fn pointer_token_selection_preserves_combining_and_emoji_fragments() {
        let line = "cafe\u{301}, 👩‍💻";
        let accents = line.find('\u{301}').unwrap();
        let emoji = line.find('👩').unwrap();
        assert_eq!(&line[token_range(line, accents).unwrap()], "cafe\u{301}");
        assert_eq!(&line[token_range(line, emoji).unwrap()], "👩‍💻");
        assert_eq!(
            &line[token_range(line, line.find(',').unwrap()).unwrap()],
            ","
        );
        assert_eq!(token_range(line, line.len()), None);
        assert_eq!(token_range("", 0), None);
    }

    #[test]
    fn pointer_line_selection_includes_hard_break_but_not_next_word() {
        let text = "é\n\n😀";
        assert_eq!(&text[line_selection(text, 0..2)], "é\n");
        assert_eq!(&text[line_selection(text, 3..3)], "\n");
        assert_eq!(&text[line_selection(text, 4..8)], "😀");
        let text = "\n";
        assert_eq!(line_selection(text, 1..1), 1..1);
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
            let target = line_target(text, anchor, false, end);
            assert_eq!(target, expected);
            assert!(text.is_char_boundary(target));
            assert_eq!(moved_selection(anchor, target, false), (target, target));
            assert_eq!(moved_selection(anchor, target, true), (anchor, target));
        }
        assert_eq!(line_target("", 0, false, true), 0);
    }

    #[test]
    fn whole_draft_navigation_crosses_hard_lines_and_preserves_selection_anchor() {
        let text = "a🦀\nनमस्ते\n";
        let anchor = text.find('न').unwrap();
        let start = draft_target(text, false);
        let end = draft_target(text, true);

        assert_eq!((start, end), (0, text.len()));
        assert!(text.is_char_boundary(anchor));
        assert_eq!(moved_selection(anchor, start, true), (anchor, start));
        assert_eq!(moved_selection(anchor, end, true), (anchor, end));
        assert_eq!(moved_selection(anchor, end, false), (end, end));
        assert_eq!(draft_target("", true), 0);
        assert_ne!(line_target(text, anchor, true, false), start);
        assert_ne!(line_target(text, anchor, true, true), end);
    }

    #[test]
    fn hard_lines_keep_utf8_offsets_and_trailing_empty_line() {
        let text = "ét\n\n😀\n";
        let lines = hard_lines(text, true);
        assert_eq!(lines, vec![0..3, 4..4, 5..9, 10..10]);
        assert_eq!(hard_lines(text, false), vec![0..text.len()]);
        assert_eq!(line_index(&lines, 3), 0);
        assert_eq!(line_index(&lines, 4), 1);
        assert_eq!(line_index(&lines, 5), 2);
        assert_eq!(line_index(&lines, 10), 3);
        assert_eq!(line_target(text, 9, true, false), 5);
        assert_eq!(line_target(text, 5, true, true), 9);
        assert_eq!(line_target(text, 4, true, false), 4);
        assert_eq!(line_target(text, 10, true, true), 10);
    }

    #[test]
    fn chat_paste_normalizes_line_endings_but_forms_remain_single_line() {
        assert_eq!(input_text("a\r\n😀\rb\tc\n", true), "a\n😀\nb\tc\n");
        assert_eq!(input_text("a\r\n😀\rb\tc\n", false), "a  😀 b c ");
    }

    #[test]
    fn plain_chat_paste_preserves_indentation_and_strips_only_the_clipboard_bom() {
        let original = "\u{feff}  \tprint(🦀)\r\n\t行\u{feff}末\r";
        let draft = input_text(clipboard_text(original, true).unwrap(), true);
        assert_eq!(draft, "  \tprint(🦀)\n\t行\u{feff}末\n");
        let line = &draft[..draft.find('\n').unwrap()];
        let shaped = shaped_chat_line(line);
        assert_eq!(shaped.as_ref(), "   print(🦀)");
        assert_eq!(shaped.len(), line.len());
        assert_eq!(shaped.find('🦀'), line.find('🦀'));
        assert_eq!(clipboard_text("\u{feff}", true), None);
        assert_eq!(clipboard_text("", true), None);
        assert_eq!(clipboard_text("\u{feff}", false), Some("\u{feff}"));
        assert_eq!(input_text("\u{feff}typed", true), "\u{feff}typed");
    }

    #[test]
    fn vertical_viewport_follows_caret_without_repositioning_visible_rows() {
        assert_eq!(first_visible_line(0, 5, 9, 5), 1);
        assert_eq!(first_visible_line(1, 4, 9, 5), 1);
        assert_eq!(first_visible_line(1, 0, 9, 5), 0);
        assert_eq!(first_visible_line(4, 2, 3, 3), 0);
        assert_eq!(adjacent_line(0, 3, false), None);
        assert_eq!(adjacent_line(2, 3, true), None);
        assert_eq!(adjacent_line(2, 3, false), Some(1));
    }

    #[test]
    fn vertical_fallback_counts_graphemes_and_clamps_short_lines() {
        let line = "a👩‍💻é";
        assert_eq!(grapheme_position(line, 2), "a👩‍💻".len());
        assert_eq!(grapheme_position(line, 5), line.len());
        assert_eq!(grapheme_position("", 5), 0);
    }

    #[test]
    fn pending_select_all_allows_only_read_only_selection_without_ime() {
        assert!(can_select_pending_draft(true, false));
        for (locked, marked) in [(true, true), (false, true), (false, false)] {
            assert!(!can_select_pending_draft(locked, marked));
        }
        assert_eq!(selection_shortcut(true, false), SelectionShortcut::Locked);
        let draft = "Do not mutate café 👩‍💻";
        assert_eq!(&draft[entire_draft(draft)], draft);
    }

    #[test]
    fn selection_shortcuts_respect_marked_ime_and_read_only_state() {
        assert_eq!(selection_shortcut(false, false), SelectionShortcut::Edit);
        assert_eq!(selection_shortcut(false, true), SelectionShortcut::Ime);
        assert_eq!(selection_shortcut(true, false), SelectionShortcut::Locked);
        assert_eq!(selection_shortcut(true, true), SelectionShortcut::Locked);
    }

    #[test]
    fn find_selection_replaces_an_entire_unicode_query() {
        let mut query = "cafe\u{301}/👩‍💻/東京".to_owned();
        let selection = entire_draft(&query);
        assert_eq!(&query[selection.clone()], "cafe\u{301}/👩‍💻/東京");
        query.replace_range(selection, "édition.rs");
        assert_eq!(query, "édition.rs");
        assert_eq!(entire_draft(""), 0..0);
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
    fn soft_wrap_ranges_reject_split_graphemes_duplicate_and_reversed_offsets() {
        let line = "Aé👩‍💻B";
        let b = line.len() - 1;
        let ranges = wrapped_ranges(line, 10, [0, 1, 2, 4, 5, 8, b, 4, b, line.len()]);
        assert_eq!(
            ranges,
            [10..11, 11..14, 14..10 + b, 10 + b..10 + line.len()]
        );
        let rebuilt: String = ranges
            .iter()
            .map(|row| &line[row.start - 10..row.end - 10])
            .collect();
        assert_eq!(rebuilt, line);
    }

    #[test]
    fn soft_wrap_boundary_affinity_does_not_create_or_consume_hard_breaks() {
        let visual = [(0..2, true), (2..4, false), (5..5, false)];
        let row = |byte, upstream| {
            row_for_offset(&visual, byte, upstream, |(bytes, soft)| (bytes, *soft))
        };
        assert_eq!(row(2, true), 0);
        assert_eq!(row(2, false), 1);
        assert_eq!(row(4, true), 1);
        assert_eq!(row(4, false), 1);
        assert_eq!(row(5, false), 2);
    }

    #[test]
    fn offsets_never_split_a_utf8_character() {
        for (units, bytes) in [(0, 0), (1, 1), (2, 1), (3, 5), (4, 6), (100, 6)] {
            assert_eq!(from_utf16("a😀b", units), bytes);
        }
    }
}
