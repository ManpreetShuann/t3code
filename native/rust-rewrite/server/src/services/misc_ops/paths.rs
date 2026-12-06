//! The path helpers the scan compares directories with.
//!
//! Ports `normalizeProjectPathForComparison` (and the trimming
//! `normalizeProjectPathForDispatch` it builds on) from
//! `packages/shared/src/path.ts`, and `normalizeForWorktreeMatch` /
//! `isT3ManagedWorktree` from `apps/server/src/project/AgentSessionScanner.ts`.

use std::path::{Component, Path, PathBuf};

fn is_windows_drive_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn is_unc_path(value: &str) -> bool {
    value.starts_with("\\\\")
}

fn is_root_path(value: &str) -> bool {
    if value == "/" || value == "\\" {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn trim_trailing_separators(value: &str) -> String {
    if value.is_empty() || is_root_path(value) {
        return value.to_owned();
    }
    let trimmed = if value.starts_with('/') {
        value.trim_end_matches('/')
    } else {
        value.trim_end_matches(['/', '\\'])
    };
    if trimmed.is_empty() {
        return value.to_owned();
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{trimmed}\\");
    }
    trimmed.to_owned()
}

/// `normalizeProjectPathForDispatch`.
pub fn normalize_for_dispatch(value: &str) -> String {
    trim_trailing_separators(value.trim())
}

/// `normalizeProjectPathForComparison`: one spelling for comparing two paths.
pub fn normalize_for_comparison(value: &str) -> String {
    let normalized = normalize_for_dispatch(value);
    if is_windows_drive_path(&normalized) || is_unc_path(&normalized) {
        return normalized.replace('/', "\\").to_lowercase();
    }
    normalized
}

/// `normalizeForWorktreeMatch`.
pub fn normalize_for_worktree_match(value: &str, case_fold: bool) -> String {
    let normalized = format!("{}/", value.replace('\\', "/"));
    if case_fold {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

/// `isT3ManagedWorktree`.
pub fn is_t3_managed_worktree(candidate: &str, worktrees_dir: &str, case_fold: bool) -> bool {
    let normalized = normalize_for_worktree_match(candidate, case_fold);
    normalized.starts_with(&normalize_for_worktree_match(worktrees_dir, case_fold))
        || normalized.contains("/.t3/worktrees/")
}

/// Collapses `.` and `..` the way `path.resolve` does, without touching disk.
pub fn normalize(value: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in value.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}
