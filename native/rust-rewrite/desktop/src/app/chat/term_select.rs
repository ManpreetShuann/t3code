//! Mouse selection over the terminal grid: cell positions, the selected span
//! of each row, and the text a copy puts on the clipboard.

use super::vt::{Cell, Screen};

/// A cell as an absolute row (scrollback first) and a column.
pub(crate) type Point = (usize, usize);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Selection {
    anchor: Point,
    head: Point,
}

impl Selection {
    pub(crate) fn start(at: Point) -> Self {
        Self { anchor: at, head: at }
    }

    pub(crate) fn extend(&mut self, to: Point) {
        self.head = to;
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    fn ordered(&self) -> (Point, Point) {
        if self.anchor <= self.head { (self.anchor, self.head) } else { (self.head, self.anchor) }
    }

    /// The columns `start..end` selected on `row`, `cols` wide, or `None`.
    pub(crate) fn span(&self, row: usize, cols: usize) -> Option<(usize, usize)> {
        if self.is_empty() {
            return None;
        }
        let ((first_row, first_col), (last_row, last_col)) = self.ordered();
        if row < first_row || row > last_row {
            return None;
        }
        let start = if row == first_row { first_col } else { 0 };
        let end = if row == last_row { last_col + 1 } else { cols };
        (start < end).then_some((start.min(cols), end.min(cols)))
    }

    /// The selected text: trailing blanks trimmed per row, rows joined by newlines.
    pub(crate) fn text(&self, screen: &Screen) -> String {
        let ((first_row, _), (last_row, _)) = self.ordered();
        let cols = screen.size().0;
        let mut lines = Vec::new();
        for row in first_row..=last_row {
            let (Some(cells), Some((start, end))) = (screen.row_at(row), self.span(row, cols)) else { continue };
            let end = end.min(cells.len());
            let line: String = cells[start.min(end)..end].iter().map(|cell: &Cell| cell.ch).collect();
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(text: &str) -> Screen {
        let mut screen = Screen::new(10, 3);
        screen.feed(text);
        screen
    }

    #[test]
    fn spans_cover_the_partial_first_and_last_rows() {
        let mut selection = Selection::start((0, 3));
        selection.extend((2, 4));
        assert_eq!(selection.span(0, 10), Some((3, 10)));
        assert_eq!(selection.span(1, 10), Some((0, 10)));
        assert_eq!(selection.span(2, 10), Some((0, 5)));
        assert_eq!(selection.span(3, 10), None);
    }

    #[test]
    fn dragging_backwards_selects_the_same_cells() {
        let mut backwards = Selection::start((1, 5));
        backwards.extend((1, 2));
        assert_eq!(backwards.span(1, 10), Some((2, 6)));
        assert!(Selection::start((1, 5)).is_empty());
        assert_eq!(Selection::start((1, 5)).span(1, 10), None);
    }

    #[test]
    fn copied_text_trims_blanks_and_joins_rows() {
        let screen = screen("hello\r\nworld");
        let mut selection = Selection::start((0, 1));
        selection.extend((1, 9));
        assert_eq!(selection.text(&screen), "ello\nworld");
        let mut inner = Selection::start((0, 0));
        inner.extend((0, 2));
        assert_eq!(inner.text(&screen), "hel");
    }
}
