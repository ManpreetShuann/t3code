//! The project choice for a new thread, after `buildSidebarProjectPickerEntries` and
//! `filterSidebarProjectScopeItems`: projects by recent activity, filtered with the palette's
//! ranking on the title and the workspace path.

use super::palette_search::{fold_search_query, project_search_path_term, rank_search_groups, score_search_terms};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) path: String,
}

impl Entry {
    pub(crate) fn new(id: &str, title: &str, workspace_root: &str) -> Self {
        Self {
            id: id.to_owned(),
            title: title.to_owned(),
            path: project_search_path_term(workspace_root),
        }
    }
}

/// With no query, every project in the order given; with one, the matches best first.
pub(crate) fn filter(entries: &[Entry], query: &str) -> Vec<Entry> {
    let query = fold_search_query(query);
    if query.is_empty() {
        return entries.to_vec();
    }
    rank_search_groups(&[((), entries.to_vec())], |entry, typos, _| {
        let terms: Vec<String> = [&entry.title, &entry.path]
            .into_iter()
            .filter(|term| !term.is_empty())
            .cloned()
            .collect();
        score_search_terms(&query, &terms, typos)
    })
    .into_iter()
    .flat_map(|(_, items)| items.into_iter().map(|ranked| ranked.item))
    .collect()
}

/// What the picker button shows: the chosen project, or the first when none is chosen yet.
pub(crate) fn current<'a>(entries: &'a [Entry], chosen: Option<&str>) -> Option<&'a Entry> {
    chosen
        .and_then(|id| entries.iter().find(|entry| entry.id == id))
        .or_else(|| entries.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<Entry> {
        vec![
            Entry::new("a", "Alpha", "/home/me/work/alpha-app"),
            Entry::new("b", "Beta", "/home/me/code/parser"),
            Entry::new("c", "Gamma", "C:\\Users\\me\\proj\\beta-tools"),
        ]
    }

    #[test]
    fn paths_lose_the_home_prefix() {
        assert_eq!(entries()[0].path, "work/alpha-app");
        assert_eq!(entries()[2].path, "proj/beta-tools");
    }

    #[test]
    fn an_empty_query_keeps_the_order_and_a_query_ranks() {
        assert_eq!(filter(&entries(), "").len(), 3);
        let found: Vec<_> = filter(&entries(), "beta").into_iter().map(|e| e.id).collect();
        assert_eq!(found, ["b", "c"]);
        let by_path: Vec<_> = filter(&entries(), "parser").into_iter().map(|e| e.id).collect();
        assert_eq!(by_path, ["b"]);
        assert!(filter(&entries(), "zzzz").is_empty());
    }

    #[test]
    fn the_button_shows_the_chosen_or_the_first_project() {
        let all = entries();
        assert_eq!(current(&all, Some("c")).unwrap().id, "c");
        assert_eq!(current(&all, Some("gone")).unwrap().id, "a");
        assert_eq!(current(&all, None).unwrap().id, "a");
        assert!(current(&[], None).is_none());
    }
}
