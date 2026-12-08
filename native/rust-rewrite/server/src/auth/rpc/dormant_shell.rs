//! Explicit event-backed shell fixture. Only one disposable original store,
//! one generated project, inert thread.create and a bounded original shell stream.

use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{
        Query, State,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, HeaderName, Method, StatusCode, Uri, header},
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    sync::Semaphore,
    time::{MissedTickBehavior, interval},
};
use uuid::{Uuid, Variant, Version};

use super::{chunk, failure, incompatible, success};
use crate::{
    auth::{BrowserAuth, Session, authenticated_session, denied, no_store, unique_header},
    services::{
        orch_engine::{
            command::ServerCommand,
            dormant_shell_owner::DormantShellOwner,
            dormant_shell_snapshot::{
                DormantShellStream, read_dormant_event_thread_projection,
                read_dormant_event_thread_snapshot, read_dormant_shell, read_dormant_shell_deltas,
                read_dormant_shell_stream,
            },
            ids::ThreadId,
        },
        orchestration::db::Stored,
    },
};

const MAX_BYTES: usize = 4096;
const MAX_SHELL_BYTES: usize = 128 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(125);
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;
const THREAD_CREATE: &str = "thread.create";
const THREAD_RENAME: &str = "thread.metadata.update";

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::auth) enum Access {
    ReadOnly,
    Operate,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Upgrade {
    orchestration_protocol: String,
    ws_ticket: String,
}

pub(super) fn allowed_upgrade_query(uri: &Uri) -> bool {
    let Ok(Query(query)) = Query::<Upgrade>::try_from_uri(uri) else {
        return false;
    };
    query.orchestration_protocol == "2"
        && query.ws_ticket.len() == 64
        && query
            .ws_ticket
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) struct Lane {
    owner: Arc<DormantShellOwner>,
    slots: Arc<Semaphore>,
    access: Access,
}

const SYNTHETIC_DELTA_TITLE: &str = "Synthetic event-shell thread";

/// Process-local, one-use authority for one fixed synthetic original commit.
/// No clone, serialization, input IDs, or bootstrap/session credentials.
#[doc(hidden)]
pub struct EventShellDeltaFixture {
    owner: Arc<DormantShellOwner>,
    thread: String,
    command: String,
}

impl EventShellDeltaFixture {
    pub fn thread_id(&self) -> &str {
        &self.thread
    }

    pub fn title(&self) -> &'static str {
        SYNTHETIC_DELTA_TITLE
    }

    /// Uses the original writer's transactional projection and receipt path
    /// with a server-generated synthetic user/web-shaped fixture operation.
    /// No request, desktop identity, or external account is involved.
    pub fn commit(self) -> io::Result<u64> {
        let refused = || io::Error::other("The disposable event delta could not be committed.");
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.create",
            "commandId":self.command,
            "threadId":self.thread,
            "projectId":self.owner.project_id(),
            "title":SYNTHETIC_DELTA_TITLE,
            "createdBy":"user",
            "creationSource":"web",
            "modelSelection":{"instanceId":self.owner.provider_instance(),"model":self.owner.model()},
            "runtimeMode":"approval-required",
            "interactionMode":"default",
            "branch":null,
            "worktreePath":null,
        }))
        .map_err(|_| refused())?;
        self.owner
            .dispatch_thread_create(&command)
            .map_err(|_| refused())
    }
}

impl Lane {
    pub(in crate::auth) fn new(access: Access) -> Stored<Self> {
        Ok(Self {
            owner: Arc::new(DormantShellOwner::new()?),
            slots: Arc::new(Semaphore::new(4)),
            access,
        })
    }

    pub(in crate::auth) fn new_delta_test() -> Stored<(Self, EventShellDeltaFixture)> {
        let lane = Self::new(Access::ReadOnly)?;
        let thread = Uuid::new_v4().to_string();
        let command = Uuid::new_v4().to_string();
        let fixture = EventShellDeltaFixture {
            owner: lane.owner.clone(),
            thread,
            command,
        };
        Ok((lane, fixture))
    }

    pub(in crate::auth) fn can_operate(&self) -> bool {
        self.access == Access::Operate
    }

    pub(in crate::auth) fn allowed_session(&self, session: &Session) -> bool {
        let expected: &[&str] = match self.access {
            Access::ReadOnly => &["orchestration:read"],
            Access::Operate => &["orchestration:read", "orchestration:operate"],
        };
        let response = session.response();
        response.scopes == expected && response.permissions == expected
    }

    pub(in crate::auth) fn project_id(&self) -> &str {
        self.owner.project_id().as_str()
    }

    async fn dispatch(
        &self,
        id: Value,
        command: ServerCommand,
        expiry: Instant,
        session_can_operate: bool,
    ) -> Value {
        if !self.can_operate() || !session_can_operate {
            return failure(
                &id,
                json!({
                    "_tag":"EnvironmentAuthorizationError",
                    "requiredScope":"orchestration:operate",
                    "requiredPermission":"orchestration:operate",
                    "message":match command.type_tag() {
                        THREAD_RENAME => "This event-shell session cannot rename threads.",
                        _ => "This event-shell session cannot create threads.",
                    },
                }),
            );
        }
        if !matches_write_scope(&self.owner, &command) || Instant::now() >= expiry {
            return command_error(&id, &command);
        }
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return command_error(&id, &command);
        };
        let owner = self.owner.clone();
        let error = command_error(&id, &command);
        let result = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if Instant::now() >= expiry {
                return None;
            }
            match command.type_tag() {
                THREAD_CREATE => owner.dispatch_thread_create(&command).ok(),
                THREAD_RENAME => owner.dispatch_thread_title_update(&command).ok(),
                _ => None,
            }
        })
        .await;
        match result {
            Ok(Some(sequence))
                if (1..=MAX_SAFE_SEQUENCE).contains(&sequence) && Instant::now() < expiry =>
            {
                success(&id, json!({"sequence":sequence}))
            }
            _ => error,
        }
    }

    // Upgrade is already scoped to this exact read-capable ticket. This
    // independent unary never asks for the lane's optional operate scope.
    async fn projection(&self, id: Value, thread: ThreadId, expiry: Instant) -> Value {
        if Instant::now() >= expiry {
            return projection_error(&id, &thread);
        }
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return projection_error(&id, &thread);
        };
        let error = projection_error(&id, &thread);
        let owner = self.owner.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if Instant::now() >= expiry {
                return None;
            }
            read_dormant_event_thread_projection(&owner, thread.as_str())
                .ok()
                .flatten()
        })
        .await;
        match result {
            Ok(Some(projection)) if Instant::now() < expiry => {
                let reply = success(&id, projection);
                if serde_json::to_vec(&reply).is_ok_and(|bytes| bytes.len() <= MAX_SHELL_BYTES) {
                    reply
                } else {
                    error
                }
            }
            _ => error,
        }
    }

    // This fixture offers an explicit open/reopen snapshot, not the
    // production thread replay or live cursor tail. Fail resume rather
    // than resetting the client cursor or inventing persisted events.
    async fn thread_snapshot(
        &self,
        id: &Value,
        input: ThreadSubscribe,
        expiry: Instant,
    ) -> Result<Value, Value> {
        let failure = || projection_error(id, &ThreadId::new(input.thread_id.clone()));
        if input.after_sequence.is_some() || Instant::now() >= expiry {
            return Err(failure());
        }
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return Err(failure());
        };
        let owner = self.owner.clone();
        let thread_id = input.thread_id.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if Instant::now() >= expiry {
                return None;
            }
            read_dormant_event_thread_snapshot(&owner, &thread_id)
                .ok()
                .flatten()
        })
        .await;
        let Ok(Some((sequence, projection))) = result else {
            return Err(failure());
        };
        if !(1..=MAX_SAFE_SEQUENCE).contains(&sequence) || Instant::now() >= expiry {
            return Err(failure());
        }
        let mut item =
            json!({"kind":"snapshot", "snapshotSequence":sequence, "projection":projection});
        if input.accept_bounded_snapshot == Some(true) {
            // Verified dormant projections have no turns at all. Even
            // compact/deferred preferences cannot hide records here.
            item["historyCursor"] = Value::Null;
            item["hasMoreHistory"] = json!(false);
            item["latestLocalTurnOrdinal"] = Value::Null;
        }
        let mut items = vec![item];
        if input.request_completion_marker == Some(true) {
            items.push(json!({"kind":"synchronized"}));
        }
        bounded_chunk(id, items).ok().flatten().ok_or_else(failure)
    }

    async fn initial(&self, input: Subscribe, expiry: Instant) -> Result<DormantShellStream, ()> {
        let slot = self.slots.clone().try_acquire_owned().map_err(|_| ())?;
        let owner = self.owner.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if Instant::now() >= expiry {
                return Err(());
            }
            read_dormant_shell_stream(
                &owner,
                input.after_sequence,
                input.http_snapshot_fallback == Some(true),
                input.request_completion_marker == Some(true),
            )
            .map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }

    // Busy polling skips one tick without advancing the cursor. A genuine
    // read/proof failure ends the subscription and does not invent a delta.
    async fn poll(&self, cursor: u64, expiry: Instant) -> Result<Option<DormantShellStream>, ()> {
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            return Ok(None);
        };
        let owner = self.owner.clone();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            if Instant::now() >= expiry {
                return Err(());
            }
            read_dormant_shell_deltas(&owner, cursor)
                .map(Some)
                .map_err(|_| ())
        })
        .await
        .map_err(|_| ())?
    }

    pub(super) async fn serve(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        session_can_operate: bool,
    ) -> Option<&'static str> {
        let mut stream: Option<Subscription> = None;
        let mut thread_snapshot_id: Option<Value> = None;
        let mut tick = interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            let can_poll = stream.as_ref().is_some_and(|active| !active.awaiting_ack);
            let frame = tokio::select! {
                message = socket.recv() => message,
                _ = tick.tick(), if can_poll => {
                    let active = stream.as_mut().expect("live shell subscription");
                    let update = self.poll(active.cursor, expiry).await;
                    if Instant::now() >= expiry {
                        return Some("Session expired");
                    }
                    let reply = match update.and_then(|batch| {
                        batch.map_or(Ok(None), |batch| active.apply_live(batch))
                    }) {
                        Ok(frame) => frame,
                        Err(()) => {
                            let failed = stream.take().expect("live shell subscription");
                            Some(shell_failure(&failed.id))
                        }
                    };
                    if let Some(reply) = reply {
                        socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                    }
                    continue;
                }
            };
            let Some(Ok(message)) = frame else {
                return None;
            };
            let frame = match message {
                Message::Text(raw) => match decode_message(raw.as_str()) {
                    Ok(WireMessage::Create(id, command) | WireMessage::Rename(id, command)) => {
                        if stream.as_ref().is_some_and(|active| active.id == id)
                            || thread_snapshot_id.as_ref() == Some(&id)
                        {
                            return Some("RPC request ID is already active");
                        }
                        Some(
                            self.dispatch(id, command, expiry, session_can_operate)
                                .await,
                        )
                    }
                    Ok(WireMessage::Projection(id, thread)) => {
                        if stream.as_ref().is_some_and(|active| active.id == id)
                            || thread_snapshot_id.as_ref() == Some(&id)
                        {
                            return Some("RPC request ID is already active");
                        }
                        Some(self.projection(id, thread, expiry).await)
                    }
                    Ok(WireMessage::Subscribe(id, input)) => {
                        if stream.as_ref().is_some_and(|active| active.id == id)
                            || thread_snapshot_id.as_ref() == Some(&id)
                        {
                            return Some("RPC request ID is already active");
                        }
                        if stream.is_some() {
                            Some(shell_failure(&id))
                        } else {
                            let initial = self.initial(input, expiry).await;
                            if Instant::now() >= expiry {
                                return Some("Session expired");
                            }
                            match initial.and_then(|batch| Subscription::start(id.clone(), batch)) {
                                Ok((active, reply)) => {
                                    stream = Some(active);
                                    reply
                                }
                                Err(()) => Some(shell_failure(&id)),
                            }
                        }
                    }
                    Ok(WireMessage::SubscribeThread(id, input)) => {
                        if stream.as_ref().is_some_and(|active| active.id == id)
                            || thread_snapshot_id.as_ref() == Some(&id)
                        {
                            return Some("RPC request ID is already active");
                        }
                        if thread_snapshot_id.is_some() {
                            Some(projection_error(&id, &ThreadId::new(input.thread_id)))
                        } else {
                            match self.thread_snapshot(&id, input, expiry).await {
                                Ok(frame) => {
                                    thread_snapshot_id = Some(id);
                                    Some(frame)
                                }
                                Err(error) => Some(error),
                            }
                        }
                    }
                    Ok(WireMessage::Ack(id)) if thread_snapshot_id.as_ref() == Some(&id) => {
                        thread_snapshot_id = None;
                        Some(success(&id, Value::Null))
                    }
                    Ok(WireMessage::Ack(id)) => accept_ack(&mut stream, &id),
                    Ok(WireMessage::Interrupt(id)) if thread_snapshot_id.as_ref() == Some(&id) => {
                        thread_snapshot_id = None;
                        Some(interrupted(&id))
                    }
                    Ok(WireMessage::Interrupt(id)) => interrupt(&mut stream, &id),
                    Err(()) => return Some("Unsupported or malformed RPC frame"),
                },
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => return None,
                Message::Binary(_) => return Some("Expected a JSON RPC text frame"),
            };
            if Instant::now() >= expiry {
                return Some("Session expired");
            }
            if let Some(reply) = frame {
                socket
                    .send(Message::Text(reply.to_string().into()))
                    .await
                    .ok()?;
            }
        }
    }
}

struct Subscription {
    id: Value,
    cursor: u64,
    awaiting_ack: bool,
    finish_after_ack: bool,
}

impl Subscription {
    fn start(id: Value, batch: DormantShellStream) -> Result<(Self, Option<Value>), ()> {
        if batch.head > MAX_SAFE_SEQUENCE
            || (batch.finish_after_ack
                && !matches!(batch.items.as_slice(), [item] if item == &json!({"kind":"snapshot-required"})))
        {
            return Err(());
        }
        let reply = bounded_chunk(&id, batch.items)?;
        let awaiting_ack = reply.is_some();
        Ok((
            Self {
                id,
                cursor: batch.head,
                awaiting_ack,
                finish_after_ack: batch.finish_after_ack,
            },
            reply,
        ))
    }

    fn apply_live(&mut self, batch: DormantShellStream) -> Result<Option<Value>, ()> {
        if self.awaiting_ack
            || self.finish_after_ack
            || batch.finish_after_ack
            || batch.head > MAX_SAFE_SEQUENCE
            || batch.head < self.cursor
            || (batch.items.is_empty() != (batch.head == self.cursor))
        {
            return Err(());
        }
        let mut seen = self.cursor;
        for value in &batch.items {
            let sequence = value["sequence"].as_u64().ok_or(())?;
            if seen.checked_add(1) != Some(sequence) {
                return Err(());
            }
            seen = sequence;
        }
        if seen != batch.head {
            return Err(());
        }
        let frame = bounded_chunk(&self.id, batch.items)?;
        self.cursor = batch.head;
        self.awaiting_ack = frame.is_some();
        Ok(frame)
    }
}

fn bounded_chunk(id: &Value, items: Vec<Value>) -> Result<Option<Value>, ()> {
    if items.is_empty() {
        return Ok(None);
    }
    let frame = chunk(id, items);
    if serde_json::to_vec(&frame).map_err(|_| ())?.len() > MAX_SHELL_BYTES {
        return Err(());
    }
    Ok(Some(frame))
}

fn accept_ack(stream: &mut Option<Subscription>, id: &Value) -> Option<Value> {
    let active = stream
        .as_mut()
        .filter(|active| &active.id == id && active.awaiting_ack)?;
    if active.finish_after_ack {
        *stream = None;
        return Some(success(id, Value::Null));
    }
    active.awaiting_ack = false;
    None
}

fn interrupt(stream: &mut Option<Subscription>, id: &Value) -> Option<Value> {
    if stream.as_ref().is_none_or(|active| &active.id != id) {
        return None;
    }
    *stream = None;
    Some(interrupted(id))
}

fn interrupted(id: &Value) -> Value {
    json!({
        "_tag":"Exit", "requestId":id,
        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]},
    })
}

fn projection_error(id: &Value, thread: &ThreadId) -> Value {
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":thread.as_str(),
            "message":"The requested disposable thread projection is unavailable.",
        }),
    )
}

fn shell_failure(id: &Value) -> Value {
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2GetShellSnapshotError",
            "message":"The disposable event-backed shell stream is unavailable.",
        }),
    )
}

pub(crate) async fn http_shell(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    if !auth.local_request(&headers)
        || unique_header(&headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Some(lane) = auth
        .project_rpc_event_shell
        .as_deref()
        .and_then(super::super::EventShellLane::dormant)
    else {
        return no_store(StatusCode::NOT_FOUND);
    };
    let session = || {
        let state = auth.shared.state.lock().ok()?;
        authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
            .filter(|session| lane.allowed_session(session))
            .map(|session| (session.id, session.deadline))
    };
    let Some((before, expiry)) = session() else {
        return denied();
    };
    if unique_header(
        &headers,
        HeaderName::from_static("x-t3-orchestration-protocol"),
    ) != Some(Some("2"))
    {
        return incompatible();
    }
    if uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let Ok(slot) = lane.slots.clone().try_acquire_owned() else {
        return unavailable();
    };
    let owner = lane.owner.clone();
    let response = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if Instant::now() >= expiry {
            return None;
        }
        let snapshot = read_dormant_shell(&owner).ok()?;
        let bytes = serde_json::to_vec(&snapshot).ok()?;
        (bytes.len() <= MAX_SHELL_BYTES).then_some(bytes)
    })
    .await;
    if !session().is_some_and(|(current, _)| before == current) || Instant::now() >= expiry {
        return denied();
    }
    match response {
        Ok(Some(bytes)) => no_store(([(header::CONTENT_TYPE, "application/json")], bytes)),
        _ => unavailable(),
    }
}

fn unavailable() -> Response {
    no_store((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "code":"orchestration_snapshot_failed",
            "message":"The disposable event-backed shell is unavailable.",
        })),
    ))
}

enum WireMessage {
    Create(Value, ServerCommand),
    Rename(Value, ServerCommand),
    Projection(Value, ThreadId),
    Subscribe(Value, Subscribe),
    SubscribeThread(Value, ThreadSubscribe),
    Ack(Value),
    Interrupt(Value),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestFrame<T, M> {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    id: Value,
    #[serde(rename = "tag")]
    _method: M,
    payload: T,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

#[derive(Deserialize)]
enum SubscribeMethod {
    #[serde(rename = "orchestration.subscribeShell")]
    Shell,
}

#[derive(Deserialize)]
enum ThreadSubscribeMethod {
    #[serde(rename = "orchestration.subscribeThread")]
    Thread,
}

#[derive(Deserialize)]
enum ProjectionMethod {
    #[serde(rename = "orchestration.getThreadProjection")]
    Projection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Projection {
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Subscribe {
    #[serde(default, deserialize_with = "optional_value")]
    after_sequence: Option<u64>,
    #[serde(default, deserialize_with = "optional_value")]
    http_snapshot_fallback: Option<bool>,
    #[serde(default, deserialize_with = "optional_value")]
    known_project_identities: Option<String>,
    #[serde(default, deserialize_with = "optional_value")]
    request_completion_marker: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ThreadSubscribe {
    thread_id: String,
    #[serde(default, deserialize_with = "optional_value")]
    after_sequence: Option<u64>,
    #[serde(default, deserialize_with = "optional_value")]
    request_completion_marker: Option<bool>,
    #[serde(default, deserialize_with = "optional_value")]
    accept_bounded_snapshot: Option<bool>,
    #[serde(
        default,
        rename = "acceptDeferredWork",
        deserialize_with = "optional_value"
    )]
    _accept_deferred_work: Option<bool>,
    #[serde(
        default,
        rename = "acceptCompactTurnItems",
        deserialize_with = "optional_value"
    )]
    _accept_compact_turn_items: Option<bool>,
    #[serde(
        default,
        rename = "acceptDedupedBodies",
        deserialize_with = "optional_value"
    )]
    _accept_deduped_bodies: Option<bool>,
    #[serde(
        default,
        rename = "acceptCompactIds",
        deserialize_with = "optional_value"
    )]
    _accept_compact_ids: Option<bool>,
}

fn optional_value<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "_tag", deny_unknown_fields)]
enum Control {
    Ack {
        #[serde(rename = "requestId")]
        id: Value,
    },
    Interrupt {
        #[serde(rename = "requestId")]
        id: Value,
        #[serde(default)]
        interruptors: Vec<()>,
    },
}

fn decode_message(raw: &str) -> Result<WireMessage, ()> {
    if raw.len() > MAX_BYTES {
        return Err(());
    }
    let route: Value = serde_json::from_str(raw).map_err(|_| ())?;
    match route["_tag"].as_str() {
        Some("Request") if route["tag"] == "orchestration.subscribeShell" => {
            let frame: RequestFrame<Subscribe, SubscribeMethod> =
                serde_json::from_str(raw).map_err(|_| ())?;
            let input = frame.payload;
            if !valid_id(&frame.id)
                || input
                    .after_sequence
                    .is_some_and(|cursor| cursor > MAX_SAFE_SEQUENCE)
                || input.http_snapshot_fallback == Some(false)
                || input
                    .known_project_identities
                    .as_ref()
                    .is_some_and(|digest| {
                        digest.len() > 256 || digest.chars().any(char::is_control)
                    })
            {
                return Err(());
            }
            // This dormant store has no repository identity enrichment to
            // send or suppress. A digest never substitutes for proof of a cursor.
            Ok(WireMessage::Subscribe(frame.id, input))
        }
        Some("Request") if route["tag"] == "orchestration.subscribeThread" => {
            let frame: RequestFrame<ThreadSubscribe, ThreadSubscribeMethod> =
                serde_json::from_str(raw).map_err(|_| ())?;
            let input = frame.payload;
            if !valid_id(&frame.id)
                || !canonical_uuid(&input.thread_id)
                || input
                    .after_sequence
                    .is_some_and(|cursor| cursor > MAX_SAFE_SEQUENCE)
            {
                return Err(());
            }
            Ok(WireMessage::SubscribeThread(frame.id, input))
        }
        Some("Request") if route["tag"] == "orchestration.getThreadProjection" => {
            let frame: RequestFrame<Projection, ProjectionMethod> =
                serde_json::from_str(raw).map_err(|_| ())?;
            if !valid_id(&frame.id) || !canonical_uuid(&frame.payload.thread_id) {
                return Err(());
            }
            Ok(WireMessage::Projection(
                frame.id,
                ThreadId::new(frame.payload.thread_id),
            ))
        }
        Some("Request") if route["tag"] == "orchestration.dispatchCommand" => {
            match route["payload"]["type"].as_str() {
                Some(THREAD_CREATE) => {
                    let (id, command) = decode(raw)?;
                    Ok(WireMessage::Create(id, command))
                }
                Some(THREAD_RENAME) => {
                    // Route by the loose discriminator only, then decode the
                    // original bytes so duplicate fields never normalize.
                    let (id, command) = decode_rename(raw)?;
                    Ok(WireMessage::Rename(id, command))
                }
                _ => Err(()),
            }
        }
        Some("Ack" | "Interrupt") => match serde_json::from_str::<Control>(raw).map_err(|_| ())? {
            Control::Ack { id } if valid_id(&id) => Ok(WireMessage::Ack(id)),
            Control::Interrupt { id, interruptors } if interruptors.is_empty() && valid_id(&id) => {
                Ok(WireMessage::Interrupt(id))
            }
            _ => Err(()),
        },
        _ => Err(()),
    }
}

#[derive(Deserialize)]
enum RequestKind {
    Request,
}
#[derive(Deserialize)]
enum DispatchMethod {
    #[serde(rename = "orchestration.dispatchCommand")]
    Dispatch,
}
#[derive(Deserialize, Serialize)]
enum CreateKind {
    #[serde(rename = "thread.create")]
    Create,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Actor {
    User,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Web,
    Mobile,
}
#[derive(Deserialize, Serialize)]
enum Runtime {
    #[serde(rename = "approval-required")]
    ApprovalRequired,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Interaction {
    Default,
    Plan,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Model {
    instance_id: String,
    model: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    #[serde(rename = "type")]
    kind: CreateKind,
    command_id: String,
    project_id: String,
    thread_id: String,
    title: String,
    created_by: Actor,
    creation_source: Source,
    model_selection: Model,
    runtime_mode: Runtime,
    interaction_mode: Interaction,
    branch: (),
    worktree_path: (),
    #[serde(
        default,
        deserialize_with = "present_true",
        skip_serializing_if = "Option::is_none"
    )]
    title_renamed: Option<bool>,
}

fn present_true<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<bool>, D::Error> {
    if bool::deserialize(de)? {
        Ok(Some(true))
    } else {
        Err(serde::de::Error::custom("expected literal true"))
    }
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.to_string() == value
        })
}

fn valid_id(id: &Value) -> bool {
    id.as_str()
        .is_some_and(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        || id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_SEQUENCE)
}

pub(super) fn decode_client_create(raw: &str) -> Result<(Value, ServerCommand), ()> {
    decode(raw)
}

fn decode(raw: &str) -> Result<(Value, ServerCommand), ()> {
    if raw.len() > MAX_BYTES {
        return Err(());
    }
    let frame: RequestFrame<Create, DispatchMethod> = serde_json::from_str(raw).map_err(|_| ())?;
    let create = frame.payload;
    if !valid_id(&frame.id)
        || create.title.is_empty()
        || create.title.len() > 1024
        || create.title.trim() != create.title
        || create.title.chars().any(char::is_control)
        || ![&create.command_id, &create.project_id, &create.thread_id]
            .into_iter()
            .all(|id| canonical_uuid(id))
        || create.command_id == create.thread_id
        || create.command_id == create.project_id
        || create.thread_id == create.project_id
    {
        return Err(());
    }
    let payload = serde_json::to_value(create).map_err(|_| ())?;
    let command = ServerCommand::decode_client(&payload).map_err(|_| ())?;
    Ok((frame.id, command))
}

#[derive(Deserialize, Serialize)]
enum RenameKind {
    #[serde(rename = "thread.metadata.update")]
    Rename,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Rename {
    #[serde(rename = "type")]
    kind: RenameKind,
    command_id: String,
    thread_id: String,
    title: String,
}

fn decode_rename(raw: &str) -> Result<(Value, ServerCommand), ()> {
    if raw.len() > MAX_BYTES {
        return Err(());
    }
    let frame: RequestFrame<Rename, DispatchMethod> = serde_json::from_str(raw).map_err(|_| ())?;
    let rename = frame.payload;
    if !valid_id(&frame.id)
        || !canonical_uuid(&rename.command_id)
        || !canonical_uuid(&rename.thread_id)
        || rename.command_id == rename.thread_id
        || !valid_rename_title(&rename.title)
    {
        return Err(());
    }
    let payload = serde_json::to_value(rename).map_err(|_| ())?;
    let command = ServerCommand::decode_client(&payload).map_err(|_| ())?;
    Ok((frame.id, command))
}

fn valid_rename_title(title: &str) -> bool {
    !title.is_empty()
        && title.len() <= 160
        && title.trim() == title
        && !title.chars().any(|ch| {
            ch.is_control() || matches!(
                ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            )
        })
}

fn matches_write_scope(owner: &DormantShellOwner, command: &ServerCommand) -> bool {
    match command.type_tag() {
        THREAD_CREATE => matches_create_scope(owner, command),
        // Rename has no client-supplied project. Ownership of the exact
        // existing thread is proved by the owner inside its write transaction.
        THREAD_RENAME => {
            command.thread_id().as_str() != owner.project_id().as_str()
                && command.command_id().as_str() != owner.project_id().as_str()
        }
        _ => false,
    }
}

fn matches_create_scope(owner: &DormantShellOwner, command: &ServerCommand) -> bool {
    command.field("projectId").and_then(Value::as_str) == Some(owner.project_id().as_str())
        && command.field("modelSelection").is_some_and(|model| {
            model["instanceId"].as_str() == Some(owner.provider_instance().as_str())
                && model["model"].as_str() == Some(owner.model())
        })
}

fn command_error(id: &Value, command: &ServerCommand) -> Value {
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2DispatchCommandError",
            "commandId":command.command_id().as_str(),
            "commandType":command.type_tag(),
            "message":match command.type_tag() {
                THREAD_RENAME => "The dormant thread could not be renamed in this disposable project.",
                _ => "The dormant thread could not be created in this disposable project.",
            },
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Value {
        json!({"_tag":"Request","id":"create-1","tag":"orchestration.dispatchCommand","headers":[],
            "payload":{"type":"thread.create",
                "commandId":"90091bde-d616-4bd7-90cc-be6e9fb52599",
                "projectId":"5acd037b-cdbb-444f-bd11-db1a52dc882a",
                "threadId":"dbe0b3cd-be6c-4dfb-a438-389e722de8b1",
                "title":"Disposable event-backed thread","createdBy":"user","creationSource":"web",
                "modelSelection":{"instanceId":"dormant-shell-scratch","model":"inert-dormant-model"},
                "runtimeMode":"approval-required","interactionMode":"default",
                "branch":null,"worktreePath":null}})
    }

    #[test]
    fn one_use_synthetic_delta_changes_only_its_paired_read_only_owner() {
        let (lane, fixture) = Lane::new_delta_test().unwrap();
        let unrelated = Lane::new(Access::ReadOnly).unwrap();
        assert!(!lane.can_operate());
        assert!(Uuid::parse_str(fixture.thread_id()).is_ok());
        let thread = fixture.thread_id().to_owned();
        let title = fixture.title();
        let before = read_dormant_shell(&lane.owner).unwrap();
        let unrelated_before = read_dormant_shell(&unrelated.owner).unwrap();
        assert_eq!(before["threads"], json!([]));

        let sequence = fixture.commit().unwrap();
        let after = read_dormant_shell(&lane.owner).unwrap();
        let rows = after["threads"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], thread);
        assert_eq!(rows[0]["title"], title);
        assert_eq!(rows[0]["projectId"], lane.project_id());
        assert_eq!(after["snapshotSequence"], sequence);
        assert_eq!(
            read_dormant_shell(&unrelated.owner).unwrap(),
            unrelated_before
        );
        assert!(!lane.can_operate());
    }

    #[tokio::test]
    async fn exact_raw_create_cannot_mutate_a_read_only_lane_or_a_read_only_session() {
        for (access, session_can_operate, allowed) in [
            (Access::ReadOnly, false, false),
            (Access::ReadOnly, true, false),
            (Access::Operate, false, false),
            (Access::Operate, true, true),
        ] {
            let lane = Lane::new(access).unwrap();
            let expiry = Instant::now() + Duration::from_secs(3);
            let mut frame = request();
            frame["payload"]["projectId"] = json!(lane.project_id());
            let WireMessage::Create(id, command) = decode_message(&frame.to_string()).unwrap()
            else {
                panic!("expected exact pinned Create");
            };
            let before = read_dormant_shell(&lane.owner).unwrap();
            assert_eq!(before["threads"], json!([]));
            let result = lane
                .dispatch(id, command, expiry, session_can_operate)
                .await;
            let after = read_dormant_shell(&lane.owner).unwrap();
            if allowed {
                assert_eq!(result["exit"]["_tag"], "Success");
                assert_eq!(
                    after["snapshotSequence"],
                    result["exit"]["value"]["sequence"]
                );
                assert_eq!(after["threads"][0]["id"], frame["payload"]["threadId"]);
            } else {
                assert_eq!(result["exit"]["_tag"], "Failure");
                let error = &result["exit"]["cause"][0]["error"];
                assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
                assert_eq!(error["requiredPermission"], "orchestration:operate");
                assert_eq!(after, before);
                let subscribe = json!({"_tag":"Request","id":"shell","tag":"orchestration.subscribeShell",
                    "headers":[],"payload":{"afterSequence":before["snapshotSequence"],"requestCompletionMarker":true}});
                let WireMessage::Subscribe(_, input) =
                    decode_message(&subscribe.to_string()).unwrap()
                else {
                    panic!("expected pinned Subscribe");
                };
                let batch = lane.initial(input, expiry).await.unwrap();
                assert_eq!(batch.items, vec![json!({"kind":"synchronized"})]);
            }
        }
    }

    #[test]
    fn projection_unary_accepts_only_one_canonical_thread_selector() {
        let raw = r#"{"_tag":"Request","id":"projection","tag":"orchestration.getThreadProjection",
            "headers":[],"payload":{"threadId":"dbe0b3cd-be6c-4dfb-a438-389e722de8b1"}}"#;
        let WireMessage::Projection(id, thread) = decode_message(raw).unwrap() else {
            panic!("expected the original projection unary");
        };
        assert_eq!(id, "projection");
        assert_eq!(thread.as_str(), "dbe0b3cd-be6c-4dfb-a438-389e722de8b1");
        for bad in [
            raw.replace("dbe0b3cd", "DBE0B3CD"),
            raw.replace("dbe0b3cd-be6c-4dfb-a438-389e722de8b1", "foreign-label"),
            raw.replace(r#""payload":{"#, r#""payload":{"afterSequence":1,"#),
            raw.replace(
                r#""payload":{"#,
                r#""payload":{"projectId":"not-requested","#,
            ),
            raw.replace(
                r#""payload":{"#,
                r#""payload":{"threadId":"dbe0b3cd-be6c-4dfb-a438-389e722de8b1","#,
            ),
            raw.replace(
                r#""id":"projection""#,
                r#""id":"projection","id":"projection""#,
            ),
            raw.replace("getThreadProjection", "getThreadProjectionExtra"),
        ] {
            assert!(decode_message(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn read_only_projection_returns_only_its_own_committed_root() {
        let (lane, author) = Lane::new_delta_test().unwrap();
        let thread = ThreadId::new(author.thread_id());
        let expiry = Instant::now() + Duration::from_secs(3);
        let id = json!("local-projection");
        let missing = lane.projection(id.clone(), thread.clone(), expiry).await;
        assert_eq!(missing["requestId"], id);
        assert_eq!(
            missing["exit"]["cause"][0]["error"]["_tag"],
            "OrchestrationV2GetThreadProjectionError"
        );
        assert_eq!(
            missing["exit"]["cause"][0]["error"]["threadId"],
            thread.as_str()
        );

        author.commit().unwrap();
        assert!(!lane.can_operate());
        let before = read_dormant_shell(&lane.owner).unwrap();
        let local = lane.projection(id.clone(), thread.clone(), expiry).await;
        assert_eq!(local["exit"]["_tag"], "Success");
        assert_eq!(local["exit"]["value"]["thread"]["id"], thread.as_str());
        assert_eq!(
            local["exit"]["value"]["thread"]["projectId"],
            lane.project_id()
        );

        let foreign = Lane::new(Access::ReadOnly).unwrap();
        assert_eq!(
            foreign.projection(id.clone(), thread.clone(), expiry).await,
            missing
        );
        assert_eq!(lane.projection(id, thread, Instant::now()).await, missing);
        assert_eq!(read_dormant_shell(&lane.owner).unwrap(), before);
    }

    fn rename_request(thread: &str) -> Value {
        json!({
            "_tag":"Request","id":"rename-1","tag":"orchestration.dispatchCommand","headers":[],
            "payload":{"type":THREAD_RENAME, "commandId":"90091bde-d616-4bd7-90cc-be6e9fb52599",
            "threadId":thread,"title":"Exact title café"}
        })
    }

    #[test]
    fn rename_accepts_only_the_pinned_literal_title_envelope() {
        let request = rename_request("dbe0b3cd-be6c-4dfb-a438-389e722de8b1");
        let raw = request.to_string();
        let WireMessage::Rename(id, command) = decode_message(&raw).unwrap() else {
            panic!("expected exact original title mutation");
        };
        assert_eq!(id, "rename-1");
        assert_eq!(command.type_tag(), THREAD_RENAME);
        assert_eq!(
            command.field("title").and_then(Value::as_str),
            Some("Exact title café")
        );

        for (field, value) in [
            ("title", Value::Null),
            ("title", json!(" title")),
            ("title", json!("title ")),
            ("title", json!("")),
            ("title", json!("\u{202e}title")),
            ("title", json!("a".repeat(161))),
            ("title", json!("title\nnext")),
            ("threadId", json!("DBE0B3CD-be6c-4dfb-a438-389e722de8b1")),
            ("threadId", request["payload"]["commandId"].clone()),
            ("titleRenamed", json!(true)),
            ("projectId", json!("untrusted")),
            ("branch", Value::Null),
            ("runtimeMode", json!("approval-required")),
            ("modelSelection", Value::Null),
            ("type", json!("thread.metadata.delete")),
        ] {
            let mut invalid = request.clone();
            invalid["payload"][field] = value;
            assert!(decode_message(&invalid.to_string()).is_err(), "{field}");
        }
        let mut no_title = request;
        no_title["payload"].as_object_mut().unwrap().remove("title");
        assert!(decode_message(&no_title.to_string()).is_err());
        for malformed in [
            raw.replace(r#""id":"rename-1""#, r#""id":"wrong","id":"rename-1""#),
            raw.replace(r#""title":"#, r#""title":"duplicate","title":"#),
            raw.replace(r#""threadId":"#, r#""threadId":"duplicate","threadId":"#),
            raw.replace(r#""type":"#, r#""type":"duplicate","type":"#),
            format!("{}{raw}", " ".repeat(MAX_BYTES)),
        ] {
            assert!(decode_message(&malformed).is_err());
        }
    }

    #[tokio::test]
    async fn title_mutation_does_not_escape_read_only_unknown_or_expired_scope() {
        let (read_only, fixture) = Lane::new_delta_test().unwrap();
        let known = fixture.thread_id().to_owned();
        fixture.commit().unwrap();
        let initial = read_dormant_shell(&read_only.owner).unwrap();
        let initial_detail = read_dormant_event_thread_projection(&read_only.owner, &known)
            .unwrap()
            .unwrap();
        let WireMessage::Rename(id, command) =
            decode_message(&rename_request(&known).to_string()).unwrap()
        else {
            panic!("expected exact original title mutation");
        };
        let expiry = Instant::now() + Duration::from_secs(3);
        // An operate claim still cannot change the readonly lane.
        let denied = read_only.dispatch(id, command, expiry, true).await;
        let error = &denied["exit"]["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
        assert_eq!(error["requiredScope"], "orchestration:operate");
        assert_eq!(error["requiredPermission"], "orchestration:operate");
        assert_eq!(read_dormant_shell(&read_only.owner).unwrap(), initial);
        assert_eq!(
            read_dormant_event_thread_projection(&read_only.owner, &known).unwrap(),
            Some(initial_detail)
        );

        let writer = Lane::new(Access::Operate).unwrap();
        let before = read_dormant_shell(&writer.owner).unwrap();
        for deadline in [Instant::now(), Instant::now() + Duration::from_secs(3)] {
            let WireMessage::Rename(id, command) =
                decode_message(&rename_request(&known).to_string()).unwrap()
            else {
                panic!("expected exact original title mutation");
            };
            let refused = writer.dispatch(id, command, deadline, true).await;
            let error = &refused["exit"]["cause"][0]["error"];
            assert_eq!(error["_tag"], "OrchestrationV2DispatchCommandError");
            assert_eq!(error["commandType"], THREAD_RENAME);
            assert_eq!(read_dormant_shell(&writer.owner).unwrap(), before);
        }
    }

    #[test]
    fn event_shell_decodes_only_exact_dormant_create() {
        let frame = request();
        let (_, command) = decode(&frame.to_string()).unwrap();
        assert_eq!(command.type_tag(), "thread.create");
        for (pointer, bad) in [
            ("/tag", json!("orchestration.subscribeShell")),
            ("/payload/type", json!("thread.metadata.update")),
            ("/payload/createdBy", json!("system")),
            ("/payload/creationSource", json!("server")),
            ("/payload/worktreePath", json!("/not-allowed")),
            ("/payload/runtimeMode", json!("full-access")),
        ] {
            let mut malformed = frame.clone();
            *malformed.pointer_mut(pointer).unwrap() = bad;
            assert!(decode(&malformed.to_string()).is_err(), "{pointer}");
        }
        let raw = frame.to_string().replace(
            "\"worktreePath\":null",
            "\"worktreePath\":null,\"worktreePath\":null",
        );
        assert!(decode(&raw).is_err());
        let mut resumed = frame.clone();
        resumed["resumeFrom"] = json!(1);
        assert!(decode(&resumed.to_string()).is_err());
        let mut title_renamed = frame;
        title_renamed["payload"]["titleRenamed"] = json!(true);
        assert!(decode(&title_renamed.to_string()).is_ok());
        title_renamed["payload"]["titleRenamed"] = json!(null);
        assert!(decode(&title_renamed.to_string()).is_err());
    }

    #[test]
    fn thread_subscription_decoder_rejects_ambiguous_scope_and_cursor() {
        let input = json!({"_tag":"Request", "id":"open", "tag":"orchestration.subscribeThread",
            "payload":{"threadId":"70a793ff-3a72-4e91-93e9-4e558aa70fb3",
                "acceptBoundedSnapshot":true,"requestCompletionMarker":true}});
        assert!(matches!(
            decode_message(&input.to_string()),
            Ok(WireMessage::SubscribeThread(
                _,
                ThreadSubscribe {
                    after_sequence: None,
                    accept_bounded_snapshot: Some(true),
                    request_completion_marker: Some(true),
                    ..
                }
            ))
        ));
        for (field, value) in [
            ("afterSequence", Value::Null),
            ("afterSequence", json!(MAX_SAFE_SEQUENCE + 1)),
            ("threadId", json!("another thread")),
            ("acceptBoundedSnapshot", json!("true")),
            ("projectId", json!("not an additional selector")),
        ] {
            let mut bad = input.clone();
            bad["payload"][field] = value;
            assert!(decode_message(&bad.to_string()).is_err());
        }
    }

    #[test]
    fn shell_subscription_decoder_preserves_only_pinned_supported_opt_ins() {
        let frame = json!({"_tag":"Request","id":"shell","tag":"orchestration.subscribeShell","headers":[],
            "payload":{"afterSequence":1,"knownProjectIdentities":"opaque","requestCompletionMarker":true,
                "httpSnapshotFallback":true}});
        let WireMessage::Subscribe(id, opts) = decode_message(&frame.to_string()).unwrap() else {
            panic!("expected exact shell Request");
        };
        assert_eq!(id, "shell");
        assert_eq!(opts.after_sequence, Some(1));
        assert_eq!(opts.request_completion_marker, Some(true));
        for (key, bad) in [
            ("afterSequence", json!(null)),
            ("afterSequence", json!(9007199254740992_u64)),
            ("httpSnapshotFallback", json!(false)),
            ("knownProjectIdentities", json!("a".repeat(257))),
            ("omitOlderSettled", json!(true)),
        ] {
            let mut bad_frame = frame.clone();
            bad_frame["payload"][key] = bad;
            assert!(decode_message(&bad_frame.to_string()).is_err(), "{key}");
        }
        assert!(
            decode_message(&frame.to_string().replace(
                "\"afterSequence\":1",
                "\"afterSequence\":1,\"afterSequence\":1"
            ))
            .is_err()
        );
        assert!(matches!(
            decode_message(r#"{"_tag":"Interrupt","requestId":"shell","interruptors":[]}"#),
            Ok(WireMessage::Interrupt(_))
        ));
        assert!(decode_message(r#"{"_tag":"Ack","requestId":"shell","sequence":2}"#).is_err());
        assert!(
            decode_message(r#"{"_tag":"Interrupt","requestId":"shell","interruptors":[null]}"#)
                .is_err()
        );
    }

    #[test]
    fn shell_tail_waits_for_its_own_ack_and_never_finishes_normally() {
        let id = json!("shell");
        let (active, initial) = Subscription::start(
            id.clone(),
            DormantShellStream {
                head: 1,
                items: vec![json!({"kind":"synchronized"})],
                finish_after_ack: false,
            },
        )
        .unwrap();
        assert_eq!(initial.unwrap()["_tag"], "Chunk");
        let mut stream = Some(active);
        let batch = |head| DormantShellStream {
            head,
            items: vec![json!({"kind":"thread.updated","sequence":head,"thread":{}})],
            finish_after_ack: false,
        };
        assert!(accept_ack(&mut stream, &json!("other")).is_none());
        assert!(stream.as_mut().unwrap().apply_live(batch(2)).is_err());
        assert!(accept_ack(&mut stream, &id).is_none());
        assert!(stream.as_mut().unwrap().apply_live(batch(3)).is_err());
        assert_eq!(
            stream
                .as_mut()
                .unwrap()
                .apply_live(batch(2))
                .unwrap()
                .unwrap()["values"][0]["sequence"],
            2
        );
        assert!(accept_ack(&mut stream, &id).is_none());
        assert!(accept_ack(&mut stream, &id).is_none());
        assert!(interrupt(&mut stream, &json!("other")).is_none());
        assert_eq!(
            interrupt(&mut stream, &id).unwrap()["exit"]["cause"][0]["_tag"],
            "Interrupt"
        );
        assert!(stream.is_none());

        let (fallback, _) = Subscription::start(
            id.clone(),
            DormantShellStream {
                head: 2,
                items: vec![json!({"kind":"snapshot-required"})],
                finish_after_ack: true,
            },
        )
        .unwrap();
        let mut stream = Some(fallback);
        assert!(accept_ack(&mut stream, &json!("other")).is_none());
        assert_eq!(
            accept_ack(&mut stream, &id).unwrap()["exit"]["_tag"],
            "Success"
        );
        assert!(stream.is_none());
    }

    #[test]
    fn event_shell_requires_only_protocol_and_one_real_ticket_parameter() {
        let ticket = "a".repeat(64);
        let base = format!("/ws?orchestrationProtocol=2&wsTicket={ticket}");
        assert!(allowed_upgrade_query(&base.parse().unwrap()));
        for raw in [
            format!("{base}&resumeFrom=0"),
            format!("{base}&wsTicket={ticket}"),
            format!("/ws?orchestrationProtocol=1&wsTicket={ticket}"),
            "/ws?orchestrationProtocol=2".into(),
        ] {
            assert!(!allowed_upgrade_query(&raw.parse().unwrap()));
        }
    }
}
