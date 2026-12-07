use rusqlite::{Connection, params};
use serde_json::{Value, json};
use t3_native_server::services::{
    orch_engine::{
        shell_replay_sqlite::{ShellSourceEvidence, read_shell_replay},
        store_read_sqlite::decode_stored_event,
        subscribe_shell::{SHELL_REPLAY_PAYLOAD_BUDGET_BYTES, ShellResumePlan},
    },
    orchestration::{
        db::Store,
        events::{AgentEvent, EventStore, ReadQuery},
    },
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

#[test]
fn persisted_completion_boundary_uses_one_snapshot_and_fresh_reconnect_refuses_pruned_history() {
    const THREAD: &str = "fixture-thread";
    const RUN: &str = "fixture-run";
    const ATTEMPT: &str = "fixture-attempt";
    const ROOT: &str = "fixture-root";
    const INSTANCE: &str = "fixture-acp";
    const THREAD_REF: &str = "fixture-provider-thread";
    const TURN: &str = "fixture-provider-turn";
    const BEFORE: &str = "2026-12-06T20:00:00.000Z";
    const DONE: &str = "2026-12-06T20:00:01.000Z";

    let dir = tempfile::tempdir().unwrap();
    let writer = Store::open(dir.path()).unwrap();
    let persisted = EventStore::new(&writer);
    let agent = |id: &str, kind: &str, at: &str, payload: Value, from_provider: bool| AgentEvent {
        id: format!("fixture-event-{id}"),
        thread_id: THREAD.into(),
        event_type: kind.into(),
        occurred_at: at.into(),
        payload,
        run_id: Some(RUN.into()),
        node_id: Some(ROOT.into()),
        driver: from_provider.then(|| "acp".into()),
        provider_instance_id: Some(INSTANCE.into()),
        raw_event_id: from_provider.then(|| format!("fixture-native-{id}")),
    };
    let baseline = persisted
        .append(
            None,
            &[agent(
                "running",
                "run.updated",
                BEFORE,
                json!({"id":RUN,"threadId":THREAD,"activeAttemptId":ATTEMPT,"status":"running"}),
                false,
            )],
        )
        .unwrap();
    let after = u64::try_from(baseline[0].sequence).unwrap();
    let mut idle_provider_thread = agent(
        "provider-thread",
        "provider-thread.updated",
        DONE,
        json!({"id":THREAD_REF,"appThreadId":THREAD,"providerInstanceId":INSTANCE,
            "driver":"acp","status":"idle","updatedAt":DONE}),
        false,
    );
    // The completion planner emits this event at app-thread scope.
    idle_provider_thread.run_id = None;
    idle_provider_thread.node_id = None;
    let completed = [
        agent(
            "turn",
            "provider-turn.updated",
            DONE,
            json!({"id":TURN,"providerThreadId":THREAD_REF,"nodeId":ROOT,"runAttemptId":ATTEMPT,
                "ordinal":1,"startedAt":BEFORE,"completedAt":DONE,"status":"completed","nativeTurnRef":null}),
            true,
        ),
        agent(
            "attempt",
            "run-attempt.updated",
            DONE,
            json!({"id":ATTEMPT,"runId":RUN,"rootNodeId":ROOT,"providerThreadId":THREAD_REF,
                "providerTurnId":null,"status":"completed","completedAt":DONE}),
            false,
        ),
        agent(
            "run",
            "run.updated",
            DONE,
            json!({"id":RUN,"threadId":THREAD,"activeAttemptId":ATTEMPT,"status":"completed","completedAt":DONE}),
            false,
        ),
        agent(
            "root",
            "node.updated",
            DONE,
            json!({"id":ROOT,"threadId":THREAD,"runId":RUN,"providerThreadId":THREAD_REF,
                "providerTurnId":null,"status":"completed","completedAt":DONE}),
            false,
        ),
        idle_provider_thread,
    ];
    let committed = persisted.append(None, &completed).unwrap();
    let through = u64::try_from(committed.last().unwrap().sequence).unwrap();
    let bytes = completed
        .iter()
        .map(|event| serde_json::to_vec(&event.payload).unwrap().len() as u64)
        .sum();
    let reader = Store::open(dir.path()).unwrap();
    let read_tx = reader.connection().unchecked_transaction().unwrap();
    let admitted = read_shell_replay(&read_tx, Some(after), true).unwrap();
    assert_eq!(admitted.application_head, through);
    assert_eq!(
        admitted.plan,
        ShellResumePlan::Replay {
            after_sequence: after,
            through_sequence: through,
        }
    );
    assert_eq!(
        admitted.evidence,
        Some(ShellSourceEvidence {
            event_count: completed.len() as u64,
            restored_payload_bytes: bytes,
        })
    );

    // Separately read the source rows with the normal event reader.
    // Shell admission itself never decodes or returns these records.
    let typed = EventStore::new(&reader)
        .read_agent_events(&ReadQuery {
            after_sequence: i64::try_from(after).unwrap(),
            through_sequence: Some(i64::try_from(through).unwrap()),
            thread_id: Some(THREAD.into()),
            ..ReadQuery::default()
        })
        .unwrap()
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(typed.len(), completed.len());
    for (actual, original) in typed.iter().zip(&completed) {
        assert_eq!(actual.event.payload, original.payload);
        assert_eq!(
            actual.event.base.run_id.as_ref().map(|id| id.as_str()),
            original.run_id.as_deref(),
        );
        assert_eq!(
            actual.event.base.node_id.as_ref().map(|id| id.as_str()),
            original.node_id.as_deref(),
        );
        assert_eq!(
            actual
                .event
                .base
                .provider_instance_id
                .as_ref()
                .unwrap()
                .as_str(),
            INSTANCE
        );
        assert!(actual.command_id.is_none());
    }
    assert_eq!(typed[0].event.base.driver.as_deref(), Some("acp"));
    assert_eq!(
        typed[0].event.base.raw_event_id.as_ref().unwrap().as_str(),
        "fixture-native-turn"
    );
    for index in [1, 3] {
        assert_eq!(
            typed[index].event.payload.get("providerTurnId"),
            Some(&Value::Null)
        );
        assert!(typed[index].event.base.raw_event_id.is_none());
    }

    // Compact only the observed completion prefix from a separate WAL writer.
    // An already pinned read snapshot remains coherent, not proof that a new
    // streamer can resume at this older cursor after pruning.
    let write_tx = writer.connection().unchecked_transaction().unwrap();
    let removed = committed[0].sequence;
    write_tx
        .execute(
            "DELETE FROM orchestration_events WHERE sequence<=?1",
            [removed],
        )
        .unwrap();
    prune(&write_tx, removed);
    write_tx.commit().unwrap();
    assert_eq!(
        read_shell_replay(&read_tx, Some(after), true).unwrap(),
        admitted
    );
    read_tx.rollback().unwrap();

    let fresh = reader.connection().unchecked_transaction().unwrap();
    let refused = read_shell_replay(&fresh, Some(after), true).unwrap();
    assert_eq!(refused.application_head, through);
    assert_eq!(refused.plan, ShellResumePlan::SnapshotRequired);
    assert!(refused.evidence.is_none());
}

#[test]
fn restored_prompt_budget_emits_only_resync_then_a_newer_cursor_recovers() {
    // ShellStream.ts at 02d72755 uses the same replay preflight for HTTP
    // resume and socket reconnect. Replay admission counts restored JSON,
    // not the tiny reference rows that the event table actually stores.
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    let expanded_bytes = (SHELL_REPLAY_PAYLOAD_BUDGET_BYTES / 2 + 1) as usize;
    let mut expanded = String::from("{\"prompt\":\"");
    expanded.push_str(&"x".repeat(expanded_bytes - expanded.len() - 2));
    expanded.push_str("\"}");
    event(&tx, 1, "thread", 2, "subagent.updated", &expanded);
    let reference = r#"{"promptSequence":1}"#;
    event(&tx, 2, "thread", 2, "subagent.updated", reference);

    let single = read_shell_replay(&tx, Some(1), true).unwrap();
    assert_eq!(
        single.plan,
        ShellResumePlan::Replay {
            after_sequence: 1,
            through_sequence: 2,
        }
    );
    assert_eq!(
        single.evidence,
        Some(ShellSourceEvidence {
            event_count: 1,
            restored_payload_bytes: expanded_bytes as u64,
        })
    );

    event(&tx, 3, "thread", 1, "thread.created", "{}");
    event(&tx, 4, "thread", 2, "turn-item.updated", reference);
    let refused = read_shell_replay(&tx, Some(1), true).unwrap();
    assert_eq!(refused.application_head, 4);
    assert_eq!(refused.plan, ShellResumePlan::SnapshotRequired);
    assert_eq!(
        refused.plan.resync_item(),
        Some(json!({"kind":"snapshot-required"}))
    );
    assert!(refused.evidence.is_none());

    let socket_fallback = read_shell_replay(&tx, Some(1), false).unwrap();
    assert_eq!(socket_fallback.plan, ShellResumePlan::Snapshot);
    assert!(socket_fallback.plan.resync_item().is_none());
    assert!(socket_fallback.evidence.is_none());

    // A newer snapshot at the inclusive watermark can safely resume.
    // Its restored prompt still refers outside the replay window.
    prune(&tx, 3_i64);
    let recovered = read_shell_replay(&tx, Some(3), true).unwrap();
    assert_eq!(recovered.application_head, 4);
    assert_eq!(
        recovered.plan,
        ShellResumePlan::Replay {
            after_sequence: 3,
            through_sequence: 4,
        }
    );
    assert_eq!(recovered.evidence, single.evidence);
    assert!(recovered.plan.resync_item().is_none());
}
