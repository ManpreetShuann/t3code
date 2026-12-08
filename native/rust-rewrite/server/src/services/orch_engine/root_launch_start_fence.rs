//! Private generation-one lease; does not deliver or acknowledge an effect.
#[path = "root_launch_prompt.rs"]
pub(in crate::services::orch_engine) mod prompt;
#[path = "root_launch_running_sqlite.rs"]
mod running_sqlite;

use std::{path::Path, sync::Arc, time::Duration};

use rusqlite::{Connection, OpenFlags, params};

use super::*;
use crate::services::{
    orch_engine::{
        effect::EffectStatus,
        outbox::{ClaimRequest, EffectRow},
        run_start_sqlite::RunStartTarget,
        start_claim_delivery_sqlite::{StartDeliveryClaim, require_current_start_claim},
    },
    orchestration::db::DATABASE_FILE,
};

/// Holds the single sealed owner and its exact first lease. There is no clone,
/// outbox accessor, or conversion into an ordinary provider owner.
pub(in crate::services::orch_engine) struct ClaimedRootLaunchStart {
    released: ReleasedRootLaunch,
    lease: EffectRow,
    peer_open_attempted: bool,
}

/// Checked ready/idle facts and their exact single in-memory wire owner.
/// Holding this is not a prompt grant or a durable Running receipt.
pub(in crate::services::orch_engine) struct OpenedPrivateRootLaunchPeer {
    binding: crate::services::orch_engine::bound_acp_start::BoundAcpStart,
    live: Arc<dyn crate::services::orch_engine::provider::ProviderSession>,
}

impl OpenedPrivateRootLaunchPeer {
    pub(in crate::services::orch_engine) fn binding(
        &self,
    ) -> &crate::services::orch_engine::bound_acp_start::BoundAcpStart {
        &self.binding
    }
}

impl ReleasedRootLaunch {
    pub(in crate::services::orch_engine) async fn claim_private_root_start(
        self,
    ) -> Stored<ClaimedRootLaunchStart> {
        self.verify_start(None)?;
        let seed = &self.seed.0;
        let path = seed.directory.path().join("state").join(DATABASE_FILE);
        let actual = seed.store.connection().path().map(Path::new);
        if actual != Some(path.as_path()) {
            return Err(refused());
        }
        // This connection exists solely for the scoped relational claim. It
        // cannot create a replacement store, and no other consumer sees it.
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let worker_id = format!("private-root-launch-{}", Uuid::new_v4());
        let lease = SqliteOutbox::new(connection)
            .claim_fresh_scoped_start(
                &ClaimRequest {
                    worker_id: worker_id.clone(),
                    exclude_restart_continuations: true,
                    ..Default::default()
                },
                &self.witness.effect,
                &self.command,
                &seed.thread,
                &seed.run,
            )
            .await
            .map_err(|_| refused())?
            .ok_or_else(refused)?;
        if lease.lease_owner.as_deref() != Some(worker_id.as_str()) {
            return Err(refused());
        }
        // Do not release/requeue a claim on a failed readback. This isolated
        // grant never reaches an actor and the consumed store is dropped.
        self.verify_start(Some(&lease))?;
        Ok(ClaimedRootLaunchStart {
            released: self,
            lease,
            peer_open_attempted: false,
        })
    }

    fn verify_start(&self, lease: Option<&EffectRow>) -> Stored<()> {
        let tx = self.seed.0.store.connection().unchecked_transaction()?;
        self.verify_start_in(&tx, lease)?;
        tx.commit().map_err(Into::into)
    }

    // The writer takes an immediate transaction before this same proof.
    fn verify_start_in(&self, tx: &Transaction<'_>, lease: Option<&EffectRow>) -> Stored<()> {
        let seed = &self.seed.0;
        let receipts = ReceiptStore::on_connection(tx);
        for (command, kind, sequence, time) in [
            (
                &seed.command,
                "thread.create",
                seed.sequence,
                seed.preparing["updatedAt"].as_str().ok_or_else(refused)?,
            ),
            (
                &self.command,
                "prepared-run.release",
                self.sequence,
                self.witness.occurred_at.as_str(),
            ),
        ] {
            let r = receipts.get(command.as_str())?.ok_or_else(refused)?;
            if r.aggregate_kind != Aggregate::Thread
                || r.aggregate_id != seed.thread.as_str()
                || r.command_type != kind
                || r.status != "accepted"
                || r.error.is_some()
                || r.accepted_at != time
                || safe_sequence(r.result_sequence)? != sequence
            {
                return Err(refused());
            }
        }

        let thread = seed.thread.as_str();
        let intact: bool = tx.query_row(
            "SELECT
             (SELECT COUNT(*) FROM orchestration_command_receipts)=3
             AND (SELECT COUNT(*) FROM orchestration_events)=13
             AND (SELECT MAX(sequence) FROM orchestration_events)=?1
             AND (SELECT COUNT(*) FROM orchestration_events WHERE command_id=?2 AND stream_id=?3
                AND aggregate_kind='thread' AND actor_kind='server' AND application_event_version=2)=8
             AND EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?2 AND stream_id=?3
                AND stream_version=7 AND event_type='turn-item.updated' AND sequence=?4)
             AND EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?5 AND workspace_root=?6
                AND archived_at IS NULL AND deleted_at IS NULL)
             AND (SELECT COUNT(*) FROM orchestration_v2_effect_outbox)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_threads)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_runs)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_nodes)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_run_attempts)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_messages)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_provider_threads)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_checkpoint_scopes)=1
             AND (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items)=2
             AND (SELECT COUNT(*) FROM orchestration_v2_turn_item_positions)=2
             AND NOT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_provider_sessions
                UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
                UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns
                UNION ALL SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention'
             )",
             params![self.sequence, seed.command.as_str(), thread, seed.sequence,
                     seed.project.as_str(), seed.cwd.to_str().ok_or_else(refused)?],
             |row| row.get(0),
        )?;
        if !intact {
            return Err(refused());
        }

        let [checkpoint, node, prep, run] = &self.witness.payloads;
        for (i, (kind, value, projection_sql)) in [
            (
                "checkpoint-scope.created",
                checkpoint,
                "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
              WHERE scope_id=?1 AND thread_id=?2 AND kind='root_run'",
            ),
            (
                "node.updated",
                node,
                "SELECT payload_json FROM orchestration_v2_projection_nodes
              WHERE node_id=?1 AND thread_id=?2 AND status='pending'
              AND checkpoint_scope_id=json_extract(payload_json, '$.checkpointScopeId')",
            ),
            (
                "turn-item.updated",
                prep,
                "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
              JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
              WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.ordinal=1000002
              AND i.type='command_execution' AND i.status='completed'",
            ),
            (
                "run.updated",
                run,
                "SELECT payload_json FROM orchestration_v2_projection_runs
              WHERE run_id=?1 AND thread_id=?2 AND status='starting'",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let version = i64::try_from(i).map_err(|_| refused())? + 8;
            let (seq, payload): (i64, String) = tx.query_row(
                "SELECT sequence,payload_json FROM orchestration_events WHERE
                 command_id=?1 AND correlation_id=?1 AND stream_id=?2
                 AND aggregate_kind='thread' AND stream_version=?3 AND event_type=?4
                 AND actor_kind='server' AND application_event_version=2
                 AND causation_event_id IS NULL AND occurred_at=?5 AND octet_length(payload_json)<=65536",
                params![self.command.as_str(), thread, version, kind, self.witness.occurred_at.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if safe_sequence(seq)? <= seed.sequence
                || (i == 3 && safe_sequence(seq)? != self.sequence)
                || serde_json::from_str::<Value>(&payload).map_err(|_| refused())? != *value
            {
                return Err(refused());
            }
            assert_projection(tx, projection_sql, thread, value)?;
        }

        let [attempt] = seed.preparing["attempts"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let [message] = seed.preparing["messages"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let [provider_thread] = seed.preparing["providerThreads"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let [user_item, initial_prep] = seed.preparing["turnItems"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let [initial_run] = seed.preparing["runs"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        let [initial_node] = seed.preparing["nodes"]
            .as_array()
            .ok_or_else(refused)?
            .as_slice()
        else {
            return Err(refused());
        };
        for (index, (kind, value)) in [
            ("thread.created", &seed.preparing["thread"]),
            ("provider-thread.updated", provider_thread),
            ("run.created", initial_run),
            ("run-attempt.created", attempt),
            ("node.updated", initial_node),
            ("message.updated", message),
            ("turn-item.updated", user_item),
            ("turn-item.updated", initial_prep),
        ]
        .into_iter()
        .enumerate()
        {
            let version = i64::try_from(index).map_err(|_| refused())?;
            let payload: String = tx.query_row(
                "SELECT payload_json FROM orchestration_events WHERE
                 command_id=?1 AND correlation_id=?1 AND stream_id=?2
                 AND aggregate_kind='thread' AND stream_version=?3 AND event_type=?4
                 AND actor_kind='server' AND application_event_version=2
                 AND causation_event_id IS NULL AND occurred_at=?5 AND octet_length(payload_json)<=65536",
                params![seed.command.as_str(), thread, version, kind,
                    seed.preparing["updatedAt"].as_str().ok_or_else(refused)?],
                |row| row.get(0),
            )?;
            if serde_json::from_str::<Value>(&payload).map_err(|_| refused())? != *value {
                return Err(refused());
            }
        }
        for (sql, value) in [
            (
                "SELECT payload_json FROM orchestration_v2_projection_threads
              WHERE thread_id=?1 AND thread_id=?2 AND archived_at IS NULL AND deleted_at IS NULL",
                &seed.preparing["thread"],
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_run_attempts
              WHERE attempt_id=?1 AND thread_id=?2 AND status='pending'",
                attempt,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_messages
              WHERE message_id=?1 AND thread_id=?2 AND role='user' AND streaming=0",
                message,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_provider_threads
              WHERE provider_thread_id=?1 AND thread_id=?2 AND status='not_loaded'",
                provider_thread,
            ),
            (
                "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
              JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
              WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.ordinal=1000001
              AND i.type='user_message' AND i.status='completed'",
                user_item,
            ),
        ] {
            assert_projection(tx, sql, thread, value)?;
        }

        if let Some(lease) = lease {
            let current_command: String = tx.query_row(
                "SELECT command_id FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
                [self.witness.effect.as_str()],
                |row| row.get(0),
            )?;
            if current_command != self.command.as_str()
                || lease.command_id != self.command
                || lease.id != self.witness.effect
                || lease.thread_id != seed.thread
                || lease.status != EffectStatus::Running
                || lease.attempt_count != 1
            {
                return Err(refused());
            }
            let attempt = RunAttemptId::new(id(attempt)?);
            let root = NodeId::new(id(node)?);
            require_current_start_claim(
                tx,
                &StartDeliveryClaim {
                    effect: &lease.id,
                    worker_id: lease.lease_owner.as_deref().ok_or_else(refused)?,
                    claim_attempt_count: 1,
                },
                &RunStartTarget {
                    thread: &seed.thread,
                    run: &seed.run,
                    attempt: &attempt,
                    root_node: &root,
                    provider_thread: &seed.provider_thread,
                    provider_session: &seed.provider_session,
                    instance: &seed.instance,
                    driver: "acp",
                },
            )?;
        }
        Ok(())
    }
}

impl ClaimedRootLaunchStart {
    /// Open exactly one injected fixture peer, only after the real durable
    /// claim is rechecked. Errors and cancellation never allow a second open.
    /// This captures authentic ready/idle facts but never sends a prompt.
    pub(in crate::services::orch_engine) async fn open_private_root_fixture_peer(
        &mut self,
        peer: tokio::io::DuplexStream,
    ) -> Stored<OpenedPrivateRootLaunchPeer> {
        use crate::{
            acp_provider_adapter::open_released_root_fixture_peer,
            services::orch_engine::{
                bound_acp_model_policy::{BoundAcpModelPreference, authorize_first_model},
                bound_acp_start::BoundAcpStart,
                provider::{EnsureThreadInput, OpenSessionInput, ProviderSession},
            },
        };

        if self.peer_open_attempted {
            return Err(refused());
        }
        self.require_current_private_root_start()?;
        self.peer_open_attempted = true;
        let parts = &self.released.seed.0;
        let model = parts.preparing["thread"]["modelSelection"]
            .as_object()
            .ok_or_else(refused)?;
        let requested = model
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(refused)?;
        let proof = self.released.wire_identity();
        let live = tokio::time::timeout(
            Duration::from_secs(25),
            open_released_root_fixture_peer(
                &parts.instance,
                OpenSessionInput {
                    thread_id: parts.thread.clone(),
                    provider_session_id: parts.provider_session.clone(),
                    model_selection: model.clone(),
                    runtime_policy: Default::default(),
                    rest: Default::default(),
                },
                &parts.cwd,
                &proof,
                peer,
            ),
        )
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?;
        authorize_first_model(
            BoundAcpModelPreference::Exact(requested),
            live.confirmed_startup_model(),
            true,
        )
        .map_err(|_| refused())?;
        let idle = live
            .ensure_thread(EnsureThreadInput {
                thread_id: parts.thread.clone(),
                model_selection: model.clone(),
                runtime_policy: Default::default(),
                rest: Default::default(),
            })
            .await
            .map_err(|_| refused())?;
        let binding = BoundAcpStart::capture(
            &parts.project,
            &parts.thread,
            &parts.provider_session,
            &parts.instance,
            &parts.cwd,
            live.provider_session(),
            &idle,
        )?;
        let observed = binding.ready()["createdAt"]
            .as_str()
            .ok_or_else(refused)?
            .parse::<jiff::Timestamp>()
            .map_err(|_| refused())?;
        let release = self
            .released
            .witness
            .occurred_at
            .as_str()
            .parse::<jiff::Timestamp>()
            .map_err(|_| refused())?;
        if binding.provider_thread() != &parts.provider_thread || observed < release {
            return Err(refused());
        }
        self.require_current_private_root_start()?;
        Ok(OpenedPrivateRootLaunchPeer { binding, live })
    }

    /// A future launch-aware caller must use this immediately before delivery;
    /// this is only a local claim fence and says nothing about peer observation.
    pub(in crate::services::orch_engine) fn require_current_private_root_start(
        &self,
    ) -> Stored<()> {
        self.released.verify_start(Some(&self.lease))
    }
}

fn assert_projection(tx: &Transaction<'_>, sql: &str, thread: &str, value: &Value) -> Stored<()> {
    let payload: String = tx.query_row(sql, params![id(value)?, thread], |row| row.get(0))?;
    if payload.len() > 65_536
        || serde_json::from_str::<Value>(&payload).map_err(|_| refused())? != *value
    {
        return Err(refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn released_launch_fixture_opens_once_and_keeps_the_exact_ready_identity() {
        use crate::acp_transport::{AcpTransport, Frame};
        use tokio::{
            io::{AsyncReadExt, BufReader, duplex, split},
            sync::oneshot,
            time::timeout,
        };

        let mut grant = super::super::tests::seed()
            .release_private_root()
            .unwrap()
            .claim_private_root_start()
            .await
            .unwrap();
        let seed = &grant.released.seed.0;
        let cwd = seed.cwd.to_str().unwrap().to_owned();
        let model = seed.preparing["thread"]["modelSelection"]["model"]
            .as_str()
            .unwrap()
            .to_owned();
        let provider_thread = seed.provider_thread.clone();
        let provider_session = seed.provider_session.clone();

        let (input, peer) = duplex(4096);
        let (done, stop) = oneshot::channel();
        let mock = tokio::spawn(async move {
            let (read, write) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(read), write);
            for (expected, response) in [
                (
                    "initialize",
                    json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
                ),
                (
                    "session/new",
                    json!({"sessionId":"fixture-release-ready","configOptions":[{
                        "configId":"model","name":"Fixture","category":"model","type":"select",
                        "currentValue":model,"options":[{"value":model,"name":"Fixture"}]
                    }]}),
                ),
            ] {
                let Some(Frame::Request {
                    id,
                    method,
                    params: Some(params),
                }) = peer.read_frame().await.unwrap()
                else {
                    panic!("expected exact in-memory ACP startup");
                };
                assert_eq!(method, expected);
                if expected == "session/new" {
                    assert_eq!(params, json!({"cwd":cwd,"mcpServers":[]}));
                }
                peer.write_frame(&Frame::Success {
                    id,
                    result: response,
                })
                .await
                .unwrap();
            }
            stop.await.unwrap();
            // A ready handshake is not a prompt grant. Releasing the sole
            // retained wire owner yields EOF, not another frame.
            assert!(peer.read_frame().await.unwrap().is_none());
        });

        let opened = timeout(
            Duration::from_secs(3),
            grant.open_private_root_fixture_peer(input),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(opened.binding.provider_thread(), &provider_thread);
        assert_eq!(opened.binding.ready()["id"], provider_session.as_str());
        assert_eq!(opened.binding.native_session(), "fixture-release-ready");
        assert!(opened.live.confirmed_startup_model().is_some());
        grant.require_current_private_root_start().unwrap();

        let (duplicate, mut untouched) = duplex(4096);
        assert!(
            grant
                .open_private_root_fixture_peer(duplicate)
                .await
                .is_err()
        );
        let mut bytes = Vec::new();
        timeout(Duration::from_secs(1), untouched.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert!(bytes.is_empty());
        done.send(()).unwrap();
        drop(opened);
        timeout(Duration::from_secs(3), mock)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn private_launch_claim_is_generation_one_and_refuses_drift_or_reacquisition() {
        let bad = super::super::tests::seed().release_private_root().unwrap();
        bad.seed
            .0
            .store
            .connection()
            .execute(
                "UPDATE orchestration_v2_projection_messages SET payload_json='{}'",
                [],
            )
            .unwrap();
        assert!(bad.claim_private_root_start().await.is_err());

        let released = super::super::tests::seed().release_private_root().unwrap();
        let grant = released.claim_private_root_start().await.unwrap();
        grant.require_current_private_root_start().unwrap();
        let seed = &grant.released.seed.0;
        let conn = seed.store.connection();
        let state: (String, u32) = conn
            .query_row(
                "SELECT status,attempt_count FROM orchestration_v2_effect_outbox",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, ("running".to_owned(), 1));

        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET status='pending',lease_owner=NULL",
            [],
        )
        .unwrap();
        assert!(grant.require_current_private_root_start().is_err());
        assert!(grant.released.claim_private_root_start().await.is_err());
    }
}
