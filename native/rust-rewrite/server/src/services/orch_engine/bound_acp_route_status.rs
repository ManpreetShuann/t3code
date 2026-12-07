//! Read-only status for one bound first Send. This is not authorization
//! to address the actor, claim work, or repeat an unconfirmed prompt.

use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use super::{
    bound_acp_start::BoundAcpStart,
    bound_acp_stop::BoundAcpStopRoute,
    command::ServerCommand,
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendOutcome, FirstSendRequest, read_scoped_first_send_outcome},
    ids::CommandId,
    run_fence_sqlite::require_current_running_attempt,
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

const MAX_RECORD_BYTES: usize = 128 * 1024;
const MAX_PREFIX_BYTES: usize = 512;

/// Borrowed status evidence from the exact current actor. Do not construct
/// this from a request or infer it from a SQLite Running row.
pub struct OwnedBoundAcpRouteStatus<'a> {
    pub route: BoundAcpStopRoute<'a>,
    pub command: &'a CommandId,
    pub stopping: bool,
    /// The scoped view's ephemeral prefix, never an assistant message row.
    pub prefix: Option<&'a str>,
}

#[derive(PartialEq, Eq)]
pub enum BoundAcpRouteStatus {
    Unknown,
    /// The intake is durable but its outcome is unknown. Never resend.
    Unconfirmed,
    Running {
        prefix: Option<String>,
    },
    Stopping,
    Interrupted,
    Completed {
        reply: String,
        completed_at: String,
    },
}

impl std::fmt::Debug for BoundAcpRouteStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unknown => "Unknown",
            Self::Unconfirmed => "Unconfirmed",
            Self::Running { .. } => "Running",
            Self::Stopping => "Stopping",
            Self::Interrupted => "Interrupted",
            Self::Completed { .. } => "Completed",
        })
    }
}

/// Read the original intake and durable result in one SQLite snapshot.
/// A projection can prove terminal status, but only the caller holding
/// the exact live route may also supply Running or Stopping evidence.
pub fn read_bound_acp_route_status(
    store: &Store,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
    live: Option<OwnedBoundAcpRouteStatus<'_>>,
) -> Stored<BoundAcpRouteStatus> {
    let ids = request.target;
    if request.thread != binding.thread()
        || command.thread_id() != binding.thread()
        || ids.instance != binding.instance()
        || ids.provider_thread != binding.provider_thread()
        || request.provider_template != binding.idle()
    {
        return Err(conflict());
    }
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    let durable = read_scoped_first_send_outcome(store, binding.project(), command, request)?;
    let status = match (durable, live) {
        (None, None) => BoundAcpRouteStatus::Unknown,
        (None, Some(_)) => return Err(conflict()),
        (Some(FirstSendOutcome::Interrupted), _) => BoundAcpRouteStatus::Interrupted,
        (
            Some(FirstSendOutcome::Completed {
                reply,
                completed_at,
            }),
            _,
        ) => BoundAcpRouteStatus::Completed {
            reply,
            completed_at,
        },
        (Some(FirstSendOutcome::Pending), None) => BoundAcpRouteStatus::Unconfirmed,
        (Some(FirstSendOutcome::Pending), Some(live)) => {
            if !matches_owned(binding, command.command_id(), ids, &live) {
                return Err(conflict());
            }
            require_running_projection(&tx, binding, &live.route)?;
            if live.stopping || has_committed_stop(&tx, &live.route)? {
                BoundAcpRouteStatus::Stopping
            } else {
                BoundAcpRouteStatus::Running {
                    prefix: live
                        .prefix
                        .filter(|text| valid_prefix(text))
                        .map(str::to_owned),
                }
            }
        }
    };
    tx.commit().map_err(|_| conflict())?;
    Ok(status)
}

fn matches_owned(
    binding: &BoundAcpStart,
    command: &CommandId,
    ids: FirstSendIds<'_>,
    live: &OwnedBoundAcpRouteStatus<'_>,
) -> bool {
    let route = &live.route;
    live.command == command
        && route.thread == binding.thread()
        && route.run == ids.run
        && route.attempt == ids.attempt
        && route.root == ids.root
        && route.instance == binding.instance()
        && route.session == binding.session()
        && route.provider_thread == binding.provider_thread()
        && route.native_session == binding.native_session()
        && route.provider_turn.as_str() == format!("acp-text-turn:{}:1", ids.attempt)
}

fn require_running_projection(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    route: &BoundAcpStopRoute<'_>,
) -> Stored<()> {
    require_current_running_attempt(tx, route.thread, route.run, route.attempt)?;
    let (turn, ready, started): (String, String, String) = tx
        .query_row(
            "SELECT turn.payload_json, ready.payload_json, turn.started_at
             FROM orchestration_v2_projection_provider_turns AS turn
             JOIN orchestration_v2_projection_provider_threads AS thread
               ON thread.provider_thread_id=turn.provider_thread_id
               AND thread.thread_id=turn.thread_id
             JOIN orchestration_v2_projection_provider_sessions AS ready
               ON ready.provider_session_id=thread.provider_session_id
               AND ready.thread_id=thread.thread_id
             WHERE turn.provider_turn_id=?1 AND turn.thread_id=?2
               AND turn.provider_thread_id=?3 AND turn.node_id=?4 AND turn.run_attempt_id=?5
               AND turn.ordinal=1 AND turn.status='running' AND turn.started_at IS NOT NULL
               AND turn.completed_at IS NULL AND thread.status='active'
               AND thread.provider_instance_id=?6 AND thread.driver='acp'
               AND ready.provider_session_id=?7 AND ready.provider_instance_id=?6
               AND ready.status='ready' AND ready.driver='acp'
               AND typeof(turn.payload_json)='text' AND octet_length(turn.payload_json)<=?8
               AND typeof(ready.payload_json)='text' AND octet_length(ready.payload_json)<=?8",
            params![
                route.provider_turn.as_str(),
                route.thread.as_str(),
                route.provider_thread.as_str(),
                route.root.as_str(),
                route.attempt.as_str(),
                route.instance.as_str(),
                route.session.as_str(),
                MAX_RECORD_BYTES
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(|_| conflict())?;
    let turn: Value = serde_json::from_str(&turn).map_err(|_| conflict())?;
    let ready: Value = serde_json::from_str(&ready).map_err(|_| conflict())?;
    if &ready != binding.ready()
        || turn["id"] != route.provider_turn.as_str()
        || turn["providerThreadId"] != route.provider_thread.as_str()
        || turn["runAttemptId"] != route.attempt.as_str()
        || turn["nodeId"] != route.root.as_str()
        || turn["ordinal"] != 1
        || turn["status"] != "running"
        || turn["startedAt"] != started
        || turn.get("completedAt") != Some(&Value::Null)
        || turn.get("nativeTurnRef") != Some(&Value::Null)
        || turn["nativeThreadRef"]
            != json!({"driver":"acp","nativeId":route.native_session,"strength":"strong"})
    {
        return Err(conflict());
    }
    Ok(())
}

fn has_committed_stop(tx: &Transaction<'_>, route: &BoundAcpStopRoute<'_>) -> Stored<bool> {
    // A stale live observation must not restore a preview after the Stop
    // request has already been committed in this same read snapshot.
    tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND run_id=?2 AND provider_turn_id=?3
               AND type='run_interrupt_request'
         )",
        params![
            route.thread.as_str(),
            route.run.as_str(),
            route.provider_turn.as_str(),
        ],
        |row| row.get(0),
    )
    .map_err(|_| conflict())
}

fn valid_prefix(text: &str) -> bool {
    text.len() <= MAX_PREFIX_BYTES
        && (text.len() >= 48 || text.contains('\n'))
        && !text.trim().is_empty()
        && text.chars().all(|ch| {
            (!ch.is_control() || matches!(ch, '\n' | '\t'))
                && !matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
                )
        })
}

fn conflict() -> StoreError {
    StoreError("bound ACP route status scope conflict".into())
}
