//! Match decoration for the native Quick Switch's loaded title/project results.
//! The original title is never modified and ranges always use its UTF-8 bytes.

use std::ops::Range;

use crate::quick_switch::{MAX_TITLE_BYTES, Query, fold_label};

/// Map the winning folded match back onto complete source scalars. Whitespace
/// folded to one ASCII space maps to the whole original whitespace run.
pub(super) fn match_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    if text.len() > MAX_TITLE_BYTES {
        return Vec::new();
    }
    let Some(query) = Query::parse(query) else {
        return Vec::new();
    };
    let folded = fold_label(text);
    let matches = query.matching_spans(&folded);
    if matches.is_empty() {
        return Vec::new();
    }

    let mut folded_offset = 0;
    let mut boundaries = Vec::with_capacity(text.len() + 1);
    let mut whitespace = None;
    let mut original_end = 0;
    for (original_offset, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if folded_offset > 0 {
                whitespace.get_or_insert(original_offset);
            }
            continue;
        }
        if let Some(start) = whitespace.take() {
            boundaries.push((folded_offset, start));
            folded_offset += 1;
        }
        boundaries.push((folded_offset, original_offset));
        folded_offset += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        original_end = original_offset + ch.len_utf8();
    }
    // Contextual Greek final sigma has the same width as ordinary lowercase
    // sigma. Prefer no highlight to incorrect offsets if widths ever diverge.
    if folded_offset != folded.len() {
        return Vec::new();
    }
    boundaries.push((folded.len(), original_end));

    let mut ranges: Vec<Range<usize>> = Vec::new();
    for span in matches {
        let start = boundaries.partition_point(|(offset, _)| *offset <= span.start) - 1;
        let end = boundaries.partition_point(|(offset, _)| *offset < span.end);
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
    fn unordered_terms_highlight_in_source_order_and_only_for_a_full_match() {
        assert_eq!(
            highlights("Release Launch Check", "check    launch"),
            ["Launch", "Check"]
        );
        assert_eq!(
            highlights("preLaunch other check", "check launch"),
            ["Launch", "check"]
        );
        assert!(match_ranges("Launch", "launch check").is_empty());
        assert_eq!(
            highlights("Release preLaunch Launch", "launch release"),
            ["Release", "Launch"]
        );
    }

    #[test]
    fn quoted_whole_phrases_and_folded_whitespace_map_to_original_text() {
        assert_eq!(
            highlights("  L’École\u{2003} \tVérifie!  ", r#""école vérifie""#),
            ["École\u{2003} \tVérifie"]
        );
        assert_eq!(highlights("   Infra  ", r#""infra""#), ["Infra"]);
        assert_eq!(highlights("ba.a.a!", r#""a.a""#), ["a.a"]);
        assert_eq!(
            highlights("check \t launch?", " check launch "),
            ["check \t launch"]
        );
        assert!(match_ranges("preLaunch Check", r#""launch check""#).is_empty());
        assert!(match_ranges("Launch Checker", r#""launch check""#).is_empty());
        assert!(match_ranges("Launch Check", r#""check launch""#).is_empty());
    }

    #[test]
    fn oversized_inputs_and_control_queries_are_unstyled() {
        assert!(match_ranges(&"i".repeat(MAX_TITLE_BYTES + 1), "i").is_empty());
        assert!(match_ranges("infra", &"i".repeat(257)).is_empty());
        assert!(match_ranges("infra", "i\0").is_empty());
    }

    #[test]
    fn contextual_sigma_agrees_with_picker_ranker() {
        assert_eq!(highlights("ΟΣ", "ς"), ["Σ"]);
        assert_eq!(highlights("ΟΣΑ", "σ"), ["Σ"]);
        assert!(match_ranges("ΟΣ", "σ").is_empty());
    }
}
