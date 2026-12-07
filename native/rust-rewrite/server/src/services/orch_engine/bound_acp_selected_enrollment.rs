//! Exact v0 creation authority for a selected disposable ACP owner. The
//! checked owner carries it to both writer transactions; it is not a route
//! token, model switch, provider host proof or permission to reuse a peer.

use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::{
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    event::StoredEvent,
    ids::{CommandId, ProjectId, ProviderInstanceId, ThreadId},
    provider::ProviderSession,
    store::Committed,
    store_sqlite::agent_event,
};
use crate::services::orchestration::{
    db::{StoreError, Stored},
    receipts::{Aggregate, ReceiptStore},
};

pub(super) struct SelectedEnrollmentProof {
    creation_command: CommandId,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    title: String,
    model: String,
    creation: StoredEvent,
    confirmed: Option<(Value, Value)>,
}

impl SelectedEnrollmentProof {
    pub(super) fn from_creation(committed: &Committed, command: &ServerCommand) -> Stored<Self> {
        let [creation] = committed.stored_events.as_slice() else {
            return Err(refuse());
        };
        let b = &creation.event.base;
        let p = &creation.event.payload;
        let project = command
            .body()
            .get("projectId")
            .and_then(Value::as_str)
            .ok_or_else(refuse)?;
        let title = command
            .body()
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(refuse)?;
        let instance = b.provider_instance_id.as_ref().ok_or_else(refuse)?;
        let model_selection = command.body().get("modelSelection").ok_or_else(refuse)?;
        let model = s(model_selection, "model").ok_or_else(refuse)?;
        let when = b.occurred_at.as_str();
        let thread = command.thread_id();
        if !committed.committed
            || committed.sequence != creation.sequence
            || creation.sequence == 0
            || command.type_tag() != "thread.create"
            || creation.command_id.as_ref() != Some(command.command_id())
            || &b.thread_id != thread
            || creation.event.kind.as_str() != "thread.created"
            || b.driver.is_some()
            || b.raw_event_id.is_some()
            || b.run_id.is_some()
            || b.node_id.is_some()
            || s(p, "projectId") != Some(project)
            || s(p, "id") != Some(thread.as_str())
            || s(p, "title") != Some(title)
            || s(p, "providerInstanceId") != Some(instance.as_str())
            || s(model_selection, "instanceId") != Some(instance.as_str())
            || p.get("modelSelection") != Some(model_selection)
            || s(p, "createdAt") != Some(when)
            || s(p, "updatedAt") != Some(when)
            || s(p, "runtimeMode") != Some("approval-required")
            || s(p, "interactionMode") != Some("default")
            || ![
                "activeProviderThreadId",
                "archivedAt",
                "deletedAt",
                "worktreePath",
                "branch",
                "forkedFrom",
            ]
            .iter()
            .all(|k| p.get(*k) == Some(&Value::Null))
            || p.get("historyOrigin").is_some()
            || p.get("lineage")
                != Some(
                    &json!({"rootThreadId":thread.as_str(),"parentThreadId":null,"relationshipToParent":null}),
                )
            || s(p, "creationSource") != Some("server")
            || instant(when).is_err()
        {
            return Err(refuse());
        }
        Ok(Self {
            creation_command: command.command_id().clone(),
            project: ProjectId::new(project),
            thread: thread.clone(),
            instance: instance.clone(),
            title: title.into(),
            model: model.into(),
            creation: creation.clone(),
            confirmed: None,
        })
    }

    pub(super) fn confirm_live(
        &mut self,
        binding: &BoundAcpStart,
        live: &dyn ProviderSession,
    ) -> Stored<()> {
        if self.confirmed.is_some()
            || !self.scope(binding)
            || live.provider_session() != binding.ready()
            || live.confirmed_startup_model() != Some(self.model.as_str())
        {
            return Err(refuse());
        }
        self.confirmed = Some((binding.ready().clone(), binding.idle().clone()));
        Ok(())
    }

    fn scope(&self, binding: &BoundAcpStart) -> bool {
        binding.project() == &self.project
            && binding.thread() == &self.thread
            && binding.instance() == &self.instance
    }

    pub(super) fn verify(
        &self,
        tx: &Connection,
        binding: &BoundAcpStart,
        staged_send: Option<(&CommandId, &[StoredEvent])>,
    ) -> Stored<()> {
        self.verify_inner(tx, binding, staged_send)
            .map_err(|_| refuse())
    }

    /// Verify the original immutable creation event and accepted receipt
    /// inside the caller's snapshot. This does not prove a terminal result.
    pub(super) fn verify_immutable_creation_in(&self, tx: &Connection) -> Stored<()> {
        let thread = self.thread.as_str();
        let t0 = self.creation.event.base.occurred_at.as_str();
        if !exact_event(tx, &self.creation, &self.creation_command, 0)?
            || count_by_command(tx, &self.creation_command, 2)? != 1
        {
            return Err(refuse());
        }
        let receipts = ReceiptStore::on_connection(tx);
        let created = receipts
            .get(self.creation_command.as_str())?
            .ok_or_else(refuse)?;
        if created.aggregate_kind != Aggregate::Thread
            || created.aggregate_id != thread
            || created.command_type != "thread.create"
            || created.accepted_at != t0
            || created.result_sequence != number(self.creation.sequence)?
            || created.status != "accepted"
            || created.error.is_some()
        {
            return Err(refuse());
        }
        Ok(())
    }

    /// Called only after the same read transaction has proved the selected
    /// native Send's natural terminal result and exact settled time.
    pub(super) fn verify_completed_scope_in(
        &self,
        tx: &Connection,
        binding: &BoundAcpStart,
        completed_at: &str,
    ) -> Stored<()> {
        let Some((ready, idle)) = &self.confirmed else {
            return Err(refuse());
        };
        let at = instant(completed_at)?;
        if !self.scope(binding)
            || ready != binding.ready()
            || idle != binding.idle()
            || at < instant(s(ready, "updatedAt").ok_or_else(refuse)?)?
            || at < instant(s(idle, "updatedAt").ok_or_else(refuse)?)?
        {
            return Err(refuse());
        }
        self.verify_immutable_creation_in(tx)?;
        let valid: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_threads t
                JOIN projection_projects p ON p.project_id=t.project_id
                WHERE t.thread_id=?1 AND t.project_id=?2 AND t.title=?3
                  AND t.default_provider=?4 AND t.provider_instance_id=?4
                  AND t.created_at=?5 AND t.updated_at=?6
                  AND t.active_provider_thread_id=?7
                  AND t.runtime_mode='approval-required' AND t.interaction_mode='default'
                  AND t.fork_run_ids_json IS NULL AND t.archived_at IS NULL AND t.deleted_at IS NULL
                  AND p.workspace_root=?8 AND p.archived_at IS NULL AND p.deleted_at IS NULL
                  AND t.payload_json=json_set(?9,'$.activeProviderThreadId',?7,'$.updatedAt',?6)
            )",
            params![
                self.thread.as_str(),
                self.project.as_str(),
                self.title,
                self.instance.as_str(),
                self.creation.event.base.occurred_at.as_str(),
                completed_at,
                binding.provider_thread().as_str(),
                binding.cwd(),
                self.creation.event.payload.to_string()
            ],
            |row| row.get(0),
        )?;
        if !valid {
            return Err(refuse());
        }
        Ok(())
    }

    fn verify_inner(
        &self,
        tx: &Connection,
        binding: &BoundAcpStart,
        staged_send: Option<(&CommandId, &[StoredEvent])>,
    ) -> Stored<()> {
        let Some((ready, idle)) = &self.confirmed else {
            return Err(refuse());
        };
        if !self.scope(binding) || ready != binding.ready() || idle != binding.idle() {
            return Err(refuse());
        }
        let project = self.project.as_str();
        let thread = self.thread.as_str();
        let instance = self.instance.as_str();
        let t0 = self.creation.event.base.occurred_at.as_str();
        let time = |v: &Value, field| instant(s(v, field).ok_or_else(refuse)?);
        if instant(t0)? > time(ready, "createdAt")? {
            return Err(refuse());
        }
        let initial: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
                WHERE p.project_id=?1 AND p.workspace_root=?2 AND p.archived_at IS NULL AND p.deleted_at IS NULL
                  AND t.thread_id=?3 AND t.title=?4 AND t.provider_instance_id=?5 AND t.default_provider=?5
                  AND t.runtime_mode='approval-required' AND t.interaction_mode='default'
                  AND t.created_at=?6 AND t.updated_at=?6 AND t.payload_json=?7
                  AND t.active_provider_thread_id IS NULL AND t.archived_at IS NULL AND t.deleted_at IS NULL
                  AND t.fork_run_ids_json IS NULL
            )",
            params![project,binding.cwd(),thread,self.title,instance,t0,self.creation.event.payload.to_string()],
            |row| row.get(0),
        )?;
        if !initial {
            return Err(refuse());
        }
        self.verify_immutable_creation_in(tx)?;
        let receipts = ReceiptStore::on_connection(tx);

        let (expected_events, expected_receipts) = if let Some((id, events)) = staged_send {
            const TAGS: [&str; 7] = [
                "provider-thread.updated",
                "run.created",
                "run-attempt.created",
                "node.updated",
                "checkpoint-scope.created",
                "message.updated",
                "turn-item.updated",
            ];
            if id == &self.creation_command || events.len() != TAGS.len() {
                return Err(refuse());
            }
            let now = events[0].event.base.occurred_at.as_str();
            if instant(now)? < time(ready, "updatedAt")? || instant(now)? < time(idle, "updatedAt")?
            {
                return Err(refuse());
            }
            let p0 = &events[0].event.payload;
            let run = &events[1].event.payload;
            if s(p0, "id") != Some(binding.provider_thread().as_str())
                || s(p0, "appThreadId") != Some(thread)
                || s(p0, "providerSessionId") != Some(binding.session().as_str())
                || s(p0, "status") != Some("not_loaded")
                || s(run, "providerThreadId") != Some(binding.provider_thread().as_str())
                || run.get("ordinal").and_then(Value::as_u64) != Some(1)
                || run.get("modelSelection")
                    != Some(&json!({"instanceId":instance,"model":self.model}))
                || s(&events[4].event.payload, "cwd") != Some(binding.cwd())
            {
                return Err(refuse());
            }
            let mut prior = self.creation.sequence;
            for (i, (event, tag)) in events.iter().zip(TAGS).enumerate() {
                let b = &event.event.base;
                if event.sequence <= prior
                    || event.event.kind.as_str() != tag
                    || b.thread_id != self.thread
                    || b.provider_instance_id.as_ref() != Some(&self.instance)
                    || b.occurred_at.as_str() != now
                    || !exact_event(tx, event, id, (i + 1) as i64)?
                {
                    return Err(refuse());
                }
                prior = event.sequence;
            }
            let pending = receipts.get(id.as_str())?.ok_or_else(refuse)?;
            if pending.aggregate_kind != Aggregate::Thread
                || pending.aggregate_id != thread
                || pending.command_type != "message.dispatch"
                || pending.status != "accepted"
                || pending.error.is_some()
                || pending.accepted_at != now
                || pending.result_sequence != 0
                || count_by_command(tx, id, 8)? != 7
            {
                return Err(refuse());
            }
            (8, 2)
        } else {
            (1, 1)
        };
        let (events, receipts, legacy): (i64, i64, bool) = tx.query_row(
            "SELECT
              (SELECT count(*) FROM (SELECT 1 FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1 LIMIT 9)),
              (SELECT count(*) FROM (SELECT 1 FROM orchestration_command_receipts WHERE aggregate_kind='thread' AND aggregate_id=?1 LIMIT 3)),
              EXISTS (SELECT 1 FROM orchestration_v2_events WHERE thread_id=?1
                UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE thread_id=?1
                UNION ALL SELECT 1 FROM projection_threads WHERE thread_id=?1)",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if events != expected_events
            || receipts != expected_receipts
            || legacy
            || has_extra_work(tx, thread, binding.session().as_str())?
        {
            return Err(refuse());
        }
        Ok(())
    }
}

fn exact_event(
    tx: &Connection,
    event: &StoredEvent,
    command: &CommandId,
    version: i64,
) -> Stored<bool> {
    if event.command_id.as_ref() != Some(command) {
        return Ok(false);
    }
    let row = agent_event(&event.event);
    let mut meta = serde_json::Map::new();
    for (key, val) in [
        ("runId", &row.run_id),
        ("nodeId", &row.node_id),
        ("driver", &row.driver),
        ("providerInstanceId", &row.provider_instance_id),
        ("rawEventId", &row.raw_event_id),
    ] {
        if let Some(val) = val {
            meta.insert(key.into(), json!(val));
        }
    }
    if row.raw_event_id.is_some() {
        return Ok(false);
    }
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM orchestration_events WHERE sequence=?1 AND event_id=?2
            AND aggregate_kind='thread' AND stream_id=?3 AND stream_version=?4 AND event_type=?5 AND occurred_at=?6
            AND command_id=?7 AND correlation_id=?7 AND causation_event_id IS NULL AND actor_kind='server'
            AND payload_json=?8 AND metadata_json=?9 AND application_event_version=2)",
        params![number(event.sequence)?,row.id,row.thread_id,version,row.event_type,row.occurred_at,
            command.as_str(),row.payload.to_string(),Value::Object(meta).to_string()],
        |row| row.get(0),
    )?)
}

fn has_extra_work(tx: &Connection, thread: &str, session: &str) -> Stored<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE (thread_id=?1 AND provider_session_id<>?2) OR (provider_session_id=?2 AND thread_id<>?1)
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1 OR provider_session_id=?2
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 OR provider_session_id=?2
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_nodes WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_plans WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers WHERE source_thread_id=?1 OR target_thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 OR child_thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
            UNION ALL SELECT 1 FROM provider_session_runtime WHERE thread_id=?1
        )",
        params![thread,session],
        |row| row.get(0),
    )?)
}

fn count_by_command(tx: &Connection, id: &CommandId, limit: i64) -> Stored<i64> {
    Ok(tx.query_row(
        "SELECT count(*) FROM (SELECT 1 FROM orchestration_events WHERE command_id=?1 LIMIT ?2)",
        params![id.as_str(), limit],
        |row| row.get(0),
    )?)
}

fn s<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str()
}

fn instant(value: &str) -> Stored<jiff::Timestamp> {
    if !value.ends_with('Z') || value.len() > 40 {
        return Err(refuse());
    }
    value.parse().map_err(|_| refuse())
}

fn number(sequence: u64) -> Stored<i64> {
    i64::try_from(sequence).map_err(|_| refuse())
}

fn refuse() -> StoreError {
    StoreError("selected disposable ACP enrollment proof refused".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        native_project_store::{Command, SupervisorDisposableCatalog},
        services::orch_engine::{bound_acp_owned_store::BoundAcpOwnedStore, ids::Timestamp},
    };

    #[test]
    fn immutable_evidence_rejects_creation_event_and_receipt_tampering() {
        let id = || uuid::Uuid::new_v4().to_string();
        let catalog = SupervisorDisposableCatalog::new().unwrap();
        let project = id();
        let thread = id();
        catalog
            .apply(Command::ProjectCreate {
                command_id: id(),
                project_id: project.clone(),
                title: "Real project".into(),
            })
            .unwrap();
        catalog
            .apply(Command::ThreadCreate {
                command_id: id(),
                project_id: project.clone(),
                thread_id: thread.clone(),
                title: "Real thread".into(),
            })
            .unwrap();
        let selected = catalog.select(&project, &thread).unwrap();
        let owned = BoundAcpOwnedStore::new_selected(
            catalog,
            selected,
            ProviderInstanceId::new("acp-fixture"),
            "proof-only",
            Timestamp::new("2026-12-07T20:00:00.000Z"),
        )
        .unwrap();
        let proof = owned.selected_enrollment().unwrap();
        let db = owned.store().connection();
        let command = [proof.creation_command.as_str()];
        proof.verify_immutable_creation_in(db).unwrap();

        let tx = db.unchecked_transaction().unwrap();
        assert_eq!(tx.execute(
            "UPDATE orchestration_events SET payload_json=json_set(payload_json,'$.historyOrigin','native')
             WHERE command_id=?1", command,
        ).unwrap(), 1);
        assert!(proof.verify_immutable_creation_in(&tx).is_err());
        tx.rollback().unwrap();
        proof.verify_immutable_creation_in(db).unwrap();

        let tx = db.unchecked_transaction().unwrap();
        assert_eq!(tx.execute(
            "UPDATE orchestration_command_receipts SET result_sequence=result_sequence+1 WHERE command_id=?1",
            command,
        ).unwrap(), 1);
        assert!(proof.verify_immutable_creation_in(&tx).is_err());
        tx.rollback().unwrap();
        proof.verify_immutable_creation_in(db).unwrap();
    }
}
