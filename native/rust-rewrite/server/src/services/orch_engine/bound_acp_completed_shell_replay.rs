//! Snapshot/replay for the one completed, original root bound to this owner.
//! Never builds a sidebar row from provider events or an in-flight run.
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use crate::services::orch_engine::{
    dormant_shell_snapshot::DormantShellStream, shell_replay_sqlite::read_shell_replay,
    subscribe_shell::ShellResumePlan,
};

use super::{
    BoundAcpOwnedStore, BoundAcpStart, FirstSendRequest, ServerCommand, Stored,
    read_completed_shell_in, refused,
};

/// Only a previously authorized actor may call this. An absent completed
/// view stays absent; callers can continue waiting without moving a cursor.
pub(in crate::services::orch_engine) fn read_completed_shell_replay(
    owner: &BoundAcpOwnedStore,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    after_sequence: Option<u64>,
    http_snapshot_fallback: bool,
    request_completion_marker: bool,
) -> Stored<Option<DormantShellStream>> {
    let tx = owner.store().connection().unchecked_transaction()?;
    let Some(shell) = read_completed_shell_in(&tx, owner, binding, command, request)? else {
        return Ok(None);
    };
    let stream = frame_completed_shell(
        &tx,
        binding.thread().as_str(),
        shell,
        after_sequence,
        http_snapshot_fallback,
        request_completion_marker,
    )?;
    tx.commit()?;
    Ok(Some(stream))
}

fn frame_completed_shell(
    tx: &Transaction<'_>,
    thread: &str,
    mut shell: Value,
    cursor: Option<u64>,
    http_snapshot_fallback: bool,
    marker: bool,
) -> Stored<DormantShellStream> {
    let head = shell["snapshotSequence"].as_u64().ok_or_else(refused)?;
    let source = read_shell_replay(tx, cursor, http_snapshot_fallback).map_err(|_| refused())?;
    if head == 0 || head != source.application_head {
        return Err(refused());
    }

    // Only the exact accepted pre-Send startup cursor and the current head
    // belong to this limited replay seam. Other cursors can resnapshot but
    // may not be treated as a trustworthy partial replay of the bound thread.
    let mut items = if cursor == Some(head) {
        if source.plan
            != (ShellResumePlan::Replay {
                after_sequence: head,
                through_sequence: head,
            })
        {
            return Err(refused());
        }
        Vec::new()
    } else if let Some(cursor) = cursor.filter(|cursor| *cursor < head) {
        if source.plan
            == (ShellResumePlan::Replay {
                after_sequence: cursor,
                through_sequence: head,
            })
            && cursor == startup_sequence(tx, thread)?
        {
            let evidence = source.evidence.ok_or_else(refused)?;
            prove_exact_thread_window(tx, thread, cursor, head, evidence.event_count)?;
            let [row] = shell["threads"].as_array().ok_or_else(refused)?.as_slice() else {
                return Err(refused());
            };
            if row["id"].as_str() != Some(thread) || !row["archivedAt"].is_null() {
                return Err(refused());
            }
            // Pinned ShellStream coalesces by aggregate and then refetches its
            // bounded row. All qualifying events here have the same aggregate.
            vec![json!({"kind":"thread.updated","location":"active","sequence":head,"thread":row})]
        } else {
            initial_or_fallback(&mut shell, true, http_snapshot_fallback)
        }
    } else {
        initial_or_fallback(&mut shell, cursor.is_some(), http_snapshot_fallback)
    };

    let finish_after_ack = items.as_slice() == [json!({"kind":"snapshot-required"})];
    if marker && !finish_after_ack {
        items.push(json!({"kind":"synchronized"}));
    }
    Ok(DormantShellStream {
        head,
        items,
        finish_after_ack,
    })
}

fn initial_or_fallback(shell: &mut Value, has_cursor: bool, fallback: bool) -> Vec<Value> {
    if has_cursor && fallback {
        return vec![json!({"kind":"snapshot-required"})];
    }
    if let Some(snapshot) = shell.as_object_mut() {
        // Identity digest belongs to the HTTP shell envelope only.
        snapshot.remove("projectIdentities");
    }
    vec![json!({"kind":"snapshot","snapshot":shell.take()})]
}

fn startup_sequence(tx: &Transaction<'_>, thread: &str) -> Stored<u64> {
    let sequence: i64 = tx
        .query_row(
            "SELECT e.sequence FROM orchestration_events e
             JOIN orchestration_command_receipts r ON r.result_sequence=e.sequence
             WHERE e.aggregate_kind='thread' AND e.stream_id=?1 AND e.stream_version=0
               AND e.event_type='thread.created' AND e.application_event_version=2
               AND r.aggregate_kind='thread' AND r.aggregate_id=e.stream_id
               AND r.command_type='thread.create' AND r.status='accepted' AND r.error IS NULL
               AND r.command_id=e.command_id AND r.command_id=e.correlation_id
               AND e.causation_event_id IS NULL AND r.accepted_at=e.occurred_at",
            [thread],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    u64::try_from(sequence)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(refused)
}

fn prove_exact_thread_window(
    tx: &Transaction<'_>,
    thread: &str,
    cursor: u64,
    head: u64,
    expected: u64,
) -> Stored<()> {
    let mut stmt = tx.prepare(
        "SELECT sequence, aggregate_kind, stream_id, application_event_version, event_type
         FROM orchestration_events
         INDEXED BY idx_orchestration_events_application_high_water
         WHERE sequence>?1 AND sequence<=?2
           AND (aggregate_kind='project' OR (application_event_version=2 AND aggregate_kind='thread'))
         ORDER BY sequence ASC",
    )?;
    let mut rows = stmt.query(params![cursor as i64, head as i64])?;
    let mut count = 0;
    let mut last = cursor;
    while let Some(row) = rows.next()? {
        let sequence = u64::try_from(row.get::<_, i64>(0)?).map_err(|_| refused())?;
        if sequence <= last
            || row.get::<_, String>(1)? != "thread"
            || row.get::<_, String>(2)? != thread
            || row.get::<_, i64>(3)? != 2
            || !supported_event(&row.get::<_, String>(4)?)
        {
            return Err(refused());
        }
        last = sequence;
        count += 1;
    }
    if count != expected || last != head || count == 0 {
        return Err(refused());
    }
    Ok(())
}

fn supported_event(kind: &str) -> bool {
    matches!(
        kind,
        "thread.metadata-updated"
            | "provider-thread.updated"
            | "provider-session.attached"
            | "provider-session.updated"
            | "provider-turn.updated"
            | "run.created"
            | "run.updated"
            | "run-attempt.created"
            | "run-attempt.updated"
            | "node.updated"
            | "checkpoint-scope.created"
            | "message.updated"
            | "turn-item.updated"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orchestration::db::Store;

    fn fixture() -> Store {
        let store = Store::open_memory().unwrap();
        store.connection().execute_batch(
            "INSERT INTO orchestration_events (sequence,event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,command_id,correlation_id,actor_kind,payload_json,metadata_json,application_event_version) VALUES
               (1,'a','project','p',0,'project.created','t',NULL,NULL,'user','{}','{}',1),
               (2,'b','thread','th',0,'thread.created','t','create','create','user','{}','{}',2),
               (3,'c','thread','th',1,'run.created','t',NULL,NULL,'user','{}','{}',2),
               (4,'d','thread','th',2,'legacy','t',NULL,NULL,'user','{}','{}',1),
               (5,'e','thread','th',3,'run.updated','t',NULL,NULL,'user','{}','{}',2);
             INSERT INTO orchestration_command_receipts (command_id,aggregate_kind,aggregate_id,accepted_at,result_sequence,status,command_type)
               VALUES ('create','thread','th','t',2,'accepted','thread.create');"
        ).unwrap();
        store
    }

    fn shell() -> Value {
        json!({"snapshotSequence":5,"projectIdentities":"http-only",
            "threads":[{"id":"th","archivedAt":null,"latestRunId":"run"}]})
    }

    #[test]
    fn bound_completed_shell_catches_up_only_from_proved_startup_head() {
        let store = fixture();
        let tx = store.connection().unchecked_transaction().unwrap();
        let replay = frame_completed_shell(&tx, "th", shell(), Some(2), true, true).unwrap();
        assert_eq!(replay.head, 5);
        assert!(!replay.finish_after_ack);
        assert_eq!(
            replay.items,
            vec![
                json!({"kind":"thread.updated","sequence":5,"location":"active","thread":shell()["threads"][0]}),
                json!({"kind":"synchronized"})
            ]
        );
        let caught_up = frame_completed_shell(&tx, "th", shell(), Some(5), true, true).unwrap();
        assert_eq!(caught_up.items, [json!({"kind":"synchronized"})]);
        for cursor in [1, 3, 4, 6] {
            let unavailable =
                frame_completed_shell(&tx, "th", shell(), Some(cursor), true, true).unwrap();
            assert!(unavailable.finish_after_ack);
            assert_eq!(unavailable.items, [json!({"kind":"snapshot-required"})]);
        }
        for cursor in [None, Some(3)] {
            let initial = frame_completed_shell(&tx, "th", shell(), cursor, false, true).unwrap();
            assert_eq!(initial.items[0]["kind"], "snapshot");
            assert_eq!(initial.items[0]["snapshot"]["snapshotSequence"], 5);
            assert!(
                initial.items[0]["snapshot"]
                    .get("projectIdentities")
                    .is_none()
            );
        }
    }

    #[test]
    fn bound_completed_shell_refuses_unproved_replay_and_wrong_application_head() {
        for corrupt in [
            "UPDATE orchestration_events SET stream_id='other' WHERE sequence=3",
            "UPDATE orchestration_events SET event_type='thread.pinned' WHERE sequence=3",
            "UPDATE orchestration_events SET aggregate_kind='project' WHERE sequence=3",
            "UPDATE orchestration_events SET command_id='other' WHERE sequence=2",
            "UPDATE orchestration_events SET application_event_version=1 WHERE sequence=5",
        ] {
            let store = fixture();
            store.connection().execute_batch(corrupt).unwrap();
            let tx = store.connection().unchecked_transaction().unwrap();
            assert!(
                frame_completed_shell(&tx, "th", shell(), Some(2), true, true).is_err(),
                "{corrupt}"
            );
        }
    }
}
