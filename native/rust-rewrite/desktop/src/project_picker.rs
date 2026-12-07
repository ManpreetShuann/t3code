//! A bounded picker over loaded native catalog metadata, not a global search.

use std::collections::HashMap;

use crate::{
    project_data::Snapshot,
    quick_switch::{Query, Rank, fold_label},
};

pub const MAX_RESULTS: usize = 16;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Mode {
    #[default]
    Switch,
    NewThreadIn,
}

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

/// The rows and highlight actually presented to the user. A key or stale
/// element callback must not select a different row after a refresh.
pub(crate) struct Presentation {
    mode: Mode,
    query: String,
    include_archived: bool,
    rows: Vec<ResultRow>,
    active: Option<usize>,
}

impl Presentation {
    pub(crate) fn new(
        mode: Mode,
        query: String,
        include_archived: bool,
        rows: Vec<ResultRow>,
        explicit: Option<&Target>,
    ) -> Self {
        let active = active_index(&rows, explicit);
        Self {
            mode,
            query,
            include_archived,
            rows,
            active,
        }
    }

    pub(crate) fn rows(&self) -> &[ResultRow] {
        &self.rows
    }

    pub(crate) fn active(&self) -> Option<usize> {
        self.active
    }

    pub(crate) fn resolve<'a>(
        &self,
        mode: Mode,
        query: &str,
        include_archived: bool,
        current: &'a [ResultRow],
        explicit: Option<&Target>,
        clicked: Option<usize>,
    ) -> Option<&'a ResultRow> {
        if self.mode != mode || self.query != query || self.include_archived != include_archived {
            return None;
        }
        let index = match clicked {
            Some(index) => index,
            None if active_index(current, explicit) == self.active => self.active?,
            None => return None,
        };
        let shown = self.rows.get(index)?;
        let row = current.get(index)?;
        (shown == row).then_some(row)
    }
}

pub(crate) fn active_index(rows: &[ResultRow], explicit: Option<&Target>) -> Option<usize> {
    if let Some(target) = explicit {
        rows.iter().position(|row| &row.target == target)
    } else {
        (!rows.is_empty()).then_some(0)
    }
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

/// Project-only results for the separate create action. Duplicate display
/// titles show their exact catalog ID so the user can distinguish them.
pub(crate) fn new_thread_targets(snapshot: &Snapshot, query: &str) -> Vec<ResultRow> {
    let Some(query) = Query::parse(query) else {
        return Vec::new();
    };
    let titles: Vec<_> = snapshot
        .projects
        .iter()
        .map(|project| (project, fold_label(&project.title)))
        .collect();
    let mut collisions = HashMap::new();
    for (_, title) in &titles {
        *collisions.entry(title.as_str()).or_insert(0_usize) += 1;
    }
    let mut ranked: Vec<_> = titles
        .iter()
        .filter_map(|(project, title)| Some((query.rank(title)?, title, project)))
        .collect();
    ranked.sort_unstable_by(
        |(rank_a, title_a, project_a), (rank_b, title_b, project_b)| {
            (rank_a, title_a, &project_a.id).cmp(&(rank_b, title_b, &project_b.id))
        },
    );
    ranked
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, title, project)| ResultRow {
            target: Target::Project(project.id.clone()),
            title: project.title.clone(),
            detail: (collisions.get(title.as_str()).copied().unwrap_or(0) > 1)
                .then(|| project.id.clone()),
            archived: false,
            current_thread: false,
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
    fn create_targets_are_project_only_and_fenced_to_the_painted_mode_and_id() {
        let mut snapshot = example();
        snapshot.projects.push(Project {
            id: "second".into(),
            title: "Infrastructure".into(),
        });
        let rows = new_thread_targets(&snapshot, "Infrastructure");
        assert_eq!(ids(&rows), ["infra", "second"]);
        assert_eq!(rows[0].detail.as_deref(), Some("infra"));
        assert_eq!(rows[1].detail.as_deref(), Some("second"));
        assert!(new_thread_targets(&snapshot, "Deploy").is_empty());
        let second = Target::Project("second".into());
        let shown = Presentation::new(
            Mode::NewThreadIn,
            "Infrastructure".into(),
            false,
            rows.clone(),
            Some(&second),
        );
        assert_eq!(
            shown
                .resolve(
                    Mode::NewThreadIn,
                    "Infrastructure",
                    false,
                    &rows,
                    Some(&second),
                    None
                )
                .map(|row| &row.target),
            Some(&second)
        );
        assert!(
            shown
                .resolve(
                    Mode::Switch,
                    "Infrastructure",
                    false,
                    &rows,
                    Some(&second),
                    Some(1)
                )
                .is_none()
        );
        snapshot.projects.retain(|project| project.id != "second");
        let shifted = new_thread_targets(&snapshot, "Infrastructure");
        assert!(
            shown
                .resolve(
                    Mode::NewThreadIn,
                    "Infrastructure",
                    false,
                    &shifted,
                    Some(&second),
                    Some(1)
                )
                .is_none()
        );
    }

    #[test]
    fn enter_never_opens_a_replacement_for_the_highlighted_duplicate_title() {
        let mut snapshot = example();
        let before = results(&snapshot, "Deploy", false, None);
        let z = Target::Thread("z".into());
        let p = Target::Thread("p".into());
        let shown = Presentation::new(
            Mode::Switch,
            "Deploy".into(),
            false,
            before.clone(),
            Some(&z),
        );
        assert_eq!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &before, Some(&z), None)
                .map(|r| &r.target),
            Some(&Target::Thread("z".into()))
        );
        // A fast key after an arrow press but before painting cannot activate
        // a different destination than the painted highlight.
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &before, Some(&p), None)
                .is_none()
        );
        snapshot.threads.retain(|row| row.id != "a");
        let shifted = results(&snapshot, "Deploy", false, None);
        assert_eq!(ids(&shifted), ["z", "p", "s"]);
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &shifted, Some(&z), None)
                .is_none()
        );
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &shifted, Some(&z), Some(1))
                .is_none()
        );
        let shifted_frame = Presentation::new(
            Mode::Switch,
            "Deploy".into(),
            false,
            shifted.clone(),
            Some(&z),
        );
        assert_eq!(shifted_frame.active(), Some(0));
        assert_eq!(
            shifted_frame
                .resolve(Mode::Switch, "Deploy", false, &shifted, Some(&z), None)
                .map(|r| &r.target),
            Some(&z),
        );

        snapshot.threads.retain(|row| row.id != "z");
        let removed = results(&snapshot, "Deploy", false, None);
        let removed_frame = Presentation::new(
            Mode::Switch,
            "Deploy".into(),
            false,
            removed.clone(),
            Some(&z),
        );
        assert_eq!(removed_frame.active(), None);
        assert!(
            removed_frame
                .resolve(Mode::Switch, "Deploy", false, &removed, Some(&z), None)
                .is_none()
        );
        // Moving explicitly again can choose a remaining result.
        let p_frame = Presentation::new(
            Mode::Switch,
            "Deploy".into(),
            false,
            removed.clone(),
            Some(&p),
        );
        assert_eq!(
            p_frame
                .resolve(Mode::Switch, "Deploy", false, &removed, Some(&p), None)
                .map(|r| &r.target),
            Some(&p),
        );
    }

    #[test]
    fn choice_requires_painted_query_and_filter_even_if_ids_match() {
        let snapshot = example();
        let rows = results(&snapshot, "Deploy", false, None);
        let shown = Presentation::new(Mode::Switch, "Deploy".into(), false, rows.clone(), None);
        assert!(
            shown
                .resolve(Mode::Switch, "deploy", false, &rows, None, None)
                .is_none()
        );
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", true, &rows, None, Some(0))
                .is_none()
        );
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &[], None, None)
                .is_none()
        );
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &rows, None, Some(99))
                .is_none()
        );
        assert_eq!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &rows, None, Some(1))
                .map(|r| &r.target),
            Some(&Target::Thread("z".into()))
        );
        let mut refreshed = rows;
        refreshed[0].archived = true;
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &refreshed, None, None)
                .is_none()
        );
        // An unrelated row changing does not invalidate a matching row.
        assert!(
            shown
                .resolve(Mode::Switch, "Deploy", false, &refreshed, None, Some(1))
                .is_some()
        );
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
