//! Markdown written back as Jira Cloud's rich text, ported from the
//! `markdownToAdf` half of `packages/issue-tracker-jira/src/server/adf.ts`.
//!
//! The original parses with remark and GitHub's extensions; here
//! `pulldown-cmark` reads the same CommonMark with tables, task lists,
//! strikethrough and footnotes, and its event stream is first built into the
//! same shape of tree the original walks. Only nodes Jira's schema accepts
//! where markdown put them are produced, because Jira refuses a whole document
//! over one bad node.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde_json::{Value, json};

/// The markdown tree, named as the mdast nodes the original walks.
#[derive(Debug)]
enum Node {
    Paragraph(Vec<Node>),
    Heading {
        depth: u8,
        children: Vec<Node>,
    },
    Code {
        language: Option<String>,
        value: String,
    },
    ThematicBreak,
    BlockQuote(Vec<Node>),
    List {
        ordered: bool,
        start: Option<i64>,
        offset: usize,
        items: Vec<Node>,
    },
    Item {
        checked: Option<bool>,
        offset: usize,
        children: Vec<Node>,
    },
    Table(Vec<Node>),
    Row(Vec<Node>),
    Cell(Vec<Node>),
    Text(String),
    InlineCode(String),
    Strong(Vec<Node>),
    Emphasis(Vec<Node>),
    Strike(Vec<Node>),
    Link {
        url: String,
        children: Vec<Node>,
    },
    Image {
        url: String,
        alt: String,
    },
    Break,
}

impl Node {
    fn children(&self) -> &[Node] {
        match self {
            Node::Paragraph(children)
            | Node::Heading { children, .. }
            | Node::BlockQuote(children)
            | Node::Table(children)
            | Node::Row(children)
            | Node::Cell(children)
            | Node::Strong(children)
            | Node::Emphasis(children)
            | Node::Strike(children)
            | Node::Link { children, .. } => children,
            Node::List { items, .. } => items,
            Node::Item { children, .. } => children,
            _ => &[],
        }
    }

    fn is_paragraph(&self) -> bool {
        matches!(self, Node::Paragraph(_))
    }
}

/// A container the builder is inside.
enum Open {
    Paragraph,
    /// A tight list item holds its text with no paragraph of its own; the tree
    /// the original walks always has one.
    ImpliedParagraph,
    Heading(u8),
    BlockQuote,
    CodeBlock(Option<String>),
    List {
        ordered: bool,
        start: Option<i64>,
        offset: usize,
    },
    Item {
        checked: Option<bool>,
        offset: usize,
    },
    Table,
    Row,
    Cell,
    Strong,
    Emphasis,
    Strike,
    Link(String),
    Image(String),
    HtmlBlock,
    /// A footnote's own blocks, which the original keeps where they stand.
    Flattened,
}

struct Builder {
    stack: Vec<(Open, Vec<Node>)>,
    root: Vec<Node>,
}

impl Builder {
    fn new() -> Self {
        Builder {
            stack: Vec::new(),
            root: Vec::new(),
        }
    }

    fn here(&mut self) -> &mut Vec<Node> {
        match self.stack.last_mut() {
            None => &mut self.root,
            Some((_, children)) => children,
        }
    }

    fn push(&mut self, node: Node) {
        self.here().push(node);
    }

    /// Adjacent runs of text are one node, as the original's parser reports a
    /// line break inside a paragraph.
    fn push_text(&mut self, text: &str) {
        match self.here().last_mut() {
            Some(Node::Text(existing)) => existing.push_str(text),
            _ => self.push(Node::Text(text.to_owned())),
        }
    }

    /// Opens the paragraph a tight list item leaves out.
    fn imply_paragraph(&mut self) {
        if matches!(self.stack.last(), Some((Open::Item { .. }, _))) {
            self.stack.push((Open::ImpliedParagraph, Vec::new()));
        }
    }

    fn close_implied(&mut self) {
        if matches!(self.stack.last(), Some((Open::ImpliedParagraph, _))) {
            self.close();
        }
    }

    fn open(&mut self, open: Open) {
        self.close_implied();
        self.stack.push((open, Vec::new()));
    }

    fn close(&mut self) {
        let Some((open, children)) = self.stack.pop() else {
            return;
        };
        let node = match open {
            Open::Paragraph | Open::ImpliedParagraph => Node::Paragraph(children),
            Open::Heading(depth) => Node::Heading { depth, children },
            Open::BlockQuote => Node::BlockQuote(children),
            Open::CodeBlock(language) => Node::Code {
                language,
                // The code's own text, without the line break that ended it,
                // which is what the original's parser reports.
                value: {
                    let mut code: String = children
                        .iter()
                        .map(|child| match child {
                            Node::Text(text) => text.as_str(),
                            _ => "",
                        })
                        .collect();
                    if code.ends_with('\n') {
                        code.pop();
                        if code.ends_with('\r') {
                            code.pop();
                        }
                    }
                    code
                },
            },
            Open::List {
                ordered,
                start,
                offset,
            } => Node::List {
                ordered,
                start,
                offset,
                items: children,
            },
            Open::Item { checked, offset } => Node::Item {
                checked,
                offset,
                children,
            },
            Open::Table => Node::Table(children),
            Open::Row => Node::Row(children),
            Open::Cell => Node::Cell(children),
            Open::Strong => Node::Strong(children),
            Open::Emphasis => Node::Emphasis(children),
            Open::Strike => Node::Strike(children),
            Open::Link { 0: url } => Node::Link { url, children },
            Open::Image { 0: url } => {
                let alt = flatten_text(&children);
                Node::Image { url, alt }
            }
            // Raw block html is one paragraph of its own text, as the original
            // writes it back.
            Open::HtmlBlock => Node::Paragraph(vec![Node::Text(flatten_text(&children))]),
            Open::Flattened => {
                for child in children {
                    self.push(child);
                }
                return;
            }
        };
        self.push(node);
    }
}

fn flatten_text(nodes: &[Node]) -> String {
    nodes
        .iter()
        .map(|node| match node {
            Node::Text(text) | Node::InlineCode(text) => text.clone(),
            Node::Break => " ".to_owned(),
            other => flatten_text(other.children()),
        })
        .collect()
}

fn parse(markdown: &str) -> Vec<Node> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let mut builder = Builder::new();
    for (event, span) in Parser::new_ext(markdown, options).into_offset_iter() {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => builder.open(Open::Paragraph),
                Tag::Heading { level, .. } => builder.open(Open::Heading(level as u8)),
                Tag::BlockQuote(_) => builder.open(Open::BlockQuote),
                Tag::CodeBlock(kind) => builder.open(Open::CodeBlock(match kind {
                    CodeBlockKind::Fenced(language) => {
                        let language = language.trim().to_owned();
                        // The info string's first word is the language.
                        let language = language
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_owned();
                        Some(language).filter(|language| !language.is_empty())
                    }
                    CodeBlockKind::Indented => None,
                })),
                Tag::List(start) => builder.open(Open::List {
                    ordered: start.is_some(),
                    start: start.map(|start| start as i64),
                    offset: span.start,
                }),
                Tag::Item => builder.open(Open::Item {
                    checked: None,
                    offset: span.start,
                }),
                Tag::Table(_) => builder.open(Open::Table),
                Tag::TableHead | Tag::TableRow => builder.open(Open::Row),
                Tag::TableCell => builder.open(Open::Cell),
                Tag::Strong => {
                    builder.imply_paragraph();
                    builder.stack.push((Open::Strong, Vec::new()));
                }
                Tag::Emphasis => {
                    builder.imply_paragraph();
                    builder.stack.push((Open::Emphasis, Vec::new()));
                }
                Tag::Strikethrough => {
                    builder.imply_paragraph();
                    builder.stack.push((Open::Strike, Vec::new()));
                }
                Tag::Link { dest_url, .. } => {
                    builder.imply_paragraph();
                    builder
                        .stack
                        .push((Open::Link(dest_url.into_string()), Vec::new()));
                }
                Tag::Image { dest_url, .. } => {
                    builder.imply_paragraph();
                    builder
                        .stack
                        .push((Open::Image(dest_url.into_string()), Vec::new()));
                }
                Tag::HtmlBlock => builder.open(Open::HtmlBlock),
                Tag::FootnoteDefinition(_) => builder.open(Open::Flattened),
                _ => builder.open(Open::Flattened),
            },
            Event::End(end) => match end {
                TagEnd::Item => {
                    builder.close_implied();
                    builder.close();
                }
                _ => builder.close(),
            },
            Event::Text(text) => {
                builder.imply_paragraph();
                builder.push_text(&text);
            }
            Event::Code(code) => {
                builder.imply_paragraph();
                builder.push(Node::InlineCode(code.into_string()));
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                builder.imply_paragraph();
                builder.push_text(&html);
            }
            Event::SoftBreak => {
                builder.imply_paragraph();
                builder.push_text("\n");
            }
            Event::HardBreak => {
                builder.imply_paragraph();
                builder.push(Node::Break);
            }
            Event::Rule => builder.push(Node::ThematicBreak),
            Event::TaskListMarker(done) => {
                if let Some((Open::Item { checked, .. }, _)) = builder.stack.last_mut() {
                    *checked = Some(done);
                }
            }
            // A footnote's reference has nothing markdown can put in Jira.
            Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {}
        }
    }
    while !builder.stack.is_empty() {
        builder.close();
    }
    builder.root
}

fn mark(kind: &str) -> Value {
    json!({ "type": kind })
}

fn link_mark(url: &str) -> Value {
    json!({ "type": "link", "attrs": { "href": url } })
}

fn mark_kind(mark: &Value) -> &str {
    mark.get("type").and_then(Value::as_str).unwrap_or_default()
}

/// Jira takes one mark of each type, and code beside nothing but a link; the
/// outer mark wins.
fn text(value: &str, marks: &[Value]) -> Vec<Value> {
    if value.is_empty() {
        return Vec::new();
    }
    let code = marks.iter().any(|mark| mark_kind(mark) == "code");
    let kept: Vec<Value> = marks
        .iter()
        .enumerate()
        .filter(|(at, mark)| {
            marks
                .iter()
                .position(|other| mark_kind(other) == mark_kind(mark))
                == Some(*at)
                && (!code || mark_kind(mark) == "code" || mark_kind(mark) == "link")
        })
        .map(|(_, mark)| mark.clone())
        .collect();
    let mut node = json!({ "type": "text", "text": value });
    if !kept.is_empty() {
        node["marks"] = Value::Array(kept);
    }
    vec![node]
}

fn to_inline(node: &Node, marks: &[Value]) -> Vec<Value> {
    let within = |mark: Value| {
        let mut inner = marks.to_vec();
        inner.push(mark);
        node.children()
            .iter()
            .flat_map(|child| to_inline(child, &inner))
            .collect::<Vec<_>>()
    };
    match node {
        Node::Text(value) => text(value, marks),
        Node::InlineCode(value) => {
            let mut inner = marks.to_vec();
            inner.push(mark("code"));
            text(value, &inner)
        }
        Node::Strong(_) => within(mark("strong")),
        Node::Emphasis(_) => within(mark("em")),
        Node::Strike(_) => within(mark("strike")),
        Node::Link { url, .. } => within(link_mark(url)),
        Node::Image { url, alt } => {
            let mut inner = marks.to_vec();
            inner.push(link_mark(url));
            text(if alt.is_empty() { url } else { alt }, &inner)
        }
        Node::Break => vec![json!({ "type": "hardBreak" })],
        other => other
            .children()
            .iter()
            .flat_map(|child| to_inline(child, marks))
            .collect(),
    }
}

fn paragraph(node: &Node, lead: &str) -> Value {
    let mut content = text(lead, &[]);
    for child in node.children() {
        content.extend(to_inline(child, &[]));
    }
    json!({ "type": "paragraph", "content": content })
}

/// Where the node starts in the markdown: unique within the document, as Jira
/// asks of task ids.
fn local_id(offset: usize) -> String {
    format!("task-{offset}")
}

/// Every item a box with a single line of text: what a Jira task list holds.
fn is_checklist(ordered: bool, items: &[Node]) -> bool {
    !ordered
        && !items.is_empty()
        && items.iter().all(|item| match item {
            Node::Item {
                checked, children, ..
            } => checked.is_some() && children.len() == 1 && children[0].is_paragraph(),
            _ => false,
        })
}

/// `nested` is inside a list item or quote, where Jira takes only text, lists
/// and code.
fn to_blocks(node: &Node, nested: bool) -> Vec<Value> {
    match node {
        Node::Paragraph(_) => vec![paragraph(node, "")],
        Node::Heading { depth, .. } => {
            if nested {
                vec![paragraph(node, "")]
            } else {
                let mut heading = paragraph(node, "");
                heading["type"] = json!("heading");
                heading["attrs"] = json!({ "level": depth });
                vec![heading]
            }
        }
        Node::Code { language, value } => {
            let mut code = json!({ "type": "codeBlock", "content": text(value, &[]) });
            if let Some(language) = language {
                code["attrs"] = json!({ "language": language });
            }
            vec![code]
        }
        Node::ThematicBreak => {
            if nested {
                Vec::new()
            } else {
                vec![json!({ "type": "rule" })]
            }
        }
        Node::BlockQuote(children) => {
            let content: Vec<Value> = children
                .iter()
                .flat_map(|child| to_blocks(child, true))
                .collect();
            if nested {
                content
            } else {
                vec![json!({ "type": "blockquote", "content": content })]
            }
        }
        Node::List {
            ordered,
            start,
            offset,
            items,
        } => {
            if !nested && is_checklist(*ordered, items) {
                let content: Vec<Value> = items
                    .iter()
                    .map(|item| {
                        let (checked, at, children) = match item {
                            Node::Item {
                                checked,
                                offset,
                                children,
                            } => (*checked, *offset, children.as_slice()),
                            _ => (None, 0, [].as_slice()),
                        };
                        json!({
                            "type": "taskItem",
                            "attrs": {
                                "localId": local_id(at),
                                "state": if checked == Some(true) { "DONE" } else { "TODO" },
                            },
                            "content": paragraph(&children[0], "")["content"].clone(),
                        })
                    })
                    .collect();
                return vec![json!({
                    "type": "taskList",
                    "attrs": { "localId": local_id(*offset) },
                    "content": content,
                })];
            }
            let content: Vec<Value> = items
                .iter()
                .map(|item| {
                    // A box Jira's task nodes cannot hold (nested content, a
                    // mixed list) stays as text.
                    let (checked, children) = match item {
                        Node::Item {
                            checked, children, ..
                        } => (*checked, children.as_slice()),
                        _ => (None, [].as_slice()),
                    };
                    let lead = match checked {
                        None => "",
                        Some(true) => "[x] ",
                        Some(false) => "[ ] ",
                    };
                    let body: Vec<Value> = match children.first() {
                        Some(first) if first.is_paragraph() => {
                            let mut body = vec![paragraph(first, lead)];
                            for child in &children[1..] {
                                body.extend(to_blocks(child, true));
                            }
                            body
                        }
                        _ => {
                            let mut body =
                                vec![json!({ "type": "paragraph", "content": text(lead, &[]) })];
                            for child in children {
                                body.extend(to_blocks(child, true));
                            }
                            body
                        }
                    };
                    json!({ "type": "listItem", "content": body })
                })
                .collect();
            let mut list = json!({
                "type": if *ordered { "orderedList" } else { "bulletList" },
                "content": content,
            });
            if *ordered && start.is_some_and(|start| start != 1) {
                list["attrs"] = json!({ "order": start });
            }
            vec![list]
        }
        Node::Table(rows) => {
            let rows: Vec<Value> = rows
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    json!({
                        "type": "tableRow",
                        "content": row
                            .children()
                            .iter()
                            .map(|cell| json!({
                                "type": if index == 0 { "tableHeader" } else { "tableCell" },
                                "content": [paragraph(cell, "")],
                            }))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            if nested {
                rows.iter()
                    .flat_map(|row| {
                        super::adf::children(row)
                            .iter()
                            .flat_map(|cell| super::adf::children(cell).into_iter().cloned())
                            .collect::<Vec<_>>()
                    })
                    .collect()
            } else {
                vec![json!({ "type": "table", "content": rows })]
            }
        }
        other => other
            .children()
            .iter()
            .flat_map(|child| to_blocks(child, nested))
            .collect(),
    }
}

/// A description or comment body as Jira stores it.
pub fn to_adf(markdown: &str) -> Value {
    let content: Vec<Value> = parse(markdown)
        .iter()
        .flat_map(|node| to_blocks(node, false))
        .collect();
    json!({ "version": 1, "type": "doc", "content": content })
}

#[cfg(test)]
mod tests {
    use super::super::adf::{adf_to_markdown, has_unwritable_content};
    use super::*;

    fn content(markdown: &str) -> Value {
        to_adf(markdown)["content"].clone()
    }

    #[test]
    fn a_document_is_a_doc_of_version_one() {
        assert_eq!(
            to_adf("hi"),
            json!({
                "version": 1,
                "type": "doc",
                "content": [{
                    "type": "paragraph",
                    "content": [{ "type": "text", "text": "hi" }],
                }],
            })
        );
        assert_eq!(
            to_adf(""),
            json!({ "version": 1, "type": "doc", "content": [] })
        );
    }

    #[test]
    fn marks_nest_and_code_keeps_only_its_link() {
        assert_eq!(
            content("**bold *both*** and `x` and [`y`](https://x.test)"),
            json!([{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "bold ", "marks": [{ "type": "strong" }] },
                    { "type": "text", "text": "both", "marks": [
                        { "type": "strong" }, { "type": "em" },
                    ] },
                    { "type": "text", "text": " and " },
                    { "type": "text", "text": "x", "marks": [{ "type": "code" }] },
                    { "type": "text", "text": " and " },
                    { "type": "text", "text": "y", "marks": [
                        { "type": "link", "attrs": { "href": "https://x.test" } },
                        { "type": "code" },
                    ] },
                ],
            }])
        );
    }

    #[test]
    fn an_image_becomes_a_link_to_it() {
        assert_eq!(
            content("![a picture](https://x.test/p.png)"),
            json!([{
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "a picture",
                    "marks": [{ "type": "link", "attrs": { "href": "https://x.test/p.png" } }],
                }],
            }])
        );
    }

    #[test]
    fn a_heading_carries_its_level_and_a_quote_its_blocks() {
        assert_eq!(
            content("## Title\n\n> said\n>\n> twice"),
            json!([
                {
                    "type": "heading",
                    "attrs": { "level": 2 },
                    "content": [{ "type": "text", "text": "Title" }],
                },
                {
                    "type": "blockquote",
                    "content": [
                        { "type": "paragraph", "content": [{ "type": "text", "text": "said" }] },
                        { "type": "paragraph", "content": [{ "type": "text", "text": "twice" }] },
                    ],
                },
            ])
        );
    }

    #[test]
    fn a_fenced_block_keeps_its_language() {
        assert_eq!(
            content("```rust\nfn x() {}\n```"),
            json!([{
                "type": "codeBlock",
                "attrs": { "language": "rust" },
                "content": [{ "type": "text", "text": "fn x() {}" }],
            }])
        );
    }

    #[test]
    fn a_checklist_becomes_a_task_list() {
        let list = content("- [x] done\n- [ ] open");
        assert_eq!(list[0]["type"], json!("taskList"));
        assert_eq!(list[0]["content"][0]["attrs"]["state"], json!("DONE"));
        assert_eq!(list[0]["content"][1]["attrs"]["state"], json!("TODO"));
        assert_eq!(
            list[0]["content"][1]["content"],
            json!([{ "type": "text", "text": "open" }])
        );
        // Each id is the node's own place in the text.
        assert_ne!(
            list[0]["content"][0]["attrs"]["localId"],
            list[0]["content"][1]["attrs"]["localId"]
        );
    }

    #[test]
    fn a_box_jira_cannot_hold_stays_as_text() {
        // A mixed list is no task list, so the box is written into the line.
        let list = content("- [x] done\n- plain");
        assert_eq!(list[0]["type"], json!("bulletList"));
        assert_eq!(
            list[0]["content"][0]["content"][0]["content"],
            json!([
                { "type": "text", "text": "[x] " },
                { "type": "text", "text": "done" },
            ])
        );
    }

    #[test]
    fn an_ordered_list_keeps_a_start_that_is_not_one() {
        let list = content("3. c\n4. d");
        assert_eq!(list[0]["type"], json!("orderedList"));
        assert_eq!(list[0]["attrs"], json!({ "order": 3 }));
        assert_eq!(content("1. a")[0].get("attrs"), None);
    }

    #[test]
    fn a_nested_list_sits_inside_its_item() {
        let list = content("- one\n  - deep");
        assert_eq!(
            list[0]["content"][0]["content"][1],
            json!({
                "type": "bulletList",
                "content": [{
                    "type": "listItem",
                    "content": [{
                        "type": "paragraph",
                        "content": [{ "type": "text", "text": "deep" }],
                    }],
                }],
            })
        );
    }

    #[test]
    fn a_table_heads_its_first_row() {
        let table = content("| a | b |\n| --- | --- |\n| 1 | 2 |");
        assert_eq!(table[0]["type"], json!("table"));
        assert_eq!(
            table[0]["content"][0]["content"][0]["type"],
            json!("tableHeader")
        );
        assert_eq!(
            table[0]["content"][1]["content"][0]["type"],
            json!("tableCell")
        );
        assert_eq!(
            table[0]["content"][1]["content"][1]["content"],
            json!([{ "type": "paragraph", "content": [{ "type": "text", "text": "2" }] }])
        );
    }

    #[test]
    fn a_rule_is_dropped_inside_a_quote_where_jira_refuses_it() {
        assert_eq!(
            content("> said\n>\n> ---"),
            json!([{
                "type": "blockquote",
                "content": [
                    { "type": "paragraph", "content": [{ "type": "text", "text": "said" }] },
                ],
            }])
        );
    }

    #[test]
    fn a_line_break_is_a_hard_break_and_a_soft_one_stays_text() {
        assert_eq!(
            content("a\\\nb"),
            json!([{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "a" },
                    { "type": "hardBreak" },
                    { "type": "text", "text": "b" },
                ],
            }])
        );
        assert_eq!(
            content("a\nb"),
            json!([{
                "type": "paragraph",
                "content": [{ "type": "text", "text": "a\nb" }],
            }])
        );
    }

    #[test]
    fn a_link_reference_becomes_the_link_it_names() {
        assert_eq!(
            content("see [docs][d]\n\n[d]: https://x.test/a"),
            json!([{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "see " },
                    { "type": "text", "text": "docs", "marks": [
                        { "type": "link", "attrs": { "href": "https://x.test/a" } },
                    ] },
                ],
            }])
        );
    }

    #[test]
    fn a_body_written_and_read_back_says_the_same_thing() {
        let markdown = "# Title\n\nA **bold** line with `code` and [a link](https://x.test).\n\n\
- one\n- two\n\n```\nplain\n```\n\n> quoted\n\n| a | b |\n| --- | --- |\n| 1 | 2 |";
        let document = to_adf(markdown);
        assert!(!has_unwritable_content(Some(&document)));
        assert_eq!(adf_to_markdown(Some(&document)), markdown);
    }
}
