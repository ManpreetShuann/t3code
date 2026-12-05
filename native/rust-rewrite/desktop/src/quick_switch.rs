//! Local subset of the original command palette: current fixture chat and Providers.
//! The result set never queries the filesystem, server search, or external services.

const MAX_QUERY_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 256;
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
    moved: Option<(String, Item)>,
}

impl State {
    pub fn matching(query: &str, thread_title: Option<&str>) -> Vec<Item> {
        query_key(query).map_or_else(Vec::new, |query| matches(&query, thread_title))
    }

    pub fn selection(&self, query: &str, thread_title: Option<&str>) -> Option<Item> {
        let key = query_key(query)?;
        selected(self.moved.as_ref(), &key, &matches(&key, thread_title))
    }

    pub fn move_selection(
        &mut self,
        query: &str,
        thread_title: Option<&str>,
        direction: Direction,
    ) {
        let Some(key) = query_key(query) else {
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

fn selected(moved: Option<&(String, Item)>, key: &str, items: &[Item]) -> Option<Item> {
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

fn query_key(query: &str) -> Option<String> {
    if query.len() > MAX_QUERY_BYTES
        || query
            .chars()
            .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return None;
    }
    Some(
        query
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase(),
    )
}

fn matches(key: &str, thread_title: Option<&str>) -> Vec<Item> {
    let mut ranked = Vec::with_capacity(2);
    if let Some(title) = title(thread_title)
        && let Some(rank) = rank(&title.to_lowercase(), key)
    {
        ranked.push((rank, Item::Thread));
    }
    if let Some(rank) = rank("providers", key) {
        ranked.push((rank, Item::Providers));
    }
    // Exact and prefix results beat contains; keep the current thread first on ties.
    ranked.sort_by_key(|(score, _)| *score);
    ranked.into_iter().map(|(_, item)| item).collect()
}

fn rank(label: &str, key: &str) -> Option<u8> {
    if label == key {
        Some(0)
    } else if label.starts_with(key) {
        Some(1)
    } else if key.split_whitespace().all(|word| label.contains(word)) {
        Some(2)
    } else {
        None
    }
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
