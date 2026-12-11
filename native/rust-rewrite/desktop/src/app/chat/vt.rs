//! A terminal screen fed by the server's `terminal.attach` output.
//!
//! This is the subset of xterm a shell session needs: printing with wrap,
//! the C0 controls, cursor movement and addressing, erase, insert and delete
//! of lines and characters, scroll regions, SGR colours (16, 256 and true
//! colour), save and restore of the cursor, the alternate screen, and
//! scrollback. Sequences it does not draw (OSC titles, mouse and bracketed
//! paste modes, charsets) are parsed and dropped so they never print.

use std::collections::VecDeque;

pub(crate) const SCROLLBACK_ROWS: usize = 2_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Pen {
    pub(crate) fg: Color,
    pub(crate) bg: Color,
    pub(crate) bold: bool,
    pub(crate) dim: bool,
    pub(crate) italic: bool,
    pub(crate) underline: bool,
    pub(crate) inverse: bool,
    pub(crate) strike: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Cell {
    pub(crate) ch: char,
    pub(crate) pen: Pen,
}

impl Cell {
    const BLANK: Self = Self { ch: ' ', pen: Pen { fg: Color::Default, bg: Color::Default, bold: false, dim: false, italic: false, underline: false, inverse: false, strike: false } };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Parse {
    Ground,
    Escape,
    /// ESC plus an intermediate byte (charset selection and the like) waiting for its final byte.
    Intermediate,
    Csi,
    Osc,
    OscEscape,
    /// DCS, SOS, PM and APC strings, dropped to their terminator.
    String,
    StringEscape,
}

#[derive(Clone)]
struct Saved {
    x: usize,
    y: usize,
    pen: Pen,
}

pub(crate) struct Screen {
    cols: usize,
    rows: usize,
    grid: Vec<Vec<Cell>>,
    scrollback: VecDeque<Vec<Cell>>,
    x: usize,
    y: usize,
    pen: Pen,
    wrap_pending: bool,
    top: usize,
    bottom: usize,
    saved: Option<Saved>,
    primary: Option<(Vec<Vec<Cell>>, VecDeque<Vec<Cell>>, Option<Saved>)>,
    cursor_visible: bool,
    application_cursor_keys: bool,
    bracketed_paste: bool,
    parse: Parse,
    params: String,
    private: bool,
}

fn blank_row(cols: usize) -> Vec<Cell> {
    vec![Cell::BLANK; cols]
}

impl Screen {
    pub(crate) fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Self {
            cols,
            rows,
            grid: (0..rows).map(|_| blank_row(cols)).collect(),
            scrollback: VecDeque::new(),
            x: 0,
            y: 0,
            pen: Pen::default(),
            wrap_pending: false,
            top: 0,
            bottom: rows - 1,
            saved: None,
            primary: None,
            cursor_visible: true,
            application_cursor_keys: false,
            bracketed_paste: false,
            parse: Parse::Ground,
            params: String::new(),
            private: false,
        }
    }

    pub(crate) fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    pub(crate) fn cursor(&self) -> (usize, usize) {
        (self.x.min(self.cols - 1), self.y)
    }

    pub(crate) fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    pub(crate) fn application_cursor_keys(&self) -> bool {
        self.application_cursor_keys
    }

    pub(crate) fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    pub(crate) fn on_alternate_screen(&self) -> bool {
        self.primary.is_some()
    }

    pub(crate) fn grid(&self) -> &[Vec<Cell>] {
        &self.grid
    }

    pub(crate) fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// The row `index` counts from the oldest scrollback row down through the screen.
    pub(crate) fn row_at(&self, index: usize) -> Option<&[Cell]> {
        if index < self.scrollback.len() {
            self.scrollback.get(index).map(Vec::as_slice)
        } else {
            self.grid.get(index - self.scrollback.len()).map(Vec::as_slice)
        }
    }

    pub(crate) fn row_text(row: &[Cell]) -> String {
        let text: String = row.iter().map(|cell| cell.ch).collect();
        text.trim_end().to_owned()
    }

    pub(crate) fn text(&self) -> String {
        self.grid.iter().map(|row| Self::row_text(row)).collect::<Vec<_>>().join("\n")
    }

    pub(crate) fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        for row in &mut self.grid {
            row.resize(cols, Cell::BLANK);
        }
        for row in &mut self.scrollback {
            row.resize(cols, Cell::BLANK);
        }
        while self.grid.len() > rows {
            let drop_top = self.y > 0 && self.primary.is_none();
            if drop_top {
                let row = self.grid.remove(0);
                self.push_scrollback(row);
                self.y -= 1;
            } else {
                self.grid.pop();
            }
        }
        while self.grid.len() < rows {
            self.grid.push(blank_row(cols));
        }
        self.cols = cols;
        self.rows = rows;
        self.top = 0;
        self.bottom = rows - 1;
        self.y = self.y.min(rows - 1);
        self.x = self.x.min(cols - 1);
        self.wrap_pending = false;
    }

    /// Forget everything on screen and in scrollback; the cursor goes home.
    pub(crate) fn clear(&mut self) {
        self.grid = (0..self.rows).map(|_| blank_row(self.cols)).collect();
        self.scrollback.clear();
        self.x = 0;
        self.y = 0;
        self.wrap_pending = false;
    }

    pub(crate) fn feed(&mut self, data: &str) {
        for ch in data.chars() {
            self.step(ch);
        }
    }

    fn push_scrollback(&mut self, row: Vec<Cell>) {
        if self.primary.is_some() {
            return;
        }
        self.scrollback.push_back(row);
        if self.scrollback.len() > SCROLLBACK_ROWS {
            self.scrollback.pop_front();
        }
    }

    fn step(&mut self, ch: char) {
        match self.parse {
            Parse::Ground => self.ground(ch),
            Parse::Escape => self.escape(ch),
            Parse::Intermediate => {
                if !('\u{20}'..='\u{2f}').contains(&ch) {
                    self.parse = Parse::Ground;
                }
            }
            Parse::Csi => self.csi(ch),
            Parse::Osc => match ch {
                '\u{7}' | '\u{9c}' => self.parse = Parse::Ground,
                '\u{1b}' => self.parse = Parse::OscEscape,
                _ => {}
            },
            Parse::OscEscape => {
                self.parse = if ch == '\\' { Parse::Ground } else { Parse::Osc };
            }
            Parse::String => match ch {
                '\u{9c}' => self.parse = Parse::Ground,
                '\u{1b}' => self.parse = Parse::StringEscape,
                _ => {}
            },
            Parse::StringEscape => {
                self.parse = if ch == '\\' { Parse::Ground } else { Parse::String };
            }
        }
    }

    fn ground(&mut self, ch: char) {
        match ch {
            '\u{1b}' => self.parse = Parse::Escape,
            '\r' => {
                self.x = 0;
                self.wrap_pending = false;
            }
            '\n' | '\u{b}' | '\u{c}' => {
                self.line_feed();
                self.wrap_pending = false;
            }
            '\u{8}' => {
                self.x = self.x.saturating_sub(1);
                self.wrap_pending = false;
            }
            '\t' => {
                let next = ((self.x / 8) + 1) * 8;
                self.x = next.min(self.cols - 1);
                self.wrap_pending = false;
            }
            '\u{7}' | '\u{0}' | '\u{e}' | '\u{f}' => {}
            ch if ch < ' ' || ch == '\u{7f}' => {}
            ch => self.print(ch),
        }
    }

    fn escape(&mut self, ch: char) {
        self.parse = Parse::Ground;
        match ch {
            '[' => {
                self.parse = Parse::Csi;
                self.params.clear();
                self.private = false;
            }
            ']' => self.parse = Parse::Osc,
            'P' | 'X' | '^' | '_' => self.parse = Parse::String,
            '7' => self.save_cursor(),
            '8' => self.restore_cursor(),
            'D' => self.line_feed(),
            'E' => {
                self.x = 0;
                self.line_feed();
            }
            'M' => self.reverse_index(),
            'c' => {
                let (cols, rows) = (self.cols, self.rows);
                *self = Self::new(cols, rows);
            }
            '(' | ')' | '*' | '+' | '#' | '%' | ' ' => self.parse = Parse::Intermediate,
            _ => {}
        }
    }

    fn csi(&mut self, ch: char) {
        match ch {
            '0'..='9' | ';' | ':' => self.params.push(ch),
            '?' | '<' | '=' | '>' => {
                self.private = true;
                self.params.push(ch);
            }
            '\u{20}'..='\u{2f}' => self.params.push(ch),
            '\u{40}'..='\u{7e}' => {
                self.parse = Parse::Ground;
                let raw = std::mem::take(&mut self.params);
                self.dispatch(ch, &raw);
            }
            '\u{1b}' => self.parse = Parse::Escape,
            _ => {}
        }
    }

    fn print(&mut self, ch: char) {
        if self.wrap_pending {
            self.x = 0;
            self.line_feed();
            self.wrap_pending = false;
        }
        let (x, y) = (self.x, self.y);
        self.grid[y][x] = Cell { ch, pen: self.pen };
        if x + 1 >= self.cols {
            self.wrap_pending = true;
        } else {
            self.x += 1;
        }
    }

    fn line_feed(&mut self) {
        if self.y == self.bottom {
            self.scroll_up(1);
        } else if self.y + 1 < self.rows {
            self.y += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.y == self.top {
            self.scroll_down(1);
        } else {
            self.y = self.y.saturating_sub(1);
        }
    }

    fn scroll_up(&mut self, count: usize) {
        for _ in 0..count.min(self.bottom - self.top + 1) {
            let row = self.grid.remove(self.top);
            if self.top == 0 {
                self.push_scrollback(row);
            }
            self.grid.insert(self.bottom, blank_row(self.cols));
        }
    }

    fn scroll_down(&mut self, count: usize) {
        for _ in 0..count.min(self.bottom - self.top + 1) {
            self.grid.remove(self.bottom);
            self.grid.insert(self.top, blank_row(self.cols));
        }
    }

    fn save_cursor(&mut self) {
        self.saved = Some(Saved { x: self.x, y: self.y, pen: self.pen });
    }

    fn restore_cursor(&mut self) {
        if let Some(saved) = self.saved.clone() {
            self.x = saved.x.min(self.cols - 1);
            self.y = saved.y.min(self.rows - 1);
            self.pen = saved.pen;
            self.wrap_pending = false;
        }
    }

    fn numbers(raw: &str) -> Vec<Option<usize>> {
        let body = raw.trim_start_matches(['?', '<', '=', '>']);
        let body = body.trim_end_matches(|c: char| ('\u{20}'..='\u{2f}').contains(&c));
        if body.is_empty() {
            return Vec::new();
        }
        body.split(';')
            .map(|part| part.split(':').next().unwrap_or("").parse::<usize>().ok())
            .collect()
    }

    fn dispatch(&mut self, final_byte: char, raw: &str) {
        let params = Self::numbers(raw);
        let at = |index: usize, default: usize| params.get(index).copied().flatten().filter(|n| *n > 0).unwrap_or(default);
        let raw_at = |index: usize| params.get(index).copied().flatten().unwrap_or(0);
        if raw.starts_with('?') {
            let set = match final_byte {
                'h' => true,
                'l' => false,
                _ => return,
            };
            for mode in params.iter().flatten() {
                self.private_mode(*mode, set);
            }
            return;
        }
        if raw.starts_with(['<', '=', '>']) || raw.ends_with(|c: char| ('\u{20}'..='\u{2f}').contains(&c)) {
            return;
        }
        self.wrap_pending = false;
        match final_byte {
            'A' => self.y = self.y.saturating_sub(at(0, 1)).max(if self.y >= self.top { self.top } else { 0 }),
            'B' | 'e' => self.y = (self.y + at(0, 1)).min(if self.y <= self.bottom { self.bottom } else { self.rows - 1 }),
            'C' | 'a' => self.x = (self.x + at(0, 1)).min(self.cols - 1),
            'D' => self.x = self.x.saturating_sub(at(0, 1)),
            'E' => {
                self.x = 0;
                self.y = (self.y + at(0, 1)).min(self.rows - 1);
            }
            'F' => {
                self.x = 0;
                self.y = self.y.saturating_sub(at(0, 1));
            }
            'G' | '`' => self.x = (at(0, 1) - 1).min(self.cols - 1),
            'd' => self.y = (at(0, 1) - 1).min(self.rows - 1),
            'H' | 'f' => {
                self.y = (at(0, 1) - 1).min(self.rows - 1);
                self.x = (at(1, 1) - 1).min(self.cols - 1);
            }
            'J' => self.erase_display(raw_at(0)),
            'K' => self.erase_line(raw_at(0)),
            'L' => self.insert_lines(at(0, 1)),
            'M' => self.delete_lines(at(0, 1)),
            '@' => self.insert_chars(at(0, 1)),
            'P' => self.delete_chars(at(0, 1)),
            'X' => {
                let end = (self.x + at(0, 1)).min(self.cols);
                for cell in &mut self.grid[self.y][self.x..end] {
                    *cell = Cell { ch: ' ', pen: Pen { bg: self.pen.bg, ..Pen::default() } };
                }
            }
            'S' => self.scroll_up(at(0, 1)),
            'T' => self.scroll_down(at(0, 1)),
            'r' => {
                let top = at(0, 1) - 1;
                let bottom = at(1, self.rows).min(self.rows) - 1;
                if top < bottom {
                    self.top = top;
                    self.bottom = bottom;
                    self.x = 0;
                    self.y = 0;
                }
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'm' => self.sgr(&params),
            _ => {}
        }
    }

    fn private_mode(&mut self, mode: usize, set: bool) {
        match mode {
            1 => self.application_cursor_keys = set,
            25 => self.cursor_visible = set,
            2004 => self.bracketed_paste = set,
            47 | 1047 | 1049 => self.alternate_screen(set, mode == 1049),
            _ => {}
        }
    }

    fn alternate_screen(&mut self, enter: bool, save: bool) {
        if enter && self.primary.is_none() {
            if save {
                self.save_cursor();
            }
            let blank: Vec<Vec<Cell>> = (0..self.rows).map(|_| blank_row(self.cols)).collect();
            let grid = std::mem::replace(&mut self.grid, blank);
            let scrollback = std::mem::take(&mut self.scrollback);
            self.primary = Some((grid, scrollback, self.saved.clone()));
            self.top = 0;
            self.bottom = self.rows - 1;
        } else if !enter && let Some((grid, scrollback, saved)) = self.primary.take() {
            self.grid = grid;
            self.grid.resize_with(self.rows, || blank_row(self.cols));
            for row in &mut self.grid {
                row.resize(self.cols, Cell::BLANK);
            }
            self.scrollback = scrollback;
            self.saved = saved;
            self.top = 0;
            self.bottom = self.rows - 1;
            if save {
                self.restore_cursor();
            }
        }
    }

    fn blank_with_background(&self) -> Cell {
        Cell { ch: ' ', pen: Pen { bg: self.pen.bg, ..Pen::default() } }
    }

    fn erase_display(&mut self, mode: usize) {
        let blank = self.blank_with_background();
        match mode {
            0 => {
                for cell in &mut self.grid[self.y][self.x.min(self.cols - 1)..] {
                    *cell = blank;
                }
                for row in &mut self.grid[self.y + 1..] {
                    row.fill(blank);
                }
            }
            1 => {
                for row in &mut self.grid[..self.y] {
                    row.fill(blank);
                }
                let end = (self.x + 1).min(self.cols);
                self.grid[self.y][..end].fill(blank);
            }
            3 => {
                self.scrollback.clear();
            }
            _ => {
                for row in &mut self.grid {
                    row.fill(blank);
                }
            }
        }
    }

    fn erase_line(&mut self, mode: usize) {
        let blank = self.blank_with_background();
        let row = &mut self.grid[self.y];
        match mode {
            0 => row[self.x.min(self.cols - 1)..].fill(blank),
            1 => row[..(self.x + 1).min(self.cols)].fill(blank),
            _ => row.fill(blank),
        }
    }

    fn insert_lines(&mut self, count: usize) {
        if self.y < self.top || self.y > self.bottom {
            return;
        }
        for _ in 0..count.min(self.bottom - self.y + 1) {
            self.grid.remove(self.bottom);
            self.grid.insert(self.y, blank_row(self.cols));
        }
        self.x = 0;
    }

    fn delete_lines(&mut self, count: usize) {
        if self.y < self.top || self.y > self.bottom {
            return;
        }
        for _ in 0..count.min(self.bottom - self.y + 1) {
            self.grid.remove(self.y);
            self.grid.insert(self.bottom, blank_row(self.cols));
        }
        self.x = 0;
    }

    fn insert_chars(&mut self, count: usize) {
        let blank = self.blank_with_background();
        let row = &mut self.grid[self.y];
        let at = self.x.min(self.cols - 1);
        for _ in 0..count.min(self.cols - at) {
            row.pop();
            row.insert(at, blank);
        }
    }

    fn delete_chars(&mut self, count: usize) {
        let blank = self.blank_with_background();
        let row = &mut self.grid[self.y];
        let at = self.x.min(self.cols - 1);
        for _ in 0..count.min(self.cols - at) {
            row.remove(at);
            row.push(blank);
        }
    }

    fn sgr(&mut self, params: &[Option<usize>]) {
        if params.is_empty() {
            self.pen = Pen::default();
            return;
        }
        let mut index = 0;
        while index < params.len() {
            let code = params[index].unwrap_or(0);
            index += 1;
            match code {
                0 => self.pen = Pen::default(),
                1 => self.pen.bold = true,
                2 => self.pen.dim = true,
                3 => self.pen.italic = true,
                4 => self.pen.underline = true,
                7 => self.pen.inverse = true,
                9 => self.pen.strike = true,
                22 => {
                    self.pen.bold = false;
                    self.pen.dim = false;
                }
                23 => self.pen.italic = false,
                24 => self.pen.underline = false,
                27 => self.pen.inverse = false,
                29 => self.pen.strike = false,
                30..=37 => self.pen.fg = Color::Indexed((code - 30) as u8),
                38 | 48 => {
                    let color = match params.get(index).copied().flatten() {
                        Some(5) => {
                            let value = params.get(index + 1).copied().flatten().unwrap_or(0);
                            index += 2;
                            Some(Color::Indexed(value.min(255) as u8))
                        }
                        Some(2) => {
                            let channel = |at: usize| params.get(index + at).copied().flatten().unwrap_or(0).min(255) as u8;
                            let color = Color::Rgb(channel(1), channel(2), channel(3));
                            index += 4;
                            Some(color)
                        }
                        _ => None,
                    };
                    if let Some(color) = color {
                        if code == 38 {
                            self.pen.fg = color;
                        } else {
                            self.pen.bg = color;
                        }
                    }
                }
                39 => self.pen.fg = Color::Default,
                40..=47 => self.pen.bg = Color::Indexed((code - 40) as u8),
                49 => self.pen.bg = Color::Default,
                90..=97 => self.pen.fg = Color::Indexed((code - 90 + 8) as u8),
                100..=107 => self.pen.bg = Color::Indexed((code - 100 + 8) as u8),
                _ => {}
            }
        }
    }
}

/// The xterm 256-colour cube and grey ramp beyond the 16 palette colours.
pub(crate) fn extended_color(index: u8) -> (u8, u8, u8) {
    match index {
        16..=231 => {
            let value = index - 16;
            let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
            (level(value / 36), level((value / 6) % 6), level(value % 6))
        }
        232..=255 => {
            let grey = 8 + (index - 232) * 10;
            (grey, grey, grey)
        }
        _ => (0, 0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(cols: usize, rows: usize, input: &str) -> Screen {
        let mut screen = Screen::new(cols, rows);
        screen.feed(input);
        screen
    }

    #[test]
    fn text_prints_wraps_and_scrolls_into_history() {
        let mut screen = screen(5, 2, "abcdefgh");
        assert_eq!(screen.text(), "abcde\nfgh");
        screen.feed("\r\nxy\r\nz");
        assert_eq!(screen.text(), "xy\nz");
        assert_eq!(Screen::row_text(screen.row_at(0).unwrap()), "abcde");
        assert_eq!(screen.scrollback_len(), 2);
    }

    #[test]
    fn the_last_column_defers_its_wrap_until_the_next_character() {
        let screen = screen(3, 2, "abc\rX");
        assert_eq!(screen.text(), "Xbc\n");
        let screen = self::screen(3, 2, "abc\n");
        assert_eq!(screen.cursor(), (2, 1));
    }

    #[test]
    fn cursor_addressing_and_erase_follow_csi() {
        let screen = screen(6, 3, "\x1b[2;3Hxy\x1b[1;1Hab\x1b[3;6Hz\x1b[2;4H\x1b[K");
        assert_eq!(screen.text(), "ab\n  x\n     z");
        let cleared = self::screen(4, 2, "abcd\r\nefgh\x1b[2J\x1b[Hq");
        assert_eq!(cleared.text(), "q\n");
        let above = self::screen(4, 3, "aaaa\r\nbbbb\r\ncccc\x1b[2;2H\x1b[1J");
        assert_eq!(above.text(), "\n  bb\ncccc");
    }

    #[test]
    fn relative_moves_clamp_to_the_screen() {
        let screen = screen(5, 3, "\x1b[99C\x1b[99B\x1b[99D\x1b[99A");
        assert_eq!(screen.cursor(), (0, 0));
        let screen = self::screen(5, 3, "\x1b[3;3H\x1b[A\x1b[2D");
        assert_eq!(screen.cursor(), (0, 1));
    }

    #[test]
    fn insert_and_delete_shift_lines_and_characters() {
        let screen = screen(4, 3, "aaaa\r\nbbbb\r\ncccc\x1b[2;1H\x1b[L");
        assert_eq!(screen.text(), "aaaa\n\nbbbb");
        let screen = self::screen(4, 3, "aaaa\r\nbbbb\r\ncccc\x1b[2;1H\x1b[M");
        assert_eq!(screen.text(), "aaaa\ncccc\n");
        let screen = self::screen(5, 1, "abcde\x1b[1;2H\x1b[2P");
        assert_eq!(screen.text(), "ade");
        let screen = self::screen(5, 1, "abcde\x1b[1;2H\x1b[2@");
        assert_eq!(screen.text(), "a  bc");
        let screen = self::screen(5, 1, "abcde\x1b[1;2H\x1b[2X");
        assert_eq!(screen.text(), "a  de");
    }

    #[test]
    fn a_scroll_region_scrolls_without_touching_the_rest() {
        let screen = screen(3, 4, "aaa\r\nbbb\r\nccc\r\nddd\x1b[2;3r\x1b[3;1H\n");
        assert_eq!(screen.text(), "aaa\nccc\n\nddd");
        assert_eq!(screen.scrollback_len(), 0);
        let screen = self::screen(3, 3, "aaa\r\nbbb\r\nccc\x1b[1;1H\x1bM");
        assert_eq!(screen.text(), "\naaa\nbbb");
    }

    #[test]
    fn sgr_sets_and_resets_the_pen() {
        let screen = screen(8, 1, "\x1b[1;31ma\x1b[0mb\x1b[38;5;200mc\x1b[38;2;1;2;3;48;5;4md\x1b[39;49;22me\x1b[93;104mf");
        let row = &screen.grid()[0];
        assert!(row[0].pen.bold);
        assert_eq!(row[0].pen.fg, Color::Indexed(1));
        assert_eq!(row[1].pen, Pen::default());
        assert_eq!(row[2].pen.fg, Color::Indexed(200));
        assert_eq!(row[3].pen.fg, Color::Rgb(1, 2, 3));
        assert_eq!(row[3].pen.bg, Color::Indexed(4));
        assert_eq!(row[4].pen, Pen::default());
        assert_eq!((row[5].pen.fg, row[5].pen.bg), (Color::Indexed(11), Color::Indexed(12)));
    }

    #[test]
    fn a_bare_sgr_resets_and_attributes_toggle() {
        let screen = screen(4, 1, "\x1b[4;7ma\x1b[m\x1b[3mb\x1b[23mc");
        let row = &screen.grid()[0];
        assert!(row[0].pen.underline && row[0].pen.inverse);
        assert_eq!(row[1].pen, Pen { italic: true, ..Pen::default() });
        assert_eq!(row[2].pen, Pen::default());
    }

    #[test]
    fn sequences_split_across_chunks_still_parse() {
        let mut screen = Screen::new(6, 1);
        for chunk in ["a\x1b", "[3", "1mb", "\x1b]0;ti", "tle\x07c"] {
            screen.feed(chunk);
        }
        assert_eq!(screen.text(), "abc");
        assert_eq!(screen.grid()[0][1].pen.fg, Color::Indexed(1));
    }

    #[test]
    fn strings_and_charset_selections_never_print() {
        let screen = screen(8, 1, "\x1b(Ba\x1bPq;data\x1b\\b\x1b]2;x\x1b\\c\x1b[?2004hd\x1b[>1ce");
        assert_eq!(screen.text(), "abcde");
    }

    #[test]
    fn the_alternate_screen_restores_the_primary_one() {
        let mut screen = screen(4, 2, "main\x1b[?1049h");
        assert!(screen.on_alternate_screen());
        screen.feed("\x1b[Hvim");
        assert_eq!(screen.text(), "vim\n");
        screen.feed("\x1b[?1049l");
        assert!(!screen.on_alternate_screen());
        assert_eq!(screen.text(), "main\n");
    }

    #[test]
    fn modes_toggle_the_cursor_and_application_keys() {
        let mut screen = Screen::new(4, 1);
        assert!(screen.cursor_visible() && !screen.application_cursor_keys());
        screen.feed("\x1b[?25l\x1b[?1h");
        assert!(!screen.cursor_visible() && screen.application_cursor_keys());
        screen.feed("\x1b[?25h\x1b[?1l");
        assert!(screen.cursor_visible() && !screen.application_cursor_keys());
    }

    #[test]
    fn save_restore_and_backspace_tab_controls() {
        let screen = screen(12, 2, "ab\x1b7\r\n\x1b8c\x08\x08d\te");
        assert_eq!(screen.text(), "adc     e\n");
        let reset = self::screen(4, 2, "ab\x1bcz");
        assert_eq!(reset.text(), "z\n");
    }

    #[test]
    fn resizing_keeps_content_and_pushes_overflow_into_history() {
        let mut screen = screen(4, 3, "aaaa\r\nbbbb\r\ncc");
        screen.resize(6, 2);
        assert_eq!(screen.size(), (6, 2));
        assert_eq!(screen.text(), "bbbb\ncc");
        assert_eq!(Screen::row_text(screen.row_at(0).unwrap()), "aaaa");
        screen.resize(3, 4);
        assert_eq!(screen.grid().len(), 4);
        assert!(screen.grid().iter().all(|row| row.len() == 3));
    }

    #[test]
    fn clear_drops_the_screen_and_scrollback() {
        let mut screen = screen(3, 2, "a\r\nb\r\nc");
        assert_eq!(screen.scrollback_len(), 1);
        screen.clear();
        assert_eq!((screen.scrollback_len(), screen.text()), (0, "\n".to_owned()));
        assert_eq!(screen.cursor(), (0, 0));
    }

    #[test]
    fn erase_keeps_the_background_of_the_pen() {
        let screen = screen(3, 1, "\x1b[44m\x1b[K");
        assert!(screen.grid()[0].iter().all(|cell| cell.pen.bg == Color::Indexed(4)));
    }

    #[test]
    fn the_256_colour_cube_and_grey_ramp_match_xterm() {
        assert_eq!(extended_color(16), (0, 0, 0));
        assert_eq!(extended_color(196), (255, 0, 0));
        assert_eq!(extended_color(21), (0, 0, 255));
        assert_eq!(extended_color(231), (255, 255, 255));
        assert_eq!(extended_color(232), (8, 8, 8));
        assert_eq!(extended_color(255), (238, 238, 238));
    }

    #[test]
    fn scrollback_is_bounded() {
        let mut screen = Screen::new(2, 1);
        for _ in 0..SCROLLBACK_ROWS + 50 {
            screen.feed("x\r\n");
        }
        assert_eq!(screen.scrollback_len(), SCROLLBACK_ROWS);
    }
}
