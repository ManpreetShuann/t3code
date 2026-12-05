//! Pure listing slice of the pinned GitVcsDriverCore `listRefs`.
//! The caller supplies already-resolved refs/checkout facts, so this module
//! never refreshes a repository, opens a worktree, or starts any subprocess.

use serde::Serialize;
use std::{collections::HashSet, error::Error, fmt};

pub const DEFAULT_PAGE_SIZE: usize = 100;
pub const MAX_PAGE_SIZE: usize = 200;
pub const MAX_SNAPSHOT_REFS: usize = 65_536;
pub const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsRef<'a> {
    pub name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_remote: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_ref: Option<&'a str>,
    pub current: bool,
    pub is_default: bool,
    pub worktree_path: Option<&'a str>,
}

/// None as input to `list_refs_page` represents a proven non-repository.
/// To include a branch missed by a cache, the caller must first confirm it
/// exists and prepend it to local_refs, as the original does.
pub struct RefSnapshot<'a> {
    pub local_refs: &'a [VcsRef<'a>],
    pub remote_refs: &'a [VcsRef<'a>],
    pub current_ref: Option<&'a str>,
    pub worktree_root: Option<&'a str>,
    pub is_at_repository_root: Option<bool>,
    pub has_primary_remote: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RefKind {
    #[default]
    All,
    Local,
    Remote,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ListRefsQuery<'a> {
    pub query: Option<&'a str>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
    pub include_matching_remote_refs: bool,
    pub ref_kind: RefKind,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsListRefsResult<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_at_repository_root: Option<bool>,
    pub refs: Vec<VcsRef<'a>>,
    pub is_repo: bool,
    pub has_primary_remote: bool,
    pub next_cursor: Option<usize>,
    pub total_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListRefsError {
    InvalidQuery,
    InvalidSnapshot,
    SnapshotLimit,
}
impl fmt::Display for ListRefsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidQuery => "Invalid Git ref query or page bound.",
            Self::InvalidSnapshot => "Invalid Git ref snapshot metadata.",
            Self::SnapshotLimit => "Git ref snapshot exceeded the listing limits.",
        })
    }
}
impl Error for ListRefsError {}

fn trim_ref(text: &str) -> &str {
    text.trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c))
}

fn parse_query(input: ListRefsQuery<'_>) -> Result<(String, usize, usize), ListRefsError> {
    let limit = input.limit.unwrap_or(DEFAULT_PAGE_SIZE);
    let cursor = input.cursor.unwrap_or(0);
    if !(1..=MAX_PAGE_SIZE).contains(&limit) || cursor as u64 >= (1u64 << 53) {
        return Err(ListRefsError::InvalidQuery);
    }
    let query = match input.query {
        None => String::new(),
        Some(query) => {
            let text = trim_ref(query);
            if query.len() > 16_384
                || text.is_empty()
                || text.contains('\0')
                || text.encode_utf16().count() > 4_096
            {
                return Err(ListRefsError::InvalidQuery);
            }
            text.to_lowercase()
        }
    };
    Ok((query, cursor, limit))
}

fn validate_snapshot(input: &RefSnapshot<'_>) -> Result<(), ListRefsError> {
    if input
        .local_refs
        .len()
        .saturating_add(input.remote_refs.len())
        > MAX_SNAPSHOT_REFS
    {
        return Err(ListRefsError::SnapshotLimit);
    }
    let mut total = 0usize;
    let mut validate = |text: &str, is_path: bool| {
        total = total
            .checked_add(text.len())
            .ok_or(ListRefsError::SnapshotLimit)?;
        if total > MAX_SNAPSHOT_BYTES {
            return Err(ListRefsError::SnapshotLimit);
        }
        if text.is_empty()
            || text.contains('\0')
            || if is_path {
                text.trim().is_empty()
            } else {
                text != trim_ref(text)
            }
        {
            return Err(ListRefsError::InvalidSnapshot);
        }
        Ok(())
    };
    if let Some(name) = input.current_ref {
        validate(name, false)?;
    }
    if let Some(root) = input.worktree_root {
        validate(root, true)?;
    }
    for (is_remote, rows) in [(false, input.local_refs), (true, input.remote_refs)] {
        for row in rows {
            if row.is_remote.unwrap_or(false) != is_remote {
                return Err(ListRefsError::InvalidSnapshot);
            }
            validate(row.name, false)?;
            for name in row.remote_name.into_iter().chain(row.upstream_ref) {
                validate(name, false)?;
            }
            if let Some(path) = row.worktree_path {
                validate(path, true)?;
            }
        }
    }
    Ok(())
}

/// Checkout precedence and origin pruning follow
/// `dedupeRemoteBranchesWithLocalMatches` in the pinned shared Git module.
fn visible_remote(row: VcsRef<'_>, input: ListRefsQuery<'_>, local_names: &HashSet<&str>) -> bool {
    if input.include_matching_remote_refs {
        return true;
    }
    if input.ref_kind != RefKind::Remote && local_names.contains(row.name) {
        return false;
    }
    if row.remote_name == Some("origin") {
        let local_name = row.name.split_once('/').map_or(row.name, |(prefix, rest)| {
            if prefix.is_empty() || rest.is_empty() {
                row.name
            } else {
                rest
            }
        });
        if local_names.contains(local_name) {
            return false;
        }
    }
    true
}

pub fn list_refs_page<'a>(
    snapshot: Option<RefSnapshot<'a>>,
    input: ListRefsQuery<'_>,
) -> Result<VcsListRefsResult<'a>, ListRefsError> {
    let (query, cursor, limit) = parse_query(input)?;
    let Some(snapshot) = snapshot else {
        return Ok(VcsListRefsResult {
            is_at_repository_root: None,
            refs: Vec::new(),
            is_repo: false,
            has_primary_remote: false,
            next_cursor: None,
            total_count: 0,
        });
    };
    validate_snapshot(&snapshot)?;
    let locals = snapshot.local_refs.iter().copied().map(|mut row| {
        row.current = Some(row.name) == snapshot.current_ref;
        if let Some(root) = snapshot.worktree_root {
            if row.current {
                row.worktree_path = Some(root);
            } else if row.worktree_path == Some(root) {
                row.worktree_path = None;
            }
        }
        row
    });
    let names: HashSet<_> = snapshot.local_refs.iter().map(|row| row.name).collect();
    let remotes = snapshot
        .remote_refs
        .iter()
        .copied()
        .filter(|row| visible_remote(*row, input, &names));
    let mut eligible: Vec<_> = locals
        .chain(remotes)
        .filter(|row| match input.ref_kind {
            RefKind::All => true,
            RefKind::Local => !row.is_remote.unwrap_or(false),
            RefKind::Remote => row.is_remote.unwrap_or(false),
        })
        .filter(|row| query.is_empty() || row.name.to_lowercase().contains(&query))
        .collect();
    // Stable within priorities: the original snapshot already sorts the
    // lower-priority rows by Git's committer order.
    eligible.sort_by_key(|row| {
        if row.current {
            0
        } else if row.is_default {
            1
        } else {
            2
        }
    });
    let total_count = eligible.len();
    let refs: Vec<_> = eligible.into_iter().skip(cursor).take(limit).collect();
    let next = cursor.saturating_add(refs.len());
    Ok(VcsListRefsResult {
        is_at_repository_root: snapshot.is_at_repository_root,
        refs,
        is_repo: true,
        has_primary_remote: snapshot.has_primary_remote,
        next_cursor: (next < total_count).then_some(next),
        total_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(name: &str) -> VcsRef<'_> {
        VcsRef {
            name,
            is_remote: Some(false),
            remote_name: None,
            upstream_ref: None,
            current: false,
            is_default: false,
            worktree_path: None,
        }
    }

    fn remote<'a>(name: &'a str, remote_name: &'a str) -> VcsRef<'a> {
        VcsRef {
            is_remote: Some(true),
            remote_name: Some(remote_name),
            ..local(name)
        }
    }

    fn snapshot<'a>(locals: &'a [VcsRef<'a>], remotes: &'a [VcsRef<'a>]) -> RefSnapshot<'a> {
        RefSnapshot {
            local_refs: locals,
            remote_refs: remotes,
            current_ref: Some("feature/current"),
            worktree_root: Some("/fixture/current"),
            is_at_repository_root: Some(false),
            has_primary_remote: true,
        }
    }

    #[test]
    fn prioritizes_current_default_and_corrects_cached_checkout_path() {
        let locals = [
            VcsRef {
                current: true,
                worktree_path: Some("/fixture/current"),
                ..local("stale")
            },
            VcsRef {
                is_default: true,
                ..local("main")
            },
            VcsRef {
                upstream_ref: Some("refs/remotes/team/upstream/feature/current"),
                worktree_path: Some("/fixture/old"),
                ..local("feature/current")
            },
            VcsRef {
                worktree_path: Some("/fixture/other"),
                ..local("other")
            },
        ];
        let remotes = [
            remote("origin/main", "origin"),
            remote("team/upstream/feature/current", "team/upstream"),
        ];
        let first = list_refs_page(
            Some(snapshot(&locals, &remotes)),
            ListRefsQuery {
                limit: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/git-list-refs.json")).unwrap();
        assert_eq!(serde_json::to_value(first).unwrap(), golden);
        let next = list_refs_page(
            Some(snapshot(&locals, &remotes)),
            ListRefsQuery {
                cursor: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            next.refs.iter().map(|r| r.name).collect::<Vec<_>>(),
            ["stale", "other", "team/upstream/feature/current",]
        );
        assert!(!next.refs[0].current);
        assert_eq!(next.refs[0].worktree_path, None);
        assert_eq!(next.refs[1].worktree_path, Some("/fixture/other"));
        assert_eq!(next.next_cursor, None);
    }

    #[test]
    fn resolves_same_spelling_collision_before_search_and_paging() {
        let locals = [local("origin/topic"), local("main")];
        let remotes = [
            VcsRef {
                is_default: true,
                ..remote("origin/topic", "origin")
            },
            remote("origin/main", "origin"),
        ];
        let get = |ref_kind, include_matching_remote_refs| {
            list_refs_page(
                Some(snapshot(&locals, &remotes)),
                ListRefsQuery {
                    query: Some("  ORIGIN/ToPiC  "),
                    limit: Some(1),
                    ref_kind,
                    include_matching_remote_refs,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let mixed = get(RefKind::All, false);
        assert_eq!(
            (
                mixed.total_count,
                mixed.next_cursor,
                mixed.refs[0].is_remote
            ),
            (1, None, Some(false))
        );
        let remote_only = get(RefKind::Remote, false);
        assert_eq!(
            (
                remote_only.total_count,
                remote_only.next_cursor,
                remote_only.refs[0].is_remote
            ),
            (1, None, Some(true))
        );
        let all = get(RefKind::All, true);
        assert_eq!(
            (all.total_count, all.next_cursor, all.refs[0].is_remote),
            (2, Some(1), Some(true))
        );
        assert_eq!(get(RefKind::Local, true).refs[0].is_remote, Some(false));
    }

    #[test]
    fn filters_origin_matches_not_other_remotes_and_keeps_legacy_optional_fields() {
        let locals = [VcsRef {
            is_remote: None,
            ..local("École")
        }];
        let remotes = [
            remote("origin/École", "origin"),
            remote("team/upstream/École", "team/upstream"),
        ];
        let rows = list_refs_page(
            Some(snapshot(&locals, &remotes)),
            ListRefsQuery {
                query: Some("ÉCOLE"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            rows.refs.iter().map(|r| r.name).collect::<Vec<_>>(),
            ["École", "team/upstream/École"]
        );
        let serialized = serde_json::to_value(rows).unwrap();
        assert!(serialized["refs"][0].get("isRemote").is_none());
        assert!(serialized["refs"][0].get("upstreamRef").is_none());
    }

    #[test]
    fn caps_inputs_and_handles_missing_or_exhausted_snapshot() {
        assert!(
            !list_refs_page(None, ListRefsQuery::default())
                .unwrap()
                .is_repo
        );
        let locals = [local("main"); DEFAULT_PAGE_SIZE + 1];
        let first = list_refs_page(Some(snapshot(&locals, &[])), ListRefsQuery::default()).unwrap();
        assert_eq!(first.refs.len(), DEFAULT_PAGE_SIZE);
        assert_eq!(first.next_cursor, Some(DEFAULT_PAGE_SIZE));
        let past = list_refs_page(
            Some(snapshot(&locals, &[])),
            ListRefsQuery {
                cursor: Some(DEFAULT_PAGE_SIZE + 5),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(past.refs.is_empty());
        assert_eq!(past.total_count, DEFAULT_PAGE_SIZE + 1);
        assert_eq!(past.next_cursor, None);
        for input in [
            ListRefsQuery {
                limit: Some(0),
                ..Default::default()
            },
            ListRefsQuery {
                limit: Some(MAX_PAGE_SIZE + 1),
                ..Default::default()
            },
            ListRefsQuery {
                query: Some(" \t "),
                ..Default::default()
            },
        ] {
            assert_eq!(
                list_refs_page(None, input),
                Err(ListRefsError::InvalidQuery)
            );
        }
        let oversized = vec![local("x"); MAX_SNAPSHOT_REFS + 1];
        assert_eq!(
            list_refs_page(Some(snapshot(&oversized, &[])), ListRefsQuery::default()),
            Err(ListRefsError::SnapshotLimit)
        );
        assert_eq!(
            list_refs_page(
                Some(snapshot(&[], &[local("wrong-kind")])),
                ListRefsQuery::default()
            ),
            Err(ListRefsError::InvalidSnapshot)
        );
    }
}
