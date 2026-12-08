//! Bounded find-in-thread for already-loaded transcript text. This is local
//! literal matching, not a substitute for the pinned client's server search,
//! phrase/token matching, DOM highlights, or full-history count.

use std::ops::Range;

const MAX_QUERY_BYTES: usize = 256;
const MAX_ROWS: usize = 512;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_TEXT_BYTES: usize = 512 * 1024;
const MAX_HITS: usize = 512;
const MAX_ID_BYTES: usize = 1024;

/// A paintable source range, in source order rather than navigation order.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct SourceMatch {
    pub range: Range<usize>,
    pub active: bool,
}

/// One non-overlapping, zero-based occurrence within the raw message body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hit {
    pub message_id: String,
    pub row_index: usize,
    pub occurrence: usize,
    source_bytes: usize,
}

impl Hit {
    fn position(&self) -> (&str, usize, usize) {
        (&self.message_id, self.row_index, self.occurrence)
    }
}

#[derive(Default, Eq, PartialEq)]
enum Query {
    #[default]
    Empty,
    TooLong,
    Text(String),
}

impl Query {
    fn new(input: &str) -> Self {
        // Check length first so even trimming cannot create unbounded work.
        if input.len() > MAX_QUERY_BYTES {
            return Self::TooLong;
        }
        let input = input.trim();
        if input.is_empty() {
            Self::Empty
        } else {
            Self::Text(input.to_owned())
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    query: Query,
    hits: Vec<Hit>,
    active: usize,
    capped: bool,
}

impl State {
    /// Rebuild with the new loaded row snapshot. Keep the same message and
    /// occurrence for unchanged queries, even if older rows are now prepended.
    /// Returns true when the active hit or its physical row position changed.
    pub fn refresh<'a>(
        &mut self,
        query: &str,
        rows: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> bool {
        let previous = self.current().cloned();
        let query = Query::new(query);
        let same_query = self.query == query;
        self.query = query;
        self.hits.clear();
        self.active = 0;
        self.capped = false;

        if let Query::Text(query) = &self.query {
            let needle = fold_search(query);
            let mut remaining = MAX_TEXT_BYTES;

            'rows: for (row_index, (message_id, message)) in rows.into_iter().enumerate() {
                if row_index >= MAX_ROWS || remaining == 0 {
                    self.capped = true;
                    break;
                }
                if message_id.is_empty() || message_id.len() > MAX_ID_BYTES {
                    self.capped = true;
                    continue;
                }
                let head = bounded_prefix(message, MAX_ROW_BYTES.min(remaining));
                remaining -= head.len();
                self.capped |= head.len() < message.len();

                let folded = fold_search(head);
                for (occurrence, _) in folded.match_indices(&needle).enumerate() {
                    if self.hits.len() == MAX_HITS {
                        self.capped = true;
                        break 'rows;
                    }
                    if same_query
                        && previous.as_ref().is_some_and(|old| {
                            old.message_id == message_id && old.occurrence == occurrence
                        })
                    {
                        self.active = self.hits.len();
                    }
                    self.hits.push(Hit {
                        message_id: message_id.to_owned(),
                        row_index,
                        occurrence,
                        source_bytes: head.len(),
                    });
                }
            }
        }

        // An edited query should navigate even when its first match is still
        // in the same row and has the same per-row occurrence ordinal.
        // Source length guards highlighting, but changing the scan prefix
        // without moving the active hit must not trigger scroll navigation.
        previous.as_ref().map(Hit::position) != self.current().map(Hit::position)
            || (!same_query && self.has_matches())
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.active)
    }

    /// Rebuild paint ranges for just this row from the exact prefix and hit
    /// budget already counted by Find. Re-resolving against the displayed
    /// text avoids using stale offsets if a transcript page has changed.
    pub(crate) fn source_matches(&self, message_id: &str, source: &str) -> Vec<SourceMatch> {
        let Query::Text(query) = &self.query else {
            return Vec::new();
        };
        let Some(first) = self
            .hits
            .iter()
            .position(|hit| hit.message_id == message_id)
        else {
            return Vec::new();
        };
        let first_hit = &self.hits[first];
        let Some(source) = source.get(..first_hit.source_bytes) else {
            return Vec::new();
        };
        let count = self.hits[first..]
            .iter()
            .take_while(|hit| hit.row_index == first_hit.row_index)
            .count();
        let needle = fold_search(query);
        let folded = fold_search(source);

        // Folded widths can differ from source widths. Resolve all ranges in
        // one monotonic pass; rescanning from the row start per hit would make
        // painting a dense result row quadratic.
        let mut raw = source.chars();
        let mut source_byte = 0;
        let mut folded_byte = 0;
        let mut advance = |target| {
            while folded_byte < target {
                let ch = raw.next()?;
                folded_byte += fold_scalar(ch).len_utf8();
                source_byte += ch.len_utf8();
            }
            (folded_byte == target).then_some(source_byte)
        };
        folded
            .match_indices(&needle)
            .take(count)
            .enumerate()
            .filter_map(|(occurrence, (offset, found))| {
                let start = advance(offset)?;
                let end = advance(offset + found.len())?;
                Some(SourceMatch {
                    range: start..end,
                    active: first + occurrence == self.active,
                })
            })
            .collect()
    }

    #[cfg(test)]
    fn active_source_range(&self, message_id: &str, source: &str) -> Option<Range<usize>> {
        self.source_matches(message_id, source)
            .into_iter()
            .find(|found| found.active)
            .map(|found| found.range)
    }

    pub fn step(&mut self, backwards: bool) -> bool {
        if self.hits.len() < 2 {
            return false;
        }
        self.active = if backwards {
            self.active.checked_sub(1).unwrap_or(self.hits.len() - 1)
        } else {
            (self.active + 1) % self.hits.len()
        };
        true
    }

    pub fn label(&self) -> String {
        match self.query {
            Query::Empty => String::new(),
            Query::TooLong => "0/0 (query too long)".into(),
            Query::Text(_) => format!(
                "{}/{}{}",
                if self.has_matches() {
                    self.active + 1
                } else {
                    0
                },
                self.hits.len(),
                if self.capped { "+ (capped)" } else { "" },
            ),
        }
    }

    pub fn has_matches(&self) -> bool {
        !self.hits.is_empty()
    }
}

/// Mirror the original literal Find folding: keyboard apostrophes are
/// interchangeable, both lowercase sigmas match, and dotted İ folds to i
/// without adding an extra combining character to the searchable text.
fn fold_scalar(value: char) -> char {
    match value {
        'İ' => 'i',
        '‘' | '’' => '\'',
        'ς' => 'σ',
        _ => {
            let mut lowered = value.to_lowercase();
            let first = lowered.next().unwrap_or(value);
            if first.len_utf16() == value.len_utf16() && lowered.next().is_none() {
                first
            } else {
                value
            }
        }
    }
}

fn fold_search(text: &str) -> String {
    text.chars().map(fold_scalar).collect()
}

fn bounded_prefix(value: &str, max_bytes: usize) -> &str {
    let mut end = value.len().min(max_bytes);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_literal_case_insensitive_matches_are_non_overlapping_and_wrap() {
        let mut state = State::default();
        let rows = [("early", "blå BLÅ"), ("mid", "unrelated"), ("late", "blå")];
        assert!(state.refresh("  BLå  ", rows));
        assert_eq!(state.label(), "1/3");
        assert_eq!(state.current().unwrap().occurrence, 0);
        assert!(state.step(false));
        assert_eq!(state.current().unwrap().occurrence, 1);
        assert!(state.step(false));
        assert_eq!(state.current().unwrap().message_id, "late");
        assert_eq!(state.current().unwrap().row_index, 2);
        assert!(state.step(false));
        assert_eq!(state.label(), "1/3");
        assert!(state.step(true));
        assert_eq!(state.label(), "3/3");

        assert!(state.refresh("aa", [("r", "aaaaa")]));
        assert_eq!(state.label(), "1/2");
        assert!(state.step(false));
        assert_eq!(state.current().unwrap().occurrence, 1);
    }

    #[test]
    fn empty_query_never_scans_and_missing_query_cannot_step() {
        let mut state = State::default();
        let rows = std::iter::from_fn(|| -> Option<(&str, &str)> {
            panic!("empty/oversize queries must not request transcript rows");
        });
        assert!(!state.refresh("   ", rows.clone()));
        assert_eq!(state.label(), "");
        assert!(!state.refresh(&"x".repeat(MAX_QUERY_BYTES + 1), rows));
        assert_eq!(state.label(), "0/0 (query too long)");
        assert!(!state.refresh("missing", [("r", "There is nothing here.")]));
        assert_eq!(state.label(), "0/0");
        assert!(!state.has_matches());
        assert!(state.current().is_none());
        assert!(!state.step(true));
    }

    #[test]
    fn active_source_range_distinguishes_occurrences_after_unicode_folding() {
        let mut state = State::default();
        let user = "🦀 İ i 東京";
        assert!(state.refresh("i", [("user", user)]));
        assert_eq!(state.active_source_range("user", user), Some(5..7));
        assert!(state.step(false));
        let second = state.active_source_range("user", user).unwrap();
        assert_eq!(second, 8..9);
        assert_eq!(&user[second.clone()], "i");
        assert_eq!(state.active_source_range("other", user), None);
        assert_eq!(state.active_source_range("user", "İ"), None);
        assert!(state.refresh("i", [("older", "i"), ("user", user)]));
        assert_eq!(state.active_source_range("user", user), Some(second));
        assert!(state.refresh("東京", [("user", user)]));
        assert_eq!(
            &user[state.active_source_range("user", user).unwrap()],
            "東京"
        );
        let capped = format!("{}東京", "x".repeat(MAX_ROW_BYTES));
        assert_eq!(state.active_source_range("user", &capped), None);
    }

    #[test]
    fn highlights_all_counted_occurrences_and_preserves_the_active_one_across_rows() {
        let mut state = State::default();
        let source = "🦀 Don’t DON'T";
        assert!(state.refresh("don't", [("active", source), ("passive", "DON‘T")]));
        let paint = |state: &State| {
            state
                .source_matches("active", source)
                .into_iter()
                .map(|found| (&source[found.range], found.active))
                .collect::<Vec<_>>()
        };
        assert_eq!(paint(&state), vec![("Don’t", true), ("DON'T", false)]);
        assert_eq!(
            state.source_matches("passive", "DON‘T"),
            vec![SourceMatch {
                range: 0..7,
                active: false
            }]
        );
        assert!(state.step(false));
        assert_eq!(paint(&state), vec![("Don’t", false), ("DON'T", true)]);
        assert!(state.step(false));
        assert_eq!(paint(&state), vec![("Don’t", false), ("DON'T", false)]);
        assert_eq!(
            state.source_matches("passive", "DON‘T"),
            vec![SourceMatch {
                range: 0..7,
                active: true
            }]
        );
        assert!(state.source_matches("unknown", source).is_empty());
        assert!(state.refresh("", [("active", source)]));
        assert!(paint(&state).is_empty());
    }

    #[test]
    fn passive_highlights_do_not_paint_occurrences_beyond_the_global_budget() {
        let mut state = State::default();
        let leading = "i".repeat(MAX_HITS - 1);
        let last = "İiİ";
        assert!(state.refresh("i", [("leading", leading.as_str()), ("last", last)]));
        assert_eq!(state.label(), format!("1/{MAX_HITS}+ (capped)"));
        assert_eq!(
            state.source_matches("last", last),
            vec![SourceMatch {
                range: 0..2,
                active: false
            }]
        );
        assert!(state.step(true));
        assert_eq!(
            state.source_matches("last", last),
            vec![SourceMatch {
                range: 0..2,
                active: true
            }]
        );
        assert!(state.source_matches("last", "ỉ").is_empty());
    }

    #[test]
    fn original_find_folds_keyboard_apostrophes_and_greek_final_sigma() {
        let mut state = State::default();
        let source = "🦀 Don’t DON'T DON‘T • ΟΣ ος οσ";
        assert!(state.refresh("don't", [("row", source)]));
        assert_eq!(state.label(), "1/3");
        for expected in ["Don’t", "DON'T", "DON‘T"] {
            assert_eq!(
                &source[state.active_source_range("row", source).unwrap()],
                expected
            );
            assert!(state.step(false));
        }
        // Equivalence applies to the query as well as the message.
        assert!(state.refresh("don’t", [("row", source)]));
        assert_eq!(state.label(), "1/3");
        assert!(state.refresh("οσ", [("row", source)]));
        assert_eq!(state.label(), "1/3");
        for expected in ["ΟΣ", "ος", "οσ"] {
            assert_eq!(
                &source[state.active_source_range("row", source).unwrap()],
                expected
            );
            assert!(state.step(false));
        }
    }

    #[test]
    fn dotted_capital_i_never_creates_a_match_for_an_unwritten_combining_dot() {
        let mut state = State::default();
        let source = "İS i\u{307}s";
        assert!(state.refresh("is", [("row", source)]));
        assert_eq!(state.label(), "1/1");
        assert_eq!(
            &source[state.active_source_range("row", source).unwrap()],
            "İS"
        );
        assert!(state.refresh("\u{307}", [("row", source)]));
        assert_eq!(state.label(), "1/1");
        assert_eq!(
            &source[state.active_source_range("row", source).unwrap()],
            "\u{307}"
        );
    }

    #[test]
    fn active_source_range_honors_the_exact_aggregate_search_prefix() {
        let padding = "x".repeat(MAX_ROW_BYTES);
        let tail = "x".repeat(MAX_ROW_BYTES - 2);
        let full_rows = (MAX_TEXT_BYTES / MAX_ROW_BYTES) - 1;
        let mut state = State::default();
        let rows = std::iter::repeat_n(("padding", padding.as_str()), full_rows)
            .chain([("tail", tail.as_str()), ("user", "éÉ")]);
        assert!(state.refresh("é", rows));
        assert_eq!(state.label(), "1/1+ (capped)");
        assert_eq!(state.active_source_range("user", "éÉ"), Some(0..2));
        // A refreshed source whose new first scalar crosses that prefix has
        // no safe active range until the occurrence list itself is refreshed.
        assert_eq!(state.active_source_range("user", "東é"), None);
    }

    #[test]
    fn refresh_retains_occurrence_but_remaps_a_prepended_row() {
        let mut state = State::default();
        let original = [("a", "hi"), ("b", "hi HI")];
        assert!(state.refresh("hi", original));
        assert!(state.step(true));
        assert_eq!(state.current().unwrap().occurrence, 1);
        assert!(!state.refresh("hi", original));

        let prepended = [("older", "hi"), ("a", "hi"), ("b", "hi HI")];
        assert!(state.refresh("hi", prepended));
        assert_eq!(state.label(), "4/4");
        assert_eq!(
            state.current().unwrap(),
            &Hit {
                message_id: "b".into(),
                row_index: 2,
                occurrence: 1,
                source_bytes: 5,
            }
        );

        let appended = [("older", "hi"), ("a", "hi"), ("b", "hi HI"), ("new", "hi")];
        assert!(!state.refresh("hi", appended));
        assert_eq!(state.label(), "4/5");
        assert!(state.refresh("HI", appended));
        assert_eq!(state.label(), "1/5");
        assert!(state.refresh("HI", [("a", "hi"), ("b", "hi")]));
        assert_eq!(state.current().unwrap().message_id, "a");
    }

    #[test]
    fn a_single_hit_does_not_move_but_a_changed_query_navigates_same_row() {
        let mut state = State::default();
        let rows = [("a", "alpha beta")];
        assert!(state.refresh("alpha", rows));
        assert!(!state.step(true));
        assert!(!state.step(false));
        assert!(state.refresh("beta", rows));
        assert_eq!(state.label(), "1/1");
        assert!(state.refresh("", rows));
        assert!(state.current().is_none());
    }

    #[test]
    fn row_size_and_total_caps_are_explicit_and_keep_utf8_boundaries() {
        let huge = "x".repeat(MAX_ROW_BYTES - 1) + "🦀 match";
        let mut state = State::default();
        assert!(!state.refresh("match", [("a", huge.as_str())]));
        assert_eq!(state.label(), "0/0+ (capped)");
        assert_eq!(bounded_prefix("ab🦀c", 5), "ab");

        let full = "x".repeat(MAX_ROW_BYTES);
        let rows = std::iter::repeat_n(("a", full.as_str()), MAX_TEXT_BYTES / MAX_ROW_BYTES)
            .chain([("next", "match")]);
        assert!(!state.refresh("match", rows));
        assert_eq!(state.label(), "0/0+ (capped)");
    }

    #[test]
    fn row_and_match_limits_are_capped_only_after_an_actual_overrun() {
        let mut state = State::default();
        assert!(!state.refresh("y", std::iter::repeat_n(("a", "x"), MAX_ROWS)));
        assert_eq!(state.label(), "0/0");
        assert!(!state.refresh("y", std::iter::repeat_n(("a", "x"), MAX_ROWS + 1)));
        assert_eq!(state.label(), "0/0+ (capped)");

        assert!(state.refresh("x", [("a", "x".repeat(MAX_HITS).as_str())]));
        assert_eq!(state.label(), format!("1/{MAX_HITS}"));
        assert!(!state.refresh("x", [("a", "x".repeat(MAX_HITS + 1).as_str())]));
        assert_eq!(state.label(), format!("1/{MAX_HITS}+ (capped)"));
    }
}
