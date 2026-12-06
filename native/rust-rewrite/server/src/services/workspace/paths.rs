//! Path helpers shared by the workspace family, each matching one original helper:
//! `expandHomePath`, `path.resolve`, `fileSystem.realPath` with its
//! `orElseSucceed(() => target)` fallback, `isWithinRoot` and `DateTime.formatIso`.

use std::path::{Component, Path, PathBuf};

/// `expandHomePath`: a spawned process has no shell, so a literal `~` is expanded here.
pub fn expand_home(value: &str) -> String {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return value.to_owned();
    };
    if value.is_empty() {
        return value.to_owned();
    }
    if value == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    value.to_owned()
}

/// `path.resolve(expandHomePath(text.trim()))`: absolute, with `.` and `..` folded away.
/// A relative path resolves against `base`, which stands in for the server's cwd.
pub fn resolve(base: &Path, text: &str) -> PathBuf {
    lexical(&base.join(expand_home(text.trim())))
}

/// Folds `.` and `..` without touching the disk, as `path.resolve` does.
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `fileSystem.realPath(target).pipe(Effect.orElseSucceed(() => target))`.
pub fn real_path(target: &Path) -> PathBuf {
    std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
}

/// The original `TaskFolderStore.realLocation`: the nearest real ancestor plus what is missing,
/// which is what Git and sandboxes resolve a path that does not exist yet to.
pub fn real_location(target: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(target) {
        return real;
    }
    match (target.parent(), target.file_name()) {
        (Some(parent), Some(name)) if parent != target => real_location(parent).join(name),
        _ => target.to_path_buf(),
    }
}

/// `isWithinRoot`: whether `candidate` is `root` or sits below it.
pub fn is_within_root(candidate: &Path, root: &Path) -> bool {
    candidate == root || candidate.starts_with(root)
}

/// `DateTime.formatIso`: millisecond precision, always UTC.
pub fn now_iso() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond(),
    )
}

/// The original `clampText`: cuts to `max` UTF-16 units and marks the cut with `…`, never
/// splitting a surrogate pair. Lengths here are the UTF-16 lengths the schemas check.
pub fn clamp_text(text: &str, max: usize) -> String {
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    let mut units = 0usize;
    let mut kept = String::new();
    for ch in text.chars() {
        let width = ch.len_utf16();
        if units + width > max - 1 {
            break;
        }
        units += width;
        kept.push(ch);
    }
    kept.push('\u{2026}');
    kept
}

/// What `ProjectTrackedFolder.name` allows: 128 UTF-16 units, edges trimmed, no split pair.
pub fn bounded_name(name: &str) -> String {
    const MAX: usize = 128;
    let trimmed = name.trim_start();
    let mut units = 0usize;
    let mut kept = String::new();
    for ch in trimmed.chars() {
        let width = ch.len_utf16();
        if units + width > MAX {
            break;
        }
        units += width;
        kept.push(ch);
    }
    kept.trim_end().to_owned()
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `path.basename`, as a lossy string; empty for a path with no final component.
pub fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_parent_and_current_components() {
        assert_eq!(
            lexical(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d"),
            "`..` and `.` are folded as path.resolve folds them"
        );
    }

    #[test]
    fn containment_includes_the_root_itself() {
        assert!(is_within_root(Path::new("/a/b"), Path::new("/a/b")));
        assert!(is_within_root(Path::new("/a/b/c"), Path::new("/a/b")));
        assert!(!is_within_root(Path::new("/a/bc"), Path::new("/a/b")));
    }

    #[test]
    fn clamping_marks_the_cut_and_keeps_pairs_whole() {
        assert_eq!(clamp_text("abcdef", 4), "abc\u{2026}");
        assert_eq!(clamp_text("abc", 4), "abc");
        // Each emoji is two UTF-16 units, so only one fits before the marker.
        assert_eq!(
            clamp_text("\u{1f600}\u{1f600}\u{1f600}", 4),
            "\u{1f600}\u{2026}"
        );
    }

    #[test]
    fn bounded_names_trim_both_edges() {
        assert_eq!(bounded_name("  name  "), "name");
        assert_eq!(bounded_name(&"a".repeat(200)).len(), 128);
    }
}
