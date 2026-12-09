//! Transcript clean-up and recognition hints: `applySpeechAliases`
//! (apps/server/src/speech/customWords.ts), `removeSpeechFillerWords`
//! (speech/fillerWords.ts), `speechRecognitionWords`, and
//! `effectiveSpeechLanguage` with `cloudSpeechLanguages`
//! (packages/shared/src/speech.ts).
//!
//! The originals are JavaScript regular expressions with lookbehind and
//! lookahead, which the `regex` crate lacks. Each alternative is matched on
//! its own, in the original's order, so a lookahead that fails falls back to
//! the next alternative as JavaScript's backtracking does.

use std::sync::OnceLock;

use regex::Regex;

use super::audio::CustomWord;

/// `cloudSpeechLanguages.languages`.
const CLOUD_LANGUAGES: &[&str] = &[
    "ar", "bg", "ca", "cs", "da", "de", "el", "en", "es", "fa", "fi", "fr", "hi", "hr", "hu", "id",
    "it", "ja", "ko", "mk", "ms", "nl", "pl", "pt", "ro", "ru", "sk", "sv", "th", "tr", "uk", "ur",
    "vi", "zh",
];

const UNIVERSAL_FILLER_WORDS: &[&str] = &[
    "uh", "uhm", "umm", "uhh", "uhhh", "ehh", "ehm", "ahm", "hmm", "hm", "mmm", "хм", "ммм",
];

/// JavaScript's `\s`, which `String.prototype.trim` also strips.
const JS_SPACE: &str = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `String.prototype.trim`.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `String.prototype.length`: UTF-16 code units.
pub fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `effectiveSpeechLanguage(cloudSpeechLanguages, intent)`.
pub fn effective_language(intent: &str) -> &str {
    if intent != "auto" && CLOUD_LANGUAGES.contains(&intent) {
        intent
    } else {
        "auto"
    }
}

/// `speechRecognitionWords`: hints first, so they survive the 100-term cap.
pub fn recognition_words(hints: Option<&[String]>, words: &[CustomWord]) -> Vec<String> {
    hints
        .unwrap_or_default()
        .iter()
        .cloned()
        .chain(words.iter().map(|word| word.term.clone()))
        .take(100)
        .collect()
}

/// `text.split(/\s+/).length`.
pub fn js_space_split_count(text: &str) -> usize {
    let mut count = 1;
    let mut in_space = false;
    for c in text.chars() {
        let space = is_js_space(c);
        if space && !in_space {
            count += 1;
        }
        in_space = space;
    }
    count
}

fn class(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("pinned character class compiles"))
}

fn in_class(regex: &Regex, c: char) -> bool {
    let mut buffer = [0; 4];
    regex.is_match(c.encode_utf8(&mut buffer))
}

/// `WORD_CHARACTER` of customWords.ts: letters, marks, numbers and connector
/// punctuation, except in scripts written without spaces.
fn is_alias_word_character(c: char) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    in_class(
        class(
            r"^[[\p{L}\p{M}\p{N}\p{Pc}]--[\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}]]$",
            &CELL,
        ),
        c,
    )
}

/// `[\p{L}\p{N}_]` of fillerWords.ts.
fn is_filler_word_character(c: char) -> bool {
    static CELL: OnceLock<Regex> = OnceLock::new();
    in_class(class(r"^[\p{L}\p{N}_]$", &CELL), c)
}

/// Ordered alternatives, each anchored and case-insensitive, behind a combined
/// pattern that finds the next place any of them could start.
struct Alternatives {
    any: Regex,
    each: Vec<Regex>,
}

impl Alternatives {
    fn new(patterns: &[String]) -> Self {
        let any = Regex::new(&format!("(?i:{})", patterns.join("|")))
            .expect("escaped alternatives compile");
        let each = patterns
            .iter()
            .map(|pattern| Regex::new(&format!("^(?i:{pattern})")).expect("escaped alternative"))
            .collect();
        Self { any, each }
    }

    /// The first match at or after `from` whose preceding character passes
    /// `behind` and whose end passes `ahead`, as (start, end, alternative).
    fn find(
        &self,
        text: &str,
        mut from: usize,
        behind: impl Fn(Option<char>) -> bool,
        ahead: impl Fn(Option<char>) -> bool,
    ) -> Option<(usize, usize, usize)> {
        while from <= text.len() {
            let start = self.any.find_at(text, from)?.start();
            if behind(text[..start].chars().next_back()) {
                for (index, alternative) in self.each.iter().enumerate() {
                    if let Some(found) = alternative.find(&text[start..]) {
                        let end = start + found.end();
                        if ahead(text[end..].chars().next()) {
                            return Some((start, end, index));
                        }
                    }
                }
            }
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        }
        None
    }
}

/// `applySpeechAliases`: each dictionary spelling, matched case-insensitively
/// as a whole word with the longest spellings tried first, becomes its term.
pub fn apply_speech_aliases(text: &str, words: &[CustomWord]) -> String {
    let mut spellings: Vec<(&str, &str)> = words
        .iter()
        .flat_map(|word| {
            std::iter::once(word.term.as_str())
                .chain(word.aliases.iter().map(String::as_str))
                .map(move |spelling| (spelling, word.term.as_str()))
        })
        .collect();
    if spellings.is_empty() {
        return text.to_owned();
    }
    spellings.sort_by_key(|(spelling, _)| std::cmp::Reverse(js_length(spelling)));
    // `new Map(...)`: a later spelling with the same lowercase form wins.
    let mut lookup = std::collections::HashMap::new();
    for (spelling, term) in &spellings {
        lookup.insert(spelling.to_lowercase(), *term);
    }
    let patterns: Vec<String> = spellings
        .iter()
        .map(|(spelling, _)| regex::escape(spelling))
        .collect();
    let alternatives = Alternatives::new(&patterns);
    let outside = |c: Option<char>| !c.is_some_and(is_alias_word_character);
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some((start, end, _)) = alternatives.find(text, cursor, outside, outside) {
        output.push_str(&text[cursor..start]);
        let matched = &text[start..end];
        output.push_str(
            lookup
                .get(&matched.to_lowercase())
                .copied()
                .unwrap_or(matched),
        );
        cursor = end;
        if start == end {
            break;
        }
    }
    output.push_str(&text[cursor..]);
    output
}

/// `removeSpeechFillerWords`: hesitation sounds go, with one following comma
/// or period; the correction cue, when given, is kept as spoken.
pub fn remove_speech_filler_words(text: &str, language: Option<&str>, cue: Option<&str>) -> String {
    let base_language =
        language.and_then(|language| language.split(['-', '_']).next().map(str::to_lowercase));
    let mut words: Vec<&str> = UNIVERSAL_FILLER_WORDS.to_vec();
    match base_language.as_deref() {
        Some("en") => words.extend(["um", "ah", "eh"]),
        Some("de") => words.extend(["äh", "ähm"]),
        Some("fr") => words.push("euh"),
        _ => {}
    }
    let cue_pattern = cue
        .map(|cue| {
            js_trim(cue)
                .split(is_js_space)
                .filter(|part| !part.is_empty())
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(&format!("[{JS_SPACE}]+"))
        })
        .filter(|pattern| !pattern.is_empty());
    let mut patterns: Vec<String> = cue_pattern.iter().cloned().collect();
    let first_filler = patterns.len();
    patterns.extend(words.iter().map(|word| regex::escape(word)));
    let alternatives = Alternatives::new(&patterns);
    let outside = |c: Option<char>| !c.is_some_and(is_filler_word_character);
    let mut filtered = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some((start, mut end, index)) = alternatives.find(text, cursor, outside, outside) {
        filtered.push_str(&text[cursor..start]);
        if index < first_filler {
            filtered.push_str(&text[start..end]);
        } else if text[end..].starts_with([',', '.']) {
            end += 1;
        }
        cursor = end;
        if start == end {
            break;
        }
    }
    filtered.push_str(&text[cursor..]);
    js_trim(&strip_line_edges(&collapse_spaces(&filtered))).to_owned()
}

fn is_horizontal_space(c: char) -> bool {
    is_js_space(c) && c != '\r' && c != '\n'
}

/// `.replace(/[^\S\r\n]{2,}/g, " ")`.
fn collapse_spaces(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars() {
        if is_horizontal_space(c) {
            run.push(c);
            continue;
        }
        flush_run(&mut output, &mut run);
        output.push(c);
    }
    flush_run(&mut output, &mut run);
    output
}

fn flush_run(output: &mut String, run: &mut String) {
    if run.chars().count() >= 2 {
        output.push(' ');
    } else {
        output.push_str(run);
    }
    run.clear();
}

/// `.replace(/[^\S\r\n]*([\r\n])[^\S\r\n]*/g, "$1")`: horizontal space next to
/// a line break goes.
fn strip_line_edges(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if !is_horizontal_space(chars[index]) {
            output.push(chars[index]);
            index += 1;
            continue;
        }
        let start = index;
        while index < chars.len() && is_horizontal_space(chars[index]) {
            index += 1;
        }
        let before = start.checked_sub(1).map(|at| chars[at]);
        let after = chars.get(index).copied();
        let touches_break = [before, after]
            .into_iter()
            .flatten()
            .any(|c| c == '\r' || c == '\n');
        if !touches_break {
            output.extend(&chars[start..index]);
        }
    }
    output
}
