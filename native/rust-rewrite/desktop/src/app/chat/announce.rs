//! Status changes in threads other than the open one.
//!
//! Ports `backgroundThreadAnnouncement.ts`. The web client speaks these through
//! a live region; a desktop shell without one shows them as toasts instead, so
//! each announcement keeps its thread to open on click.

use std::collections::HashMap;

use serde_json::Value;

use super::time::parse_iso_ms;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Request {
    Approval,
    Input,
}

impl Request {
    fn text(self) -> &'static str {
        match self {
            Self::Approval => "Needs approval",
            Self::Input => "Needs your input",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Snapshot {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) request: Option<Request>,
    pub(crate) request_id: Option<String>,
    pub(crate) run_id: Option<String>,
    pub(crate) run_status: Option<String>,
    pub(crate) active_run_id: Option<String>,
    pub(crate) snoozed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    request: Option<Request>,
    request_id: Option<String>,
    settled_run_id: Option<String>,
}

pub(crate) type Memory = HashMap<String, Entry>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Announcement {
    pub(crate) key: String,
    pub(crate) status: &'static str,
    pub(crate) title: String,
}

fn outcome(status: Option<&str>) -> Option<&'static str> {
    match status? {
        "completed" => Some("Done"),
        "failed" => Some("Failed"),
        "interrupted" | "cancelled" => Some("Stopped"),
        _ => None,
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// A thread's shell as the announcer sees it; archived threads stay out.
pub(crate) fn snapshot(raw: &Value, now_ms: i64) -> Option<Snapshot> {
    if text(raw, "archivedAt").is_some() {
        return None;
    }
    let pending = raw.get("pendingRuntimeRequest").filter(|request| !request.is_null());
    let (request, request_id) = match pending {
        Some(request) => (
            Some(match request.get("kind").and_then(Value::as_str) {
                Some("user_input") => Request::Input,
                _ => Request::Approval,
            }),
            text(request, "id"),
        ),
        None => (None, None),
    };
    let holds_completion = raw.get("latestRunStopRequested").and_then(Value::as_bool) == Some(true)
        || raw
            .get("pendingBackgroundTasks")
            .and_then(Value::as_array)
            .is_some_and(|tasks| {
                tasks.iter().any(|task| {
                    task.get("awaited").and_then(Value::as_bool) == Some(true)
                        || matches!(task.get("kind").and_then(Value::as_str), Some("subagent" | "background_task"))
                })
            });
    let status = text(raw, "status");
    let run_status = match status.as_deref() {
        Some("completed") if holds_completion => None,
        _ => status.filter(|status| status != "idle"),
    };
    let snoozed = text(raw, "snoozedUntil")
        .and_then(|until| parse_iso_ms(&until))
        .is_some_and(|until| until > now_ms);
    Some(Snapshot {
        key: text(raw, "id")?,
        title: text(raw, "title")?,
        request,
        request_id,
        run_id: text(raw, "latestRunId"),
        run_status,
        active_run_id: text(raw, "activeRunId"),
        snoozed,
    })
}

/// The first sighting of a thread only sets a silent baseline, so opening the
/// app or reconnecting does not announce every thread.
pub(crate) fn next(previous: &Memory, threads: &[Snapshot], open: Option<&str>) -> (Memory, Vec<Announcement>) {
    let mut memory = Memory::new();
    let mut announcements = Vec::new();
    for thread in threads {
        let before = previous.get(&thread.key);
        let ended = outcome(thread.run_status.as_deref());
        let settled = ended.is_some() || thread.run_status.as_deref() == Some("rolled_back");
        memory.insert(
            thread.key.clone(),
            Entry {
                request: thread.request,
                request_id: thread.request_id.clone(),
                settled_run_id: if settled {
                    thread.run_id.clone()
                } else {
                    before.and_then(|entry| entry.settled_run_id.clone())
                },
            },
        );
        let Some(before) = before else { continue };
        if open == Some(thread.key.as_str()) || thread.snoozed {
            continue;
        }
        if let Some(request) = thread.request
            && (Some(request) != before.request || thread.request_id != before.request_id)
        {
            announcements.push(Announcement { key: thread.key.clone(), status: request.text(), title: thread.title.clone() });
        }
        let another_run_working = thread.active_run_id.is_some() && thread.active_run_id != thread.run_id;
        if let Some(status) = ended
            && thread.run_id != before.settled_run_id
            && !another_run_working
        {
            announcements.push(Announcement { key: thread.key.clone(), status, title: thread.title.clone() });
        }
    }
    (memory, announcements)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn thread(key: &str) -> Snapshot {
        Snapshot {
            key: key.into(),
            title: format!("Thread {key}"),
            request: None,
            request_id: None,
            run_id: Some("r1".into()),
            run_status: Some("running".into()),
            active_run_id: Some("r1".into()),
            snoozed: false,
        }
    }

    fn said(announcements: &[Announcement]) -> Vec<String> {
        announcements.iter().map(|a| format!("{}: {}", a.status, a.title)).collect()
    }

    #[test]
    fn the_first_sighting_is_a_silent_baseline() {
        let mut done = thread("a");
        done.run_status = Some("completed".into());
        let (memory, announced) = next(&Memory::new(), &[done.clone()], None);
        assert!(announced.is_empty());
        let (_, announced) = next(&memory, &[done], None);
        assert!(announced.is_empty());
    }

    #[test]
    fn a_background_run_ending_is_announced_once() {
        let (memory, _) = next(&Memory::new(), &[thread("a")], None);
        let mut done = thread("a");
        done.run_status = Some("completed".into());
        done.active_run_id = None;
        let (memory, announced) = next(&memory, &[done.clone()], None);
        assert_eq!(said(&announced), ["Done: Thread a"]);
        let (_, again) = next(&memory, &[done], None);
        assert!(again.is_empty());
    }

    #[test]
    fn outcomes_read_done_failed_and_stopped() {
        for (status, word) in [("completed", "Done"), ("failed", "Failed"), ("interrupted", "Stopped"), ("cancelled", "Stopped")] {
            let (memory, _) = next(&Memory::new(), &[thread("a")], None);
            let mut ended = thread("a");
            ended.run_status = Some(status.into());
            ended.active_run_id = None;
            assert_eq!(said(&next(&memory, &[ended], None).1), [format!("{word}: Thread a")]);
        }
    }

    #[test]
    fn requests_announce_when_new_or_changed() {
        let (memory, _) = next(&Memory::new(), &[thread("a")], None);
        let mut asking = thread("a");
        asking.request = Some(Request::Approval);
        asking.request_id = Some("q1".into());
        let (memory, announced) = next(&memory, &[asking.clone()], None);
        assert_eq!(said(&announced), ["Needs approval: Thread a"]);
        assert!(next(&memory, &[asking.clone()], None).1.is_empty());
        asking.request = Some(Request::Input);
        asking.request_id = Some("q2".into());
        assert_eq!(said(&next(&memory, &[asking], None).1), ["Needs your input: Thread a"]);
    }

    #[test]
    fn the_open_thread_and_snoozed_threads_stay_quiet() {
        let (memory, _) = next(&Memory::new(), &[thread("a"), thread("b")], None);
        let mut a = thread("a");
        a.run_status = Some("completed".into());
        a.active_run_id = None;
        let mut b = a.clone();
        b.key = "b".into();
        b.snoozed = true;
        assert!(next(&memory, &[a.clone(), b], Some("a")).1.is_empty());
        let (after, _) = next(&memory, &[a], Some("a"));
        assert_eq!(after["a"].settled_run_id.as_deref(), Some("r1"));
    }

    #[test]
    fn a_queued_run_ending_while_another_works_is_not_the_thread_finishing() {
        let (memory, _) = next(&Memory::new(), &[thread("a")], None);
        let mut cancelled = thread("a");
        cancelled.run_id = Some("r2".into());
        cancelled.run_status = Some("cancelled".into());
        cancelled.active_run_id = Some("r1".into());
        assert!(next(&memory, &[cancelled], None).1.is_empty());
    }

    #[test]
    fn shells_map_to_snapshots() {
        let raw = json!({
            "id": "t1", "title": "Fix it", "status": "completed", "latestRunId": "r9",
            "activeRunId": null, "pendingRuntimeRequest": {"id": "q", "kind": "user_input"},
            "snoozedUntil": "2099-01-01T00:00:00.000Z", "pendingBackgroundTasks": []
        });
        let snap = snapshot(&raw, 1_700_000_000_000).unwrap();
        assert_eq!(snap.request, Some(Request::Input));
        assert_eq!(snap.request_id.as_deref(), Some("q"));
        assert_eq!(snap.run_status.as_deref(), Some("completed"));
        assert!(snap.snoozed);
        assert_eq!(snapshot(&json!({"id": "t", "title": "x", "archivedAt": "2026-01-01T00:00:00.000Z"}), 0), None);
    }

    #[test]
    fn stop_requests_and_awaited_work_hold_back_done() {
        let mut raw = json!({"id": "t", "title": "x", "status": "completed", "latestRunStopRequested": true});
        assert_eq!(snapshot(&raw, 0).unwrap().run_status, None);
        raw["latestRunStopRequested"] = json!(false);
        raw["pendingBackgroundTasks"] = json!([{"kind": "subagent"}]);
        assert_eq!(snapshot(&raw, 0).unwrap().run_status, None);
        raw["pendingBackgroundTasks"] = json!([{"kind": "command"}]);
        assert_eq!(snapshot(&raw, 0).unwrap().run_status.as_deref(), Some("completed"));
        raw["pendingBackgroundTasks"] = json!([{"kind": "command", "awaited": true}]);
        assert_eq!(snapshot(&raw, 0).unwrap().run_status, None);
    }
}
