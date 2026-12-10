//! `buildSearchSnippet` of `apps/server/src/orchestration-v2/ThreadSearch.ts`:
//! up to 240 characters starting a few words before the match, whitespace
//! collapsed, with ellipses where the text was cut.
//!
//! The original cuts between grapheme clusters with `Intl.Segmenter`, so half
//! a flag or a joined emoji never draws as another character. There is no
//! segmenter here, so [`cluster_containing`] walks clusters forward from the
//! same origin the original segments from, by the rule its own cuts depend on:
//! a base character takes the marks, joiners, variation selectors and skin
//! tones that draw on it, a regional-indicator pair is one flag, a zero-width
//! joiner pulls in what follows, and CRLF is one cluster.
//!
//! That rule is a recorded narrowing. Where the full algorithm keeps more
//! together — an Indic conjunct, a Hangul syllable written in jamo — a cut can
//! land one character off the original's. Every other part of the snippet, and
//! its length bound, is exact.

use super::fold::{mark, string, whitespace};

/// `SNIPPET_LENGTH`.
pub const LENGTH: usize = 240;
/// `SNIPPET_LEAD`: a result row shows one line, so the match must sit near the
/// start to be seen.
const LEAD: usize = 24;

fn is_low_surrogate(unit: u16) -> bool {
    (0xdc00..=0xdfff).contains(&unit)
}

fn is_high_surrogate(unit: u16) -> bool {
    (0xd800..=0xdbff).contains(&unit)
}

/// `String.prototype.codePointAt`.
fn code_point_at(text: &[u16], index: usize) -> u32 {
    let unit = text.get(index).copied().unwrap_or(0);
    match text.get(index + 1).copied() {
        Some(low) if is_high_surrogate(unit) && is_low_surrogate(low) => {
            0x1_0000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00)
        }
        _ => u32::from(unit),
    }
}

fn width_at(text: &[u16], index: usize) -> usize {
    match (text.get(index), text.get(index + 1)) {
        (Some(high), Some(low)) if is_high_surrogate(*high) && is_low_surrogate(*low) => 2,
        _ => 1,
    }
}

/// `ATTACHED`: a mark, a joiner, a presentation selector or a skin tone draws
/// on the character before it.
fn attached(text: &[u16], index: usize) -> bool {
    let code = code_point_at(text, index);
    // `\p{Emoji_Modifier}` is the five skin tones.
    code == 0x200d || (0x1f3fb..=0x1f3ff).contains(&code) || mark(code)
}

fn regional_indicator(text: &[u16], index: usize) -> bool {
    (0x1f1e6..=0x1f1ff).contains(&code_point_at(text, index))
}

/// `isSimpleGrapheme`: ASCII and basic Han ideographs break between one
/// another, except for CRLF.
fn simple_grapheme(unit: u16) -> bool {
    unit < 0x80 || (0x4e00..=0x9fff).contains(&unit)
}

/// `hasSimpleGraphemesAround`, which reads `charCodeAt(index - 1)` as NaN at
/// the start of the text and so answers false there.
fn simple_around(text: &[u16], index: usize) -> bool {
    index > 0
        && simple_grapheme(text[index - 1])
        && text.get(index).copied().is_some_and(simple_grapheme)
}

/// The cluster of `text[from..limit]` that holds `index`, as the offsets
/// `Intl.Segmenter.segment(...).containing(index - from)` reports, shifted
/// back to `text`. `None` when `index` is outside that slice, as `containing`
/// answers `undefined`.
fn cluster_containing(
    text: &[u16],
    from: usize,
    limit: usize,
    index: usize,
) -> Option<(usize, usize)> {
    if index < from || index >= limit {
        return None;
    }
    let mut start = from;
    while start < limit {
        let end = cluster_end(text, start, limit);
        if index < end {
            return Some((start, end));
        }
        start = end;
    }
    None
}

pub(crate) fn cluster_end(text: &[u16], start: usize, limit: usize) -> usize {
    if text.get(start) == Some(&0x0d) && text.get(start + 1) == Some(&0x0a) {
        return (start + 2).min(limit);
    }
    let mut end = (start + width_at(text, start)).min(limit);
    if regional_indicator(text, start) && end < limit && regional_indicator(text, end) {
        end = (end + width_at(text, end)).min(limit);
    }
    while end < limit {
        if attached(text, end) {
            let joiner = code_point_at(text, end) == 0x200d;
            end = (end + width_at(text, end)).min(limit);
            // A joiner binds what follows it, as an emoji sequence does.
            if joiner && end < limit {
                end = (end + width_at(text, end)).min(limit);
            }
            continue;
        }
        break;
    }
    end
}

/// `String.prototype.slice`, which clamps both ends and answers nothing when
/// they cross.
fn slice(text: &[u16], from: usize, to: usize) -> &[u16] {
    let from = from.min(text.len());
    let to = to.min(text.len());
    if from >= to { &[] } else { &text[from..to] }
}

/// `buildSearchSnippet`: `match_start` is a UTF-16 offset into `text`. An
/// offset past the end answers a lone ellipsis, as the original's own slices
/// do, rather than the text's tail.
pub fn build(text: &[u16], match_start: usize) -> String {
    let mut start = match_start.saturating_sub(LEAD);
    let word_start = slice(text, start, match_start)
        .iter()
        .position(|unit| whitespace(*unit));
    if start > 0
        && let Some(offset) = word_start
    {
        start += offset + 1;
    }
    // Cut between characters, not inside an emoji's surrogate pair or before
    // a detached mark.
    while start < match_start
        && (is_low_surrogate(text.get(start).copied().unwrap_or(0)) || attached(text, start))
    {
        start += 1;
    }
    if start > 0 && start < text.len() && !simple_around(text, start) {
        // Start at a pair that resets flag pairing. Starting at LF also resets it.
        let mut segment_start = start;
        while segment_start > 0 && !simple_around(text, segment_start) {
            segment_start -= 1;
        }
        let segment_end = text.len().min(start + LENGTH * 2);
        if let Some((cluster_start, after_cluster)) =
            cluster_containing(text, segment_start, segment_end, start)
            && cluster_start < start
        {
            if after_cluster <= match_start {
                start = after_cluster;
            } else if match_start - cluster_start <= LEAD {
                start = cluster_start;
            }
        }
    }
    // Collapsing whitespace shortens the text, so read more of it.
    let mut raw_end = text.len().min(start + LENGTH * 2);
    if raw_end < text.len() {
        if raw_end > 0 && text[raw_end - 1] == 0x0d && text[raw_end] == 0x0a {
            raw_end += 1;
        } else if !simple_around(text, raw_end) {
            let limit = text.len().min(raw_end + LENGTH);
            if let Some((_, after_cluster)) = cluster_containing(text, start, limit, raw_end - 1) {
                raw_end = after_cluster;
            }
        }
    }
    // Emphasis and code marks do not show in a thread either.
    let shown = collapse(slice(text, start, raw_end));
    let mut end = shown.len().min(LENGTH - 2);
    if end < shown.len() && !simple_around(&shown, end) {
        end = cluster_containing(&shown, 0, shown.len(), end).map_or(end, |(at, _)| at);
    }
    let cut = end < shown.len() || raw_end < text.len();
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.push_str(&string(slice(&shown, 0, end)));
    if cut {
        snippet.push('…');
    }
    snippet
}

/// ``.replace(/\*\*|`+/g, "").replace(/\s+/g, " ").trim()``.
fn collapse(text: &[u16]) -> Vec<u16> {
    let mut stripped: Vec<u16> = Vec::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if text[index] == 0x2a && text.get(index + 1) == Some(&0x2a) {
            index += 2;
            continue;
        }
        if text[index] == 0x60 {
            while index < text.len() && text[index] == 0x60 {
                index += 1;
            }
            continue;
        }
        stripped.push(text[index]);
        index += 1;
    }
    let mut collapsed: Vec<u16> = Vec::with_capacity(stripped.len());
    let mut index = 0;
    while index < stripped.len() {
        if whitespace(stripped[index]) {
            while index < stripped.len() && whitespace(stripped[index]) {
                index += 1;
            }
            collapsed.push(0x20);
            continue;
        }
        collapsed.push(stripped[index]);
        index += 1;
    }
    let mut start = 0;
    let mut end = collapsed.len();
    while start < end && whitespace(collapsed[start]) {
        start += 1;
    }
    while end > start && whitespace(collapsed[end - 1]) {
        end -= 1;
    }
    collapsed[start..end].to_vec()
}

#[cfg(test)]
mod tests {
    use super::super::fold::units;
    use super::*;

    fn of(text: &str, match_start: usize) -> String {
        build(&units(text), match_start)
    }

    #[test]
    fn a_snippet_starts_a_few_words_before_the_match() {
        let text = units("We should fix the sidebar before the release lands this week.");
        let at = string(&text).find("sidebar").expect("the word is there");
        // The lead runs off the front of a short message, so the whole of
        // it is shown with no leading ellipsis.
        assert_eq!(
            build(&text, at),
            "We should fix the sidebar before the release lands this week."
        );
        // Far enough in, the lead cuts at a word and marks the cut.
        let long = units(&format!(
            "{} We should fix the sidebar now.",
            "filler ".repeat(20)
        ));
        let at = string(&long).find("sidebar").expect("the word is there");
        assert_eq!(build(&long, at), "…We should fix the sidebar now.");
    }

    #[test]
    fn a_short_message_is_shown_whole() {
        assert_eq!(of("fix the sidebar", 8), "fix the sidebar");
    }

    #[test]
    fn whitespace_collapses_and_marks_are_dropped() {
        assert_eq!(of("**bold**  and\n`code`  here", 0), "bold and code here");
    }

    #[test]
    fn a_long_message_is_cut_with_an_ellipsis() {
        let text = format!("start {}", "word ".repeat(200));
        let snippet = of(&text, 0);
        assert!(snippet.starts_with("start word"), "{snippet}");
        assert!(snippet.ends_with('…'), "{snippet}");
        assert!(snippet.chars().count() <= LENGTH, "{snippet}");
    }

    #[test]
    fn a_cut_never_splits_a_flag_or_a_joined_emoji() {
        let flags = "🇫🇷🇩🇪🇪🇸".repeat(60);
        let text = units(&format!("{flags} sidebar"));
        let snippet = build(&text, text.len() - 7);
        assert!(snippet.contains("sidebar"), "{snippet}");
        // Each kept flag is a whole pair of regional indicators.
        let indicators = snippet
            .chars()
            .filter(|character| ('\u{1f1e6}'..='\u{1f1ff}').contains(character))
            .count();
        assert_eq!(indicators % 2, 0, "{snippet}");
    }
}
