//! Markdown into the blocks `ChatMarkdown.tsx` renders.
//!
//! The original parses with remark (GFM: tables, strikethrough, task lists,
//! alerts) and renders the tree through React components. This is the same
//! tree from `pulldown-cmark` with the same GFM extensions, reduced to what
//! the chat paints: paragraphs, headings, fenced and indented code, lists
//! (ordered, bulleted, task), block quotes (with GitHub alerts), tables,
//! rules and inline spans. Raw HTML is kept as text, which is what the
//! original does for user messages (`parseRawHtml={false}`) and what an
//! offline client can do for the rest. The fence helpers port
//! `chat/MarkdownCodeBlock.logic.ts`.

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SpanStyle {
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) strike: bool,
    pub(crate) code: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Span {
    pub(crate) text: String,
    pub(crate) style: SpanStyle,
    pub(crate) href: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Align {
    Start,
    Center,
    End,
}

/// `GITHUB_ALERT_PRESENTATIONS`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Alert {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl Alert {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Note => "Note",
            Self::Tip => "Tip",
            Self::Important => "Important",
            Self::Warning => "Warning",
            Self::Caution => "Caution",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Item {
    /// `Some` for a GitHub task list item: the checkbox replaces the marker.
    pub(crate) checked: Option<bool>,
    pub(crate) blocks: Vec<Block>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Block {
    Paragraph(Vec<Span>),
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Code {
        language: String,
        title: Option<String>,
        code: String,
    },
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Quote {
        alert: Option<Alert>,
        blocks: Vec<Block>,
    },
    Table {
        aligns: Vec<Align>,
        header: Vec<Vec<Span>>,
        rows: Vec<Vec<Vec<Span>>>,
    },
    Rule,
}

/// `extractFenceLanguage` and `highlighterLanguageOf`: the first word of the
/// info string, `text` when there is none.
pub(crate) fn fence_language(info: &str) -> String {
    let word = info.split_whitespace().next().unwrap_or("");
    let word = word.trim_start_matches('{').trim_end_matches('}');
    if word.is_empty() {
        "text".to_owned()
    } else if word == "gitignore" {
        "ini".to_owned()
    } else {
        word.to_owned()
    }
}

/// `extractFenceTitle`: `title=`, `file=` or `filename=` in the info string,
/// else the first word shaped like a file name.
pub(crate) fn fence_title(info: &str) -> Option<String> {
    let meta = info.split_once(char::is_whitespace).map(|(_, meta)| meta)?;
    for key in ["title", "filename", "file"] {
        for (at, _) in meta.match_indices(key) {
            let before_ok = at == 0 || meta[..at].ends_with(char::is_whitespace);
            let rest = &meta[at + key.len()..];
            if !before_ok || !rest.starts_with('=') {
                continue;
            }
            let value = &rest[1..];
            let title = match value.chars().next() {
                Some(quote @ ('"' | '\'')) => value[1..].split(quote).next().map(str::to_owned),
                Some(_) => value.split_whitespace().next().map(str::to_owned),
                None => None,
            };
            if let Some(title) = title.filter(|title| !title.is_empty()) {
                return Some(title);
            }
        }
    }
    meta.split_whitespace()
        .find(|word| looks_like_file_name(word))
        .map(str::to_owned)
}

fn looks_like_file_name(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphanumeric() || first == '_' || first == '@') {
        return false;
    }
    let Some((stem, extension)) = word.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !extension.is_empty()
        && word
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '@' | '.' | '/' | '-'))
        && extension.chars().all(|ch| ch.is_ascii_alphanumeric())
}

enum Frame {
    Quote {
        alert: Option<Alert>,
        blocks: Vec<Block>,
    },
    List {
        start: Option<u64>,
        items: Vec<Item>,
    },
    Item {
        checked: Option<bool>,
        blocks: Vec<Block>,
    },
}

struct Builder {
    root: Vec<Block>,
    frames: Vec<Frame>,
    spans: Vec<Span>,
    style: SpanStyle,
    hrefs: Vec<String>,
    code: Option<(String, Option<String>, String)>,
    table: Option<TableBuilder>,
    breaks: bool,
}

#[derive(Default)]
struct TableBuilder {
    aligns: Vec<Align>,
    header: Vec<Vec<Span>>,
    rows: Vec<Vec<Vec<Span>>>,
    row: Vec<Vec<Span>>,
    in_head: bool,
}

impl Builder {
    fn blocks(&mut self) -> &mut Vec<Block> {
        match self.frames.last_mut() {
            Some(Frame::Quote { blocks, .. } | Frame::Item { blocks, .. }) => blocks,
            _ => &mut self.root,
        }
    }

    fn text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let href = self.hrefs.last().cloned();
        if let Some(last) = self.spans.last_mut()
            && last.style == self.style
            && last.href == href
        {
            last.text.push_str(text);
            return;
        }
        self.spans.push(Span {
            text: text.to_owned(),
            style: self.style,
            href,
        });
    }

    /// Spans a tight list item or a quote left loose become a paragraph.
    fn flush_paragraph(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        self.blocks().push(Block::Paragraph(spans));
    }

    fn take_spans(&mut self) -> Vec<Span> {
        std::mem::take(&mut self.spans)
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn alert_of(kind: BlockQuoteKind) -> Alert {
    match kind {
        BlockQuoteKind::Note => Alert::Note,
        BlockQuoteKind::Tip => Alert::Tip,
        BlockQuoteKind::Important => Alert::Important,
        BlockQuoteKind::Warning => Alert::Warning,
        BlockQuoteKind::Caution => Alert::Caution,
    }
}

/// Parse `text`. `line_breaks` turns a soft break into a line break, which
/// the original does for user messages (`lineBreaks`).
pub(crate) fn parse(text: &str, line_breaks: bool) -> Vec<Block> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut builder = Builder {
        root: Vec::new(),
        frames: Vec::new(),
        spans: Vec::new(),
        style: SpanStyle::default(),
        hrefs: Vec::new(),
        code: None,
        table: None,
        breaks: line_breaks,
    };
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => start(&mut builder, tag),
            Event::End(tag) => end(&mut builder, tag),
            Event::Text(text) => match builder.code.as_mut() {
                Some((_, _, code)) => code.push_str(&text),
                None => builder.text(&text),
            },
            Event::Code(code) => {
                let saved = builder.style;
                builder.style.code = true;
                builder.text(&code);
                builder.style = saved;
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                let saved = builder.style;
                builder.style.code = true;
                builder.text(&text);
                builder.style = saved;
            }
            Event::Html(html) | Event::InlineHtml(html) => match builder.code.as_mut() {
                Some((_, _, code)) => code.push_str(&html),
                None => builder.text(&html),
            },
            Event::SoftBreak => {
                if builder.breaks {
                    builder.text("\n");
                } else {
                    builder.text(" ");
                }
            }
            Event::HardBreak => builder.text("\n"),
            Event::Rule => {
                builder.flush_paragraph();
                builder.blocks().push(Block::Rule);
            }
            Event::TaskListMarker(checked) => {
                if let Some(Frame::Item { checked: slot, .. }) = builder.frames.last_mut() {
                    *slot = Some(checked);
                }
            }
            Event::FootnoteReference(label) => builder.text(&format!("[{label}]")),
        }
    }
    builder.flush_paragraph();
    builder.root
}

fn start(builder: &mut Builder, tag: Tag<'_>) {
    match tag {
        Tag::Paragraph | Tag::Heading { .. } | Tag::TableHead | Tag::TableRow => {
            if matches!(tag, Tag::TableHead) {
                if let Some(table) = builder.table.as_mut() {
                    table.in_head = true;
                }
            } else if matches!(tag, Tag::TableRow) {
                if let Some(table) = builder.table.as_mut() {
                    table.row.clear();
                }
            } else {
                builder.flush_paragraph();
            }
        }
        Tag::BlockQuote(kind) => {
            builder.flush_paragraph();
            builder.frames.push(Frame::Quote {
                alert: kind.map(alert_of),
                blocks: Vec::new(),
            });
        }
        Tag::CodeBlock(kind) => {
            builder.flush_paragraph();
            let info = match kind {
                CodeBlockKind::Fenced(info) => info.to_string(),
                CodeBlockKind::Indented => String::new(),
            };
            builder.code = Some((fence_language(&info), fence_title(&info), String::new()));
        }
        Tag::List(start) => {
            builder.flush_paragraph();
            builder.frames.push(Frame::List {
                start,
                items: Vec::new(),
            });
        }
        Tag::Item => {
            builder.flush_paragraph();
            builder.frames.push(Frame::Item {
                checked: None,
                blocks: Vec::new(),
            });
        }
        Tag::Emphasis => builder.style.italic = true,
        Tag::Strong => builder.style.bold = true,
        Tag::Strikethrough => builder.style.strike = true,
        Tag::Link { dest_url, .. } => builder.hrefs.push(dest_url.to_string()),
        Tag::Image { dest_url, .. } => {
            builder.hrefs.push(dest_url.to_string());
            builder.text("🖼 ");
        }
        Tag::Table(aligns) => {
            builder.flush_paragraph();
            builder.table = Some(TableBuilder {
                aligns: aligns
                    .into_iter()
                    .map(|align| match align {
                        Alignment::Center => Align::Center,
                        Alignment::Right => Align::End,
                        Alignment::None | Alignment::Left => Align::Start,
                    })
                    .collect(),
                ..TableBuilder::default()
            });
        }
        Tag::TableCell
        | Tag::FootnoteDefinition(_)
        | Tag::DefinitionList
        | Tag::DefinitionListTitle
        | Tag::DefinitionListDefinition
        | Tag::HtmlBlock
        | Tag::MetadataBlock(_)
        | Tag::Superscript
        | Tag::Subscript => {}
    }
}

fn end(builder: &mut Builder, tag: TagEnd) {
    match tag {
        TagEnd::Paragraph => builder.flush_paragraph(),
        TagEnd::Heading(level) => {
            let spans = builder.take_spans();
            builder.blocks().push(Block::Heading {
                level: heading_level(level),
                spans,
            });
        }
        TagEnd::BlockQuote(_) => {
            builder.flush_paragraph();
            if let Some(Frame::Quote { alert, blocks }) = builder.frames.pop() {
                builder.blocks().push(Block::Quote { alert, blocks });
            }
        }
        TagEnd::CodeBlock => {
            if let Some((language, title, mut code)) = builder.code.take() {
                if code.ends_with('\n') {
                    code.pop();
                }
                builder.blocks().push(Block::Code {
                    language,
                    title,
                    code,
                });
            }
        }
        TagEnd::List(_) => {
            if let Some(Frame::List { start, items }) = builder.frames.pop() {
                builder.blocks().push(Block::List { start, items });
            }
        }
        TagEnd::Item => {
            builder.flush_paragraph();
            if let Some(Frame::Item { checked, blocks }) = builder.frames.pop()
                && let Some(Frame::List { items, .. }) = builder.frames.last_mut()
            {
                items.push(Item { checked, blocks });
            }
        }
        TagEnd::Emphasis => builder.style.italic = false,
        TagEnd::Strong => builder.style.bold = false,
        TagEnd::Strikethrough => builder.style.strike = false,
        TagEnd::Link | TagEnd::Image => {
            builder.hrefs.pop();
        }
        TagEnd::TableCell => {
            let spans = builder.take_spans();
            if let Some(table) = builder.table.as_mut() {
                table.row.push(spans);
            }
        }
        TagEnd::TableHead => {
            if let Some(table) = builder.table.as_mut() {
                table.header = std::mem::take(&mut table.row);
                table.in_head = false;
            }
        }
        TagEnd::TableRow => {
            if let Some(table) = builder.table.as_mut() {
                let row = std::mem::take(&mut table.row);
                table.rows.push(row);
            }
        }
        TagEnd::Table => {
            if let Some(table) = builder.table.take() {
                builder.blocks().push(Block::Table {
                    aligns: table.aligns,
                    header: table.header,
                    rows: table.rows,
                });
            }
        }
        TagEnd::FootnoteDefinition
        | TagEnd::DefinitionList
        | TagEnd::DefinitionListTitle
        | TagEnd::DefinitionListDefinition
        | TagEnd::HtmlBlock
        | TagEnd::MetadataBlock(_)
        | TagEnd::Superscript
        | TagEnd::Subscript => {}
    }
}

/// The plain text of some spans, for copy and for labels.
pub(crate) fn plain_text(spans: &[Span]) -> String {
    spans.iter().map(|span| span.text.as_str()).collect()
}

/// A fence the text opens and never closes is still streaming.
pub(crate) fn has_open_fence(text: &str) -> bool {
    let mut open: Option<(char, usize)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(marker) = trimmed.chars().next().filter(|ch| matches!(ch, '`' | '~')) else {
            continue;
        };
        let run = trimmed.chars().take_while(|ch| *ch == marker).count();
        if run < 3 || line.len() - trimmed.len() > 3 {
            continue;
        }
        match open {
            None => open = Some((marker, run)),
            Some((open_marker, open_run))
                if open_marker == marker
                    && run >= open_run
                    && trimmed[run..].trim().is_empty() =>
            {
                open = None;
            }
            Some(_) => {}
        }
    }
    open.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(block: &Block) -> String {
        match block {
            Block::Paragraph(spans) | Block::Heading { spans, .. } => plain_text(spans),
            other => panic!("not a text block: {other:?}"),
        }
    }

    #[test]
    fn paragraphs_headings_and_inline_styles() {
        let blocks = parse("# Title\n\nSome **bold**, *em*, ~~gone~~ and `code`.\n", false);
        assert_eq!(blocks.len(), 2);
        assert!(matches!(&blocks[0], Block::Heading { level: 1, .. }));
        let Block::Paragraph(spans) = &blocks[1] else {
            panic!("{blocks:?}")
        };
        let styled: Vec<_> = spans
            .iter()
            .filter(|span| span.style != SpanStyle::default())
            .map(|span| (span.text.as_str(), span.style))
            .collect();
        assert_eq!(
            styled,
            [
                ("bold", SpanStyle { bold: true, ..SpanStyle::default() }),
                ("em", SpanStyle { italic: true, ..SpanStyle::default() }),
                ("gone", SpanStyle { strike: true, ..SpanStyle::default() }),
                ("code", SpanStyle { code: true, ..SpanStyle::default() }),
            ]
        );
        assert_eq!(text_of(&blocks[1]), "Some bold, em, gone and code.");
    }

    #[test]
    fn a_soft_break_is_a_space_unless_the_message_keeps_line_breaks() {
        assert_eq!(text_of(&parse("a\nb", false)[0]), "a b");
        assert_eq!(text_of(&parse("a\nb", true)[0]), "a\nb");
        assert_eq!(text_of(&parse("a  \nb", false)[0]), "a\nb");
    }

    #[test]
    fn links_carry_their_destination_on_every_span_inside() {
        let blocks = parse("see [the **docs**](https://example.com/x) now", false);
        let Block::Paragraph(spans) = &blocks[0] else {
            panic!()
        };
        let linked: Vec<_> = spans
            .iter()
            .filter(|span| span.href.is_some())
            .map(|span| (span.text.as_str(), span.style.bold))
            .collect();
        assert_eq!(linked, [("the ", false), ("docs", true)]);
        assert_eq!(spans[1].href.as_deref(), Some("https://example.com/x"));
    }

    #[test]
    fn fenced_code_keeps_its_language_title_and_body() {
        let blocks = parse("```ts title=\"a.ts\"\nconst a = 1;\n\n```\n", false);
        assert_eq!(
            blocks,
            [Block::Code {
                language: "ts".into(),
                title: Some("a.ts".into()),
                code: "const a = 1;\n".into(),
            }]
        );
        let bare = parse("```\nplain\n```", false);
        assert!(matches!(&bare[0], Block::Code { language, .. } if language == "text"));
        let indented = parse("    four spaces\n", false);
        assert!(matches!(&indented[0], Block::Code { code, .. } if code == "four spaces"));
    }

    #[test]
    fn tight_and_loose_lists_nest_and_task_items_carry_their_state() {
        let blocks = parse("- one\n- two\n  - nested\n\n3. c\n4. d\n\n- [x] done\n- [ ] todo\n", false);
        let Block::List { start: None, items } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 2);
        assert_eq!(text_of(&items[0].blocks[0]), "one");
        assert!(matches!(&items[1].blocks[1], Block::List { .. }));
        let Block::List { start: Some(3), items } = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 2);
        let Block::List { items, .. } = &blocks[2] else {
            panic!("{blocks:?}")
        };
        assert_eq!(items[0].checked, Some(true));
        assert_eq!(items[1].checked, Some(false));
        assert_eq!(text_of(&items[1].blocks[0]), "todo");
    }

    #[test]
    fn tables_keep_alignment_header_and_rows() {
        let blocks = parse("| a | b |\n|:-:|--:|\n| 1 | 2 |\n| 3 | 4 |\n", false);
        let Block::Table { aligns, header, rows } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(aligns, &[Align::Center, Align::End]);
        assert_eq!(plain_text(&header[0]), "a");
        assert_eq!(rows.len(), 2);
        assert_eq!(plain_text(&rows[1][1]), "4");
    }

    #[test]
    fn quotes_and_github_alerts() {
        let blocks = parse("> plain\n\n> [!WARNING]\n> careful\n", false);
        assert!(matches!(&blocks[0], Block::Quote { alert: None, .. }));
        let Block::Quote { alert: Some(Alert::Warning), blocks: inner } = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(text_of(&inner[0]), "careful");
        assert_eq!(Alert::Warning.label(), "Warning");
    }

    #[test]
    fn rules_and_raw_html_stay_literal_text() {
        let blocks = parse("a\n\n---\n\n<b>x</b>\n", false);
        assert!(matches!(blocks[1], Block::Rule));
        assert!(text_of(&blocks[2]).contains("<b>"));
    }

    #[test]
    fn fence_info_strings_follow_extract_fence_language_and_title() {
        assert_eq!(fence_language(""), "text");
        assert_eq!(fence_language("rust title=x"), "rust");
        assert_eq!(fence_language("gitignore"), "ini");
        assert_eq!(fence_title("rust"), None);
        assert_eq!(fence_title("rust src/main.rs"), Some("src/main.rs".into()));
        assert_eq!(fence_title("ts title='a b.ts'"), Some("a b.ts".into()));
        assert_eq!(fence_title("ts file=a.ts extra"), Some("a.ts".into()));
        assert_eq!(fence_title("ts {1,3}"), None);
    }

    #[test]
    fn an_unclosed_fence_is_still_streaming() {
        assert!(has_open_fence("text\n```rust\nlet x"));
        assert!(!has_open_fence("```rust\nlet x\n```\n"));
        assert!(has_open_fence("````\n```\ninner\n```\n"));
        assert!(!has_open_fence("no fence"));
    }

    #[test]
    fn an_unterminated_stream_still_parses() {
        let blocks = parse("Intro\n\n```py\nprint(1", false);
        assert!(matches!(&blocks[1], Block::Code { language, code, .. } if language == "py" && code == "print(1"));
    }
}
