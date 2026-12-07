//! Deliver exactly one prepared start to the in-process generated adapter.

use rusqlite::params;
use serde_json::{Map, Value};

use super::super::{
    effect::EffectStatus,
    fake::FakeAdapter,
    first_send_scoped_delivery::require_scoped_first_send_delivery_in,
    ids::{EventId, ProjectId, ProviderTurnId, RawEventId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_running_provider_turn,
    },
    outbox::{EffectRow, Outbox},
    provider::OpenSessionInput,
    provider_turn_sqlite::persist_claimed_running_provider_turn,
    run_start_sqlite::RunStartTarget,
    start_ack_sqlite::acknowledge_claimed_start,
    start_claim_delivery_sqlite::StartDeliveryClaim,
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
};
use super::{
    ActivePreviewTurn, PREVIEW_INSTANCE, PreviewError, PreviewFinish, PreviewSend, PreviewStore,
    frames, model, now, provider_template, provider_turn_id, request, seed,
};

const MAX_PROJECTION_BYTES: usize = 16 * 1024;

pub(super) async fn deliver(
    store: &PreviewStore,
    send: &PreviewSend,
    lease: &EffectRow,
) -> Result<ActivePreviewTurn, PreviewError> {
    let ids = send.target();
    if lease.id != send.effect_id()
        || &lease.command_id != send.command_id()
        || &lease.thread_id != send.thread_id()
        || lease.status != EffectStatus::Running
        || lease.request.kind.as_str() != "provider-turn.start"
        || lease.request.arguments.len() != 1
        || lease.request.arguments.get("runId").and_then(Value::as_str) != Some(ids.run.as_str())
        || lease.attempt_count == 0
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
    {
        return Err(PreviewError::State);
    }
    let owner = lease.lease_owner.as_deref().ok_or(PreviewError::State)?;
    let claim = StartDeliveryClaim {
        effect: &lease.id,
        worker_id: owner,
        claim_attempt_count: lease.attempt_count,
    };
    let scope = RunStartTarget {
        thread: send.thread_id(),
        run: ids.run,
        attempt: ids.attempt,
        root_node: ids.root,
        provider_thread: ids.provider_thread,
        provider_session: &send.provider_session,
        instance: ids.instance,
        driver: "acp",
    };
    let snapshot = check_delivery(store, send, &claim, &scope, lease)?;
    let adapter = FakeAdapter::new(PREVIEW_INSTANCE, scope.driver)
        .with_capabilities(snapshot.capabilities.clone())
        .with_script(frames::script(
            send,
            PreviewFinish::Stop,
            &snapshot.started_at,
        )?);
    let model = model();
    let (session, feed) = adapter
        .open_with_feed(OpenSessionInput {
            thread_id: scope.thread.clone(),
            provider_session_id: scope.provider_session.clone(),
            model_selection: model.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .map_err(|_| PreviewError::State)?;

    // The lease, exact immutable prompt, and projection shape are checked
    // again before a start call. There is no SQLite transaction across await.
    if check_delivery(store, send, &claim, &scope, lease)? != snapshot {
        return Err(PreviewError::State);
    }
    let mut idle_provider = provider_template(send, &snapshot.started_at);
    idle_provider["createdAt"] = snapshot.active_provider["createdAt"].clone();
    let turn = prepare_bound_text_turn(
        BoundTextTurn {
            thread: scope.thread,
            session_id: scope.provider_session,
            provider_thread: scope.provider_thread,
            instance: scope.instance,
            driver: scope.driver,
        },
        &adapter,
        session.as_ref(),
        TextTurnRequest {
            run: scope.run,
            attempt: scope.attempt,
            root_node: scope.root_node,
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            app_thread: &snapshot.app,
            provider_thread: &idle_provider,
            message: &snapshot.message,
            model_selection: &model,
        },
    )
    .map_err(|_| PreviewError::State)?;
    if turn.provider_thread != snapshot.active_provider {
        return Err(PreviewError::State);
    }

    let mut received = session.subscribe();
    session
        .start_turn(turn)
        .await
        .map_err(|_| PreviewError::State)?;
    // The in-process fake publishes its bounded script synchronously when its
    // future succeeds. Absence is an error, not evidence that the turn ran.
    let first = received.try_recv().map_err(|_| PreviewError::State)?;
    let provider_turn = provider_turn_id(send);
    let binding = TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(&provider_turn),
    };
    let fact = normalize_running_provider_turn(
        binding,
        scope.instance,
        &first,
        ProviderTurnUpdateScope {
            attempt: scope.attempt,
            ordinal: 1,
            native_turn_id: Some(provider_turn.as_str()),
            native_thread_id: Some(scope.thread.as_str()),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: EventId::new(format!("{}:started", provider_turn.as_str())),
            raw_event_id: Some(RawEventId::new(format!(
                "{}:raw-started",
                provider_turn.as_str()
            ))),
            occurred_at: snapshot.started_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    persist_claimed_running_provider_turn(
        &store.db,
        &claim,
        &scope,
        &provider_turn,
        scope.thread.as_str(),
        &fact,
    )
    .map_err(|_| PreviewError::State)?;
    acknowledge_start(store, &scope, lease, owner, provider_turn.as_str())?;
    store.outbox.clear_cancellation(&lease.id).await;
    store.outbox.notify_committed();

    Ok(ActivePreviewTurn {
        owner: store.owner,
        thread: scope.thread.clone(),
        command: send.command_id().clone(),
        started_at: snapshot.started_at,
        ordinal: 1,
        adapter,
        session,
        frames: received,
        feed,
        default_finish: None,
    })
}

#[derive(PartialEq)]
pub(super) struct DeliverySnapshot {
    pub(super) app: Value,
    pub(super) active_provider: Value,
    pub(super) message: Value,
    pub(super) capabilities: Map<String, Value>,
    pub(super) started_at: Timestamp,
}

pub(super) fn check_delivery(
    store: &PreviewStore,
    send: &PreviewSend,
    claim: &StartDeliveryClaim<'_>,
    scope: &RunStartTarget<'_>,
    lease: &EffectRow,
) -> Result<DeliverySnapshot, PreviewError> {
    let tx = store
        .db
        .connection()
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    seed::require_registered(&store.db, send)?;
    let observed = now();
    let template = provider_template(send, &observed);
    let selected = model();
    require_scoped_first_send_delivery_in(
        &store.db,
        &tx,
        &ProjectId::new(send.project.to_string()),
        &send.command,
        request(send, &observed, &template, &selected),
        claim,
        scope,
    )
    .map_err(|_| PreviewError::State)?;
    let (app, active, prompt, caps, started_at): (String, String, String, String, String) = tx
        .query_row(
            "SELECT app.payload_json, native.payload_json, msg.payload_json,
                    ses.payload_json, root.started_at
             FROM orchestration_v2_projection_threads app
             JOIN orchestration_v2_projection_provider_threads native
                ON native.thread_id=app.thread_id AND native.provider_thread_id=?2
             JOIN orchestration_v2_projection_provider_sessions ses
                ON ses.thread_id=app.thread_id AND ses.provider_session_id=?3
             JOIN orchestration_v2_projection_nodes root
                ON root.thread_id=app.thread_id AND root.node_id=?4 AND root.run_id=?5
             JOIN orchestration_v2_projection_messages msg
                ON msg.thread_id=app.thread_id AND msg.message_id=?6 AND msg.run_id=?5
                   AND msg.node_id=?4 AND msg.role='user' AND msg.streaming=0
             JOIN orchestration_v2_effect_outbox effect ON effect.effect_id=?8
             WHERE app.thread_id=?1 AND octet_length(app.payload_json)<=?7
               AND octet_length(native.payload_json)<=?7 AND octet_length(msg.payload_json)<=?7
               AND octet_length(ses.payload_json)<=?7 AND octet_length(root.started_at)=24
               AND effect.command_id=?9 AND effect.updated_at=?10",
            params![
                scope.thread.as_str(),
                scope.provider_thread.as_str(),
                scope.provider_session.as_str(),
                scope.root_node.as_str(),
                scope.run.as_str(),
                send.message.as_str(),
                MAX_PROJECTION_BYTES,
                lease.id.as_str(),
                send.command_id().as_str(),
                lease.updated_at.as_str(),
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .map_err(|_| PreviewError::State)?;
    let decode = |raw: &str| serde_json::from_str::<Value>(raw).map_err(|_| PreviewError::State);
    let message = decode(&prompt)?;
    if message["id"].as_str() != Some(send.message.as_str())
        || message["text"].as_str() != send.command.body().get("text").and_then(Value::as_str)
        || message["creationSource"] != "web"
        || started_at.parse::<jiff::Timestamp>().is_err()
    {
        return Err(PreviewError::State);
    }
    let session = decode(&caps)?;
    let capabilities = session["capabilities"]
        .as_object()
        .ok_or(PreviewError::State)?
        .clone();
    let result = DeliverySnapshot {
        app: decode(&app)?,
        active_provider: decode(&active)?,
        message,
        capabilities,
        started_at: Timestamp::new(started_at),
    };
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(result)
}

pub(super) fn acknowledge_start(
    store: &PreviewStore,
    scope: &RunStartTarget<'_>,
    lease: &EffectRow,
    worker: &str,
    turn: &str,
) -> Result<(), PreviewError> {
    if lease.lease_owner.as_deref() != Some(worker) {
        return Err(PreviewError::State);
    }
    acknowledge_claimed_start(&store.db, scope, lease, &ProviderTurnId::new(turn), &now())
        .map_err(|_| PreviewError::State)
}
