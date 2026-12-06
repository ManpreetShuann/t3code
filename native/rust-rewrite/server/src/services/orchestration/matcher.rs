//! `messageMatcher` of `packages/shared/src/paletteSearch.ts`: how a message
//! is graded against a thread-search query, and where its snippet starts.
//!
//! The server grades thousands of hits for one query, so the original prepares
//! the query once and then matches text after text; [`Matcher`] is that
//! prepared form. Every index is a UTF-16 code unit, as [`super::fold`]
//! explains, because the snippet offset this returns is read back as one.
//!
//! The original writes the phrase tests as two regular expressions with
//! lookbehind assertions, which Rust's `regex` does not have. The patterns are
//! a fixed shape — each word, an optional run of combining accents, then
//! whitespace — so [`Phrase`] walks them directly instead, assertions and all.
//! They are not redundant beside `findPhrase`'s own word checks: a phrase
//! inside a longer word ("JSONSchema") passes `startsWordAt` but not the
//! pattern's lookbehind, and the original drops it.

use super::fold::{
    WordEnd, alphanumeric, combining_accent, curly_apostrophe, fold_in_place, has_cjk_word,
    is_exact_query, split_whitespace, starts_word_at, strip_combining_accents, unwrap_query,
    whitespace,
};

/// `MESSAGE_TOKEN_MIN_LENGTH`: a two-letter Latin substring is noise.
const TOKEN_MIN_LENGTH: usize = 3;
/// `MESSAGE_WORD_START_LENGTH`: a shorter token must start a word.
const WORD_START_LENGTH: usize = 4;
/// `MID_WORD`.
pub const MID_WORD: f64 = 0.3;
/// `MESSAGE_PREFIX`.
pub const PREFIX: f64 = 0.8;
/// `MESSAGE_PHRASE_BONUS`.
const PHRASE_BONUS: f64 = 0.25;
/// `MESSAGE_NEAR_BONUS`.
const NEAR_BONUS: f64 = 0.1;
/// `MESSAGE_NEAR_SPAN`: about what a result row shows.
const NEAR_SPAN: usize = 60;
/// `EXACT_PHRASE_GAP`: the most whitespace between two words of an exact
/// query, a line break and its indentation.
pub const EXACT_PHRASE_GAP: usize = 16;
/// `PHRASE_WORD_ACCENTS`: the most decomposed accents on a word's last letter.
pub const PHRASE_WORD_ACCENTS: usize = 3;

/// `messageSearchTokens`.
pub struct Tokens {
    /// Every token that is long enough to search; all of them must match.
    pub long: Vec<Vec<u16>>,
    /// The rest, which only narrow hits.
    pub short: Vec<Vec<u16>>,
    /// Every token, in the order typed.
    pub words: Vec<Vec<u16>>,
    /// The query is in double quotes: only its words together, as typed, match.
    pub exact: bool,
}

/// How many code points a token has, which is what the original counts with
/// `Array.from(token).length`.
fn code_points(token: &[u16]) -> usize {
    token
        .iter()
        .filter(|unit| !(0xdc00..=0xdfff).contains(*unit))
        .count()
}

fn searchable(token: &[u16]) -> bool {
    let length = code_points(token);
    length >= TOKEN_MIN_LENGTH || (length == 2 && has_cjk_word(token))
}

/// `messageSearchTokens`. Accents are kept: the server's index folds Latin
/// accents, and stripping marks breaks Korean and Japanese.
pub fn message_search_tokens(query: &[u16]) -> Tokens {
    // The index stores apostrophes straight, as `indexedMessageText` writes them.
    let straight: Vec<u16> = unwrap_query(query)
        .iter()
        .copied()
        .map(|unit| if curly_apostrophe(unit) { 0x27 } else { unit })
        .collect();
    // `normalize("NFC")` is the recorded gap; see `super::fold`.
    let lowered = lowercase(&straight);
    let words = split_whitespace(&lowered);
    Tokens {
        long: words
            .iter()
            .filter(|token| searchable(token))
            .cloned()
            .collect(),
        short: words
            .iter()
            .filter(|token| !searchable(token))
            .cloned()
            .collect(),
        words,
        exact: is_exact_query(query),
    }
}

/// `String.prototype.toLowerCase` of a whole string. Unlike `foldInPlace`
/// this may change length — "İ" lowercases to two units — which is how the
/// grader below tells that it must fold in place instead. An unpaired
/// surrogate is left alone, as JavaScript leaves it.
fn lowercase(text: &[u16]) -> Vec<u16> {
    let mut lowered = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let unit = text[index];
        let (character, width) = match (unit, text.get(index + 1).copied()) {
            (high, Some(low))
                if (0xd800..=0xdbff).contains(&high) && (0xdc00..=0xdfff).contains(&low) =>
            {
                let code =
                    0x1_0000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
                (char::from_u32(code), 2)
            }
            _ => (char::from_u32(u32::from(unit)), 1),
        };
        match character {
            None => lowered.push(unit),
            Some(character) => {
                let mut buffer = [0u16; 2];
                for lower in character.to_lowercase() {
                    lowered.extend_from_slice(lower.encode_utf16(&mut buffer));
                }
            }
        }
        index += width;
    }
    lowered
}

/// `HEX_ID`: seven or more hex characters with a digit, as a commit SHA or a
/// part of a UUID.
fn is_hex_id(text: &[u16]) -> bool {
    text.len() >= 7
        && text.iter().all(|unit| {
            matches!(unit, 0x30..=0x39)
                || matches!(unit, 0x41..=0x46)
                || matches!(unit, 0x61..=0x66)
        })
        && text.iter().any(|unit| matches!(unit, 0x30..=0x39))
}

/// `makeInteriorHexHitCheck`: a hit past the start of a hex id does not count
/// ("cafe" in "7cafe52bb8"), though a pasted prefix does. The run around the
/// hit is kept, because rescanning it per hit is quadratic in a long run.
struct InteriorHexHit<'a> {
    text: &'a [u16],
    start: usize,
    end: isize,
    hex: bool,
}

impl<'a> InteriorHexHit<'a> {
    fn new(text: &'a [u16]) -> Self {
        Self {
            text,
            start: 0,
            end: -1,
            hex: false,
        }
    }

    fn check(&mut self, index: usize, hit_end: usize) -> bool {
        if hit_end as isize > self.end {
            let mut start = index;
            while start > 0 && alphanumeric(self.text[start - 1]) {
                start -= 1;
            }
            let mut end = hit_end;
            while end < self.text.len() && alphanumeric(self.text[end]) {
                end += 1;
            }
            self.start = start;
            self.end = end as isize;
            self.hex = is_hex_id(&self.text[start..end]);
        }
        self.hex && self.start < index
    }
}

/// Where `needle` sits in `haystack` at or after `from`, in code units.
fn index_of(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    if from + needle.len() > haystack.len() {
        return None;
    }
    (from..=haystack.len() - needle.len())
        .find(|start| &haystack[*start..*start + needle.len()] == needle)
}

struct TokenPlaces {
    at: Vec<usize>,
    quality: f64,
}

/// `findMessageToken`: every place `token` is a whole word, else a word start,
/// else inside a word.
fn find_message_token(
    text: &[u16],
    folded: &[u16],
    token: &[u16],
    first_only: bool,
) -> Option<TokenPlaces> {
    let mut quality = 0.0;
    let mut at: Vec<usize> = Vec::new();
    let mut interior_hex = InteriorHexHit::new(text);
    let mut word_end = WordEnd::new(text);
    let mut cursor = index_of(folded, token, 0);
    while let Some(index) = cursor {
        cursor = index_of(folded, token, index + 1);
        if interior_hex.check(index, index + token.len()) {
            continue;
        }
        let found = if !starts_word_at(text, index) {
            MID_WORD
        } else if word_end.ends_word_at(index + token.len()) {
            1.0
        } else {
            PREFIX
        };
        if found > quality {
            quality = found;
            at = vec![index];
            if first_only && quality == 1.0 {
                return Some(TokenPlaces { at, quality });
            }
        } else if !first_only && found == quality {
            at.push(index);
        }
    }
    if at.is_empty() {
        None
    } else {
        Some(TokenPlaces { at, quality })
    }
}

/// `wordsTogether`: the query's words side by side, as typed, whatever
/// whitespace is between them. `None` for a single word, or a word that folds
/// to nothing and would match anywhere.
struct Phrase {
    words: Vec<Vec<u16>>,
    exact: bool,
}

impl Phrase {
    fn new(words: &[Vec<u16>], exact: bool) -> Option<Self> {
        if words.len() < 2 || words.iter().any(Vec::is_empty) {
            return None;
        }
        Some(Self {
            words: words.to_vec(),
            exact,
        })
    }

    /// The end of the phrase if it starts at `from`, as the original's pattern
    /// would match it. Accent runs and whitespace runs are disjoint classes,
    /// and a word holds no whitespace, so the greedy pattern never backtracks.
    fn matches_at(&self, searched: &[u16], from: usize) -> Option<usize> {
        let mut cursor = from;
        for (position, word) in self.words.iter().enumerate() {
            if searched.len() < cursor + word.len()
                || &searched[cursor..cursor + word.len()] != word.as_slice()
            {
                return None;
            }
            cursor += word.len();
            let last = position + 1 == self.words.len();
            if last && !self.exact {
                // `(?!accent*[\p{L}\p{N}])`, applied below.
                break;
            }
            let most = if last {
                usize::MAX
            } else {
                PHRASE_WORD_ACCENTS
            };
            cursor = self.skip_word_accents(searched, cursor, most);
            if last {
                break;
            }
            let gap = if self.exact {
                EXACT_PHRASE_GAP
            } else {
                usize::MAX
            };
            let mut spaces = 0;
            while spaces < gap && searched.get(cursor).copied().is_some_and(whitespace) {
                cursor += 1;
                spaces += 1;
            }
            if spaces == 0 {
                return None;
            }
        }
        if !self.exact {
            // `(?!accent*[\p{L}\p{N}])`.
            let after = skip_accents_run(searched, cursor);
            if searched.get(after).copied().is_some_and(alphanumeric) {
                return None;
            }
        }
        Some(cursor)
    }

    /// `(?<![\p{L}\p{N}])`, which only the inexact pattern carries.
    fn opens_at(&self, searched: &[u16], from: usize) -> bool {
        self.exact || from == 0 || !alphanumeric(searched[from - 1])
    }

    /// `(?:(?<=[\p{L}\p{N}])accent{1,most})?`.
    fn skip_word_accents(&self, searched: &[u16], cursor: usize, most: usize) -> usize {
        if cursor == 0 || !alphanumeric(searched[cursor - 1]) {
            return cursor;
        }
        let mut end = cursor;
        while end - cursor < most && searched.get(end).copied().is_some_and(combining_accent) {
            end += 1;
        }
        end
    }

    /// `findPhrase`: where the phrase sits as whole words, by the rule single
    /// words follow.
    fn find(&self, text: &[u16], searched: &[u16]) -> Option<usize> {
        let mut word_end = WordEnd::new(text);
        let mut start = 0;
        while start < searched.len() {
            if self.opens_at(searched, start)
                && let Some(end) = self.matches_at(searched, start)
                && starts_word_at(text, start)
                && word_end.ends_word_at(end)
            {
                return Some(start);
            }
            // A whole character on: from an emoji's second half the pattern
            // finds the same match again.
            start += if (0xd800..=0xdbff).contains(&searched[start]) {
                2
            } else {
                1
            };
        }
        None
    }
}

fn skip_accents_run(text: &[u16], from: usize) -> usize {
    let mut position = from;
    while position < text.len() && combining_accent(text[position]) {
        position += 1;
    }
    position
}

/// `MessageMatch`.
pub struct Graded {
    /// 1 when every searched word is a whole word, [`PREFIX`] when one only
    /// starts a word, [`MID_WORD`] when one only appears inside words, plus a
    /// bonus when the words sit together or near each other.
    pub quality: f64,
    /// Where a snippet should start to show the match.
    pub offset: usize,
}

struct Prepared {
    token: Vec<u16>,
    folded: Vec<u16>,
    non_ascii: bool,
    must_start_word: bool,
    grades: bool,
}

/// `messageMatcher`, with the query prepared once.
pub struct Matcher {
    tokens: Vec<Prepared>,
    long_count: usize,
    short_count: usize,
    word_count: usize,
    exact: bool,
    phrase: Option<Phrase>,
    folded_phrase: Option<Phrase>,
    query_non_ascii: bool,
}

fn has_non_ascii(text: &[u16]) -> bool {
    text.iter().any(|unit| *unit >= 0x80)
}

impl Matcher {
    pub fn new(query: &[u16]) -> Self {
        let Tokens {
            long,
            short,
            words,
            exact,
        } = message_search_tokens(query);
        let tokens = long
            .iter()
            .chain(short.iter())
            .map(|token| Prepared {
                token: token.clone(),
                folded: strip_combining_accents(&fold_in_place(token)),
                non_ascii: has_non_ascii(token),
                must_start_word: code_points(token) < WORD_START_LENGTH,
                // Too short to search, so it only narrows: grading by it
                // would reorder results on each keystroke.
                grades: long.iter().any(|candidate| candidate == token),
            })
            .collect();
        let folded_words: Vec<Vec<u16>> = words
            .iter()
            .map(|word| strip_combining_accents(&fold_in_place(word)))
            .collect();
        Self {
            tokens,
            long_count: long.len(),
            short_count: short.len(),
            word_count: words.len(),
            exact,
            phrase: Phrase::new(&words, exact),
            folded_phrase: Phrase::new(&folded_words, exact),
            query_non_ascii: has_non_ascii(query),
        }
    }

    /// Whether the query has a token long enough to search at all.
    pub fn searchable(&self) -> bool {
        self.long_count > 0
    }

    pub fn grade(&self, text: &[u16]) -> Option<Graded> {
        let lowered = lowercase(text);
        // "İ" lowercases to two units, which would shift every offset after it.
        let plain = if lowered.len() == text.len() {
            lowered
        } else {
            fold_in_place(text)
        };
        let mut folded: Option<Vec<u16>> = None;
        let mut quality = 1.0f64;
        let mut positions: Vec<Vec<usize>> = Vec::with_capacity(self.tokens.len());
        let first_only = self.tokens.len() == 1;
        let text_non_ascii = has_non_ascii(text);
        for prepared in &self.tokens {
            let mut found = find_message_token(text, &plain, &prepared.token, first_only);
            // Accents typed or left out: "cafe" finds "Café", also after "cafeteria".
            if found.as_ref().is_none_or(|places| places.quality != 1.0)
                && !prepared.folded.is_empty()
                && (prepared.non_ascii || text_non_ascii)
            {
                let folded = folded.get_or_insert_with(|| fold_in_place(text));
                if let Some(candidate) =
                    find_message_token(text, folded, &prepared.folded, first_only)
                    && found
                        .as_ref()
                        .is_none_or(|places| candidate.quality >= places.quality)
                {
                    found = Some(candidate);
                }
            }
            let found = found?;
            if found.quality == MID_WORD && prepared.must_start_word {
                return None;
            }
            if prepared.grades {
                quality = quality.min(found.quality);
            }
            positions.push(found.at);
        }
        // Written together as typed: the snippet starts there. Apostrophes are
        // straight in the query, and straightening keeps offsets.
        let together = self
            .phrase
            .as_ref()
            .and_then(|phrase| phrase.find(text, &straighten(&plain)))
            .or_else(|| {
                if !(self.query_non_ascii || text_non_ascii) {
                    return None;
                }
                let folded = folded.get_or_insert_with(|| fold_in_place(text));
                let straightened = straighten(folded);
                self.folded_phrase
                    .as_ref()
                    .and_then(|phrase| phrase.find(text, &straightened))
            });
        if let Some(offset) = together {
            return Some(Graded {
                quality: quality + PHRASE_BONUS,
                offset,
            });
        }
        // An exact query matches only written together; a single word must be whole.
        if self.exact && (self.word_count > 1 || quality < 1.0) {
            return None;
        }
        // Else the shortest stretch that holds every word, so the snippet
        // shows them all and near words rank above far ones. A short filter
        // word far from the rest would push the highlighted words out, so
        // then the snippet starts at the long ones.
        let near = shortest_span(&positions);
        Some(Graded {
            quality: if self.long_count > 1 && near.length <= NEAR_SPAN {
                quality + NEAR_BONUS
            } else {
                quality
            },
            offset: if self.short_count > 0 && self.long_count > 0 && near.length > NEAR_SPAN {
                shortest_span(&positions[..self.long_count]).start
            } else {
                near.start
            },
        })
    }
}

fn straighten(text: &[u16]) -> Vec<u16> {
    text.iter()
        .copied()
        .map(|unit| if curly_apostrophe(unit) { 0x27 } else { unit })
        .collect()
}

struct Span {
    start: usize,
    length: usize,
}

/// `shortestSpan`: the shortest stretch of text holding one place of each
/// word, from each word's places in order.
fn shortest_span(places: &[Vec<usize>]) -> Span {
    let mut hits: Vec<(usize, usize)> = places
        .iter()
        .enumerate()
        .flat_map(|(word, at)| at.iter().map(move |index| (*index, word)))
        .collect();
    hits.sort_by_key(|(index, _)| *index);
    let mut counts = vec![0usize; places.len()];
    let mut covered = 0usize;
    let mut best = Span {
        start: hits.first().map_or(0, |(index, _)| *index),
        length: usize::MAX,
    };
    let mut left = 0usize;
    for (index, word) in hits.iter().copied() {
        counts[word] += 1;
        if counts[word] == 1 {
            covered += 1;
        }
        while covered == places.len() {
            let (first_index, first_word) = hits[left];
            if index - first_index < best.length {
                best = Span {
                    start: first_index,
                    length: index - first_index,
                };
            }
            counts[first_word] -= 1;
            if counts[first_word] == 0 {
                covered -= 1;
            }
            left += 1;
        }
    }
    best
}

/// `withoutWebhookUrlToken`: a webhook URL with its last segment withheld, so
/// a snippet cut inside the URL carries no token.
pub fn without_webhook_url_token(text: &str) -> String {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::Regex::new(r#"(/(?:v1/hooks/[0-9a-f]{16}|api/hooks)/[^/\s"'\\]+/)[A-Za-z0-9_-]+"#)
            .expect("the webhook URL pattern compiles")
    });
    pattern.replace_all(text, "${1}[withheld]").into_owned()
}

/// `MARKDOWN_LINK` replaced by its label, so messages are matched as a thread
/// shows them.
pub fn link_labels(text: &str) -> String {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::Regex::new(
            r#"(?:!?\[)((?:[^\[\]\n]|\[[^\[\]\n]*\])*)(?:\]\((?:<(?:\\.|[^<>\\\n])*>|(?:\\\S|[^()\s\\]|\([^()\s]*\))*)(?:[ \t]+(?:"[^"\n]*"|'[^'\n]*'|\((?:\\.|[^()\\\n])*\)))?[ \t]*\))"#,
        )
        .expect("the markdown link pattern compiles")
    });
    pattern.replace_all(text, "${1}").into_owned()
}

#[cfg(test)]
mod tests {
    use super::super::fold::{string, units};
    use super::*;

    fn grade(query: &str, text: &str) -> Option<(f64, usize)> {
        Matcher::new(&units(query))
            .grade(&units(text))
            .map(|graded| (graded.quality, graded.offset))
    }

    #[test]
    fn a_whole_word_grades_above_a_prefix_and_a_mid_word_hit() {
        assert_eq!(grade("rust", "the rust port").map(|hit| hit.0), Some(1.0));
        assert_eq!(
            grade("mode", "the model port").map(|hit| hit.0),
            Some(PREFIX)
        );
        assert_eq!(
            grade("rust", "we Trusted it").map(|hit| hit.0),
            Some(MID_WORD)
        );
        // A token under four characters must start a word.
        assert_eq!(grade("fts", "many drafts"), None);
        // "fts5" ends the word at the letter-to-digit step, so this is a
        // whole word rather than a prefix: `makeWordEndCheck` treats a digit
        // after a letter as a boundary.
        assert_eq!(grade("fts", "the fts5 index").map(|hit| hit.0), Some(1.0));
    }

    #[test]
    fn words_written_together_take_the_phrase_bonus() {
        let (quality, offset) = grade("fix sidebar", "please fix sidebar now").expect("a match");
        assert_eq!(quality, 1.0 + PHRASE_BONUS);
        assert_eq!(offset, 7);
        // Apart but near: the near bonus and the shortest span.
        let (quality, offset) = grade("fix sidebar", "fix the sidebar").expect("a match");
        assert_eq!(quality, 1.0 + NEAR_BONUS);
        assert_eq!(offset, 0);
    }

    #[test]
    fn an_exact_query_matches_only_written_together() {
        assert_eq!(
            grade("\"fix sidebar\"", "please fix sidebar now").map(|hit| hit.0),
            Some(1.0 + PHRASE_BONUS)
        );
        assert_eq!(grade("\"fix sidebar\"", "fix the sidebar"), None);
    }

    #[test]
    fn accents_typed_or_left_out_both_match() {
        assert_eq!(grade("cafe", "the Café opens").map(|hit| hit.0), Some(1.0));
        assert_eq!(grade("café", "the cafe opens").map(|hit| hit.0), Some(1.0));
    }

    #[test]
    fn a_hit_inside_a_hex_id_does_not_count() {
        assert_eq!(grade("cafe", "sha 7cafe52bb8 landed"), None);
        // A pasted prefix still does, and it grades as a whole word: the
        // digit-to-letter step at "52bb" is a word end.
        assert_eq!(grade("7cafe52", "sha 7cafe52bb8 landed"), Some((1.0, 4)));
    }

    #[test]
    fn a_link_is_matched_by_its_label() {
        assert_eq!(
            link_labels("see [__init__.py](file:///a/b) now"),
            "see __init__.py now"
        );
        assert_eq!(link_labels("![shot](a.png)"), "shot");
    }

    #[test]
    fn a_webhook_token_is_withheld() {
        assert_eq!(
            without_webhook_url_token("https://h/api/hooks/task-1/abcDEF_123"),
            "https://h/api/hooks/task-1/[withheld]"
        );
    }

    #[test]
    fn tokens_split_long_from_short() {
        let tokens = message_search_tokens(&units("\"nvme s\""));
        assert!(tokens.exact);
        assert_eq!(
            tokens.long.iter().map(|t| string(t)).collect::<Vec<_>>(),
            vec!["nvme"]
        );
        assert_eq!(
            tokens.short.iter().map(|t| string(t)).collect::<Vec<_>>(),
            vec!["s"]
        );
    }
}
