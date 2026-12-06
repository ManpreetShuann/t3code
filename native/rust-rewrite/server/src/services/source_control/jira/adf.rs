//! Jira Cloud's rich text (Atlassian Document Format) read as the markdown
//! every client edits, ported from `packages/issue-tracker-jira/src/server/adf.ts`.
//!
//! Reading keeps what markdown can say and names the rest. `markdown` writes the
//! other way, and `has_unwritable_content` reports what that direction would
//! drop, so an edit of such a description is refused rather than silently
//! flattening it.

use serde_json::Value;

/// A node of the document: an object whose `type` is a string.
pub fn is_node(value: &Value) -> bool {
    value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|_| value.is_object())
}

fn kind(node: &Value) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or_default()
}

pub fn children(node: &Value) -> Vec<&Value> {
    node.get("content")
        .and_then(Value::as_array)
        .map(|content| content.iter().filter(|child| is_node(child)).collect())
        .unwrap_or_default()
}

/// An attribute with something in it.
fn attr<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get("attrs")
        .and_then(|attrs| attrs.get(key))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn marks(node: &Value) -> Vec<&Value> {
    node.get("marks")
        .and_then(Value::as_array)
        .map(|marks| marks.iter().filter(|mark| is_node(mark)).collect())
        .unwrap_or_default()
}

fn number(node: &Value, key: &str) -> Option<f64> {
    let value = node.get("attrs")?.get(key)?;
    match value {
        Value::Number(found) => found.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric()
}

/// Jira's literal characters that markdown would read as syntax; `_` inside a
/// word is inert.
fn escape(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut escaped = String::with_capacity(text.len());
    for (at, character) in characters.iter().enumerate() {
        let syntax = matches!(character, '\\' | '`' | '*' | '~' | '[' | ']' | '<' | '&');
        let loose = *character == '_'
            && (at == 0
                || !is_word(characters[at - 1])
                || at + 1 == characters.len()
                || !is_word(characters[at + 1]));
        if syntax || loose {
            escaped.push('\\');
        }
        escaped.push(*character);
    }
    escaped
}

/// Line openers that would make a paragraph a heading, quote, list or setext
/// underline.
fn escape_line_starts(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            let lead: usize = line
                .chars()
                .take_while(|character| *character == ' ' || *character == '\t')
                .map(char::len_utf8)
                .sum();
            let rest = &line[lead..];
            if rest.starts_with(['#', '>', '+', '=', '-']) {
                return format!("{}\\{rest}", &line[..lead]);
            }
            let digits: usize = rest
                .chars()
                .take_while(|character| character.is_ascii_digit())
                .count();
            if digits > 0 && rest[digits..].starts_with(['.', ')']) {
                return format!("{}\\{}", &line[..lead + digits], &rest[digits..]);
            }
            line.to_owned()
        })
        .collect();
    lines.join("\n")
}

/// A backtick run longer than any inside `code`, so the code cannot close its
/// own fence.
fn fence(code: &str, least: usize) -> String {
    let mut longest = least;
    let mut run = 0usize;
    for character in code.chars() {
        if character == '`' {
            run += 1;
            longest = longest.max(run + 1);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest)
}

fn code_span(code: &str) -> String {
    // A space keeps an edge backtick off the fence; markdown strips one from
    // each end.
    let spaced = {
        let mut inner: Vec<char> = code.chars().collect();
        let first = inner.first().copied();
        let last = inner.pop();
        if !inner.is_empty() {
            inner.remove(0);
        }
        first == Some(' ') && last == Some(' ') && inner.iter().any(|character| *character != ' ')
    };
    let pad = if code.starts_with('`') || code.ends_with('`') || spaced {
        " "
    } else {
        ""
    };
    let ticks = fence(code, 1);
    format!("{ticks}{pad}{code}{pad}{ticks}")
}

const ATTACHMENT: &str = "_(attachment, open in Jira to view)_";

fn escape_each(text: &str, syntax: &[char]) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if syntax.contains(&character) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// A link destination markdown reads back whole: parentheses escaped, spaces in
/// angle brackets.
fn linked(text: &str, marks: &[&Value]) -> String {
    let href = marks
        .iter()
        .find(|mark| kind(mark) == "link")
        .and_then(|mark| mark.get("attrs"))
        .and_then(|attrs| attrs.get("href"))
        .and_then(Value::as_str);
    let Some(href) = href else {
        return text.to_owned();
    };
    if href.chars().any(char::is_whitespace) {
        format!("[{text}](<{}>)", escape_each(href, &['\\', '<', '>']))
    } else {
        format!("[{text}]({})", escape_each(href, &['\\', '(', ')']))
    }
}

fn inline(node: &Value) -> String {
    match kind(node) {
        "text" => {
            let marked = marks(node);
            let raw = node.get("text").and_then(Value::as_str).unwrap_or_default();
            if marked.iter().any(|mark| kind(mark) == "code") {
                return linked(&code_span(raw), &marked);
            }
            // A delimiter beside whitespace does not close, so edge spaces stay
            // outside the marks.
            let core = raw.trim();
            if core.is_empty() {
                return raw.to_owned();
            }
            let before = &raw[..raw.len() - raw.trim_start().len()];
            let after = &raw[raw.trim_end().len()..];
            let mut text = escape(core);
            for mark in &marked {
                match kind(mark) {
                    "strong" => text = format!("**{text}**"),
                    "em" => text = format!("*{text}*"),
                    "strike" => text = format!("~~{text}~~"),
                    _ => {}
                }
            }
            format!("{before}{}{after}", linked(&text, &marked))
        }
        "hardBreak" => "\\\n".to_owned(),
        "mention" => attr(node, "text").unwrap_or("@someone").to_owned(),
        "emoji" => attr(node, "text")
            .or_else(|| attr(node, "shortName"))
            .unwrap_or_default()
            .to_owned(),
        "inlineCard" => attr(node, "url").unwrap_or_default().to_owned(),
        "status" => attr(node, "text").unwrap_or_default().to_owned(),
        "date" => number(node, "timestamp")
            .filter(|at| at.is_finite())
            .and_then(|at| jiff::Timestamp::from_millisecond(at as i64).ok())
            .map(|at| format!("{at:.3}")[..10].to_owned())
            .unwrap_or_default(),
        "mediaInline" => ATTACHMENT.to_owned(),
        _ => children(node).iter().map(|child| inline(child)).collect(),
    }
}

fn inlines(node: &Value) -> String {
    children(node).iter().map(|child| inline(child)).collect()
}

fn indent(text: &str, prefix: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                prefix.trim_end().to_owned()
            } else {
                format!("{prefix}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn list(node: &Value, marker: &dyn Fn(usize) -> String) -> String {
    children(node)
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let lead = marker(index);
            // Paragraphs keep a blank line between them, or they read back as
            // one; so does a nested ordered list not starting at 1, which
            // markdown would read as the paragraph's next line.
            let own = children(item);
            let mut body = String::new();
            for (at, child) in own.iter().enumerate() {
                body.push_str(&block(child));
                match own.get(at + 1) {
                    None => {}
                    Some(next) => {
                        let loose = kind(next) == "paragraph"
                            || (kind(next) == "orderedList"
                                && number(next, "order").unwrap_or(1.0) != 1.0);
                        body.push_str(if loose { "\n\n" } else { "\n" });
                    }
                }
            }
            let padded = indent(&body, &" ".repeat(lead.len()));
            let trimmed = padded.get(lead.len()..).unwrap_or_default();
            format!("{lead}{trimmed}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn table(node: &Value) -> String {
    let rows: Vec<Vec<String>> = children(node)
        .iter()
        .map(|row| {
            children(row)
                .iter()
                .map(|cell| {
                    blocks(&children(cell), " ")
                        .replace("\\\n", " ")
                        .replace('\n', " ")
                        .replace('|', "\\|")
                })
                .collect()
        })
        .collect();
    // Merged cells leave rows of different lengths; the widest row sets the
    // column count.
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let Some(head) = rows.first() else {
        return String::new();
    };
    if width == 0 {
        return String::new();
    }
    let line = |cells: &[String]| {
        let mut row = cells.to_vec();
        row.resize(width, String::new());
        format!("| {} |", row.join(" | "))
    };
    let mut lines = vec![line(head), line(&vec!["---".to_owned(); width])];
    lines.extend(rows.iter().skip(1).map(|row| line(row)));
    lines.join("\n")
}

fn block(node: &Value) -> String {
    match kind(node) {
        "paragraph" => escape_line_starts(&inlines(node)),
        "heading" => {
            let level = number(node, "level")
                .filter(|level| *level >= 1.0)
                .unwrap_or(1.0)
                .min(6.0) as usize;
            // A trailing `#` would read as the heading's closing sequence.
            let text = inlines(node);
            let hashes = text.len() - text.trim_end_matches('#').len();
            let text = if hashes == 0 {
                text
            } else {
                format!(
                    "{}\\{}",
                    &text[..text.len() - hashes],
                    &text[text.len() - hashes..]
                )
            };
            format!("{} {text}", "#".repeat(level))
        }
        "bulletList" => list(node, &|_| "- ".to_owned()),
        "orderedList" => {
            let start = number(node, "order")
                .filter(|order| *order != 0.0 && order.is_finite())
                .unwrap_or(1.0) as i64;
            list(node, &move |index| format!("{}. ", start + index as i64))
        }
        "taskList" => children(node)
            .iter()
            .map(|item| {
                let done = item
                    .get("attrs")
                    .and_then(|attrs| attrs.get("state"))
                    .and_then(Value::as_str)
                    == Some("DONE");
                format!("- [{}] {}", if done { "x" } else { " " }, inlines(item))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "codeBlock" => {
            let code: String = children(node)
                .iter()
                .map(|child| {
                    child
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                })
                .collect();
            let ticks = fence(&code, 3);
            format!(
                "{ticks}{}\n{code}\n{ticks}",
                attr(node, "language").unwrap_or_default()
            )
        }
        "blockquote" | "panel" => indent(&blocks(&children(node), "\n\n"), "> "),
        "rule" => "---".to_owned(),
        "expand" | "nestedExpand" => {
            let body = blocks(&children(node), "\n\n");
            match attr(node, "title") {
                None => body,
                Some(title) => format!("**{title}**\n\n{body}"),
            }
        }
        "table" => table(node),
        "mediaSingle" | "mediaGroup" => ATTACHMENT.to_owned(),
        "blockCard" | "embedCard" => attr(node, "url").unwrap_or_default().to_owned(),
        _ => {
            if node.get("content").is_none() {
                inline(node)
            } else {
                blocks(&children(node), "\n\n")
            }
        }
    }
}

fn blocks(nodes: &[&Value], separator: &str) -> String {
    nodes
        .iter()
        .map(|node| block(node))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// Markdown for a description or comment body; empty for none. Jira sends null
/// for no text, and an old issue's description as a plain string.
pub fn adf_to_markdown(document: Option<&Value>) -> String {
    match document {
        Some(Value::String(text)) => text.clone(),
        Some(document) if is_node(document) => blocks(&children(document), "\n\n"),
        _ => String::new(),
    }
}

/// What `markdown::to_adf` cannot write back, so rewriting the text would drop
/// it from Jira.
const UNWRITABLE: [&str; 19] = [
    "media",
    "mediaSingle",
    "mediaGroup",
    "mediaInline",
    "extension",
    "bodiedExtension",
    "inlineExtension",
    "layoutSection",
    "decisionList",
    "mention",
    "emoji",
    "status",
    "date",
    "expand",
    "nestedExpand",
    "panel",
    "inlineCard",
    "blockCard",
    "embedCard",
];

const WRITABLE_MARKS: [&str; 5] = ["link", "code", "strong", "em", "strike"];

fn merged(node: &Value) -> bool {
    number(node, "colspan").unwrap_or(1.0) > 1.0 || number(node, "rowspan").unwrap_or(1.0) > 1.0
}

pub fn has_unwritable_content(document: Option<&Value>) -> bool {
    let Some(document) = document.filter(|document| is_node(document)) else {
        return false;
    };
    let own = children(document);
    UNWRITABLE.contains(&kind(document))
        || merged(document)
        // A table cell is written back as one paragraph.
        || ((kind(document) == "tableCell" || kind(document) == "tableHeader")
            && (own.len() > 1
                || own.iter().any(|child| kind(child) != "paragraph")
                // A line break in a cell is written back as a space.
                || own
                    .iter()
                    .any(|child| children(child).iter().any(|leaf| kind(leaf) == "hardBreak"))))
        // A checklist is written back flat, so one nested in another would be lost.
        || (kind(document) == "taskList" && own.iter().any(|child| kind(child) == "taskList"))
        || marks(document)
            .iter()
            .any(|mark| !WRITABLE_MARKS.contains(&kind(mark)))
        || own
            .iter()
            .any(|child| has_unwritable_content(Some(child)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn markdown(document: Value) -> String {
        adf_to_markdown(Some(&document))
    }

    fn doc(content: Value) -> Value {
        json!({ "type": "doc", "version": 1, "content": content })
    }

    fn paragraph(text: &str) -> Value {
        json!({ "type": "paragraph", "content": [{ "type": "text", "text": text }] })
    }

    #[test]
    fn nothing_is_an_empty_body() {
        assert_eq!(adf_to_markdown(None), "");
        assert_eq!(adf_to_markdown(Some(&Value::Null)), "");
        assert_eq!(adf_to_markdown(Some(&json!("plain text"))), "plain text");
        assert_eq!(markdown(doc(json!([]))), "");
    }

    #[test]
    fn marks_wrap_the_words_and_not_the_spaces_around_them() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "paragraph",
                "content": [
                    { "type": "text", "text": "a " },
                    { "type": "text", "text": "bold ", "marks": [{ "type": "strong" }] },
                    { "type": "text", "text": "x", "marks": [
                        { "type": "em" }, { "type": "strike" },
                    ] },
                ],
            }]))),
            "a **bold** ~~*x*~~"
        );
    }

    #[test]
    fn a_link_keeps_its_destination_readable() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "docs",
                    "marks": [{ "type": "link", "attrs": { "href": "https://x.test/a(b)" } }],
                }],
            }]))),
            "[docs](https://x.test/a\\(b\\))"
        );
        assert_eq!(
            markdown(doc(json!([{
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "docs",
                    "marks": [{ "type": "link", "attrs": { "href": "https://x.test/a b" } }],
                }],
            }]))),
            "[docs](<https://x.test/a b>)"
        );
    }

    #[test]
    fn jira_syntax_is_escaped_so_it_reads_back_the_same() {
        assert_eq!(
            markdown(doc(json!([paragraph("a_b _c_ *x* [1] <tag> & 2 > 1")]))),
            "a_b \\_c\\_ \\*x\\* \\[1\\] \\<tag> \\& 2 > 1"
        );
        assert_eq!(
            markdown(doc(json!([paragraph("# not a heading")]))),
            "\\# not a heading"
        );
        assert_eq!(
            markdown(doc(json!([paragraph("1. not a list")]))),
            "1\\. not a list"
        );
    }

    #[test]
    fn a_code_span_cannot_close_its_own_fence() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "paragraph",
                "content": [{ "type": "text", "text": "a ` b", "marks": [{ "type": "code" }] }],
            }]))),
            "``a ` b``"
        );
        assert_eq!(
            markdown(doc(json!([{
                "type": "paragraph",
                "content": [{ "type": "text", "text": "`x`", "marks": [{ "type": "code" }] }],
            }]))),
            "`` `x` ``"
        );
    }

    #[test]
    fn a_nested_list_is_indented_under_its_item() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "bulletList",
                "content": [{
                    "type": "listItem",
                    "content": [
                        paragraph("one"),
                        { "type": "bulletList", "content": [{
                            "type": "listItem",
                            "content": [paragraph("deep")],
                        }] },
                    ],
                }],
            }]))),
            "- one\n  - deep"
        );
    }

    #[test]
    fn an_ordered_list_counts_from_its_own_start() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "orderedList",
                "attrs": { "order": 3 },
                "content": [
                    { "type": "listItem", "content": [paragraph("c")] },
                    { "type": "listItem", "content": [paragraph("d")] },
                ],
            }]))),
            "3. c\n4. d"
        );
    }

    #[test]
    fn a_table_is_as_wide_as_its_widest_row() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "table",
                "content": [
                    { "type": "tableRow", "content": [
                        { "type": "tableHeader", "content": [paragraph("a")] },
                        { "type": "tableHeader", "content": [paragraph("b|c")] },
                    ] },
                    { "type": "tableRow", "content": [
                        { "type": "tableCell", "content": [paragraph("1")] },
                    ] },
                ],
            }]))),
            "| a | b\\|c |\n| --- | --- |\n| 1 |  |"
        );
    }

    #[test]
    fn a_checklist_keeps_its_boxes() {
        assert_eq!(
            markdown(doc(json!([{
                "type": "taskList",
                "content": [
                    { "type": "taskItem", "attrs": { "state": "DONE" },
                      "content": [{ "type": "text", "text": "done" }] },
                    { "type": "taskItem", "attrs": { "state": "TODO" },
                      "content": [{ "type": "text", "text": "open" }] },
                ],
            }]))),
            "- [x] done\n- [ ] open"
        );
    }

    #[test]
    fn what_markdown_cannot_say_is_named_instead() {
        assert_eq!(
            markdown(doc(json!([
                { "type": "mediaSingle", "content": [{ "type": "media", "attrs": {} }] },
                { "type": "paragraph", "content": [
                    { "type": "mention", "attrs": { "text": "@Ada" } },
                    { "type": "text", "text": " see " },
                    { "type": "status", "attrs": { "text": "DONE" } },
                ] },
            ]))),
            format!("{ATTACHMENT}\n\n@Ada see DONE")
        );
    }

    #[test]
    fn a_quote_and_a_panel_read_as_a_quote() {
        assert_eq!(
            markdown(doc(json!([
                { "type": "blockquote", "content": [paragraph("said"), paragraph("twice")] },
                { "type": "rule" },
                { "type": "codeBlock", "attrs": { "language": "rust" },
                  "content": [{ "type": "text", "text": "fn x() {}" }] },
            ]))),
            "> said\n>\n> twice\n\n---\n\n```rust\nfn x() {}\n```"
        );
    }

    #[test]
    fn a_body_with_content_markdown_would_drop_is_named_unwritable() {
        assert!(has_unwritable_content(Some(&doc(json!([{
            "type": "paragraph",
            "content": [{ "type": "mention", "attrs": { "text": "@Ada" } }],
        }])))));
        assert!(has_unwritable_content(Some(&doc(json!([{
            "type": "paragraph",
            "content": [{ "type": "text", "text": "x", "marks": [{ "type": "textColor" }] }],
        }])))));
        assert!(has_unwritable_content(Some(&doc(json!([{
            "type": "table",
            "content": [{ "type": "tableRow", "content": [
                { "type": "tableCell", "attrs": { "colspan": 2 }, "content": [paragraph("a")] },
            ] }],
        }])))));
        assert!(!has_unwritable_content(Some(&doc(json!([
            paragraph("plain"),
            { "type": "bulletList", "content": [{
                "type": "listItem", "content": [paragraph("one")],
            }] },
        ])))));
        assert!(!has_unwritable_content(None));
    }
}
