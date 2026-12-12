//! The sidebar's data: the server's shell stream folded into projects and
//! threads.
//!
//! `orchestration.subscribeShell` sends a `snapshot` of every project and
//! thread shell, then `project.updated`, `thread.updated`, `thread.patched`
//! and `*.removed` items as commands commit (the original's
//! `OrchestrationV2ShellStreamItem`). Each thread keeps the whole shell JSON
//! next to the fields the sidebar reads, so a screen that needs another field
//! does not need another reducer.

use serde_json::Value;

use crate::app::logic::pin_order::compare_pinned;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProjectEntry {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) workspace_root: String,
    pub(crate) default_model_selection: Option<Value>,
    pub(crate) default_env_mode: Option<String>,
    pub(crate) auto_pull: bool,
    pub(crate) pinned_at: Option<String>,
    pub(crate) archived_at: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ThreadEntry {
    pub(crate) id: String,
    pub(crate) project_id: String,
    pub(crate) title: String,
    /// The shell's `status`: idle, starting, running, waiting, error, and so on.
    pub(crate) status: String,
    pub(crate) pinned_at: Option<String>,
    pub(crate) pin_order_key: Option<String>,
    pub(crate) archived_at: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) settled: bool,
    pub(crate) snoozed_until: Option<String>,
    pub(crate) has_pending_request: bool,
    pub(crate) raw: Value,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

impl ProjectEntry {
    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            id: text(value, "id")?,
            title: text(value, "title")?,
            workspace_root: text(value, "workspaceRoot").unwrap_or_default(),
            default_env_mode: text(value, "defaultThreadEnvMode"),
            auto_pull: value["autoPull"] == true,
            default_model_selection: value
                .get("defaultModelSelection")
                .filter(|selection| !selection.is_null())
                .cloned(),
            pinned_at: text(value, "pinnedAt"),
            archived_at: text(value, "archivedAt"),
            created_at: text(value, "createdAt").unwrap_or_default(),
            updated_at: text(value, "updatedAt").unwrap_or_default(),
        })
    }
}

impl ThreadEntry {
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            id: text(value, "id")?,
            project_id: text(value, "projectId")?,
            title: text(value, "title").unwrap_or_default(),
            status: text(value, "status").unwrap_or_else(|| "idle".into()),
            pinned_at: text(value, "pinnedAt"),
            pin_order_key: text(value, "pinOrderKey"),
            archived_at: text(value, "archivedAt"),
            created_at: text(value, "createdAt").unwrap_or_default(),
            updated_at: text(value, "updatedAt").unwrap_or_default(),
            settled: value.get("settledOverride").and_then(Value::as_str) == Some("settled"),
            snoozed_until: text(value, "snoozedUntil"),
            has_pending_request: value
                .get("pendingRuntimeRequest")
                .is_some_and(|request| !request.is_null()),
            raw: value.clone(),
        })
    }

    pub(crate) fn is_pinned(&self) -> bool {
        self.pinned_at.is_some()
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(self.status.as_str(), "starting" | "running" | "waiting")
    }
}

/// What applying one stream item did, so the caller knows whether to repaint
/// or to open a fresh subscription.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShellUpdate {
    Changed,
    Unchanged,
    /// The server cannot replay from our cursor: subscribe again from scratch.
    Resubscribe,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ShellModel {
    pub(crate) sequence: u64,
    /// The snapshot was followed by the server's `synchronized` marker.
    pub(crate) synchronized: bool,
    projects: Vec<ProjectEntry>,
    threads: Vec<ThreadEntry>,
    archived: Vec<ThreadEntry>,
}

/// One project in the sidebar with its visible threads in display order.
pub(crate) struct SidebarProject<'a> {
    pub(crate) project: &'a ProjectEntry,
    pub(crate) threads: Vec<&'a ThreadEntry>,
}

impl ShellModel {
    pub(crate) fn projects(&self) -> &[ProjectEntry] {
        &self.projects
    }

    pub(crate) fn threads(&self) -> &[ThreadEntry] {
        &self.threads
    }

    pub(crate) fn archived_threads(&self) -> &[ThreadEntry] {
        &self.archived
    }

    pub(crate) fn thread(&self, id: &str) -> Option<&ThreadEntry> {
        self.threads
            .iter()
            .chain(&self.archived)
            .find(|thread| thread.id == id)
    }

    pub(crate) fn project(&self, id: &str) -> Option<&ProjectEntry> {
        self.projects.iter().find(|project| project.id == id)
    }

    /// Forget everything but the cursor: the connection dropped and the next
    /// subscription starts with a new snapshot.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Projects with pinned ones first, then the one with the latest thread
    /// activity; threads pinned first, then newest. Archived projects and
    /// threads leave the list, as in the original sidebar.
    pub(crate) fn sidebar(&self) -> Vec<SidebarProject<'_>> {
        self.sidebar_at(crate::app::logic::snooze::system_clock().now_ms)
    }

    /// Within a project the sections run pinned, active, snoozed, settled, each in the
    /// original's order (`thread_sections`).
    pub(crate) fn sidebar_at(&self, now_ms: i64) -> Vec<SidebarProject<'_>> {
        use crate::app::logic::{
            snooze::effective_snoozed,
            thread_sections::{Section, section, sort_active, sort_settled, sort_snoozed},
        };
        let mut groups: Vec<SidebarProject<'_>> = self
            .projects
            .iter()
            .filter(|project| project.archived_at.is_none())
            .map(|project| {
                let mut shelves: [Vec<&ThreadEntry>; 4] = Default::default();
                for thread in self.threads.iter().filter(|thread| thread.project_id == project.id) {
                    let snoozed = effective_snoozed(
                        thread.snoozed_until.as_deref(),
                        thread.has_pending_request,
                        now_ms,
                    );
                    let slot = match section(snoozed, thread.settled, thread.is_pinned()) {
                        Section::Pinned => 0,
                        Section::Active => 1,
                        Section::Snoozed => 2,
                        Section::Settled => 3,
                    };
                    shelves[slot].push(thread);
                }
                let [mut pinned, mut active, mut snoozed, mut settled] = shelves;
                pinned.sort_by(|a, b| {
                    compare_pinned(
                        (&a.id, a.pin_order_key.as_deref(), &a.created_at),
                        (&b.id, b.pin_order_key.as_deref(), &b.created_at),
                    )
                });
                let sorted = |threads: &mut Vec<&ThreadEntry>, sort: fn(&mut [&Value])| {
                    let mut raws: Vec<&Value> = threads.iter().map(|thread| &thread.raw).collect();
                    sort(&mut raws);
                    let rank = |thread: &&ThreadEntry| {
                        raws.iter().position(|raw| std::ptr::eq(*raw, &thread.raw)).unwrap_or(usize::MAX)
                    };
                    threads.sort_by_key(rank);
                };
                sorted(&mut active, sort_active);
                sorted(&mut snoozed, sort_snoozed);
                sorted(&mut settled, sort_settled);
                let threads: Vec<&ThreadEntry> =
                    pinned.into_iter().chain(active).chain(snoozed).chain(settled).collect();
                SidebarProject { project, threads }
            })
            .collect();
        let activity = |group: &SidebarProject<'_>| {
            group
                .threads
                .iter()
                .map(|thread| thread.updated_at.as_str())
                .max()
                .unwrap_or(group.project.updated_at.as_str())
                .to_owned()
        };
        groups.sort_by(|a, b| {
            b.project
                .pinned_at
                .is_some()
                .cmp(&a.project.pinned_at.is_some())
                .then_with(|| activity(b).cmp(&activity(a)))
                .then_with(|| a.project.id.cmp(&b.project.id))
        });
        groups
    }

    fn upsert_thread(list: &mut Vec<ThreadEntry>, entry: ThreadEntry) {
        match list.iter_mut().find(|existing| existing.id == entry.id) {
            Some(existing) => *existing = entry,
            None => list.push(entry),
        }
    }

    fn list_for(&mut self, location: &str) -> Option<&mut Vec<ThreadEntry>> {
        match location {
            "active" => Some(&mut self.threads),
            "archive" => Some(&mut self.archived),
            _ => None,
        }
    }

    fn note_sequence(&mut self, item: &Value) {
        if let Some(sequence) = item.get("sequence").and_then(Value::as_u64) {
            self.sequence = self.sequence.max(sequence);
        }
    }

    /// Fold one `OrchestrationV2ShellStreamItem` into the model.
    pub(crate) fn apply(&mut self, item: &Value) -> ShellUpdate {
        let Some(kind) = item.get("kind").and_then(Value::as_str) else {
            return ShellUpdate::Unchanged;
        };
        let update = match kind {
            "snapshot" => {
                let Some(snapshot) = item.get("snapshot") else {
                    return ShellUpdate::Unchanged;
                };
                let rows = |key: &str| -> Vec<&Value> {
                    snapshot
                        .get(key)
                        .and_then(Value::as_array)
                        .map(|rows| rows.iter().collect())
                        .unwrap_or_default()
                };
                self.projects = rows("projects")
                    .into_iter()
                    .filter_map(ProjectEntry::from_value)
                    .collect();
                self.threads = rows("threads")
                    .into_iter()
                    .filter_map(ThreadEntry::from_value)
                    .collect();
                self.archived = rows("archivedThreads")
                    .into_iter()
                    .filter_map(ThreadEntry::from_value)
                    .collect();
                self.sequence = snapshot
                    .get("snapshotSequence")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                self.synchronized = false;
                ShellUpdate::Changed
            }
            "synchronized" => {
                let changed = !self.synchronized;
                self.synchronized = true;
                if changed {
                    ShellUpdate::Changed
                } else {
                    ShellUpdate::Unchanged
                }
            }
            "cursor" => {
                self.note_sequence(item);
                ShellUpdate::Unchanged
            }
            "snapshot-required" => return ShellUpdate::Resubscribe,
            "project.updated" => match item.get("project").and_then(ProjectEntry::from_value) {
                Some(entry) => {
                    match self.projects.iter_mut().find(|row| row.id == entry.id) {
                        Some(existing) => *existing = entry,
                        None => self.projects.push(entry),
                    }
                    ShellUpdate::Changed
                }
                None => ShellUpdate::Unchanged,
            },
            "project.removed" => {
                let id = item.get("projectId").and_then(Value::as_str);
                let before = self.projects.len();
                self.projects
                    .retain(|project| Some(project.id.as_str()) != id);
                if before == self.projects.len() {
                    ShellUpdate::Unchanged
                } else {
                    ShellUpdate::Changed
                }
            }
            "thread.updated" => {
                let location = item.get("location").and_then(Value::as_str).unwrap_or("");
                match item.get("thread").and_then(ThreadEntry::from_value) {
                    Some(entry) if self.list_for(location).is_some() => {
                        let other = if location == "active" {
                            &mut self.archived
                        } else {
                            &mut self.threads
                        };
                        other.retain(|thread| thread.id != entry.id);
                        let list = self.list_for(location).expect("checked above");
                        Self::upsert_thread(list, entry);
                        ShellUpdate::Changed
                    }
                    _ => ShellUpdate::Unchanged,
                }
            }
            "thread.patched" => {
                let location = item.get("location").and_then(Value::as_str).unwrap_or("");
                let id = item.get("threadId").and_then(Value::as_str);
                let patch = item.get("patch").and_then(Value::as_object);
                match (self.list_for(location), id, patch) {
                    (Some(list), Some(id), Some(patch)) => {
                        match list.iter_mut().find(|thread| thread.id == id) {
                            Some(existing) => {
                                let mut merged = existing.raw.clone();
                                if let Some(object) = merged.as_object_mut() {
                                    for (key, value) in patch {
                                        object.insert(key.clone(), value.clone());
                                    }
                                }
                                match ThreadEntry::from_value(&merged) {
                                    Some(entry) => {
                                        *existing = entry;
                                        ShellUpdate::Changed
                                    }
                                    None => ShellUpdate::Unchanged,
                                }
                            }
                            // A patch for a shell never sent: the next snapshot repairs it.
                            None => ShellUpdate::Unchanged,
                        }
                    }
                    _ => ShellUpdate::Unchanged,
                }
            }
            "thread.removed" => {
                let location = item.get("location").and_then(Value::as_str).unwrap_or("");
                let id = item.get("threadId").and_then(Value::as_str);
                match self.list_for(location) {
                    Some(list) => {
                        let before = list.len();
                        list.retain(|thread| Some(thread.id.as_str()) != id);
                        if before == list.len() {
                            ShellUpdate::Unchanged
                        } else {
                            ShellUpdate::Changed
                        }
                    }
                    None => ShellUpdate::Unchanged,
                }
            }
            _ => ShellUpdate::Unchanged,
        };
        self.note_sequence(item);
        update
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn project(id: &str, title: &str) -> Value {
        json!({"id": id, "title": title, "workspaceRoot": "/w", "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z", "pinnedAt": null, "archivedAt": null})
    }

    fn thread(id: &str, project: &str, title: &str, updated: &str) -> Value {
        json!({"id": id, "projectId": project, "title": title, "status": "idle", "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": updated, "pinnedAt": null, "archivedAt": null, "settledOverride": null, "snoozedUntil": null, "pendingRuntimeRequest": null})
    }

    fn snapshot(threads: Vec<Value>, archived: Vec<Value>) -> Value {
        json!({"kind": "snapshot", "snapshot": {"snapshotSequence": 7, "projects": [project("p1", "Alpha"), project("p2", "Beta")], "threads": threads, "archivedThreads": archived}})
    }

    #[test]
    fn a_snapshot_replaces_everything_and_the_marker_flips_synchronized_once() {
        let mut model = ShellModel::default();
        assert_eq!(
            model.apply(&snapshot(
                vec![thread("t1", "p1", "One", "2026-01-02T00:00:00.000Z")],
                vec![thread("t9", "p1", "Old", "2026-01-01T00:00:00.000Z")],
            )),
            ShellUpdate::Changed
        );
        assert_eq!(model.sequence, 7);
        assert_eq!(model.projects().len(), 2);
        assert_eq!(model.threads().len(), 1);
        assert_eq!(model.archived_threads().len(), 1);
        assert!(!model.synchronized);
        assert_eq!(
            model.apply(&json!({"kind": "synchronized"})),
            ShellUpdate::Changed
        );
        assert_eq!(
            model.apply(&json!({"kind": "synchronized"})),
            ShellUpdate::Unchanged
        );
        assert!(model.synchronized);
        model.apply(&snapshot(vec![], vec![]));
        assert!(model.threads().is_empty());
        assert!(!model.synchronized);
    }

    #[test]
    fn thread_updates_move_a_thread_between_active_and_archive() {
        let mut model = ShellModel::default();
        model.apply(&snapshot(
            vec![thread("t1", "p1", "One", "2026-01-02T00:00:00.000Z")],
            vec![],
        ));
        let mut archived = thread("t1", "p1", "One", "2026-01-03T00:00:00.000Z");
        archived["archivedAt"] = json!("2026-01-03T00:00:00.000Z");
        model.apply(&json!({"kind": "thread.updated", "sequence": 8, "location": "archive", "thread": archived}));
        assert!(model.threads().is_empty());
        assert_eq!(model.archived_threads()[0].id, "t1");
        assert_eq!(model.sequence, 8);
        let restored = thread("t1", "p1", "One", "2026-01-04T00:00:00.000Z");
        model.apply(&json!({"kind": "thread.updated", "sequence": 9, "location": "active", "thread": restored}));
        assert!(model.archived_threads().is_empty());
        assert_eq!(model.threads().len(), 1);
    }

    #[test]
    fn a_patch_merges_into_the_shell_and_a_removal_drops_it() {
        let mut model = ShellModel::default();
        model.apply(&snapshot(
            vec![thread("t1", "p1", "One", "2026-01-02T00:00:00.000Z")],
            vec![],
        ));
        let update = model.apply(&json!({"kind": "thread.patched", "sequence": 8, "location": "active", "threadId": "t1", "patch": {"title": "Renamed", "status": "running", "pinnedAt": "2026-01-05T00:00:00.000Z"}}));
        assert_eq!(update, ShellUpdate::Changed);
        let row = model.thread("t1").unwrap();
        assert_eq!(row.title, "Renamed");
        assert!(row.is_running() && row.is_pinned());
        assert_eq!(row.raw["projectId"], "p1");
        assert_eq!(
            model.apply(&json!({"kind": "thread.patched", "sequence": 9, "location": "active", "threadId": "missing", "patch": {"title": "x"}})),
            ShellUpdate::Unchanged
        );
        assert_eq!(
            model.apply(&json!({"kind": "thread.removed", "sequence": 10, "location": "active", "threadId": "t1"})),
            ShellUpdate::Changed
        );
        assert!(model.thread("t1").is_none());
        assert_eq!(model.sequence, 10);
    }

    #[test]
    fn projects_arrive_and_leave_and_snapshot_required_asks_for_a_new_subscription() {
        let mut model = ShellModel::default();
        model.apply(&snapshot(vec![], vec![]));
        model.apply(
            &json!({"kind": "project.updated", "sequence": 8, "project": project("p3", "Gamma")}),
        );
        assert_eq!(model.projects().len(), 3);
        model.apply(
            &json!({"kind": "project.updated", "sequence": 9, "project": project("p3", "Gamma 2")}),
        );
        assert_eq!(model.project("p3").unwrap().title, "Gamma 2");
        model.apply(&json!({"kind": "project.removed", "sequence": 10, "projectId": "p3"}));
        assert!(model.project("p3").is_none());
        assert_eq!(
            model.apply(&json!({"kind": "snapshot-required"})),
            ShellUpdate::Resubscribe
        );
    }

    #[test]
    fn pinned_threads_follow_their_order_keys() {
        let mut model = ShellModel::default();
        let keyed = |id: &str, key: Option<&str>, created: &str| {
            let mut value = thread(id, "p1", id, "2026-01-01T00:00:00.000Z");
            value["pinnedAt"] = json!("2026-01-01T00:00:00.000Z");
            value["pinOrderKey"] = json!(key);
            value["createdAt"] = json!(created);
            value
        };
        let threads = vec![
            keyed("a", Some("m"), "2026-01-01T00:00:00.000Z"),
            keyed("b", None, "2026-01-03T00:00:00.000Z"),
            keyed("c", Some("b"), "2026-01-02T00:00:00.000Z"),
            keyed("d", None, "2026-01-04T00:00:00.000Z"),
        ];
        model.apply(&json!({"kind": "snapshot", "snapshot": {"snapshotSequence": 2, "projects": [project("p1", "P")], "threads": threads, "archivedThreads": []}}));
        let order: Vec<&str> = model.sidebar()[0].threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(order, ["c", "a", "d", "b"]);
    }

    #[test]
    fn the_sidebar_lists_pinned_then_newest_and_drops_archived_projects() {
        let mut model = ShellModel::default();
        let mut pinned = thread("t2", "p1", "Pinned", "2026-01-01T00:00:00.000Z");
        pinned["pinnedAt"] = json!("2026-01-01T00:00:00.000Z");
        let mut archived_project = project("p3", "Archived");
        archived_project["archivedAt"] = json!("2026-01-01T00:00:00.000Z");
        model.apply(&json!({"kind": "snapshot", "snapshot": {
            "snapshotSequence": 1,
            "projects": [project("p1", "Alpha"), project("p2", "Beta"), archived_project],
            "threads": [
                thread("t1", "p1", "Newest", "2026-01-09T00:00:00.000Z"),
                pinned,
                thread("t3", "p2", "Beta thread", "2026-02-01T00:00:00.000Z"),
            ],
            "archivedThreads": [],
        }}));
        let groups = model.sidebar();
        assert_eq!(
            groups
                .iter()
                .map(|g| g.project.id.as_str())
                .collect::<Vec<_>>(),
            ["p2", "p1"],
            "the project with the latest activity leads"
        );
        assert_eq!(
            groups[1]
                .threads
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["t2", "t1"],
            "pinned before newer"
        );
    }

    #[test]
    fn sections_run_pinned_active_snoozed_settled() {
        let thread = |id: &str, extra: Value| {
            let mut value = json!({
                "id": id, "projectId": "p", "title": id, "status": "idle",
                "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z",
                "pinnedAt": null, "archivedAt": null, "settledOverride": null, "snoozedUntil": null,
                "pendingRuntimeRequest": null,
            });
            for (key, field) in extra.as_object().unwrap() {
                value[key] = field.clone();
            }
            ThreadEntry::from_value(&value).unwrap()
        };
        let mut shell = ShellModel::default();
        shell.projects.push(ProjectEntry::from_value(&json!({
            "id": "p", "title": "P", "workspaceRoot": "/w", "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z", "archivedAt": null, "pinnedAt": null,
        })).unwrap());
        shell.threads = vec![
            thread("settled", json!({"settledOverride": "settled"})),
            thread("snoozed", json!({"snoozedUntil": "2099-01-01T00:00:00.000Z"})),
            thread("old", json!({"createdAt": "2026-01-01T00:00:00.000Z"})),
            thread("new", json!({"createdAt": "2026-06-01T00:00:00.000Z"})),
            thread("pinned", json!({"pinnedAt": "2026-02-01T00:00:00.000Z"})),
            thread("woke", json!({"snoozedUntil": "2020-01-01T00:00:00.000Z", "createdAt": "2026-03-01T00:00:00.000Z"})),
        ];
        let ids: Vec<&str> = shell.sidebar_at(1_800_000_000_000)[0].threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["pinned", "new", "woke", "old", "snoozed", "settled"]);
    }
}

#[test]
fn project_preferences_follow_the_server_and_allow_inheritance() {
    let mut value = serde_json::json!({"id":"p","title":"Repo","autoPull":true,"defaultThreadEnvMode":"worktree"});
    let project = ProjectEntry::from_value(&value).unwrap();
    assert!(project.auto_pull);
    assert_eq!(project.default_env_mode.as_deref(), Some("worktree"));
    value["defaultThreadEnvMode"] = Value::Null;
    assert!(ProjectEntry::from_value(&value).unwrap().default_env_mode.is_none());
}
