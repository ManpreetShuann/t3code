//! Bounded, inert file-tree projection from supplied ProjectEntry metadata.
//! Mirrors the original mobile tree's shape, expansion and search visibility;
//! it does not discover, resolve, or authorize access to any real files.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
};

use serde::{Deserialize, Serialize};

const MAX_ENTRIES: usize = 4_096;
const MAX_NODES: usize = 8_192;
const MAX_PATH_BYTES: usize = 1_024;
const MAX_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Directory,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Deserialize)]
pub struct ProjectEntry<'a> {
    pub path: &'a str,
    pub kind: EntryKind,
    #[serde(default)]
    pub ignored: bool,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct FileTreeNode {
    pub path: String,
    pub name: String,
    pub kind: EntryKind,
    #[serde(skip_serializing_if = "is_false")]
    pub ignored: bool,
    children: Vec<FileTreeNode>,
}

impl FileTreeNode {
    pub fn children(&self) -> &[Self] {
        &self.children
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ProjectionError {
    CapacityExceeded,
    InvalidPath,
    ConflictingKind,
}

type Branches = BTreeMap<String, Branch>;

struct Branch {
    ordinal: usize,
    path: String,
    kind: EntryKind,
    ignored: bool,
    children: Branches,
}

fn validate_path(path: &str) -> Result<(), ProjectionError> {
    if path.len() > MAX_PATH_BYTES || path.split('/').count() > MAX_DEPTH {
        return Err(ProjectionError::CapacityExceeded);
    }
    // Require already-relative slash paths with no dot/empty segments. As in
    // the original server's listing, never surface an exact .git segment.
    if path.contains('\\')
        || path.chars().any(char::is_control)
        || path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | ".." | ".git"))
    {
        return Err(ProjectionError::InvalidPath);
    }
    Ok(())
}

pub fn build_file_tree(entries: &[ProjectEntry<'_>]) -> Result<Vec<FileTreeNode>, ProjectionError> {
    if entries.len() > MAX_ENTRIES {
        return Err(ProjectionError::CapacityExceeded);
    }
    let mut root = Branches::new();
    let mut count = 0;
    for entry in entries {
        validate_path(entry.path)?;
        let mut branches = &mut root;
        let mut offset = 0;
        for name in entry.path.split('/') {
            offset += name.len();
            let leaf = offset == entry.path.len();
            let kind = if leaf {
                entry.kind
            } else {
                EntryKind::Directory
            };
            let branch = match branches.entry(name.to_owned()) {
                std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
                std::collections::btree_map::Entry::Vacant(slot) => {
                    if count == MAX_NODES {
                        return Err(ProjectionError::CapacityExceeded);
                    }
                    count += 1;
                    slot.insert(Branch {
                        ordinal: count,
                        path: entry.path[..offset].to_owned(),
                        kind,
                        ignored: false,
                        children: Branches::new(),
                    })
                }
            };
            if branch.kind != kind {
                // Avoid order-dependent "file with children" rows when
                // supplied metadata disagrees about a path's kind.
                return Err(ProjectionError::ConflictingKind);
            }
            if leaf {
                branch.ignored |= entry.ignored;
            }
            branches = &mut branch.children;
            offset += 1;
        }
    }
    Ok(freeze(root))
}

fn freeze(branches: Branches) -> Vec<FileTreeNode> {
    let mut siblings = branches
        .into_iter()
        .map(|(name, branch)| (name.to_lowercase(), name, branch))
        .collect::<Vec<_>>();
    siblings.sort_unstable_by(|left, right| {
        (left.2.kind != EntryKind::Directory)
            .cmp(&(right.2.kind != EntryKind::Directory))
            .then_with(|| natural_cmp(&left.0, &right.0))
            .then_with(|| left.2.ordinal.cmp(&right.2.ordinal))
    });
    siblings
        .into_iter()
        .map(|(_, name, branch)| FileTreeNode {
            path: branch.path,
            name,
            kind: branch.kind,
            ignored: branch.ignored,
            children: freeze(branch.children),
        })
        .collect()
}

// Approximates Intl.Collator numeric, case-insensitive sorting without a
// locale dependency. Accent equivalence and locale-specific order are not
// ported; ties (including equal digits with leading zeros) keep input order.
fn natural_cmp(mut left: &str, mut right: &str) -> Ordering {
    while let (Some(a), Some(b)) = (left.chars().next(), right.chars().next()) {
        if a.is_ascii_digit() && b.is_ascii_digit() {
            let digits = |value: &str| value.bytes().take_while(u8::is_ascii_digit).count();
            let (l, r) = (digits(left), digits(right));
            let a = left[..l].trim_start_matches('0');
            let b = right[..r].trim_start_matches('0');
            let order = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
            if order != Ordering::Equal {
                return order;
            }
            left = &left[l..];
            right = &right[r..];
        } else {
            let order = a.cmp(&b);
            if order != Ordering::Equal {
                return order;
            }
            left = &left[a.len_utf8()..];
            right = &right[b.len_utf8()..];
        }
    }
    left.is_empty().cmp(&right.is_empty()).reverse()
}

#[derive(Debug, Eq, PartialEq)]
pub struct VisibleFileTreeNode<'a> {
    pub node: &'a FileTreeNode,
    pub depth: usize,
}

pub fn flatten_file_tree<'a>(
    tree: &'a [FileTreeNode],
    expanded: &HashSet<&str>,
    search_result_paths: Option<&HashSet<&str>>,
) -> Vec<VisibleFileTreeNode<'a>> {
    let mut rows = Vec::new();
    for node in tree {
        flatten_node(&mut rows, node, 0, expanded, search_result_paths);
    }
    rows
}

fn flatten_node<'a>(
    rows: &mut Vec<VisibleFileTreeNode<'a>>,
    node: &'a FileTreeNode,
    depth: usize,
    expanded: &HashSet<&str>,
    search_result_paths: Option<&HashSet<&str>>,
) -> bool {
    let first = rows.len();
    rows.push(VisibleFileTreeNode { node, depth });
    let mut matched = search_result_paths.is_some_and(|paths| paths.contains(node.path.as_str()));
    if node.kind == EntryKind::Directory
        && (search_result_paths.is_some() || expanded.contains(node.path.as_str()))
    {
        for child in &node.children {
            matched |= flatten_node(rows, child, depth + 1, expanded, search_result_paths);
        }
    }
    if search_result_paths.is_some() && !matched {
        rows.truncate(first);
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: EntryKind) -> ProjectEntry<'_> {
        ProjectEntry {
            path,
            kind,
            ignored: false,
        }
    }

    #[test]
    fn builds_implicit_folders_and_sorts_folders_then_naturally_by_name() {
        use EntryKind::{Directory, File};
        let roots = build_file_tree(&[
            entry("v10", File),
            entry("a2/ file 12.rs ", File),
            entry("v2", File),
            entry("A1", Directory),
            entry("a2/ file 2.rs ", File),
            entry("V02", File),
            entry("v99999999999999999999999999999999999999", File),
        ])
        .unwrap();
        let names = |tree: &[FileTreeNode]| tree.iter().map(|n| n.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(&roots),
            [
                "A1",
                "a2",
                "v2",
                "V02",
                "v10",
                "v99999999999999999999999999999999999999"
            ]
        );
        assert_eq!(names(&roots[1].children), [" file 2.rs ", " file 12.rs "]);
        assert_eq!(roots[1].children[0].path, "a2/ file 2.rs ");
        assert_eq!(roots[1].kind, Directory);
    }

    #[test]
    fn preserves_explicit_ignored_metadata_without_inheriting_it() {
        use EntryKind::{Directory, File};
        let roots = build_file_tree(&[
            entry("src/keep.rs", File),
            ProjectEntry {
                ignored: true,
                ..entry("src", Directory)
            },
            entry("src", Directory),
            ProjectEntry {
                ignored: true,
                ..entry("src/ignore.rs", File)
            },
        ])
        .unwrap();
        assert!(roots[0].ignored);
        assert!(roots[0].children[0].ignored);
        assert!(!roots[0].children[1].ignored);
        let encoded = serde_json::to_value(&roots[0].children[1]).unwrap();
        assert!(encoded.get("ignored").is_none());
    }

    #[test]
    fn keeps_search_ancestors_without_unmatched_siblings_and_restores_normal_expansion() {
        use EntryKind::File;
        let roots = build_file_tree(&[
            entry("root/a/hidden.txt", File),
            entry("root/b/match.txt", File),
            entry("root/b/other.txt", File),
            entry("root/c/hidden.txt", File),
            entry("tail.txt", File),
        ])
        .unwrap();
        let expanded = HashSet::from(["root", "root/a", "root/b", "root/c"]);
        let rows = |expanded: &HashSet<&str>, result: Option<&HashSet<&str>>| {
            flatten_file_tree(&roots, expanded, result)
                .into_iter()
                .map(|row| (row.depth, row.node.path.as_str()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            rows(
                &HashSet::new(),
                Some(&HashSet::from(["root/b/match.txt", "tail.txt"]))
            ),
            [
                (0, "root"),
                (1, "root/b"),
                (2, "root/b/match.txt"),
                (0, "tail.txt")
            ]
        );
        assert_eq!(
            rows(&expanded, Some(&HashSet::from(["root/b"]))),
            [(0, "root"), (1, "root/b")]
        );
        assert!(rows(&expanded, Some(&HashSet::new())).is_empty());
        assert_eq!(rows(&expanded, None).len(), 9);
        assert_eq!(rows(&HashSet::new(), None), [(0, "root"), (0, "tail.txt")]);
    }

    #[test]
    fn rejects_malformed_or_conflicting_supplied_paths() {
        use EntryKind::{Directory, File};
        for path in [
            "",
            "/",
            "/absolute",
            "dir//leaf",
            "dir/",
            ".",
            "a/../b",
            "C:thing",
            "a\\b",
            "x/.git/info",
            "a\0x",
        ] {
            assert_eq!(
                build_file_tree(&[entry(path, File)]),
                Err(ProjectionError::InvalidPath),
                "path: {path:?}"
            );
        }
        for entries in [
            [entry("a", File), entry("a/b", File)],
            [entry("a/b", File), entry("a", File)],
            [entry("a", Directory), entry("a", File)],
        ] {
            assert_eq!(
                build_file_tree(&entries),
                Err(ProjectionError::ConflictingKind)
            );
        }
    }

    #[test]
    fn bounds_entry_count_depth_path_bytes_and_implicit_node_growth() {
        use EntryKind::File;
        let too_deep = "x/".repeat(MAX_DEPTH) + "y";
        let too_long = "é".repeat(MAX_PATH_BYTES / 2 + 1);
        for path in [&too_deep, &too_long] {
            assert_eq!(
                build_file_tree(&[entry(path, File)]),
                Err(ProjectionError::CapacityExceeded)
            );
        }
        let too_many = (0..=MAX_ENTRIES)
            .map(|_| entry("a", File))
            .collect::<Vec<_>>();
        assert_eq!(
            build_file_tree(&too_many),
            Err(ProjectionError::CapacityExceeded)
        );
        let paths = (0..(MAX_NODES / 3 + 1))
            .map(|i| format!("r{i}/d/a"))
            .collect::<Vec<_>>();
        let entries = paths.iter().map(|p| entry(p, File)).collect::<Vec<_>>();
        assert_eq!(
            build_file_tree(&entries),
            Err(ProjectionError::CapacityExceeded)
        );
    }
}
