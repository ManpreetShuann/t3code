//! What the sidebar lists and what a thread row's menu offers, after `Sidebar.tsx`,
//! `Sidebar.logic.ts` (`resolveThreadStatusPill`) and `Sidebar.snooze.ts`.

use crate::live::shell::{ShellModel, ThreadEntry};

use super::{
    search_ranking::{QueryMatch, normalize_search_query, score_query_match},
    snooze::{self, Clock, DurationUnit, Preset},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Pill {
    pub(crate) label: &'static str,
    pub(crate) pulse: bool,
}

/// The sidebar's status pill from what the shell snapshot carries. Unseen completion and plan-ready
/// need run history the shell summary does not have, so they are not drawn here.
pub(crate) fn status_pill(thread: &ThreadEntry) -> Option<Pill> {
    let request_kind = thread
        .raw
        .get("pendingRuntimeRequest")
        .and_then(|request| request.get("kind"))
        .and_then(|kind| kind.as_str());
    if thread.has_pending_request {
        return Some(match request_kind {
            Some("user_input") => Pill { label: "Awaiting Input", pulse: false },
            _ => Pill { label: "Pending Approval", pulse: false },
        });
    }
    match thread.status.as_str() {
        "running" | "waiting" => Some(Pill { label: "Working", pulse: true }),
        "starting" | "queued" | "preparing" => Some(Pill { label: "Connecting", pulse: true }),
        "error" | "failed" => Some(Pill { label: "Failed", pulse: false }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Shelf {
    Pinned,
    Inbox,
    Working,
    Snoozed,
    Settled,
}

impl Shelf {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pinned => "Pinned",
            Self::Inbox => "Inbox",
            Self::Working => "Working",
            Self::Snoozed => "Snoozed",
            Self::Settled => "Settled",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) pinned: bool,
    pub(crate) settled: bool,
    pub(crate) shelf: Shelf,
    pub(crate) activity: String,
    pub(crate) branch: Option<String>,
    sent_at: i64,
    returned_at: i64,
    pub(crate) pin_order_key: Option<String>,
    pub(crate) archived: bool,
    pub(crate) pill: Option<Pill>,
    pub(crate) snoozed: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Group {
    pub(crate) project_id: String,
    pub(crate) title: String,
    pub(crate) rows: Vec<Row>,
}

fn row(thread: &ThreadEntry, now_ms: i64) -> Row {
    let snoozed = thread
        .snoozed_until
        .as_deref()
        .filter(|until| snooze::effective_snoozed(Some(until), thread.has_pending_request, now_ms))
        .and_then(snooze::parse_iso)
        .map(|until| snooze::wake_label(until, now_ms));
    let stamp = |field: &str| thread.raw.pointer(field)
        .and_then(serde_json::Value::as_str).and_then(snooze::parse_iso).unwrap_or(0);
    let sent_at = stamp("/createdAt").max(stamp("/latestUserAuthoredMessageAt")
        .max(stamp("/latestRun/requestedAt")));
    let returned_at = stamp("/createdAt").max(stamp("/unsettledAt"))
        .max(stamp("/latestRun/requestedAt")).max(stamp("/latestRun/completedAt"));
    let shelf = if snoozed.is_some() {
        Shelf::Snoozed
    } else if thread.settled {
        Shelf::Settled
    } else if thread.is_pinned() {
        Shelf::Pinned
    } else if !thread.has_pending_request && thread.raw["pendingSubagentRequest"].is_null()
        && (thread.raw["remoteWorking"] == true ||
            matches!(thread.status.as_str(), "starting" | "preparing" | "running" | "waiting" | "queued")) {
        Shelf::Working
    } else {
        Shelf::Inbox
    };
    let activity = thread.archived_at.as_deref().or_else(|| {
        ["/latestUserMessageAt", "/latestRun/requestedAt", "/latestRun/startedAt", "/latestRun/completedAt"]
            .into_iter().filter_map(|path| thread.raw.pointer(path)?.as_str())
            .max_by_key(|iso| snooze::parse_iso(iso))
    }).unwrap_or(&thread.updated_at);
    Row {
        id: thread.id.clone(),
        settled: thread.settled,
        shelf,
        activity: crate::app::chat::time::relative_label(activity, now_ms),
        branch: thread.raw["branch"].as_str().filter(|b| !b.is_empty()).map(str::to_owned),
        sent_at,
        returned_at,
        title: thread.title.clone(),
        pinned: thread.is_pinned(),
        pin_order_key: thread.pin_order_key.clone(),
        archived: thread.archived_at.is_some(),
        pill: status_pill(thread),
        snoozed,
    }
}

fn title_score(title: &str, query: &str) -> Option<i64> {
    score_query_match(
        &normalize_search_query(title, None),
        query,
        QueryMatch {
            exact_base: 0,
            prefix_base: Some(2),
            boundary_base: Some(4),
            includes_base: Some(6),
            fuzzy_base: Some(100),
            boundary_markers: Some(&[" ", "-", "_", "/"]),
            ignore_position: false,
        },
    )
}

/// The live list, or the archived list when `archived` is set. A query keeps matching threads
/// (best first) and every thread of a project whose title matches.
pub(crate) fn groups(
    shell: &ShellModel,
    query: &str,
    archived: bool,
    now_ms: i64,
) -> Vec<Group> {
    let query = normalize_search_query(query, None);
    let archived_threads = shell.archived_threads();
    let mut result = Vec::new();
    for project in shell.sidebar() {
        let source: Vec<&ThreadEntry> = if archived {
            archived_threads
                .iter()
                .filter(|thread| thread.project_id == project.project.id)
                .collect()
        } else {
            project.threads.clone()
        };
        let project_matches =
            !query.is_empty() && title_score(&project.project.title, &query).is_some();
        let rows = if query.is_empty() || project_matches {
            source.iter().map(|thread| row(thread, now_ms)).collect()
        } else {
            let mut scored: Vec<_> = source
                .iter()
                .filter_map(|thread| Some((title_score(&thread.title, &query)?, *thread)))
                .collect();
            scored.sort_by_key(|(score, _)| *score);
            scored.into_iter().map(|(_, thread)| row(thread, now_ms)).collect()
        };
        let rows: Vec<Row> = rows;
        if rows.is_empty() && (archived || !query.is_empty()) {
            continue;
        }
        result.push(Group {
            project_id: project.project.id.clone(),
            title: project.project.title.clone(),
            rows,
        });
    }
    result
}

/// Preserve the shell's pin, settle and snooze ordering. In shelf mode a
/// completed turn returns to the inbox by its return time, and active work
/// is ordered by the latest send, as in client-runtime/state/threadInbox.ts.
pub(crate) fn arrange(rows: &mut [Row], working_shelf: bool, folder_mode: bool) {
    if !working_shelf || folder_mode {
        for row in rows.iter_mut() {
            if row.shelf == Shelf::Working {
                row.shelf = Shelf::Inbox;
            }
        }
    }
    rows.sort_by_key(|row| {
        let time = match row.shelf {
            Shelf::Working => row.sent_at,
            Shelf::Inbox if folder_mode => row.sent_at,
            Shelf::Inbox if working_shelf => row.returned_at,
            _ => 0,
        };
        (row.shelf, std::cmp::Reverse(time))
    });
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MenuAction {
    Pin,
    Unpin,
    MarkUnread,
    Settle,
    Unsettle,
    Snooze(Preset),
    SnoozeCustom,
    Unsnooze,
    Archive,
    Unarchive,
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuItem {
    pub(crate) label: String,
    pub(crate) hint: String,
    pub(crate) action: MenuAction,
    pub(crate) destructive: bool,
}

fn item(label: &str, action: MenuAction) -> MenuItem {
    MenuItem {
        label: label.to_owned(),
        hint: String::new(),
        action,
        destructive: false,
    }
}

/// The context menu of a thread row, in the original's order: pin, unread, snooze, archive, delete.
pub(crate) fn thread_menu(row: &Row, presets: &[Preset]) -> Vec<MenuItem> {
    let mut items = Vec::new();
    if !row.archived {
        items.push(if row.pinned {
            item("Unpin", MenuAction::Unpin)
        } else {
            item("Pin", MenuAction::Pin)
        });
        items.push(item("Mark unread", MenuAction::MarkUnread));
        items.push(if row.settled {
            item("Move to inbox", MenuAction::Unsettle)
        } else {
            item("Settle", MenuAction::Settle)
        });
        if row.snoozed.is_some() {
            items.push(item("Unsnooze", MenuAction::Unsnooze));
        } else {
            items.extend(presets.iter().map(|preset| MenuItem {
                label: format!("Snooze: {}", preset.label),
                hint: preset.when_label.clone(),
                action: MenuAction::Snooze(preset.clone()),
                destructive: false,
            }));
            items.push(item("Snooze: Custom…", MenuAction::SnoozeCustom));
        }
        items.push(item("Archive", MenuAction::Archive));
    } else {
        items.push(item("Unarchive", MenuAction::Unarchive));
    }
    items.push(MenuItem {
        destructive: true,
        ..item("Delete", MenuAction::Delete)
    });
    items
}

/// The custom snooze field takes "90m", "2h", "1d" or "2026-03-12 09:30".
pub(crate) fn parse_custom_snooze(text: &str, clock: Clock) -> Option<i64> {
    let text = text.trim();
    if let Some((date, time)) = text.split_once(' ') {
        return snooze::resolve_custom(
            snooze::CustomSnooze::Date { date: date.trim(), time: time.trim() },
            clock,
        );
    }
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (amount, unit) = text.split_at(split);
    let unit = match unit {
        "m" | "min" | "minutes" => DurationUnit::Minutes,
        "h" | "hr" | "hours" => DurationUnit::Hours,
        "d" | "days" => DurationUnit::Days,
        _ => return None,
    };
    snooze::resolve_custom(snooze::CustomSnooze::Duration { amount, unit }, clock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(threads: Vec<serde_json::Value>, archived: Vec<serde_json::Value>) -> ShellModel {
        let mut model = ShellModel::default();
        model.apply(&json!({"kind": "snapshot", "snapshot": {
            "snapshotSequence": 1,
            "projects": [
                {"id": "p1", "title": "Alpha", "workspaceRoot": "/a", "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z", "pinnedAt": null, "archivedAt": null},
                {"id": "p2", "title": "Beta", "workspaceRoot": "/b", "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z", "pinnedAt": null, "archivedAt": null}
            ],
            "threads": threads,
            "archivedThreads": archived
        }}));
        model
    }

    fn thread(id: &str, project: &str, title: &str) -> serde_json::Value {
        json!({"id": id, "projectId": project, "title": title, "status": "idle", "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-02T00:00:00.000Z", "pinnedAt": null, "archivedAt": null, "settledOverride": null, "snoozedUntil": null, "pendingRuntimeRequest": null})
    }

    const NOW: i64 = 1_773_223_200_000;

    #[test]
    fn a_query_keeps_matching_threads_best_first_and_whole_matching_projects() {
        let model = model(
            vec![
                thread("t1", "p1", "Fix the parser"),
                thread("t2", "p1", "Parse errors"),
                thread("t3", "p2", "Unrelated"),
            ],
            vec![],
        );
        let found = groups(&model, "pars", false, NOW);
        assert_eq!(found.len(), 1);
        let titles: Vec<_> = found[0].rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["Parse errors", "Fix the parser"]);
        let by_project = groups(&model, "beta", false, NOW);
        assert_eq!(by_project[0].rows.len(), 1);
        assert_eq!(groups(&model, "", false, NOW).len(), 2);
    }

    #[test]
    fn the_archived_list_has_only_archived_threads() {
        let mut gone = thread("t9", "p1", "Old work");
        gone["archivedAt"] = json!("2026-01-03T00:00:00.000Z");
        let model = model(vec![thread("t1", "p1", "Live")], vec![gone]);
        let archived = groups(&model, "", true, NOW);
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].rows[0].id, "t9");
        assert!(archived[0].rows[0].archived);
    }

    #[test]
    fn status_pills_follow_the_original_priority() {
        let model = model(vec![], vec![]);
        let _ = model;
        let mut value = thread("t1", "p1", "One");
        value["status"] = json!("running");
        assert_eq!(status_pill(&ThreadEntry::from_value(&value).unwrap()).unwrap().label, "Working");
        value["pendingRuntimeRequest"] = json!({"kind": "user_input"});
        assert_eq!(
            status_pill(&ThreadEntry::from_value(&value).unwrap()).unwrap().label,
            "Awaiting Input"
        );
        value["pendingRuntimeRequest"] = json!({"kind": "approval"});
        assert_eq!(
            status_pill(&ThreadEntry::from_value(&value).unwrap()).unwrap().label,
            "Pending Approval"
        );
    }

    #[test]
    fn a_snoozed_row_carries_its_wake_label_until_a_request_waits() {
        let mut value = thread("t1", "p1", "One");
        value["snoozedUntil"] = json!(snooze::format_iso(NOW + 90 * 60_000));
        let entry = ThreadEntry::from_value(&value).unwrap();
        assert_eq!(row(&entry, NOW).snoozed.as_deref(), Some("2h"));
        value["pendingRuntimeRequest"] = json!({"kind": "approval"});
        let entry = ThreadEntry::from_value(&value).unwrap();
        assert_eq!(row(&entry, NOW).snoozed, None);
    }

    #[test]
    fn requests_leave_the_working_shelf_and_settled_threads_can_return() {
        let mut active = thread("a", "p1", "Active");
        active["status"] = json!("running");
        let mut pending = thread("b", "p1", "Waiting");
        pending["status"] = json!("running");
        pending["pendingRuntimeRequest"] = json!({"kind":"approval"});
        let mut done = thread("c", "p1", "Done");
        done["settledOverride"] = json!("settled");
        let shell = model(vec![active, pending, done], vec![]);
        let mut projects = groups(&shell, "", false, NOW);
        let rows = &mut projects.iter_mut().find(|g| g.project_id == "p1").unwrap().rows;
        arrange(rows, true, false);
        assert_eq!(rows.iter().map(|r| r.shelf).collect::<Vec<_>>(), [Shelf::Inbox, Shelf::Working, Shelf::Settled]);
        assert!(thread_menu(&rows[2], &[]).iter().any(|item| item.action == MenuAction::Unsettle));
        arrange(rows, false, false);
        assert_eq!(rows[1].shelf, Shelf::Inbox);
    }

    #[test]
    fn the_menu_offers_what_applies() {
        let clock = Clock { now_ms: NOW, offset_minutes: 0 };
        let presets = snooze::resolve_presets(&snooze::DEFAULT_PRESETS, clock);
        let plain = Row {
            pin_order_key: None,
            id: "t".into(),
            title: "T".into(),
            settled: false,
            shelf: Shelf::Inbox,
            activity: String::new(),
            branch: None,
            sent_at: 0,
            returned_at: 0,
            pinned: false,
            archived: false,
            pill: None,
            snoozed: None,
        };
        let labels = |row: &Row| -> Vec<String> {
            thread_menu(row, &presets).into_iter().map(|i| i.label).collect()
        };
        let menu = labels(&plain);
        assert_eq!(menu[..2], ["Pin", "Mark unread"]);
        assert!(menu.contains(&"Snooze: Indefinitely".to_owned()));
        assert!(menu.contains(&"Snooze: Custom…".to_owned()));
        assert_eq!(menu.last().unwrap(), "Delete");
        let snoozed = Row { snoozed: Some("1h".into()), pinned: true, ..plain.clone() };
        let menu = labels(&snoozed);
        assert!(menu.contains(&"Unpin".to_owned()) && menu.contains(&"Unsnooze".to_owned()));
        assert!(!menu.iter().any(|label| label.starts_with("Snooze")));
        let archived = Row { archived: true, ..plain };
        assert_eq!(labels(&archived), ["Unarchive", "Delete"]);
    }

    #[test]
    fn custom_snooze_text_accepts_durations_and_dates() {
        let clock = Clock { now_ms: NOW, offset_minutes: 0 };
        assert_eq!(parse_custom_snooze("90m", clock), Some(NOW + 90 * 60_000));
        assert_eq!(parse_custom_snooze("2h", clock), Some(NOW + 120 * 60_000));
        assert_eq!(parse_custom_snooze("1.5d", clock), Some(NOW + 36 * 3_600_000));
        assert_eq!(parse_custom_snooze("soon", clock), None);
        assert_eq!(parse_custom_snooze("0m", clock), None);
        let wake = parse_custom_snooze("2026-03-12 09:30", clock).unwrap();
        assert_eq!(snooze::format_iso(wake), "2026-03-12T09:30:00.000Z");
        assert_eq!(parse_custom_snooze("2020-03-12 09:30", clock), None);
    }
}
