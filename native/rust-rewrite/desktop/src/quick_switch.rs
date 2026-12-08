//! Local subset of the original command palette: current fixture chat and Providers.
//! The result set never queries the filesystem, server search, or external services.

const MAX_QUERY_BYTES: usize = 256;
pub(crate) const MAX_TITLE_BYTES: usize = 256;
const PROVIDERS_LABEL: &str = "Providers";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Item {
    Thread,
    Providers,
}

impl Item {
    pub fn label(self, thread_title: Option<&str>) -> &str {
        match self {
            Self::Thread => title(thread_title).unwrap_or("Current thread"),
            Self::Providers => PROVIDERS_LABEL,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Default)]
pub struct State {
    // Key movement belongs to this query; editing starts at the highest-ranked match.
    moved: Option<(Query, Item)>,
}

impl State {
    pub fn matching(query: &str, thread_title: Option<&str>) -> Vec<Item> {
        Query::parse(query).map_or_else(Vec::new, |query| matches(&query, thread_title))
    }

    pub fn selection(&self, query: &str, thread_title: Option<&str>) -> Option<Item> {
        let key = Query::parse(query)?;
        selected(self.moved.as_ref(), &key, &matches(&key, thread_title))
    }

    pub fn move_selection(
        &mut self,
        query: &str,
        thread_title: Option<&str>,
        direction: Direction,
    ) {
        let Some(key) = Query::parse(query) else {
            self.reset();
            return;
        };
        let items = matches(&key, thread_title);
        let Some(current) = selected(self.moved.as_ref(), &key, &items) else {
            self.reset();
            return;
        };
        let index = items.iter().position(|item| *item == current).unwrap_or(0);
        let next = match direction {
            Direction::Up => (index + items.len() - 1) % items.len(),
            Direction::Down => (index + 1) % items.len(),
        };
        self.moved = Some((key, items[next]));
    }

    pub fn reset(&mut self) {
        self.moved = None;
    }
}

fn selected(moved: Option<&(Query, Item)>, key: &Query, items: &[Item]) -> Option<Item> {
    moved
        .filter(|(query, item)| query == key && items.contains(item))
        .map(|(_, item)| *item)
        .or_else(|| items.first().copied())
}

fn title(thread_title: Option<&str>) -> Option<&str> {
    thread_title.filter(|text| {
        text.len() <= MAX_TITLE_BYTES
            && !text.trim().is_empty()
            && !text.chars().any(char::is_control)
    })
}

/// The bounded subset of the pinned palette's title search: unquoted words
/// may occur out of order and omit filler; a quoted phrase must be adjacent and whole. Native
/// search does not combine fields or search filenames, IDs or message text.
#[derive(PartialEq, Eq)]
pub(crate) struct Query {
    text: String,
    exact_phrase: bool,
    filler_optional: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rank {
    Exact,
    Prefix,
    Phrase,
    WordStarts,
    ContainsTerms,
}

pub(crate) fn fold_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Query {
    pub(crate) fn parse(query: &str) -> Option<Self> {
        if query.len() > MAX_QUERY_BYTES
            || query
                .chars()
                .any(|ch| ch.is_control() && !ch.is_whitespace())
        {
            return None;
        }
        let query = query.trim();
        let exact_phrase = query.starts_with(is_double_quote) && query.ends_with(is_double_quote);
        let text = fold_label(query.trim_matches(|ch: char| {
            ch.is_whitespace() || is_double_quote(ch) || matches!(ch, '\'' | '`' | '‘' | '’')
        }));
        let filler_optional = text.split_whitespace().any(|word| !is_filler(word));
        Some(Self {
            exact_phrase: exact_phrase && !text.is_empty(),
            filler_optional,
            text,
        })
    }

    /// The caller folds a label once if it also needs a folded sort key.
    pub(crate) fn rank(&self, label: &str) -> Option<Rank> {
        let needle = self.text.as_str();
        if needle.is_empty() || label == needle {
            return Some(Rank::Exact);
        }
        if self.exact_phrase {
            return whole_phrase_offsets(label, needle)
                .next()
                .map(|_| Rank::Phrase);
        }
        if label.starts_with(needle) {
            return Some(Rank::Prefix);
        }
        if label.contains(needle) {
            return Some(Rank::Phrase);
        }
        if self
            .required_words()
            .all(|word| word_start_offsets(label, word).next().is_some())
        {
            return Some(Rank::WordStarts);
        }
        self.required_words()
            .all(|word| label.contains(word))
            .then_some(Rank::ContainsTerms)
    }
    fn required_words(&self) -> impl Iterator<Item = &str> {
        self.text
            .split_whitespace()
            .filter(|word| !self.filler_optional || !is_filler(word))
    }

    /// Choose source spans using the same winning match strategy as ranking.
    pub(crate) fn matching_spans(&self, label: &str) -> Vec<std::ops::Range<usize>> {
        let needle = self.text.as_str();
        if needle.is_empty() {
            return Vec::new();
        }
        let Some(rank) = self.rank(label) else {
            return Vec::new();
        };
        let mut spans = Vec::new();
        if self.exact_phrase {
            spans.extend(
                whole_phrase_offsets(label, needle).map(|start| start..start + needle.len()),
            );
        } else {
            match rank {
                Rank::Exact | Rank::Prefix | Rank::Phrase => spans.extend(
                    label
                        .match_indices(needle)
                        .map(|(start, part)| start..start + part.len()),
                ),
                Rank::WordStarts | Rank::ContainsTerms => {
                    let mut terms: Vec<_> = needle.split_whitespace().collect();
                    terms.sort_unstable();
                    terms.dedup();
                    for word in terms {
                        if rank == Rank::WordStarts {
                            spans.extend(
                                word_start_offsets(label, word)
                                    .map(|start| start..start + word.len()),
                            );
                        } else {
                            spans.extend(
                                label
                                    .match_indices(word)
                                    .map(|(start, part)| start..start + part.len()),
                            );
                        }
                    }
                }
            }
        }
        spans.sort_unstable_by_key(|range| range.start);
        spans
    }
}

fn is_double_quote(ch: char) -> bool {
    matches!(ch, '"' | '“' | '”')
}

fn is_filler(word: &str) -> bool {
    matches!(
        word,
        "a" | "an" | "and" | "for" | "in" | "of" | "on" | "the" | "to" | "with"
    )
}

fn word_start_offsets<'a>(label: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    label.char_indices().filter_map(move |(index, _)| {
        let starts_word = label[..index]
            .chars()
            .next_back()
            .is_none_or(|previous| !previous.is_alphanumeric());
        (starts_word && label[index..].starts_with(needle)).then_some(index)
    })
}

fn whole_phrase_offsets<'a>(label: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    word_start_offsets(label, needle).filter(move |start| {
        label[start + needle.len()..]
            .chars()
            .next()
            .is_none_or(|next| !next.is_alphanumeric())
    })
}

fn matches(key: &Query, thread_title: Option<&str>) -> Vec<Item> {
    let mut ranked = Vec::with_capacity(2);
    if let Some(title) = title(thread_title)
        && let Some(rank) = key.rank(&fold_label(title))
    {
        ranked.push((rank, Item::Thread));
    }
    if let Some(rank) = key.rank("providers") {
        ranked.push((rank, Item::Providers));
    }
    // Keep the current fixture thread first on ties.
    ranked.sort_by_key(|(score, _)| *score);
    ranked.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TITLE: Option<&str> = Some("Release launch check");

    #[test]
    fn filters_local_visible_labels_including_unicode_and_multiple_terms() {
        assert_eq!(State::matching("", TITLE), [Item::Thread, Item::Providers]);
        assert_eq!(State::matching(" RELEASE ", TITLE), [Item::Thread]);
        assert_eq!(State::matching("check    launch", TITLE), [Item::Thread]);
        assert_eq!(State::matching("pRoViDeRs", TITLE), [Item::Providers]);
        assert!(State::matching("terminal", TITLE).is_empty());
        assert_eq!(State::matching("ÉCOLE", Some("L’École")), [Item::Thread]);
        assert_eq!(Item::Thread.label(TITLE), "Release launch check");
        assert_eq!(Item::Providers.label(TITLE), "Providers");
    }

    #[test]
    fn exact_and_prefix_matches_beat_contains_but_keep_stable_ties() {
        assert_eq!(
            State::matching("providers", Some("Providers thread")),
            [Item::Providers, Item::Thread]
        );
        assert_eq!(
            State::matching("prov", Some("Set up providers")),
            [Item::Providers, Item::Thread]
        );
        assert_eq!(
            State::matching("prov", Some("Providers thread")),
            [Item::Thread, Item::Providers]
        );
    }

    #[test]
    fn quoted_queries_match_adjacent_whole_words_and_preserve_unicode() {
        assert_eq!(
            State::matching(r#""launch    check""#, TITLE),
            [Item::Thread]
        );
        assert!(State::matching(r#""check launch""#, TITLE).is_empty());
        assert!(State::matching(r#""launch che""#, TITLE).is_empty());
        assert!(State::matching(r#""aunch check""#, TITLE).is_empty());
        assert_eq!(
            State::matching(r#""école vérifie""#, Some("L’École Vérifie")),
            [Item::Thread]
        );
        assert_eq!(State::matching(r#""a.a""#, Some("ba.a.a!")), [Item::Thread]);
        assert_eq!(
            State::matching(r#""""#, TITLE),
            [Item::Thread, Item::Providers]
        );
    }

    #[test]
    fn natural_queries_can_omit_filler_without_matching_unrelated_titles() {
        assert_eq!(State::matching("check the launch", TITLE), [Item::Thread]);
        assert_eq!(State::matching("'check the launch'", TITLE), [Item::Thread]);
        assert!(State::matching("check the terminal", TITLE).is_empty());
        assert!(State::matching("the", TITLE).is_empty());
        assert!(State::matching("the and", Some("Plans and notes")).is_empty());
        assert_eq!(
            State::matching("the and", Some("The Plans and Notes")),
            [Item::Thread]
        );

        let label = "launch check";
        let spans = Query::parse("check the launch")
            .unwrap()
            .matching_spans(label);
        let highlights: Vec<_> = spans.into_iter().map(|span| &label[span]).collect();
        assert_eq!(highlights, ["launch", "check"]);
    }

    #[test]
    fn smart_double_quotes_keep_phrase_order_and_require_filler() {
        assert_eq!(State::matching("“launch check”", TITLE), [Item::Thread]);
        assert!(State::matching("“check launch”", TITLE).is_empty());
        assert!(State::matching("“launch and check”", TITLE).is_empty());
        assert!(State::matching(r#""launch and check""#, TITLE).is_empty());
        assert_eq!(
            State::matching("“launch and check”", Some("Launch and check")),
            [Item::Thread]
        );
    }

    #[test]
    fn moves_and_wraps_and_resets_with_a_new_query() {
        let mut state = State::default();
        assert_eq!(state.selection("", TITLE), Some(Item::Thread));
        state.move_selection("", TITLE, Direction::Up);
        assert_eq!(state.selection("", TITLE), Some(Item::Providers));
        assert_eq!(state.selection("e", TITLE), Some(Item::Thread));
        state.move_selection("", TITLE, Direction::Down);
        assert_eq!(state.selection("", TITLE), Some(Item::Thread));
        state.move_selection("", TITLE, Direction::Down);
        state.reset();
        assert_eq!(state.selection("", TITLE), Some(Item::Thread));
    }

    #[test]
    fn skips_absent_invalid_and_overlong_input_without_fabricating_a_thread() {
        let mut state = State::default();
        assert_eq!(State::matching("", None), [Item::Providers]);
        assert_eq!(
            State::matching("", Some("invalid\0title")),
            [Item::Providers]
        );
        assert_eq!(
            State::matching("", Some(&"界".repeat(MAX_TITLE_BYTES))),
            [Item::Providers]
        );
        state.move_selection("no match", TITLE, Direction::Down);
        assert_eq!(state.selection("no match", TITLE), None);
        state.move_selection("providers", TITLE, Direction::Down);
        assert_eq!(state.selection("providers", TITLE), Some(Item::Providers));
        assert_eq!(state.selection("x\0x", TITLE), None);
        assert_eq!(state.selection(&"界".repeat(MAX_QUERY_BYTES), TITLE), None);
    }
}
