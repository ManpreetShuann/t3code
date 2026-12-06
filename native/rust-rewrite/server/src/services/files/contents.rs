//! `projects.searchContents`: a line search over the files the path index
//! holds, with the original's match shape (UTF-16 ranges, 512-unit lines,
//! 100 matching lines a file, whole-word checks and regex fallback).

use std::{
    fs::File,
    io::Read,
    sync::LazyLock,
    time::{Duration, Instant},
};

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use super::entries::{root_or_error, walk};
use super::fs_ops::blocking;
use super::paths::{Access, normalize};
use super::wire::{EntryKind, SearchContentsInput};

const MAX_MATCHES_PER_FILE: usize = 100;
const LINE_MAX_LENGTH: usize = 512;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Git's binary check reads this far for a NUL byte.
const BINARY_PROBE_BYTES: usize = 8000;
const TIME_BUDGET: Duration = Duration::from_secs(5);
/// The original caps git grep's output here.
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

static WORD_CHARACTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}_]$").expect("valid regex"));

fn is_word(character: Option<char>) -> bool {
    character.is_some_and(|c| {
        let mut buffer = [0u8; 4];
        WORD_CHARACTER.is_match(c.encode_utf8(&mut buffer))
    })
}

/// `isWholeWordRange`, on byte offsets into `line`.
fn is_whole_word(line: &str, start: usize, end: usize) -> bool {
    if end <= start {
        return false;
    }
    let before = line[..start].chars().next_back();
    let first = line[start..].chars().next();
    let last = line[..end].chars().next_back();
    let after = line[end..].chars().next();
    let left = start == 0 || !is_word(before) || !is_word(first);
    let right = end >= line.len() || !is_word(after) || !is_word(last);
    left && right
}

fn utf16_offset(line: &str, byte: usize) -> usize {
    line[..byte].encode_utf16().count()
}

/// The shown line: the first 512 UTF-16 units, one fewer when the cut would
/// split a surrogate pair.
fn shown_line(line: &str) -> &str {
    let mut units = 0;
    for (index, c) in line.char_indices() {
        let next = units + c.len_utf16();
        if next > LINE_MAX_LENGTH {
            return &line[..index];
        }
        units = next;
    }
    line
}

struct Matcher {
    regex: Regex,
    whole_word: bool,
}

fn build_matcher(input: &SearchContentsInput) -> (Matcher, Option<String>) {
    let literal = || {
        RegexBuilder::new(&regex::escape(&input.query))
            .case_insensitive(!input.case_sensitive)
            .build()
            .expect("an escaped pattern compiles")
    };
    let (regex, fallback) = if input.use_regex {
        // The original asks for `(?i)` ahead of the pattern when case does not matter.
        let pattern = if input.case_sensitive {
            input.query.clone()
        } else {
            format!("(?i){}", input.query)
        };
        match Regex::new(&pattern) {
            Ok(regex) => (regex, None),
            Err(error) => (literal(), Some(error.to_string())),
        }
    } else {
        (literal(), None)
    };
    (
        Matcher {
            regex,
            whole_word: input.whole_word,
        },
        fallback,
    )
}

fn read_text(path: &std::path::Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes).ok()?;
    if bytes[..bytes.len().min(BINARY_PROBE_BYTES)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn search_file(
    path: &str,
    text: &str,
    matcher: &Matcher,
    out: &mut Vec<Value>,
    budget: usize,
) -> usize {
    let mut used = 0;
    let mut lines_matched = 0;
    for (index, raw_line) in text.split('\n').enumerate() {
        if lines_matched >= MAX_MATCHES_PER_FILE || out.len() > budget {
            break;
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if !matcher.regex.is_match(line) {
            continue;
        }
        let ranges: Vec<(usize, usize)> = matcher
            .regex
            .find_iter(line)
            .map(|found| (found.start(), found.end()))
            .filter(|&(start, end)| end > start)
            .filter(|&(start, end)| !matcher.whole_word || is_whole_word(line, start, end))
            .collect();
        if matcher.whole_word && ranges.is_empty() {
            continue;
        }
        lines_matched += 1;
        let shown = shown_line(line);
        let match_ranges: Vec<Value> = ranges
            .iter()
            .filter(|&&(_, end)| end <= shown.len())
            .map(|&(start, end)| {
                json!({ "start": utf16_offset(line, start), "end": utf16_offset(line, end) })
            })
            .collect();
        used += path.len() + shown.len() + 16;
        out.push(json!({
            "path": path,
            "lineNumber": index + 1,
            "lineContent": shown,
            "matchRanges": match_ranges,
        }));
    }
    used
}

pub async fn search(access: Access, input: SearchContentsInput) -> Result<Value, Value> {
    let search = Some((input.query.as_str(), input.limit));
    let root = root_or_error(&access, &input.cwd, "ProjectSearchContentsError", search)?;
    blocking(move || {
        let deadline = Instant::now() + TIME_BUDGET;
        let index = walk(&access, &root);
        let mut files: Vec<&str> = index
            .entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::File)
            .map(|entry| entry.path.as_str())
            .collect();
        files.sort_unstable();
        let (matcher, regex_fallback_error) = build_matcher(&input);
        let mut matches = Vec::new();
        let mut output_bytes = 0;
        let mut cut_short = index.truncated;
        for path in files {
            if matches.len() > input.limit {
                break;
            }
            if Instant::now() >= deadline || output_bytes >= MAX_OUTPUT_BYTES {
                cut_short = true;
                break;
            }
            let absolute = normalize(&root.join(path));
            // Links resolve inside the workspace by construction; the server's state stays out.
            let readable = std::fs::canonicalize(&absolute).is_ok_and(|real| access.allows(&real));
            if !readable {
                continue;
            }
            if let Some(text) = read_text(&absolute) {
                output_bytes += search_file(path, &text, &matcher, &mut matches, input.limit);
            }
        }
        let truncated = matches.len() > input.limit || cut_short;
        matches.truncate(input.limit);
        let mut result = json!({ "matches": matches, "truncated": truncated });
        if let Some(error) = regex_fallback_error {
            result["regexFallbackError"] = error.into();
        }
        Ok(result)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_word_edges_follow_the_original() {
        assert!(is_whole_word("let foo = 1", 4, 7));
        assert!(!is_whole_word("let food = 1", 4, 7));
        assert!(is_whole_word("foo-bar", 0, 3));
        assert!(!is_whole_word("éfoo", 2, 5));
        assert!(!is_whole_word("x", 0, 0));
    }

    #[test]
    fn shows_512_units_without_splitting_pairs() {
        let long = "a".repeat(600);
        assert_eq!(shown_line(&long).len(), 512);
        let pair = format!("{}😀b", "a".repeat(511));
        assert_eq!(shown_line(&pair).encode_utf16().count(), 511);
        assert_eq!(utf16_offset("😀ab", 5), 3);
    }

    #[test]
    fn invalid_regex_falls_back_to_a_literal() {
        let input = SearchContentsInput {
            cwd: "/".into(),
            query: "(a".into(),
            limit: 5,
            case_sensitive: false,
            whole_word: false,
            use_regex: true,
        };
        let (matcher, fallback) = build_matcher(&input);
        assert!(fallback.is_some_and(|error| error.contains("unclosed group")));
        assert!(matcher.regex.is_match("x(A"));
    }
}
