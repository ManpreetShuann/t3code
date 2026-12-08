//! Per-window history of accepted project catalog selections.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Direction {
    Back,
    Forward,
}

impl Direction {
    pub(super) fn from_bracket(
        key: &str,
        secondary: bool,
        modifiers: u8,
        held: bool,
    ) -> Option<Self> {
        if held || !secondary || modifiers != 1 {
            return None;
        }
        match key {
            "[" => Some(Self::Back),
            "]" => Some(Self::Forward),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Entry {
    Project(String),
    Thread { project: String, id: String },
}

const MAX_ENTRIES: usize = 64;

#[derive(Default)]
pub(super) struct History {
    entries: Vec<Entry>,
    cursor: usize,
}

impl History {
    fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    fn append(&mut self, entry: Entry) {
        if self.current() == Some(&entry) {
            return;
        }
        self.entries.truncate(self.cursor + 1);
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.cursor = self.entries.len() - 1;
    }

    pub(super) fn visit(&mut self, from: Option<Entry>, destination: Entry) {
        if from.as_ref() == Some(&destination) {
            return;
        }
        if let Some(from) = from {
            self.append(from);
        }
        self.append(destination);
    }

    // Looking up a destination does not change the cursor. Apply the selection
    // first, and only commit the move when that selection has been accepted.
    pub(super) fn target(
        &self,
        direction: Direction,
        valid: impl Fn(&Entry) -> bool,
    ) -> Option<(usize, &Entry)> {
        let available =
            |(_, entry): &(usize, &Entry)| self.current() != Some(*entry) && valid(entry);
        let indexed = self.entries.iter().enumerate();
        match direction {
            Direction::Back => indexed.take(self.cursor).rev().find(available),
            Direction::Forward => indexed.skip(self.cursor + 1).find(available),
        }
    }

    pub(super) fn confirm(&mut self, position: usize, entry: &Entry) {
        if self.entries.get(position) == Some(entry) {
            self.cursor = position;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str) -> Entry {
        Entry::Project(id.into())
    }

    fn thread(project: &str, id: &str) -> Entry {
        Entry::Thread {
            project: project.into(),
            id: id.into(),
        }
    }

    #[test]
    fn recorded_visits_navigate_both_directions_and_branch_after_back() {
        let a = project("a");
        let b = thread("a", "b");
        let c = thread("other", "c");
        let d = project("d");
        let mut history = History::default();
        history.visit(Some(a.clone()), b.clone());
        history.visit(Some(b.clone()), c.clone());
        let (position, target) = history.target(Direction::Back, |_| true).unwrap();
        assert_eq!(target, &b);
        assert_eq!(history.current(), Some(&c)); // A refused move keeps the cursor.
        history.confirm(position, &b);
        assert_eq!(history.target(Direction::Forward, |_| true).unwrap().1, &c);
        history.visit(Some(b.clone()), b.clone()); // No-op selections keep forward history.
        assert_eq!(history.target(Direction::Forward, |_| true).unwrap().1, &c);
        history.visit(Some(b), d.clone());
        assert_eq!(history.current(), Some(&d));
        assert!(history.target(Direction::Forward, |_| true).is_none());
        let (position, target) = history
            .target(Direction::Back, |entry| entry == &a)
            .unwrap();
        assert_eq!(target, &a);
        history.confirm(position, &a);
        assert!(history.target(Direction::Back, |_| true).is_none());
    }

    #[test]
    fn only_currently_available_scoped_entries_are_offered() {
        let old = thread("first", "same-id");
        let other = thread("second", "same-id");
        let current = project("first");
        let mut history = History::default();
        history.visit(Some(old.clone()), other.clone());
        history.visit(Some(other), current.clone());
        let (position, target) = history
            .target(Direction::Back, |entry| entry == &old)
            .unwrap();
        assert_eq!(target, &old);
        history.confirm(position, &thread("crossed", "same-id"));
        assert_eq!(history.current(), Some(&current));
        history.confirm(position, &old);
        assert!(history.target(Direction::Forward, |_| false).is_none());
    }

    #[test]
    fn history_is_bounded_and_bracket_shortcuts_do_not_collide_with_thread_step() {
        let mut history = History::default();
        for i in 0..MAX_ENTRIES + 5 {
            history.visit(None, project(&i.to_string()));
        }
        assert_eq!(history.entries.len(), MAX_ENTRIES);
        assert_eq!(history.entries[0], project("5"));
        assert_eq!(
            Direction::from_bracket("[", true, 1, false),
            Some(Direction::Back)
        );
        assert_eq!(
            Direction::from_bracket("]", true, 1, false),
            Some(Direction::Forward)
        );
        assert_eq!(Direction::from_bracket("{", true, 2, false), None);
        assert_eq!(Direction::from_bracket("[", true, 2, false), None);
        assert_eq!(Direction::from_bracket("]", true, 1, true), None);
        assert_eq!(Direction::from_bracket("[", false, 1, false), None);
    }
}
