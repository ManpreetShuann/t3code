//! Read the canonical Send of one disposable, registered preview thread.

use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::{PreviewError, PreviewSend, identity::is_random_uuid};
use crate::services::orchestration::db::Store;

const MAX_EVENT_BYTES: i64 = 16 * 1024;
const TAGS: [&str; 7] = [
    "provider-thread.updated",
    "run.created",
    "run-attempt.created",
    "node.updated",
    "checkpoint-scope.created",
    "message.updated",
    "turn-item.updated",
];

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prompt<'a> {
    #[serde(borrow)]
    id: &'a str,
    #[serde(borrow)]
    thread_id: &'a str,
    #[serde(borrow)]
    run_id: &'a str,
    #[serde(borrow)]
    node_id: &'a str,
    role: &'a str,
    #[serde(borrow)]
    text: std::borrow::Cow<'a, str>,
    #[serde(rename = "attachments")]
    _attachments: [(); 0],
    streaming: bool,
    created_by: &'a str,
    creation_source: &'a str,
    created_at: &'a str,
    updated_at: &'a str,
}

/// The caller must already have verified registration on this same SQLite
/// snapshot. Registration seeds projection rows, not thread events, so the
/// ordinary first Send must own all seven initial versions of this stream.
pub(super) fn recover_send(
    db: &Store,
    project: Uuid,
    thread: Uuid,
    known_second: Option<&PreviewSend>,
) -> Result<Option<(Uuid, PreviewSend)>, PreviewError> {
    if db.connection().is_autocommit() {
        return Err(PreviewError::State);
    }
    if !is_random_uuid(project) || !is_random_uuid(thread) {
        return Err(PreviewError::Invalid);
    }
    let connection = db.connection();
    let thread_id = thread.to_string();
    if known_second
        .is_some_and(|send| send.project != project || send.thread_id().as_str() != thread_id)
    {
        return Err(PreviewError::State);
    }
    recover(
        connection,
        project,
        thread,
        &thread_id,
        known_second.map(|send| send.command_id().as_str()),
    )
    .map_err(|_| PreviewError::State)
}

fn recover(
    connection: &Connection,
    project: Uuid,
    thread: Uuid,
    thread_id: &str,
    known_second_id: Option<&str>,
) -> rusqlite::Result<Option<(Uuid, PreviewSend)>> {
    let mut initial = connection.prepare(
        "SELECT sequence, stream_version, application_event_version,
                CASE WHEN octet_length(event_type)<=64 THEN event_type END,
                CASE WHEN octet_length(command_id)<=128 THEN command_id END,
                CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                       AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=?2
                     THEN payload_json END
         FROM orchestration_events INDEXED BY idx_orch_events_stream_version
         WHERE aggregate_kind='thread' AND stream_id=?1
         ORDER BY stream_version LIMIT 7",
    )?;
    let mut rows = initial.query(params![thread_id, MAX_EVENT_BYTES])?;
    let mut last_sequence = 0_i64;
    let mut command = String::new();
    let mut prompt_json = String::new();
    let mut turn_item_json = String::new();
    for (index, tag) in TAGS.iter().enumerate() {
        let Some(row) = rows.next()? else {
            if index == 0 && pristine_artifacts_absent(connection, thread_id)? {
                return Ok(None);
            }
            return Err(rusqlite::Error::InvalidQuery);
        };
        let sequence: i64 = row.get(0)?;
        let row_command: String = row.get(4)?;
        if sequence <= last_sequence
            || row.get::<_, usize>(1)? != index
            || row.get::<_, i64>(2)? != 2
            || row.get::<_, String>(3)? != *tag
            || (index != 0 && row_command != command)
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if index == 0 {
            command = row_command;
        }
        last_sequence = sequence;
        let payload = row
            .get_ref(5)?
            .as_str()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if index == 5 {
            prompt_json = payload.to_owned();
        } else if index == 6 {
            turn_item_json = payload.to_owned();
        }
    }

    let Some(external) = command
        .strip_prefix("fixture-project:send:")
        .and_then(|rest| rest.split_once(':'))
        .filter(|(prefix, _)| *prefix == thread_id)
        .and_then(|(_, uuid)| Uuid::parse_str(uuid).ok())
    else {
        return Err(rusqlite::Error::InvalidQuery);
    };

    let prompt: Prompt<'_> =
        serde_json::from_str(&prompt_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let send = PreviewSend::new(project, thread, external, &prompt.text)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let target = send.target();
    if send.command_id().as_str() != command
        || prompt.id != send.message.as_str()
        || prompt.thread_id != thread_id
        || prompt.run_id != target.run.as_str()
        || prompt.node_id != target.root.as_str()
        || prompt.role != "user"
        || prompt.streaming
        || prompt.created_by != "user"
        || prompt.creation_source != "web"
        || prompt.created_at != prompt.updated_at
        || prompt.created_at.parse::<jiff::Timestamp>().is_err()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }

    let item: Value =
        serde_json::from_str(&turn_item_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if item["type"] != "user_message"
        || item["threadId"] != thread_id
        || item["runId"] != prompt.run_id
        || item["nodeId"] != prompt.node_id
        || item["messageId"] != prompt.id
        || item["text"].as_str() != Some(prompt.text.as_ref())
        || item["creationSource"] != "web"
        || item["createdBy"] != "user"
        || item["inputIntent"] != "turn_start"
        || !item["attachments"].as_array().is_some_and(Vec::is_empty)
    {
        return Err(rusqlite::Error::InvalidQuery);
    }

    // Verify the projected user prompt, accepted receipt, and global event
    // group before the caller invokes the general replay/outcome read. This
    // rules out orphan rows or oversized command siblings in that read.
    let projected: String = connection.query_row(
        "SELECT payload_json FROM orchestration_v2_projection_messages
         WHERE message_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4
           AND role='user' AND streaming=0 AND created_at=?5 AND updated_at=?5
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![
            prompt.id,
            thread_id,
            prompt.run_id,
            prompt.node_id,
            prompt.created_at,
            MAX_EVENT_BYTES
        ],
        |row| row.get(0),
    )?;
    let projected_prompt: Prompt<'_> =
        serde_json::from_str(&projected).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let valid: bool = connection.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_command_receipts
            WHERE command_id=?1 AND aggregate_kind='thread' AND aggregate_id=?2
              AND command_type='message.dispatch' AND result_sequence=?3
              AND status='accepted' AND error IS NULL AND accepted_at=?4
         ) AND (
            SELECT COUNT(*) FROM (
                SELECT 1 FROM orchestration_events INDEXED BY idx_orch_events_command_id
                WHERE command_id=?1 LIMIT 8
            )
         )=7 AND NOT EXISTS (
            SELECT 1 FROM orchestration_command_receipts INDEXED BY idx_orch_command_receipts_aggregate
            WHERE aggregate_kind='thread' AND aggregate_id=?2
              AND command_type='message.dispatch' AND command_id!=?1
              AND (?5 IS NULL OR command_id!=?5)
         )",
        params![command, thread_id, last_sequence, prompt.created_at, known_second_id],
        |row| row.get(0),
    )?;
    if !valid || projected_prompt != prompt {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(Some((external, send)))
}

fn pristine_artifacts_absent(connection: &Connection, thread: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT NOT EXISTS(
            SELECT 1 FROM orchestration_command_receipts
              WHERE aggregate_kind='thread' AND aggregate_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
         )",
        [thread],
        |row| row.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::project_preview::PreviewStore;

    #[test]
    fn truncated_or_orphaned_intake_is_not_an_empty_thread() {
        let store = PreviewStore::new().unwrap();
        let (project, thread, command) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let send =
            PreviewSend::new(project, thread, command, "réply with a newline\nplease").unwrap();
        store.register(&send).unwrap();
        assert_eq!(store.recover_first_outcome(project, thread).unwrap(), None);
        assert!(store.admit(&send).unwrap());

        for version_clause in ["AND stream_version=5", ""] {
            let tx = store.db.connection().unchecked_transaction().unwrap();
            tx.execute(
                &format!(
                    "DELETE FROM orchestration_events WHERE aggregate_kind='thread'
                     AND stream_id=?1 {version_clause}"
                ),
                [send.thread_id().as_str()],
            )
            .unwrap();
            assert!(matches!(
                recover_send(&store.db, project, thread, None),
                Err(PreviewError::State)
            ));
            tx.rollback().unwrap();
        }
        assert!(matches!(
            store.recover_first_outcome(project, thread),
            Ok(Some((id, _))) if id == command
        ));
    }

    #[tokio::test]
    async fn first_receipt_read_allows_only_the_exact_admitted_continuation() {
        use crate::services::orch_engine::project_preview::PreviewFinish;

        let mut store = PreviewStore::new().unwrap();
        let (project, thread, command, followup) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let first = PreviewSend::new(project, thread, command, "First").unwrap();
        let second = PreviewSend::new(project, thread, followup, "Second").unwrap();
        store.register(&first).unwrap();
        assert!(store.admit(&first).unwrap());
        let active = store.start_deferred_turn(&first).await.unwrap();
        let first_outcome = store
            .settle_deferred_turn(&first, active, PreviewFinish::Stop)
            .await
            .unwrap();
        assert!(store.admit_generated_continuation(&first, &second).unwrap());
        assert!(store.recover_first_outcome(project, thread).is_err());
        let (found, _, outcome) = store
            .recover_first_with_second(project, thread, Some(&second))
            .unwrap()
            .unwrap();
        assert_eq!(found, command);
        assert_eq!(outcome, first_outcome);
        let mismatched = PreviewSend::new(project, thread, followup, "Different prompt").unwrap();
        assert!(
            store
                .recover_first_with_second(project, thread, Some(&mismatched))
                .is_err()
        );

        // Even knowing the exact second receipt does not ignore other ones.
        store.db.connection().execute(
            "INSERT INTO orchestration_command_receipts
             (command_id,aggregate_kind,aggregate_id,accepted_at,result_sequence,status,command_type)
             VALUES ('unexpected-third','thread',?1,'2026-12-07T00:00:00Z',1,'accepted','message.dispatch')",
            [first.thread_id().as_str()],
        ).unwrap();
        assert!(
            store
                .recover_first_with_second(project, thread, Some(&second))
                .is_err()
        );
    }
    #[tokio::test]
    async fn reopened_terminal_run_requires_the_exact_first_receipt_sequence() {
        use crate::services::orch_engine::{
            first_send_sqlite::FirstSendOutcome, project_preview::PreviewFinish,
        };

        // Both variants use the in-process fixture and a fresh private SQLite store.
        let project = Uuid::parse_str("530edd88-aca3-49cd-b67c-9beb65e018b0").unwrap();
        let thread = Uuid::parse_str("be85d01f-ecc3-4884-9c64-2435ef43e9bf").unwrap();
        let external = Uuid::parse_str("a56d27c6-a29d-4ed0-89d1-ba80822c2115").unwrap();
        let send = PreviewSend::new(project, thread, external, "Recover this prompt").unwrap();
        for finish in [PreviewFinish::Complete, PreviewFinish::Stop] {
            let mut store = PreviewStore::new().unwrap();
            store.register(&send).unwrap();
            assert!(store.admit(&send).unwrap());
            let active = store.start_generated_turn(&send, finish).await.unwrap();
            let terminal = store.finish_generated_turn(&send, active).await.unwrap();
            assert!(matches!(
                (finish, &terminal),
                (PreviewFinish::Complete, FirstSendOutcome::Completed { .. })
                    | (PreviewFinish::Stop, FirstSendOutcome::Interrupted)
            ));
            let expected = (external, terminal);
            let set_sequence = |store: &PreviewStore, value: i64| {
                assert_eq!(
                    store
                        .db
                        .connection()
                        .execute(
                            "UPDATE orchestration_command_receipts SET result_sequence=?1
                             WHERE command_id=?2",
                            params![value, send.command_id().as_str()],
                        )
                        .unwrap(),
                    1
                );
            };
            let canonical: i64 = store
                .db
                .connection()
                .query_row(
                    "SELECT result_sequence FROM orchestration_command_receipts WHERE command_id=?1",
                    [send.command_id().as_str()],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(canonical > 1);
            store.reopen().unwrap();
            assert_eq!(
                store
                    .recover_first_outcome(project, thread)
                    .unwrap()
                    .as_ref(),
                Some(&expected)
            );

            // An accepted-looking receipt points at an earlier event of the
            // same command, not its exact intake end. Neither terminal state
            // makes that stale receipt equivalent.
            set_sequence(&store, canonical - 1);
            store.reopen().unwrap();
            assert_eq!(
                store.recover_first_outcome(project, thread),
                Err(PreviewError::State)
            );
            assert!(store.db.connection().is_autocommit());

            set_sequence(&store, canonical);
            store.reopen().unwrap();
            assert_eq!(
                store.recover_first_outcome(project, thread).unwrap(),
                Some(expected)
            );
        }
    }
}
