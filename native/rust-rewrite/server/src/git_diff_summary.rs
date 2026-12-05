//! Review sidebar projections from already parsed paths, not Git operations.
//! Ports the bounded data transforms in the pinned `diffFileTree.logic.ts`.
//! Labels are display-only and are never interpreted as filesystem paths.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::git_review::DiffFilePaths;

const MAX_PATHS: usize = 8_192;
const MAX_PATH_BYTES: usize = 4_096;
const MAX_LABEL_BYTES: usize = 2 * 1024 * 1024;
const MAX_DIR_BYTES: usize = 4 * 1024 * 1024;
const MAX_DIRS: usize = 32_768;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffKind {
    New,
    Deleted,
    RenamePure,
    RenameChanged,
    Change,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewStatus {
    Added,
    Deleted,
    Renamed,
    Modified,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct ReviewFile<'a> {
    pub path: &'a str,
    pub status: ReviewStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReviewTreeLimit;

/// First occurrence establishes order. Different statuses for the same exact
/// label collapse to "modified", as for a deletion plus a symlink addition.
pub fn review_files(
    files: &[(DiffFilePaths, DiffKind)],
) -> Result<Vec<ReviewFile<'_>>, ReviewTreeLimit> {
    // A local function keeps the returned reference tied to the individual path.
    fn path_of(paths: &DiffFilePaths) -> &str {
        paths
            .new_path
            .as_deref()
            .or(paths.old_path.as_deref())
            .unwrap_or("")
    }
    check_bounds(files.iter().map(|(paths, _)| path_of(paths)))?;
    let mut positions = HashMap::new();
    let mut result = Vec::<ReviewFile>::new();
    for (paths, kind) in files {
        let path = path_of(paths);
        let status = match kind {
            DiffKind::New => ReviewStatus::Added,
            DiffKind::Deleted => ReviewStatus::Deleted,
            DiffKind::RenamePure | DiffKind::RenameChanged => ReviewStatus::Renamed,
            DiffKind::Change => ReviewStatus::Modified,
        };
        let index = *positions.entry(path).or_insert(result.len());
        if let Some(previous) = result.get_mut(index) {
            if previous.status != status {
                previous.status = ReviewStatus::Modified;
            }
        } else {
            result.push(ReviewFile { path, status });
        }
    }
    Ok(result)
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum TreeUpdate<'a> {
    Add {
        path: &'a str,
    },
    Remove {
        path: &'a str,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        recursive: bool,
    },
}

pub fn review_tree_updates<'a>(
    before: &[&'a str],
    after: &[&'a str],
) -> Result<Vec<TreeUpdate<'a>>, ReviewTreeLimit> {
    check_bounds(before.iter().copied())?;
    check_bounds(after.iter().copied())?;
    let (old_dirs, old_dir_index) = directories(before)?;
    let (new_dirs, new_dir_index) = directories(after)?;
    let old_files: HashSet<_> = before.iter().copied().collect();
    let new_files: HashSet<_> = after.iter().copied().collect();
    let mut removed_dirs: Vec<_> = old_dirs
        .into_iter()
        .filter(|p| !new_dir_index.contains(p))
        .collect();
    let mut added_dirs: Vec<_> = new_dirs
        .into_iter()
        .filter(|p| !old_dir_index.contains(p))
        .collect();
    removed_dirs.sort_by_key(|p| std::cmp::Reverse(depth(p)));
    added_dirs.sort_by_key(|p| depth(p));
    let capacity = before.len() + after.len() + removed_dirs.len() + added_dirs.len();
    let mut updates = Vec::with_capacity(capacity);
    updates.extend(
        before
            .iter()
            .copied()
            .filter(|p| !new_files.contains(p))
            .map(|path| TreeUpdate::Remove {
                path,
                recursive: false,
            }),
    );
    updates.extend(removed_dirs.into_iter().map(|path| TreeUpdate::Remove {
        path,
        recursive: true,
    }));
    updates.extend(
        added_dirs
            .into_iter()
            .chain(after.iter().copied().filter(|p| !old_files.contains(p)))
            .map(|path| TreeUpdate::Add { path }),
    );
    Ok(updates)
}

fn check_bounds<'a>(paths: impl ExactSizeIterator<Item = &'a str>) -> Result<(), ReviewTreeLimit> {
    if paths.len() > MAX_PATHS {
        return Err(ReviewTreeLimit);
    }
    let mut remaining = MAX_LABEL_BYTES;
    for path in paths {
        if path.len() > MAX_PATH_BYTES {
            return Err(ReviewTreeLimit);
        }
        remaining = remaining.checked_sub(path.len()).ok_or(ReviewTreeLimit)?;
    }
    Ok(())
}

type DirectoryProjection<'a> = (Vec<&'a str>, HashSet<&'a str>);

fn directories<'a>(paths: &[&'a str]) -> Result<DirectoryProjection<'a>, ReviewTreeLimit> {
    let mut order = Vec::new();
    let mut index = HashSet::new();
    let mut remaining = MAX_DIR_BYTES;
    for path in paths {
        for (offset, _) in path.match_indices('/') {
            let directory = &path[..=offset];
            // Budget even duplicate prefix inspection to bound adversarial work.
            remaining = remaining
                .checked_sub(directory.len())
                .ok_or(ReviewTreeLimit)?;
            if index.insert(directory) {
                if order.len() == MAX_DIRS {
                    return Err(ReviewTreeLimit);
                }
                order.push(directory);
            }
        }
    }
    Ok((order, index))
}

fn depth(path: &str) -> usize {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .count()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn file(old: Option<&str>, new: Option<&str>, kind: DiffKind) -> (DiffFilePaths, DiffKind) {
        (
            DiffFilePaths {
                old_path: old.map(str::to_owned),
                new_path: new.map(str::to_owned),
            },
            kind,
        )
    }

    #[test]
    fn converts_type_changes_and_duplicate_names_without_reordering() {
        let paths = [
            file(None, Some("CLAUDE.md"), DiffKind::Change),
            file(Some("AGENTS.md"), None, DiffKind::Deleted),
            file(None, Some("AGENTS.md"), DiffKind::New),
            file(None, Some("docs/new.md"), DiffKind::New),
            file(None, Some("docs/new.md"), DiffKind::New),
        ];
        assert_eq!(
            serde_json::to_value(review_files(&paths).unwrap()).unwrap(),
            json!([{"path":"CLAUDE.md","status":"modified"},{"path":"AGENTS.md","status":"modified"},{"path":"docs/new.md","status":"added"}])
        );
    }

    #[test]
    fn preserves_rename_destinations_spaces_and_raw_parser_labels() {
        let mut paths = crate::git_review::parse_diff_file_paths(
            "diff --git a/report b/report\ndiff --git \"a/report \" \"b/report \"\n",
        )
        .into_iter()
        .map(|p| (p, DiffKind::Change))
        .collect::<Vec<_>>();
        paths.push(file(
            Some("previous"),
            Some("résumé"),
            DiffKind::RenameChanged,
        ));
        paths.push(file(Some("gone"), None, DiffKind::Deleted));
        assert_eq!(
            serde_json::to_value(review_files(&paths).unwrap()).unwrap(),
            json!([{"path":"report","status":"modified"},{"path":"report ","status":"modified"},{"path":"résumé","status":"renamed"},{"path":"gone","status":"deleted"}])
        );
    }

    #[test]
    fn preserves_equal_depth_discovery_order_for_tree_updates() {
        let before = ["old/deep/a.js", "other/deep/b.js", "same/z.js"];
        let after = ["same/z.js", "dest/deep/c.js", "next/deep/d.js"];
        let updates = review_tree_updates(&before, &after).unwrap();
        assert_eq!(
            serde_json::to_value(updates).unwrap(),
            json!([
                {"type":"remove","path":"old/deep/a.js"},{"type":"remove","path":"other/deep/b.js"},
                {"type":"remove","path":"old/deep/","recursive":true},{"type":"remove","path":"other/deep/","recursive":true},
                {"type":"remove","path":"old/","recursive":true},{"type":"remove","path":"other/","recursive":true},
                {"type":"add","path":"dest/"},{"type":"add","path":"next/"},
                {"type":"add","path":"dest/deep/"},{"type":"add","path":"next/deep/"},
                {"type":"add","path":"dest/deep/c.js"},{"type":"add","path":"next/deep/d.js"}
            ])
        );
    }

    #[test]
    fn bounds_input_paths_and_nested_prefix_work() {
        let long = "x".repeat(MAX_PATH_BYTES + 1);
        assert_eq!(review_tree_updates(&[], &[&long]), Err(ReviewTreeLimit));
        let deep = "/".repeat(MAX_PATH_BYTES);
        assert_eq!(review_tree_updates(&[&deep], &[]), Err(ReviewTreeLimit));
        let repeated = vec!["x"; MAX_PATHS + 1];
        assert_eq!(review_tree_updates(&[], &repeated), Err(ReviewTreeLimit));
    }
}
