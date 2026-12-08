//! Explicit original ACP streaming pair. Never ingest the ephemeral preview
//! hint as text authority; only the scope-bound source can feed this seam.
#![allow(
    dead_code,
    reason = "awaits trusted streaming producer and Stop integration"
)]

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::{
    bound_acp_assistant_item::message_item_id,
    bound_acp_dispatch::BoundAcpRunning,
    bound_acp_run_outcome::{require_bound_running, require_bound_running_with_existing_pair},
    event::{DomainEvent, StoredEvent},
    ids::{CommandId, EventId, IdAllocator, Timestamp},
    ingest::{TextBinding, normalize_assistant_text},
    project_text_sqlite::{
        AssistantMessageProvenance, project_plain_assistant_messages_with_provenance,
    },
    provider::AdapterEvent,
    store_sqlite::agent_event,
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

const MAX_PROGRESS_VERSIONS: u8 = 8;
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;

pub(super) struct LiveAssistantWitness {
    command: CommandId,
    message: StoredEvent,
    item: StoredEvent,
    versions: u8,
    revision: u64,
    native_message: String,
}

impl LiveAssistantWitness {
    pub(super) fn sequences(&self) -> (u64, u64) {
        (self.message.sequence, self.item.sequence)
    }

    pub(super) fn matches_running_surface(&self, state: &super::state::ThreadState) -> bool {
        exact_closed_or_running_surface(
            state,
            &self.message.event.payload,
            &self.item.event.payload,
        )
    }

    pub(super) fn matches(&self, held: &BoundAcpRunning<'_>) -> bool {
        let scope = held.scope();
        self.command == *held.command_id()
            && self.item.event.payload["providerTurnId"] == scope.provider_turn.as_str()
            && self.item.event.payload["providerThreadId"] == scope.provider_thread.as_str()
            && self.item.event.payload["threadId"] == scope.thread.as_str()
            && self.item.event.payload["runId"] == scope.run.as_str()
            && self.item.event.payload["nodeId"] == scope.root_node.as_str()
    }
}

/// The source is issued only by the one-shot opt-in adapter, never from
/// request text. Its current scoped slot must match the already admitted
/// turn. No adapter frame is removed by polling this observation.
pub(super) fn persist_live_assistant_revision(
    store: &Store,
    held: &BoundAcpRunning<'_>,
    source: &crate::acp_provider_adapter::BoundLiteralSource,
    prior: Option<&LiveAssistantWitness>,
    ids: &mut IdAllocator,
) -> Stored<Option<LiveAssistantWitness>> {
    let root = held.scope();
    let start = held.binding();
    if held.live().provider_session() != start.ready()
        || prior.is_some_and(|witness| !witness.matches(held))
    {
        return Err(refused());
    }
    let binding = || TextBinding {
        thread: root.thread,
        run: root.run,
        node: root.root_node,
        driver: root.driver,
        instance: root.instance,
        provider_thread: Some(root.provider_thread),
        provider_turn: Some(root.provider_turn),
    };
    let updated = jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let Some(revision) = source.snapshot(root.provider_turn, 1) else {
        return Ok(None);
    };
    if !valid_revision(
        prior,
        revision.revision,
        &revision.native_message_id,
        &revision.text,
    )? {
        return Ok(None);
    }
    let running = held.running().field("providerTurn").ok_or_else(refused)?;
    let created = running["startedAt"].as_str().ok_or_else(refused)?;
    if canonical(&updated)? < canonical(created)? {
        return Err(refused());
    }
    let frame = AdapterEvent::decode(&json!({
        "type":"message.updated","driver":root.driver,
        "message":{
            "id":format!("acp-text-reply:{}",root.provider_turn),"threadId":root.thread,
            "runId":root.run,"nodeId":root.root_node,"role":"assistant","text":revision.text,
            "attachments":[],"streaming":true,"createdAt":created,"updatedAt":updated,
        }
    }))
    .map_err(|_| refused())?;
    let mut message = normalize_assistant_text(
        binding(),
        root.instance,
        &frame,
        ids.next_event_id(),
        None,
        Timestamp::new(updated),
    )
    .map_err(|_| refused())?;
    message.payload["createdBy"] = json!("agent");
    message.payload["creationSource"] = json!("provider");

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    if let Some(prior) = prior {
        require_bound_running_with_existing_pair(&tx, start, &root, running)?;
        require_existing_pair(&tx, &binding(), prior)?;
        require_extension(prior, &message, false)?;
    } else {
        require_bound_running(&tx, start, &root, running)?;
    }
    let eligible: bool = tx.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM orchestration_events e
              JOIN orchestration_v2_projection_threads t ON t.thread_id=e.stream_id
              JOIN orchestration_command_receipts r ON r.result_sequence=e.sequence
              WHERE e.stream_id=?1 AND t.project_id=?3 AND e.event_type='thread.created'
              AND e.aggregate_kind='thread' AND e.application_event_version=2 AND e.stream_version=0
              AND r.command_id=e.command_id AND r.aggregate_kind='thread' AND r.aggregate_id=?1
              AND r.command_type='thread.create' AND r.status='accepted' AND r.error IS NULL
              AND json_extract(e.payload_json,'$.createdBy')='user'
              AND json_extract(e.payload_json,'$.creationSource') IN ('web','mobile'))
            AND (SELECT COUNT(*) FROM orchestration_v2_projection_messages
              WHERE thread_id=?1 OR run_id=?2)=?4
            AND (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items
              WHERE thread_id=?1 OR run_id=?2)=?4
            AND EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items
              WHERE thread_id=?1 AND run_id=?2 AND type='user_message' AND status='completed' AND ordinal=1)
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1)
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1)
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox e
              WHERE e.thread_id=?1 AND e.effect_type='provider-turn.interrupt')",
        params![root.thread.as_str(), root.run.as_str(), start.project().as_str(), if prior.is_some(){2}else{1}],
        |row| row.get(0),
    )?;
    if !eligible {
        return Err(refused());
    }
    let versions = prior.map_or(1, |known| known.versions + 1);
    if versions > MAX_PROGRESS_VERSIONS {
        return Err(refused());
    }
    let (messages, item) =
        write_pair(&tx, &binding(), prior, &message, ids.next_event_id(), false)?;
    let [message]: [StoredEvent; 1] = messages.try_into().map_err(|_| refused())?;
    tx.commit()?;
    Ok(Some(LiveAssistantWitness {
        command: held.command_id().clone(),
        message,
        item,
        versions,
        revision: revision.revision,
        native_message: revision.native_message_id,
    }))
}

fn valid_revision(
    prior: Option<&LiveAssistantWitness>,
    revision: u64,
    native: &str,
    text: &str,
) -> Stored<bool> {
    if !(1..=32).contains(&revision)
        || native.is_empty()
        || native.len() > 128
        || native.trim() != native
        || native.chars().any(char::is_control)
        || text.trim().is_empty()
        || text.len() > 64 * 1024
        || text.contains('\0')
        || text.contains("](")
    {
        return Err(refused());
    }
    let Some(prior) = prior else {
        return Ok(true);
    };
    let old = prior.message.event.payload["text"]
        .as_str()
        .ok_or_else(refused)?;
    if native != prior.native_message
        || revision < prior.revision
        || !text.starts_with(old)
        || (revision == prior.revision && text != old)
    {
        return Err(refused());
    }
    Ok(revision > prior.revision && text != old && prior.versions < MAX_PROGRESS_VERSIONS)
}

pub(super) fn promote_live_assistant_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    prior: &LiveAssistantWitness,
    final_message: &DomainEvent,
    item_event: EventId,
) -> Stored<(Vec<StoredEvent>, StoredEvent)> {
    require_existing_pair(tx, binding, prior)?;
    require_extension(prior, final_message, true)?;
    write_pair(tx, binding, Some(prior), final_message, item_event, true)
}

/// Freeze the already persisted literal prefix. An interrupted ACP turn
/// closes its segment but never marks this text as a final answer.
pub(super) fn close_interrupted_live_assistant_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    prior: &LiveAssistantWitness,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<(Vec<StoredEvent>, StoredEvent)> {
    require_existing_pair(tx, binding, prior)?;
    let mut closed = prior.message.event.clone();
    closed.base.id = ids.next_event_id();
    closed.base.occurred_at = completed_at.clone();
    closed.payload["streaming"] = json!(false);
    closed.payload["updatedAt"] = json!(completed_at);
    require_extension(prior, &closed, true)?;
    write_pair(
        tx,
        binding,
        Some(prior),
        &closed,
        ids.next_event_id(),
        false,
    )
}

pub(super) fn exact_closed_or_running_surface(
    state: &super::state::ThreadState,
    message: &Value,
    item: &Value,
) -> bool {
    state.messages.len() == 2
        && state
            .messages
            .iter()
            .filter(|row| {
                row["role"] == "user"
                    && !row
                        .get("delegatedCompletion")
                        .is_some_and(|value| !value.is_null())
            })
            .count()
            == 1
        && state.messages.iter().any(|row| row == message)
        && state.turn_items.len() == 2
        && state
            .turn_items
            .iter()
            .filter(|row| row["type"] == "user_message")
            .count()
            == 1
        && state.turn_items.iter().any(|row| row == item)
}

fn require_extension(
    prior: &LiveAssistantWitness,
    message: &DomainEvent,
    finalizing: bool,
) -> Stored<()> {
    let old = &prior.message.event.payload;
    let new = &message.payload;
    let (old_text, new_text) = (
        old["text"].as_str().ok_or_else(refused)?,
        new["text"].as_str().ok_or_else(refused)?,
    );
    let old_time = canonical(old["updatedAt"].as_str().ok_or_else(refused)?)?;
    let new_time = canonical(new["updatedAt"].as_str().ok_or_else(refused)?)?;
    if new["id"] != old["id"]
        || new["createdAt"] != old["createdAt"]
        || !new_text.starts_with(old_text)
        || new_time < old_time
        || (!finalizing && old_text == new_text)
        || new["streaming"] != !finalizing
    {
        return Err(refused());
    }
    Ok(())
}

pub(super) fn require_existing_pair(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    prior: &LiveAssistantWitness,
) -> Stored<()> {
    let (message, item) = (&prior.message.event.payload, &prior.item.event.payload);
    let turn = binding.provider_turn.ok_or_else(refused)?;
    let provider = binding.provider_thread.ok_or_else(refused)?;
    let verified: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages m
            JOIN orchestration_v2_projection_turn_items i ON i.thread_id=m.thread_id
              AND i.run_id=m.run_id AND i.node_id=m.node_id
            WHERE m.thread_id=?1 AND m.run_id=?2 AND m.node_id=?3 AND m.message_id=?4
              AND m.role='assistant' AND m.streaming=1 AND m.created_at=?5 AND m.updated_at=?6
              AND m.payload_json=?7 AND i.turn_item_id=?8 AND i.provider_thread_id=?9
              AND i.provider_turn_id=?10 AND i.type='assistant_message' AND i.status='running'
              AND i.ordinal=2 AND i.parent_item_id IS NULL AND i.updated_at=?6 AND i.payload_json=?11)
          AND 1=(SELECT COUNT(*) FROM orchestration_v2_projection_messages
              WHERE (thread_id=?1 OR run_id=?2 OR node_id=?3) AND role='assistant')
          AND 1=(SELECT COUNT(*) FROM orchestration_v2_projection_turn_items
              WHERE (thread_id=?1 OR run_id=?2 OR node_id=?3) AND type='assistant_message')
          AND EXISTS(SELECT 1 FROM orchestration_events WHERE sequence=?12
              AND stream_id=?1 AND aggregate_kind='thread' AND application_event_version=2
              AND event_type='message.updated' AND command_id IS NULL AND payload_json=?7)
          AND EXISTS(SELECT 1 FROM orchestration_events WHERE sequence=?13
              AND stream_id=?1 AND aggregate_kind='thread' AND application_event_version=2
              AND event_type='turn-item.updated' AND command_id IS NULL AND payload_json=?11)",
        params![binding.thread.as_str(),binding.run.as_str(),binding.node.as_str(),
            message["id"].as_str(),message["createdAt"].as_str(),message["updatedAt"].as_str(),
            message.to_string(),item["id"].as_str(),provider.as_str(),turn.as_str(),item.to_string(),
            prior.message.sequence,prior.item.sequence],
        |row| row.get(0),
    )?;
    if !verified {
        return Err(refused());
    }
    Ok(())
}

fn write_pair(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    prior: Option<&LiveAssistantWitness>,
    message: &DomainEvent,
    item_event: EventId,
    final_answer: bool,
) -> Stored<(Vec<StoredEvent>, StoredEvent)> {
    let m = &message.payload;
    let id = m["id"].as_str().ok_or_else(refused)?;
    let item_id = message_item_id(id);
    let now = m["updatedAt"].as_str().ok_or_else(refused)?;
    let provider = binding.provider_thread.ok_or_else(refused)?;
    let turn = binding.provider_turn.ok_or_else(refused)?;
    let streaming = m["streaming"].as_bool().ok_or_else(refused)?;
    let status = if streaming { "running" } else { "completed" };
    let mut payload = json!({
        "id":item_id,"threadId":binding.thread,"runId":binding.run,"nodeId":binding.node,
        "providerThreadId":provider,"providerTurnId":turn,"nativeItemRef":null,"parentItemId":null,
        "ordinal":2,"status":status,"title":null,"startedAt":m["createdAt"],
        "completedAt":if streaming { Value::Null } else { json!(now) },"updatedAt":now,
        "type":"assistant_message","messageId":id,"text":m["text"],"attachments":[],"streaming":streaming
    });
    if final_answer && !streaming {
        payload["phase"] = json!("final_answer");
    }
    let adapter = AdapterEvent::decode(
        &json!({"type":"turn_item.updated","driver":binding.driver,"turnItem":payload}),
    )
    .map_err(|_| refused())?;
    let item = normalize_assistant_text(
        TextBinding {
            thread: binding.thread,
            run: binding.run,
            node: binding.node,
            driver: binding.driver,
            instance: binding.instance,
            provider_thread: binding.provider_thread,
            provider_turn: binding.provider_turn,
        },
        binding.instance,
        &adapter,
        item_event,
        None,
        message.base.occurred_at.clone(),
    )
    .map_err(|_| refused())?;
    let events = [message, &item];
    let rows =
        EventStore::append_in_transaction(tx, None, &[agent_event(message), agent_event(&item)])?;
    let mut output = rows
        .into_iter()
        .zip(events)
        .map(|(row, event)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|v| (1..=MAX_SAFE_SEQUENCE).contains(v))
                .ok_or_else(refused)?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event: event.clone(),
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    if output.len() != 2 || output[0].sequence.checked_add(1) != Some(output[1].sequence) {
        return Err(refused());
    }
    let appended = output.pop().ok_or_else(refused)?;
    project_plain_assistant_messages_with_provenance(
        tx,
        binding,
        &output,
        AssistantMessageProvenance::BoundAcpProvider,
    )?;
    let changed = if let Some(prior) = prior {
        tx.execute(
            "UPDATE orchestration_v2_projection_turn_items
           SET status=?1,updated_at=?2,payload_json=?3
           WHERE turn_item_id=?4 AND status='running' AND ordinal=2 AND payload_json=?5",
            params![
                status,
                now,
                item.payload.to_string(),
                item_id,
                prior.item.event.payload.to_string()
            ],
        )?
    } else {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
          (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,parent_item_id,
           ordinal,type,status,updated_at,payload_json)
          VALUES (?1,?2,?3,?4,?5,?6,NULL,2,'assistant_message','running',?7,?8)",
            params![
                item_id,
                binding.thread.as_str(),
                binding.run.as_str(),
                binding.node.as_str(),
                provider.as_str(),
                turn.as_str(),
                now,
                item.payload.to_string()
            ],
        )?
    };
    if changed != 1 {
        return Err(refused());
    }
    Ok((output, appended))
}

fn canonical(value: &str) -> Stored<jiff::Timestamp> {
    let parsed: jiff::Timestamp = value.parse().map_err(|_| refused())?;
    if value.len() != 24 || parsed.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() != value {
        return Err(refused());
    }
    Ok(parsed)
}

fn refused() -> StoreError {
    StoreError("bound original live assistant proof unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::{
        event::{EventBase, EventKind},
        ids::ThreadId,
    };

    fn witness() -> LiveAssistantWitness {
        let message = StoredEvent {
            sequence: 41,
            command_id: None,
            event: DomainEvent::new(
                EventBase::server(
                    IdAllocator::random().next_event_id(),
                    ThreadId::new("thread"),
                    Timestamp::new("2026-12-08T00:00:00.001Z"),
                ),
                EventKind::parse("message.updated").unwrap(),
                json!({"text":"Literal first","id":"acp-text-reply:acp-text-turn:attempt:1",
                    "createdAt":"2026-12-08T00:00:00.000Z",
                    "updatedAt":"2026-12-08T00:00:00.001Z","streaming":true}),
            ),
        };
        LiveAssistantWitness {
            command: CommandId::new("command"),
            item: message.clone(),
            message,
            revision: 4,
            versions: 2,
            native_message: "one-literal".into(),
        }
    }

    #[test]
    fn revisions_cannot_replace_an_existing_prefix_or_native_message() {
        let mut prior = witness();
        assert!(!valid_revision(Some(&prior), 4, "one-literal", "Literal first").unwrap());
        assert!(valid_revision(Some(&prior), 7, "one-literal", "Literal first, more").unwrap());
        assert!(valid_revision(Some(&prior), 7, "other", "Literal first, more").is_err());
        assert!(valid_revision(Some(&prior), 3, "one-literal", "Literal first, more").is_err());
        assert!(valid_revision(Some(&prior), 4, "one-literal", "Literal first, more").is_err());
        assert!(valid_revision(Some(&prior), 7, "one-literal", "replaced").is_err());
        prior.versions = MAX_PROGRESS_VERSIONS;
        assert!(!valid_revision(Some(&prior), 9, "one-literal", "Literal first, more").unwrap());
    }

    #[test]
    fn natural_promotion_reuses_exact_reply_id_and_allows_last_same_text() {
        let prior = witness();
        let mut final_fact = prior.message.event.clone();
        final_fact.payload["streaming"] = json!(false);
        assert!(require_extension(&prior, &final_fact, true).is_ok());
        final_fact.payload["text"] = json!("Literal first, a final suffix");
        assert!(require_extension(&prior, &final_fact, true).is_ok());
        final_fact.payload["id"] = json!("different assistant message");
        assert!(require_extension(&prior, &final_fact, true).is_err());
        final_fact.payload["id"] = prior.message.event.payload["id"].clone();
        final_fact.payload["text"] = json!("new answer");
        assert!(require_extension(&prior, &final_fact, true).is_err());
    }
}
