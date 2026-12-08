//! Read back the actually settled private launch, then close the sole writer
//! and verify the same inert result on a read-only handle to the same file.

use super::*;
pub(super) use crate::services::orch_engine::bound_acp_event_shell_reopen::root_launch_file::PrivateRootLaunchFile;
use crate::services::orchestration::{
    events::{EventStore, ReadQuery},
    receipts::{Aggregate, ReceiptStore},
};

impl CompletedPrivateRootLaunch {
    pub(in crate::services::orch_engine) fn reopen_private_completed_root(self) -> Stored<Value> {
        let release = self.grant.released;
        let parts = release.seed.into_parts();
        let thread = parts.thread.as_str().to_owned();
        let run = parts.run.as_str().to_owned();
        let launch = parts.command.as_str().to_owned();
        let launch_seq = i64::try_from(parts.sequence).map_err(|_| refused())?;
        let provider_thread = parts.provider_thread.as_str().to_owned();
        let session = parts.provider_session.as_str().to_owned();
        let [user_message] = parts.preparing["messages"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let user_message = user_message.clone();
        let [user_item, _] = parts.preparing["turnItems"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let user_item = user_item.clone();
        let prep = &release.witness.payloads[2];
        let [reply, assistant, turn, _, terminal, _, provider] = self.events.as_slice() else {
            return Err(refused());
        };
        let release_seq = i64::try_from(release.sequence).map_err(|_| refused())?;
        let running_seq = i64::try_from(self.running.sequence).map_err(|_| refused())?;
        if release_seq >= running_seq
            || turn.event.payload["nativeThreadRef"]
                != self.running.event.payload["nativeThreadRef"]
            || turn.event.payload["ordinal"] != 1
            || terminal.event.payload["status"] != "completed"
            || provider.event.payload["providerSessionId"].as_str() != Some(session.as_str())
        {
            return Err(refused());
        }
        let done = turn.event.payload["completedAt"]
            .as_str()
            .ok_or_else(refused)?;
        let checkpoint = format!("effect:checkpoint.capture:{run}");
        let checkpoint_command = format!("command:{checkpoint}");
        let start_request = self.grant.lease.request.to_wire().to_string();

        self.file.reopen_equal(parts, |store| {
            let log = EventStore::new(store);
            let release_row = ReceiptStore::new(store)
                .get(release.command.as_str())?
                .ok_or_else(refused)?;
            if release_row.command_id != release.command.as_str()
                || release_row.aggregate_kind != Aggregate::Thread
                || release_row.aggregate_id != thread
                || release_row.command_type != "prepared-run.release"
                || release_row.result_sequence != release_seq
                || release_row.accepted_at != release.witness.occurred_at.as_str()
                || release_row.status != "accepted"
                || release_row.error.is_some()
            {
                return Err(refused());
            }
            let original = log.read_agent_events(&ReadQuery {
                thread_id: Some(thread.clone()),
                command_id: Some(launch.clone()),
                limit: Some(9),
                ..Default::default()
            })?;
            if original.len() != 8
                || original.last().map(|r| r.sequence) != Some(launch_seq)
                || original[5].event["payload"] != user_message
                || original[6].event["payload"] != user_item
            {
                return Err(refused());
            }
            let released = log.read_agent_events(&ReadQuery {
                thread_id: Some(thread.clone()),
                command_id: Some(release.command.as_str().to_owned()),
                limit: Some(5),
                ..Default::default()
            })?;
            if released.len() != 4
                || released.last().map(|r| r.sequence) != Some(release_seq)
                || !released.iter().zip(&release.witness.payloads)
                    .all(|(stored, exact)| stored.event["payload"] == *exact)
            {
                return Err(refused());
            }
            let suffix = log.read_agent_events(&ReadQuery {
                after_sequence: running_seq - 1,
                thread_id: Some(thread.clone()),
                limit: Some(9),
                ..Default::default()
            })?;
            if suffix.len() != 8
                || !suffix.iter().zip(std::iter::once(&self.running).chain(&self.events)).all(
                    |(record, expected)| {
                        u64::try_from(record.sequence).ok() == Some(expected.sequence)
                            && record.command_id.as_deref()
                                == expected.command_id.as_ref().map(CommandId::as_str)
                            && record.event == expected.event.to_wire()
                    },
                )
            {
                return Err(refused());
            }
            let conn = store.connection();
            let exact: bool = conn.query_row(
                "SELECT (SELECT count(*) FROM orchestration_events)=27
                 AND (SELECT count(*) FROM orchestration_command_receipts)=3
                 AND (SELECT count(*) FROM orchestration_v2_effect_outbox)=2
                 AND (SELECT count(*) FROM orchestration_v2_projection_messages)=2
                 AND (SELECT count(*) FROM orchestration_v2_projection_turn_items)=3
                 AND (SELECT count(*) FROM orchestration_v2_turn_item_positions)=3
                 AND (SELECT count(*) FROM orchestration_v2_projection_provider_turns)=1
                 AND (SELECT count(*) FROM orchestration_v2_projection_provider_session_bindings)=1
                 AND EXISTS (SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
                              WHERE thread_id=?1 AND provider_session_id=?2)
                 AND EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox
                              WHERE thread_id=?1 AND effect_id=?3 AND command_id=?4
                                AND effect_type='provider-turn.start' AND payload_json=?5
                                AND status='succeeded' AND attempt_count=1
                                AND completed_at>=?6 AND completed_at=updated_at
                                AND lease_owner IS NULL AND lease_expires_at IS NULL
                                AND last_error IS NULL)
                 AND EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox
                              WHERE thread_id=?1 AND effect_id=?7 AND command_id=?8
                                AND effect_type='checkpoint.capture' AND status='pending'
                                AND attempt_count=0 AND lease_owner IS NULL AND completed_at IS NULL
                                AND json_extract(payload_json,'$.runId')=?9
                                AND json_extract(payload_json,'$.scopeId')=?10)",
                params![thread, session, release.witness.effect.as_str(), release.command.as_str(),
                        start_request, done, checkpoint, checkpoint_command, run,
                        id(&release.witness.payloads[0])?],
                |row| row.get(0),
            )?;
            if !exact {
                return Err(refused());
            }
            let read_pair = |sql: &str, record: &Value| {
                let value = read_payload(conn, sql, params![id(record)?, thread])?;
                if &value != record {
                    return Err(refused());
                }
                Ok(value)
            };
            let user = read_pair(
                "SELECT payload_json FROM orchestration_v2_projection_messages
                 WHERE message_id=?1 AND thread_id=?2 AND role='user' AND streaming=0",
                &user_message,
            )?;
            let reply = read_pair(
                "SELECT payload_json FROM orchestration_v2_projection_messages
                 WHERE message_id=?1 AND thread_id=?2 AND role='assistant' AND streaming=0",
                &reply.event.payload,
            )?;
            let read_item = |ordinal: i64, kind: &str, record: &Value| {
                let value = read_payload(conn,
                    "SELECT i.payload_json FROM orchestration_v2_projection_turn_items AS i
                     JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
                     WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.run_id=?3
                       AND i.ordinal=?4 AND i.type=?5 AND i.status='completed'",
                    params![id(record)?, thread, run, ordinal, kind],
                )?;
                if &value != record { return Err(refused()); }
                Ok(value)
            };
            let items = [
                read_item(1_000_001, "user_message", &user_item)?,
                read_item(1_000_002, "command_execution", prep)?,
                read_item(1_000_003, "assistant_message", &assistant.event.payload)?,
            ];
            let completed = read_pair(
                "SELECT payload_json FROM orchestration_v2_projection_runs
                 WHERE run_id=?1 AND thread_id=?2 AND status='completed'",
                &terminal.event.payload,
            )?;
            let native_turn = read_payload(conn,
                "SELECT payload_json FROM orchestration_v2_projection_provider_turns
                 WHERE provider_turn_id=?1 AND thread_id=?2 AND provider_thread_id=?3
                   AND ordinal=1 AND status='completed' AND completed_at=?4",
                params![id(&turn.event.payload)?, thread, provider_thread, done],
            )?;
            if native_turn != turn.event.payload {
                return Err(refused());
            }
            Ok(json!([[user, reply], items, completed, native_turn]))
        })
    }
}

fn read_payload(
    conn: &rusqlite::Connection,
    sql: &str,
    bindings: impl rusqlite::Params,
) -> Stored<Value> {
    let row: String = conn.query_row(sql, bindings, |row| row.get(0))?;
    if row.len() > 131_072 {
        return Err(refused());
    }
    serde_json::from_str(&row).map_err(|_| refused())
}
