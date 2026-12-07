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

/// The pinned ws.ts rechecks pruning after loading a bounded replay. It can
/// project fewer events than the original store range (e.g. unknown event
/// types are skipped), but the continuation remains at the captured store
/// high-water. The marker is a separate frame, not a projected replay event.
/// This tests the planner boundary, not the upstream event decoder/socket.
#[test]
fn capped_sparse_replay_uses_store_high_water_and_excludes_completion_marker() {
    let cursor = 12;
    let high_water = 900;
    let window = replay_window(Some(cursor), high_water).unwrap();
    let stats = ReplayStats {
        event_count: THREAD_RESUME_MAX_REPLAY_EVENTS,
        raw_payload_bytes: THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES,
        ..STATS
    };
    let mut projected = (0..THREAD_RESUME_MAX_REPLAY_EVENTS)
        .map(|index| {
            json!({
                "kind": "event",
                "sequence": cursor + 2 + 2 * u64::try_from(index).unwrap(),
                "event": {"type": "turn-item.updated", "payload": ""},
            })
        })
        .collect::<Vec<_>>();
    let encoded_bytes: usize = projected
        .iter()
        .map(|item| serde_json::to_vec(item).unwrap().len())
        .sum();
    let last = projected.last_mut().unwrap();
    let last_sequence = last["sequence"].as_u64().unwrap();
    assert!(last_sequence < high_water);
    last["event"]["payload"] =
        json!("x".repeat(THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES - encoded_bytes));

    assert!(window.admits_stored(cursor, stats));
    assert_eq!(
        window.finish(cursor, stats, &projected),
        ThreadResumePlan::Replay {
            after_sequence: cursor,
            through_sequence: high_water,
        }
    );
    // A sentinel inserted prematurely would trip the bounded replay budget.
    projected.push(completion_marker(true).unwrap());
    assert_eq!(
        window.finish(cursor, stats, &projected),
        ThreadResumePlan::Snapshot
    );
    assert_eq!(projected.pop(), Some(json!({"kind": "synchronized"})));

    // A store row withheld upstream loses its projected frame, not its
    // remembered high-water position. The planner never decodes the row.
    projected.remove(1);
    assert_eq!(
        window.finish(cursor, stats, &projected),
        ThreadResumePlan::Replay {
            after_sequence: cursor,
            through_sequence: high_water,
        }
    );

    // If retention advances before the final check, the preflight success
    // no longer authorizes these items; the caller must load a fresh snapshot.
    assert_eq!(
        window.finish(cursor + 1, stats, &projected),
        ThreadResumePlan::Snapshot
    );
}

#[test]
fn equal_title_threads_keep_exact_replay_scope_and_own_high_water() {
    use t3_native_server::services::orchestration::{
        db::Store,
        events::{AgentEvent, EventStore, ReadQuery},
    };

    const LEFT: &str = "c1d54c86-b620-448d-99cb-8d77e088c147";
    const RIGHT: &str = "b65a806e-d966-4993-be80-08763b681b31";
    let store = Store::open_memory().unwrap();
    let log = EventStore::new(&store);
    let add = |id: &str, thread: &str, kind: &str, text: &str| {
        log.append(
            None,
            &[AgentEvent {
                id: id.to_owned(),
                thread_id: thread.to_owned(),
                event_type: kind.to_owned(),
                occurred_at: "2026-12-07T12:00:00Z".into(),
                payload: json!({"title":"Equal synthetic title","text":text}),
                run_id: None,
                node_id: None,
                driver: None,
                provider_instance_id: None,
                raw_event_id: None,
            }],
        )
        .unwrap()[0]
            .sequence
    };

    let cursor = add("fixture-left-create", LEFT, "thread.created", "");
    add("fixture-right-create", RIGHT, "thread.created", "");
    let through = add("fixture-left-update", LEFT, "thread.updated", "left only");
    let sibling_tail = add(
        "fixture-right-update",
        RIGHT,
        "thread.updated",
        "right only",
    );
    assert_eq!(log.latest_agent_sequence(Some(LEFT)).unwrap(), through);
    assert_eq!(
        log.latest_agent_sequence(Some(RIGHT)).unwrap(),
        sibling_tail
    );

    let count = |scope: &str, upper| {
        log.agent_replay_stats(scope, cursor, upper, THREAD_RESUME_MAX_REPLAY_EVENTS as i64)
            .unwrap()
    };
    // The sibling creation is between the selected thread's bounds; it
    // must not trigger that thread's retained-create snapshot preflight.
    let (event_count, bytes, create) = count(LEFT, through);
    assert_eq!(event_count, 1);
    assert!(!create);
    assert_eq!(count(RIGHT, sibling_tail).0, 2);
    assert!(count(RIGHT, sibling_tail).2);
    let read = |scope: &str| {
        log.read_agent_events(&ReadQuery {
            after_sequence: cursor,
            through_sequence: Some(through),
            thread_id: Some(scope.to_owned()),
            limit: Some(THREAD_RESUME_MAX_REPLAY_EVENTS as i64),
            ..ReadQuery::default()
        })
        .unwrap()
    };
    let rows = read(LEFT);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].sequence, through);
    assert_eq!(rows[0].event["threadId"], LEFT);
    assert_eq!(rows[0].event["payload"]["text"], "left only");

    let window = replay_window(Some(cursor as u64), through as u64).unwrap();
    let stats = ReplayStats {
        event_count: event_count as usize,
        raw_payload_bytes: bytes as usize,
        has_create_with_current_shell: create,
    };
    let projected = json!({"kind":"event","sequence":through,"event":rows[0].event});
    assert_eq!(
        window.finish(0, stats, &[projected]),
        ThreadResumePlan::Replay {
            after_sequence: cursor as u64,
            through_sequence: through as u64,
        }
    );

    // The store compares opaque thread identities exactly; alternate
    // spellings do not resolve a selected thread or borrow its high-water.
    let alternate = LEFT.to_ascii_uppercase();
    assert!(read(&alternate).is_empty());
    assert_eq!(count(&alternate, through), (0, 0, false));
    assert_eq!(log.latest_agent_sequence(Some(&alternate)).unwrap(), 0);
}
