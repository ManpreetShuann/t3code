//! The word-start and typo-tolerant ranking of `packages/shared/src/paletteSearch.ts`
//! (`foldSearchQuery`, `matchToken`, `matchSearchFields`, `scoreSearchTerms`, `rankSearchGroups`).
//!
//! Offsets count characters, which equal the original's UTF-16 offsets for the basic plane.
//! Accents fold through a table for Latin letters, because no normalisation crate is available
//! offline; decomposed accents, Indic vowel-sign rules, message matching and thread-open
//! recency are not ported.

const WHOLE_WORD: f64 = 1.0;
const WHOLE_NAME: f64 = 1.5;
const MID_WORD: f64 = 0.3;
const TYPO: f64 = 0.45;
const JOINED_WORDS: f64 = 0.6;
const PICK_PREFIX_MIN_LENGTH: usize = 3;
const KEYWORD_QUALITY: f64 = 0.65;
const KEYWORD_QUERY_MIN_LENGTH: usize = 4;
const FILLER_WORDS: [&str; 10] = ["a", "an", "and", "for", "in", "of", "on", "the", "to", "with"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

fn fold_char(c: char) -> char {
    let plain = match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' | 'ð' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        '\u{2018}' | '\u{2019}' => '\'',
        'ς' => 'σ',
        other => other,
    };
    let mut lower = plain.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(only), None) => only,
        _ => plain,
    }
}

fn fold_text(text: &str) -> Vec<char> {
    let upper_fold = |c: char| {
        let mut lower = c.to_lowercase();
        match (lower.next(), lower.next()) {
            (Some(only), None) => fold_char(only),
            _ => c,
        }
    };
    text.chars().map(upper_fold).collect()
}

fn alnum(c: char) -> bool {
    c.is_alphanumeric()
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff)
}

fn is_symbol(c: char) -> bool {
    !c.is_alphanumeric() && !c.is_whitespace() && (c as u32) >= 0x2190 && !c.is_ascii_punctuation()
}

fn continues_word(previous: char) -> bool {
    alnum(previous)
}

fn is_word_start(before_previous: Option<char>, previous: Option<char>, c: char, next: Option<char>) -> bool {
    let after_apostrophe = matches!(previous, Some('\'' | '’'))
        && before_previous.is_some_and(alnum);
    (alnum(c) || is_symbol(c))
        && !after_apostrophe
        && match previous {
            None => true,
            Some(previous) => {
                !continues_word(previous)
                    || (previous.is_lowercase() && c.is_uppercase())
                    || (previous.is_uppercase()
                        && c.is_uppercase()
                        && next.is_some_and(char::is_lowercase))
                    || previous.is_numeric() != c.is_numeric()
                    || is_cjk(c)
            }
        }
}

struct Field {
    text: Vec<char>,
    starts: Vec<bool>,
}

impl Field {
    fn of(source: &str) -> Self {
        let chars: Vec<char> = source.chars().collect();
        let mut starts = vec![false; chars.len()];
        let mut before_previous = None;
        let mut previous = None;
        for (index, &c) in chars.iter().enumerate() {
            starts[index] = is_word_start(before_previous, previous, c, chars.get(index + 1).copied());
            before_previous = previous;
            previous = Some(c);
        }
        Self { text: fold_text(source), starts }
    }

    fn word_end(&self, index: usize) -> usize {
        let mut end = index + 1;
        while end < self.text.len() && !self.starts[end] && alnum(self.text[end]) {
            end += 1;
        }
        end
    }

    fn starts_with_at(&self, needle: &[char], at: usize) -> bool {
        self.text.get(at..at + needle.len()) == Some(needle)
    }

    fn find(&self, needle: &[char], from: usize) -> Option<usize> {
        if needle.is_empty() || self.text.len() < needle.len() {
            return None;
        }
        (from..=self.text.len() - needle.len()).find(|&at| self.starts_with_at(needle, at))
    }
}

fn unwrap_query(query: &str) -> &str {
    let quote_or_space = |c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '‘' | '’') || c.is_whitespace();
    query.trim_matches(quote_or_space)
}

fn is_exact_query(query: &str) -> bool {
    let trimmed = query.trim();
    let double = |c: char| matches!(c, '"' | '“' | '”');
    trimmed.chars().count() > 2
        && trimmed.chars().next().is_some_and(double)
        && trimmed.chars().last().is_some_and(double)
}

/// `foldSearchQuery`: folded, whitespace-collapsed; an exact query keeps straight quotes.
pub(crate) fn fold_search_query(query: &str) -> String {
    let words: Vec<String> = unwrap_query(query)
        .split_whitespace()
        .map(|word| fold_text(word).into_iter().collect())
        .collect();
    let words = words.join(" ");
    if !words.is_empty() && is_exact_query(query) {
        format!("\"{words}\"")
    } else {
        words
    }
}

fn exact_phrase(query: &str) -> Option<&str> {
    (query.chars().count() > 2 && query.starts_with('"') && query.ends_with('"'))
        .then(|| &query[1..query.len() - 1])
}

fn within_one_edit(left: &[char], right: &[char], swap_only: bool) -> bool {
    if left.len().abs_diff(right.len()) > usize::from(!swap_only) {
        return false;
    }
    let mut index = 0;
    while index < left.len() && index < right.len() && left[index] == right[index] {
        index += 1;
    }
    let (rest_left, rest_right) = (&left[index..], &right[index..]);
    let swapped = rest_left.len() > 1
        && rest_right.len() > 1
        && rest_left[0] == rest_right[1]
        && rest_left[1] == rest_right[0]
        && rest_left[2..] == rest_right[2..];
    if swap_only {
        return swapped;
    }
    swapped
        || rest_left == rest_right
        || rest_left.get(1..) == rest_right.get(1..)
        || rest_left.get(1..) == Some(rest_right)
        || Some(rest_left) == rest_right.get(1..)
}

#[derive(Clone, Debug)]
struct TokenMatch {
    score: f64,
    start: usize,
    end: usize,
    letters: Option<Vec<Range>>,
}

fn match_token(field: &Field, token: &[char], typos: bool, primary: bool, mid_word: bool) -> Option<TokenMatch> {
    if token.is_empty() {
        return None;
    }
    let mut best: Option<TokenMatch> = None;
    let own_boundary = !alnum(token[0]) && !is_symbol(token[0]);
    let mut from = 0;
    while let Some(index) = field.find(token, from) {
        from = index + 1;
        let end = index + token.len();
        if field.starts[index] || own_boundary {
            let whole = end >= field.text.len() || field.starts[end] || !alnum(field.text[end]);
            let mut run_end = index + token.len();
            let mut at = end;
            while at < field.text.len() && alnum(field.text[at]) {
                at += 1;
                run_end += 1;
            }
            let score = if whole {
                WHOLE_WORD
            } else {
                0.7 + (0.2 * token.len() as f64) / (run_end - index) as f64
            };
            if best.as_ref().is_none_or(|b| score > b.score) {
                best = Some(TokenMatch { score, start: index, end, letters: None });
            }
            if score == WHOLE_WORD {
                return best;
            }
        } else if mid_word && token.len() >= 4 && best.is_none() {
            best = Some(TokenMatch { score: MID_WORD, start: index, end, letters: None });
        }
    }
    if best.as_ref().is_none_or(|b| b.score <= MID_WORD)
        && primary
        && let Some(joined) = match_joined_words(field, token)
    {
        return Some(joined);
    }
    if best.as_ref().is_some_and(|b| b.score > MID_WORD) || !typos || token.len() < 3 {
        return best;
    }
    if token.iter().any(|c| c.is_alphabetic()) {
        for index in 0..field.text.len() {
            if !field.starts[index] {
                continue;
            }
            let first = field.text[index];
            let kept = first == token[0]
                || (token.len() > 3 && first == token[1] && field.text.get(index + 1) == Some(&token[0]));
            if !kept {
                continue;
            }
            let mut run_end = index + 1;
            while run_end < field.text.len() && alnum(field.text[run_end]) {
                run_end += 1;
            }
            let word = &field.text[index..run_end];
            let short = token.len() <= 4;
            let lengths: Vec<usize> = if short {
                vec![token.len(), token.len() + 1]
            } else {
                vec![token.len(), token.len() - 1, token.len() + 1]
            };
            for length in lengths {
                if length > word.len() {
                    continue;
                }
                if within_one_edit(token, &word[..length], short && length == token.len()) {
                    return Some(TokenMatch { score: TYPO, start: index, end: index + length, letters: None });
                }
            }
        }
    }
    best
}

fn match_joined_words(field: &Field, token: &[char]) -> Option<TokenMatch> {
    let first_start = field.starts.iter().position(|&s| s);
    let mut from = 0;
    while let Some(start) = field.find(&token[..1], from) {
        from = start + 1;
        if !field.starts[start] {
            continue;
        }
        let mut runs: Vec<Range> = Vec::new();
        let mut at = start;
        let mut rest: &[char] = token;
        while !rest.is_empty() && at < field.text.len() {
            let end = field.word_end(at);
            if rest.len() <= end - at && field.starts_with_at(rest, at) {
                runs.push(Range { start: at, end: at + rest.len() });
                rest = &[];
            } else if rest.starts_with(&field.text[at..end]) {
                runs.push(Range { start: at, end });
                rest = &rest[end - at..];
                at = end;
                let ends_after_apostrophe = field.text.get(at) == Some(&'\'')
                    && rest.len() <= field.word_end(at + 1) - at - 1
                    && field.starts_with_at(rest, at + 1);
                if ends_after_apostrophe {
                    at += 1;
                } else {
                    while at < field.text.len() && !field.starts[at] {
                        at += 1;
                    }
                }
            } else {
                break;
            }
        }
        let Some(last) = runs.last().copied() else { continue };
        if !rest.is_empty() || runs.len() < 2 {
            continue;
        }
        let others_long = runs[..runs.len() - 1].iter().all(|run| run.end - run.start >= 3);
        if last.end == field.word_end(last.start)
            || last.end - last.start >= 3
            || Some(start) == first_start
            || others_long
        {
            return Some(TokenMatch { score: JOINED_WORDS, start, end: last.end, letters: Some(runs) });
        }
    }
    None
}

pub(crate) struct WeightedField<'a> {
    pub(crate) value: &'a str,
    pub(crate) weight: f64,
    pub(crate) whole_words: bool,
    pub(crate) keyword: bool,
}

struct FieldsMatch {
    quality: f64,
    #[allow(dead_code)]
    whole_words: bool,
    strong: bool,
    primary_ranges: Vec<Range>,
}

fn merge_ranges(mut ranges: Vec<Range>) -> Vec<Range> {
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn find_whole_phrase(field: &Field, words: &[Vec<char>]) -> Option<Range> {
    let first = &words[0];
    let own_boundary = !alnum(first[0]) && !is_symbol(first[0]);
    let mut from = 0;
    while let Some(start) = field.find(&first[..1], from) {
        from = start + 1;
        if !field.starts[start] && !own_boundary {
            continue;
        }
        let at = |word: &[char], at: usize| field.starts_with_at(word, at).then_some(at + word.len());
        let mut end = at(first, start);
        for word in &words[1..] {
            let Some(current) = end else { break };
            let mut next = current;
            while next < field.text.len() && field.text[next].is_whitespace() {
                next += 1;
            }
            end = if next > current { at(word, next) } else { None };
        }
        let Some(end) = end else { continue };
        let ends_word = end >= field.text.len() || field.starts[end] || !alnum(field.text[end]);
        if ends_word {
            return Some(Range { start, end });
        }
    }
    None
}

fn match_exact_phrase(phrase: &str, fields: &[WeightedField<'_>]) -> Option<FieldsMatch> {
    let words: Vec<Vec<char>> = phrase.split(' ').filter(|w| !w.is_empty()).map(|w| w.chars().collect()).collect();
    if words.is_empty() {
        return None;
    }
    let mut best = 0.0f64;
    let mut primary_range = None;
    let mut primary_len = 0;
    for (position, weighted) in fields.iter().enumerate() {
        if weighted.value.is_empty() {
            continue;
        }
        let field = Field::of(weighted.value);
        let Some(range) = find_whole_phrase(&field, &words) else { continue };
        best = best.max(weighted.weight);
        if position == 0 {
            primary_range = Some(range);
            primary_len = field.text.len();
        }
    }
    if best == 0.0 {
        return None;
    }
    let whole_name = primary_range.is_some_and(|r| r.start == 0 && r.end == primary_len);
    let bonus = if whole_name {
        WHOLE_NAME - WHOLE_WORD
    } else if primary_range.is_some() && words.len() > 1 {
        0.25
    } else {
        0.0
    };
    Some(FieldsMatch {
        quality: best + bonus,
        whole_words: best >= WHOLE_WORD,
        strong: true,
        primary_ranges: primary_range.into_iter().collect(),
    })
}

fn match_search_fields(query: &str, fields: &[WeightedField<'_>], typos: bool) -> Option<FieldsMatch> {
    if query.is_empty() {
        return None;
    }
    if let Some(phrase) = exact_phrase(query) {
        return match_exact_phrase(phrase, fields);
    }
    let prepared: Vec<Option<Field>> = fields
        .iter()
        .map(|f| (!f.value.is_empty()).then(|| Field::of(f.value)))
        .collect();
    let tokens: Vec<&str> = query.split(' ').filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return None;
    }
    let filler_optional = tokens.iter().any(|t| !FILLER_WORDS.contains(t));
    let mut primary_ranges = Vec::new();
    let (mut total, mut counted) = (0.0f64, 0usize);
    let (mut not_whole, mut strong) = (false, true);
    for token_text in &tokens {
        let token: Vec<char> = token_text.chars().collect();
        let mut best = 0.0f64;
        let mut best_primary: Option<TokenMatch> = None;
        let mut at_word_start = false;
        for (position, weighted) in fields.iter().enumerate() {
            let Some(field) = &prepared[position] else { continue };
            if best >= weighted.weight && position != 0 && at_word_start {
                continue;
            }
            let use_typos = typos && !weighted.keyword;
            let Some(found) = match_token(field, &token, use_typos, position == 0, false) else { continue };
            let floor = if weighted.whole_words { WHOLE_WORD } else if weighted.keyword { 0.7 } else { 0.0 };
            if found.score < floor {
                continue;
            }
            if found.score >= 0.7 {
                at_word_start = true;
            }
            if found.score * weighted.weight > best {
                best = found.score * weighted.weight;
            }
            if position == 0 {
                best_primary = Some(found);
            }
        }
        if best == 0.0 {
            if filler_optional && FILLER_WORDS.contains(token_text) {
                continue;
            }
            return None;
        }
        strong &= at_word_start;
        if let Some(found) = best_primary {
            match found.letters {
                Some(letters) => primary_ranges.extend(letters),
                None => primary_ranges.push(Range { start: found.start, end: found.end }),
            }
        }
        total += best;
        counted += 1;
        if FILLER_WORDS.contains(token_text) {
            not_whole |= !filler_optional;
        } else {
            not_whole |= token.len() < PICK_PREFIX_MIN_LENGTH || best < WHOLE_WORD;
        }
    }
    let mut quality = total / counted as f64;
    if let Some(Some(primary)) = prepared.first() {
        let query_chars: Vec<char> = query.chars().collect();
        if primary.text == query_chars {
            quality += WHOLE_NAME - WHOLE_WORD;
        } else if tokens.len() > 1 && primary.find(&query_chars, 0).is_some() {
            quality += 0.25;
        }
    }
    Some(FieldsMatch { quality, whole_words: !not_whole, strong, primary_ranges: merge_ranges(primary_ranges) })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TermsMatch {
    pub(crate) score: f64,
    pub(crate) quality: f64,
    pub(crate) group_quality: Option<f64>,
    pub(crate) strong: bool,
    pub(crate) whole_words: Option<bool>,
    pub(crate) ranges: Vec<Range>,
}

/// `scoreSearchTerms`: the first term is the name, the rest are hidden keywords.
pub(crate) fn score_search_terms(query: &str, terms: &[String], typos: bool) -> Option<TermsMatch> {
    let words = exact_phrase(query).unwrap_or(query);
    let meaningful: Vec<&str> = words.split(' ').filter(|t| !FILLER_WORDS.contains(t)).collect();
    let meaningful = meaningful.join(" ");
    let short = (if meaningful.is_empty() { words } else { &meaningful }).chars().count() < KEYWORD_QUERY_MIN_LENGTH;
    let fields: Vec<WeightedField<'_>> = terms
        .iter()
        .enumerate()
        .map(|(index, value)| {
            if index == 0 {
                WeightedField { value, weight: 1.0, whole_words: false, keyword: false }
            } else {
                WeightedField { value, weight: if short { 0.8 } else { 0.6 }, whole_words: short, keyword: true }
            }
        })
        .collect();
    let matched = match_search_fields(query, &fields, typos)?;
    Some(TermsMatch {
        score: matched.quality,
        quality: matched.quality,
        group_quality: matched.primary_ranges.is_empty().then(|| matched.quality.min(KEYWORD_QUALITY)),
        strong: matched.strong,
        whole_words: None,
        ranges: matched.primary_ranges,
    })
}

fn match_class(quality: f64) -> i32 {
    if quality >= WHOLE_NAME {
        3
    } else if quality >= 0.7 {
        2
    } else if quality >= 0.4 {
        1
    } else {
        0
    }
}

pub(crate) struct Ranked<T> {
    pub(crate) item: T,
    pub(crate) matched: TermsMatch,
}

/// `rankSearchGroups` without thread-pick recency: groups ordered by their best match class,
/// items by class, whole-word and score. Typos are tried only when no match is strong.
pub(crate) fn rank_search_groups<G, T: Clone>(
    groups: &[(G, Vec<T>)],
    score: impl Fn(&T, bool, &G) -> Option<TermsMatch>,
) -> Vec<(usize, Vec<Ranked<T>>)> {
    let rank = |typos: bool| -> Vec<Vec<Ranked<T>>> {
        groups
            .iter()
            .map(|(group, items)| {
                items
                    .iter()
                    .filter_map(|item| score(item, typos, group).map(|matched| Ranked { item: item.clone(), matched }))
                    .collect()
            })
            .collect()
    };
    let mut ranked = rank(false);
    if !ranked.iter().any(|g| g.iter().any(|r| r.matched.strong)) {
        ranked = rank(true);
    }
    let mut out: Vec<(i32, usize, Vec<Ranked<T>>)> = Vec::new();
    for (order, mut items) in ranked.into_iter().enumerate() {
        if items.is_empty() {
            continue;
        }
        let best = items
            .iter()
            .map(|r| match_class(r.matched.group_quality.unwrap_or(r.matched.quality)))
            .max()
            .unwrap_or(0);
        let word_match = |m: &TermsMatch| match_class(m.quality).min(2);
        let whole_word = |m: &TermsMatch| i32::from(m.whole_words.unwrap_or(m.quality >= WHOLE_WORD));
        items.sort_by(|left, right| {
            let (l, r) = (&left.matched, &right.matched);
            word_match(r)
                .cmp(&word_match(l))
                .then(match_class(r.quality).cmp(&match_class(l.quality)))
                .then(whole_word(r).cmp(&whole_word(l)))
                .then(r.score.total_cmp(&l.score))
        });
        out.push((best, order, items));
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    out.into_iter().map(|(_, order, items)| (order, items)).collect()
}

/// `projectSearchPathTerm`: a workspace path without the home-directory prefix.
pub(crate) fn project_search_path_term(workspace_root: &str) -> String {
    let normalized = workspace_root.replace('\\', "/");
    let normalized = normalized.trim_end_matches('/');
    let without_drive = match normalized.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => &normalized[2..],
        _ => normalized,
    };
    let segments: Vec<&str> = without_drive.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return String::new();
    }
    let lower: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
    let start = match lower[0].as_str() {
        "users" | "home" => 2.min(segments.len()),
        "root" => 1,
        "var" if lower.get(1).map(String::as_str) == Some("home") => 3.min(segments.len()),
        "mnt" if lower.get(1).is_some_and(|s| s.chars().count() == 1) && lower.get(2).map(String::as_str) == Some("users") => {
            4.min(segments.len())
        }
        _ => 0,
    };
    segments[start..].join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/palette_search.json")).unwrap()
    }

    fn terms(value: &Value) -> Vec<String> {
        value.as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn folding_matches_the_original() {
        for entry in fixture()["folds"].as_array().unwrap() {
            let query = entry["query"].as_str().unwrap();
            assert_eq!(fold_search_query(query), entry["folded"].as_str().unwrap(), "{query:?}");
        }
    }

    #[test]
    fn scores_match_the_original_on_the_recorded_grid() {
        let fixture = fixture();
        let mut checked = 0;
        let mut matched = 0;
        for entry in fixture["scores"].as_array().unwrap() {
            let folded = fold_search_query(entry["query"].as_str().unwrap());
            assert_eq!(folded, entry["folded"].as_str().unwrap());
            let got = (!folded.is_empty())
                .then(|| score_search_terms(&folded, &terms(&entry["terms"]), entry["typos"].as_bool().unwrap()))
                .flatten();
            let at = format!("{} {} typos={}", entry["terms"], entry["query"], entry["typos"]);
            match (&got, &entry["match"]) {
                (None, Value::Null) => {}
                (Some(got), want) if !want.is_null() => {
                    matched += 1;
                    let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
                    assert!(close(got.score, want["score"].as_f64().unwrap()), "score {at}: {} vs {}", got.score, want["score"]);
                    assert!(close(got.quality, want["quality"].as_f64().unwrap()), "quality {at}");
                    assert_eq!(got.strong, want["strong"].as_bool().unwrap(), "strong {at}");
                    assert_eq!(got.group_quality.map(|q| (q * 1e9).round()), want.get("groupQuality").and_then(Value::as_f64).map(|q| (q * 1e9).round()), "group {at}");
                    let ranges: Vec<(u64, u64)> = want["ranges"].as_array().unwrap().iter().map(|r| (r["start"].as_u64().unwrap(), r["end"].as_u64().unwrap())).collect();
                    let mine: Vec<(u64, u64)> = got.ranges.iter().map(|r| (r.start as u64, r.end as u64)).collect();
                    assert_eq!(mine, ranges, "ranges {at}");
                }
                (got, want) => panic!("{at}: got {got:?}, want {want}"),
            }
            checked += 1;
        }
        assert!(checked > 900 && matched > 50, "{checked} {matched}");
    }

    #[test]
    fn rankings_match_the_original() {
        let fixture = fixture();
        let items: Vec<Vec<String>> = fixture["items"].as_array().unwrap().iter().map(|i| terms(&i["terms"])).collect();
        let indexed: Vec<usize> = (0..items.len()).collect();
        for entry in fixture["rankings"].as_array().unwrap() {
            let query = fold_search_query(entry["query"].as_str().unwrap());
            let ranked = rank_search_groups(&[((), indexed.clone())], |index, typos, _| {
                score_search_terms(&query, &items[*index], typos)
            });
            let order: Vec<u64> = ranked.into_iter().flat_map(|(_, items)| items).map(|r| r.item as u64).collect();
            let want: Vec<u64> = entry["order"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
            assert_eq!(order, want, "{}", entry["query"]);
        }
    }

    #[test]
    fn project_paths_lose_their_home_prefix() {
        for entry in fixture()["paths"].as_array().unwrap() {
            assert_eq!(project_search_path_term(entry["path"].as_str().unwrap()), entry["term"].as_str().unwrap(), "{}", entry["path"]);
        }
    }
}
