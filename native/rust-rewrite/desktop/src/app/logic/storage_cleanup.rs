//! The cleanup report and its rows on the Maintenance page.
//!
//! Copy and layout follow `CleanupSection` and `CleanupResults` in
//! `StorageSettings.tsx`; the wire shape is `StorageCleanupReport`
//! (packages/contracts/src/settings.ts).

use serde_json::{Value, json};

use super::diagnostics::format_bytes;
use crate::app::chat::time::relative_label;

pub(crate) const REPORT_STREAM: &str = "server.getStorageCleanupReport";
pub(crate) const RUN: &str = "server.runStorageCleanup";

pub(crate) fn run_request() -> (&'static str, Value) {
    (RUN, json!({}))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(crate) kind: String,
    pub(crate) outcome: String,
    pub(crate) reason: String,
    pub(crate) path: Option<String>,
    pub(crate) project_path: Option<String>,
    pub(crate) thread_id: Option<String>,
    pub(crate) thread_title: Option<String>,
    pub(crate) bytes: Option<f64>,
    pub(crate) files: Option<u64>,
}

impl Entry {
    pub(crate) fn name(&self) -> String {
        match self.kind.as_str() {
            "worktree" => {
                let tail = || self.path.as_deref().and_then(|path| path.rsplit(['\\', '/']).find(|part| !part.is_empty()));
                let name = if self.thread_id.is_none() { self.path.as_deref() } else { tail() };
                name.unwrap_or("Worktrees").to_owned()
            }
            "logs" => "Rotated logs".into(),
            _ => "Browser artifacts".into(),
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.outcome == "failed"
    }

    /// The labelled lines under an entry's reason: Project, Folder, Thread.
    pub(crate) fn details(&self) -> Vec<(&'static str, String)> {
        [("Project", &self.project_path), ("Folder", &self.path), ("Thread", &self.thread_title)]
            .into_iter()
            .filter_map(|(label, value)| value.as_ref().filter(|value| !value.is_empty()).map(|value| (label, value.clone())))
            .collect()
    }

    /// The size shown at the end of a row, only for removed entries and kept ones with a size.
    pub(crate) fn size(&self) -> Option<String> {
        if !(self.outcome == "removed" || (self.outcome == "kept" && self.bytes.is_some())) {
            return None;
        }
        let files = (self.kind != "worktree").then_some(self.files).flatten().map(|files| format!("{} {}", group_digits(files), if files == 1 { "file" } else { "files" }));
        let parts: Vec<String> = [files, self.bytes.map(format_bytes)].into_iter().flatten().collect();
        Some(parts.join(" \u{b7} "))
    }
}

fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Report {
    pub(crate) finished_at: String,
    pub(crate) removed: u64,
    pub(crate) kept: u64,
    pub(crate) failed: u64,
    pub(crate) omitted: u64,
    pub(crate) bytes_freed: f64,
    pub(crate) entries: Vec<Entry>,
}

impl Report {
    /// `Last run 5m ago. 1.20 MB recovered.` with the failure count appended.
    pub(crate) fn description(&self, now_ms: i64) -> String {
        let base = format!("Last run {}. {} recovered.", relative_label(&self.finished_at, now_ms), format_bytes(self.bytes_freed));
        match self.failed {
            0 => base,
            1 => format!("{base} 1 item couldn't be removed."),
            count => format!("{base} {count} items couldn't be removed."),
        }
    }

    pub(crate) fn counts(&self) -> String {
        if self.failed > 0 {
            format!("{} removed, {} kept, {} failed", self.removed, self.kept, self.failed)
        } else {
            format!("{} removed, {} kept", self.removed, self.kept)
        }
    }

    pub(crate) fn omitted_note(&self) -> Option<String> {
        (self.omitted > 0).then(|| format!("{} more {}.", group_digits(self.omitted), if self.omitted == 1 { "result" } else { "results" }))
    }

    pub(crate) fn nothing_needed_cleanup(&self) -> bool {
        self.entries.is_empty() && self.omitted == 0
    }
}

/// A report chunk; the stream sends null until the first run.
pub(crate) fn parse(value: &Value) -> Option<Report> {
    if value.is_null() {
        return None;
    }
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let counts = value.get("counts");
    let count = |key: &str| counts.and_then(|counts| counts.get(key)).and_then(Value::as_u64).unwrap_or(0);
    Some(Report {
        finished_at: text(value, "finishedAt").unwrap_or_default(),
        removed: count("removed"),
        kept: count("kept"),
        failed: count("failed"),
        omitted: value.get("omittedCount").and_then(Value::as_u64).unwrap_or(0),
        bytes_freed: value.get("bytesFreed").and_then(Value::as_f64).unwrap_or(0.0),
        entries: value
            .get("entries")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| Entry {
                        kind: text(entry, "kind").unwrap_or_default(),
                        outcome: text(entry, "outcome").unwrap_or_default(),
                        reason: text(entry, "reason").unwrap_or_default(),
                        path: text(entry, "path"),
                        project_path: text(entry, "projectPath"),
                        thread_id: text(entry, "threadId"),
                        thread_title: text(entry, "threadTitle"),
                        bytes: entry.get("bytes").and_then(Value::as_f64),
                        files: entry.get("files").and_then(Value::as_u64),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Whether any global rule is on, which is what enables Delete now.
pub(crate) fn has_rules(settings: &Value) -> bool {
    let cleanup = &settings["storageCleanup"];
    ["worktreeAfterDays", "worktreeSettledAfterDays", "browserArtifactsAfterDays", "logsAfterDays"].iter().any(|key| !cleanup[*key].is_null() && cleanup.get(*key).is_some())
        || ["worktreeOnMerge", "worktreeOnDelete", "worktreeUnchanged"].iter().any(|key| cleanup[*key].as_bool() == Some(true))
}

pub(crate) fn delete_now_description(settings: &Value, report: Option<&Report>, failed_to_load: bool, loading: bool, now_ms: i64) -> String {
    if !has_rules(settings) {
        return "Turn on a cleanup rule to use this.".into();
    }
    match report {
        Some(report) => report.description(now_ms),
        None if failed_to_load => "Could not load the last run.".into(),
        None if loading => "Loading last run\u{2026}".into(),
        None => "Cleanup hasn't run yet.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        parse(&json!({
            "trigger": "manual", "startedAt": "2026-01-01T00:00:00Z", "finishedAt": "2026-01-01T00:00:00Z",
            "counts": {"removed": 2, "kept": 1, "failed": 1}, "omittedCount": 1200, "bytesFreed": 1258291,
            "entries": [
                {"kind": "worktree", "outcome": "removed", "reason": "Inactive for 8 days", "path": "/w/feature-a/", "projectPath": "/p", "threadId": "t1", "threadTitle": "Fix it", "bytes": 5000, "files": 3},
                {"kind": "worktree", "outcome": "kept", "reason": "Has changes", "path": "/w/loose", "projectPath": null, "threadId": null, "threadTitle": null, "bytes": null, "files": null},
                {"kind": "logs", "outcome": "removed", "reason": "Older than 8 days", "path": null, "projectPath": null, "threadId": null, "threadTitle": null, "bytes": 2048, "files": 1500},
                {"kind": "browser-artifacts", "outcome": "failed", "reason": "Permission denied", "path": null, "projectPath": null, "threadId": null, "threadTitle": null, "bytes": null, "files": null},
            ],
        }))
        .unwrap()
    }

    #[test]
    fn a_null_chunk_is_no_report() {
        assert_eq!(parse(&Value::Null), None);
        assert_eq!(run_request(), ("server.runStorageCleanup", json!({})));
    }

    #[test]
    fn entries_are_named_and_sized_like_the_original() {
        let report = report();
        let names: Vec<_> = report.entries.iter().map(Entry::name).collect();
        assert_eq!(names, ["feature-a", "/w/loose", "Rotated logs", "Browser artifacts"]);
        assert_eq!(report.entries[0].details(), [("Project", "/p".to_owned()), ("Folder", "/w/feature-a/".to_owned()), ("Thread", "Fix it".to_owned())]);
        assert_eq!(report.entries[0].size().as_deref(), Some("4.88 KB"));
        assert_eq!(report.entries[1].size(), None);
        assert_eq!(report.entries[2].size().as_deref(), Some("1,500 files \u{b7} 2.00 KB"));
        assert!(report.entries[3].failed() && report.entries[3].size().is_none());
    }

    #[test]
    fn the_last_run_reads_with_counts_and_omissions() {
        let report = report();
        let now = crate::app::chat::time::parse_iso_ms("2026-01-01T00:05:00Z").unwrap();
        assert_eq!(report.description(now), "Last run 5m ago. 1.20 MB recovered. 1 item couldn't be removed.");
        assert_eq!(report.counts(), "2 removed, 1 kept, 1 failed");
        assert_eq!(report.omitted_note().as_deref(), Some("1,200 more results."));
        assert!(!report.nothing_needed_cleanup());
        let quiet = Report { failed: 0, omitted: 0, entries: Vec::new(), ..report };
        assert_eq!(quiet.counts(), "2 removed, 1 kept");
        assert!(quiet.nothing_needed_cleanup());
    }

    #[test]
    fn delete_now_needs_a_rule_and_describes_the_last_run() {
        let off = json!({"storageCleanup": {"logsAfterDays": null, "worktreeOnMerge": false}});
        let on = json!({"storageCleanup": {"logsAfterDays": 8}});
        assert!(!has_rules(&off) && has_rules(&on));
        assert!(has_rules(&json!({"storageCleanup": {"worktreeOnDelete": true}})));
        assert_eq!(delete_now_description(&off, None, false, false, 0), "Turn on a cleanup rule to use this.");
        assert_eq!(delete_now_description(&on, None, true, false, 0), "Could not load the last run.");
        assert_eq!(delete_now_description(&on, None, false, true, 0), "Loading last run\u{2026}");
        assert_eq!(delete_now_description(&on, None, false, false, 0), "Cleanup hasn't run yet.");
    }
}
