//! What `orchestration.searchThread` counts in: the folded occurrence count of
//! `packages/shared/src/threadSearch.ts`, and the searchable segments of
//! `packages/shared/src/threadFindText.ts`.
//!
//! [`count_occurrences`] is the original, unit for unit.
//!
//! [`segments`] is the slice's one approximation, and the reason
//! `tasks/RUST-SWARM-ORCH-READ2.md` records a gap for this method. The
//! original renders each message through the chat client's own Markdown
//! pipeline — `remark-parse`, the app's `remarkAssistantInsights`, the chat
//! remark and rehype plugin lists, then `remark-rehype` — and searches the
//! rendered text, so an offset is an offset into rendered Markdown. Porting
//! that means porting the chat renderer. Instead this walks `pulldown-cmark`
//! events and cuts a segment at every block boundary the original's
//! `THREAD_FIND_BLOCK_TAGS` cuts at, which gives the same segments for
//! ordinary prose, emphasis, headings, lists, tables, block quotes and code.
//!
//! Where it differs, and so where a count can differ from the original's:
//!
//! * a Markdown link, an image or inline code that resolves to a file in the
//!   thread's working directory is indexed here by its own text, not by the
//!   file-link label the client draws (`resolveMarkdownFileLink`,
//!   `fileLinkLabel`);
//! * an assistant citation's quote card, a Codex artifact template and an
//!   inline skill chip are indexed as written rather than as drawn;
//! * raw HTML inside a message is indexed as its source text;
//! * a proposed plan's preamble is indexed, where
//!   `stripDisplayedPlanMarkdown` drops it.
//!
//! None of those changes which messages match, only how many times a query
//! matches inside one, so the find bar can land on a different occurrence of
//! a message that does contain the query.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::fold::{string, units};

/// `foldCharacters`: ς folds to σ, and a curly apostrophe to a straight one.
fn fold_characters(unit: u16) -> u16 {
    match unit {
        0x3c2 => 0x3c3,
        0x2018 | 0x2019 => 0x27,
        other => other,
    }
}

/// `foldThreadSearchCase`, which keeps source offsets: a character whose
/// lowercase is a different length is left as it is, and lowercasing İ drops
/// the combining dot it adds.
fn fold_case(text: &[u16]) -> Vec<u16> {
    let lowered: Vec<u16> = units(&string(text).to_lowercase())
        .into_iter()
        .map(fold_characters)
        .collect();
    if lowered.len() == text.len() {
        return lowered;
    }
    let mut folded: Vec<u16> = Vec::with_capacity(text.len());
    for character in string(text).chars() {
        let mut source = [0u16; 2];
        let source = character.encode_utf16(&mut source);
        let lowered: Vec<u16> = units(&character.to_lowercase().collect::<String>())
            .into_iter()
            .map(fold_characters)
            .collect();
        // `.replace("i̇", "i")`.
        let lowered = match lowered.as_slice() {
            [0x69, 0x307, rest @ ..] => {
                let mut dotless = vec![0x69u16];
                dotless.extend_from_slice(rest);
                dotless
            }
            _ => lowered,
        };
        if lowered.len() == source.len() {
            folded.extend_from_slice(&lowered);
        } else {
            folded.extend_from_slice(source);
        }
    }
    folded
}

/// `countThreadSearchOccurrences`: how many times `query` reads in `text`,
/// ignoring case, final sigma and apostrophe shape.
pub fn count_occurrences(text: &[u16], query: &[u16]) -> usize {
    if text.is_empty() || query.is_empty() {
        return 0;
    }
    let folded_text = fold_case(text);
    let folded_query = fold_case(query);
    if folded_query.is_empty() || folded_text.len() < folded_query.len() {
        return 0;
    }
    let mut count = 0;
    let mut cursor = 0;
    while cursor + folded_query.len() <= folded_text.len() {
        let Some(offset) = (cursor..=folded_text.len() - folded_query.len()).find(|start| {
            &folded_text[*start..*start + folded_query.len()] == folded_query.as_slice()
        }) else {
            break;
        };
        count += 1;
        cursor = offset + folded_query.len();
    }
    count
}

/// Which message a set of segments comes from, as `textKey` names it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Plan,
}

/// `ATTACHMENT_ONLY_BOOTSTRAP_PROMPT`.
const ATTACHMENT_ONLY_BOOTSTRAP_PROMPT: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";

/// `isAttachmentOnlyBootstrapPrompt`: clients hide this prompt, so find must
/// not match text nobody can see.
fn attachment_only_bootstrap_prompt(text: &str) -> bool {
    let rest = match text.get(..11) {
        Some(prefix) if prefix.eq_ignore_ascii_case("ultrathink:") => {
            text[11..].trim_start_matches(|character: char| character.is_whitespace())
        }
        _ => text,
    };
    rest == ATTACHMENT_ONLY_BOOTSTRAP_PROMPT
}

/// `searchableMessageSegments` and `searchablePlanSegments`.
pub fn searchable_segments(role: Role, text: &str, streaming: bool) -> Vec<String> {
    match role {
        Role::Plan => {
            let mut all = vec![plan_title(text).unwrap_or_else(|| "Proposed plan".to_owned())];
            all.extend(segments(text));
            all
        }
        Role::User => {
            if attachment_only_bootstrap_prompt(text) {
                return Vec::new();
            }
            // The user renderer applies remark-breaks: a soft break is a
            // rendered Find segment boundary, like a hard break.
            segments_with_soft_breaks(text, true)
        }
        Role::Assistant => {
            if !streaming && text.trim().is_empty() {
                return segments("(empty response)");
            }
            segments(text)
        }
    }
}

/// `proposedPlanTitle`: the first heading's text, however it is written.
fn plan_title(markdown: &str) -> Option<String> {
    let markdown = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let mut parser = Parser::new_ext(markdown, options()).into_offset_iter();
    while let Some((event, _)) = parser.next() {
        if !matches!(event, Event::Start(Tag::Heading { .. })) {
            continue;
        }
        let mut heading = String::new();
        for (event, _) in parser.by_ref() {
            match event {
                Event::End(TagEnd::Heading(_)) => break,
                Event::Text(text) | Event::Code(text) => heading.push_str(&text),
                Event::SoftBreak | Event::HardBreak => heading.push(' '),
                _ => {}
            }
        }
        let heading = heading.trim();
        if !heading.is_empty() {
            return Some(heading.to_owned());
        }
    }
    None
}

fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
}

/// `markdownThreadFindText`: the text of each block of the rendered message,
/// in order, with blank blocks left out.
pub fn segments(markdown: &str) -> Vec<String> {
    segments_with_soft_breaks(markdown, false)
}

fn segments_with_soft_breaks(markdown: &str, split_soft_breaks: bool) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut in_code_block = false;
    let mut in_image = 0usize;
    let flush = |text: &mut String, all: &mut Vec<String>| {
        if !text.trim().is_empty() {
            all.push(std::mem::take(text));
        } else {
            text.clear();
        }
    };
    for event in Parser::new_ext(markdown, options()) {
        match event {
            Event::Start(tag) => {
                if let Tag::CodeBlock(_) = tag {
                    in_code_block = true;
                }
                if block_start(&tag) {
                    flush(&mut text, &mut all);
                }
                // An image draws no text of its own, and its alt text is a
                // property rather than a child, so the original indexes none.
                if matches!(tag, Tag::Image { .. }) {
                    in_image += 1;
                }
            }
            Event::End(end) => {
                if matches!(end, TagEnd::CodeBlock) {
                    in_code_block = false;
                }
                if matches!(end, TagEnd::Image) {
                    in_image = in_image.saturating_sub(1);
                }
                if block_end(&end) {
                    flush(&mut text, &mut all);
                }
            }
            Event::Text(value) | Event::Html(value) | Event::InlineHtml(value) => {
                if in_image > 0 {
                    // An image's alt text is a property, not drawn text.
                } else if in_code_block {
                    text.push_str(&value);
                } else {
                    push_single_line(&mut text, &value);
                }
            }
            Event::Code(value) => {
                if in_image == 0 {
                    push_single_line(&mut text, &value);
                }
            }
            Event::SoftBreak if split_soft_breaks => flush(&mut text, &mut all),
            Event::SoftBreak => text.push(' '),
            // `br` is one of the original's block tags.
            Event::HardBreak | Event::Rule => flush(&mut text, &mut all),
            _ => {}
        }
    }
    flush(&mut text, &mut all);
    all
}

fn push_single_line(text: &mut String, value: &str) {
    let mut characters = value.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                text.push(' ');
            }
            '\n' => text.push(' '),
            other => text.push(other),
        }
    }
}

fn block_start(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::List(_)
            | Tag::Item
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::HtmlBlock
            | Tag::FootnoteDefinition(_)
    )
}

fn block_end(end: &TagEnd) -> bool {
    matches!(
        end,
        TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::Table
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::TableCell
            | TagEnd::HtmlBlock
            | TagEnd::FootnoteDefinition
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_block_is_its_own_segment() {
        assert_eq!(
            segments("# Title\n\nFirst **bold** line.\n\n- one\n- two\n"),
            vec!["Title", "First bold line.", "one", "two"]
        );
    }

    #[test]
    fn a_code_block_keeps_its_line_breaks() {
        assert_eq!(
            segments("text\n\n```rust\nlet a = 1;\nlet b = 2;\n```\n"),
            vec!["text", "let a = 1;\nlet b = 2;\n"]
        );
    }

    #[test]
    fn a_soft_break_joins_a_paragraphs_lines() {
        assert_eq!(segments("one\ntwo"), vec!["one two"]);
    }

    #[test]
    fn a_user_soft_break_splits_search_phrases_without_hiding_adjacent_text() {
        let count = |role: Role, markdown: &str, query: &str| {
            searchable_segments(role, markdown, false)
                .iter()
                .map(|text| count_occurrences(&units(text), &units(query)))
                .sum::<usize>()
        };
        for ending in ["\n", "\r\n", "\r"] {
            let text = format!("left{ending}right");
            assert_eq!(count(Role::User, &text, "left right"), 0);
            assert_eq!(count(Role::User, &text, "left"), 1);
            assert_eq!(count(Role::User, &text, "right"), 1);
            assert_eq!(count(Role::Assistant, &text, "left right"), 1);
        }
    }

    #[test]
    fn an_empty_assistant_reply_is_indexed_by_its_fallback() {
        assert_eq!(
            searchable_segments(Role::Assistant, "   ", false),
            vec!["(empty response)"]
        );
        assert_eq!(
            searchable_segments(Role::Assistant, "   ", true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_hidden_attachment_prompt_is_not_indexed() {
        assert_eq!(
            searchable_segments(Role::User, ATTACHMENT_ONLY_BOOTSTRAP_PROMPT, false),
            Vec::<String>::new()
        );
        assert_eq!(
            searchable_segments(
                Role::User,
                &format!("Ultrathink:\n{ATTACHMENT_ONLY_BOOTSTRAP_PROMPT}"),
                false
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_plan_is_indexed_by_its_title_first() {
        let segments = searchable_segments(Role::Plan, "## Ship the port\n\nStep one.\n", false);
        assert_eq!(segments[0], "Ship the port");
        assert!(segments.contains(&"Step one.".to_owned()));
        assert_eq!(
            searchable_segments(Role::Plan, "no heading here", false)[0],
            "Proposed plan"
        );
    }

    #[test]
    fn occurrences_fold_case_sigma_and_apostrophes() {
        let count = |text: &str, query: &str| count_occurrences(&units(text), &units(query));
        assert_eq!(count("the rust port and rust again", "rust"), 2);
        assert_eq!(count("RUST and rust", "rust"), 2);
        assert_eq!(count("it’s and it's", "it's"), 2);
        assert_eq!(count("aaaa", "aa"), 2);
        assert_eq!(count("", "rust"), 0);
        assert_eq!(count("rust", ""), 0);
    }
}
