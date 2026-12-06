use rusqlite::{Connection, params};
use t3_native_server::services::{
    orch_engine::{
        shell_replay_sqlite::{ShellSourceEvidence, read_shell_replay},
        subscribe_shell::{SHELL_REPLAY_PAYLOAD_BUDGET_BYTES, ShellResumePlan},
    },
    orchestration::db::Store,
};

fn event(sql: &Connection, seq: i64, kind: &str, version: i64, ty: &str, payload: &str) {
    sql.execute(
        "INSERT INTO orchestration_events (
           sequence, event_id, aggregate_kind, stream_id, stream_version, event_type,
           occurred_at, actor_kind, payload_json, metadata_json, application_event_version
         ) VALUES (?1, ?2, ?3, ?2, 0, ?4, '2026-12-06T20:00:00Z', 'server', ?5, '{}', ?6)",
        params![seq, format!("event-{seq}"), kind, ty, payload, version],
    )
    .unwrap();
}

fn prune(sql: &Connection, marker: impl rusqlite::ToSql) {
    sql.execute(
        "INSERT OR REPLACE INTO orchestration_v2_projection_metadata
         VALUES ('event-log-pruned-through', 1, ?1, '2026-12-06T20:00:00Z')",
        [marker],
    )
    .unwrap();
}

#[test]
fn qualifies_application_rows_and_counts_restored_utf8_bytes_within_pinned_range() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    let anchor = r#"{"prompt":"🦊🦊"}"#;
    let project = r#"{"title":"é"}"#;
    event(&tx, 1, "thread", 2, "subagent.updated", anchor);
    event(&tx, 2, "thread", 1, "subagent.updated", "not-json");
    event(&tx, 3, "project", 1, "project.created", project);
    event(
        &tx,
        4,
        "thread",
        2,
        "subagent.updated",
        r#"{"promptSequence":1}"#,
    );
    event(&tx, 5, "thread", 1, "thread.created", "excluded");
    event(&tx, 6, "other", 2, "thread.created", "excluded");

    let replay = read_shell_replay(&tx, Some(1), true).unwrap();
    assert_eq!(replay.application_head, 4);
    assert_eq!(
        replay.plan,
        ShellResumePlan::Replay {
            after_sequence: 1,
            through_sequence: 4
        },
    );
    assert_eq!(
        replay.evidence,
        Some(ShellSourceEvidence {
            event_count: 2,
            restored_payload_bytes: (anchor.len() + project.len()) as u64,
        }),
    );
}

#[test]
fn at_head_and_fresh_paths_do_not_need_valid_prune_or_payload_stats() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    assert_eq!(
        read_shell_replay(&tx, None, true).unwrap().application_head,
        0
    );
    event(&tx, 1, "thread", 2, "subagent.updated", "not-json");
    prune(&tx, "not-an-integer");
    let fresh = read_shell_replay(&tx, None, true).unwrap();
    assert_eq!(fresh.plan, ShellResumePlan::Snapshot);
    let head = read_shell_replay(&tx, Some(1), true).unwrap();
    assert_eq!(
        head.plan,
        ShellResumePlan::Replay {
            after_sequence: 1,
            through_sequence: 1
        }
    );
    assert!(head.evidence.is_none());
    assert!(read_shell_replay(&tx, Some(0), true).is_err());
}

#[test]
fn refused_windows_force_resync_and_prune_boundary_is_inclusive() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    event(&tx, 1_001, "thread", 2, "thread.created", "{}");
    prune(&tx, 1_i64);

    for cursor in [0, 1_002] {
        let reply = read_shell_replay(&tx, Some(cursor), true).unwrap();
        assert_eq!(reply.plan, ShellResumePlan::SnapshotRequired);
        assert!(reply.evidence.is_none());
    }
    assert!(
        read_shell_replay(&tx, Some(1), true)
            .unwrap()
            .evidence
            .is_some()
    );
    prune(&tx, 2_i64);
    assert_eq!(
        read_shell_replay(&tx, Some(1), false).unwrap().plan,
        ShellResumePlan::Snapshot
    );
    prune(&tx, 1_002_i64);
    assert!(matches!(
        read_shell_replay(&tx, Some(1_001), true).unwrap().plan,
        ShellResumePlan::Replay { .. }
    ));
}

#[test]
fn byte_budget_is_inclusive_and_bad_source_evidence_never_admits_replay() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    let budget = SHELL_REPLAY_PAYLOAD_BUDGET_BYTES as usize;
    let mut payload = String::from("{\"text\":\"");
    payload.extend(std::iter::repeat_n('x', budget - payload.len() - 2));
    payload.push_str("\"}");
    event(&tx, 1, "project", 1, "project.created", &payload);
    assert_eq!(
        read_shell_replay(&tx, Some(0), false)
            .unwrap()
            .evidence
            .unwrap()
            .restored_payload_bytes,
        budget as u64,
    );
    event(&tx, 2, "thread", 2, "thread.created", "{}");
    assert_eq!(
        read_shell_replay(&tx, Some(0), true).unwrap().plan,
        ShellResumePlan::SnapshotRequired,
    );
    tx.execute(
        "UPDATE orchestration_events SET payload_json = x'7b7d' WHERE sequence = 2",
        [],
    )
    .unwrap();
    assert!(read_shell_replay(&tx, Some(1), true).is_err());
    event(
        &tx,
        9_007_199_254_740_992,
        "thread",
        2,
        "thread.created",
        "{}",
    );
    assert!(read_shell_replay(&tx, None, false).is_err());
}
