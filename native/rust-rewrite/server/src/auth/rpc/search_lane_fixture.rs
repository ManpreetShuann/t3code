//! Connect the bounded SQLite reader to finite RPC framing using an immutable
//! synthetic fixture. This module accepts no caller paths or external data.

use rusqlite::{Connection, params};
#[cfg(test)]
use serde_json::Value;
use serde_json::json;

#[cfg(test)]
use super::search_lane_state::{Reservation, SearchLaneState};
use crate::services::{
    orch_engine::search_stream::{FrozenThreadSearch, freeze},
    orchestration::{db::Stored, thread_find::Request},
};

const PROJECT_ID: &str = "87c1288e-2465-44b8-b7a0-787c1f094249";
const THREAD_ID: &str = "c1d54c86-b620-448d-99cb-8d77e088c147";
const OTHER_THREAD_ID: &str = "b65a806e-d966-4993-be80-08763b681b31";
const RUN_ID: &str = "010fc028-b374-4eea-993e-197df746c2ca";
const FIRST_ENTRY: &str = "02cbf2ae-e85f-4bef-9490-6ce04ebd0008";
const SECOND_ENTRY: &str = "f3a5ed18-6c93-4d5d-b4c8-d191808eef24";

pub(super) struct SearchFixture(Connection);

impl SearchFixture {
    pub(super) fn new() -> Stored<Self> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE projection_projects(project_id TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads(
                 thread_id TEXT, project_id TEXT, deleted_at TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_turn_items(
                 thread_id TEXT, run_id TEXT, node_id TEXT, type TEXT, status TEXT,
                 payload_json TEXT, turn_item_id TEXT, ordinal INTEGER);
             CREATE TABLE orchestration_v2_projection_runs(
                 thread_id TEXT, run_id TEXT, ordinal INTEGER, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_run_attempts(
                 thread_id TEXT, run_id TEXT, root_node_id TEXT, attempt_ordinal INTEGER, payload_json TEXT);
             CREATE TABLE orchestration_events(
                 sequence INTEGER, aggregate_kind TEXT, stream_id TEXT, application_event_version INTEGER);",
        )?;
        db.execute(
            "INSERT INTO projection_projects VALUES (?1,NULL)",
            [PROJECT_ID],
        )?;
        for (thread, sequence) in [(THREAD_ID, 7), (OTHER_THREAD_ID, 12)] {
            db.execute(
                "INSERT INTO orchestration_v2_projection_threads VALUES (?1,?2,NULL,'{}')",
                params![thread, PROJECT_ID],
            )?;
            db.execute(
                "INSERT INTO orchestration_events VALUES (?1,'thread',?2,2)",
                params![sequence, thread],
            )?;
        }
        for (thread, id, ordinal, text) in [
            (
                THREAD_ID,
                FIRST_ENTRY,
                1,
                concat!(
                    "find résumé then [**release** notes](https://example.invalid/destination-token) online.",
                    "\n\nleft paragraph\n\nright paragraph\n\nleft break  \nright break",
                ),
            ),
            (THREAD_ID, SECOND_ENTRY, 2, "résumé and RÉSUMÉ"),
            (
                OTHER_THREAD_ID,
                FIRST_ENTRY,
                1,
                "résumé outside the fixture grant",
            ),
        ] {
            db.execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 VALUES (?1,?2,NULL,'user_message','completed',?3,?4,?5)",
                params![
                    thread,
                    RUN_ID,
                    json!({"messageId":id,"text":text}).to_string(),
                    id,
                    ordinal
                ],
            )?;
        }
        db.pragma_update(None, "query_only", true)?;
        Ok(Self(db))
    }

    pub(super) fn snapshot(&self, request: &Request) -> Stored<Option<FrozenThreadSearch>> {
        if request.thread_id != THREAD_ID {
            return Ok(None);
        }
        freeze(&self.0, request)
    }
}

#[cfg(test)]
fn request() -> Request {
    Request {
        thread_id: THREAD_ID.into(),
        query: "résumé".into(),
        index: None,
        offset: None,
        start: Some((SECOND_ENTRY.into(), 1)),
    }
}

#[cfg(test)]
fn emit(
    state: &mut SearchLaneState,
    reservation: Reservation,
    snapshot: &FrozenThreadSearch,
) -> Option<Value> {
    state.ready(reservation, snapshot.provisional(), snapshot.complete())
}

#[cfg(test)]
#[test]
fn framed_search_keeps_immutable_snapshot_and_the_anchored_occurrence() {
    let fixture = SearchFixture::new().unwrap();
    let snapshot = fixture.snapshot(&request()).unwrap().unwrap();
    assert!(fixture.0.is_autocommit());
    let id = json!(9);
    let mut state = SearchLaneState::default();
    let reservation = state.reserve(id.clone()).unwrap();
    let provisional = emit(&mut state, reservation, &snapshot).unwrap();

    assert_eq!(
        provisional,
        json!({
            "_tag":"Chunk", "requestId":9, "values":[{
                "complete":false,"snapshotSequence":7,"totalMatches":1,"activeIndex":0,
                "match":{"entryId":SECOND_ENTRY,"runId":RUN_ID,"occurrence":1}
            }]
        })
    );
    assert!(state.ack(&json!("9")).is_none());
    assert!(
        fixture
            .0
            .execute("DELETE FROM orchestration_events", [])
            .is_err()
    );
    let final_frame = state.ack(&id).unwrap();
    assert_eq!(final_frame["values"], json!([snapshot.complete()]));
    let done = &final_frame["values"][0];
    assert_eq!(done["snapshotSequence"], 7);
    assert_eq!(done["totalMatches"], 3);
    assert_eq!(done["activeIndex"], 2);
    assert_eq!(done["match"]["entryId"], SECOND_ENTRY);
    assert_eq!(done["match"]["occurrence"], 1);
    assert_eq!(state.ack(&id).unwrap()["exit"]["_tag"], "Success");
    assert!(state.ack(&id).is_none());
}

#[cfg(test)]
#[test]
fn frozen_search_uses_rendered_link_labels_and_respects_block_boundaries() {
    let fixture = SearchFixture::new().unwrap();
    for query in [
        "then release notes online",
        "release notes",
        "right paragraph",
        "right break",
    ] {
        let mut input = request();
        input.start = None;
        input.query = query.into();
        let frozen = fixture.snapshot(&input).unwrap().unwrap();
        let first = frozen.provisional().unwrap();
        let last = frozen.complete();
        assert_eq!(first["totalMatches"], 1, "{query}");
        assert_eq!(last["totalMatches"], 1, "{query}");
        assert_eq!(last["match"]["entryId"], FIRST_ENTRY, "{query}");
    }
    for query in [
        "destination-token",
        "left paragraph right paragraph",
        "left break right break",
    ] {
        let mut input = request();
        input.start = None;
        input.query = query.into();
        let frozen = fixture.snapshot(&input).unwrap().unwrap();
        assert!(frozen.provisional().is_none(), "{query}");
        assert_eq!(frozen.complete()["totalMatches"], 0, "{query}");
    }
}

#[cfg(test)]
#[test]
fn scoped_search_rejects_seeded_sibling_and_interrupt_drops_late_frozen_result() {
    let fixture = SearchFixture::new().unwrap();
    let mut search = request();
    search.thread_id = OTHER_THREAD_ID.into();
    assert!(fixture.snapshot(&search).unwrap().is_none());
    let matched = fixture.snapshot(&request()).unwrap().unwrap();

    let id = json!("reuse");
    let mut state = SearchLaneState::default();
    let old = state.reserve(id.clone()).unwrap();
    assert!(emit(&mut state, old, &matched).is_some());
    let exit = state.interrupt(&id).unwrap();
    assert_eq!(exit["exit"]["cause"][0]["_tag"], "Interrupt");
    assert!(state.ack(&id).is_none());

    let new = state.reserve(id.clone()).unwrap();
    assert!(state.ack(&id).is_none(), "no pre-credit for reused request");
    assert!(emit(&mut state, old, &matched).is_none());
    let mut absent = request();
    absent.query = "not in the fixture".into();
    let empty = fixture.snapshot(&absent).unwrap().unwrap();
    let final_only = emit(&mut state, new, &empty).unwrap();
    assert_eq!(final_only["values"][0]["totalMatches"], 0);
    assert_eq!(final_only["values"][0]["snapshotSequence"], 7);
    assert_eq!(state.ack(&id).unwrap()["exit"]["_tag"], "Success");
}

#[cfg(test)]
#[test]
fn exhausted_anchor_wraps_but_explicit_index_clamps_and_is_complete_only() {
    let fixture = SearchFixture::new().unwrap();
    // Pinned ThreadFind.ts selectMatch: an exhausted final entry wraps to
    // zero before applying offset. An explicit index clamps and ignores both
    // anchor and offset, and must not produce a speculative first chunk.
    let mut query = request();
    query.start = Some((SECOND_ENTRY.into(), 2));
    let navigation = json!([
        {"entryId": FIRST_ENTRY, "runId": RUN_ID, "count": 1, "startIndex": 0},
        {"entryId": SECOND_ENTRY, "runId": RUN_ID, "count": 2, "startIndex": 1}
    ]);
    let id = json!("cursor");
    for (index, offset, provisional, active, entry, occurrence) in [
        (None, None, true, 0, FIRST_ENTRY, 0),
        (None, Some(-1), false, 2, SECOND_ENTRY, 1),
        (Some(9), Some(-2), false, 2, SECOND_ENTRY, 1),
    ] {
        query.index = index;
        query.offset = offset;
        let frozen = fixture.snapshot(&query).unwrap().unwrap();
        assert!(fixture.0.is_autocommit());
        let mut state = SearchLaneState::default();
        let reservation = state.reserve(id.clone()).unwrap();
        let first = emit(&mut state, reservation, &frozen).unwrap();
        let final_frame = if provisional {
            assert_eq!(
                first,
                json!({
                    "_tag":"Chunk", "requestId":id, "values":[{
                        "complete":false,"snapshotSequence":7,"totalMatches":1,"activeIndex":0,
                        "match":{"entryId":FIRST_ENTRY,"runId":RUN_ID,"occurrence":0}
                    }]
                })
            );
            state.ack(&id).unwrap()
        } else {
            first
        };
        assert_eq!(
            final_frame,
            json!({
                "_tag":"Chunk", "requestId":id, "values":[{
                    "snapshotSequence":7,"totalMatches":3,"activeIndex":active,
                    "navigation":navigation,
                    "match":{"entryId":entry,"runId":RUN_ID,"occurrence":occurrence}
                }]
            })
        );
        assert_eq!(state.ack(&id).unwrap()["exit"]["_tag"], "Success");
        assert!(state.ack(&id).is_none());
    }
}
