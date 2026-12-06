use serde_json::{Value, json};
use t3_native_server::services::orch_engine::subscribe_thread::{
    ReplayStats, THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES, THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES,
    THREAD_RESUME_MAX_REPLAY_EVENTS, ThreadResumePlan, completion_marker, replay_window,
};

const STATS: ReplayStats = ReplayStats {
    event_count: 0,
    raw_payload_bytes: 0,
    has_create_with_current_shell: false,
};

#[test]
fn fresh_ahead_pruned_idle_and_sparse_cursors() {
    assert!(replay_window(None, 30).is_none());
    let ahead = replay_window(Some(31), 30).unwrap();
    assert_eq!(ahead.finish(0, STATS, &[]), ThreadResumePlan::Snapshot);
    let idle = replay_window(Some(30), 30).unwrap();
    assert_eq!(
        idle.finish(31, STATS, &[]),
        ThreadResumePlan::Replay {
            after_sequence: 30,
            through_sequence: 30
        }
    );
    let sparse = replay_window(Some(12), 30).unwrap();
    assert!(sparse.is_available(12));
    assert!(sparse.admits_stored(12, STATS));
    assert_eq!(sparse.finish(13, STATS, &[]), ThreadResumePlan::Snapshot);
    assert_eq!(
        sparse.finish(
            12,
            ReplayStats {
                event_count: 1,
                ..STATS
            },
            &[json!({"kind":"event","sequence":22,"event":{"type":"future-event"}})],
        ),
        ThreadResumePlan::Replay {
            after_sequence: 12,
            through_sequence: 30
        }
    );
}

#[test]
fn separately_bounds_stored_count_raw_bytes_and_create_replacement() {
    let w = replay_window(Some(0), 500).unwrap();
    let at_limits = ReplayStats {
        event_count: THREAD_RESUME_MAX_REPLAY_EVENTS,
        raw_payload_bytes: THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES,
        ..STATS
    };
    assert!(w.admits_stored(0, at_limits));
    for rejected in [
        ReplayStats {
            event_count: at_limits.event_count + 1,
            ..at_limits
        },
        ReplayStats {
            raw_payload_bytes: at_limits.raw_payload_bytes + 1,
            ..at_limits
        },
        ReplayStats {
            has_create_with_current_shell: true,
            ..at_limits
        },
    ] {
        assert!(!w.admits_stored(0, rejected));
        assert_eq!(w.finish(0, rejected, &[]), ThreadResumePlan::Snapshot);
    }
}

#[test]
fn final_budget_counts_utf8_json_items_without_array_overhead() {
    let w = replay_window(Some(0), 500).unwrap();
    let text = "é".repeat((THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES - 6) / 2);
    // JSON string quotes twice, plus one JSON null = six one-byte characters.
    assert!(matches!(
        w.finish(0, STATS, &[Value::String(text.clone()), Value::Null]),
        ThreadResumePlan::Replay { .. }
    ));
    assert_eq!(
        w.finish(0, STATS, &[Value::String(text + "a"), Value::Null]),
        ThreadResumePlan::Snapshot
    );
    let mut items = vec![Value::Null; THREAD_RESUME_MAX_REPLAY_EVENTS];
    assert!(matches!(
        w.finish(0, STATS, &items),
        ThreadResumePlan::Replay { .. }
    ));
    items.push(Value::Null);
    assert_eq!(w.finish(0, STATS, &items), ThreadResumePlan::Snapshot);
}

#[test]
fn completion_marker_is_explicit_and_carries_no_sequence() {
    assert_eq!(completion_marker(false), None);
    assert_eq!(
        completion_marker(true),
        Some(json!({"kind": "synchronized"}))
    );
}
