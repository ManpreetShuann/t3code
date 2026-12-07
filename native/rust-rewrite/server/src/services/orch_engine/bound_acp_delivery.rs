//! Read-only handoff from an already claimed first Start to a bound ACP
//! transport. Nothing here acquires a lease, starts a process, sends a prompt
//! or makes the resulting snapshot permission to replay.

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};

use super::{
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    effect::EffectStatus,
    first_send_scoped_delivery::require_scoped_first_send_delivery_in,
    first_send_sqlite::FirstSendRequest,
    ids::{ProjectId, ProviderSessionId, ProviderTurnId},
    outbox::EffectRow,
    provider::{ProviderSession, TurnInput},
    run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::StartDeliveryClaim,
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_text_turn},
};

const MAX_RECORD_BYTES: i64 = 128 * 1024;

/// The exact prepared intake and generation-one lease already held by the
/// caller's route owner, not values to assemble from an incoming request.
pub struct PreparedBoundAcpStart<'a> {
    pub command: &'a ServerCommand,
    pub request: FirstSendRequest<'a>,
    pub lease: &'a EffectRow,
}

/// Exact owned turn input and namespace. This is an observation, not a lease:
/// the caller must serialize any subsequent dispatch with release, replacement
/// or cancellation of its route and recheck the lease when control is lost.
#[must_use]
pub struct BoundAcpDelivery {
    project: ProjectId,
    session: ProviderSessionId,
    provider_turn: ProviderTurnId,
    native_session: String,
    turn: TurnInput,
}

impl BoundAcpDelivery {
    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    pub fn session(&self) -> &ProviderSessionId {
        &self.session
    }

    /// Expected app-side turn ID, not an ACP-assigned native turn ID.
    pub fn provider_turn(&self) -> &ProviderTurnId {
        &self.provider_turn
    }

    pub fn native_session(&self) -> &str {
        &self.native_session
    }

    pub fn into_turn_input(self) -> TurnInput {
        self.turn
    }
}

pub fn prepare_bound_acp_delivery(
    store: &Store,
    binding: &BoundAcpStart,
    prepared: PreparedBoundAcpStart<'_>,
    adapter: &AcpProviderAdapter,
    live: &dyn ProviderSession,
) -> Stored<BoundAcpDelivery> {
    let PreparedBoundAcpStart {
        command,
        request,
        lease,
    } = prepared;
    let ids = &request.target;
    let model = request.model;
    let message_id = request.message;
    if request.thread != binding.thread()
        || command.thread_id() != binding.thread()
        || ids.instance != binding.instance()
        || ids.provider_thread != binding.provider_thread()
        || live.provider_session() != binding.ready()
        || &lease.thread_id != binding.thread()
        || &lease.command_id != command.command_id()
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
        || lease.request.to_wire() != json!({"type":"provider-turn.start","runId":ids.run})
    {
        return Err(conflict());
    }
    let target = RunStartTarget {
        thread: binding.thread(),
        run: ids.run,
        attempt: ids.attempt,
        root_node: ids.root,
        provider_thread: binding.provider_thread(),
        provider_session: binding.session(),
        instance: binding.instance(),
        driver: "acp",
    };
    let owner = lease.lease_owner.as_deref().ok_or_else(conflict)?;
    let claim = StartDeliveryClaim {
        effect: &lease.id,
        worker_id: owner,
        claim_attempt_count: lease.attempt_count,
    };
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    require_scoped_first_send_delivery_in(
        store,
        &tx,
        binding.project(),
        command,
        request,
        &claim,
        &target,
    )?;

    // Reuse the existing full projection/claim fence above; only recover the
    // exact bounded JSON inputs to the transport from the same transaction.
    let records: [String; 4] = tx
        .query_row(
            "SELECT app.payload_json, native.payload_json, prompt.payload_json, ready.payload_json
             FROM orchestration_v2_projection_threads AS app
             JOIN orchestration_v2_projection_provider_threads AS native
               ON native.thread_id=app.thread_id AND native.provider_thread_id=?2
             JOIN orchestration_v2_projection_messages AS prompt ON prompt.thread_id=app.thread_id
               AND prompt.message_id=?3 AND prompt.run_id=?4 AND prompt.node_id=?5
             JOIN orchestration_v2_projection_provider_sessions AS ready
               ON ready.thread_id=app.thread_id AND ready.provider_session_id=?6
             JOIN orchestration_v2_effect_outbox AS lease ON lease.effect_id=?7
             WHERE app.thread_id=?1 AND lease.updated_at=?8
               AND typeof(app.payload_json)='text' AND octet_length(app.payload_json)<=?9
               AND typeof(native.payload_json)='text' AND octet_length(native.payload_json)<=?9
               AND typeof(prompt.payload_json)='text' AND octet_length(prompt.payload_json)<=?9
               AND typeof(ready.payload_json)='text' AND octet_length(ready.payload_json)<=?9",
            params![
                binding.thread().as_str(),
                binding.provider_thread().as_str(),
                message_id.as_str(),
                target.run.as_str(),
                target.root_node.as_str(),
                binding.session().as_str(),
                lease.id.as_str(),
                lease.updated_at.as_str(),
                MAX_RECORD_BYTES,
            ],
            |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
        )
        .optional()
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let [app, active, message, ready] =
        records.map(|s| serde_json::from_str::<Value>(&s).map_err(|_| conflict()));
    let (app, active, message, ready) = (app?, active?, message?, ready?);
    if app["projectId"].as_str() != Some(binding.project().as_str())
        || message["id"].as_str() != Some(message_id.as_str())
        || message["text"].as_str() != command.body().get("text").and_then(Value::as_str)
        || message.get("creationSource") != command.body().get("creationSource")
        || &ready != binding.ready()
    {
        return Err(conflict());
    }
    let mut idle = binding.idle().clone();
    // Startup deliberately assigns durable placeholder/transition timestamps
    // to the bound provider thread. All its other fields must still agree
    // exactly with the original peer record after the standard promotion.
    idle["createdAt"] = active["createdAt"].clone();
    idle["updatedAt"] = active["updatedAt"].clone();
    let turn = prepare_bound_text_turn(
        BoundTextTurn {
            thread: binding.thread(),
            session_id: binding.session(),
            provider_thread: binding.provider_thread(),
            instance: binding.instance(),
            driver: "acp",
        },
        adapter,
        live,
        TextTurnRequest {
            run: target.run,
            attempt: target.attempt,
            root_node: target.root_node,
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            app_thread: &app,
            provider_thread: &idle,
            message: &message,
            model_selection: model,
        },
    )
    .map_err(|_| conflict())?;
    if turn.provider_thread != active {
        return Err(conflict());
    }
    tx.commit().map_err(|_| conflict())?;
    Ok(BoundAcpDelivery {
        project: binding.project().clone(),
        session: binding.session().clone(),
        provider_turn: ProviderTurnId::new(format!("acp-text-turn:{}:1", target.attempt)),
        native_session: binding.native_session().to_owned(),
        turn,
    })
}

fn conflict() -> StoreError {
    StoreError("bound ordinary ACP Start delivery fence conflict".into())
}
