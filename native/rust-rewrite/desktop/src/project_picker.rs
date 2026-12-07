//! A bounded picker over loaded native catalog metadata, not a global search.

use std::collections::HashMap;

use crate::{
    project_data::Snapshot,
    quick_switch::{Query, Rank, fold_label},
};

pub const MAX_RESULTS: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    Project(String),
    Thread(String),
}

#[cfg(test)]
impl Target {
    fn sort_key(&self) -> (u8, &str) {
        match self {
            Self::Project(id) => (0, id),
            Self::Thread(id) => (1, id),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResultRow {
    pub target: Target,
    pub title: String,
    pub detail: Option<String>,
    pub archived: bool,
    pub current_thread: bool,
}

struct Ranked<'a> {
    kind: u8,
    id: &'a str,
    title: &'a str,
    folded_title: String,
    parent: Option<&'a str>,
    folded_parent: Option<&'a str>,
    archived: bool,
    relevance: (Rank, u8),
}

/// Projects and threads are matched by name, and threads by parent name.
/// Quoted phrases stay in one field. Exact and prefix matches rank first;
/// a title match wins over a parent-name match of the same class.
pub fn results(
    snapshot: &Snapshot,
    query: &str,
    include_archived: bool,
    current_thread: Option<&str>,
) -> Vec<ResultRow> {
    let Some(query) = Query::parse(query) else {
        return Vec::new();
    };
    let projects: HashMap<_, _> = snapshot
        .projects
        .iter()
        .map(|project| {
            (
                project.id.as_str(),
                (project.title.as_str(), fold_label(&project.title)),
            )
        })
        .collect();

    let project_rows = snapshot.projects.iter().filter_map(|project| {
        let (_, folded_title) = projects.get(project.id.as_str())?;
        let rank = query.rank(folded_title)?;
        Some(Ranked {
            kind: 0,
            id: &project.id,
            title: &project.title,
            folded_title: folded_title.clone(),
            parent: None,
            folded_parent: None,
            archived: false,
            relevance: (rank, 0),
        })
    });
    let thread_rows = snapshot.threads.iter().filter_map(|thread| {
        let archived = thread.archived_sequence.is_some();
        if archived && !include_archived {
            return None;
        }
        let (parent, folded_parent) = projects.get(thread.project_id.as_str())?;
        let folded_title = fold_label(&thread.title);
        let relevance = query
            .rank(&folded_title)
            .map(|rank| (rank, 0))
            .into_iter()
            .chain(query.rank(folded_parent).map(|rank| (rank, 1)))
            .min()?;
        Some(Ranked {
            kind: 1,
            id: &thread.id,
            title: &thread.title,
            folded_title,
            parent: Some(parent),
            folded_parent: Some(folded_parent),
            archived,
            relevance,
        })
    });

    let mut rows: Vec<_> = project_rows.chain(thread_rows).collect();
    rows.sort_unstable_by(|a, b| {
        (
            a.relevance,
            a.archived,
            &a.folded_title,
            a.folded_parent,
            a.kind,
            a.id,
        )
            .cmp(&(
                b.relevance,
                b.archived,
                &b.folded_title,
                b.folded_parent,
                b.kind,
                b.id,
            ))
    });
    // The current thread is secondary within its group. Keep every project's
    // slot and preserve the ordering between all the other matching threads.
    if let Some(mut current) =
        current_thread.and_then(|id| rows.iter().position(|row| row.kind == 1 && row.id == id))
    {
        for next in current + 1..rows.len() {
            if rows[next].kind == 1 {
                rows.swap(current, next);
                current = next;
            }
        }
    }

    rows.into_iter()
        .take(MAX_RESULTS)
        .map(|row| ResultRow {
            target: if row.kind == 0 {
                Target::Project(row.id.into())
            } else {
                Target::Thread(row.id.into())
            },
            title: row.title.into(),
            detail: row.parent.map(str::to_owned),
            archived: row.archived,
            current_thread: row.kind == 1 && Some(row.id) == current_thread,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_data::{Project, Thread};

    fn example() -> Snapshot {
        Snapshot {
            sequence: 10,
            projects: vec![
                Project {
                    id: "infra".into(),
                    title: "Infrastructure".into(),
                },
                Project {
                    id: "cafe".into(),
                    title: "Café".into(),
                },
            ],
            threads: [
                ("z", "infra", "Deploy", None),
                ("a", "infra", "Deploy", None),
                ("p", "cafe", "deployment", None),
                ("s", "cafe", "Prod deploy", None),
                ("old", "infra", "Deploy", Some(9)),
                ("orphan", "missing", "Deploy", None),
            ]
            .into_iter()
            .map(|(id, project_id, title, archived_sequence)| Thread {
                id: id.into(),
                project_id: project_id.into(),
                title: title.into(),
                archived_sequence,
            })
            .collect(),
        }
    }

    fn ids(rows: &[ResultRow]) -> Vec<&str> {
        rows.iter().map(|row| row.target.sort_key().1).collect()
    }

    #[test]
    fn orders_title_match_classes_then_stable_ids_and_excludes_archives_by_default() {
        let mut snapshot = example();
        let expected = results(&snapshot, "  DePlOy ", false, None);
        assert_eq!(ids(&expected), ["a", "z", "p", "s"]);
        assert_eq!(expected[0].detail.as_deref(), Some("Infrastructure"));
        assert_eq!(expected[2].detail.as_deref(), Some("Café"));
        snapshot.projects.reverse();
        snapshot.threads.reverse();
        assert_eq!(results(&snapshot, "deploy", false, None), expected);
        let with_archives = results(&snapshot, "deploy", true, None);
        assert_eq!(ids(&with_archives), ["a", "z", "old", "p", "s"]);
        assert!(with_archives[2].archived);
        assert!(results(&snapshot, "unrelated", true, None).is_empty());
    }

    #[test]
    fn matches_project_and_parent_names_and_keeps_titles_distinct_from_ids() {
        let snapshot = example();
        let by_parent = results(&snapshot, "  CAFÉ", false, None);
        assert_eq!(ids(&by_parent), ["cafe", "p", "s"]);
        assert_eq!(by_parent[0].target, Target::Project("cafe".into()));
        assert_eq!(by_parent[0].detail, None);
        assert!(results(&snapshot, "orphan", false, None).is_empty());
    }

    #[test]
    fn current_thread_stays_eligible_but_is_secondary_among_threads() {
        let mut snapshot = example();
        snapshot.projects.push(Project {
            id: "a".into(), // A project ID can equal a thread ID.
            title: "DepLoy later".into(),
        });
        let original = results(&snapshot, "deploy", false, None);
        let ranked = results(&snapshot, "deploy", false, Some("a"));
        assert_eq!(ids(&ranked), ["z", "p", "a", "s", "a"]);
        assert_eq!(ranked[2].target, Target::Project("a".into()));
        assert_eq!(ranked[2], original[2]);
        assert!(!ranked[2].current_thread);
        assert_eq!(ranked[4].target, Target::Thread("a".into()));
        assert!(ranked[4].current_thread);
        assert_eq!(results(&snapshot, "deploy", false, Some("old")), original);
        let archived = results(&snapshot, "deploy", true, Some("old"));
        assert!(
            archived
                .last()
                .is_some_and(|row| row.archived && row.current_thread)
        );
        assert!(results(&snapshot, "unrelated", true, Some("a")).is_empty());
    }

    #[test]
    fn finds_out_of_order_words_but_ranks_an_adjacent_phrase_first() {
        let mut snapshot = example();
        for (id, title) in [
            ("phrase", "Operating prod deploy safely"),
            ("split", "Deploy the production app"),
        ] {
            snapshot.threads.push(Thread {
                id: id.into(),
                project_id: "infra".into(),
                title: title.into(),
                archived_sequence: None,
            });
        }
        assert_eq!(
            ids(&results(&snapshot, "prod deploy", false, None)),
            ["s", "phrase", "split"]
        );
        assert_eq!(
            ids(&results(&snapshot, "deploy prod", false, None)),
            ["split", "phrase", "s"]
        );
        assert_eq!(
            ids(&results(&snapshot, r#""prod deploy""#, false, None)),
            ["s", "phrase"]
        );
        assert!(results(&snapshot, r#""prod   dep""#, false, None).is_empty());
        assert!(results(&snapshot, "café deploy", false, None).is_empty());
        assert!(results(&snapshot, &"x".repeat(257), false, None).is_empty());
    }

    #[test]
    fn blank_query_is_case_insensitive_sorted_and_bounded() {
        let mut snapshot = example();
        for n in (0..30).rev() {
            snapshot.threads.push(Thread {
                id: format!("bounded-{n}"),
                project_id: "infra".into(),
                title: format!("aa {n:02}"),
                archived_sequence: None,
            });
        }
        let empty = results(&snapshot, " ", false, None);
        assert_eq!(empty.len(), MAX_RESULTS);
        assert_eq!(empty.first().unwrap().title, "aa 00");
        assert_eq!(empty.last().unwrap().title, "aa 15");
    }
}
