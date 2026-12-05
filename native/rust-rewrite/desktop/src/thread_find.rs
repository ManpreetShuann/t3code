//! Bounded find-in-thread for already-loaded transcript text. This is local
//! literal matching, not a substitute for the pinned client's server search,
//! phrase/token matching, DOM highlights, or full-history count.

const MAX_QUERY_BYTES: usize = 256;
const MAX_ROWS: usize = 512;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_TEXT_BYTES: usize = 512 * 1024;
const MAX_HITS: usize = 512;
const MAX_ID_BYTES: usize = 1024;

/// One non-overlapping, zero-based occurrence within the raw message body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hit {
    pub message_id: String,
    pub row_index: usize,
    pub occurrence: usize,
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
            let needle = query.to_lowercase();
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

                let folded = head.to_lowercase();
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
                    });
                }
            }
        }

        // An edited query should navigate even when its first match is still
        // in the same row and has the same per-row occurrence ordinal.
        previous.as_ref() != self.current() || (!same_query && self.has_matches())
    }

    pub fn current(&self) -> Option<&Hit> {
        self.hits.get(self.active)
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
                occurrence: 1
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
