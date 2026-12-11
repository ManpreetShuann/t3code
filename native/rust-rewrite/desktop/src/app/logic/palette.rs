//! The command palette's items, groups and filtering, after
//! `CommandPalette.logic.ts`: `buildRootGroups`, `buildThreadActionItems`,
//! `buildCommandPaletteRows`, `enumerateCommandPaletteItems` and the
//! group-level part of `filterCommandPaletteGroups` (the `>` actions filter,
//! recents hidden while searching, thread limit, secondary rows last, groups
//! ordered by their best match).
//!
//! Ranking uses the shared `searchRanking` scorer on the title and the search
//! terms. The original ranks through `paletteSearch.ts` (word-start folding,
//! typo tolerance, message-content hits); that engine is not ported, so
//! results can order differently for fuzzy queries.

use super::{
    keybindings::THREAD_JUMP_COMMANDS,
    search_ranking::{QueryMatch, normalize_search_query, score_query_match},
};

pub(crate) const RECENT_THREAD_LIMIT: usize = 12;
/// `paletteSearch.ts` `PALETTE_THREAD_LIMIT`.
pub(crate) const PALETTE_THREAD_LIMIT: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    NewThread { project_id: String },
    OpenThread { thread_id: String },
    OpenSettings { screen_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) value: String,
    pub(crate) title: String,
    pub(crate) description: Option<String>,
    pub(crate) search_terms: Vec<String>,
    pub(crate) action: Action,
    /// Listed last in its group: picking the thread already open does nothing.
    pub(crate) secondary: bool,
    pub(crate) shortcut_command: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub(crate) value: String,
    pub(crate) label: String,
    pub(crate) items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub(crate) struct ThreadInfo {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) project_title: Option<String>,
    pub(crate) branch: Option<String>,
    pub(crate) is_current: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ProjectInfo {
    pub(crate) id: String,
    pub(crate) title: String,
}

/// `buildThreadActionItems`.
pub(crate) fn thread_items(threads: &[ThreadInfo]) -> Vec<Item> {
    threads
        .iter()
        .map(|thread| {
            let mut parts: Vec<String> = Vec::new();
            if let Some(project) = thread.project_title.as_ref().filter(|title| !title.is_empty()) {
                parts.push(project.clone());
            }
            if let Some(branch) = thread.branch.as_ref().filter(|branch| !branch.is_empty()) {
                parts.push(format!("#{branch}"));
            }
            if thread.is_current {
                parts.push("Current thread".to_owned());
            }
            Item {
                value: format!("thread:{}", thread.id),
                title: thread.title.clone(),
                description: (!parts.is_empty()).then(|| parts.join(" · ")),
                search_terms: vec![thread.title.clone()],
                action: Action::OpenThread {
                    thread_id: thread.id.clone(),
                },
                secondary: thread.is_current,
                shortcut_command: None,
            }
        })
        .collect()
}

/// `enumerateCommandPaletteItems`: the first nine rows show their jump shortcut.
pub(crate) fn with_jump_shortcuts(items: Vec<Item>) -> Vec<Item> {
    items
        .into_iter()
        .enumerate()
        .map(|(index, mut item)| {
            item.shortcut_command = THREAD_JUMP_COMMANDS.get(index).copied();
            item
        })
        .collect()
}

pub(crate) fn project_items(projects: &[ProjectInfo]) -> Vec<Item> {
    projects
        .iter()
        .map(|project| Item {
            value: format!("project:{}", project.id),
            title: format!("New thread in {}", project.title),
            description: None,
            search_terms: vec![
                "new thread".to_owned(),
                "project".to_owned(),
                project.title.clone(),
            ],
            action: Action::NewThread {
                project_id: project.id.clone(),
            },
            secondary: false,
            shortcut_command: None,
        })
        .collect()
}

pub(crate) fn settings_items(pages: &[(&str, &str)]) -> Vec<Item> {
    pages
        .iter()
        .map(|(title, screen_id)| Item {
            value: format!("settings:{screen_id}"),
            title: (*title).to_owned(),
            description: None,
            search_terms: vec![(*title).to_owned(), "settings".to_owned()],
            action: Action::OpenSettings {
                screen_id: (*screen_id).to_owned(),
            },
            secondary: false,
            shortcut_command: None,
        })
        .collect()
}

/// The rows of the "Actions" group: a new thread in the active project first
/// (`action:new-thread`), then one per other project.
pub(crate) fn action_items(projects: &[ProjectInfo], active: Option<&str>) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(project) = active.and_then(|id| projects.iter().find(|p| p.id == id)) {
        items.push(Item {
            value: "action:new-thread".to_owned(),
            title: format!("New thread in {}", project.title),
            description: None,
            search_terms: ["new thread", "chat", "create", "draft"]
                .map(str::to_owned)
                .to_vec(),
            action: Action::NewThread {
                project_id: project.id.clone(),
            },
            secondary: false,
            shortcut_command: Some("chat.newLocal"),
        });
    }
    items
}

/// `buildRootGroups`.
pub(crate) fn root_groups(actions: Vec<Item>, recent: Vec<Item>) -> Vec<Group> {
    let mut groups = Vec::new();
    if !actions.is_empty() {
        groups.push(Group {
            value: "actions".to_owned(),
            label: "Actions".to_owned(),
            items: actions,
        });
    }
    if !recent.is_empty() {
        groups.push(Group {
            value: "recent-threads".to_owned(),
            label: "Recent Threads".to_owned(),
            items: recent,
        });
    }
    groups
}

fn score_item(item: &Item, query: &str) -> Option<i64> {
    std::iter::once(item.title.as_str())
        .chain(item.search_terms.iter().map(String::as_str))
        .filter_map(|text| {
            let value = normalize_search_query(text, None);
            score_query_match(
                &value,
                query,
                QueryMatch {
                    exact_base: 0,
                    prefix_base: Some(2),
                    boundary_base: Some(4),
                    includes_base: Some(6),
                    fuzzy_base: Some(100),
                    boundary_markers: Some(&[" ", "-", "_", "/"]),
                    ignore_position: false,
                },
            )
        })
        .min()
}

pub(crate) struct SearchInput<'a> {
    pub(crate) root: &'a [Group],
    pub(crate) projects: &'a [Item],
    pub(crate) threads: &'a [Item],
    pub(crate) settings: &'a [Item],
}

/// `filterCommandPaletteGroups` for the root menu.
pub(crate) fn filter_groups(input: &SearchInput<'_>, query: &str) -> Vec<Group> {
    let actions_only = query.starts_with('>');
    let search = if actions_only { &query[1..] } else { query };
    let normalized = normalize_search_query(search, None);
    if normalized.is_empty() {
        return if actions_only {
            input
                .root
                .iter()
                .filter(|group| group.value == "actions")
                .cloned()
                .collect()
        } else {
            input.root.to_vec()
        };
    }
    let mut searchable: Vec<(Group, usize)> = input
        .root
        .iter()
        .filter(|group| {
            if actions_only {
                group.value == "actions"
            } else {
                group.value != "recent-threads"
            }
        })
        .cloned()
        .map(|group| (group, usize::MAX))
        .collect();
    if !actions_only {
        for (value, label, items) in [
            ("threads-search", "Threads", input.threads),
            ("projects-search", "Projects", input.projects),
            ("settings-search", "Settings", input.settings),
        ] {
            if !items.is_empty() {
                searchable.push((
                    Group {
                        value: value.to_owned(),
                        label: label.to_owned(),
                        items: items.to_vec(),
                    },
                    usize::MAX,
                ));
            }
        }
    }
    let mut ranked: Vec<(i64, usize, Group)> = Vec::new();
    for (order, (group, _)) in searchable.into_iter().enumerate() {
        let mut scored: Vec<(i64, usize, Item)> = group
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                score_item(item, &normalized).map(|score| (score, index, item.clone()))
            })
            .collect();
        if scored.is_empty() {
            continue;
        }
        scored.sort_by_key(|(score, index, item)| (item.secondary, *score, *index));
        let best = scored.iter().map(|(score, _, _)| *score).min().unwrap_or(0);
        let limit = if group.value == "threads-search" {
            PALETTE_THREAD_LIMIT
        } else {
            usize::MAX
        };
        ranked.push((
            best,
            order,
            Group {
                items: scored.into_iter().take(limit).map(|(_, _, item)| item).collect(),
                ..group
            },
        ));
    }
    ranked.sort_by_key(|(best, order, _)| (*best, *order));
    ranked.into_iter().map(|(_, _, group)| group).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Label { key: String, label: String, first: bool },
    Item { key: String, item: Item, item_index: usize },
}

/// `buildCommandPaletteRows`: a label per group and a row per item, numbering the items for the highlight.
pub(crate) fn rows(groups: &[Group]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut next = 0;
    for group in groups {
        if !group.label.is_empty() {
            let first = rows.is_empty();
            rows.push(Row::Label {
                key: format!("group:{}", group.value),
                label: group.label.clone(),
                first,
            });
        }
        for item in &group.items {
            rows.push(Row::Item {
                key: format!("{}:{}", group.value, item.value),
                item: item.clone(),
                item_index: next,
            });
            next += 1;
        }
    }
    rows
}

pub(crate) fn item_count(groups: &[Group]) -> usize {
    groups.iter().map(|group| group.items.len()).sum()
}

pub(crate) fn item_at(groups: &[Group], index: usize) -> Option<&Item> {
    groups.iter().flat_map(|group| &group.items).nth(index)
}

/// Arrow-key movement, wrapping at both ends.
pub(crate) fn step(current: usize, count: usize, forward: bool) -> usize {
    if count == 0 {
        return 0;
    }
    if forward {
        (current + 1) % count
    } else {
        (current + count - 1) % count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, title: &str, project: &str, current: bool) -> ThreadInfo {
        ThreadInfo {
            id: id.into(),
            title: title.into(),
            project_title: Some(project.into()),
            branch: Some("main".into()),
            is_current: current,
        }
    }

    fn fixture() -> (Vec<Group>, Vec<Item>, Vec<Item>, Vec<Item>) {
        let projects = vec![
            ProjectInfo { id: "p1".into(), title: "t3code".into() },
            ProjectInfo { id: "p2".into(), title: "docs".into() },
        ];
        let threads = thread_items(&[
            thread("a", "Fix the build", "t3code", false),
            thread("b", "Write release notes", "docs", true),
            thread("c", "Build a parser", "t3code", false),
        ]);
        let root = root_groups(
            action_items(&projects, Some("p1")),
            with_jump_shortcuts(threads.clone()),
        );
        let settings = settings_items(&[("Appearance", "settings-appearance")]);
        (root, project_items(&projects), threads, settings)
    }

    #[test]
    fn thread_rows_describe_project_branch_and_the_open_thread() {
        let items = thread_items(&[thread("b", "Notes", "docs", true)]);
        assert_eq!(items[0].description.as_deref(), Some("docs · #main · Current thread"));
        assert!(items[0].secondary);
        assert_eq!(items[0].value, "thread:b");
    }

    #[test]
    fn the_first_rows_carry_the_thread_jump_shortcuts() {
        let (root, ..) = fixture();
        let recent = &root[1];
        assert_eq!(recent.label, "Recent Threads");
        assert_eq!(recent.items[0].shortcut_command, Some("thread.jump.1"));
        assert_eq!(recent.items[2].shortcut_command, Some("thread.jump.3"));
    }

    #[test]
    fn an_empty_query_lists_the_root_and_the_actions_prefix_narrows_it() {
        let (root, projects, threads, settings) = fixture();
        let input = SearchInput { root: &root, projects: &projects, threads: &threads, settings: &settings };
        assert_eq!(filter_groups(&input, "").len(), 2);
        let actions = filter_groups(&input, ">");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].value, "actions");
        assert_eq!(filter_groups(&input, "> new")[0].value, "actions");
    }

    #[test]
    fn searching_hides_recents_and_ranks_threads_with_the_open_one_last() {
        let (root, projects, threads, settings) = fixture();
        let input = SearchInput { root: &root, projects: &projects, threads: &threads, settings: &settings };
        let groups = filter_groups(&input, "build");
        assert!(groups.iter().all(|group| group.value != "recent-threads"));
        let found = groups.iter().find(|group| group.value == "threads-search").unwrap();
        let titles: Vec<&str> = found.items.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(titles, ["Build a parser", "Fix the build"]);

        let notes = filter_groups(&input, "notes");
        assert_eq!(notes[0].items[0].value, "thread:b");
    }

    #[test]
    fn commands_come_before_threads_on_equal_matches() {
        let (root, projects, threads, settings) = fixture();
        let input = SearchInput { root: &root, projects: &projects, threads: &threads, settings: &settings };
        let groups = filter_groups(&input, "new thread");
        assert_eq!(groups[0].value, "actions");
        assert!(groups.iter().any(|group| group.value == "projects-search"));
        assert!(filter_groups(&input, "zzzzqq").is_empty());
        let settings_hit = filter_groups(&input, "appear");
        assert_eq!(settings_hit[0].value, "settings-search");
    }

    #[test]
    fn rows_number_only_the_items_and_mark_the_first_label() {
        let (root, ..) = fixture();
        let rows = rows(&root);
        assert!(matches!(&rows[0], Row::Label { first: true, .. }));
        let indexes: Vec<usize> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Item { item_index, .. } => Some(*item_index),
                Row::Label { .. } => None,
            })
            .collect();
        assert_eq!(indexes, [0, 1, 2, 3]);
        assert_eq!(item_count(&root), 4);
        assert_eq!(item_at(&root, 3).unwrap().value, "thread:c");
    }

    #[test]
    fn arrow_keys_wrap() {
        assert_eq!(step(0, 3, false), 2);
        assert_eq!(step(2, 3, true), 0);
        assert_eq!(step(0, 0, true), 0);
    }
}
