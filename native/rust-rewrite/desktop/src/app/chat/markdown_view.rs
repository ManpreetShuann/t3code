//! Paints `markdown::Block`s the way ChatMarkdown.tsx and `.chat-markdown`
//! (index.css) lay them out.
//!
//! The layout rules are pure and tested here: how blocks space themselves,
//! how inline spans flatten into text runs, how a code block's tokens become
//! coloured runs. The functions that turn them into GPUI elements are thin.
//!
//! Known gaps against the original: a text run cannot change font size, so
//! inline code keeps the prose size instead of `0.85em`; links have no hover
//! underline; a code block's file icon and the wrap toggle's icon are words.

use std::ops::Range;

use gpui::{
    AnyElement, App, Div, ElementId, FontStyle, FontWeight, Hsla, InteractiveElement,
    InteractiveText, IntoElement, ParentElement, StatefulInteractiveElement, SharedString, Styled, StrikethroughStyle, StyledText, TextRun, Window, div, px,
    rgba,
};

use crate::app::theme::{METRICS, Theme};

use super::{
    markdown::{Align, Alert, Block, Item, Span, SpanStyle, fence_language},
    style::{
        self, CODE_HEADER_SIZE, CODE_LINE_HEIGHT, ChatFonts, MARKDOWN, PROSE_LINE_HEIGHT,
        PROSE_SIZE, with_alpha,
    },
    syntax::{self, SyntaxPalette},
    widgets,
};

/// What every block needs to paint: the theme, the fonts and the prose colour.
#[derive(Clone)]
pub(crate) struct Look {
    pub(crate) theme: Theme,
    pub(crate) dark: bool,
    pub(crate) fonts: ChatFonts,
    pub(crate) color: u32,
}

impl Look {
    pub(crate) fn new(theme: Theme, fonts: ChatFonts, color: u32) -> Self {
        Self {
            dark: style::is_dark(&theme),
            theme,
            fonts,
            color,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Heading,
    Other,
}

fn kind_of(block: &Block) -> Kind {
    if matches!(block, Block::Heading { .. }) {
        Kind::Heading
    } else {
        Kind::Other
    }
}

/// A heading is 20px below and 8px above; everything else 10.4px each side.
fn margins(kind: Kind) -> (f32, f32) {
    match kind {
        Kind::Heading => (MARKDOWN.heading_margin_top, MARKDOWN.heading_margin_bottom),
        Kind::Other => (MARKDOWN.block_margin, MARKDOWN.block_margin),
    }
}

/// Adjoining vertical margins collapse to the larger one.
pub(crate) fn gap_between(previous: &Block, next: &Block) -> f32 {
    margins(kind_of(previous)).1.max(margins(kind_of(next)).0)
}

pub(crate) fn heading_size(level: u8) -> f32 {
    match level {
        1 => MARKDOWN.h1,
        2 => MARKDOWN.h2,
        3 => MARKDOWN.h3,
        _ => MARKDOWN.h4,
    }
}

/// One run of text with a uniform style.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RunSpec {
    pub(crate) len: usize,
    pub(crate) style: SpanStyle,
    pub(crate) link: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Flat {
    pub(crate) text: String,
    pub(crate) runs: Vec<RunSpec>,
    pub(crate) links: Vec<(Range<usize>, String)>,
}

/// Spans as one string with a run per span and a clickable range per link.
pub(crate) fn flatten(spans: &[Span]) -> Flat {
    let mut flat = Flat::default();
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let start = flat.text.len();
        flat.text.push_str(&span.text);
        flat.runs.push(RunSpec {
            len: span.text.len(),
            style: span.style,
            link: span.href.is_some(),
        });
        if let Some(href) = &span.href {
            match flat.links.last_mut() {
                Some((range, last)) if range.end == start && last == href => {
                    range.end = flat.text.len();
                }
                _ => flat.links.push((start..flat.text.len(), href.clone())),
            }
        }
    }
    flat
}

/// A code block's text as `(byte length, colour)` runs: syntax colours for
/// the tokens, the foreground between them.
pub(crate) fn code_runs(language: &str, code: &str, palette: &SyntaxPalette, dark: bool) -> Vec<(usize, u32)> {
    let mut runs = Vec::new();
    let mut at = 0;
    for token in syntax::highlight(language, code) {
        if token.start < at || token.end > code.len() || token.end <= token.start {
            continue;
        }
        if token.start > at {
            runs.push((token.start - at, palette.foreground));
        }
        runs.push((token.end - token.start, palette.color(token.kind, dark)));
        at = token.end;
    }
    if at < code.len() {
        runs.push((code.len() - at, palette.foreground));
    }
    runs
}

fn hsla(color: u32) -> Hsla {
    rgba(color).into()
}

struct Text<'a> {
    look: &'a Look,
    size: f32,
    weight: FontWeight,
    color: u32,
    line_height: f32,
}

fn base_run(window: &Window, look: &Look, color: u32, weight: FontWeight, mono: bool, len: usize) -> TextRun {
    let mut base = window.text_style();
    base.font_family = if mono {
        look.fonts.mono.clone()
    } else {
        look.fonts.sans.clone().unwrap_or(base.font_family)
    };
    base.font_weight = weight;
    base.color = hsla(color);
    base.to_run(len)
}

/// Inline spans as one wrapping text element, with links that open on click.
fn inline(id: SharedString, spans: &[Span], text: Text<'_>, window: &Window) -> AnyElement {
    let flat = flatten(spans);
    let look = text.look;
    let mut runs: Vec<TextRun> = Vec::with_capacity(flat.runs.len());
    for run in &flat.runs {
        let mut built = base_run(
            window,
            look,
            if run.link { look.theme.info_foreground } else { text.color },
            if run.style.bold { FontWeight::BOLD } else { text.weight },
            run.style.code,
            run.len,
        );
        if run.style.italic {
            built.font.style = FontStyle::Italic;
        }
        if run.style.strike {
            built.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.),
                color: Some(hsla(text.color)),
            });
        }
        if run.style.code {
            built.background_color = Some(hsla(with_alpha(look.theme.foreground, 0.1)));
        }
        runs.push(built);
    }
    let styled = StyledText::new(flat.text.clone()).with_runs(runs);
    let element = div()
        .text_size(px(text.size))
        .line_height(px((text.size * text.line_height).round()))
        .child(if flat.links.is_empty() {
            styled.into_any_element()
        } else {
            let ranges: Vec<Range<usize>> = flat.links.iter().map(|(range, _)| range.clone()).collect();
            let hrefs: Vec<String> = flat.links.iter().map(|(_, href)| href.clone()).collect();
            InteractiveText::new(ElementId::Name(id), styled)
                .on_click(ranges, move |index, _, cx| {
                    if let Some(href) = hrefs.get(index) {
                        cx.open_url(href);
                    }
                })
                .into_any_element()
        });
    element.into_any_element()
}

/// Paints the blocks of one message. `scope` keeps the ids of its interactive
/// pieces apart from every other message's.
pub(crate) fn render(
    scope: &str,
    blocks: &[Block],
    look: &Look,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    stack(scope, blocks, look, window, cx).into_any_element()
}

fn stack(scope: &str, blocks: &[Block], look: &Look, window: &mut Window, cx: &mut App) -> Div {
    let mut column = div().flex().flex_col().min_w_0();
    for (index, block) in blocks.iter().enumerate() {
        let gap = index
            .checked_sub(1)
            .map_or(0.0, |previous| gap_between(&blocks[previous], block));
        let id = format!("{scope}/{index}");
        column = column.child(
            div()
                .mt(px(gap))
                .min_w_0()
                .child(paint(&id, block, look, window, cx)),
        );
    }
    column
}

fn prose<'a>(look: &'a Look) -> Text<'a> {
    Text {
        look,
        size: PROSE_SIZE,
        weight: FontWeight::NORMAL,
        color: look.color,
        line_height: PROSE_LINE_HEIGHT,
    }
}

fn paint(id: &str, block: &Block, look: &Look, window: &mut Window, cx: &mut App) -> AnyElement {
    match block {
        Block::Paragraph(spans) => inline(SharedString::from(id.to_owned()), spans, prose(look), window),
        Block::Heading { level, spans } => inline(
            SharedString::from(id.to_owned()),
            spans,
            Text {
                look,
                size: heading_size(*level),
                weight: FontWeight::SEMIBOLD,
                color: if *level == 6 { look.theme.muted_foreground } else { look.color },
                line_height: MARKDOWN.heading_line_height,
            },
            window,
        ),
        Block::Rule => div()
            .h(px(1.))
            .w_full()
            .bg(rgba(look.theme.border))
            .into_any_element(),
        Block::Code { language, title, code } => code_block(id, language, title.as_deref(), code, look, window, cx),
        Block::List { start, items } => list(id, *start, items, look, window, cx),
        Block::Quote { alert, blocks } => quote(id, *alert, blocks, look, window, cx),
        Block::Table { aligns, header, rows } => table(id, aligns, header, rows, look, window),
    }
}

pub(crate) fn marker(start: Option<u64>, index: usize, depth: usize) -> String {
    match start {
        Some(start) => {
            let number = start + index as u64;
            match depth % 3 {
                0 => format!("{number}."),
                1 => format!("{}.", alphabetic(number)),
                _ => format!("{}.", roman(number)),
            }
        }
        None => match depth % 3 {
            0 => "\u{2022}",
            1 => "\u{25e6}",
            _ => "\u{25aa}",
        }
        .to_owned(),
    }
}

fn alphabetic(mut number: u64) -> String {
    let mut out = Vec::new();
    while number > 0 {
        number -= 1;
        out.push((b'a' + (number % 26) as u8) as char);
        number /= 26;
    }
    out.iter().rev().collect()
}

fn roman(mut number: u64) -> String {
    const TABLE: [(u64, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (value, text) in TABLE {
        while number >= value {
            out.push_str(text);
            number -= value;
        }
    }
    out
}

fn list(id: &str, start: Option<u64>, items: &[Item], look: &Look, window: &mut Window, cx: &mut App) -> AnyElement {
    let depth = id.matches("/l").count();
    let mut column = div().flex().flex_col().gap(px(MARKDOWN.list_item_gap));
    for (index, item) in items.iter().enumerate() {
        let item_id = format!("{id}/l{index}");
        let lead: AnyElement = match item.checked {
            Some(checked) => div()
                .mt(px(4.))
                .size(px(14.))
                .rounded(px(3.))
                .border_1()
                .border_color(rgba(if checked { look.theme.primary } else { look.theme.input }))
                .when_checked(checked, look.theme)
                .into_any_element(),
            None => div()
                .text_size(px(PROSE_SIZE))
                .line_height(px((PROSE_SIZE * PROSE_LINE_HEIGHT).round()))
                .text_color(rgba(look.color))
                .child(marker(start, index, depth))
                .into_any_element(),
        };
        column = column.child(
            div()
                .flex()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .justify_end()
                        .w(px(MARKDOWN.list_gutter))
                        .child(lead),
                )
                .child(div().flex_1().min_w_0().child(stack(&item_id, &item.blocks, look, window, cx))),
        );
    }
    column.into_any_element()
}

trait WhenChecked {
    fn when_checked(self, checked: bool, theme: Theme) -> Self;
}

impl WhenChecked for Div {
    fn when_checked(self, checked: bool, theme: Theme) -> Self {
        if checked {
            self.bg(rgba(theme.primary))
                .text_color(rgba(theme.primary_foreground))
                .text_size(px(METRICS.text_2xs))
                .flex()
                .items_center()
                .justify_center()
                .child("\u{2713}")
        } else {
            self
        }
    }
}

fn quote(id: &str, alert: Option<Alert>, blocks: &[Block], look: &Look, window: &mut Window, cx: &mut App) -> AnyElement {
    let (border, title) = match alert {
        Some(alert) => {
            let colors = style::alert_colors(alert);
            (colors.border, Some((alert.label(), if look.dark { colors.title_dark } else { colors.title_light })))
        }
        None => (with_alpha(look.color, 0.35), None),
    };
    div()
        .flex()
        .flex_col()
        .border_l_2()
        .border_color(rgba(border))
        .pl(px(MARKDOWN.quote_gutter))
        .children(title.map(|(label, color)| {
            div()
                .text_size(px(PROSE_SIZE))
                .line_height(px((PROSE_SIZE * PROSE_LINE_HEIGHT).round()))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgba(color))
                .child(label)
        }))
        .child(stack(&format!("{id}/q"), blocks, look, window, cx))
        .into_any_element()
}

fn table(
    id: &str,
    aligns: &[Align],
    header: &[Vec<Span>],
    rows: &[Vec<Vec<Span>>],
    look: &Look,
    window: &mut Window,
) -> AnyElement {
    let cell = |at: &str, spans: &[Span], column: usize, bold: bool, window: &Window| -> AnyElement {
        let alignment = aligns.get(column).copied().unwrap_or(Align::Start);
        let mut holder = div()
            .flex()
            .flex_1()
            .min_w_0()
            .max_w(px(MARKDOWN.table_cell_max_width))
            .px(px(MARKDOWN.table_cell_padding_x))
            .py(px(MARKDOWN.table_cell_padding_y));
        holder = match alignment {
            Align::Start => holder,
            Align::Center => holder.justify_center(),
            Align::End => holder.justify_end(),
        };
        holder
            .child(inline(
                SharedString::from(at.to_owned()),
                spans,
                Text {
                    look,
                    size: MARKDOWN.table_font_size,
                    weight: if bold { FontWeight::SEMIBOLD } else { FontWeight::NORMAL },
                    color: look.color,
                    line_height: PROSE_LINE_HEIGHT,
                },
                window,
            ))
            .into_any_element()
    };
    let mut grid = div().flex().flex_col().w_full();
    grid = grid.child(
        div()
            .flex()
            .border_b_1()
            .border_color(rgba(with_alpha(look.theme.border, 0.6)))
            .children(
                header
                    .iter()
                    .enumerate()
                    .map(|(column, spans)| cell(&format!("{id}/h{column}"), spans, column, true, window)),
            ),
    );
    for (row, cells) in rows.iter().enumerate() {
        grid = grid.child(
            div()
                .flex()
                .when_not_last(row, rows.len(), look.theme)
                .children(
                    cells
                        .iter()
                        .enumerate()
                        .map(|(column, spans)| cell(&format!("{id}/r{row}c{column}"), spans, column, false, window)),
                ),
        );
    }
    grid.into_any_element()
}

trait WhenNotLast {
    fn when_not_last(self, row: usize, total: usize, theme: Theme) -> Self;
}

impl WhenNotLast for Div {
    fn when_not_last(self, row: usize, total: usize, theme: Theme) -> Self {
        if row + 1 < total {
            self.border_b_1().border_color(rgba(with_alpha(theme.border, 0.35)))
        } else {
            self
        }
    }
}

fn code_block(
    id: &str,
    language: &str,
    title: Option<&str>,
    code: &str,
    look: &Look,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let theme = look.theme;
    let wrap = widgets::flag(format!("{id}/wrap"), false, window, cx);
    let wrapped = wrap.read(cx).0;
    let language = fence_language(language);
    let label = title.map_or_else(|| language.clone(), str::to_owned);
    let palette = SyntaxPalette::for_dark(look.dark);
    let mut position = 0;
    let mut runs: Vec<TextRun> = Vec::new();
    for (len, color) in code_runs(&language, code, &palette, look.dark) {
        runs.push(base_run(window, look, color, FontWeight::NORMAL, true, len));
        position += len;
    }
    debug_assert_eq!(position, code.len());
    let body = if code.is_empty() {
        div().into_any_element()
    } else {
        StyledText::new(code.to_owned()).with_runs(runs).into_any_element()
    };
    let frame = div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(METRICS.radius_lg))
        .bg(rgba(if look.dark {
            style::blend(with_alpha(theme.input, 0.32), theme.background)
        } else {
            theme.secondary
        }));
    let frame = if look.dark {
        frame
    } else {
        frame.border_1().border_color(rgba(with_alpha(theme.border, 0.7)))
    };
    frame
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .pt(px(6.))
                .pr(px(6.))
                .pl(px(12.))
                .font_family(look.fonts.mono.clone())
                .text_size(px(CODE_HEADER_SIZE))
                .text_color(rgba(with_alpha(theme.foreground, 0.72)))
                .child(div().min_w_0().overflow_hidden().child(label))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            widgets::ghost(SharedString::from(format!("{id}/wrap-toggle")), if wrapped { "No wrap" } else { "Wrap" }, theme)
                                .on_click(move |_, _, cx| wrap.update(cx, |flag, cx| flag.toggle(cx))),
                        )
                        .child(widgets::copy_button(format!("{id}/copy"), code.to_owned(), theme, window, cx)),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!("{id}/scroll")))
                .overflow_x_scroll()
                .px(px(MARKDOWN.pre_padding_x))
                .py(px(MARKDOWN.pre_padding_y))
                .font_family(look.fonts.mono.clone())
                .text_size(px(look.fonts.code_size))
                .line_height(px((look.fonts.code_size * CODE_LINE_HEIGHT).round()))
                .text_color(rgba(palette.foreground))
                .when_wrapped(wrapped)
                .child(body),
        )
        .into_any_element()
}

trait WhenWrapped {
    fn when_wrapped(self, wrapped: bool) -> Self;
}

impl WhenWrapped for gpui::Stateful<Div> {
    fn when_wrapped(self, wrapped: bool) -> Self {
        if wrapped { self } else { self.whitespace_nowrap() }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::chat::markdown::{self, Block};

    use super::*;

    fn blocks(text: &str) -> Vec<Block> {
        markdown::parse(text, false)
    }

    #[test]
    fn block_margins_collapse_to_the_larger_of_the_two() {
        let doc = blocks("para\n\n# Title\n\nafter\n\nmore");
        assert_eq!(gap_between(&doc[0], &doc[1]), 20.0);
        assert_eq!(gap_between(&doc[1], &doc[2]), 10.4);
        assert_eq!(gap_between(&doc[2], &doc[3]), 10.4);
        let adjacent = blocks("# One\n\n## Two");
        assert_eq!(gap_between(&adjacent[0], &adjacent[1]), 20.0);
    }

    #[test]
    fn heading_sizes_follow_the_stylesheet() {
        let sizes: Vec<_> = (1..=6).map(heading_size).collect();
        assert_eq!(sizes, [20.0, 18.0, 16.0, 14.0, 14.0, 14.0]);
    }

    #[test]
    fn spans_flatten_into_runs_and_one_range_per_link() {
        let doc = blocks("plain **bold** and [a **link**](https://x.test) then `code`");
        let Block::Paragraph(spans) = &doc[0] else {
            panic!("a paragraph");
        };
        let flat = flatten(spans);
        assert_eq!(flat.text, "plain bold and a link then code");
        assert_eq!(flat.runs.iter().map(|run| run.len).sum::<usize>(), flat.text.len());
        assert_eq!(flat.links.len(), 1);
        let (range, href) = &flat.links[0];
        assert_eq!(&flat.text[range.clone()], "a link");
        assert_eq!(href, "https://x.test");
        assert!(flat.runs.iter().any(|run| run.style.bold && !run.link));
        assert!(flat.runs.iter().any(|run| run.style.bold && run.link));
        assert!(flat.runs.last().is_some_and(|run| run.style.code));
    }

    #[test]
    fn code_runs_cover_the_code_exactly_and_colour_tokens() {
        let code = "fn main() {\n    let x = \"hi\"; // note\n}\n";
        let palette = syntax::DARK;
        let runs = code_runs("rust", code, &palette, true);
        assert_eq!(runs.iter().map(|(len, _)| len).sum::<usize>(), code.len());
        assert!(runs.iter().any(|(_, color)| *color == palette.keyword));
        assert!(runs.iter().any(|(_, color)| *color == palette.string));
        assert!(runs.iter().any(|(_, color)| *color == palette.comment));
        let plain = code_runs("text", "abc", &palette, true);
        assert_eq!(plain, [(3, palette.foreground)]);
    }

    #[test]
    fn list_markers_follow_the_nesting_depth() {
        assert_eq!(marker(None, 0, 0), "\u{2022}");
        assert_eq!(marker(None, 0, 1), "\u{25e6}");
        assert_eq!(marker(None, 2, 2), "\u{25aa}");
        assert_eq!(marker(Some(3), 1, 0), "4.");
        assert_eq!(marker(Some(1), 27, 1), "ab.");
        assert_eq!(marker(Some(1), 3, 2), "iv.");
    }
}
