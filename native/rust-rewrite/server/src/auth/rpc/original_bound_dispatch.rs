//! Explicit signed socket for exactly one original message command.
//! The same signed scope can read that thread's verified completed projection,
//! and may accept one independently preissued bare Stop when explicitly enabled.
//! This module neither mints authorization nor registers a route.

#[path = "completed_thread_find.rs"]
mod completed_thread_find;

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "stock_replay_capability_codec.rs"]
mod stock_replay_capability_codec;

use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};

use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::{Value, json};
use t3_native_protocol::AuthDescriptor;
use tokio::time::{MissedTickBehavior, interval, timeout, timeout_at};

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
use super::original_generated_workspace_read::GeneratedWorkspaceRead;
use super::{
    chunk, client_create_shell_stream as shell_stream, failure,
    original_bound_startup::{
        ConfigFixture, decode_config_request, decode_lifecycle_request, decode_probe_request,
        probe_exit,
    },
    original_bound_thread_replay::{ReplayError, ThreadReplay, decode_replay_request},
    original_client_activity::{
        ClientActivityLeases, ClientActivityRequest, decode_client_activity_request,
    },
    original_device_startup::{DisabledDeviceSubscription, decode_device_request},
    original_inert_sidebar::{
        InertSidebarRequest, InertSidebarStreams, decode_inert_sidebar_request,
    },
    search_lane_state::{Reservation, SearchLaneState},
    success,
};
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
use super::{
    original_bound_startup::{
        original_generated_provider_mode_limits::GeneratedModeLimitsRequest,
        original_generated_provider_refresh::GeneratedProviderRefreshRequest,
    },
    original_generated_optional_startup::GeneratedOptionalStartupRequest,
    original_generated_visit::GeneratedVisitRequest,
};
use crate::services::orch_engine::{
    bound_acp_actor::{BoundAcpOwner, OriginalFindFrames},
    bound_acp_app_handoff::OriginalDispatchStartupShell,
    bound_acp_original_bounded::BoundAcpOriginalBounded,
    command::ServerCommand,
    dormant_shell_snapshot::DormantShellStream,
    ids::{CommandId, MessageId, ThreadId},
    ordinary_text_dispatch::{
        MAX_SIGNED_DISPATCH_WIRE_FRAME_BYTES, bind_ordinary_text_dispatch,
        decode_original_message_request,
    },
};

pub(in crate::auth) const MAX_FRAME_BYTES: usize = MAX_SIGNED_DISPATCH_WIRE_FRAME_BYTES;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;
const WATCH_LIMIT: Duration = Duration::from_secs(12);
const POLL_INTERVAL: Duration = Duration::from_millis(125);
const POLL_LIMIT: Duration = Duration::from_millis(100);
const MAX_CHUNK: usize = 256 * 1024;
const MALFORMED: &str = "Unsupported or malformed original dispatch RPC frame";

pub(in crate::auth) struct Lane {
    owner: BoundAcpOwner,
    thread: ThreadId,
    command: CommandId,
    stop_command: Option<CommandId>,
    startup_shell: Option<OriginalDispatchStartupShell>,
    startup_config: Option<ConfigFixture>,
}

impl Lane {
    pub(in crate::auth) fn new(owner: BoundAcpOwner, thread: ThreadId, command: CommandId) -> Self {
        Self {
            owner,
            thread,
            command,
            stop_command: None,
            startup_shell: None,
            startup_config: None,
        }
    }

    /// Only trusted provisioning can bind a Stop to the exact scope. The
    /// default constructor continues to serve Send and projection only.
    pub(in crate::auth) fn with_stop_command(mut self, stop: CommandId) -> Self {
        if self.command != stop && self.thread.as_str() != stop.as_str() {
            self.stop_command = Some(stop);
        }
        self
    }

    pub(in crate::auth) fn with_startup_shell(
        mut self,
        shell: OriginalDispatchStartupShell,
    ) -> Self {
        self.startup_shell = Some(shell);
        self
    }

    pub(in crate::auth) fn with_startup_config(mut self, config: ConfigFixture) -> Self {
        self.startup_config = Some(config);
        self
    }

    pub(in crate::auth) fn environment(
        &self,
    ) -> Option<&t3_native_protocol::EnvironmentDescriptor> {
        Some(self.startup_config.as_ref()?.environment())
    }

    pub(in crate::auth) fn has_startup_config(&self) -> bool {
        self.startup_config.is_some()
    }

    /// Caller must establish the live authenticated phase before using reads.
    pub(in crate::auth) fn owner_for_read(&self) -> &BoundAcpOwner {
        &self.owner
    }

    pub(in crate::auth) fn startup_json(&self) -> Option<&[u8]> {
        self.startup_shell.as_ref()?.json_if_open()
    }

    async fn dispatch_message(&self, command: ServerCommand) -> Option<u64> {
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        if self.owner.generated_client_send_enabled() {
            if !self.owner.admits_generated_client_message(&command) {
                return None;
            }
            self.close_startup_snapshot();
            return self
                .owner
                .dispatch_generated_client_message(command)
                .await
                .ok();
        }
        if !exact_command(&command, &self.thread, &self.command) {
            return None;
        }
        self.close_startup_snapshot();
        self.owner.dispatch_original_message(command).await.ok()
    }

    fn close_startup_snapshot(&self) {
        // Even an unconfirmed admission can change the store. Never serve
        // the frozen startup snapshot once the entitled Send reached intake.
        if let Some(shell) = &self.startup_shell {
            shell.close();
        }
    }

    /// A dedicated ticket upgrade supplies expiry and a callback proving the
    /// exact currently live read+operate session. No claims come from frames.
    pub(in crate::auth) async fn serve(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        is_live: impl Fn() -> bool,
        config_auth: impl Fn() -> Option<AuthDescriptor>,
    ) -> Option<&'static str> {
        let active = || Instant::now() < expiry && is_live();
        timeout_at(expiry.into(), self.run(socket, &active, config_auth))
            .await
            .ok()
            .flatten()
    }

    fn decode_allowed_replay(
        &self,
        raw: &str,
    ) -> Result<super::original_bound_thread_replay::ReplayInput, ReplayError> {
        let decoded = decode_replay_request(raw);
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        if decoded.is_err()
            && self.owner.generated_client_send_enabled()
            && self
                .startup_config
                .as_ref()
                .is_some_and(ConfigFixture::has_live_synthetic_catalog)
            && let Some(normalized) =
                stock_replay_capability_codec::normalize_generated_stock_replay(raw)
        {
            return decode_replay_request(&normalized);
        }
        decoded
    }

    async fn run(
        &self,
        socket: &mut WebSocket,
        active: &impl Fn() -> bool,
        config_auth: impl Fn() -> Option<AuthDescriptor>,
    ) -> Option<&'static str> {
        let mut watch: Option<Watch> = None;
        let mut shell: Option<shell_stream::Subscription> = None;
        let mut config: Option<ConfigSubscription> = None;
        let mut lifecycle = Vec::new();
        let mut device: Option<DisabledDeviceSubscription> = None;
        let mut activity = ClientActivityLeases::default();
        let mut sidebar = InertSidebarStreams::default();
        let mut replay: Option<ActiveReplay> = None;
        let mut find = SearchLaneState::default();
        let mut pending_find: Option<PendingFind<'_>> = None;
        let mut find_deadline: Option<(Reservation, Instant)> = None;
        let mut tick = interval(POLL_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut shell_tick = interval(POLL_INTERVAL);
        shell_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while active() {
            let shell_cursor = shell
                .as_ref()
                .and_then(shell_stream::Subscription::poll_cursor);
            let next = tokio::select! {
                message = socket.recv() => message,
                _ = shell_tick.tick(), if shell_cursor.is_some() => {
                    if !active() {
                        return None;
                    }
                    if self.startup_json().is_some() {
                        continue;
                    }
                    let batch = timeout(
                        POLL_LIMIT,
                        self.owner.original_completed_shell_replay(Some(shell_cursor?), false, false),
                    ).await;
                    if !active() {
                        return None;
                    }
                    let subscription = shell.as_mut()?;
                    let outbound = match batch {
                        // A running or not-yet-delivered first turn contributes no snapshot.
                        Ok(Ok(None)) | Err(_) => None,
                        Ok(Ok(Some(batch))) => match subscription.apply_live(batch) {
                            Ok(reply) => reply,
                            Err(()) => {
                                let reply = shell_stream::unavailable(subscription.id());
                                shell = None;
                                Some(reply)
                            }
                        },
                        Ok(Err(_)) => {
                            let reply = shell_stream::unavailable(subscription.id());
                            shell = None;
                            Some(reply)
                        }
                    };
                    if let Some(reply) = outbound {
                        socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                    }
                    continue;
                }
                found = async { pending_find.as_mut().expect("guarded find future").await },
                        if pending_find.is_some() => {
                    pending_find = None;
                    if !active() {
                        return None;
                    }
                    let (reservation, result) = found;
                    let outbound = if let Some(frames) = result.filter(bounded_find_frames) {
                        find_deadline = Some((reservation, Instant::now() + WATCH_LIMIT));
                        find.ready(reservation, frames.provisional, frames.final_value)
                    } else {
                        find_deadline = None;
                        find.fail(reservation, |id| completed_thread_find::search_error(id, "Thread not found"))
                    };
                    if let Some(reply) = outbound {
                        socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                    }
                    continue;
                }
                _ = tick.tick(), if watch.is_some() || replay.is_some() || find_deadline.is_some() => {
                    if !active() {
                        return None;
                    }
                    let outbound = if let Some((reservation, deadline)) = find_deadline
                        && Instant::now() >= deadline
                    {
                        find_deadline = None;
                        pending_find = None;
                        find.fail(reservation, |id| completed_thread_find::search_error(id, "Search timed out"))
                    } else if replay.is_some() {
                        self.poll_replay(&mut replay).await
                    } else {
                        self.poll_watch(&mut watch).await
                    };
                    if let Some(reply) = outbound {
                        if !active() {
                            return None;
                        }
                        socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                    }
                    continue;
                }
            };
            let Some(Ok(message)) = next else {
                return None;
            };
            if !active() {
                return None;
            }
            let frame = match message {
                Message::Text(raw) => {
                    if self.owner.original_literal_enabled()
                        && let Ok(input) = self.decode_allowed_replay(raw.as_str())
                    {
                        if watch.as_ref().is_some_and(|w| w.id == input.request_id)
                            || replay.as_ref().is_some_and(|r| r.id == input.request_id)
                            || config.as_ref().is_some_and(|c| c.id == input.request_id)
                            || find.has_id(&input.request_id)
                            || lifecycle.contains(&input.request_id)
                            || sidebar.is_active(&input.request_id)
                            || device
                                .as_ref()
                                .is_some_and(|stream| stream.id() == &input.request_id)
                            || shell.as_ref().is_some_and(|s| s.id() == &input.request_id)
                        {
                            return Some("RPC request ID is already active");
                        }
                        if input.thread != self.thread || watch.is_some() || replay.is_some() {
                            let reply = projection_reply(&input.request_id, &input.thread, None);
                            socket
                                .send(Message::Text(reply.to_string().into()))
                                .await
                                .ok()?;
                            continue;
                        }
                        let progress = ThreadReplay::new(
                            input.request_id.clone(),
                            input.thread,
                            input.after_sequence,
                        )
                        .ok()?;
                        replay = Some(ActiveReplay {
                            id: input.request_id,
                            progress,
                            wants_marker: input.completion_marker,
                            staged_marker: false,
                            waiting: false,
                            ack_deadline: None,
                        });
                        continue;
                    }
                    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
                    if let Some(request) = GeneratedBoundStartupRead::decode(raw.as_str()) {
                        if watch
                            .as_ref()
                            .is_some_and(|pending| &pending.id == request.id())
                            || config
                                .as_ref()
                                .is_some_and(|pending| &pending.id == request.id())
                            || replay
                                .as_ref()
                                .is_some_and(|pending| &pending.id == request.id())
                            || find.has_id(request.id())
                            || lifecycle.contains(request.id())
                            || sidebar.is_active(request.id())
                            || device
                                .as_ref()
                                .is_some_and(|stream| stream.id() == request.id())
                            || shell
                                .as_ref()
                                .is_some_and(|stream| stream.id() == request.id())
                        {
                            return Some("RPC request ID is already active");
                        }
                        let startup = self
                            .startup_config
                            .as_ref()
                            .filter(|fixture| fixture.has_live_synthetic_catalog())?;
                        let reply = request.exit(startup, self.thread.as_str())?;
                        if !active() {
                            return None;
                        }
                        socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .ok()?;
                        continue;
                    }
                    if self.startup_shell.is_some()
                        && self.has_startup_config()
                        && let Some(request) = decode_inert_sidebar_request(raw.as_str())
                    {
                        Frame::InertSidebar(Box::new(request))
                    } else if self.startup_shell.is_some()
                        && self.has_startup_config()
                        && let Some(request) = decode_client_activity_request(raw.as_str())
                    {
                        Frame::ClientActivity(Box::new(request))
                    } else if self.startup_shell.is_some()
                        && self.has_startup_config()
                        && let Some(id) = decode_device_request(raw.as_str())
                    {
                        Frame::Device(id)
                    } else if self.startup_shell.is_some()
                        && self.has_startup_config()
                        && let Some((id, input)) = shell_stream::decode(raw.as_str())
                    {
                        Frame::Shell(id, input)
                    } else {
                        match decode(raw.as_str()) {
                            Ok(frame) => frame,
                            Err(()) => return Some(MALFORMED),
                        }
                    }
                }
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => return None,
                Message::Binary(_) => return Some(MALFORMED),
            };
            if frame.request_id().is_some_and(|id| {
                watch.as_ref().is_some_and(|pending| &pending.id == id)
                    || config.as_ref().is_some_and(|pending| &pending.id == id)
                    || replay.as_ref().is_some_and(|pending| &pending.id == id)
                    || find.has_id(id)
                    || lifecycle.contains(id)
                    || sidebar.is_active(id)
                    || device.as_ref().is_some_and(|stream| stream.id() == id)
                    || shell.as_ref().is_some_and(|active| active.id() == id)
            }) {
                return Some("RPC request ID is already active");
            }
            let reply = match frame {
                Frame::Ping => json!({"_tag":"Pong"}),
                Frame::Probe(id) => probe_exit(&id)?,
                Frame::Config(id) => {
                    if config.is_some() {
                        return Some("A config subscription is already active");
                    }
                    let Some(fixture) = &self.startup_config else {
                        return Some(MALFORMED);
                    };
                    let auth = config_auth()?;
                    let Some(reply) = fixture.snapshot_chunk(&id, auth) else {
                        return Some("Generated server config is unavailable");
                    };
                    config = Some(ConfigSubscription {
                        id,
                        awaiting_ack: true,
                    });
                    reply
                }
                Frame::InertSidebar(request) => {
                    sidebar.start(*request, self.startup_config.as_ref()?.workspace())?
                }
                Frame::ClientActivity(request) => {
                    let config = self.startup_config.as_ref()?;
                    activity.report(
                        *request,
                        &config.environment().environment_id,
                        None,
                        Some(config.workspace()),
                        Some(self.thread.as_str()),
                        Instant::now(),
                    )?
                }
                Frame::Device(id) => {
                    if device.is_some() {
                        return Some("A device-state subscription is already active");
                    }
                    let (stream, reply) = DisabledDeviceSubscription::start(id);
                    device = Some(stream);
                    reply
                }
                Frame::Lifecycle(id) => {
                    let Some(config) = &self.startup_config else {
                        return Some(MALFORMED);
                    };
                    if lifecycle.len() >= super::MAX_LIFECYCLE_SUBSCRIPTIONS {
                        return Some("Too many lifecycle subscriptions");
                    }
                    let Ok(Ok(projects)) =
                        timeout(WATCH_LIMIT, self.owner.original_projects()).await
                    else {
                        return Some("Generated project welcome is unavailable");
                    };
                    if !active() {
                        return None;
                    }
                    let Some(reply) = config.bound_lifecycle_chunk(&id, &projects, config_auth()?)
                    else {
                        return Some("Generated project welcome is unavailable");
                    };
                    lifecycle.push(id);
                    reply
                }
                Frame::Shell(id, input) => {
                    if shell.is_some() {
                        shell_stream::unavailable(&id)
                    } else {
                        let batch = if let Some(startup) = self.startup_json() {
                            frozen_shell_batch(startup, &input)
                        } else {
                            timeout(
                                WATCH_LIMIT,
                                self.owner.original_completed_shell_replay(
                                    input.after_sequence,
                                    input.http_snapshot_fallback,
                                    input.request_completion_marker,
                                ),
                            )
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .flatten()
                        };
                        if !active() {
                            return None;
                        }
                        match batch.and_then(|batch| {
                            shell_stream::Subscription::start(id.clone(), &input, batch).ok()
                        }) {
                            Some((subscription, first)) => {
                                shell = Some(subscription);
                                let Some(first) = first else {
                                    continue;
                                };
                                first
                            }
                            None => shell_stream::unavailable(&id),
                        }
                    }
                }
                Frame::Subscribe(id, thread, marker) => {
                    if thread != self.thread || watch.is_some() || replay.is_some() {
                        projection_reply(&id, &thread, None)
                    } else {
                        watch = Some(Watch::new(id, marker));
                        continue;
                    }
                }
                Frame::Ack(id) if find.has_id(&id) => {
                    let Some(reply) = find.ack(&id) else {
                        continue;
                    };
                    find_deadline = if find.has_id(&id) {
                        find_deadline
                            .map(|(reservation, _)| (reservation, Instant::now() + WATCH_LIMIT))
                    } else {
                        None
                    };
                    reply
                }
                Frame::Ack(id) if device.as_ref().is_some_and(|stream| stream.ack(&id)) => continue,
                Frame::Ack(id) if sidebar.ack(&id) => continue,
                Frame::Ack(id) if lifecycle.contains(&id) => continue,
                Frame::Ack(id) if shell.as_ref().is_some_and(|active| active.id() == &id) => {
                    let Some(reply) = shell_stream::ack(&mut shell, &id) else {
                        continue;
                    };
                    reply
                }
                Frame::Ack(id) => {
                    if let Some(stream) = config.as_mut().filter(|stream| stream.id == id) {
                        stream.ack();
                        continue;
                    }
                    if let Some(current) = replay.as_mut().filter(|current| current.id == id) {
                        if current.progress.ack(&id) {
                            current.waiting = false;
                            current.ack_deadline = None;
                            current.wants_marker &= !current.staged_marker;
                            current.staged_marker = false;
                        }
                        continue;
                    }
                    let Some(reply) = finish_watch(&mut watch, &id, false) else {
                        continue;
                    };
                    reply
                }
                Frame::Interrupt(id) if shell.as_ref().is_some_and(|active| active.id() == &id) => {
                    shell_stream::interrupt(&mut shell, &id)?
                }
                Frame::Interrupt(id)
                    if device.as_ref().is_some_and(|stream| stream.id() == &id) =>
                {
                    device.take()?.interrupt(&id)?
                }
                Frame::Interrupt(id) if sidebar.is_active(&id) => sidebar.interrupt(&id)?,
                Frame::Interrupt(id) if lifecycle.contains(&id) => {
                    lifecycle.retain(|pending| pending != &id);
                    subscription_interrupted(&id)
                }
                Frame::Interrupt(id) if find.has_id(&id) => {
                    pending_find = None;
                    find_deadline = None;
                    find.interrupt(&id)?
                }
                Frame::Interrupt(id) if config.as_ref().is_some_and(|stream| stream.id == id) => {
                    config = None;
                    subscription_interrupted(&id)
                }
                Frame::Interrupt(id) if replay.as_ref().is_some_and(|current| current.id == id) => {
                    replay = None;
                    subscription_interrupted(&id)
                }
                Frame::Interrupt(id) => {
                    let Some(reply) = finish_watch(&mut watch, &id, true) else {
                        continue;
                    };
                    reply
                }
                Frame::Dispatch(id, command) => {
                    let submitted = command.command_id().clone();
                    if !active() {
                        return None;
                    }
                    let sequence = self.dispatch_message(command).await;
                    dispatch_reply(&id, &submitted, sequence)
                }
                Frame::Stop(id, command) => {
                    let submitted = command.command_id().clone();
                    let permitted = exact_stop(&command, &self.thread, self.stop_command.as_ref());
                    if !active() {
                        return None;
                    }
                    let sequence = if permitted {
                        self.owner.stop_original_thread(command).await.ok()
                    } else {
                        None
                    };
                    command_reply(&id, &submitted, sequence, "thread.stop")
                }
                Frame::FindStream(id, request) => {
                    if !self.has_startup_config() {
                        return Some(MALFORMED);
                    }
                    if request.thread_id != self.thread.as_str() {
                        completed_thread_find::search_error(&id, "Thread not found")
                    } else if let Ok(reservation) = find.reserve(id.clone()) {
                        find_deadline = Some((reservation, Instant::now() + WATCH_LIMIT));
                        pending_find = Some(Box::pin(async move {
                            let frames = self
                                .owner
                                .original_completed_find_stream(request)
                                .await
                                .ok()
                                .flatten();
                            (reservation, frames)
                        }));
                        continue;
                    } else {
                        completed_thread_find::search_error(&id, "Search already active")
                    }
                }
                Frame::Find(id, request) => {
                    if !self.has_startup_config() {
                        return Some(MALFORMED);
                    }
                    if !active() {
                        return None;
                    }
                    let result = if request.thread_id == self.thread.as_str() {
                        self.owner
                            .original_completed_find(request)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        None
                    };
                    completed_thread_find::reply(&id, result)
                }
                Frame::SearchThreads(id, request) => {
                    if !self.has_startup_config() {
                        return Some(MALFORMED);
                    }
                    if !active() {
                        return None;
                    }
                    let result = self
                        .owner
                        .original_search_completed(request)
                        .await
                        .ok()
                        .flatten();
                    match result {
                        Some(value) => success(&id, value),
                        None => failure(
                            &id,
                            json!({
                                "_tag": "OrchestrationSearchThreadsError",
                                "message": "Failed to search threads",
                            }),
                        ),
                    }
                }
                Frame::TurnItem(id, thread, item_id) => {
                    if !self.has_startup_config() {
                        return Some(MALFORMED);
                    }
                    if !active() {
                        return None;
                    }
                    let result = if thread == self.thread {
                        self.owner
                            .original_completed_turn_item(thread.clone(), item_id)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        None
                    };
                    match result {
                        Some(value) => success(&id, value),
                        None => failure(
                            &id,
                            json!({"_tag":"OrchestrationV2GetThreadProjectionError",
                                   "threadId":thread,"message":"Failed to load turn item"}),
                        ),
                    }
                }
                Frame::Family(id, thread) => {
                    if !self.has_startup_config() {
                        return Some(MALFORMED);
                    }
                    if !active() {
                        return None;
                    }
                    let result = if thread == self.thread {
                        self.owner
                            .original_thread_family(thread)
                            .await
                            .ok()
                            .flatten()
                    } else {
                        None
                    };
                    match result {
                        Some(value) => success(&id, value),
                        None => failure(
                            &id,
                            json!({"_tag":"OrchestrationV2GetShellSnapshotError",
                                   "message":"Thread family unavailable"}),
                        ),
                    }
                }
                Frame::Labels(id, kind, ids) => {
                    if !self.has_startup_config() {
                        return Some(MALFORMED);
                    }
                    if !active() {
                        return None;
                    }
                    let result = self.owner.original_labels(kind, ids).await;
                    super::thread_labels::reply(&id, result)
                }
                Frame::Projection(id, requested) => {
                    if !active() {
                        return None;
                    }
                    let snapshot = if requested == self.thread {
                        self.owner.original_bounded().await.ok()
                    } else {
                        None
                    };
                    projection_reply(&id, &requested, snapshot)
                }
            };
            if !active() {
                return None;
            }
            socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .ok()?;
        }
        None
    }

    async fn poll_replay(&self, replay: &mut Option<ActiveReplay>) -> Option<Value> {
        let current = replay.as_mut()?;
        if current.waiting {
            if current
                .ack_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                let failed = replay.take()?;
                return Some(projection_reply(&failed.id, &self.thread, None));
            }
            return None;
        }
        let read = timeout(
            POLL_LIMIT,
            self.owner
                .original_replay(&self.thread, current.progress.acked_sequence()),
        )
        .await;
        let (rows, caught_up) = match read {
            Ok(Ok(page)) => page,
            Err(_) => return None,
            Ok(Err(_)) => {
                let failed = replay.take()?;
                return Some(projection_reply(&failed.id, &self.thread, None));
            }
        };
        let marker = caught_up && current.wants_marker;
        match current.progress.stage(&rows, marker) {
            Ok(Some(frame)) => {
                current.staged_marker = marker;
                current.waiting = true;
                current.ack_deadline = Some(Instant::now() + WATCH_LIMIT);
                Some(frame)
            }
            Ok(None) => None,
            Err(ReplayError::PendingAck) => None,
            Err(_) => {
                let failed = replay.take()?;
                Some(projection_reply(&failed.id, &self.thread, None))
            }
        }
    }

    async fn poll_watch(&self, watch: &mut Option<Watch>) -> Option<Value> {
        let current = watch.as_mut()?;
        if Instant::now() >= current.deadline {
            let expired = watch.take()?;
            return Some(projection_reply(&expired.id, &self.thread, None));
        }
        if current.awaiting_ack {
            return None;
        }
        // Only the actor's durable read can establish the terminal snapshot.
        // A temporary mailbox refusal/timeout is not terminal evidence.
        let snapshot = timeout(POLL_LIMIT, self.owner.original_bounded()).await;
        match snapshot {
            Ok(Ok(BoundAcpOriginalBounded::Completed(snapshot))) => {
                if let Some(item) =
                    completed_watch_chunk(&current.id, &self.thread, *snapshot, current.marker)
                {
                    current.awaiting_ack = true;
                    current.deadline = Instant::now() + WATCH_LIMIT;
                    Some(item)
                } else {
                    let failed = watch.take()?;
                    Some(projection_reply(&failed.id, &self.thread, None))
                }
            }
            Ok(Ok(BoundAcpOriginalBounded::Interrupted)) => {
                let interrupted = watch.take()?;
                Some(projection_reply(&interrupted.id, &self.thread, None))
            }
            Ok(Ok(BoundAcpOriginalBounded::Absent | BoundAcpOriginalBounded::Pending))
            | Ok(Err(_))
            | Err(_) => None,
        }
    }
}

type PendingFind<'a> =
    Pin<Box<dyn Future<Output = (Reservation, Option<OriginalFindFrames>)> + Send + 'a>>;

fn bounded_find_frames(frames: &OriginalFindFrames) -> bool {
    // Leave headroom for the bounded request ID and the chunk envelope.
    let fits =
        |value: &Value| serde_json::to_vec(value).is_ok_and(|raw| raw.len() <= MAX_CHUNK - 1024);
    frames.provisional.as_ref().is_none_or(fits) && fits(&frames.final_value)
}

struct ActiveReplay {
    id: Value,
    progress: ThreadReplay,
    wants_marker: bool,
    staged_marker: bool,
    waiting: bool,
    ack_deadline: Option<Instant>,
}

struct Watch {
    id: Value,
    marker: bool,
    awaiting_ack: bool,
    deadline: Instant,
}

impl Watch {
    fn new(id: Value, marker: bool) -> Self {
        Self {
            id,
            marker,
            awaiting_ack: false,
            deadline: Instant::now() + WATCH_LIMIT,
        }
    }
}

struct ConfigSubscription {
    id: Value,
    awaiting_ack: bool,
}

impl ConfigSubscription {
    fn ack(&mut self) {
        if self.awaiting_ack {
            // Ready uses a live config stream. Do not send Exit or clear the
            // ID after the first snapshot's Ack.
            self.awaiting_ack = false;
        }
    }
}

fn subscription_interrupted(id: &Value) -> Value {
    json!({"_tag":"Exit","requestId":id,
        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
}

fn finish_watch(watch: &mut Option<Watch>, id: &Value, interrupt: bool) -> Option<Value> {
    let current = watch.as_ref()?;
    if &current.id != id || (!interrupt && !current.awaiting_ack) {
        return None;
    }
    *watch = None;
    Some(if interrupt {
        subscription_interrupted(id)
    } else {
        success(id, Value::Null)
    })
}

fn completed_watch_chunk(
    id: &Value,
    thread: &ThreadId,
    mut snapshot: Value,
    marker: bool,
) -> Option<Value> {
    let fields = snapshot.as_object_mut()?;
    let projection = fields.get("projection")?;
    // The pinned watermark is the max local TurnItem ordinal, not the run
    // ordinal. This verified first-turn projection carries both local rows.
    let mut latest = 0;
    for item in projection.get("turnItems")?.as_array()? {
        let ordinal = item.get("ordinal")?.as_u64()?;
        if item.get("threadId")?.as_str() != Some(thread.as_str())
            || !(1..=MAX_SEQUENCE).contains(&ordinal)
        {
            return None;
        }
        latest = latest.max(ordinal);
    }
    if fields.len() != 5
        || !fields
            .get("snapshotSequence")?
            .as_u64()
            .is_some_and(|sequence| (1..=MAX_SEQUENCE).contains(&sequence))
        || projection["thread"]["id"].as_str() != Some(thread.as_str())
        || !fields.get("hasMoreHistory")?.is_boolean()
        || !(fields.get("historyCursor")?.is_null() || fields.get("historyCursor")?.is_string())
        || latest == 0
        || fields.get("latestLocalTurnOrdinal")?.as_u64() != Some(latest)
    {
        return None;
    }
    fields.insert("kind".into(), json!("snapshot"));
    let mut items = vec![snapshot];
    if marker {
        items.push(json!({"kind":"synchronized"}));
    }
    let response = chunk(id, items);
    (serde_json::to_vec(&response).ok()?.len() <= MAX_CHUNK).then_some(response)
}

/// The frozen capture was ownership-verified at transfer. The stock wire snapshot
/// must omit the HTTP-only project identity digest; an unavailable cursor is
/// never reported as synchronized in the fallback branch.
fn frozen_shell_batch(startup: &[u8], input: &shell_stream::Input) -> Option<DormantShellStream> {
    let mut snapshot: Value = serde_json::from_slice(startup).ok()?;
    let head = snapshot["snapshotSequence"].as_u64()?;
    snapshot.as_object_mut()?.remove("projectIdentities")?;
    let mut items = match input.after_sequence {
        Some(cursor) if cursor == head => Vec::new(),
        Some(_) if input.http_snapshot_fallback => {
            return Some(DormantShellStream {
                head,
                items: vec![json!({"kind":"snapshot-required"})],
                finish_after_ack: true,
            });
        }
        _ => vec![json!({"kind":"snapshot","snapshot":snapshot})],
    };
    if input.request_completion_marker {
        items.push(json!({"kind":"synchronized"}));
    }
    Some(DormantShellStream {
        head,
        items,
        finish_after_ack: false,
    })
}

#[cfg(test)]
#[test]
fn frozen_bound_shell_only_advertises_real_startup_state() {
    let data = br#"{"snapshotSequence":4,"projectIdentities":"digest","projects":[],"threads":[],"archivedThreads":[]}"#;
    let input = |after_sequence, http_snapshot_fallback| shell_stream::Input {
        after_sequence,
        http_snapshot_fallback,
        request_completion_marker: true,
    };
    let cold = frozen_shell_batch(data, &input(None, false)).unwrap();
    assert_eq!(cold.items[0]["snapshot"]["snapshotSequence"], 4);
    assert!(cold.items[0]["snapshot"].get("projectIdentities").is_none());
    let resumed = frozen_shell_batch(data, &input(Some(4), true)).unwrap();
    assert_eq!(resumed.items, vec![json!({"kind":"synchronized"})]);
    let fallback = frozen_shell_batch(data, &input(Some(5), true)).unwrap();
    assert_eq!(fallback.items, vec![json!({"kind":"snapshot-required"})]);
    assert!(fallback.finish_after_ack);
}

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
enum GeneratedBoundStartupRead {
    Workspace(GeneratedWorkspaceRead),
    ModeLimits(GeneratedModeLimitsRequest),
    Refresh(GeneratedProviderRefreshRequest),
    OptionalUnavailable(GeneratedOptionalStartupRequest),
    UnsupportedVisit(GeneratedVisitRequest),
}

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
impl GeneratedBoundStartupRead {
    fn decode(raw: &str) -> Option<Self> {
        if let Some(request) = GeneratedWorkspaceRead::decode(raw) {
            return Some(Self::Workspace(request));
        }
        if let Some(request) = GeneratedModeLimitsRequest::decode(raw) {
            return Some(Self::ModeLimits(request));
        }
        if let Some(request) = GeneratedProviderRefreshRequest::decode(raw) {
            return Some(Self::Refresh(request));
        }
        if let Some(request) = GeneratedOptionalStartupRequest::decode(raw) {
            return Some(Self::OptionalUnavailable(request));
        }
        GeneratedVisitRequest::decode(raw).map(Self::UnsupportedVisit)
    }

    fn id(&self) -> &Value {
        match self {
            Self::Workspace(request) => request.id(),
            Self::ModeLimits(request) => request.id(),
            Self::Refresh(request) => request.id(),
            Self::OptionalUnavailable(request) => request.id(),
            Self::UnsupportedVisit(request) => request.id(),
        }
    }

    fn exit(&self, fixture: &ConfigFixture, thread: &str) -> Option<Value> {
        match self {
            Self::Workspace(request) => request.workspace_exit(fixture.workspace(), |favicon| {
                fixture.generated_favicon_exit(favicon)
            }),
            Self::ModeLimits(request) => request.exit(fixture),
            Self::Refresh(request) => request.exit(fixture),
            Self::OptionalUnavailable(request) => Some(request.unavailable_exit()),
            Self::UnsupportedVisit(request) => request.unavailable_exit(thread),
        }
    }
}

enum Frame {
    Ping,
    Shell(Value, shell_stream::Input),
    Config(Value),
    Probe(Value),
    Lifecycle(Value),
    Device(Value),
    ClientActivity(Box<ClientActivityRequest>),
    InertSidebar(Box<InertSidebarRequest>),
    Dispatch(Value, ServerCommand),
    Stop(Value, ServerCommand),
    Projection(Value, ThreadId),
    TurnItem(Value, ThreadId, String),
    Family(Value, ThreadId),
    Find(Value, crate::services::orchestration::thread_find::Request),
    FindStream(Value, crate::services::orchestration::thread_find::Request),
    SearchThreads(Value, crate::services::orchestration::decode::SearchThreads),
    Labels(
        Value,
        crate::services::orch_engine::original_thread_labels::ThreadLabels,
        Vec<String>,
    ),
    Subscribe(Value, ThreadId, bool),
    Ack(Value),
    Interrupt(Value),
}

impl Frame {
    fn request_id(&self) -> Option<&Value> {
        match self {
            Self::Config(id)
            | Self::Shell(id, _)
            | Self::Probe(id)
            | Self::Lifecycle(id)
            | Self::Device(id)
            | Self::Dispatch(id, _)
            | Self::Stop(id, _)
            | Self::Find(id, _)
            | Self::FindStream(id, _)
            | Self::SearchThreads(id, _)
            | Self::Labels(id, _, _)
            | Self::Family(id, _)
            | Self::TurnItem(id, _, _)
            | Self::Projection(id, _)
            | Self::Subscribe(id, _, _) => Some(id),
            Self::ClientActivity(request) => Some(request.id()),
            Self::InertSidebar(request) => Some(request.id()),
            Self::Ping | Self::Ack(_) | Self::Interrupt(_) => None,
        }
    }
}

#[derive(Deserialize)]
enum PingKind {
    Ping,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ping {
    #[serde(rename = "_tag")]
    _kind: PingKind,
}

#[derive(Deserialize)]
enum RequestKind {
    Request,
}

#[derive(Deserialize)]
enum ProjectionMethod {
    #[serde(rename = "orchestration.getThreadProjection")]
    GetThreadProjection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectionPayload {
    thread_id: String,
}

#[derive(Deserialize)]
enum TurnItemMethod {
    #[serde(rename = "orchestration.getTurnItem")]
    GetTurnItem,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TurnItemPayload {
    thread_id: String,
    item_id: String,
    // The pinned store keys by thread/item only; revision is a cache hint.
    #[serde(default, rename = "revision", deserialize_with = "present_revision")]
    _revision: Option<String>,
}

fn present_revision<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(value).map(Some)
}

#[derive(Deserialize)]
enum SearchThreadsMethod {
    #[serde(rename = "orchestration.searchThreads")]
    SearchThreads,
}

#[derive(Deserialize)]
enum FamilyMethod {
    #[serde(rename = "orchestration.getThreadFamily")]
    GetThreadFamily,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestFrame<T, M> {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    #[serde(rename = "tag")]
    _method: M,
    id: Value,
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
enum StopMethod {
    #[serde(rename = "orchestration.dispatchCommand")]
    Dispatch,
}

#[derive(Deserialize)]
enum StopKind {
    #[serde(rename = "thread.stop")]
    Stop,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StopPayload {
    #[serde(rename = "type")]
    _kind: StopKind,
    command_id: String,
    thread_id: String,
}

#[derive(Deserialize)]
enum SubscribeMethod {
    #[serde(rename = "orchestration.subscribeThread")]
    Subscribe,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SubscribePayload {
    thread_id: String,
    #[serde(default, deserialize_with = "present_boolean")]
    request_completion_marker: Option<bool>,
}

fn present_boolean<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(value).map(Some)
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

fn valid_scope_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.chars().any(char::is_control)
        && value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') == value
}

fn valid_request_id(id: &Value) -> bool {
    id.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || id
        .as_i64()
        .is_some_and(|number| number.unsigned_abs() <= MAX_SEQUENCE)
}

fn decode(raw: &str) -> Result<Frame, ()> {
    if raw.len() > MAX_FRAME_BYTES || !raw.trim_start().starts_with('{') {
        return Err(());
    }
    if serde_json::from_str::<Ping>(raw).is_ok() {
        return Ok(Frame::Ping);
    }
    if let Some(id) = decode_lifecycle_request(raw) {
        return Ok(Frame::Lifecycle(id));
    }
    if let Some(id) = decode_probe_request(raw) {
        return Ok(Frame::Probe(id));
    }
    if let Some(id) = decode_config_request(raw) {
        return Ok(Frame::Config(id));
    }
    if let Ok(control) = serde_json::from_str::<Control>(raw) {
        return match control {
            Control::Ack { id } if valid_request_id(&id) => Ok(Frame::Ack(id)),
            Control::Interrupt { id, interruptors }
                if interruptors.is_empty() && valid_request_id(&id) =>
            {
                Ok(Frame::Interrupt(id))
            }
            _ => Err(()),
        };
    }
    if let Some((id, request)) = completed_thread_find::decode_stream(raw) {
        return Ok(Frame::FindStream(id, request));
    }
    if let Some((id, request)) = completed_thread_find::decode(raw) {
        return Ok(Frame::Find(id, request));
    }
    if let Ok(frame) = serde_json::from_str::<RequestFrame<Value, SearchThreadsMethod>>(raw) {
        if !valid_request_id(&frame.id) {
            return Err(());
        }
        let fields = frame.payload.as_object().ok_or(())?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "query"
                    | "limit"
                    | "projectIds"
                    | "environmentLabel"
                    | "olderSettledBefore"
                    | "titlesOnly"
            )
        }) || [
            "limit",
            "projectIds",
            "environmentLabel",
            "olderSettledBefore",
            "titlesOnly",
        ]
        .iter()
        .any(|key| fields.get(*key).is_some_and(Value::is_null))
            || fields
                .get("environmentLabel")
                .is_some_and(|value| !value.is_string())
        {
            return Err(());
        }
        let request = crate::services::orchestration::decode::search_threads(&frame.payload)
            .map_err(|_| ())?;
        return Ok(Frame::SearchThreads(frame.id, request));
    }
    if let Some((id, kind, ids)) = super::thread_labels::decode(raw) {
        return valid_request_id(&id)
            .then_some(Frame::Labels(id, kind, ids))
            .ok_or(());
    }
    if let Ok(frame) = serde_json::from_str::<RequestFrame<SubscribePayload, SubscribeMethod>>(raw)
    {
        if !valid_request_id(&frame.id) || !valid_scope_id(&frame.payload.thread_id) {
            return Err(());
        }
        return Ok(Frame::Subscribe(
            frame.id,
            ThreadId::new(frame.payload.thread_id),
            frame.payload.request_completion_marker.unwrap_or(false),
        ));
    }
    if let Ok(frame) =
        serde_json::from_str::<RequestFrame<ProjectionPayload, ProjectionMethod>>(raw)
    {
        let thread = frame.payload.thread_id;
        if !valid_request_id(&frame.id) || !valid_scope_id(&thread) {
            return Err(());
        }
        return Ok(Frame::Projection(frame.id, ThreadId::new(thread)));
    }
    if let Ok(frame) = serde_json::from_str::<RequestFrame<TurnItemPayload, TurnItemMethod>>(raw) {
        let TurnItemPayload {
            thread_id, item_id, ..
        } = frame.payload;
        if !valid_request_id(&frame.id)
            || !valid_scope_id(&thread_id)
            || item_id.is_empty()
            || item_id.len() > 4096
            || crate::services::orchestration::decode::js_trim(&item_id) != item_id
            || item_id.chars().any(char::is_control)
        {
            return Err(());
        }
        return Ok(Frame::TurnItem(frame.id, ThreadId::new(thread_id), item_id));
    }
    if let Ok(frame) = serde_json::from_str::<RequestFrame<ProjectionPayload, FamilyMethod>>(raw) {
        if !valid_request_id(&frame.id) || !valid_scope_id(&frame.payload.thread_id) {
            return Err(());
        }
        return Ok(Frame::Family(
            frame.id,
            ThreadId::new(frame.payload.thread_id),
        ));
    }
    if let Ok(frame) = serde_json::from_str::<RequestFrame<StopPayload, StopMethod>>(raw) {
        let input = frame.payload;
        if !valid_request_id(&frame.id)
            || !valid_scope_id(&input.command_id)
            || !valid_scope_id(&input.thread_id)
            || input.command_id == input.thread_id
        {
            return Err(());
        }
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.stop", "commandId":input.command_id, "threadId":input.thread_id,
        }))
        .map_err(|_| ())?;
        return Ok(Frame::Stop(frame.id, command));
    }
    let (id, command) = decode_original_message_request(raw).map_err(|_| ())?;
    if !valid_request_id(&id) {
        return Err(());
    }
    if !valid_scope_id(command.command_id().as_str()) {
        return Err(());
    }
    Ok(Frame::Dispatch(id, command))
}

fn exact_command(command: &ServerCommand, thread: &ThreadId, expected: &CommandId) -> bool {
    command.command_id() == expected
        && command.thread_id() == thread
        && command.str_field("messageId").is_ok_and(|message| {
            bind_ordinary_text_dispatch(command, thread, &MessageId::new(message)).is_ok()
        })
}

fn exact_stop(command: &ServerCommand, thread: &ThreadId, expected: Option<&CommandId>) -> bool {
    command.type_tag() == "thread.stop"
        && expected == Some(command.command_id())
        && command.thread_id() == thread
}

fn dispatch_reply(id: &Value, submitted: &CommandId, sequence: Option<u64>) -> Value {
    command_reply(id, submitted, sequence, "message.dispatch")
}

fn command_reply(
    id: &Value,
    submitted: &CommandId,
    sequence: Option<u64>,
    kind: &'static str,
) -> Value {
    match sequence.filter(|sequence| (1..=MAX_SEQUENCE).contains(sequence)) {
        Some(sequence) => success(id, json!({"sequence":sequence})),
        None => failure(
            id,
            json!({
                "_tag":"OrchestrationV2DispatchCommandError",
                "commandId":submitted.as_str(),
                "commandType":kind,
                "message":if kind == "thread.stop" {
                    "The original Stop could not be confirmed."
                } else {
                    "The original dispatch could not be confirmed."
                },
            }),
        ),
    }
}

fn projection_reply(
    id: &Value,
    thread: &ThreadId,
    snapshot: Option<BoundAcpOriginalBounded>,
) -> Value {
    if let Some(BoundAcpOriginalBounded::Completed(mut snapshot)) = snapshot
        && let Some(projection) = snapshot.get_mut("projection")
        && projection["thread"]["id"].as_str() == Some(thread.as_str())
    {
        // Pinned getThreadProjection returns the bounded projection itself,
        // not snapshotSequence, historyCursor, or a stream envelope.
        return success(id, projection.take());
    }
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":thread.as_str(),
            "message":"The original thread projection is unavailable.",
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: &str = "90091bde-d616-4bd7-90cc-be6e9fb52599";
    const THREAD: &str = "dbe0b3cd-be6c-4dfb-a438-389e722de8b1";
    fn request() -> String {
        json!({
            "_tag":"Request", "id":"original-send", "tag":"orchestration.dispatchCommand",
            "headers":[], "payload":{
                "type":"message.dispatch", "commandId":CMD, "threadId":THREAD,
                "messageId":"4c83e3cf-9fcc-4d27-8aca-58ba1481d9fe", "createdBy":"user",
                "creationSource":"web", "text":"Exact synthetic prompt.", "attachments":[],
                "dispatchMode":{"type":"start_immediately"},
            },
        })
        .to_string()
    }

    #[test]
    fn stream_search_is_a_correlated_request_not_a_watch_or_unary_find() {
        let raw = r#"{"_tag":"Request","id":"find","tag":"orchestration.searchThreadStream","payload":{"threadId":"thread-bound","query":"needle"}}"#;
        let frame = decode(raw).expect("stream find frame");
        assert_eq!(frame.request_id(), Some(&json!("find")));
        assert!(
            matches!(frame, Frame::FindStream(_, request) if request.thread_id == "thread-bound")
        );
        let unary = raw.replace("searchThreadStream", "searchThread");
        assert!(matches!(decode(&unary), Ok(Frame::Find(_, _))));
    }

    #[test]
    fn subscription_only_accepts_exact_shape_and_correlated_controls() {
        let raw = json!({"_tag":"Request","id":"watch","tag":"orchestration.subscribeThread",
            "payload":{"threadId":THREAD,"requestCompletionMarker":true}})
        .to_string();
        let Frame::Subscribe(id, thread, marker) = decode(&raw).unwrap() else {
            panic!("expected exact original Subscribe");
        };
        assert_eq!(thread.as_str(), THREAD);
        assert!(marker);
        for bad in [
            raw.replace("true", "null"),
            raw.replace(r#""threadId":"#, r#""afterSequence":1,"threadId":"#),
            raw.replace(r#""threadId":"#, r#""acceptCompactIds":true,"threadId":"#),
            raw.replace(r#""threadId":"#, r#""threadId":"duplicate","threadId":"#),
            r#"{"_tag":"Ack","requestId":"watch","sequence":1}"#.into(),
            r#"{"_tag":"Interrupt","requestId":"watch","interruptors":[null]}"#.into(),
        ] {
            assert!(decode(&bad).is_err());
        }
        assert!(matches!(
            decode(r#"{"_tag":"Ack","requestId":"watch"}"#),
            Ok(Frame::Ack(_))
        ));
        assert!(matches!(
            decode(r#"{"_tag":"Interrupt","requestId":"watch","interruptors":[]}"#),
            Ok(Frame::Interrupt(_))
        ));
        let mut watch = Some(Watch::new(id.clone(), marker));
        assert!(finish_watch(&mut watch, &id, false).is_none());
        assert!(finish_watch(&mut watch, &json!("outside"), true).is_none());
        watch.as_mut().unwrap().awaiting_ack = true;
        assert!(finish_watch(&mut watch, &json!("outside"), false).is_none());
        assert_eq!(
            finish_watch(&mut watch, &id, false),
            Some(success(&id, Value::Null))
        );
        assert!(watch.is_none());
        let mut watch = Some(Watch::new(id.clone(), false));
        assert_eq!(
            finish_watch(&mut watch, &id, true).unwrap()["exit"]["cause"][0]["_tag"],
            "Interrupt"
        );
        assert!(watch.is_none());
    }

    #[test]
    fn builds_one_snapshot_chunk_only_from_exact_scoped_completed_actor_shape() {
        let id = json!("watch");
        let thread = ThreadId::new(THREAD);
        let verified = json!({
            "snapshotSequence":19, "projection":{"thread":{"id":THREAD},"turnItems":[
                {"id":"durable-prompt","threadId":THREAD,"ordinal":1},
                {"id":"durable-reply","threadId":THREAD,"ordinal":2}
            ]},
            "historyCursor":null, "hasMoreHistory":false, "latestLocalTurnOrdinal":2,
        });
        let projected = completed_watch_chunk(&id, &thread, verified.clone(), true).unwrap();
        assert_eq!(projected["requestId"], id);
        assert_eq!(projected["values"][0]["kind"], "snapshot");
        assert_eq!(projected["values"][0]["projection"], verified["projection"]);
        assert_eq!(projected["values"][0]["snapshotSequence"], 19);
        assert_eq!(projected["values"][1], json!({"kind":"synchronized"}));
        assert!(
            completed_watch_chunk(&id, &ThreadId::new("outside"), verified.clone(), false)
                .is_none()
        );
        let mut wrong_ordinal = verified.clone();
        wrong_ordinal["latestLocalTurnOrdinal"] = json!(1);
        assert!(completed_watch_chunk(&id, &thread, wrong_ordinal, false).is_none());
        let mut invalid = verified;
        invalid["snapshotSequence"] = json!(0);
        assert!(completed_watch_chunk(&id, &thread, invalid, false).is_none());
    }

    #[test]
    fn stop_is_bare_and_correlates_only_the_preissued_command_and_thread() {
        let raw = json!({"_tag":"Request","id":"stop-1","tag":"orchestration.dispatchCommand",
            "payload":{"type":"thread.stop","commandId":CMD,"threadId":THREAD}})
        .to_string();
        let Frame::Stop(id, command) = decode(&raw).unwrap() else {
            panic!("expected the bare Stop RPC");
        };
        let thread = ThreadId::new(THREAD);
        let expected = CommandId::new(CMD);
        assert!(exact_stop(&command, &thread, Some(&expected)));
        assert!(!exact_stop(&command, &thread, None));
        assert!(!exact_stop(
            &command,
            &thread,
            Some(&CommandId::new("unissued"))
        ));
        assert!(!exact_stop(
            &command,
            &ThreadId::new("foreign"),
            Some(&expected)
        ));
        assert_eq!(
            command_reply(&id, &expected, Some(19), "thread.stop"),
            success(&id, json!({"sequence":19}))
        );
        let error = command_reply(&id, &expected, None, "thread.stop");
        let payload = &error["exit"]["cause"][0]["error"];
        assert_eq!(payload["_tag"], "OrchestrationV2DispatchCommandError");
        assert_eq!(payload["commandType"], "thread.stop");
        assert_eq!(payload["commandId"], CMD);
        for extra in [
            r#""reason":"not admitted","#,
            r#""stopDelegatedTasks":false,"#,
            r#""expectedTurnId":null,"#,
            r#""commandId":"duplicate","#,
            r#""type":"thread.stop","#,
        ] {
            assert!(
                decode(&raw.replace(r#""threadId":"#, &format!("{extra}\"threadId\":"))).is_err()
            );
        }
        for bad in [
            raw.replace(THREAD, CMD),
            raw.replace(THREAD, " space"),
            raw.replace("thread.stop", "run.interrupt"),
            raw.replace(r#""id":"stop-1""#, r#""id":"first","id":"stop-1""#),
            raw.replace(r#""id":"stop-1""#, r#""id":9007199254740992"#),
        ] {
            assert!(decode(&bad).is_err());
        }
    }

    #[test]
    fn accepts_only_exact_original_request_and_ping_with_bounded_framing() {
        let raw = request();
        let Frame::Dispatch(id, command) = decode(&raw).unwrap() else {
            panic!("expected original dispatch");
        };
        assert_eq!(id, "original-send");
        let expected = CommandId::new(CMD);
        assert!(exact_command(&command, &ThreadId::new(THREAD), &expected));
        assert!(!exact_command(&command, &ThreadId::new("other"), &expected));
        assert!(!exact_command(
            &command,
            &ThreadId::new(THREAD),
            &CommandId::new("other")
        ));
        assert!(matches!(decode(r#"{"_tag":"Ping"}"#), Ok(Frame::Ping)));

        for bad in [
            raw.replace(
                r#""id":"original-send""#,
                r#""id":"first","id":"original-send""#,
            ),
            raw.replace(r#""id":"original-send""#, r#""id":9007199254740992"#),
            raw.replace(r#""text":"Exact"#, r#""text":"first","text":"Exact"#),
            raw.replace(
                r#""type":"start_immediately""#,
                r#""type":"defer_start","type":"start_immediately""#,
            ),
            raw.replace(r#""headers":[]"#, r#""headers":[],"token":"unexpected""#),
            raw.replace(r#""attachments":[]"#, r#""attachments":[],"other":null"#),
            raw.replace(
                "orchestration.dispatchCommand",
                "orchestration.getThreadProjection",
            ),
            raw.replace("message.dispatch", "thread.create"),
            format!("{}{raw}", " ".repeat(MAX_FRAME_BYTES)),
            r#"{"_tag":"Ping","extra":true}"#.into(),
            r#"{"_tag":"Ping","_tag":"Ping"}"#.into(),
        ] {
            assert!(decode(&bad).is_err());
        }
    }

    #[test]
    fn completed_thread_projection_uses_only_the_exact_pinned_unary_payload() {
        let req = json!({"_tag":"Request","id":"opened",
            "tag":"orchestration.getThreadProjection","headers":[],
            "payload":{"threadId":THREAD}
        });
        let raw = req.to_string();
        let Frame::Projection(id, thread) = decode(&raw).unwrap() else {
            panic!("expected original projection");
        };
        assert_eq!(thread.as_str(), THREAD);
        for bad in [
            raw.replace(r#""threadId":"#, r#""afterSequence":1,"threadId":"#),
            raw.replace(r#""threadId":"#, r#""threadId":"another","threadId":"#),
            raw.replace("getThreadProjection", "subscribeShell"),
            raw.replace(r#""id":"opened""#, r#""id":9007199254740992"#),
        ] {
            assert!(decode(&bad).is_err());
        }
        assert!(matches!(
            decode(&raw.replace("getThreadProjection", "subscribeThread")),
            Ok(Frame::Subscribe(_, _, false))
        ));
        let projection = json!({"thread":{"id":THREAD}});
        let snapshot = || {
            BoundAcpOriginalBounded::Completed(Box::new(json!({
                "snapshotSequence":17,"historyCursor":null,"projection":projection
            })))
        };
        assert_eq!(
            projection_reply(&id, &thread, Some(snapshot())),
            success(&id, projection.clone())
        );
        let unavailable = json!({"_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":THREAD, "message":"The original thread projection is unavailable."});
        for state in [
            None,
            Some(BoundAcpOriginalBounded::Absent),
            Some(BoundAcpOriginalBounded::Pending),
            Some(BoundAcpOriginalBounded::Interrupted),
        ] {
            assert_eq!(
                projection_reply(&id, &thread, state),
                failure(&id, unavailable.clone())
            );
        }
        let mut foreign = unavailable;
        foreign["threadId"] = json!("other");
        assert_eq!(
            projection_reply(&id, &ThreadId::new("other"), Some(snapshot())),
            failure(&id, foreign)
        );
    }

    #[test]
    fn exact_intake_refuses_other_valid_original_shapes_and_typed_errors_leak_nothing() {
        let expected = CommandId::new(CMD);
        let thread = ThreadId::new(THREAD);
        let raw = request();
        for changed in [
            raw.replace("start_immediately", "queue_after_active"),
            raw.replace("Exact synthetic prompt.", "/logout"),
            raw.replace("Exact synthetic prompt.", "   "),
            raw.replace(r#""attachments":[]"#, r#""attachments":[{}]"#),
        ] {
            let Frame::Dispatch(_, command) = decode(&changed).unwrap() else {
                panic!("expected a well-framed but unsupported command");
            };
            assert!(!exact_command(&command, &thread, &expected));
        }
        let request_id = json!("req");
        let expected_error = json!({
            "_tag":"OrchestrationV2DispatchCommandError",
            "commandId":CMD,"commandType":"message.dispatch",
            "message":"The original dispatch could not be confirmed.",
        });
        for invalid in [None, Some(0), Some(MAX_SEQUENCE + 1)] {
            assert_eq!(
                dispatch_reply(&request_id, &expected, invalid),
                failure(&request_id, expected_error.clone())
            );
        }
        assert_eq!(
            dispatch_reply(&request_id, &expected, Some(17)),
            success(&request_id, json!({"sequence":17}))
        );
    }
}
