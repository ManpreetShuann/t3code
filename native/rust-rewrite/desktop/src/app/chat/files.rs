//! The files panel's data: the lazily listed workspace tree, the requests the
//! server answers, and the preview of one file.
//!
//! Ports the pure parts of FileBrowserPanel.tsx and `useDirectoryEntries.ts`
//! (a folder's listing keeps only the entries directly under it), `filePath.ts`
//! (`fileBreadcrumbs`) and `filePreviewMode.ts`.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};

pub(crate) const SEARCH_LIMIT: u64 = 100;
pub(crate) const PREVIEW_LINE_LIMIT: usize = 4_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    pub(crate) path: String,
    pub(crate) directory: bool,
    pub(crate) ignored: bool,
}

pub(crate) fn parent_of(path: &str) -> &str {
    path.rfind('/').map_or("", |at| &path[..at])
}

pub(crate) fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn entry_of(value: &Value) -> Option<Entry> {
    Some(Entry {
        path: value.get("path")?.as_str()?.to_owned(),
        directory: value.get("kind")?.as_str()? == "directory",
        ignored: value.get("ignored").and_then(Value::as_bool).unwrap_or(false),
    })
}

pub(crate) fn list_request(cwd: &str, directory: &str) -> (&'static str, Value) {
    ("projects.listEntries", json!({"cwd": cwd, "directoryPath": directory}))
}

pub(crate) fn search_request(cwd: &str, query: &str) -> (&'static str, Value) {
    ("projects.searchEntries", json!({"cwd": cwd, "query": query.trim(), "limit": SEARCH_LIMIT}))
}

pub(crate) fn read_request(cwd: &str, relative_path: &str) -> (&'static str, Value) {
    ("projects.readFile", json!({"cwd": cwd, "relativePath": relative_path}))
}

pub(crate) fn write_request(cwd: &str, relative_path: &str, contents: &str) -> (&'static str, Value) {
    ("projects.writeFile", json!({"cwd": cwd, "relativePath": relative_path, "contents": contents}))
}

/// Directories first, then names without regard to case, as the tree shows them.
fn sort(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then_with(|| name_of(&a.path).to_lowercase().cmp(&name_of(&b.path).to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// The entries of one folder: a reply may carry deeper paths, which belong to their own listings.
pub(crate) fn parse_listing(reply: &Value, directory: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = reply
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(entry_of).filter(|entry| parent_of(&entry.path) == directory).collect())
        .unwrap_or_default();
    sort(&mut entries);
    entries
}

pub(crate) fn parse_search(reply: &Value) -> (Vec<Entry>, bool) {
    let entries = reply.get("entries").and_then(Value::as_array).map(|entries| entries.iter().filter_map(entry_of).collect()).unwrap_or_default();
    (entries, reply.get("truncated").and_then(Value::as_bool).unwrap_or(false))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TreeRow {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) depth: usize,
    pub(crate) directory: bool,
    pub(crate) expanded: bool,
    pub(crate) loading: bool,
    pub(crate) ignored: bool,
}

#[derive(Default)]
pub(crate) struct Tree {
    listings: HashMap<String, Vec<Entry>>,
    expanded: BTreeSet<String>,
    loading: HashSet<String>,
}

impl Tree {
    pub(crate) fn is_listed(&self, directory: &str) -> bool {
        self.listings.contains_key(directory)
    }

    pub(crate) fn start_loading(&mut self, directory: &str) {
        self.loading.insert(directory.to_owned());
    }

    pub(crate) fn finish(&mut self, directory: &str, entries: Vec<Entry>) {
        self.loading.remove(directory);
        self.listings.insert(directory.to_owned(), entries);
    }

    pub(crate) fn fail(&mut self, directory: &str) {
        self.loading.remove(directory);
    }

    pub(crate) fn is_loading(&self, directory: &str) -> bool {
        self.loading.contains(directory)
    }

    /// Opens or closes a folder. True when it now needs its listing read.
    pub(crate) fn toggle(&mut self, directory: &str) -> bool {
        if self.expanded.remove(directory) {
            return false;
        }
        self.expanded.insert(directory.to_owned());
        !self.is_listed(directory) && !self.is_loading(directory)
    }

    pub(crate) fn expand_all(&mut self) -> Vec<String> {
        let directories: Vec<String> = self.listings.values().flatten().filter(|entry| entry.directory).map(|entry| entry.path.clone()).collect();
        self.expanded.extend(directories.iter().cloned());
        directories.into_iter().filter(|path| !self.is_listed(path) && !self.is_loading(path)).collect()
    }

    pub(crate) fn collapse_all(&mut self) {
        self.expanded.clear();
    }

    pub(crate) fn all_expanded(&self) -> bool {
        let mut directories = self.listings.values().flatten().filter(|entry| entry.directory).peekable();
        directories.peek().is_some() && directories.all(|entry| self.expanded.contains(&entry.path))
    }

    /// Forget every listing, keeping which folders are open, so a refresh reads them again.
    pub(crate) fn invalidate(&mut self) -> Vec<String> {
        self.listings.clear();
        self.loading.clear();
        std::iter::once(String::new()).chain(self.expanded.iter().cloned()).collect()
    }

    pub(crate) fn rows(&self) -> Vec<TreeRow> {
        let mut rows = Vec::new();
        self.walk("", 0, &mut rows);
        rows
    }

    fn walk(&self, directory: &str, depth: usize, rows: &mut Vec<TreeRow>) {
        for entry in self.listings.get(directory).into_iter().flatten() {
            let expanded = entry.directory && self.expanded.contains(&entry.path);
            rows.push(TreeRow {
                path: entry.path.clone(),
                name: name_of(&entry.path).to_owned(),
                depth,
                directory: entry.directory,
                expanded,
                loading: entry.directory && self.loading.contains(&entry.path),
                ignored: entry.ignored,
            });
            if expanded {
                self.walk(&entry.path, depth + 1, rows);
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Crumb {
    pub(crate) label: String,
    pub(crate) path: String,
    pub(crate) file: bool,
}

/// The project, then each folder down to the file.
pub(crate) fn breadcrumbs(project: &str, relative_path: &str) -> Vec<Crumb> {
    let parts: Vec<&str> = relative_path.split('/').filter(|part| !part.is_empty()).collect();
    let mut crumbs = vec![Crumb { label: project.to_owned(), path: String::new(), file: false }];
    for (index, part) in parts.iter().enumerate() {
        crumbs.push(Crumb { label: (*part).to_owned(), path: parts[..=index].join("/"), file: index + 1 == parts.len() });
    }
    crumbs
}

pub(crate) fn is_markdown(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ["md", "mdx", "markdown", "mdown", "mkd"].iter().any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// The id the highlighter knows a file by: its extension, or the name of an extensionless build file.
pub(crate) fn language_of(path: &str) -> String {
    let name = name_of(path).to_ascii_lowercase();
    match name.as_str() {
        "dockerfile" | "makefile" | "justfile" => return "sh".into(),
        ".gitignore" | ".env" => return "toml".into(),
        _ => {}
    }
    name.rsplit_once('.').map(|(_, ext)| ext.to_owned()).unwrap_or_default()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Preview {
    pub(crate) path: String,
    pub(crate) text: String,
    pub(crate) bytes: u64,
    pub(crate) truncated: bool,
    pub(crate) read_only: bool,
}

pub(crate) fn parse_preview(path: &str, reply: &Value) -> Option<Preview> {
    Some(Preview {
        path: path.to_owned(),
        text: reply.get("contents")?.as_str()?.to_owned(),
        bytes: reply.get("byteLength")?.as_u64()?,
        truncated: reply.get("truncated")?.as_bool()?,
        read_only: reply.get("readOnly").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// `filePreviewReadErrorMessage`, for the failures the server names.
pub(crate) fn read_failure(error: &Value) -> Option<&'static str> {
    Some(match error.get("failure").and_then(Value::as_str)? {
        "path_not_file" => "The path is a directory or special file, not a regular file.",
        "binary_file" => "The file is binary and cannot be displayed as text.",
        "workspace_path_outside_root" => "The requested path is outside the workspace.",
        "resolved_path_outside_root" => "The path resolves to a location outside the workspace.",
        "operation_failed" => {
            if error.get("operation").and_then(Value::as_str) == Some("realpath-workspace-root") {
                "The workspace folder could not be accessed."
            } else {
                "The file could not be accessed or read. It may be missing or inaccessible."
            }
        }
        _ => return None,
    })
}

/// One line of a file with its colour runs, clipped from runs that cover the whole text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Line {
    pub(crate) text: String,
    pub(crate) runs: Vec<(usize, u32)>,
}

/// Splits whole-file highlight runs `(byte length, colour)` at line breaks.
pub(crate) fn split_lines(text: &str, runs: &[(usize, u32)], limit: usize) -> Vec<Line> {
    let mut spans: Vec<(usize, usize, u32)> = Vec::with_capacity(runs.len());
    let mut at = 0;
    for (len, color) in runs {
        spans.push((at, at + len, *color));
        at += len;
    }
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    let mut first_span = 0;
    for raw in text.split('\n').take(limit) {
        let end = start + raw.len();
        let shown = raw.strip_suffix('\r').unwrap_or(raw);
        let shown_end = start + shown.len();
        let mut line_runs: Vec<(usize, u32)> = Vec::new();
        while first_span < spans.len() && spans[first_span].1 <= start {
            first_span += 1;
        }
        let mut index = first_span;
        while index < spans.len() && spans[index].0 < shown_end {
            let from = spans[index].0.max(start);
            let to = spans[index].1.min(shown_end);
            if to > from {
                line_runs.push((to - from, spans[index].2));
            }
            index += 1;
        }
        lines.push(Line { text: shown.to_owned(), runs: line_runs });
        start = end + 1;
    }
    if text.ends_with('\n') && lines.last().is_some_and(|line| line.text.is_empty()) {
        lines.pop();
    }
    lines
}

/// The digits a gutter needs for `count` lines.
pub(crate) fn gutter_width(count: usize) -> usize {
    count.max(1).to_string().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(entries: &[(&str, &str)]) -> Value {
        json!({"entries": entries.iter().map(|(path, kind)| json!({"path": path, "kind": kind})).collect::<Vec<_>>(), "truncated": false})
    }

    #[test]
    fn a_listing_keeps_the_folders_own_children_directories_first() {
        let reply = listing(&[("src", "directory"), ("Zed.md", "file"), ("a.txt", "file"), ("src/deep.rs", "file"), ("lib", "directory")]);
        let entries = parse_listing(&reply, "");
        let names: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(names, ["lib", "src", "a.txt", "Zed.md"]);
        let nested = parse_listing(&listing(&[("src/b.rs", "file"), ("src/a.rs", "file"), ("src/x/y.rs", "file")]), "src");
        assert_eq!(nested.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn requests_match_the_contract() {
        assert_eq!(list_request("/w", "src"), ("projects.listEntries", json!({"cwd": "/w", "directoryPath": "src"})));
        assert_eq!(search_request("/w", "  main ").1, json!({"cwd": "/w", "query": "main", "limit": 100}));
        assert_eq!(read_request("/w", "a/b.rs"), ("projects.readFile", json!({"cwd": "/w", "relativePath": "a/b.rs"})));
    }

    #[test]
    fn the_tree_flattens_open_folders_with_depth() {
        let mut tree = Tree::default();
        tree.start_loading("");
        assert!(tree.is_loading(""));
        tree.finish("", parse_listing(&listing(&[("src", "directory"), ("README.md", "file")]), ""));
        assert!(tree.toggle("src"));
        assert!(!tree.toggle("src"));
        assert!(tree.toggle("src"));
        tree.finish("src", parse_listing(&listing(&[("src/main.rs", "file")]), "src"));
        let rows = tree.rows();
        assert_eq!(rows.iter().map(|r| (r.name.as_str(), r.depth, r.expanded)).collect::<Vec<_>>(), [("src", 0, true), ("main.rs", 1, false), ("README.md", 0, false)]);
        assert!(!tree.toggle("src"));
        assert_eq!(tree.rows().len(), 2);
    }

    #[test]
    fn expand_all_lists_the_folders_it_has_not_read_and_collapse_all_closes_them() {
        let mut tree = Tree::default();
        tree.finish("", parse_listing(&listing(&[("a", "directory"), ("b", "directory")]), ""));
        assert!(!tree.all_expanded());
        let mut unread = tree.expand_all();
        unread.sort();
        assert_eq!(unread, ["a", "b"]);
        assert!(tree.all_expanded());
        tree.collapse_all();
        assert_eq!(tree.rows().len(), 2);
        assert!(!tree.all_expanded());
    }

    #[test]
    fn invalidating_rereads_the_root_and_every_open_folder() {
        let mut tree = Tree::default();
        tree.finish("", parse_listing(&listing(&[("a", "directory")]), ""));
        tree.toggle("a");
        assert_eq!(tree.invalidate(), ["", "a"]);
        assert!(tree.rows().is_empty());
        assert!(!tree.is_listed(""));
    }

    #[test]
    fn a_failed_read_stops_loading_so_the_folder_can_be_tried_again() {
        let mut tree = Tree::default();
        assert!(tree.toggle("x"));
        tree.start_loading("x");
        assert!(!tree.toggle("x"));
        tree.fail("x");
        assert!(tree.toggle("x"));
    }

    #[test]
    fn breadcrumbs_run_from_the_project_to_the_file() {
        let crumbs = breadcrumbs("proj", "src/app/main.rs");
        assert_eq!(crumbs.iter().map(|c| (c.label.as_str(), c.path.as_str(), c.file)).collect::<Vec<_>>(), [
            ("proj", "", false),
            ("src", "src", false),
            ("app", "src/app", false),
            ("main.rs", "src/app/main.rs", true),
        ]);
    }

    #[test]
    fn markdown_and_languages_come_from_the_name() {
        assert!(is_markdown("docs/Guide.MD"));
        assert!(is_markdown("a.mdx"));
        assert!(!is_markdown("a.markdown.txt"));
        assert_eq!(language_of("src/main.rs"), "rs");
        assert_eq!(language_of("Dockerfile"), "sh");
        assert_eq!(language_of("LICENSE"), "");
    }

    #[test]
    fn previews_and_failures_read_like_the_original() {
        let preview = parse_preview("a.rs", &json!({"relativePath": "a.rs", "contents": "fn x() {}\n", "byteLength": 10, "truncated": false, "readOnly": true})).unwrap();
        assert_eq!((preview.bytes, preview.read_only, preview.truncated), (10, true, false));
        assert_eq!(parse_preview("a", &json!({})), None);
        assert_eq!(read_failure(&json!({"failure": "binary_file"})), Some("The file is binary and cannot be displayed as text."));
        assert_eq!(
            read_failure(&json!({"failure": "operation_failed", "operation": "realpath-workspace-root"})),
            Some("The workspace folder could not be accessed.")
        );
        assert_eq!(read_failure(&json!({"message": "x"})), None);
    }

    #[test]
    fn highlight_runs_split_at_line_breaks_and_drop_the_final_empty_line() {
        let text = "ab\ncd\r\nef\n";
        let runs = [(1, 1), (4, 2), (2, 3), (3, 4)];
        let lines = split_lines(text, &runs, 100);
        assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["ab", "cd", "ef"]);
        assert_eq!(lines[0].runs, [(1, 1), (1, 2)]);
        assert_eq!(lines[1].runs, [(2, 2)]);
        assert_eq!(lines[2].runs, [(2, 4)]);
        assert_eq!(split_lines(text, &runs, 2).len(), 2);
        assert_eq!(split_lines("", &[], 10).len(), 0);
        assert_eq!(split_lines("a\n\nb", &[(4, 1)], 10).iter().map(|l| l.runs.clone()).collect::<Vec<_>>(), [vec![(1, 1)], vec![], vec![(1, 1)]]);
    }

    #[test]
    fn the_gutter_is_as_wide_as_the_last_line_number() {
        assert_eq!(gutter_width(120), 3);
        assert_eq!(gutter_width(0), 1);
    }

    #[test]
    fn search_replies_keep_every_path_and_the_truncation_flag() {
        let reply = json!({"entries": [{"path": "a/b.rs", "kind": "file"}, {"path": "a", "kind": "directory", "ignored": true}], "truncated": true});
        let (entries, truncated) = parse_search(&reply);
        assert_eq!(entries.len(), 2);
        assert!(entries[1].ignored && entries[1].directory);
        assert!(truncated);
    }
}
