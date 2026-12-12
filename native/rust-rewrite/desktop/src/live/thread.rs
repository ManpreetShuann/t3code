//! The transcript of one thread: `orchestration.subscribeThread` folded into
//! ordered rows.
//!
//! The stream is one `snapshot` of the thread's projection (the thread record,
//! its messages, turn items and runs), a `synchronized` marker, then domain
//! `event` items and `text-delta` chunks as the thread changes (the original's
//! `OrchestrationV2ThreadStreamItem`). A turn item is the unit the original's
//! timeline renders, keyed by id and ordered by `ordinal`; user and assistant
//! messages are turn items of type `user_message` and `assistant_message`.

use std::collections::BTreeMap;

use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowKind {
    User,
    Assistant,
    Reasoning,
    Plan,
    Command,
    FileChange,
    Notice,
    Error,
    /// Any other turn item type, such as a search or a tool call.
    Activity,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TranscriptRow {
    pub(crate) id: String,
    pub(crate) kind: RowKind,
    /// The original's turn item `type`, for rows that fall under `Activity`.
    pub(crate) item_type: String,
    pub(crate) text: String,
    /// Command output or a failure's detail.
    pub(crate) detail: Option<String>,
    pub(crate) streaming: bool,
    pub(crate) status: String,
    pub(crate) ordinal: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ThreadUpdate {
    Changed,
    Unchanged,
    /// A gap in a streamed text; the caller should subscribe again.
    Resubscribe,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ThreadModel {
    pub(crate) thread_id: String,
    pub(crate) sequence: u64,
    pub(crate) has_snapshot: bool,
    pub(crate) synchronized: bool,
    pub(crate) has_more_history: bool,
    pub(crate) history_cursor: Option<String>,
    thread: Value,
    items: BTreeMap<String, Value>,
    messages: BTreeMap<String, Value>,
    runs: BTreeMap<String, Value>,
    provider_sessions: BTreeMap<String, Value>,
    provider_threads: BTreeMap<String, Value>,
    provider_turns: BTreeMap<String, Value>,
    runtime_requests: BTreeMap<String, Value>,
    checkpoints: BTreeMap<String, Value>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Keep the first `units` UTF-16 code units, the unit the original's offsets count in.
fn truncate_utf16(text: &str, units: usize) -> Option<String> {
    let mut seen = 0;
    for (index, ch) in text.char_indices() {
        if seen == units {
            return Some(text[..index].to_owned());
        }
        seen += ch.len_utf16();
        if seen > units {
            return None;
        }
    }
    (seen == units).then(|| text.to_owned())
}

fn id_of(value: &Value) -> Option<&str> {
    value.get("id").and_then(Value::as_str)
}

impl ThreadModel {
    pub(crate) fn new(thread_id: &str) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            ..Self::default()
        }
    }

    pub(crate) fn title(&self) -> Option<&str> {
        self.thread.get("title").and_then(Value::as_str)
    }

    pub(crate) fn thread(&self) -> &Value {
        &self.thread
    }

    /// The status of the run in flight, if any: `starting`, `running`, `waiting`, ...
    pub(crate) fn active_run_status(&self) -> Option<&str> {
        let active = self.thread.get("activeRunId").and_then(Value::as_str);
        self.runs
            .values()
            .filter(|run| active.is_none_or(|id| id_of(run) == Some(id)))
            .filter_map(|run| run.get("status").and_then(Value::as_str))
            .find(|status| matches!(*status, "starting" | "running" | "waiting" | "preparing"))
    }

    /// Only promote ordinary text into the same model's live provider turn.
    /// Stop may already have reached the run before its status changes.
    pub(crate) fn queue_steer_target(&self, queued_id: &str) -> Option<&str> {
        let queued = self.runs.get(queued_id)?;
        let message = self.messages.get(queued["userMessageId"].as_str()?)?;
        let run = self.runs.get(self.thread["activeRunId"].as_str()?)?;
        if run["status"] != "running" {
            return None;
        }
        let id = id_of(run)?;
        let attempt = run["activeAttemptId"].as_str()?;
        let provider = self
            .provider_threads
            .get(run["providerThreadId"].as_str()?)?;
        let session = self
            .provider_sessions
            .get(provider["providerSessionId"].as_str()?)?;
        let text = message["text"].as_str()?.trim();
        if queued["status"] != "queued"
            || queued["freshContext"] == true
            || queued.get("outputSchema").is_some()
            || queued["providerInstanceId"] != run["providerInstanceId"]
            || !message["senderThreadId"].is_null()
            || !message["scheduledTaskId"].is_null()
            || text.encode_utf16().count() > 120_000
            || !queued["steerWhenReadyRunId"].is_null()
            || queued["modelSelection"] != run["modelSelection"]
            || message["role"] != "user"
            || text.is_empty()
            || text.starts_with('/')
            || message["attachments"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
            || !message["context"].is_null()
            || matches!(session["status"].as_str(), Some("stopped" | "error"))
            || session["capabilities"]["turns"]["supportsActiveSteering"] != true
            || !self.provider_turns.values().any(|turn| {
                turn["runAttemptId"] == attempt
                    && turn["providerThreadId"] == run["providerThreadId"]
                    && turn["status"] == "running"
            })
            || self.items.values().any(|item| {
                item["runId"] == id
                    && item["type"] == "run_interrupt_request"
                    && item["status"] != "cancelled"
            })
        {
            return None;
        }
        Some(id)
    }

    pub(crate) fn runs(&self) -> impl Iterator<Item = &Value> {
        self.runs.values()
    }

    pub(crate) fn runtime_requests(&self) -> impl Iterator<Item = &Value> {
        self.runtime_requests.values()
    }

    pub(crate) fn checkpoints(&self) -> impl Iterator<Item = &Value> {
        self.checkpoints.values()
    }

    pub(crate) fn messages(&self) -> impl Iterator<Item = &Value> {
        self.messages.values()
    }

    /// The raw turn items in timeline order, for views that need more than a row's text.
    pub(crate) fn ordered_items(&self) -> Vec<&Value> {
        let mut items: Vec<&Value> = self.items.values().collect();
        items.sort_by(|a, b| {
            let ordinal = |item: &Value| item.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
            ordinal(a)
                .cmp(&ordinal(b))
                .then_with(|| id_of(a).cmp(&id_of(b)))
        });
        items
    }

    /// Add a page of older turn items fetched from the history route. Items already
    /// held win, since a live event is newer than a page read earlier.
    pub(crate) fn prepend_history(
        &mut self,
        items: &[Value],
        cursor: Option<String>,
        has_more: bool,
    ) -> bool {
        let mut changed = false;
        for item in items {
            if let Some(id) = id_of(item)
                && !self.items.contains_key(id)
            {
                self.items.insert(id.to_owned(), item.clone());
                changed = true;
            }
        }
        self.history_cursor = cursor;
        self.has_more_history = has_more;
        changed
    }

    pub(crate) fn reset(&mut self) {
        let id = std::mem::take(&mut self.thread_id);
        *self = Self::new(&id);
    }

    /// The timeline: turn items in `ordinal` order. A thread whose projection
    /// carries messages but no turn items (an older projection) falls back to
    /// its messages.
    pub(crate) fn rows(&self) -> Vec<TranscriptRow> {
        let mut rows: Vec<TranscriptRow> = if self.items.is_empty() {
            self.messages
                .values()
                .map(|message| {
                    let user = message.get("role").and_then(Value::as_str) == Some("user");
                    TranscriptRow {
                        id: id_of(message).unwrap_or_default().to_owned(),
                        kind: if user {
                            RowKind::User
                        } else {
                            RowKind::Assistant
                        },
                        item_type: if user {
                            "user_message"
                        } else {
                            "assistant_message"
                        }
                        .into(),
                        text: message
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        detail: None,
                        streaming: message
                            .get("streaming")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        status: "completed".into(),
                        ordinal: 0,
                    }
                })
                .collect()
        } else {
            self.items.values().filter_map(row_of).collect()
        };
        rows.sort_by(|a, b| a.ordinal.cmp(&b.ordinal).then_with(|| a.id.cmp(&b.id)));
        rows
    }

    fn merge_thread(&mut self, patch: &Value) {
        let Some(patch) = patch.as_object() else {
            return;
        };
        match self.thread.as_object_mut() {
            Some(thread) => {
                for (key, value) in patch {
                    thread.insert(key.clone(), value.clone());
                }
            }
            None => self.thread = Value::Object(patch.clone()),
        }
    }

    fn put_item(&mut self, item: &Value) -> bool {
        let Some(id) = id_of(item) else {
            return false;
        };
        self.items.insert(id.to_owned(), item.clone());
        true
    }

    /// Fold one `OrchestrationV2ThreadStreamItem` into the model.
    pub(crate) fn apply(&mut self, item: &Value) -> ThreadUpdate {
        let Some(kind) = item.get("kind").and_then(Value::as_str) else {
            return ThreadUpdate::Unchanged;
        };
        match kind {
            "snapshot" => {
                let Some(projection) = item.get("projection") else {
                    return ThreadUpdate::Unchanged;
                };
                self.thread = projection.get("thread").cloned().unwrap_or(Value::Null);
                self.items.clear();
                self.messages.clear();
                self.runs.clear();
                self.runtime_requests.clear();
                self.checkpoints.clear();
                let rows = |key: &str| -> Vec<Value> {
                    projection
                        .get(key)
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                };
                for (field, records) in [
                    ("providerSessions", &mut self.provider_sessions),
                    ("providerThreads", &mut self.provider_threads),
                    ("providerTurns", &mut self.provider_turns),
                ] {
                    records.clear();
                    for record in rows(field) {
                        if let Some(id) = id_of(&record) {
                            records.insert(id.to_owned(), record);
                        }
                    }
                }
                for turn_item in rows("turnItems") {
                    self.put_item(&turn_item);
                }
                for visible in rows("visibleTurnItems") {
                    if let Some(turn_item) = visible.get("item") {
                        self.put_item(turn_item);
                    }
                }
                for message in rows("messages") {
                    if let Some(id) = id_of(&message) {
                        self.messages.insert(id.to_owned(), message.clone());
                    }
                }
                for run in rows("runs") {
                    if let Some(id) = id_of(&run) {
                        self.runs.insert(id.to_owned(), run.clone());
                    }
                }
                for request in rows("runtimeRequests") {
                    if let Some(id) = id_of(&request) {
                        self.runtime_requests.insert(id.to_owned(), request.clone());
                    }
                }
                for checkpoint in rows("checkpoints") {
                    if let Some(id) = id_of(&checkpoint) {
                        self.checkpoints.insert(id.to_owned(), checkpoint.clone());
                    }
                }
                self.history_cursor = item
                    .get("historyCursor")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.sequence = item
                    .get("snapshotSequence")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                self.has_more_history = item
                    .get("hasMoreHistory")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.has_snapshot = true;
                self.synchronized = false;
                ThreadUpdate::Changed
            }
            "synchronized" => {
                let changed = !self.synchronized;
                self.synchronized = true;
                if changed {
                    ThreadUpdate::Changed
                } else {
                    ThreadUpdate::Unchanged
                }
            }
            "event" => {
                let update = self.apply_event(item.get("event").unwrap_or(&Value::Null));
                self.note_sequence(item);
                update
            }
            "text-delta" => {
                let update = self.apply_delta(item);
                self.note_sequence(item);
                update
            }
            "unknown-event" => {
                self.note_sequence(item);
                ThreadUpdate::Unchanged
            }
            _ => ThreadUpdate::Unchanged,
        }
    }

    fn note_sequence(&mut self, item: &Value) {
        if let Some(sequence) = item.get("sequence").and_then(Value::as_u64) {
            self.sequence = self.sequence.max(sequence);
        }
    }

    fn apply_event(&mut self, event: &Value) -> ThreadUpdate {
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = event.get("payload").unwrap_or(&Value::Null);
        match kind {
            "provider-session.detached" => ThreadUpdate::from(
                payload["providerSessionId"]
                    .as_str()
                    .and_then(|id| self.provider_sessions.remove(id))
                    .is_some(),
            ),
            "provider-session.attached"
            | "provider-session.updated"
            | "provider-thread.updated"
            | "provider-turn.updated" => {
                let Some(id) = id_of(payload) else {
                    return ThreadUpdate::Unchanged;
                };
                let records = match kind {
                    "provider-turn.updated" => &mut self.provider_turns,
                    "provider-thread.updated" => &mut self.provider_threads,
                    _ => &mut self.provider_sessions,
                };
                records.insert(id.to_owned(), payload.clone());
                ThreadUpdate::Changed
            }
            "turn-item.updated" => ThreadUpdate::from(self.put_item(payload)),
            "message.updated" | "message.created" => match id_of(payload) {
                Some(id) => {
                    self.messages.insert(id.to_owned(), payload.clone());
                    ThreadUpdate::Changed
                }
                None => ThreadUpdate::Unchanged,
            },
            "runtime-request.updated" => match id_of(payload) {
                Some(id) => {
                    self.runtime_requests.insert(id.to_owned(), payload.clone());
                    ThreadUpdate::Changed
                }
                None => ThreadUpdate::Unchanged,
            },
            "checkpoint.captured" => match id_of(payload) {
                Some(id) => {
                    self.checkpoints.insert(id.to_owned(), payload.clone());
                    ThreadUpdate::Changed
                }
                None => ThreadUpdate::Unchanged,
            },
            "run.created" | "run.updated" => match id_of(payload) {
                Some(id) => {
                    self.runs.insert(id.to_owned(), payload.clone());
                    ThreadUpdate::Changed
                }
                None => ThreadUpdate::Unchanged,
            },
            // Metadata, pin, archive and the like carry the thread record itself.
            kind if kind.starts_with("thread.")
                && id_of(payload) == Some(self.thread_id.as_str()) =>
            {
                self.merge_thread(payload);
                ThreadUpdate::Changed
            }
            _ => ThreadUpdate::Unchanged,
        }
    }

    fn apply_delta(&mut self, delta: &Value) -> ThreadUpdate {
        let target = delta.get("target").and_then(Value::as_str).unwrap_or("");
        let Some(id) = delta.get("id").and_then(Value::as_str) else {
            return ThreadUpdate::Unchanged;
        };
        let offset = delta.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let chunk = delta.get("chunk").and_then(Value::as_str).unwrap_or("");
        let done = delta.get("done").and_then(Value::as_bool).unwrap_or(false);
        let mirror = delta.get("mirrorItemId").and_then(Value::as_str);
        let (store, key) = match target {
            "message" => (&mut self.messages, "text"),
            "turn-item" => (&mut self.items, "text"),
            "plan" => match mirror {
                Some(_) => (&mut self.items, "markdown"),
                None => return ThreadUpdate::Unchanged,
            },
            _ => return ThreadUpdate::Unchanged,
        };
        let id = if target == "plan" {
            mirror.unwrap_or(id)
        } else {
            id
        };
        let mut outcome = splice(store, id, key, offset, chunk, done);
        if target == "message"
            && let Some(mirror) = mirror
        {
            outcome =
                outcome.max_with(splice(&mut self.items, mirror, "text", offset, chunk, done));
        }
        outcome
    }
}

impl From<bool> for ThreadUpdate {
    fn from(changed: bool) -> Self {
        if changed {
            Self::Changed
        } else {
            Self::Unchanged
        }
    }
}

impl ThreadUpdate {
    fn max_with(self, other: Self) -> Self {
        match (self, other) {
            (Self::Resubscribe, _) | (_, Self::Resubscribe) => Self::Resubscribe,
            (Self::Changed, _) | (_, Self::Changed) => Self::Changed,
            _ => Self::Unchanged,
        }
    }
}

/// Write `chunk` at `offset` of `entry[key]`: an append when the offset is the
/// end, a replacement of the tail when the server resends from earlier, and a
/// request to subscribe again when the offset leaves a gap.
fn splice(
    store: &mut BTreeMap<String, Value>,
    id: &str,
    key: &str,
    offset: usize,
    chunk: &str,
    done: bool,
) -> ThreadUpdate {
    let Some(entry) = store.get_mut(id).and_then(Value::as_object_mut) else {
        return ThreadUpdate::Unchanged;
    };
    let current = entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let Some(mut next) = (if offset > utf16_len(&current) {
        None
    } else {
        truncate_utf16(&current, offset)
    }) else {
        return ThreadUpdate::Resubscribe;
    };
    next.push_str(chunk);
    entry.insert(key.to_owned(), Value::String(next));
    if done {
        entry.insert("streaming".to_owned(), Value::Bool(false));
    }
    ThreadUpdate::Changed
}

fn row_of(item: &Value) -> Option<TranscriptRow> {
    let item_type = item.get("type").and_then(Value::as_str)?.to_owned();
    let field = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
    let (kind, text, detail) = match item_type.as_str() {
        "user_message" => (RowKind::User, field("text").unwrap_or_default(), None),
        "assistant_message" => (RowKind::Assistant, field("text").unwrap_or_default(), None),
        "reasoning" => (RowKind::Reasoning, field("text").unwrap_or_default(), None),
        "proposed_plan" => (RowKind::Plan, field("markdown").unwrap_or_default(), None),
        "todo_list" => {
            let steps = item
                .get("steps")
                .and_then(Value::as_array)
                .map(|steps| {
                    steps
                        .iter()
                        .map(|step| {
                            let done =
                                step.get("status").and_then(Value::as_str) == Some("completed");
                            let label = step
                                .get("step")
                                .or_else(|| step.get("text"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            format!("[{}] {label}", if done { "x" } else { " " })
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            (RowKind::Plan, steps, field("explanation"))
        }
        "command_execution" => (
            RowKind::Command,
            field("input").unwrap_or_default(),
            field("output"),
        ),
        "file_change" => (
            RowKind::FileChange,
            field("fileName").unwrap_or_default(),
            field("diffStr"),
        ),
        "system_notice" | "run_interrupt_request" | "run_interrupt_result" | "notification" => (
            RowKind::Notice,
            field("message")
                .or_else(|| field("title"))
                .unwrap_or_default(),
            None,
        ),
        "error" => {
            let failure = item.get("failure");
            let message = failure
                .and_then(|failure| failure.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("The run failed.")
                .to_owned();
            (RowKind::Error, message, None)
        }
        _ => (
            RowKind::Activity,
            field("title")
                .or_else(|| field("text"))
                .unwrap_or_else(|| item_type.clone()),
            None,
        ),
    };
    Some(TranscriptRow {
        id: id_of(item)?.to_owned(),
        kind,
        item_type,
        text,
        detail,
        streaming: item
            .get("streaming")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        status: field("status").unwrap_or_default(),
        ordinal: item.get("ordinal").and_then(Value::as_i64).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn user(id: &str, ordinal: i64, text: &str) -> Value {
        json!({"id": format!("item-{id}"), "type": "user_message", "messageId": id, "ordinal": ordinal, "text": text, "status": "completed"})
    }

    fn assistant(id: &str, ordinal: i64, text: &str, streaming: bool) -> Value {
        json!({"id": format!("item-{id}"), "type": "assistant_message", "messageId": id, "ordinal": ordinal, "text": text, "streaming": streaming, "status": if streaming { "running" } else { "completed" }})
    }

    fn snapshot(items: Vec<Value>) -> Value {
        json!({"kind": "snapshot", "snapshotSequence": 3, "hasMoreHistory": false, "projection": {
            "thread": {"id": "t1", "title": "Hello", "projectId": "p1"},
            "messages": [], "turnItems": items, "visibleTurnItems": [], "runs": [],
        }})
    }

    #[test]
    fn a_snapshot_orders_turn_items_and_events_upsert_them() {
        let mut model = ThreadModel::new("t1");
        model.apply(&snapshot(vec![
            assistant("m2", 2_000_001, "Hi!", false),
            user("m1", 1_000_001, "Hello"),
        ]));
        let rows = model.rows();
        assert_eq!(
            rows.iter()
                .map(|row| (row.kind, row.text.as_str()))
                .collect::<Vec<_>>(),
            [(RowKind::User, "Hello"), (RowKind::Assistant, "Hi!")]
        );
        assert_eq!(model.sequence, 3);
        assert!(!model.synchronized);
        model.apply(&json!({"kind": "synchronized"}));
        assert!(model.synchronized);
        let outcome = model.apply(&json!({"kind": "event", "sequence": 4, "event": {"type": "turn-item.updated", "payload": assistant("m2", 2_000_001, "Hi! Edited", false)}}));
        assert_eq!(outcome, ThreadUpdate::Changed);
        assert_eq!(model.rows()[1].text, "Hi! Edited");
        assert_eq!(model.sequence, 4);
    }

    #[test]
    fn visible_rows_and_plain_items_describe_one_timeline() {
        let mut model = ThreadModel::new("t1");
        model.apply(&json!({"kind": "snapshot", "snapshotSequence": 2, "projection": {
            "thread": {"id": "t1"}, "turnItems": [],
            "visibleTurnItems": [{"position": 0, "visibility": "local", "item": user("a", 1, "First")},
                                  {"position": 1, "visibility": "local", "item": assistant("b", 2, "Second", false)}],
        }}));
        assert_eq!(model.rows().len(), 2);
    }

    #[test]
    fn streamed_text_appends_replaces_and_asks_for_a_resubscribe_on_a_gap() {
        let mut model = ThreadModel::new("t1");
        model.apply(&snapshot(vec![assistant("m2", 2, "He", true)]));
        let delta = |offset: u64, chunk: &str, done: bool| {
            let mut value = json!({"kind": "text-delta", "sequence": 5, "target": "turn-item", "id": "item-m2", "offset": offset, "chunk": chunk});
            if done {
                value["done"] = json!(true);
            }
            value
        };
        assert_eq!(model.apply(&delta(2, "llo", false)), ThreadUpdate::Changed);
        assert_eq!(model.rows()[0].text, "Hello");
        assert!(model.rows()[0].streaming);
        assert_eq!(model.apply(&delta(3, "p!", true)), ThreadUpdate::Changed);
        assert_eq!(model.rows()[0].text, "Help!");
        assert!(!model.rows()[0].streaming);
        assert_eq!(
            model.apply(&delta(40, "x", false)),
            ThreadUpdate::Resubscribe
        );
        assert_eq!(model.rows()[0].text, "Help!");
    }

    #[test]
    fn offsets_count_utf16_units_like_the_original() {
        assert_eq!(truncate_utf16("a😀b", 3).as_deref(), Some("a😀"));
        assert_eq!(truncate_utf16("a😀b", 2), None);
        assert_eq!(truncate_utf16("ab", 2).as_deref(), Some("ab"));
        assert_eq!(truncate_utf16("ab", 3), None);
    }

    #[test]
    fn thread_events_merge_the_record_and_runs_drive_the_working_state() {
        let mut model = ThreadModel::new("t1");
        model.apply(&snapshot(vec![]));
        model.apply(&json!({"kind": "event", "sequence": 4, "event": {"type": "thread.metadata-updated", "payload": {"id": "t1", "title": "Renamed", "projectId": "p1"}}}));
        assert_eq!(model.title(), Some("Renamed"));
        model.apply(&json!({"kind": "event", "sequence": 5, "event": {"type": "thread.metadata-updated", "payload": {"id": "other", "title": "Nope"}}}));
        assert_eq!(model.title(), Some("Renamed"));
        assert_eq!(model.active_run_status(), None);
        model.apply(&json!({"kind": "event", "sequence": 6, "event": {"type": "run.created", "payload": {"id": "r1", "status": "starting"}}}));
        assert_eq!(model.active_run_status(), Some("starting"));
        model.apply(&json!({"kind": "event", "sequence": 7, "event": {"type": "run.updated", "payload": {"id": "r1", "status": "completed"}}}));
        assert_eq!(model.active_run_status(), None);
    }

    #[test]
    fn the_item_types_that_are_not_chat_text_still_get_a_row() {
        let mut model = ThreadModel::new("t1");
        model.apply(&snapshot(vec![
            json!({"id": "c", "type": "command_execution", "ordinal": 1, "input": "ls", "output": "a\nb", "status": "completed"}),
            json!({"id": "e", "type": "error", "ordinal": 2, "failure": {"message": "boom"}}),
            json!({"id": "w", "type": "web_search", "ordinal": 3, "title": "Searching"}),
            json!({"id": "f", "type": "file_change", "ordinal": 4, "fileName": "src/a.rs"}),
        ]));
        let rows = model.rows();
        assert_eq!(rows[0].kind, RowKind::Command);
        assert_eq!(rows[0].detail.as_deref(), Some("a\nb"));
        assert_eq!(
            (rows[1].kind, rows[1].text.as_str()),
            (RowKind::Error, "boom")
        );
        assert_eq!(rows[2].kind, RowKind::Activity);
        assert_eq!(rows[3].kind, RowKind::FileChange);
    }

    #[test]
    fn a_thread_with_only_messages_falls_back_to_them() {
        let mut model = ThreadModel::new("t1");
        model.apply(
            &json!({"kind": "snapshot", "snapshotSequence": 1, "projection": {
                "thread": {"id": "t1"}, "turnItems": [], "visibleTurnItems": [],
                "messages": [{"id": "m1", "role": "user", "text": "hi", "streaming": false}],
            }}),
        );
        let rows = model.rows();
        assert_eq!((rows[0].kind, rows[0].text.as_str()), (RowKind::User, "hi"));
    }
    #[test]
    fn runtime_requests_checkpoints_and_the_history_cursor_follow_the_stream() {
        let mut model = ThreadModel::new("t1");
        model.apply(&json!({"kind": "snapshot", "snapshotSequence": 4,
            "historyCursor": "c1", "hasMoreHistory": true,
            "projection": {"thread": {"id": "t1"}, "turnItems": [user("a", 5, "hi")],
                "runtimeRequests": [{"id": "rq1", "kind": "command", "status": "pending"}],
                "checkpoints": [{"id": "cp1", "status": "ready"}]}}));
        assert_eq!(model.history_cursor.as_deref(), Some("c1"));
        assert_eq!(model.runtime_requests().count(), 1);
        model.apply(&json!({"kind": "event", "sequence": 5, "event": {
            "type": "runtime-request.updated",
            "payload": {"id": "rq1", "kind": "command", "status": "resolved"}}}));
        model.apply(&json!({"kind": "event", "sequence": 6, "event": {
            "type": "checkpoint.captured", "payload": {"id": "cp2", "status": "ready"}}}));
        let statuses: Vec<_> = model
            .runtime_requests()
            .filter_map(|request| request["status"].as_str())
            .collect();
        assert_eq!(statuses, ["resolved"]);
        assert_eq!(model.checkpoints().count(), 2);
    }

    #[test]
    fn an_older_page_adds_only_items_the_thread_does_not_hold() {
        let mut model = ThreadModel::new("t1");
        model.apply(&snapshot(vec![user("b", 5, "newer")]));
        model.has_more_history = true;
        let older = [user("a", 1, "older"), user("b", 5, "stale copy")];
        assert!(model.prepend_history(&older, Some("c0".into()), false));
        let texts: Vec<_> = model.rows().into_iter().map(|row| row.text).collect();
        assert_eq!(texts, ["older", "newer"]);
        assert_eq!(model.history_cursor.as_deref(), Some("c0"));
        assert!(!model.has_more_history);
        assert!(!model.prepend_history(&older, None, false));
    }
}
