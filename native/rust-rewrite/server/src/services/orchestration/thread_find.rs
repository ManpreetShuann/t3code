//! `orchestration.searchThread`: the in-thread find bar, from
//! `apps/server/src/orchestration-v2/ThreadFind.ts`.
//!
//! The RPC answers the last frame of `searchThreadStream`, which is always
//! `finish`'s own result, so the early frame the stream sends to light the
//! first hit while a long thread is still being counted has no bearing on
//! what this method returns. Nor do the caches: `scans`, `rendered`, `text`
//! and `largeText` make a second keystroke cheap and change no answer, so
//! this reads the thread each time.
//!
//! `createOrchestrationV2TurnItemVisibility`, [`select_match`] and
//! [`result_for_selection`] are ports of the originals, check for check and
//! index for index, including the 17-entry navigation window.
//!
//! Two narrowings, both recorded in `tasks/RUST-SWARM-ORCH-READ2.md`:
//!
//! * the segments come from [`find_text::segments`], whose Markdown pass
//!   approximates the chat renderer the original searches through, so a count
//!   inside a message can differ (that module's own documentation says
//!   where);
//! * a run-forked thread shows its source thread's items as an inherited
//!   prefix, which `readTimelineIndex` follows through `inheritedRunFork`.
//!   This reads the thread's own items only, so find in a run-forked thread
//!   covers the fork and not what it inherited.

use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;
use serde_json::{Value, json};

use super::db::Stored;
use super::find_text::{self, Role};
use super::fold::units;

/// How many entries the navigation window holds.
const NAVIGATION_ENTRIES: usize = 17;
/// `JAVASCRIPT_TRIM_WHITESPACE`: what `String.prototype.trim` removes, spelled
/// out for SQLite's `trim`.
const JAVASCRIPT_TRIM_WHITESPACE: &str = " \t\n\r\u{b}\u{c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
/// `html_render`'s tool name and the key an MCP app's output carries.
const HTML_RENDER_TOOL_NAME: &str = "html_render";
const MCP_APP_OUTPUT_KEY: &str = "t3McpApp";
/// OpenCode's code-mode tool, which may carry either payload.
const OPENCODE_CODE_MODE_TOOL_NAME: &str = "execute";

/// What the caller asks of [`search_thread`].
#[derive(Clone)]
pub struct Request {
    pub thread_id: String,
    pub query: String,
    pub index: Option<usize>,
    pub offset: Option<i64>,
    /// `(entryId, occurrence)`.
    pub start: Option<(String, usize)>,
}

/// Whether the thread is there to search.
pub enum Found {
    Result(Value),
    NotFound,
}

/// One row of the timeline index, the fields find reads.
struct Item {
    run_id: Option<String>,
    node_id: Option<String>,
    item_type: String,
    status: Option<String>,
    input_intent: Option<String>,
    /// `COALESCE(messageId, turnItemId)`.
    entry_id: String,
    /// The message's text trims to nothing.
    empty_text: bool,
    payload: Value,
}

/// A counted document, in timeline order.
struct Document {
    entry_id: String,
    run_id: Option<String>,
    count: usize,
}

/// Read-only frozen search input; no connection or live provider is held.
pub(crate) struct ThreadFindSnapshot {
    sequence: i64,
    rows: Vec<SearchRow>,
}

struct SearchRow {
    entry_id: String,
    run_id: Option<String>,
    text: String,
    role: Role,
    streaming: bool,
    hidden: bool,
}

impl SearchRow {
    fn count(&self, query_units: &[u16]) -> usize {
        if self.hidden {
            return 0;
        }
        find_text::searchable_segments(self.role, &self.text, self.streaming)
            .iter()
            .map(|segment| find_text::count_occurrences(&units(segment), query_units))
            .sum()
    }
}

impl ThreadFindSnapshot {
    pub(crate) fn first(&self, request: &Request) -> Option<Value> {
        if request.index.is_some() || request.offset.unwrap_or(0) != 0 {
            return None;
        }
        let anchor = request
            .start
            .as_ref()
            .and_then(|(entry_id, _)| self.rows.iter().position(|row| &row.entry_id == entry_id))
            .unwrap_or(0);
        let query = units(&request.query);
        // The anchor may be eligible again after wrapping, at occurrence 0.
        for step in 0..=self.rows.len() {
            let Some(row) = self.rows.get((anchor + step) % self.rows.len().max(1)) else {
                break;
            };
            let count = row.count(&query);
            let occurrence = if step == 0 {
                request
                    .start
                    .as_ref()
                    .filter(|(entry_id, _)| entry_id.as_str() == row.entry_id.as_str())
                    .map_or(0, |(_, occurrence)| (*occurrence).min(count))
            } else {
                0
            };
            if occurrence < count {
                return Some(json!({
                    "complete":false,
                    "snapshotSequence":self.sequence,
                    "totalMatches":1,
                    "activeIndex":0,
                    "match":{"entryId":row.entry_id,"runId":row.run_id,"occurrence":occurrence}
                }));
            }
        }
        None
    }

    pub(crate) fn finish(&self, request: &Request) -> Value {
        let query = units(&request.query);
        let documents: Vec<Document> = self
            .rows
            .iter()
            .map(|row| Document {
                entry_id: row.entry_id.clone(),
                run_id: row.run_id.clone(),
                count: row.count(&query),
            })
            .collect();
        result_for_selection(
            &select_match(&documents, request),
            &documents,
            self.sequence,
        )
    }
}

pub fn search_thread(sql: &Connection, request: &Request) -> Stored<Found> {
    Ok(match search_snapshot(sql, request)? {
        Some(snapshot) => Found::Result(snapshot.finish(request)),
        None => Found::NotFound,
    })
}

pub(crate) fn search_snapshot(
    sql: &Connection,
    request: &Request,
) -> Stored<Option<ThreadFindSnapshot>> {
    // `snapshot`'s own first read: the thread must be live, and its project too.
    let live: Option<i64> = sql
        .query_row(
            "SELECT 1
             FROM orchestration_v2_projection_threads t
             JOIN projection_projects p ON p.project_id = t.project_id
             WHERE t.thread_id = ?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
            [&request.thread_id],
            |row| row.get(0),
        )
        .ok();
    if live.is_none() {
        return Ok(None);
    }

    let sequence = read_revision(sql, &request.thread_id)?;
    let items = read_items(sql, &request.thread_id)?;
    let visible = visible_items(sql, &request.thread_id, &items)?;

    // The candidate types, as `snapshot` filters them.
    let candidates: Vec<&Item> = visible
        .iter()
        .filter(|item| {
            matches!(
                item.item_type.as_str(),
                "user_message" | "assistant_message" | "proposed_plan" | "user_input_request"
            )
        })
        .copied()
        .collect();

    // Answers rendered inside question cards must not appear as separate matches.
    let mut folded_answer_runs: HashMap<String, Option<String>> = HashMap::new();
    for item in &candidates {
        if item.item_type != "user_input_request" {
            continue;
        }
        if let Some(request_id) = item
            .payload
            .get("questionAnswer")
            .and_then(|answer| answer.get("requestId"))
            .and_then(Value::as_str)
        {
            folded_answer_runs.insert(format!("async-answer:{request_id}"), item.run_id.clone());
        }
    }

    // Only runs with an empty reply can hide its fallback, so other tool
    // payloads stay unread.
    let empty_reply_runs: HashSet<&str> = candidates
        .iter()
        .filter(|item| item.item_type == "assistant_message" && item.empty_text)
        .filter_map(|item| item.run_id.as_deref())
        .collect();
    // The timeline hides an empty reply's fallback when its run shows an HTML
    // render or an MCP app.
    let embedded_result_runs: HashSet<&str> = visible
        .iter()
        .filter(|item| item.item_type == "dynamic_tool")
        .filter(|item| {
            item.run_id
                .as_deref()
                .is_some_and(|run_id| empty_reply_runs.contains(run_id))
        })
        .filter(|item| embeds_a_result(&item.payload))
        .filter_map(|item| item.run_id.as_deref())
        .collect();

    let rows: Vec<&Item> = candidates
        .into_iter()
        .filter(|item| {
            item.item_type != "user_input_request"
                && !(item.item_type == "user_message"
                    && folded_answer_runs.get(&item.entry_id) == Some(&item.run_id))
        })
        .collect();

    let rows = rows
        .into_iter()
        .map(|item| {
            let key = if item.item_type == "proposed_plan" {
                "markdown"
            } else {
                "text"
            };
            let role = match item.item_type.as_str() {
                "proposed_plan" => Role::Plan,
                "user_message" => Role::User,
                _ => Role::Assistant,
            };
            let assistant = item.item_type == "assistant_message";
            let hidden = assistant
                && item.empty_text
                && item
                    .run_id
                    .as_deref()
                    .is_some_and(|run_id| embedded_result_runs.contains(run_id));
            SearchRow {
                entry_id: item.entry_id.clone(),
                run_id: item.run_id.clone(),
                text: item.payload[key].as_str().unwrap_or_default().to_owned(),
                role,
                streaming: assistant && item.payload["streaming"].as_bool().unwrap_or(false),
                hidden,
            }
        })
        .collect();
    Ok(Some(ThreadFindSnapshot { sequence, rows }))
}

/// `htmlRenderFromToolItem(item) || mcpAppFromToolItem(item)`, read straight
/// off the stored output rather than through `compactDynamicToolOutput`'s
/// envelope reader. The two agree for an ordinary output; they can differ for
/// one the envelope reader rejects as oversized or failed, which would make
/// this count an empty reply's `(empty response)` fallback where the original
/// does not.
fn embeds_a_result(payload: &Value) -> bool {
    let tool_name = payload.get("toolName").and_then(Value::as_str);
    let output = payload.get("output");
    let key = |name: &str| {
        output
            .and_then(Value::as_object)
            .is_some_and(|object| object.contains_key(name))
    };
    let errored = output
        .and_then(|output| output.get("isError"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let html = matches!(
        tool_name,
        Some(OPENCODE_CODE_MODE_TOOL_NAME) | Some(HTML_RENDER_TOOL_NAME)
    ) && !errored
        && key("htmlRender")
        && payload.get("status").and_then(Value::as_str) == Some("completed");
    html || key(MCP_APP_OUTPUT_KEY)
}

/// The thread's own turn items, with the columns find reads.
fn read_items(sql: &Connection, thread_id: &str) -> Stored<Vec<Item>> {
    let statement = "SELECT item.run_id, item.node_id, item.type, item.status,
           item.payload_json,
           COALESCE(json_extract(item.payload_json, '$.messageId'), item.turn_item_id) AS entry_id,
           CASE WHEN item.type = 'user_message'
             THEN json_extract(item.payload_json, '$.inputIntent') END AS input_intent,
           trim(json_extract(item.payload_json, '$.text'), ?2) = '' AS empty_text
         FROM orchestration_v2_projection_turn_items AS item
         WHERE item.thread_id = ?1
         ORDER BY item.ordinal ASC, item.turn_item_id ASC";
    let mut prepared = sql.prepare(statement)?;
    let rows = prepared.query_map(
        rusqlite::params![thread_id, JAVASCRIPT_TRIM_WHITESPACE],
        |row| {
            Ok(Item {
                run_id: row.get("run_id")?,
                node_id: row.get("node_id")?,
                item_type: row.get::<_, Option<String>>("type")?.unwrap_or_default(),
                status: row.get("status")?,
                input_intent: row.get("input_intent")?,
                entry_id: row.get("entry_id")?,
                empty_text: row.get::<_, Option<i64>>("empty_text")? == Some(1),
                payload: row
                    .get::<_, String>("payload_json")
                    .ok()
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or(Value::Null),
            })
        },
    )?;
    let mut items = Vec::new();
    for item in rows {
        items.push(item?);
    }
    Ok(items)
}

/// `createOrchestrationV2TurnItemVisibility`, applied to the thread's items.
fn visible_items<'a>(
    sql: &Connection,
    thread_id: &str,
    items: &'a [Item],
) -> Stored<Vec<&'a Item>> {
    // `isHeldRun`: a run that started received its queued input, even if
    // recovery cancelled it later.
    let mut statuses: HashMap<String, String> = HashMap::new();
    {
        let mut prepared = sql.prepare(
            "SELECT run_id,
               json_extract(payload_json, '$.status') AS status,
               json_extract(payload_json, '$.startedAt') AS started_at
             FROM orchestration_v2_projection_runs
             WHERE thread_id = ?1 ORDER BY ordinal ASC",
        )?;
        let rows = prepared.query_map([thread_id], |row| {
            Ok((
                row.get::<_, String>("run_id")?,
                row.get::<_, Option<String>>("status")?.unwrap_or_default(),
                row.get::<_, Option<String>>("started_at")?,
            ))
        })?;
        for row in rows {
            let (run_id, status, started_at) = row?;
            let held = status == "queued" || (status == "cancelled" && started_at.is_none());
            if status == "rolled_back" || held {
                statuses.insert(run_id, status);
            } else {
                statuses.remove(&run_id);
            }
        }
    }
    let mut superseded_roots: HashMap<String, BTreeSet<String>> = HashMap::new();
    {
        let mut prepared = sql.prepare(
            "SELECT run_id, root_node_id,
               json_extract(payload_json, '$.status') AS status
             FROM orchestration_v2_projection_run_attempts
             WHERE thread_id = ?1 ORDER BY run_id ASC, attempt_ordinal ASC",
        )?;
        let rows = prepared.query_map([thread_id], |row| {
            Ok((
                row.get::<_, String>("run_id")?,
                row.get::<_, Option<String>>("root_node_id")?,
                row.get::<_, Option<String>>("status")?.unwrap_or_default(),
            ))
        })?;
        for row in rows {
            let (run_id, root_node_id, status) = row?;
            if status != "superseded" {
                continue;
            }
            superseded_roots
                .entry(run_id)
                .or_default()
                .insert(root_node_id.unwrap_or_default());
        }
    }
    if statuses.is_empty() && superseded_roots.is_empty() {
        return Ok(items.iter().collect());
    }
    let mut interrupt_runs: HashSet<Option<String>> = HashSet::new();
    if !superseded_roots.is_empty() {
        for item in items {
            if item.item_type == "run_interrupt_request"
                && item.status.as_deref() != Some("cancelled")
            {
                interrupt_runs.insert(item.run_id.clone());
            }
        }
    }
    Ok(items
        .iter()
        .filter(|item| {
            let status = item
                .run_id
                .as_deref()
                .and_then(|run_id| statuses.get(run_id))
                .map(String::as_str);
            if status == Some("rolled_back") {
                return false;
            }
            if matches!(status, Some("queued") | Some("cancelled"))
                && item.item_type == "user_message"
                && item.input_intent.as_deref() == Some("queued_turn")
            {
                return false;
            }
            !(item.item_type == "run_interrupt_result"
                && item.run_id.is_some()
                && item.node_id.is_some()
                && item
                    .run_id
                    .as_deref()
                    .and_then(|run_id| superseded_roots.get(run_id))
                    .is_some_and(|roots| {
                        item.node_id
                            .as_deref()
                            .is_some_and(|node_id| roots.contains(node_id))
                    })
                && !interrupt_runs.contains(&item.run_id))
        })
        .collect())
}

/// `readRevision` for one thread and the run-fork sources it inherits from.
fn read_revision(sql: &Connection, thread_id: &str) -> Stored<i64> {
    let sequence: Option<i64> = sql.query_row(
        "WITH RECURSIVE source_threads(thread_id) AS (
           SELECT ?1
           UNION
           SELECT json_extract(t.payload_json, '$.forkedFrom.threadId')
           FROM orchestration_v2_projection_threads t
           JOIN source_threads s ON s.thread_id = t.thread_id
           WHERE json_extract(t.payload_json, '$.forkedFrom.type') = 'run'
         )
         SELECT COALESCE(MAX(sequence), 0) AS sequence FROM orchestration_events
         WHERE application_event_version = 2 AND aggregate_kind = 'thread'
           AND stream_id IN (SELECT thread_id FROM source_threads)",
        [thread_id],
        |row| row.get(0),
    )?;
    Ok(sequence.unwrap_or(0))
}

/// What [`select_match`] chose.
pub struct Selection {
    total_matches: usize,
    active_index: usize,
    /// Which document, as an index into the documents given.
    document: Option<usize>,
    occurrence: usize,
}

/// `selectMatch`.
fn select_match(documents: &[Document], request: &Request) -> Selection {
    let total_matches: usize = documents.iter().map(|document| document.count).sum();
    let mut requested_index = request.index.unwrap_or(0);
    if request.index.is_none()
        && let Some((entry_id, occurrence)) = &request.start
        && let Some(start_index) = documents
            .iter()
            .position(|document| &document.entry_id == entry_id)
    {
        requested_index = documents[..start_index]
            .iter()
            .map(|document| document.count)
            .sum::<usize>()
            + (*occurrence).min(documents[start_index].count);
        if requested_index >= total_matches {
            requested_index = 0;
        }
    }
    let active_index = if request.index.is_none() && total_matches > 0 {
        let total = total_matches as i64;
        let shifted = requested_index as i64 + request.offset.unwrap_or(0);
        usize::try_from(shifted.rem_euclid(total)).unwrap_or(0)
    } else {
        requested_index.min(total_matches.saturating_sub(1))
    };
    let mut occurrence = active_index;
    for (position, document) in documents.iter().enumerate() {
        if occurrence < document.count {
            return Selection {
                total_matches,
                active_index,
                document: Some(position),
                occurrence,
            };
        }
        occurrence -= document.count;
    }
    Selection {
        total_matches,
        active_index,
        document: None,
        occurrence: 0,
    }
}

/// `resultForSelection`.
fn result_for_selection(
    selected: &Selection,
    documents: &[Document],
    snapshot_sequence: i64,
) -> Value {
    let mut start_index = 0;
    let entries: Vec<Value> = documents
        .iter()
        .filter_map(|document| {
            let entry = json!({
                "entryId": document.entry_id,
                "runId": document.run_id,
                "count": document.count,
                "startIndex": start_index,
            });
            start_index += document.count;
            (document.count > 0).then_some(entry)
        })
        .collect();
    let selected_entry = selected
        .document
        .and_then(|position| documents.get(position))
        .and_then(|document| {
            entries
                .iter()
                .position(|entry| entry["entryId"] == document.entry_id)
        });
    // `entries.findIndex` answers -1 when there is no selected entry, and the
    // window is taken from there.
    let anchor = selected_entry.map_or(-1i64, |position| position as i64);
    let navigation: Vec<Value> = if entries.len() <= NAVIGATION_ENTRIES {
        entries.clone()
    } else {
        let length = entries.len() as i64;
        (0..NAVIGATION_ENTRIES as i64)
            .map(|step| {
                let at = (anchor + step - 8 + length).rem_euclid(length);
                entries[at as usize].clone()
            })
            .collect()
    };
    json!({
        "snapshotSequence": snapshot_sequence,
        "totalMatches": selected.total_matches,
        "activeIndex": selected.active_index,
        "navigation": navigation,
        "match": selected
            .document
            .and_then(|position| documents.get(position))
            .map_or(Value::Null, |document| json!({
                "entryId": document.entry_id,
                "runId": document.run_id,
                "occurrence": selected.occurrence,
            })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn documents(counts: &[usize]) -> Vec<Document> {
        counts
            .iter()
            .enumerate()
            .map(|(index, count)| Document {
                entry_id: format!("m{index}"),
                run_id: Some(format!("r{index}")),
                count: *count,
            })
            .collect()
    }

    fn request() -> Request {
        Request {
            thread_id: "t1".into(),
            query: "rust".into(),
            index: None,
            offset: None,
            start: None,
        }
    }

    #[test]
    fn the_first_hit_is_chosen_by_default() {
        let documents = documents(&[2, 0, 3]);
        let selected = select_match(&documents, &request());
        assert_eq!(selected.total_matches, 5);
        assert_eq!(selected.active_index, 0);
        assert_eq!(selected.document, Some(0));
        assert_eq!(selected.occurrence, 0);
    }

    #[test]
    fn an_offset_walks_the_hits_and_wraps() {
        let documents = documents(&[2, 0, 3]);
        let next = |offset: i64| {
            select_match(
                &documents,
                &Request {
                    offset: Some(offset),
                    ..request()
                },
            )
        };
        // Within the first document, then into the third.
        assert_eq!((next(1).document, next(1).occurrence), (Some(0), 1));
        assert_eq!((next(2).document, next(2).occurrence), (Some(2), 0));
        assert_eq!((next(4).document, next(4).occurrence), (Some(2), 2));
        // Round the end, and backwards off the front.
        assert_eq!(next(5).active_index, 0);
        assert_eq!((next(-1).document, next(-1).occurrence), (Some(2), 2));
    }

    #[test]
    fn a_start_entry_resumes_where_the_caller_left_off() {
        let documents = documents(&[2, 0, 3]);
        let selected = select_match(
            &documents,
            &Request {
                start: Some(("m2".into(), 1)),
                ..request()
            },
        );
        assert_eq!(selected.active_index, 3);
        assert_eq!((selected.document, selected.occurrence), (Some(2), 1));
        // An occurrence past the document's own count is clamped to it, and a
        // request past the end starts again.
        let past = select_match(
            &documents,
            &Request {
                start: Some(("m2".into(), 9)),
                ..request()
            },
        );
        assert_eq!(past.active_index, 0);
    }

    #[test]
    fn an_explicit_index_is_clamped_rather_than_wrapped() {
        let documents = documents(&[2, 0, 3]);
        let selected = select_match(
            &documents,
            &Request {
                index: Some(99),
                offset: Some(1),
                ..request()
            },
        );
        assert_eq!(selected.active_index, 4);
        assert_eq!((selected.document, selected.occurrence), (Some(2), 2));
    }

    #[test]
    fn nothing_matches_and_nothing_is_selected() {
        let documents = documents(&[0, 0]);
        let selected = select_match(&documents, &request());
        assert_eq!(selected.total_matches, 0);
        assert_eq!(selected.document, None);
        let result = result_for_selection(&selected, &documents, 7);
        assert_eq!(result["match"], Value::Null);
        assert_eq!(result["totalMatches"], 0);
        assert_eq!(result["navigation"], json!([]));
        assert_eq!(result["snapshotSequence"], 7);
    }

    #[test]
    fn navigation_lists_only_matching_entries_with_running_start_indexes() {
        let documents = documents(&[2, 0, 3]);
        let selected = select_match(&documents, &request());
        let result = result_for_selection(&selected, &documents, 1);
        assert_eq!(
            result["navigation"],
            json!([
                { "entryId": "m0", "runId": "r0", "count": 2, "startIndex": 0 },
                { "entryId": "m2", "runId": "r2", "count": 3, "startIndex": 2 },
            ])
        );
    }

    #[test]
    fn a_long_thread_shows_a_window_of_seventeen_around_the_selection() {
        let documents = documents(&[1; 40]);
        let selected = select_match(
            &documents,
            &Request {
                index: Some(20),
                ..request()
            },
        );
        let result = result_for_selection(&selected, &documents, 1);
        let navigation = result["navigation"].as_array().expect("entries").clone();
        assert_eq!(navigation.len(), NAVIGATION_ENTRIES);
        // Eight before the selection, the selection, then eight after.
        assert_eq!(navigation[0]["entryId"], "m12");
        assert_eq!(navigation[8]["entryId"], "m20");
        assert_eq!(navigation[16]["entryId"], "m28");
    }

    #[test]
    fn an_embedded_result_is_read_off_the_stored_output() {
        assert!(embeds_a_result(&json!({
            "toolName": "html_render",
            "status": "completed",
            "output": { "htmlRender": { "path": "a.html" } },
        })));
        // An errored output embeds nothing, and neither does an unfinished one.
        assert!(!embeds_a_result(&json!({
            "toolName": "html_render",
            "status": "completed",
            "output": { "isError": true, "htmlRender": {} },
        })));
        assert!(!embeds_a_result(&json!({
            "toolName": "html_render",
            "status": "running",
            "output": { "htmlRender": {} },
        })));
        // An MCP app needs no status.
        assert!(embeds_a_result(&json!({
            "toolName": "server.tool",
            "output": { "t3McpApp": { "server": "server", "tool": "tool" } },
        })));
        assert!(!embeds_a_result(
            &json!({ "toolName": "bash", "output": {} })
        ));
    }
}
