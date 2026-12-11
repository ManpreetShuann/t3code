//! A terminal tab: the server's PTY session drawn as a grid of text.
//!
//! The stream, screen and request shapes live in `terminal_session` and `vt`;
//! this entity owns the attach task, turns keystrokes into writes, measures
//! the cell grid against its bounds, and paints rows.

use std::{cell::Cell, rc::Rc};

use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Font, FontStyle, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Render, SharedString, StrikethroughStyle, Styled, StyledText, Task,
    TextRun, UnderlineStyle, Window, canvas, div, px, rgba,
};

use crate::{
    app::theme::{self, METRICS},
    live::store::LiveStore,
    rpc::StreamEvent,
};

use super::{
    style,
    term_keys::{self, Mods},
    term_select::Selection,
    terminal_session::{self, FONT_SIZE, Segment, Session, Status},
};

const LINE_HEIGHT: f32 = FONT_SIZE * 1.25;

pub(crate) struct Terminal {
    store: gpui::Entity<LiveStore>,
    thread_id: String,
    terminal_id: String,
    cwd: String,
    session: Session,
    focus: FocusHandle,
    attach: Option<Task<()>>,
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    selection: Option<Selection>,
    cell_width: Option<f32>,
    scrolled: usize,
}

impl Terminal {
    pub(crate) fn new(store: gpui::Entity<LiveStore>, thread_id: String, terminal_id: String, cwd: String, cx: &mut Context<Self>) -> Self {
        let mut terminal = Self {
            store,
            thread_id,
            terminal_id,
            cwd,
            session: Session::new(terminal_session::DEFAULT_COLS, terminal_session::DEFAULT_ROWS),
            focus: cx.focus_handle(),
            attach: None,
            area: Rc::new(Cell::new(None)),
            selection: None,
            cell_width: None,
            scrolled: 0,
        };
        terminal.attach(cx);
        terminal
    }

    pub(crate) fn terminal_id(&self) -> &str {
        &self.terminal_id
    }

    pub(crate) fn status(&self) -> &Status {
        &self.session.status
    }

    pub(crate) fn label(&self) -> &str {
        &self.session.label
    }

    pub(crate) fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub(crate) fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    /// Ends the PTY on the server and drops the stream.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if let Some(client) = self.store.read(cx).client() {
            let _ = client.request("terminal.close", terminal_session::close_payload(&self.thread_id, &self.terminal_id));
        }
        self.attach = None;
    }

    fn attach(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.store.read(cx).client() else {
            self.session.status = Status::Failed("The server is not connected.".into());
            return;
        };
        let (cols, rows) = self.session.screen.size();
        let payload = terminal_session::attach_payload(&self.thread_id, &self.terminal_id, &self.cwd, cols, rows);
        let subscription = client.stream("terminal.attach", payload);
        self.session.status = Status::Connecting;
        self.attach = Some(cx.spawn(async move |this, cx| {
            loop {
                match subscription.next().await {
                    StreamEvent::Chunk(event) => {
                        let alive = this.update(cx, |view, cx| {
                            if view.session.apply(&event) {
                                view.selection = None;
                                cx.notify();
                            }
                        });
                        if alive.is_err() {
                            break;
                        }
                    }
                    StreamEvent::End(end) => {
                        let _ = this.update(cx, |view, cx| {
                            if matches!(view.session.status, Status::Connecting | Status::Running) {
                                view.session.status = match end {
                                    Err(error) => Status::Failed(error.message()),
                                    Ok(()) => Status::Closed,
                                };
                            }
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        }));
    }

    fn send(&self, data: &str, cx: &Context<Self>) {
        if !matches!(self.session.status, Status::Running | Status::Connecting) {
            return;
        }
        let Some(client) = self.store.read(cx).client() else { return };
        for chunk in terminal_session::write_chunks(data) {
            let _ = client.request("terminal.write", terminal_session::write_payload(&self.thread_id, &self.terminal_id, chunk));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let pasting = keystroke.key == "v" && (modifiers.platform || (modifiers.control && modifiers.shift));
        if pasting {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.send(&term_keys::paste(&text, self.session.bracketed_paste), cx);
                self.scrolled = 0;
                cx.notify();
            }
            return;
        }
        let copying = keystroke.key == "c" && (modifiers.platform || (modifiers.control && modifiers.shift));
        if copying {
            if let Some(selection) = self.selection.filter(|selection| !selection.is_empty()) {
                cx.write_to_clipboard(ClipboardItem::new_string(selection.text(&self.session.screen)));
            }
            return;
        }
        let mods = Mods { control: modifiers.control, alt: modifiers.alt, shift: modifiers.shift, platform: modifiers.platform };
        if let Some(bytes) = term_keys::encode(&keystroke.key, keystroke.key_char.as_deref(), mods, self.session.screen.application_cursor_keys()) {
            self.send(&bytes, cx);
            self.selection = None;
            if self.scrolled != 0 {
                self.scrolled = 0;
                cx.notify();
            }
            cx.stop_propagation();
        }
    }

    /// The absolute cell under a window position.
    fn cell_at(&self, position: gpui::Point<Pixels>) -> Option<(usize, usize)> {
        let area = self.area.get()?;
        let width = self.cell_width?;
        let (cols, rows) = self.session.screen.size();
        let x = (f32::from(position.x - area.origin.x) / width).floor().clamp(0., (cols - 1) as f32) as usize;
        let y = (f32::from(position.y - area.origin.y) / LINE_HEIGHT).floor().clamp(0., (rows - 1) as f32) as usize;
        let first = self.session.screen.scrollback_len() - self.scrolled.min(self.session.screen.scrollback_len());
        Some((first + y, x))
    }

    /// Fits the grid to the measured area and tells the server when it changed.
    fn fit(&mut self, window: &Window, mono: &SharedString, cx: &mut Context<Self>) {
        let width = *self.cell_width.get_or_insert_with(|| {
            let font = Font { family: mono.clone(), features: Default::default(), fallbacks: None, weight: FontWeight::NORMAL, style: FontStyle::Normal };
            let system = window.text_system();
            let id = system.resolve_font(&font);
            system.advance(id, px(FONT_SIZE), 'm').map_or(FONT_SIZE * 0.6, |size| f32::from(size.width))
        });
        let Some(area) = self.area.get() else { return };
        let cols = ((f32::from(area.size.width) / width).floor() as usize).clamp(2, 1000);
        let rows = ((f32::from(area.size.height) / LINE_HEIGHT).floor() as usize).clamp(1, 500);
        if (cols, rows) == self.session.screen.size() {
            return;
        }
        self.session.screen.resize(cols, rows);
        if let Some(client) = self.store.read(cx).client() {
            let _ = client.request("terminal.resize", terminal_session::resize_payload(&self.thread_id, &self.terminal_id, cols, rows));
        }
    }
}

fn run_for(segment: &Segment, font: &Font) -> TextRun {
    let color = rgba(segment.fg);
    TextRun {
        len: segment.text.len(),
        font: Font {
            weight: if segment.bold { FontWeight::BOLD } else { FontWeight::NORMAL },
            style: if segment.italic { FontStyle::Italic } else { FontStyle::Normal },
            ..font.clone()
        },
        color: color.into(),
        background_color: segment.bg.map(|bg| rgba(bg).into()),
        underline: segment.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(color.into()), wavy: false }),
        strikethrough: segment.strike.then(|| StrikethroughStyle { thickness: px(1.), color: Some(color.into()) }),
    }
}

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::current(cx);
        let fonts = style::fonts(cx);
        self.fit(window, &fonts.mono, cx);
        let dark = style::is_dark(&theme);
        let focused = self.focus.is_focused(window);
        let font = Font { family: fonts.mono.clone(), features: Default::default(), fallbacks: None, weight: FontWeight::NORMAL, style: FontStyle::Normal };

        let screen = &self.session.screen;
        let (_, rows) = screen.size();
        let total = screen.scrollback_len() + rows;
        let scrolled = self.scrolled.min(screen.scrollback_len());
        let first = total - rows - scrolled;
        let cursor = (scrolled == 0 && focused && screen.cursor_visible()).then(|| screen.cursor());
        let lines: Vec<AnyElement> = (first..first + rows)
            .filter_map(|index| screen.row_at(index).map(|row| (index, row)))
            .map(|(index, row)| {
                let cursor_col = cursor.and_then(|(x, y)| (index == screen.scrollback_len() + y).then_some(x));
                let selected = self.selection.and_then(|selection| selection.span(index, row.len()));
                let segments = terminal_session::segments_with(row, cursor_col, selected, theme.foreground, theme.background, dark);
                let text: String = segments.iter().map(|segment| segment.text.as_str()).collect();
                let runs: Vec<TextRun> = segments.iter().map(|segment| run_for(segment, &font)).collect();
                let line = div().h(px(LINE_HEIGHT)).w_full().whitespace_nowrap().overflow_hidden();
                if text.is_empty() {
                    line.into_any_element()
                } else {
                    line.child(StyledText::new(SharedString::from(text)).with_runs(runs)).into_any_element()
                }
            })
            .collect();

        let notice = match &self.session.status {
            Status::Exited(code) => Some(match code {
                Some(code) => format!("Process exited with code {code}"),
                None => "Process exited".to_owned(),
            }),
            Status::Closed => Some("Terminal closed".to_owned()),
            Status::Failed(message) => Some(message.clone()),
            Status::Connecting | Status::Running => None,
        };
        let area = self.area.clone();
        let weak = cx.weak_entity();
        div()
            .id(SharedString::from(format!("terminal-{}", self.terminal_id)))
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| view.key_down(event, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|view, event: &MouseDownEvent, window, cx| {
                window.focus(&view.focus);
                view.selection = view.cell_at(event.position).map(Selection::start);
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                if let (Some(at), Some(selection)) = (view.cell_at(event.position), view.selection.as_mut()) {
                    selection.extend(at);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|view, _: &MouseUpEvent, _, cx| {
                if view.selection.is_some_and(|selection| selection.is_empty()) {
                    view.selection = None;
                    cx.notify();
                }
            }))
            .on_scroll_wheel(cx.listener(|view, event: &gpui::ScrollWheelEvent, _, cx| {
                let lines = f32::from(event.delta.pixel_delta(px(LINE_HEIGHT)).y) / LINE_HEIGHT;
                let max = view.session.screen.scrollback_len();
                view.scrolled = (view.scrolled as f32 + lines).round().clamp(0., max as f32) as usize;
                cx.notify();
            }))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .bg(rgba(theme.background))
            .text_color(rgba(theme.foreground))
            .font_family(fonts.mono.clone())
            .text_size(px(FONT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .px(px(8.))
            .py(px(4.))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(canvas(move |bounds: Bounds<Pixels>, window, _| {
                        if area.replace(Some(bounds)).is_none_or(|before| before.size != bounds.size) {
                            window.on_next_frame(move |_, cx| {
                                let _ = weak.update(cx, |_, cx| cx.notify());
                            });
                        }
                    }, |_, _, _, _| {}).absolute().size_full())
                    .child(div().absolute().top_0().left_0().right_0().flex().flex_col().children(lines)),
            )
            .children(notice.map(|notice| {
                div()
                    .pt(px(4.))
                    .text_size(px(METRICS.text_xs))
                    .text_color(rgba(theme.muted_foreground))
                    .child(notice)
            }))
    }
}
