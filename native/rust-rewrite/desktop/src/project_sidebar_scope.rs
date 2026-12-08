//! Window-local project filter. Empty scope means all projects. A filter is
//! display state, not a grant or a replacement for the active route.
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct ProjectScope(BTreeSet<String>);

impl ProjectScope {
    pub(super) fn contains(&self, id: &str) -> bool {
        self.0.is_empty() || self.0.contains(id)
    }

    pub(super) fn chosen(&self, id: &str) -> bool {
        self.0.contains(id)
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn all(&mut self) {
        self.0.clear();
    }

    pub(super) fn choose(&mut self, id: &str, toggle: bool) {
        if !toggle {
            self.all();
        } else if self.0.remove(id) {
            return;
        }
        self.0.insert(id.to_owned());
    }

    pub(super) fn retain(&mut self, exists: impl Fn(&str) -> bool) {
        self.0.retain(|id| exists(id));
    }

    /// Navigation to a hidden saved project widens the filter; simple
    /// sidebar toggles or changes made by `choose` never do.
    pub(super) fn reveal_route(&mut self, project_id: &str) {
        if !self.contains(project_id) {
            self.all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_uses_exact_ids_and_widens_only_via_a_navigation_decision() {
        let mut scope = ProjectScope::default();
        assert!(scope.contains("a"));
        assert!(scope.contains("b"));
        scope.choose("b", false);
        assert!(!scope.contains("a"));
        assert!(scope.contains("b"));
        assert!(!scope.contains("B"));
        scope.reveal_route("b");
        assert!(!scope.contains("a"));
        scope.reveal_route("a");
        assert!(scope.contains("a"));
        assert!(scope.contains("b"));
    }

    #[test]
    fn multi_toggle_and_stale_snapshot_prune_return_to_all_without_aliasing() {
        let mut scope = ProjectScope::default();
        scope.choose("one", false);
        scope.choose("two", true);
        assert_eq!(scope.len(), 2);
        scope.retain(|id| id == "two");
        assert!(!scope.chosen("one"));
        assert!(scope.chosen("two"));
        scope.choose("two", true);
        assert_eq!(scope.len(), 0);
        assert!(scope.contains("any"));
    }
}
