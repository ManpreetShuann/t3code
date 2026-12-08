//! Passive same-snapshot delivery fence for the ordinary ACP interrupt fixture.
//! Callers own execution, lease renewal/settlement and revalidation after
//! leaving this transaction; this check never reserves or calls anything.

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    bound_acp_continuation_checkpoint::CANCELLED_BOUND_ACP_CHECKPOINT_REASON,
    bound_acp_continuation_proof::{BoundAcpContinuationInput, require_bound_predecessor_terminal},
    bound_acp_second_owner::SecondGenesis,
    bound_acp_selected_enrollment::{SelectedEnrollmentProof, SelectedLocalStart},
    bound_acp_start::BoundAcpStart,
    effect::EffectStatus,
    event::StoredEvent,
    ids::{CommandId, EffectId, ProviderSessionId, ProviderTurnId, RunAttemptId, Timestamp},
    ingest::TextBinding,
    outbox::EffectRow,
    provider::ProviderSession,
    run_completion::RootCompletionScope,
    run_fence_sqlite::require_current_running_attempt,
};

const MAX_REQUEST_BYTES: i64 = 80 * 1024;
const MAX_RECORD_BYTES: i64 = 512 * 1024;

/// Only this serialized private owner may claim a bound ordinal-two Stop.
pub(super) const BOUND_SECOND_STOP_WORKER: &str = "bound-local-second-stop";

pub struct InterruptDeliveryClaim<'a> {
    pub effect: &'a EffectId,
    pub worker_id: &'a str,
    /// Exact generation returned by outbox claim, not a run attempt ordinal.
    pub claim_attempt_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InterruptRequest<'a> {
    #[serde(borrow, rename = "type")]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_session_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_thread_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_turn_id: std::borrow::Cow<'a, str>,
}

/// Original first-root Stop preserves its pinned receipt tag and exact
/// preissued command ID through both wire preparation and durable ACK.
#[derive(Clone, Copy)]
pub(super) enum FirstInterruptReceipt<'a> {
    RunInterrupt,
    OriginalThreadStop(&'a CommandId),
}

impl FirstInterruptReceipt<'_> {
    fn command_type(self) -> &'static str {
        match self {
            Self::RunInterrupt => "run.interrupt",
            Self::OriginalThreadStop(_) => "thread.stop",
        }
    }

    fn matches(self, command: &str, generation: u32) -> bool {
        match self {
            Self::RunInterrupt => true,
            Self::OriginalThreadStop(expected) => generation == 1 && command == expected.as_str(),
        }
    }
}

pub fn require_claimed_active_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
) -> Stored<()> {
    require_claimed_first_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        FirstInterruptReceipt::RunInterrupt,
    )
}

pub(super) fn require_claimed_first_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    receipt: FirstInterruptReceipt<'_>,
) -> Stored<()> {
    require_claimed_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        InterruptScope::First(receipt),
    )
}

pub(super) fn require_claimed_generated_second_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
) -> Stored<()> {
    let thread = binding.thread.as_str();
    if !exact_generated_interrupt_binding(binding, attempt)
        || session.as_str() != format!("fixture-project:provider-session:{thread}")
    {
        return Err(conflict());
    }
    require_claimed_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        InterruptScope::GeneratedSecond,
    )
}

pub(super) fn require_claimed_wire_second_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
) -> Stored<()> {
    // A prior delivery is never retried against an uncertain live session.
    if claim.claim_attempt_count != 1
        || !exact_wire_second_interrupt_binding(binding, attempt)
        || session.as_str() != format!("fixture-project:provider-session:{}", binding.thread)
    {
        return Err(conflict());
    }
    require_claimed_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        InterruptScope::WireSecond,
    )
}

pub(super) fn exact_wire_second_interrupt_binding(
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
) -> bool {
    let thread = binding.thread.as_str();
    let Some(command) = fixture_run_command(binding) else {
        return false;
    };
    exact_fixture_root(binding, attempt, command)
        && binding.provider_thread.is_some_and(|provider_thread| {
            provider_thread.as_str()
                == format!("wire-acp:fixture-project:provider-session:{thread}")
        })
        && binding
            .provider_turn
            .is_some_and(|turn| turn.as_str() == format!("acp-text-turn:{attempt}:2"))
}

pub(super) fn exact_generated_interrupt_binding(
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
) -> bool {
    let thread = binding.thread.as_str();
    let Some(command) = fixture_run_command(binding) else {
        return false;
    };
    exact_fixture_root(binding, attempt, command)
        && binding.provider_thread.is_some_and(|native| {
            native.as_str() == format!("fixture-project:provider-thread:{thread}")
        })
        && binding.provider_turn.is_some_and(|turn| {
            turn.as_str()
                == format!("fixture-project:provider-turn:fixture-project:send:{thread}:{command}")
        })
}

fn fixture_run_command<'a>(binding: &TextBinding<'a>) -> Option<&'a str> {
    binding
        .run
        .as_str()
        .strip_prefix(&format!("fixture-project:run:{}:", binding.thread))
}

fn exact_fixture_root(binding: &TextBinding<'_>, attempt: &RunAttemptId, command: &str) -> bool {
    use uuid::{Uuid, Variant, Version};

    let canonical_v4 = |id: &str| {
        Uuid::try_parse(id).is_ok_and(|parsed| {
            parsed.get_variant() == Variant::RFC4122
                && parsed.get_version() == Some(Version::Random)
                && parsed.to_string() == id
        })
    };
    let thread = binding.thread.as_str();
    canonical_v4(thread)
        && canonical_v4(command)
        && binding.driver == "acp"
        && binding.instance.as_str() == super::project_preview::PREVIEW_INSTANCE
        && binding.node.as_str() == format!("fixture-project:root:{thread}:{command}")
        && attempt.as_str() == format!("fixture-project:attempt:{thread}:{command}")
}

/// Process-local intent authority for the exact second ACP run. Only the
/// owner holding the acknowledged start can mint this; it is not a claim,
/// wire confirmation, or restart credential.
#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
pub(super) struct BoundSecondInterruptScope<'a> {
    owner: &'a Store,
    live: &'a dyn ProviderSession,
    root: RootCompletionScope<'a>,
    native: &'a BoundAcpStart,
    send: &'a CommandId,
    stop: &'a CommandId,
    running: &'a StoredEvent,
    genesis: SecondGenesis<'a>,
    start_ack: &'a Timestamp,
    selected: Option<SelectedStopAuthority<'a>>,
}

struct SelectedStopAuthority<'a> {
    input: &'a BoundAcpContinuationInput<'a>,
    facts: &'a [StoredEvent],
    local_start: SelectedLocalStart,
}

#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
impl<'a> BoundSecondInterruptScope<'a> {
    pub(super) fn store(&self) -> &'a Store {
        self.owner
    }

    pub(super) fn live(&self) -> &'a dyn ProviderSession {
        self.live
    }

    pub(super) fn root(&self) -> RootCompletionScope<'a> {
        self.root
    }

    pub(super) fn binding(&self) -> TextBinding<'a> {
        TextBinding {
            thread: self.root.thread,
            run: self.root.run,
            node: self.root.root_node,
            driver: self.root.driver,
            instance: self.root.instance,
            provider_thread: Some(self.root.provider_thread),
            provider_turn: Some(self.root.provider_turn),
        }
    }

    pub(super) fn native(&self) -> &'a BoundAcpStart {
        self.native
    }

    pub(super) fn genesis(&self) -> SecondGenesis<'a> {
        self.genesis
    }

    pub(super) fn require_original_genesis(&self, tx: &Transaction<'_>) -> Stored<()> {
        require_interrupt_store_transaction(self.owner, tx)?;
        if let SecondGenesis::SelectedStoppable(witness) = self.genesis {
            let selected = self.selected.as_ref().ok_or_else(conflict)?;
            let input = selected.input;
            require_bound_predecessor_terminal(
                self.owner,
                tx,
                self.native,
                input.first_command,
                &input.first,
                self.live,
            )?;
            return require_selected_second_stop_local_start(
                self.owner,
                tx,
                self.native,
                self.root,
                witness,
                selected.facts,
                &selected.local_start,
            );
        }
        verify_second_stop_genesis(self.genesis, tx, self.native)
    }

    #[allow(dead_code, reason = "consumed by selected terminal settlement")]
    pub(super) fn selected_local_start(&self) -> Option<&SelectedLocalStart> {
        self.selected.as_ref().map(|selected| &selected.local_start)
    }

    pub(super) fn command(&self) -> &'a CommandId {
        self.stop
    }
}

fn require_interrupt_store_transaction(store: &Store, tx: &Transaction<'_>) -> Stored<()> {
    if !std::ptr::eq(store.connection(), &**tx) || tx.is_autocommit() {
        return Err(conflict());
    }
    Ok(())
}

/// Recheck the selected app clock from the exact local Start facts,
/// never from the Running or ACK observations.
fn require_selected_second_stop_local_start(
    store: &Store,
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    root: RootCompletionScope<'_>,
    enrollment: &SelectedEnrollmentProof,
    committed_local_start: &[StoredEvent],
    local_start: &SelectedLocalStart,
) -> Stored<()> {
    require_interrupt_store_transaction(store, tx)?;
    let [_, _, run, attempt, node] = committed_local_start else {
        return Err(conflict());
    };
    if root.driver != "acp"
        || root.thread != binding.thread()
        || root.instance != binding.instance()
        || root.provider_thread != binding.provider_thread()
        || run.event.base.run_id.as_ref() != Some(root.run)
        || run.event.base.node_id.as_ref() != Some(root.root_node)
        || run.event.payload["id"].as_str() != Some(root.run.as_str())
        || run.event.payload["activeAttemptId"].as_str() != Some(root.attempt.as_str())
        || attempt.event.payload["id"].as_str() != Some(root.attempt.as_str())
        || attempt.event.payload["runId"].as_str() != Some(root.run.as_str())
        || node.event.payload["id"].as_str() != Some(root.root_node.as_str())
    {
        return Err(conflict());
    }
    for fact in committed_local_start {
        let base = &fact.event.base;
        let sequence = i64::try_from(fact.sequence).map_err(|_| conflict())?;
        let exact: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_events
              WHERE sequence=?1 AND event_id=?2 AND aggregate_kind='thread' AND stream_id=?3
                AND command_id IS NULL AND actor_kind='server' AND application_event_version=2
                AND event_type=?4 AND occurred_at=?5 AND payload_json=?6
                AND CASE WHEN octet_length(metadata_json)<=?7 AND json_valid(metadata_json)
                  THEN json_extract(metadata_json,'$.runId') IS ?8
                   AND json_extract(metadata_json,'$.nodeId') IS ?9
                   AND json_extract(metadata_json,'$.driver') IS ?10
                   AND json_extract(metadata_json,'$.providerInstanceId') IS ?11
                   AND json_type(metadata_json,'$.rawEventId') IS NULL
                  ELSE 0 END)",
            params![
                sequence,
                base.id.as_str(),
                root.thread.as_str(),
                fact.event.kind.as_str(),
                base.occurred_at.as_str(),
                fact.event.payload.to_string(),
                MAX_RECORD_BYTES,
                base.run_id.as_ref().map(|id| id.as_str()),
                base.node_id.as_ref().map(|id| id.as_str()),
                base.driver.as_deref(),
                root.instance.as_str(),
            ],
            |row| row.get(0),
        )?;
        if !exact {
            return Err(conflict());
        }
    }
    enrollment.verify_local_start_scope_in(tx, binding, local_start)?;
    require_current_running_attempt(tx, root.thread, root.run, root.attempt)
}

fn verify_second_stop_genesis(
    genesis: SecondGenesis<'_>,
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
) -> Stored<()> {
    match genesis {
        SecondGenesis::Native(_) => Ok(()),
        #[cfg(unix)]
        SecondGenesis::EventShell(witness) => witness.verify_activated_in_transaction(tx, binding),
        SecondGenesis::Selected(_) | SecondGenesis::SelectedStoppable(_) => Err(conflict()),
    }
}

/// Must run before committing Stop while the owner serializes this live
/// turn. The command ID is a distinct provisioning-side ID, never taken
/// from a caller-selected run, HTTP path, or request body.
#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
pub(super) fn authorize_bound_second_interrupt<'a>(
    store: &'a Store,
    input: &'a BoundAcpContinuationInput<'a>,
    provider_turn: &'a ProviderTurnId,
    running: &'a StoredEvent,
    start_lease: &EffectRow,
    start_ack: &'a Timestamp,
    authority: (&'a CommandId, SecondGenesis<'a>, Option<&'a [StoredEvent]>),
) -> Stored<BoundSecondInterruptScope<'a>> {
    let (stop_command_id, genesis, local_start) = authority;
    let b = input.binding;
    let ids = input.second.target;
    if !genesis.allows_stop()
        || stop_command_id == input.first_command.command_id()
        || stop_command_id == input.second_command.command_id()
        || super::bound_acp_project_wire::bound_project_command_id(stop_command_id.as_str())
            .is_err()
    {
        return Err(conflict());
    }
    require_bound_second_active_start(
        store,
        input,
        provider_turn,
        running,
        start_lease,
        start_ack,
    )?;
    let selected = match (genesis, local_start) {
        (SecondGenesis::SelectedStoppable(_), Some(facts)) => Some(SelectedStopAuthority {
            input,
            facts,
            local_start: SelectedLocalStart::from_committed_start(facts)?,
        }),
        (SecondGenesis::SelectedStoppable(_), None) | (_, Some(_)) => return Err(conflict()),
        (_, None) => None,
    };
    let scope = BoundSecondInterruptScope {
        owner: store,
        live: input.live,
        root: RootCompletionScope {
            thread: b.thread(),
            run: ids.run,
            attempt: ids.attempt,
            root_node: ids.root,
            provider_thread: b.provider_thread(),
            provider_turn,
            checkpoint_scope: ids.checkpoint_scope,
            instance: b.instance(),
            driver: "acp",
        },
        native: b,
        send: input.second_command.command_id(),
        stop: stop_command_id,
        running,
        start_ack,
        genesis,
        selected,
    };
    let tx = store.connection().unchecked_transaction()?;
    scope.require_original_genesis(&tx)?;
    let occupied: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_command_receipts WHERE command_id=?1
            UNION ALL SELECT 1 FROM orchestration_events WHERE command_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE command_id=?1
        )",
        [stop_command_id.as_str()],
        |row| row.get(0),
    )?;
    if occupied {
        return Err(conflict());
    }
    tx.commit()?;
    Ok(scope)
}

/// Validate the exact first-generation lease and its original Stop fact.
/// This reads only; delivery and atomic terminal settlement remain separate.
pub(super) fn require_claimed_bound_second_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    scope: &BoundSecondInterruptScope<'_>,
) -> Stored<()> {
    if !exact_bound_second_interrupt_claim(claim, scope.stop, scope.root.provider_turn) {
        return Err(conflict());
    }
    scope.require_original_genesis(tx)?;
    require_claimed_interrupt(
        tx,
        claim,
        &scope.binding(),
        scope.root.attempt,
        scope.native.session(),
        InterruptScope::BoundSecond(scope),
    )?;
    let still_exact: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_threads app
            JOIN orchestration_v2_projection_provider_turns turn ON turn.thread_id=app.thread_id
            JOIN orchestration_v2_projection_provider_session_bindings bound ON bound.thread_id=app.thread_id
            JOIN orchestration_v2_effect_outbox started ON started.thread_id=app.thread_id
            JOIN orchestration_v2_effect_outbox stop ON stop.thread_id=app.thread_id
            JOIN orchestration_command_receipts receipt ON receipt.command_id=stop.command_id
            WHERE app.thread_id=?1 AND app.project_id=?2 AND app.fork_run_ids_json IS NULL
              AND bound.provider_session_id=?3
              AND turn.provider_turn_id=?4 AND turn.started_at=?5 AND turn.payload_json=?6
              AND started.effect_id=?7 AND started.updated_at=?8 AND started.completed_at=?8
              AND stop.effect_id=?9 AND stop.command_id=?10
              AND typeof(receipt.accepted_at)='text' AND octet_length(receipt.accepted_at)=24
              AND typeof(stop.updated_at)='text' AND octet_length(stop.updated_at)=24
              AND stop.created_at=receipt.accepted_at AND stop.available_at=receipt.accepted_at
              AND receipt.accepted_at>=?8 AND stop.updated_at>=receipt.accepted_at
              AND NOT EXISTS (
                  SELECT 1 FROM orchestration_v2_projection_provider_session_bindings other
                  WHERE (other.thread_id=?1 AND other.provider_session_id<>?3)
                     OR (other.provider_session_id=?3 AND other.thread_id<>?1))
              AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs
                   WHERE thread_id=?1 LIMIT 3))=2
              AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_turns
                   WHERE thread_id=?1 LIMIT 3))=2
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox other
                   WHERE other.thread_id=?1 AND other.effect_id<>?9
                     AND other.status IN ('pending','running','failed'))
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests
                   WHERE thread_id=?1)
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages
                   WHERE thread_id=?1 AND run_id=?11 AND role='assistant')
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items
                   WHERE thread_id=?1 AND run_id=?11 AND type='run_interrupt_result')
         )",
        params![scope.root.thread.as_str(), scope.native.project().as_str(),
            scope.native.session().as_str(), scope.root.provider_turn.as_str(),
            scope.running.event.base.occurred_at.as_str(), scope.running.event.payload.to_string(),
            format!("effect:{}:provider-turn.start:{}", scope.send, scope.root.run),
            scope.start_ack.as_str(), claim.effect.as_str(), scope.stop.as_str(), scope.root.run.as_str()],
        |row| row.get(0),
    )?;
    if !still_exact {
        return Err(conflict());
    }
    Ok(())
}

fn exact_bound_second_interrupt_claim(
    claim: &InterruptDeliveryClaim<'_>,
    stop: &CommandId,
    turn: &ProviderTurnId,
) -> bool {
    claim.claim_attempt_count == 1
        && claim.worker_id == BOUND_SECOND_STOP_WORKER
        && claim.effect.as_str() == format!("effect:{stop}:provider-turn.interrupt:{turn}")
}

#[derive(Clone, Copy)]
enum InterruptScope<'a> {
    First(FirstInterruptReceipt<'a>),
    GeneratedSecond,
    WireSecond,
    BoundSecond(&'a BoundSecondInterruptScope<'a>),
}

impl InterruptScope<'_> {
    fn ordinal(self) -> u64 {
        match self {
            Self::First(_) => 1,
            Self::GeneratedSecond => 2,
            Self::WireSecond | Self::BoundSecond(_) => 2,
        }
    }

    fn command_type(self) -> &'static str {
        match self {
            Self::First(receipt) => receipt.command_type(),
            _ => "run.interrupt",
        }
    }

    fn wire_native_thread(self, _binding: &TextBinding<'_>) -> Option<String> {
        match self {
            Self::WireSecond => Some(format!("wire-preview-native:{}", _binding.thread)),
            Self::BoundSecond(scope) => Some(scope.native.native_session().to_owned()),
            _ => None,
        }
    }
}

/// The durable second Start must have succeeded before the Stop intent can
/// be written. This does not prove a live handle or an interrupt claim.
pub(super) fn require_succeeded_wire_second_start(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
) -> Stored<()> {
    let command = fixture_run_command(binding).ok_or_else(conflict)?;
    let thread = binding.thread.as_str();
    let attempt = RunAttemptId::new(format!("fixture-project:attempt:{thread}:{command}"));
    if !exact_wire_second_interrupt_binding(binding, &attempt) {
        return Err(conflict());
    }
    let send = format!("fixture-project:send:{thread}:{command}");
    require_succeeded_second_start(tx, binding, &send, true)
}

/// Read-only gate for the privately owned second ACP slot. It is used only
/// with the owner-held frame following successful start acknowledgement.
/// It neither acquires an interrupt claim nor authorizes any wire call.
pub(super) fn require_bound_second_active_start(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    provider_turn: &ProviderTurnId,
    running: &StoredEvent,
    lease: &EffectRow,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    let b = input.binding;
    let next = &input.second;
    let ids = next.target;
    let old = input.first.target;
    let send = input.second_command.command_id();
    let frame = &running.event;
    let started = frame.base.occurred_at.as_str();
    let canonical = |value: &str| {
        value
            .parse::<jiff::Timestamp>()
            .ok()
            .filter(|at| at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value)
    };
    let (Some(accepted), Some(started_time), Some(ack), Some(claimed)) = (
        canonical(next.accepted_at.as_str()),
        canonical(started),
        canonical(acknowledged_at.as_str()),
        canonical(lease.updated_at.as_str()),
    ) else {
        return Err(conflict());
    };
    if accepted > started_time
        || started_time > ack
        || claimed > ack
        || next.thread != b.thread()
        || next.project != b.project()
        || ids.provider_thread != b.provider_thread()
        || ids.instance != b.instance()
        || next.prior_run != old.run
        || next.prior_ordinal != 1
        || provider_turn.as_str() != format!("acp-text-turn:{}:2", ids.attempt)
        || &lease.thread_id != b.thread()
        || &lease.command_id != send
        || lease.id.as_str() != format!("effect:{send}:provider-turn.start:{}", ids.run)
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || running.command_id.is_some()
        || frame.thread_id() != b.thread()
        || frame.base.provider_instance_id.as_ref() != Some(b.instance())
        || frame.base.run_id.as_ref() != Some(ids.run)
        || frame.base.node_id.as_ref() != Some(ids.root)
        || frame.kind.as_str() != "provider-turn.updated"
        || frame.payload["id"] != provider_turn.as_str()
        || frame.payload["ordinal"] != 2
        || frame.payload["status"] != "running"
        || frame.payload["startedAt"] != started
        || frame.payload.get("nativeTurnRef") != Some(&Value::Null)
        || frame.payload["nativeThreadRef"]
            != json!({"driver":"acp","nativeId":b.native_session(),"strength":"strong"})
    {
        return Err(conflict());
    }

    let tx = store.connection().unchecked_transaction()?;
    let completed = require_bound_predecessor_terminal(
        store,
        &tx,
        b,
        input.first_command,
        &input.first,
        input.live,
    )?;
    require_current_running_attempt(&tx, b.thread(), ids.run, ids.attempt)?;
    let binding = TextBinding {
        thread: b.thread(),
        run: ids.run,
        node: ids.root,
        driver: "acp",
        instance: b.instance(),
        provider_thread: Some(b.provider_thread()),
        provider_turn: Some(provider_turn),
    };
    require_succeeded_second_start(&tx, &binding, send.as_str(), true)?;
    let capture = format!("effect:checkpoint.capture:{}", old.run);
    let exact: bool = tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM orchestration_v2_projection_provider_turns turn
            JOIN orchestration_v2_projection_provider_threads peer
              ON peer.thread_id=turn.thread_id AND peer.provider_thread_id=turn.provider_thread_id
            JOIN orchestration_v2_projection_threads app
              ON app.thread_id=turn.thread_id AND app.active_provider_thread_id=turn.provider_thread_id
            JOIN orchestration_v2_projection_runs run ON run.thread_id=turn.thread_id AND run.run_id=?7
            JOIN orchestration_v2_projection_run_attempts attempt
              ON attempt.run_id=run.run_id AND attempt.thread_id=turn.thread_id AND attempt.attempt_id=?5
            JOIN orchestration_v2_projection_nodes root
              ON root.run_id=run.run_id AND root.thread_id=turn.thread_id AND root.node_id=?4
            JOIN orchestration_events fact ON fact.sequence=?8 AND fact.event_id=?9
            JOIN orchestration_v2_effect_outbox start ON start.effect_id=?11 AND start.thread_id=turn.thread_id
            JOIN orchestration_v2_effect_outbox capture ON capture.effect_id=?13 AND capture.thread_id=turn.thread_id
            WHERE turn.thread_id=?1 AND turn.provider_turn_id=?2 AND turn.provider_thread_id=?3
              AND turn.node_id=?4 AND turn.run_attempt_id=?5 AND turn.ordinal=2
              AND turn.status='running' AND turn.started_at=?6 AND turn.completed_at IS NULL
              AND turn.payload_json=?10
              AND app.project_id=?21 AND app.provider_instance_id=?19
              AND app.archived_at IS NULL AND app.deleted_at IS NULL AND app.fork_run_ids_json IS NULL
              AND peer.driver='acp' AND peer.status='active' AND peer.owner_node_id IS NULL
              AND peer.provider_session_id=?18 AND peer.provider_instance_id=?19
              AND peer.first_run_ordinal=1 AND peer.last_run_ordinal=2
              AND CASE WHEN octet_length(peer.payload_json)<=?23 AND json_valid(peer.payload_json)
                    THEN json_extract(peer.payload_json,'$.nativeThreadRef.nativeId')=?22
                     AND json_extract(peer.payload_json,'$.nativeThreadRef.driver')='acp'
                     AND json_extract(peer.payload_json,'$.nativeThreadRef.strength')='strong'
                    ELSE 0 END
              AND run.ordinal=2 AND run.status='running' AND run.completed_at IS NULL AND run.requested_at=?16
              AND run.provider_thread_id=?3 AND run.provider_instance_id=?19
              AND attempt.attempt_ordinal=1 AND attempt.root_node_id=?4 AND attempt.status='running'
              AND attempt.provider_thread_id=?3 AND attempt.provider_instance_id=?19
              AND (attempt.provider_turn_id IS NULL OR attempt.provider_turn_id=?2)
              AND CASE WHEN octet_length(attempt.payload_json)<=?23 AND json_valid(attempt.payload_json)
                    THEN json_extract(attempt.payload_json,'$.nativeThreadId')=?22 ELSE 0 END
              AND root.root_node_id=?4 AND root.parent_node_id IS NULL AND root.runtime_request_id IS NULL
              AND root.kind='root_turn' AND root.status='running' AND root.completed_at IS NULL
              AND root.provider_thread_id=?3 AND (root.provider_turn_id IS NULL OR root.provider_turn_id=?2)
              AND fact.aggregate_kind='thread' AND fact.stream_id=?1 AND fact.command_id IS NULL
              AND fact.event_type='provider-turn.updated' AND fact.application_event_version=2
              AND fact.occurred_at=?6 AND fact.payload_json=?10
              AND start.updated_at=?12 AND start.completed_at=?12
              AND start.created_at=?16 AND start.available_at=?16
              AND capture.command_id=?14 AND capture.effect_type='checkpoint.capture'
              AND capture.status='cancelled' AND capture.attempt_count=0
              AND capture.lease_owner IS NULL AND capture.lease_expires_at IS NULL
              AND capture.last_error=?15 AND capture.completed_at=?16 AND capture.updated_at=?16
              AND capture.created_at=?17 AND capture.available_at=?17 AND capture.payload_json=?20
              AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs
                   WHERE thread_id=?1 LIMIT 3))=2
              AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_turns
                   WHERE thread_id=?1 LIMIT 3))=2
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox
                   WHERE thread_id=?1 AND status IN ('pending','running','failed'))
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests
                   WHERE thread_id=?1)
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_messages
                   WHERE thread_id=?1 AND run_id=?7 AND role='assistant')
              AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_turn_items
                   WHERE thread_id=?1 AND run_id=?7 AND type IN ('run_interrupt_request','run_interrupt_result'))
        )",
        params![b.thread().as_str(), provider_turn.as_str(), b.provider_thread().as_str(),
            ids.root.as_str(), ids.attempt.as_str(), started, ids.run.as_str(),
            running.sequence, frame.base.id.as_str(), frame.payload.to_string(),
            lease.id.as_str(), acknowledged_at.as_str(), capture, format!("command:{capture}"),
            CANCELLED_BOUND_ACP_CHECKPOINT_REASON, next.accepted_at.as_str(), completed,
            b.session().as_str(), b.instance().as_str(),
            json!({"type":"checkpoint.capture","runId":old.run,"scopeId":old.checkpoint_scope}).to_string(),
            b.project().as_str(), b.native_session(), MAX_RECORD_BYTES],
        |row| row.get(0),
    )?;
    if !exact {
        return Err(conflict());
    }
    tx.commit()?;
    Ok(())
}

fn require_succeeded_second_start(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    send: &str,
    wire: bool,
) -> Stored<()> {
    let started: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3
               AND effect_type='provider-turn.start' AND status='succeeded'
               AND attempt_count=1 AND lease_owner IS NULL AND lease_expires_at IS NULL
               AND completed_at=updated_at AND completed_at IS NOT NULL AND last_error IS NULL
               AND (?6=0 OR 1=(SELECT COUNT(*)
                   FROM orchestration_v2_effect_outbox
                   WHERE command_id=?2 AND thread_id=?3 AND effect_type='provider-turn.start'))
               AND CASE WHEN octet_length(payload_json)<=?5 AND json_valid(payload_json)
                   THEN json_extract(payload_json,'$.type')='provider-turn.start'
                    AND json_extract(payload_json,'$.runId')=?4
                    AND (SELECT COUNT(*) FROM json_each(payload_json))=2 ELSE 0 END
        )",
        params![
            format!("effect:{send}:provider-turn.start:{}", binding.run),
            send,
            binding.thread.as_str(),
            binding.run.as_str(),
            MAX_REQUEST_BYTES,
            wire,
        ],
        |row| row.get(0),
    )?;
    if !started {
        return Err(conflict());
    }
    Ok(())
}

fn require_claimed_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    scope: InterruptScope<'_>,
) -> Stored<()> {
    let ordinal = scope.ordinal();
    let wire_native_thread = scope.wire_native_thread(binding);
    let native_thread = binding.provider_thread.ok_or_else(conflict)?.as_str();
    let native_turn = binding.provider_turn.ok_or_else(conflict)?.as_str();
    if binding.driver != "acp"
        || claim.claim_attempt_count == 0
        || ![
            claim.effect.as_str(),
            claim.worker_id,
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            binding.instance.as_str(),
            attempt.as_str(),
            session.as_str(),
            native_thread,
            native_turn,
        ]
        .into_iter()
        .all(entity)
    {
        return Err(conflict());
    }
    let (command_id, payload): (String, String) = tx
        .query_row(
            "SELECT command_id, payload_json FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND thread_id=?2 AND effect_type='provider-turn.interrupt'
               AND status='running' AND lease_owner=?3 AND lease_expires_at IS NULL
               AND typeof(attempt_count)='integer' AND attempt_count=?4
               AND completed_at IS NULL AND last_error IS NULL
               AND octet_length(command_id)<=4096
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
            params![
                claim.effect.as_str(),
                binding.thread.as_str(),
                claim.worker_id,
                claim.claim_attempt_count,
                MAX_REQUEST_BYTES,
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let request: InterruptRequest<'_> = serde_json::from_str(&payload).map_err(|_| conflict())?;
    if !entity(&command_id)
        || claim.effect.as_str()
            != format!("effect:{command_id}:provider-turn.interrupt:{native_turn}")
        || request.kind != "provider-turn.interrupt"
        || request.provider_session_id != session.as_str()
        || request.provider_thread_id != native_thread
        || request.provider_turn_id != native_turn
    {
        return Err(conflict());
    }

    let second = match scope {
        InterruptScope::First(receipt) => {
            if !receipt.matches(&command_id, claim.claim_attempt_count) {
                return Err(conflict());
            }
            None
        }
        InterruptScope::BoundSecond(owned) => {
            if command_id != owned.stop.as_str() {
                return Err(conflict());
            }
            require_succeeded_second_start(tx, binding, owned.send.as_str(), true)?;
            None
        }
        InterruptScope::GeneratedSecond => Some((
            std::borrow::Cow::Borrowed(
                native_turn
                    .strip_prefix("fixture-project:provider-turn:")
                    .ok_or_else(conflict)?,
            ),
            "fixture-project:stop:",
        )),
        InterruptScope::WireSecond => {
            let command = fixture_run_command(binding).ok_or_else(conflict)?;
            Some((
                std::borrow::Cow::Owned(format!(
                    "fixture-project:send:{}:{command}",
                    binding.thread
                )),
                "fixture-project:wire-stop:",
            ))
        }
    };
    if let Some((send, stop_prefix)) = second {
        if command_id != format!("{stop_prefix}{send}") {
            return Err(conflict());
        }
        require_succeeded_second_start(tx, binding, send.as_ref(), wire_native_thread.is_some())?;
    }

    require_current_running_attempt(tx, binding.thread, binding.run, attempt)
        .map_err(|_| conflict())?;
    let available: bool = tx
        .query_row(
            "SELECT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_threads app
              JOIN orchestration_v2_projection_runs run ON run.thread_id=app.thread_id
              JOIN orchestration_v2_projection_run_attempts attempt ON attempt.run_id=run.run_id
              JOIN orchestration_v2_projection_nodes root ON root.run_id=run.run_id
              JOIN orchestration_v2_projection_provider_threads native ON native.provider_thread_id=?6
              JOIN orchestration_v2_projection_provider_sessions session ON session.provider_session_id=?8
              JOIN orchestration_v2_projection_provider_turns turn ON turn.provider_turn_id=?7
              JOIN orchestration_command_receipts receipt ON receipt.command_id=?9
              JOIN orchestration_events event ON event.sequence=receipt.result_sequence
              JOIN orchestration_v2_projection_turn_items item
                ON item.thread_id=app.thread_id AND item.run_id=run.run_id
               AND item.type='run_interrupt_request' AND item.provider_turn_id=turn.provider_turn_id
             WHERE app.thread_id=?1 AND app.archived_at IS NULL AND app.deleted_at IS NULL
               AND app.active_provider_thread_id=?6 AND app.provider_instance_id=?5
               AND run.run_id=?2 AND run.status='running' AND run.completed_at IS NULL
               AND run.provider_thread_id=?6 AND run.provider_instance_id=?5 AND run.ordinal=?11
               AND attempt.attempt_id=?4 AND attempt.thread_id=?1 AND attempt.status='running'
               AND attempt.provider_instance_id=?5 AND attempt.root_node_id=?3
               AND attempt.attempt_ordinal=1 AND attempt.provider_thread_id=?6
               AND (attempt.provider_turn_id IS NULL OR attempt.provider_turn_id=?7)
               AND root.node_id=?3 AND root.root_node_id=?3 AND root.parent_node_id IS NULL
               AND root.thread_id=?1 AND root.provider_thread_id=?6 AND root.kind='root_turn'
               AND root.status='running' AND root.completed_at IS NULL
               AND (root.provider_turn_id IS NULL OR root.provider_turn_id=?7)
               AND native.thread_id=?1 AND native.provider_instance_id=?5 AND native.driver='acp'
               AND native.provider_session_id=?8 AND native.status='active'
               AND (native.owner_node_id IS NULL OR native.owner_node_id=?3)
               AND (?12 IS NULL OR (
                   native.owner_node_id IS NULL AND native.first_run_ordinal=1
                   AND native.last_run_ordinal=2 AND event.occurred_at=receipt.accepted_at
                   AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_events
                            WHERE command_id=?9 LIMIT 2))=1
               ))
               AND session.thread_id=?1 AND session.provider_instance_id=?5
               AND session.driver='acp' AND session.status='ready'
               AND turn.thread_id=?1 AND turn.provider_thread_id=?6 AND turn.node_id=?3
               AND turn.run_attempt_id=?4 AND turn.status='running' AND turn.completed_at IS NULL
               AND turn.ordinal=?11
               AND receipt.aggregate_kind='thread' AND receipt.aggregate_id=?1
               AND receipt.command_type=?13 AND receipt.status='accepted'
               AND receipt.error IS NULL AND receipt.result_sequence>0
               AND event.command_id=?9 AND event.aggregate_kind='thread' AND event.stream_id=?1
               AND event.actor_kind='server' AND event.event_type='turn-item.updated'
               AND event.application_event_version=2
               AND item.node_id=?3 AND item.provider_thread_id=?6 AND item.status='completed'
               AND item.parent_item_id IS NULL
               AND octet_length(item.payload_json)<=?10 AND octet_length(event.payload_json)<=?10
               AND item.payload_json=event.payload_json
               AND CASE WHEN octet_length(event.metadata_json)<=?10
                             AND json_valid(event.metadata_json) THEN
                     json_extract(event.metadata_json,'$.runId')=?2
                     AND json_extract(event.metadata_json,'$.nodeId')=?3
                     AND json_extract(event.metadata_json,'$.providerInstanceId')=?5
                     AND json_type(event.metadata_json,'$.driver') IS NULL
                     AND json_type(event.metadata_json,'$.rawEventId') IS NULL
                   ELSE 0 END
               AND CASE WHEN octet_length(app.payload_json)<=?10
                             AND json_valid(app.payload_json) THEN
                     json_extract(app.payload_json,'$.id')=?1
                     AND json_extract(app.payload_json,'$.activeProviderThreadId')=?6
                     AND json_extract(app.payload_json,'$.providerInstanceId')=?5
                     AND json_type(app.payload_json,'$.archivedAt')='null'
                     AND json_type(app.payload_json,'$.deletedAt')='null'
                   ELSE 0 END
               AND CASE WHEN octet_length(run.payload_json)<=?10
                             AND json_valid(run.payload_json) THEN
                     json_extract(run.payload_json,'$.providerThreadId')=?6
                     AND json_extract(run.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(run.payload_json,'$.rootNodeId')=?3
                     AND (?11=1 OR json_extract(run.payload_json,'$.ordinal')=?11)
                     AND json_type(run.payload_json,'$.completedAt')='null'
                   ELSE 0 END
               AND CASE WHEN octet_length(attempt.payload_json)<=?10
                             AND json_valid(attempt.payload_json) THEN
                     json_extract(attempt.payload_json,'$.id')=?4
                     AND json_extract(attempt.payload_json,'$.runId')=?2
                     AND json_extract(attempt.payload_json,'$.rootNodeId')=?3
                     AND json_extract(attempt.payload_json,'$.providerThreadId')=?6
                     AND json_extract(attempt.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(attempt.payload_json,'$.status')='running'
                     AND (?12 IS NULL OR json_extract(attempt.payload_json,'$.nativeThreadId')=?12)
                     AND ((attempt.provider_turn_id IS NULL
                           AND json_type(attempt.payload_json,'$.providerTurnId')='null')
                          OR json_extract(attempt.payload_json,'$.providerTurnId')=attempt.provider_turn_id)
                   ELSE 0 END
               AND CASE WHEN octet_length(root.payload_json)<=?10
                             AND json_valid(root.payload_json) THEN
                     json_extract(root.payload_json,'$.id')=?3
                     AND json_extract(root.payload_json,'$.threadId')=?1
                     AND json_extract(root.payload_json,'$.runId')=?2
                     AND json_extract(root.payload_json,'$.providerThreadId')=?6
                     AND json_extract(root.payload_json,'$.status')='running'
                     AND json_type(root.payload_json,'$.completedAt')='null'
                     AND ((root.provider_turn_id IS NULL
                           AND json_type(root.payload_json,'$.providerTurnId')='null')
                          OR json_extract(root.payload_json,'$.providerTurnId')=root.provider_turn_id)
                   ELSE 0 END
               AND CASE WHEN json_valid(item.payload_json) THEN
                     json_extract(item.payload_json,'$.id')=item.turn_item_id
                     AND json_extract(item.payload_json,'$.threadId')=?1
                     AND json_extract(item.payload_json,'$.runId')=?2
                     AND json_extract(item.payload_json,'$.nodeId')=?3
                     AND json_extract(item.payload_json,'$.providerThreadId')=?6
                     AND json_extract(item.payload_json,'$.providerTurnId')=?7
                     AND json_extract(item.payload_json,'$.type')='run_interrupt_request'
                     AND json_extract(item.payload_json,'$.status')='completed'
                   ELSE 0 END
               AND CASE WHEN octet_length(native.payload_json)<=?10
                             AND json_valid(native.payload_json) THEN
                     json_extract(native.payload_json,'$.id')=?6
                     AND json_extract(native.payload_json,'$.appThreadId')=?1
                     AND json_extract(native.payload_json,'$.providerSessionId')=?8
                     AND json_extract(native.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(native.payload_json,'$.driver')='acp'
                     AND json_extract(native.payload_json,'$.status')='active'
                     AND (?12 IS NULL OR (
                         json_type(native.payload_json,'$.ownerNodeId')='null'
                         AND json_extract(native.payload_json,'$.firstRunOrdinal')=1
                         AND json_extract(native.payload_json,'$.lastRunOrdinal')=2
                         AND json_type(native.payload_json,'$.nativeThreadRef')='object'
                         AND (SELECT COUNT(*) FROM json_each(native.payload_json)
                              WHERE key='nativeThreadRef')=1
                         AND json_extract(native.payload_json,'$.nativeThreadRef.driver')='acp'
                         AND json_extract(native.payload_json,'$.nativeThreadRef.nativeId')=?12
                         AND json_extract(native.payload_json,'$.nativeThreadRef.strength')='strong'
                         AND (SELECT COUNT(*) FROM json_each(native.payload_json,'$.nativeThreadRef'))=3
                     ))
                   ELSE 0 END
               AND CASE WHEN octet_length(turn.payload_json)<=?10
                             AND json_valid(turn.payload_json) THEN
                     json_extract(turn.payload_json,'$.id')=?7
                     AND json_extract(turn.payload_json,'$.providerThreadId')=?6
                     AND json_extract(turn.payload_json,'$.nodeId')=?3
                     AND json_extract(turn.payload_json,'$.runAttemptId')=?4
                     AND json_extract(turn.payload_json,'$.status')='running'
                     AND (?11=1 OR json_extract(turn.payload_json,'$.ordinal')=?11)
                     AND json_type(turn.payload_json,'$.completedAt')='null'
                     AND (?12 IS NULL OR (
                         json_type(turn.payload_json,'$.nativeTurnRef')='null'
                         AND (SELECT COUNT(*) FROM json_each(turn.payload_json)
                              WHERE key='nativeTurnRef')=1
                         AND (SELECT COUNT(*) FROM json_each(turn.payload_json)
                              WHERE key='nativeThreadRef')=1
                         AND json_type(turn.payload_json,'$.nativeThreadRef')='object'
                         AND json_extract(turn.payload_json,'$.nativeThreadRef.driver')='acp'
                         AND json_extract(turn.payload_json,'$.nativeThreadRef.nativeId')=?12
                         AND json_extract(turn.payload_json,'$.nativeThreadRef.strength')='strong'
                         AND (SELECT COUNT(*) FROM json_each(turn.payload_json,'$.nativeThreadRef'))=3
                     ))
                   ELSE 0 END
               AND CASE WHEN octet_length(session.payload_json)<=?10
                             AND json_valid(session.payload_json) THEN
                     json_extract(session.payload_json,'$.id')=?8
                     AND json_extract(session.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(session.payload_json,'$.driver')='acp'
                     AND json_extract(session.payload_json,'$.status')='ready'
                   ELSE 0 END
             )",
            params![
                binding.thread.as_str(),
                binding.run.as_str(),
                binding.node.as_str(),
                attempt.as_str(),
                binding.instance.as_str(),
                native_thread,
                native_turn,
                session.as_str(),
                command_id,
                MAX_RECORD_BYTES,
                ordinal,
                wire_native_thread,
                scope.command_type(),
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if !available {
        return Err(conflict());
    }
    Ok(())
}

fn entity(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && s.trim() == s && !s.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("active interrupt claim delivery fence conflict".into())
}

#[cfg(test)]
mod bound_second_start_tests {
    use super::*;

    #[test]
    fn original_first_stop_requires_its_exact_receipt_and_single_delivery_generation() {
        let allowed = CommandId::new("explicit-original-stop");
        let original = FirstInterruptReceipt::OriginalThreadStop(&allowed);
        let ordinary = FirstInterruptReceipt::RunInterrupt;
        assert_eq!(InterruptScope::First(original).ordinal(), 1);
        assert_eq!(
            InterruptScope::First(original).command_type(),
            "thread.stop"
        );
        assert_eq!(
            InterruptScope::First(ordinary).command_type(),
            "run.interrupt"
        );
        assert_eq!(InterruptScope::WireSecond.command_type(), "run.interrupt");
        assert_eq!(
            InterruptScope::GeneratedSecond.command_type(),
            "run.interrupt"
        );
        assert!(original.matches("explicit-original-stop", 1));
        assert!(!original.matches("explicit-original-stop", 2));
        assert!(!original.matches("foreign-original-stop", 1));
    }

    use crate::services::orch_engine::ids::{
        NodeId, ProviderInstanceId, ProviderThreadId, RunId, ThreadId,
    };

    #[test]
    fn second_interrupt_transaction_requires_the_origin_store() {
        let originating = Store::open_memory().unwrap();
        let unrelated = Store::open_memory().unwrap();
        let tx = originating.connection().unchecked_transaction().unwrap();
        assert!(require_interrupt_store_transaction(&originating, &tx).is_ok());
        assert!(require_interrupt_store_transaction(&unrelated, &tx).is_err());
    }

    #[test]
    fn bound_second_stop_claim_requires_its_server_id_turn_worker_and_first_generation() {
        let stop = CommandId::new("trusted-second-stop");
        let turn = ProviderTurnId::new("acp-text-turn:opaque-attempt:2");
        let exact = EffectId::new(format!("effect:{stop}:provider-turn.interrupt:{turn}"));
        let crossed = EffectId::new(
            "effect:trusted-second-stop:provider-turn.interrupt:acp-text-turn:opaque-attempt:1",
        );
        for (effect, worker, generation, expected) in [
            (&exact, BOUND_SECOND_STOP_WORKER, 1, true),
            (&crossed, BOUND_SECOND_STOP_WORKER, 1, false),
            (&exact, "bound-local-stop", 1, false),
            (&exact, BOUND_SECOND_STOP_WORKER, 0, false),
            (&exact, BOUND_SECOND_STOP_WORKER, 2, false),
        ] {
            let claim = InterruptDeliveryClaim {
                effect,
                worker_id: worker,
                claim_attempt_count: generation,
            };
            assert_eq!(
                exact_bound_second_interrupt_claim(&claim, &stop, &turn),
                expected
            );
        }
    }

    #[test]
    fn exact_second_start_ack_refuses_pending_reclaimed_crossed_or_duplicate_rows() {
        let thread = ThreadId::new("private-thread");
        let run = RunId::new("opaque-run-two");
        let node = NodeId::new("opaque-root-two");
        let instance = ProviderInstanceId::new("private-instance");
        let native = ProviderThreadId::new("bound-provider-thread");
        let turn = ProviderTurnId::new("acp-text-turn:opaque-attempt:2");
        let binding = TextBinding {
            thread: &thread,
            run: &run,
            node: &node,
            driver: "acp",
            instance: &instance,
            provider_thread: Some(&native),
            provider_turn: Some(&turn),
        };
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_effect_outbox (
                effect_id TEXT PRIMARY KEY, command_id TEXT, thread_id TEXT,
                effect_type TEXT, status TEXT, attempt_count INTEGER, lease_owner TEXT,
                lease_expires_at TEXT, updated_at TEXT, completed_at TEXT,
                last_error TEXT, payload_json TEXT
            )",
        )
        .unwrap();
        let send = "exact-private-second-send";
        let effect = format!("effect:{send}:provider-turn.start:{run}");
        for (status, generation, payload_run, row_thread, duplicate, expected) in [
            ("succeeded", 1, run.as_str(), thread.as_str(), false, true),
            ("pending", 1, run.as_str(), thread.as_str(), false, false),
            ("succeeded", 2, run.as_str(), thread.as_str(), false, false),
            (
                "succeeded",
                1,
                "a-different-run",
                thread.as_str(),
                false,
                false,
            ),
            ("succeeded", 1, run.as_str(), "another-thread", false, false),
            ("succeeded", 1, run.as_str(), thread.as_str(), true, false),
        ] {
            let tx = conn.transaction().unwrap();
            let payload = json!({"type":"provider-turn.start","runId":payload_run}).to_string();
            tx.execute(
                "INSERT INTO orchestration_v2_effect_outbox VALUES
                   (?1,?2,?3,'provider-turn.start',?4,?5,NULL,NULL,'ack','ack',NULL,?6)",
                params![effect, send, row_thread, status, generation, payload],
            )
            .unwrap();
            if duplicate {
                tx.execute(
                    "INSERT INTO orchestration_v2_effect_outbox VALUES
                       ('unexpected-second-start',?1,?2,'provider-turn.start',
                        'succeeded',1,NULL,NULL,'ack','ack',NULL,?3)",
                    params![send, row_thread, payload],
                )
                .unwrap();
            }
            assert_eq!(
                require_succeeded_second_start(&tx, &binding, send, true).is_ok(),
                expected
            );
            assert!(
                require_succeeded_second_start(&tx, &binding, "unissued-command", true).is_err()
            );
            tx.rollback().unwrap();
        }
    }
}
