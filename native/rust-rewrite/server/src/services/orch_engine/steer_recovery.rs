//! A promoted prompt already owns a run, root and attempt. Restore that slot
//! rather than allocate a second identity for the same user message.
use super::super::{
    command::ServerCommand, commit, event::EventQuery, outbox::EffectRow, plan::Plan, store::Store,
};
use super::*;

/// The original EffectWorker follows up a completed turn or a provider's
/// explicit refusal. Never retry a timeout or other ambiguous delivery.
pub(super) async fn recover(
    store: &SqliteEngineStore,
    row: &EffectRow,
    declined: bool,
) -> Option<RunId> {
    let lock = super::super::thread_lock(row.thread_id.as_str());
    let _guard = lock.lock().await;
    let events = store
        .read_events(&EventQuery {
            command_id: Some(row.command_id.clone()),
            thread_id: Some(row.thread_id.clone()),
            ..Default::default()
        })
        .await
        .ok()?;
    let cancelled = events
        .iter()
        .find(|e| e.event.kind.as_str() == "run.updated")?;
    let promotion = events
        .iter()
        .find(|e| e.event.kind.as_str() == "turn-item.updated")?;
    let effect = row.request.to_wire();
    let message_id = field(&effect, "messageId")?;
    let original = &cancelled.event.payload;
    let promoted = &promotion.event.payload;
    let source = field(promoted, "runId")?;
    if field(original, "userMessageId") != Some(message_id)
        || field(promoted, "messageId") != Some(message_id)
        || promoted["inputIntent"] != "promoted_queued_to_steer"
        || promoted["providerTurnId"] != effect["providerTurnId"]
        || promoted["providerThreadId"] != effect["providerThreadId"]
    {
        return None;
    }
    let command = ServerCommand::decode_internal(&json!({
        "type":"message.dispatch", "commandId":format!("command:steer-follow-up:{}",row.id),
        "threadId":row.thread_id, "messageId":message_id, "text":promoted["text"],
        "attachments":promoted["attachments"], "createdBy":promoted["createdBy"],
        "creationSource":promoted["creationSource"], "steerFollowUpOfRunId":source,
        "dispatchMode":{"type":"queue_after_active"}
    }))
    .ok()?;
    if commit::replay(store, &command).await.ok()?.is_some() {
        return Some(RunId::new(source));
    }
    let state = store
        .load_state(&row.thread_id, &StateFilter::default())
        .await
        .ok()?;
    let plan = restore_plan(&state, original, promoted, &row.thread_id, declined)?;
    commit::commit_command(store, &command, plan).await.ok()?;
    Some(RunId::new(source))
}

fn restore_plan(
    state: &ThreadState,
    original: &Value,
    promoted: &Value,
    thread: &ThreadId,
    declined: bool,
) -> Option<Plan> {
    let owner = state.thread.as_ref()?;
    let source = field(promoted, "runId")?;
    let target = by_id(&state.runs, source)?;
    let turn = by_id(&state.provider_turns, field(promoted, "providerTurnId")?)?;
    let id = record_id(original)?;
    let run = by_id(&state.runs, id)?;
    let attempt = by_id(&state.attempts, field(run, "activeAttemptId")?)?;
    let node = by_id(&state.nodes, field(run, "rootNodeId")?)?;
    let message = by_id(&state.messages, field(promoted, "messageId")?)?;
    let item = by_id(&state.turn_items, record_id(promoted)?)?;
    if record_id(owner) != Some(thread.as_str())
        || !owner["deletedAt"].is_null()
        || !owner["archivedAt"].is_null()
        || turn["providerThreadId"] != promoted["providerThreadId"]
        || turn["runAttemptId"] != target["activeAttemptId"]
        || !(turn["status"] == "completed" || (declined && turn["status"] == "running"))
        || state.turn_items.iter().any(|item| {
            item["type"] == "run_interrupt_request"
                && item["runId"] == source
                && item["status"] != "cancelled"
        })
        || run != original
        || run["status"] != "cancelled"
        || !run["startedAt"].is_null()
        || [attempt, node]
            .iter()
            .any(|r| r["runId"] != id || r["status"] != "cancelled" || !r["startedAt"].is_null())
        || message["runId"] != source
        || message["role"] != "user"
        || message["text"] != promoted["text"]
        || message["attachments"] != promoted["attachments"]
        || item["status"] == "cancelled"
        || [
            "inputIntent",
            "messageId",
            "runId",
            "providerThreadId",
            "providerTurnId",
            "updatedAt",
        ]
        .iter()
        .any(|key| item[*key] != promoted[*key])
        || state
            .runs
            .iter()
            .any(|r| r["userMessageId"] == message["id"] && r["status"] == "queued")
    {
        return None;
    }
    let now = Timestamp::now();
    let instance = ProviderInstanceId::new(field(run, "providerInstanceId")?);
    let run_id = RunId::new(id);
    let node_id = NodeId::new(record_id(node)?);
    let mut stamp = Stamp {
        thread,
        run: &run_id,
        node: &node_id,
        instance: &instance,
        driver: "",
        at: &now,
        ids: IdAllocator::random(),
    };
    let mut plan = Plan::accepted();
    let mut restored = run.clone();
    restored["status"] = json!("queued");
    restored["completedAt"] = Value::Null;
    // Keep other queued runs in delivery order. A promoted prompt follows
    // older entries but precedes prompts added after the original dispatch.
    let ordinal = run["ordinal"].as_u64()?;
    let mut pending: Vec<_> = state
        .runs
        .iter()
        .filter(|r| r["status"] == "queued")
        .collect();
    pending.sort_by_key(|r| {
        (
            r["queuePosition"]
                .as_u64()
                .or_else(|| r["ordinal"].as_u64()),
            r["ordinal"].as_u64(),
        )
    });
    let slot = pending
        .iter()
        .rposition(|r| r["ordinal"].as_u64().is_some_and(|o| o < ordinal))
        .map_or(0, |i| i + 1);
    restored["queuePosition"] = json!(slot + 1);
    if pending.iter().any(|r| r["queueHeld"] == true) {
        restored["queueHeld"] = json!(true);
    }
    for (i, queued) in pending.into_iter().enumerate() {
        let pos = i + 1 + usize::from(i >= slot);
        if queued["queuePosition"] == json!(pos) {
            continue;
        }
        let mut moved = queued.clone();
        moved["queuePosition"] = json!(pos);
        let mut base = EventBase::server(stamp.ids.next_event_id(), thread.clone(), now.clone())
            .with_run(RunId::new(record_id(queued)?))
            .with_provider_instance(ProviderInstanceId::new(field(
                queued,
                "providerInstanceId",
            )?));
        if let Some(node) = field(queued, "rootNodeId") {
            base = base.with_node(NodeId::new(node));
        }
        plan.events
            .push(DomainEvent::new(base, kind("run.updated").ok()?, moved));
    }
    plan.events
        .push(stamp.of_run("run.updated", restored).ok()?);
    for (tag, record) in [("run-attempt.updated", attempt), ("node.updated", node)] {
        let mut value = record.clone();
        value["status"] = json!("pending");
        value["completedAt"] = Value::Null;
        plan.events.push(stamp.of_run(tag, value).ok()?);
    }
    let mut moved = message.clone();
    moved["runId"] = json!(id);
    moved["nodeId"] = json!(node_id);
    moved["updatedAt"] = json!(now);
    plan.events
        .push(stamp.of_run("message.updated", moved).ok()?);
    let mut queued = item.clone();
    queued["runId"] = json!(id);
    queued["nodeId"] = json!(node_id);
    queued["providerThreadId"] = run["providerThreadId"].clone();
    queued["providerTurnId"] = Value::Null;
    queued["inputIntent"] = json!("queued_turn");
    queued["status"] = json!("pending");
    queued["startedAt"] = Value::Null;
    queued["completedAt"] = Value::Null;
    queued["updatedAt"] = json!(now);
    plan.events
        .push(stamp.of_run("turn-item.updated", queued).ok()?);
    Some(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_only_the_unread_promoted_slot_on_a_definite_non_delivery() {
        let thread = ThreadId::new("chat");
        let original = json!({
            "id":"queued","ordinal":2,"status":"cancelled","activeAttemptId":"attempt",
            "rootNodeId":"node","providerInstanceId":"instance","providerThreadId":"p","userMessageId":"m"
        });
        let item = json!({"id":"item","runId":"source","messageId":"m","inputIntent":"promoted_queued_to_steer",
            "status":"completed","providerTurnId":"turn","providerThreadId":"p","text":"prompt","attachments":[]});
        let mut state = ThreadState {
            thread: Some(json!({"id":"chat"})),
            runs: vec![
                json!({"id":"source","activeAttemptId":"live"}),
                original.clone(),
                json!({"id":"after","status":"queued","ordinal":3,"queuePosition":1,"providerInstanceId":"instance"}),
            ],
            attempts: vec![json!({"id":"attempt","runId":"queued","status":"cancelled"})],
            nodes: vec![json!({"id":"node","runId":"queued","status":"cancelled"})],
            messages: vec![
                json!({"id":"m","role":"user","runId":"source","text":"prompt","attachments":[]}),
            ],
            turn_items: vec![item.clone()],
            provider_turns: vec![
                json!({"id":"turn","runAttemptId":"live","providerThreadId":"p","status":"running"}),
            ],
            ..Default::default()
        };
        assert!(restore_plan(&state, &original, &item, &thread, false).is_none());
        let plan = restore_plan(&state, &original, &item, &thread, true).unwrap();
        assert_eq!(plan.events[0].payload["queuePosition"], 2);
        assert_eq!(plan.events[1].payload["queuePosition"], 1);
        assert_eq!(plan.events[1].payload["status"], "queued");
        assert_eq!(plan.events[4].payload["runId"], "queued");
        assert_eq!(plan.events[4].payload["id"], "m");
        assert_eq!(plan.events[5].payload["inputIntent"], "queued_turn");
        state.provider_turns[0]["status"] = json!("completed");
        assert!(restore_plan(&state, &original, &item, &thread, false).is_some());
        state
            .turn_items
            .push(json!({"type":"run_interrupt_request","runId":"source","status":"completed"}));
        assert!(restore_plan(&state, &original, &item, &thread, false).is_none());
        state.turn_items.pop();
        state.runs[1] = plan.events[1].payload.clone();
        assert!(restore_plan(&state, &original, &item, &thread, true).is_none());
    }
}
