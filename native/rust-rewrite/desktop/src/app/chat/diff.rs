//! Unified diffs as the diff panel shows them: files, hunks, numbered lines,
//! and the paired rows of the split layout.
//!
//! The original hands the patch text to `@pierre/diffs`; this reads the same
//! `git diff` output (what `orchestration.getTurnDiff` returns) itself.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LineKind {
    Context,
    Add,
    Delete,
    /// `\ No newline at end of file`
    Note,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Line {
    pub(crate) kind: LineKind,
    pub(crate) old_number: Option<u32>,
    pub(crate) new_number: Option<u32>,
    pub(crate) text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Hunk {
    pub(crate) header: String,
    pub(crate) lines: Vec<Line>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Change {
    Modified,
    Added,
    Deleted,
    Renamed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileDiff {
    pub(crate) old_path: String,
    pub(crate) new_path: String,
    pub(crate) change: Change,
    pub(crate) binary: bool,
    pub(crate) hunks: Vec<Hunk>,
    pub(crate) additions: u32,
    pub(crate) deletions: u32,
}

impl FileDiff {
    /// The path a reader copies: the new one, except for a deletion.
    pub(crate) fn path(&self) -> &str {
        if self.change == Change::Deleted {
            &self.old_path
        } else {
            &self.new_path
        }
    }
}

fn unquote(path: &str) -> String {
    let path = path.trim();
    let path = path
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(path);
    path.to_owned()
}

fn strip_prefix(path: &str) -> String {
    let path = unquote(path);
    if path == "/dev/null" {
        return path;
    }
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(&path)
        .to_owned()
}

/// `a/x b/y` of a `diff --git` line, split on the ` b/` that separates the two.
fn git_header_paths(rest: &str) -> (String, String) {
    if let Some(split) = rest.find(" b/") {
        return (strip_prefix(&rest[..split]), strip_prefix(&rest[split + 1..]));
    }
    let mut words = rest.split_whitespace();
    let old = words.next().unwrap_or("");
    let new = words.next().unwrap_or(old);
    (strip_prefix(old), strip_prefix(new))
}

fn hunk_starts(header: &str) -> Option<(u32, u32)> {
    let body = header.strip_prefix("@@ -")?;
    let (old, rest) = body.split_once(" +")?;
    let new = rest.split_once(" @@").map_or(rest, |(new, _)| new);
    let start = |range: &str| range.split(',').next()?.parse::<u32>().ok();
    Some((start(old)?, start(new)?))
}

pub(crate) fn parse(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut old_number = 0u32;
    let mut new_number = 0u32;
    for raw in diff.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let (old_path, new_path) = git_header_paths(rest);
            files.push(FileDiff {
                change: if old_path == new_path { Change::Modified } else { Change::Renamed },
                old_path,
                new_path,
                binary: false,
                hunks: Vec::new(),
                additions: 0,
                deletions: 0,
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if line.starts_with("@@") {
            if let Some((old, new)) = hunk_starts(line) {
                old_number = old;
                new_number = new;
            }
            file.hunks.push(Hunk {
                header: line.to_owned(),
                lines: Vec::new(),
            });
            continue;
        }
        if !file.hunks.is_empty() {
            let (kind, text) = match line.chars().next() {
                Some('+') => (LineKind::Add, &line[1..]),
                Some('-') => (LineKind::Delete, &line[1..]),
                Some(' ') => (LineKind::Context, &line[1..]),
                Some('\\') => (LineKind::Note, line),
                _ => continue,
            };
            let (old, new) = match kind {
                LineKind::Context => {
                    let numbers = (Some(old_number), Some(new_number));
                    old_number += 1;
                    new_number += 1;
                    numbers
                }
                LineKind::Add => {
                    file.additions += 1;
                    let numbers = (None, Some(new_number));
                    new_number += 1;
                    numbers
                }
                LineKind::Delete => {
                    file.deletions += 1;
                    let numbers = (Some(old_number), None);
                    old_number += 1;
                    numbers
                }
                LineKind::Note => (None, None),
            };
            if let Some(hunk) = file.hunks.last_mut() {
                hunk.lines.push(Line {
                    kind,
                    old_number: old,
                    new_number: new,
                    text: text.to_owned(),
                });
            }
            continue;
        }
        if line.starts_with("new file mode") {
            file.change = Change::Added;
        } else if line.starts_with("deleted file mode") {
            file.change = Change::Deleted;
        } else if let Some(path) = line.strip_prefix("rename from ") {
            file.old_path = unquote(path);
            file.change = Change::Renamed;
        } else if let Some(path) = line.strip_prefix("rename to ") {
            file.new_path = unquote(path);
            file.change = Change::Renamed;
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            file.binary = true;
        } else if let Some(path) = line.strip_prefix("--- ") {
            let path = strip_prefix(path);
            if path == "/dev/null" {
                file.change = Change::Added;
            } else {
                file.old_path = path;
            }
        } else if let Some(path) = line.strip_prefix("+++ ") {
            let path = strip_prefix(path);
            if path == "/dev/null" {
                file.change = Change::Deleted;
            } else {
                file.new_path = path;
            }
        }
    }
    files
}

/// One row of the split layout: the old side and the new side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SplitRow {
    pub(crate) left: Option<Line>,
    pub(crate) right: Option<Line>,
}

/// Pairs each run of deletions with the run of additions that follows it,
/// context lines on both sides.
pub(crate) fn split_rows(hunk: &Hunk) -> Vec<SplitRow> {
    let mut rows = Vec::new();
    let mut deletes: Vec<&Line> = Vec::new();
    let mut adds: Vec<&Line> = Vec::new();
    let flush = |rows: &mut Vec<SplitRow>, deletes: &mut Vec<&Line>, adds: &mut Vec<&Line>| {
        for index in 0..deletes.len().max(adds.len()) {
            rows.push(SplitRow {
                left: deletes.get(index).map(|line| (*line).clone()),
                right: adds.get(index).map(|line| (*line).clone()),
            });
        }
        deletes.clear();
        adds.clear();
    };
    for line in &hunk.lines {
        match line.kind {
            LineKind::Delete => {
                if !adds.is_empty() {
                    flush(&mut rows, &mut deletes, &mut adds);
                }
                deletes.push(line);
            }
            LineKind::Add => adds.push(line),
            LineKind::Context | LineKind::Note => {
                flush(&mut rows, &mut deletes, &mut adds);
                rows.push(SplitRow {
                    left: Some(line.clone()),
                    right: Some(line.clone()),
                });
            }
        }
    }
    flush(&mut rows, &mut deletes, &mut adds);
    rows
}

/// Totals over all files.
pub(crate) fn totals(files: &[FileDiff]) -> (u32, u32) {
    files
        .iter()
        .fold((0, 0), |(add, del), file| (add + file.additions, del + file.deletions))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,4 +1,5 @@ fn main\n keep\n-old one\n-old two\n+new one\n+new two\n+new three\n tail\n\\ No newline at end of file\ndiff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+world\ndiff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\ndiff --git a/old.png b/new.png\nsimilarity index 100%\nrename from old.png\nrename to new.png\nBinary files a/old.png and b/new.png differ\n";

    #[test]
    fn files_hunks_and_counts_come_out_of_git_output() {
        let files = parse(PATCH);
        assert_eq!(files.len(), 4);
        let first = &files[0];
        assert_eq!((first.old_path.as_str(), first.new_path.as_str()), ("src/a.rs", "src/a.rs"));
        assert_eq!((first.additions, first.deletions), (3, 2));
        assert_eq!(first.hunks.len(), 1);
        assert_eq!(first.hunks[0].header, "@@ -1,4 +1,5 @@ fn main");
        assert_eq!(files[1].change, Change::Added);
        assert_eq!(files[2].change, Change::Deleted);
        assert_eq!(files[2].path(), "gone.txt");
        assert_eq!(files[3].change, Change::Renamed);
        assert!(files[3].binary);
        assert_eq!((files[3].old_path.as_str(), files[3].new_path.as_str()), ("old.png", "new.png"));
        assert_eq!(totals(&files), (5, 3));
    }

    #[test]
    fn lines_carry_old_and_new_numbers() {
        let files = parse(PATCH);
        let lines = &files[0].hunks[0].lines;
        let numbered: Vec<_> = lines
            .iter()
            .map(|line| (line.kind, line.old_number, line.new_number))
            .collect();
        assert_eq!(numbered[0], (LineKind::Context, Some(1), Some(1)));
        assert_eq!(numbered[1], (LineKind::Delete, Some(2), None));
        assert_eq!(numbered[3], (LineKind::Add, None, Some(2)));
        assert_eq!(numbered[5], (LineKind::Add, None, Some(4)));
        assert_eq!(numbered[6], (LineKind::Context, Some(4), Some(5)));
        assert_eq!(lines[6].text, "tail");
        assert_eq!(lines[7].kind, LineKind::Note);
    }

    #[test]
    fn split_rows_pair_a_run_of_deletions_with_the_additions_after_it() {
        let files = parse(PATCH);
        let rows = split_rows(&files[0].hunks[0]);
        let shape: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.left.as_ref().map(|line| line.text.as_str()),
                    row.right.as_ref().map(|line| line.text.as_str()),
                )
            })
            .collect();
        assert_eq!(shape[0], (Some("keep"), Some("keep")));
        assert_eq!(shape[1], (Some("old one"), Some("new one")));
        assert_eq!(shape[2], (Some("old two"), Some("new two")));
        assert_eq!(shape[3], (None, Some("new three")));
        assert_eq!(shape[4], (Some("tail"), Some("tail")));
    }

    #[test]
    fn empty_and_headerless_input_has_no_files() {
        assert!(parse("").is_empty());
        assert!(parse("not a diff\n").is_empty());
    }

    #[test]
    fn quoted_paths_and_crlf_lines_are_read() {
        let files = parse("diff --git \"a/sp ace.txt\" \"b/sp ace.txt\"\r\n--- \"a/sp ace.txt\"\r\n+++ \"b/sp ace.txt\"\r\n@@ -1 +1 @@\r\n-a\r\n+b\r\n");
        assert_eq!(files[0].new_path, "sp ace.txt");
        assert_eq!((files[0].additions, files[0].deletions), (1, 1));
        assert_eq!(files[0].hunks[0].lines[0].text, "a");
    }
}
