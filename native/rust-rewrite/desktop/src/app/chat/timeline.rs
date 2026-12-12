//! The transcript as a list of rows, derived from the thread's turn items.
//!
//! Follows MessagesTimeline.logic.ts: user and assistant messages are rows of
//! their own, the tool calls and thoughts between them fold into one work
//! group, plans and checkpoints are cards, and the last group of a run that is
//! still going stays open. Row order is the items' `ordinal` order.

use serde_json::Value;

use super::work::{self, WorkEntry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Attachment {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) mime_type: String,
    pub(crate) is_image: bool,
    pub(crate) size: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UserMessage {
    pub(crate) id: String,
    pub(crate) text: String,
    pub(crate) created_at: Option<String>,
    pub(crate) attachments: Vec<Attachment>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssistantMessage {
    pub(crate) id: String,
    pub(crate) text: String,
    pub(crate) streaming: bool,
    pub(crate) created_at: Option<String>,
    pub(crate) interrupted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WorkGroup {
    pub(crate) id: String,
    pub(crate) entries: Vec<WorkEntry>,
    /// The trailing group of a run that is still going: its rows read in the present tense.
    pub(crate) live: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanStep {
    pub(crate) text: String,
    pub(crate) status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Plan {
    Proposed { markdown: String },
    Todo { steps: Vec<PlanStep>, explanation: Option<String> },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanCard {
    pub(crate) id: String,
    pub(crate) plan_id: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) plan: Plan,
    pub(crate) status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChangedFile {
    pub(crate) path: String,
    pub(crate) additions: u64,
    pub(crate) deletions: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CheckpointCard {
    pub(crate) id: String,
    pub(crate) checkpoint_id: String,
    pub(crate) scope_id: String,
    pub(crate) files: Vec<ChangedFile>,
    pub(crate) files_total: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    User(UserMessage),
    Assistant(AssistantMessage),
    Work(WorkGroup),
    Plan(PlanCard),
    Checkpoint(CheckpointCard),
    Notice { id: String, text: String, tone: Tone },
    Error { id: String, message: String, detail: Option<String> },
    Compaction { id: String, label: String },
}

impl Row {
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::User(row) => &row.id,
            Self::Assistant(row) => &row.id,
            Self::Work(row) => &row.id,
            Self::Plan(row) => &row.id,
            Self::Checkpoint(row) => &row.id,
            Self::Notice { id, .. } | Self::Error { id, .. } | Self::Compaction { id, .. } => id,
        }
    }
}

const HIDEABLE_ITEM_TYPES: [&str; 5] = ["command_execution", "file_change", "file_search", "web_search", "dynamic_tool"];

/// The `toolCallVisibility` client setting applied to built rows
/// (`workEntryHiddenByToolCallVisibility`). Zen also keeps only the last
/// assistant reply of each turn, ahead of the next user message.
pub(crate) fn apply_visibility(rows: Vec<Row>, mode: &str) -> Vec<Row> {
    match mode {
        "hideSuccessful" | "hideAll" => rows
            .into_iter()
            .filter_map(|row| match row {
                Row::Work(mut group) => {
                    group.entries.retain(|entry| {
                        let hideable = HIDEABLE_ITEM_TYPES.contains(&entry.item_type.as_str());
                        let hidden = hideable
                            && (mode == "hideAll" || (entry.lifecycle == work::Lifecycle::Completed && !entry.failed));
                        !hidden
                    });
                    (!group.entries.is_empty()).then_some(Row::Work(group))
                }
                other => Some(other),
            })
            .collect(),
        "zen" => {
            let mut keep = vec![true; rows.len()];
            let mut later_reply = false;
            for (index, row) in rows.iter().enumerate().rev() {
                match row {
                    Row::User(_) => later_reply = false,
                    Row::Assistant(_) => {
                        keep[index] = !later_reply;
                        later_reply = true;
                    }
                    Row::Work(group) => keep[index] = group.entries.iter().any(|entry| !HIDEABLE_ITEM_TYPES.contains(&entry.item_type.as_str()) && entry.item_type != "reasoning"),
                    _ => {}
                }
            }
            rows.into_iter().zip(keep).filter_map(|(row, keep)| keep.then_some(row)).collect()
        }
        _ => rows,
    }
}

fn text(item: &Value, key: &str) -> Option<String> {
    item.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// client-runtime state/attachments.ts `formatAttachmentSize` in the en-US locale.
pub(crate) fn attachment_size(bytes: u64) -> String {
    if bytes == 0 {
        return "0 bytes".into();
    }
    let kilobytes = bytes.div_ceil(1024).max(1);
    if kilobytes < 1024 {
        return format!("{kilobytes} KB");
    }
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn attachments_of(item: &Value) -> Vec<Attachment> {
    item.get("attachments")
        .and_then(Value::as_array)
        .map(|attachments| {
            attachments
                .iter()
                .map(|attachment| Attachment {
                    id: text(attachment, "id").unwrap_or_default(),
                    mime_type: text(attachment, "mimeType").unwrap_or_default(),
                    name: text(attachment, "name").unwrap_or_else(|| "attachment".into()),
                    is_image: attachment.get("type").and_then(Value::as_str) == Some("image"),
                    size: attachment_size(
                        attachment.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0),
                    ),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn plan_of(item: &Value) -> Option<PlanCard> {
    let item_type = item.get("type").and_then(Value::as_str)?;
    let plan = match item_type {
        "proposed_plan" => Plan::Proposed {
            markdown: text(item, "markdown").unwrap_or_default(),
        },
        "todo_list" => Plan::Todo {
            steps: item
                .get("steps")
                .and_then(Value::as_array)
                .map(|steps| {
                    steps
                        .iter()
                        .map(|step| PlanStep {
                            text: text(step, "step")
                                .or_else(|| text(step, "text"))
                                .unwrap_or_default(),
                            status: text(step, "status").unwrap_or_else(|| "pending".into()),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            explanation: text(item, "explanation").filter(|text| !text.trim().is_empty()),
        },
        _ => return None,
    };
    Some(PlanCard {
        id: text(item, "id")?,
        plan_id: text(item, "planId"),
        title: text(item, "title").filter(|title| !title.trim().is_empty()),
        plan,
        status: text(item, "status").unwrap_or_default(),
    })
}

fn changed_files(value: Option<&Value>) -> Vec<ChangedFile> {
    value
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| {
                    Some(ChangedFile {
                        path: text(file, "path")?,
                        additions: file.get("additions").and_then(Value::as_u64).unwrap_or(0),
                        deletions: file.get("deletions").and_then(Value::as_u64).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Turn items, already in ordinal order, as rows. `run_active` keeps the
/// trailing work group live.
pub(crate) fn build(items: &[&Value], run_active: bool) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let mut group: Vec<WorkEntry> = Vec::new();
    let flush = |rows: &mut Vec<Row>, group: &mut Vec<WorkEntry>| {
        if group.is_empty() {
            return;
        }
        let entries = std::mem::take(group);
        rows.push(Row::Work(WorkGroup {
            id: entries[0].id.clone(),
            entries,
            live: false,
        }));
    };
    for item in items {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let id = text(item, "id").unwrap_or_default();
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        if work::is_work_item(item_type) {
            if let Some(entry) = work::entry_of(item) {
                // A thought with no text carries nothing to read once it settles.
                let empty_thought = item_type == "reasoning"
                    && entry.detail.is_none()
                    && status == "completed";
                if !empty_thought {
                    group.push(entry);
                }
            }
            continue;
        }
        flush(&mut rows, &mut group);
        match item_type {
            "user_message" => rows.push(Row::User(UserMessage {
                id,
                text: text(item, "text").filter(|body| {
                    body != crate::live::compose::ATTACHMENT_ONLY_PROMPT
                        || !item["attachments"].as_array().is_some_and(|files| !files.is_empty())
                }).unwrap_or_default(),
                created_at: text(item, "startedAt")
                    .or_else(|| text(item, "createdAt"))
                    .or_else(|| text(item, "updatedAt")),
                attachments: attachments_of(item),
            })),
            "assistant_message" => {
                let streaming = item.get("streaming").and_then(Value::as_bool).unwrap_or(false);
                let body = text(item, "text").unwrap_or_default();
                if body.trim().is_empty() && !streaming {
                    continue;
                }
                rows.push(Row::Assistant(AssistantMessage {
                    id,
                    text: body,
                    streaming,
                    created_at: text(item, "completedAt")
                        .or_else(|| text(item, "startedAt"))
                        .or_else(|| text(item, "updatedAt")),
                    interrupted: matches!(status, "interrupted" | "cancelled"),
                }));
            }
            "proposed_plan" | "todo_list" => {
                if let Some(card) = plan_of(item) {
                    rows.push(Row::Plan(card));
                }
            }
            "checkpoint" => {
                let files = changed_files(item.get("files"));
                let files_total = item
                    .get("filesTotal")
                    .and_then(|total| total.get("files"))
                    .and_then(Value::as_u64)
                    .map_or(files.len(), |total| total as usize);
                if files_total > 0 {
                    rows.push(Row::Checkpoint(CheckpointCard {
                        id,
                        checkpoint_id: text(item, "checkpointId").unwrap_or_default(),
                        scope_id: text(item, "scopeId").unwrap_or_default(),
                        files,
                        files_total,
                    }));
                }
            }
            "system_notice" => rows.push(Row::Notice {
                id,
                text: text(item, "message").or_else(|| text(item, "title")).unwrap_or_default(),
                tone: match text(item, "level").as_deref() {
                    Some("error") => Tone::Error,
                    Some("warning") => Tone::Warning,
                    _ => Tone::Info,
                },
            }),
            "run_interrupt_request" | "run_interrupt_result" | "notification" => {
                rows.push(Row::Notice {
                    id,
                    text: text(item, "message").or_else(|| text(item, "title")).unwrap_or_default(),
                    tone: Tone::Info,
                });
            }
            "error" => {
                let failure = item.get("failure");
                rows.push(Row::Error {
                    id,
                    message: failure
                        .and_then(|failure| text(failure, "message"))
                        .unwrap_or_else(|| "The run failed.".into()),
                    detail: failure.and_then(|failure| text(failure, "code")),
                });
            }
            "compaction" => rows.push(Row::Compaction {
                id,
                label: compaction_label(item),
            }),
            "thread_created" | "handoff" | "fork" => {
                let label = text(item, "title").unwrap_or_else(|| match item_type {
                    "handoff" => "Handed off".into(),
                    "fork" => "Forked".into(),
                    _ => "Thread created".into(),
                });
                rows.push(Row::Notice {
                    id,
                    text: label,
                    tone: Tone::Info,
                });
            }
            _ => {}
        }
    }
    flush(&mut rows, &mut group);
    if run_active
        && let Some(Row::Work(last)) = rows.last_mut()
    {
        last.live = true;
    }
    rows
}

/// contextCompactionLabel: "Context compacted", with the token counts when known.
fn compaction_label(item: &Value) -> String {
    let before = item.get("beforeTokenCount").and_then(Value::as_u64);
    let after = item.get("afterTokenCount").and_then(Value::as_u64);
    match (before, after) {
        (Some(before), Some(after)) => {
            format!("Context compacted ({} to {} tokens)", compact_count(before), compact_count(after))
        }
        _ => "Context compacted".into(),
    }
}

fn compact_count(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1e6)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1e3)
    } else {
        count.to_string()
    }
}

fn heading_text(line: &str) -> Option<String> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = rest.trim_end_matches([' ', '\t']);
    let closed = text.trim_end_matches('#');
    if closed.len() < text.len() && closed.ends_with([' ', '\t']) {
        text = closed;
    }
    Some(text.trim().to_owned())
}

/// shared/proposedPlanText.ts `proposedPlanTitle`: the first heading of a plan.
pub(crate) fn plan_title(markdown: &str) -> Option<String> {
    markdown
        .trim_start_matches('\u{feff}')
        .lines()
        .find_map(heading_text)
        .filter(|title| !title.is_empty())
}

/// `displayedPlanMarkdown` for the plain case: the plan without its title
/// heading and a leading "Summary" heading, which the card header replaces.
pub(crate) fn plan_body(markdown: &str) -> String {
    let source = markdown.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = source.trim_end().lines().collect();
    let Some(title) = lines
        .iter()
        .position(|line| heading_text(line).is_some_and(|text| !text.is_empty()))
    else {
        return source.trim_end().to_owned();
    };
    let mut start = title + 1;
    while lines.get(start).is_some_and(|line| line.trim().is_empty()) {
        start += 1;
    }
    if lines
        .get(start)
        .and_then(|line| heading_text(line))
        .is_some_and(|text| text.eq_ignore_ascii_case("summary"))
    {
        start += 1;
    }
    while lines.get(start).is_some_and(|line| line.trim().is_empty()) {
        start += 1;
    }
    lines[start..].join("\n")
}

/// The start time of the run in flight, for the "Working for" row.
pub(crate) fn working_since(runs: &[&Value], active_run_id: Option<&str>) -> Option<String> {
    runs.iter()
        .filter(|run| {
            matches!(
                run.get("status").and_then(Value::as_str),
                Some("starting" | "running" | "waiting" | "preparing")
            )
        })
        .filter(|run| active_run_id.is_none_or(|id| run.get("id").and_then(Value::as_str) == Some(id)))
        .find_map(|run| text(run, "startedAt").or_else(|| text(run, "createdAt")))
}

/// Whether a user bubble joins the one above it (the same sender, no assistant row between).
pub(crate) fn joins_previous_user(rows: &[Row], index: usize) -> bool {
    index > 0 && matches!(rows[index], Row::User(_)) && matches!(rows[index - 1], Row::User(_))
}

/// MessagesTimeline user message collapse: long text starts folded at `max-h-44`.
pub(crate) const COLLAPSE_LINES: usize = 8;

pub(crate) fn collapses(text: &str) -> bool {
    text.lines().count() > COLLAPSE_LINES || text.chars().count() > 720
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn build_all(items: &[Value], active: bool) -> Vec<Row> {
        let refs: Vec<&Value> = items.iter().collect();
        build(&refs, active)
    }

    #[test]
    fn tool_call_visibility_filters_work_rows() {
        let items = [
            json!({"id": "u", "type": "user_message", "text": "go", "ordinal": 1}),
            json!({"id": "c1", "type": "command_execution", "input": "ls", "status": "completed", "ordinal": 2}),
            json!({"id": "c2", "type": "command_execution", "input": "bad", "status": "failed", "ordinal": 3}),
            json!({"id": "a1", "type": "assistant_message", "text": "working", "streaming": false, "ordinal": 4}),
            json!({"id": "c3", "type": "command_execution", "input": "pwd", "status": "completed", "ordinal": 5}),
            json!({"id": "a2", "type": "assistant_message", "text": "done", "streaming": false, "ordinal": 6}),
        ];
        let ids = |mode: &str| -> Vec<String> {
            apply_visibility(build_all(&items, false), mode)
                .iter()
                .flat_map(|row| match row {
                    Row::Work(group) => group.entries.iter().map(|entry| entry.id.clone()).collect(),
                    other => vec![other.id().to_owned()],
                })
                .collect()
        };
        assert_eq!(ids("showAll"), ["u", "c1", "c2", "a1", "c3", "a2"]);
        assert_eq!(ids("hideSuccessful"), ["u", "c2", "a1", "a2"]);
        assert_eq!(ids("hideAll"), ["u", "a1", "a2"]);
        assert_eq!(ids("zen"), ["u", "a2"]);
    }

    #[test]
    fn work_items_between_messages_fold_into_one_group() {
        let rows = build_all(
            &[
                json!({"id": "u", "type": "user_message", "text": "do it", "ordinal": 1}),
                json!({"id": "t", "type": "reasoning", "text": "plan it", "status": "completed", "ordinal": 2}),
                json!({"id": "c", "type": "command_execution", "input": "ls", "status": "completed", "ordinal": 3}),
                json!({"id": "a", "type": "assistant_message", "text": "done", "streaming": false, "ordinal": 4}),
                json!({"id": "c2", "type": "command_execution", "input": "pwd", "status": "completed", "ordinal": 5}),
            ],
            false,
        );
        let kinds: Vec<_> = rows
            .iter()
            .map(|row| match row {
                Row::User(_) => "user",
                Row::Assistant(_) => "assistant",
                Row::Work(group) => if group.entries.len() == 2 { "work2" } else { "work1" },
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["user", "work2", "assistant", "work1"]);
    }

    #[test]
    fn only_the_trailing_group_of_an_active_run_is_live() {
        let items = [
            json!({"id": "c", "type": "command_execution", "input": "ls", "status": "running", "ordinal": 1}),
        ];
        let Row::Work(group) = &build_all(&items, true)[0] else {
            panic!("a group");
        };
        assert!(group.live);
        let Row::Work(group) = &build_all(&items, false)[0] else {
            panic!("a group");
        };
        assert!(!group.live);
    }

    #[test]
    fn empty_settled_text_and_empty_thoughts_leave_no_row() {
        let rows = build_all(
            &[
                json!({"id": "a", "type": "assistant_message", "text": "  ", "streaming": false, "ordinal": 1}),
                json!({"id": "t", "type": "reasoning", "text": "", "status": "completed", "ordinal": 2}),
                json!({"id": "s", "type": "assistant_message", "text": "", "streaming": true, "ordinal": 3}),
            ],
            true,
        );
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0], Row::Assistant(message) if message.streaming));
    }

    #[test]
    fn plans_checkpoints_notices_errors_and_compaction_get_their_own_rows() {
        let rows = build_all(
            &[
                json!({"id": "p", "type": "proposed_plan", "markdown": "# Plan", "status": "completed", "planId": "plan-1", "ordinal": 1}),
                json!({"id": "l", "type": "todo_list", "steps": [{"step": "one", "status": "completed"}, {"text": "two"}], "ordinal": 2}),
                json!({"id": "k", "type": "checkpoint", "checkpointId": "cp", "scopeId": "sc", "files": [{"path": "a.rs", "additions": 3, "deletions": 1}], "ordinal": 3}),
                json!({"id": "e", "type": "error", "failure": {"message": "boom", "code": "E1"}, "ordinal": 4}),
                json!({"id": "n", "type": "system_notice", "message": "heads up", "level": "warning", "ordinal": 5}),
                json!({"id": "z", "type": "compaction", "beforeTokenCount": 120000, "afterTokenCount": 8000, "ordinal": 6}),
            ],
            false,
        );
        assert!(matches!(&rows[0], Row::Plan(card) if card.plan_id.as_deref() == Some("plan-1")));
        let Row::Plan(todo) = &rows[1] else { panic!("todo") };
        let Plan::Todo { steps, .. } = &todo.plan else { panic!("steps") };
        assert_eq!(steps[1], PlanStep { text: "two".into(), status: "pending".into() });
        let Row::Checkpoint(card) = &rows[2] else { panic!("checkpoint") };
        assert_eq!((card.files_total, card.files[0].additions), (1, 3));
        assert!(matches!(&rows[3], Row::Error { message, .. } if message == "boom"));
        assert!(matches!(&rows[4], Row::Notice { tone: Tone::Warning, .. }));
        assert!(matches!(&rows[5], Row::Compaction { label, .. } if label == "Context compacted (120.0K to 8.0K tokens)"));
    }

    #[test]
    fn a_checkpoint_with_no_changed_files_is_not_shown() {
        let rows = build_all(
            &[json!({"id": "k", "type": "checkpoint", "checkpointId": "cp", "scopeId": "sc", "files": [], "ordinal": 1})],
            false,
        );
        assert!(rows.is_empty());
    }

    #[test]
    fn user_messages_carry_attachments_and_adjacent_ones_join() {
        let rows = build_all(
            &[
                json!({"id": "u1", "type": "user_message", "text": "a", "ordinal": 1,
                    "attachments": [{"type": "image", "id": "a1", "mimeType": "image/png", "name": "shot.png", "sizeBytes": 2048}, {"type": "file", "name": "n.txt", "sizeBytes": 0}]}),
                json!({"id": "u2", "type": "user_message", "text": "b", "ordinal": 2}),
            ],
            false,
        );
        let Row::User(first) = &rows[0] else { panic!("user") };
        assert_eq!(first.attachments[0], Attachment { id: "a1".into(), name: "shot.png".into(), mime_type: "image/png".into(), is_image: true, size: "2 KB".into() });
        assert_eq!(first.attachments[1].size, "0 bytes");
        assert!(!joins_previous_user(&rows, 0));
        assert!(joins_previous_user(&rows, 1));
    }

    #[test]
    fn the_working_row_starts_at_the_active_run() {
        let runs = [
            json!({"id": "r1", "status": "completed", "startedAt": "2026-01-01T00:00:00Z"}),
            json!({"id": "r2", "status": "running", "startedAt": "2026-01-01T00:05:00Z"}),
        ];
        let refs: Vec<&Value> = runs.iter().collect();
        assert_eq!(working_since(&refs, Some("r2")).as_deref(), Some("2026-01-01T00:05:00Z"));
        assert_eq!(working_since(&refs[..1], None), None);
    }

    #[test]
    fn a_plan_card_takes_its_title_and_body_from_the_markdown() {
        let plan = "# Ship it ##\n\n## Summary\n\nDo the thing.\n\n- one\n";
        assert_eq!(plan_title(plan).as_deref(), Some("Ship it"));
        assert_eq!(plan_body(plan), "Do the thing.\n\n- one");
        assert_eq!(plan_title("no heading here"), None);
        assert_eq!(plan_body("no heading here"), "no heading here");
        assert_eq!(plan_title("    # indented code"), None);
    }

    #[test]
    fn long_messages_start_collapsed() {
        assert!(!collapses("short"));
        assert!(collapses(&"line\n".repeat(9)));
        assert!(collapses(&"x".repeat(721)));
        assert_eq!(attachment_size(5 * 1024 * 1024), "5.0 MB");
    }
}
