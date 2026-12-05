//! Match decoration for the native Quick Switch's loaded title/project results.
//! The original title is never modified and ranges always use its UTF-8 bytes.

use std::ops::Range;

/// Match the same trimmed, case-insensitive literal as the result ranker.
/// A lowercase expansion can match only part of an original scalar; display
/// still highlights the full scalar, and merges any touching source ranges.
pub(super) fn match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let folded = text.to_lowercase();
    let mut matches = folded.match_indices(&query).peekable();
    if matches.peek().is_none() {
        return Vec::new();
    }

    let mut folded_offset = 0;
    let mut boundaries: Vec<_> = text
        .char_indices()
        .map(|(original_offset, ch)| {
            let boundary = (folded_offset, original_offset);
            folded_offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            boundary
        })
        .collect();
    // Full-string lowercasing decides the contextual Greek final sigma. Its
    // UTF-8 width equals ordinary lowercase sigma, so the scalar widths still
    // align. Keep the original label unstyled on an unexpected length change.
    if folded_offset != folded.len() {
        return Vec::new();
    }
    boundaries.push((folded.len(), text.len()));

    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (folded_start, part) in matches {
        let folded_end = folded_start + part.len();
        let start = boundaries.partition_point(|(offset, _)| *offset <= folded_start) - 1;
        let end = boundaries.partition_point(|(offset, _)| *offset < folded_end);
        let range = boundaries[start].1..boundaries[end].1;
        if let Some(last) = ranges.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            ranges.push(range);
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn highlights<'a>(text: &'a str, query: &str) -> Vec<&'a str> {
        match_ranges(text, query)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn blank_or_unmatched_query_does_not_style_ranking_fallbacks() {
        assert!(match_ranges("Background thread", "  ").is_empty());
        assert!(match_ranges("Background thread", "infra").is_empty());
        assert!(match_ranges("", "infra").is_empty());
    }

    #[test]
    fn repeated_case_insensitive_literal_preserves_display_text() {
        assert_eq!(
            highlights("InFrA and INFRA", "  infra\n"),
            ["InFrA", "INFRA"]
        );
        assert_eq!(highlights("🚀 Infra", "infra"), ["Infra"]);
        assert_eq!(highlights("café and CAFÉ!", "fé"), ["fé", "FÉ"]);
        assert_eq!(highlights("infra service", "ra serv"), ["ra serv"]);
    }

    #[test]
    fn lowercase_expansions_expand_match_to_original_scalar() {
        assert_eq!(highlights("İ", "i"), ["İ"]);
        assert_eq!(highlights("İ", "\u{307}"), ["İ"]);
        assert_eq!(highlights("Goİng", "i\u{307}n"), ["İn"]);
        assert_eq!(highlights("İİ", "I"), ["İİ"]);
        assert_eq!(highlights("AKb", "k"), ["K"]);
    }

    #[test]
    fn contextual_sigma_agrees_with_picker_ranker() {
        assert_eq!(highlights("ΟΣ", "ς"), ["Σ"]);
        assert_eq!(highlights("ΟΣΑ", "σ"), ["Σ"]);
        assert!(match_ranges("ΟΣ", "σ").is_empty());
    }
}
