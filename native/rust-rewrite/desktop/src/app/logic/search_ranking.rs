//! `packages/shared/src/searchRanking.ts`: the one scoring scheme the command
//! palette, the model picker, the slash menu and the sidebar search share.
//!
//! Lower scores rank first. Lengths and indexes count characters, which is
//! what the original's UTF-16 indexes equal for text in the basic plane.

use std::cmp::Ordering;

#[derive(Clone, Debug)]
pub(crate) struct Ranked<T> {
    pub(crate) item: T,
    pub(crate) score: i64,
    pub(crate) tie_breaker: String,
}

pub(crate) fn normalize_search_query(input: &str, trim_leading: Option<fn(char) -> bool>) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match trim_leading {
        Some(predicate) => trimmed.trim_start_matches(predicate).to_lowercase(),
        None => trimmed.to_lowercase(),
    }
}

/// Strips what `PATH_QUERY_PREFIX_PATTERN` strips: leading `@` and `/`, and `.` or `..` that
/// stand for a directory (followed by `/` or the end).
pub(crate) fn strip_path_query_prefix(query: &str) -> &str {
    let mut rest = query;
    loop {
        if let Some(next) = rest.strip_prefix('@').or_else(|| rest.strip_prefix('/')) {
            rest = next;
            continue;
        }
        let dots = rest.chars().take_while(|ch| *ch == '.').count();
        if (1..=2).contains(&dots) {
            let after = &rest[dots..];
            if after.is_empty() || after.starts_with('/') {
                rest = after;
                continue;
            }
        }
        return rest;
    }
}

fn char_len(value: &str) -> i64 {
    value.chars().count() as i64
}

fn char_index_of(value: &str, needle: &str) -> Option<i64> {
    value
        .find(needle)
        .map(|byte| value[..byte].chars().count() as i64)
}

pub(crate) fn score_subsequence_match(value: &str, query: &str, ignore_position: bool) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let query: Vec<char> = query.chars().collect();
    let mut query_index = 0;
    let mut first_match: i64 = -1;
    let mut previous_match: i64 = -1;
    let mut gap_penalty: i64 = 0;
    for (value_index, ch) in value.chars().enumerate() {
        let value_index = value_index as i64;
        if ch != query[query_index] {
            continue;
        }
        if first_match == -1 {
            first_match = value_index;
        }
        if previous_match != -1 {
            gap_penalty += value_index - previous_match - 1;
        }
        previous_match = value_index;
        query_index += 1;
        if query_index == query.len() {
            let span_penalty = previous_match - first_match + 1 - query.len() as i64;
            if ignore_position {
                return Some(gap_penalty * 3 + span_penalty);
            }
            let length_penalty = 64.min(char_len(value) - query.len() as i64);
            return Some(first_match * 2 + gap_penalty * 3 + span_penalty + length_penalty);
        }
    }
    None
}

fn length_penalty(value: &str, query: &str) -> i64 {
    64.min(0.max(char_len(value) - char_len(query)))
}

fn boundary_match_index(value: &str, query: &str, markers: &[&str]) -> Option<i64> {
    markers
        .iter()
        .filter_map(|marker| {
            char_index_of(value, &format!("{marker}{query}")).map(|index| index + char_len(marker))
        })
        .min()
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QueryMatch<'a> {
    pub(crate) exact_base: i64,
    pub(crate) prefix_base: Option<i64>,
    pub(crate) boundary_base: Option<i64>,
    pub(crate) includes_base: Option<i64>,
    pub(crate) fuzzy_base: Option<i64>,
    pub(crate) boundary_markers: Option<&'a [&'a str]>,
    pub(crate) ignore_position: bool,
}

/// `value` and `query` must already be trimmed and lowercased.
pub(crate) fn score_query_match(value: &str, query: &str, options: QueryMatch<'_>) -> Option<i64> {
    let penalty = if options.ignore_position {
        0
    } else {
        length_penalty(value, query)
    };
    if value.is_empty() || query.is_empty() {
        return None;
    }
    if value == query {
        return Some(options.exact_base);
    }
    if let Some(base) = options.prefix_base
        && value.starts_with(query)
    {
        return Some(base + penalty);
    }
    if let Some(base) = options.boundary_base {
        let markers = options.boundary_markers.unwrap_or(&[" ", "-", "_", "/"]);
        if let Some(index) = boundary_match_index(value, query, markers) {
            return Some(base + if options.ignore_position { 0 } else { index * 2 } + penalty);
        }
    }
    if let Some(base) = options.includes_base
        && let Some(index) = char_index_of(value, query)
    {
        return Some(base + if options.ignore_position { 0 } else { index * 2 } + penalty);
    }
    if let Some(base) = options.fuzzy_base
        && let Some(score) = score_subsequence_match(value, query, options.ignore_position)
    {
        return Some(base + score);
    }
    None
}

fn locale_compare(left: &str, right: &str) -> Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then_with(|| right.cmp(left))
}

fn compare<T>(left: &Ranked<T>, right: &Ranked<T>) -> Ordering {
    left.score
        .cmp(&right.score)
        .then_with(|| locale_compare(&left.tie_breaker, &right.tie_breaker))
}

pub(crate) fn insert_ranked<T>(entries: &mut Vec<Ranked<T>>, candidate: Ranked<T>, limit: usize) {
    if limit == 0 {
        return;
    }
    let index = entries.partition_point(|current| compare(&candidate, current) != Ordering::Less);
    if entries.len() < limit {
        entries.insert(index, candidate);
        return;
    }
    if index >= limit {
        return;
    }
    entries.insert(index, candidate);
    entries.pop();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranked(score: i64, tie_breaker: &str) -> Ranked<String> {
        Ranked {
            item: tie_breaker.to_owned(),
            score,
            tie_breaker: tie_breaker.to_owned(),
        }
    }

    #[test]
    fn normalizes_by_trimming_lowercasing_and_dropping_a_leading_pattern() {
        assert_eq!(normalize_search_query("  Foo ", None), "foo");
        assert_eq!(normalize_search_query("   ", None), "");
        assert_eq!(
            normalize_search_query("//Src", Some(|ch| ch == '/')),
            "src"
        );
    }

    #[test]
    fn path_query_prefixes_keep_dotfiles() {
        assert_eq!(strip_path_query_prefix("@src/a"), "src/a");
        assert_eq!(strip_path_query_prefix("./src"), "src");
        assert_eq!(strip_path_query_prefix("../src"), "src");
        assert_eq!(strip_path_query_prefix(".github"), ".github");
        assert_eq!(strip_path_query_prefix(".env"), ".env");
        assert_eq!(strip_path_query_prefix("@./.."), "");
    }

    #[test]
    fn subsequence_scores_prefer_early_tight_matches() {
        let tight = score_subsequence_match("button", "btn", false).unwrap();
        let loose = score_subsequence_match("a big tunnel nest", "btn", false).unwrap();
        assert!(tight < loose);
        assert_eq!(score_subsequence_match("abc", "abd", false), None);
        assert_eq!(score_subsequence_match("abc", "", false), Some(0));
        assert_eq!(score_subsequence_match("abc", "ac", true), Some(4));
    }

    #[test]
    fn query_match_tiers_rank_exact_prefix_boundary_includes_then_fuzzy() {
        let options = QueryMatch {
            exact_base: 0,
            prefix_base: Some(2),
            boundary_base: Some(4),
            includes_base: Some(6),
            fuzzy_base: Some(100),
            ..QueryMatch::default()
        };
        let exact = score_query_match("model", "model", options).unwrap();
        let prefix = score_query_match("model-picker", "model", options).unwrap();
        let boundary = score_query_match("a-model", "model", options).unwrap();
        let includes = score_query_match("aamodel", "model", options).unwrap();
        let fuzzy = score_query_match("mxoxdxexl", "model", options).unwrap();
        assert!(exact < prefix && prefix < boundary && boundary < includes && includes < fuzzy);
        assert_eq!(score_query_match("", "a", options), None);
        assert_eq!(score_query_match("zzz", "a", options), None);
    }

    #[test]
    fn boundary_markers_can_be_narrowed() {
        let options = QueryMatch {
            exact_base: 0,
            boundary_base: Some(4),
            boundary_markers: Some(&["-"]),
            ..QueryMatch::default()
        };
        assert!(score_query_match("a-model", "model", options).is_some());
        assert!(score_query_match("a model", "model", options).is_none());
    }

    #[test]
    fn ranked_insertion_orders_by_score_then_tie_breaker_and_honors_the_limit() {
        let mut entries = Vec::new();
        for candidate in [ranked(5, "b"), ranked(1, "z"), ranked(5, "a"), ranked(9, "c")] {
            insert_ranked(&mut entries, candidate, 3);
        }
        let order: Vec<_> = entries.iter().map(|entry| entry.item.as_str()).collect();
        assert_eq!(order, ["z", "a", "b"]);
        insert_ranked(&mut entries, ranked(0, "first"), 0);
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn scores_match_the_original_scorer_on_the_recorded_grid() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/search_ranking.json")).unwrap();
        let profiles = fixture["profiles"].as_object().unwrap();
        let expected = |entry: &serde_json::Value| entry["score"].as_i64();
        let mut checked = 0;
        for entry in fixture["scores"].as_array().unwrap() {
            let profile = &profiles[entry["profile"].as_str().unwrap()];
            let markers: Option<Vec<&str>> = profile.get("boundaryMarkers").map(|list| {
                list.as_array().unwrap().iter().map(|m| m.as_str().unwrap()).collect()
            });
            let base = |name: &str| profile.get(name).and_then(serde_json::Value::as_i64);
            let options = QueryMatch {
                exact_base: base("exactBase").unwrap(),
                prefix_base: base("prefixBase"),
                boundary_base: base("boundaryBase"),
                includes_base: base("includesBase"),
                fuzzy_base: base("fuzzyBase"),
                boundary_markers: markers.as_deref(),
                ignore_position: profile.get("ignorePosition").and_then(serde_json::Value::as_bool) == Some(true),
            };
            let value = entry["value"].as_str().unwrap();
            let query = entry["query"].as_str().unwrap();
            assert_eq!(score_query_match(value, query, options), expected(entry), "{entry}");
            checked += 1;
        }
        for entry in fixture["subsequences"].as_array().unwrap() {
            let value = entry["value"].as_str().unwrap();
            let query = entry["query"].as_str().unwrap();
            let ignore = entry["ignorePosition"].as_bool().unwrap();
            assert_eq!(score_subsequence_match(value, query, ignore), expected(entry), "{entry}");
            checked += 1;
        }
        assert!(checked > 700);
    }
}
