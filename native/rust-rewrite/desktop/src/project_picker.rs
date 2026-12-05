//! A bounded picker over loaded native catalog metadata, not a global search.

use std::collections::HashMap;

use crate::project_data::Snapshot;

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
}

struct Ranked<'a> {
    kind: u8,
    id: &'a str,
    title: &'a str,
    folded_title: String,
    parent: Option<&'a str>,
    folded_parent: Option<&'a str>,
    archived: bool,
    relevance: (u8, u8),
}

fn match_rank(haystack: &str, needle: &str) -> Option<u8> {
    if needle.is_empty() || haystack == needle {
        Some(0)
    } else if haystack.starts_with(needle) {
        Some(1)
    } else if haystack.contains(needle) {
        Some(2)
    } else {
        None
    }
}

/// Projects and threads are matched by name, and threads by parent name.
/// An exact match takes precedence over prefix or substring matches, and
/// a title match wins over a parent-name match of the same class.
pub fn results(snapshot: &Snapshot, query: &str, include_archived: bool) -> Vec<ResultRow> {
    let query = query.trim().to_lowercase();
    let projects: HashMap<_, _> = snapshot
        .projects
        .iter()
        .map(|project| {
            (
                project.id.as_str(),
                (project.title.as_str(), project.title.to_lowercase()),
            )
        })
        .collect();

    let project_rows = snapshot.projects.iter().filter_map(|project| {
        let (_, folded_title) = projects.get(project.id.as_str())?;
        let rank = match_rank(folded_title, &query)?;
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
        let folded_title = thread.title.to_lowercase();
        let relevance = match_rank(&folded_title, &query)
            .map(|rank| (rank, 0))
            .into_iter()
            .chain(match_rank(folded_parent, &query).map(|rank| (rank, 1)))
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
        let expected = results(&snapshot, "  DePlOy ", false);
        assert_eq!(ids(&expected), ["a", "z", "p", "s"]);
        assert_eq!(expected[0].detail.as_deref(), Some("Infrastructure"));
        assert_eq!(expected[2].detail.as_deref(), Some("Café"));
        snapshot.projects.reverse();
        snapshot.threads.reverse();
        assert_eq!(results(&snapshot, "deploy", false), expected);
        let with_archives = results(&snapshot, "deploy", true);
        assert_eq!(ids(&with_archives), ["a", "z", "old", "p", "s"]);
        assert!(with_archives[2].archived);
        assert!(results(&snapshot, "unrelated", true).is_empty());
    }

    #[test]
    fn matches_project_and_parent_names_and_keeps_titles_distinct_from_ids() {
        let snapshot = example();
        let by_parent = results(&snapshot, "  CAFÉ", false);
        assert_eq!(ids(&by_parent), ["cafe", "p", "s"]);
        assert_eq!(by_parent[0].target, Target::Project("cafe".into()));
        assert_eq!(by_parent[0].detail, None);
        assert!(results(&snapshot, "orphan", false).is_empty());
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
        let empty = results(&snapshot, " ", false);
        assert_eq!(empty.len(), MAX_RESULTS);
        assert_eq!(empty.first().unwrap().title, "aa 00");
        assert_eq!(empty.last().unwrap().title, "aa 15");
    }
}
