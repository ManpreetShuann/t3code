//! Opt-in original thread.create and root-only empty launch on an authorized signed socket.
//! No ticket issuance, cookie parsing, network setup, Send, or provider boot.

// Parsed in isolation until the full launch owner and settlement are wired.
#[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
#[path = "first_message_launch.rs"]
mod first_message_launch;

#[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
#[path = "first_message_fixture_socket.rs"]
pub(in crate::auth::rpc) mod first_message_fixture_socket;

use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::{Value, json};
use t3_native_protocol::{AuthDescriptor, EnvironmentDescriptor};
use tokio::time::{MissedTickBehavior, interval, timeout_at};
use uuid::{Uuid, Variant, Version};

use super::{
    chunk, client_create_shell_stream as shell_stream, dormant_shell, failure,
    original_bound_startup::{
        ConfigFixture, decode_config_request, decode_lifecycle_request, decode_probe_request,
        probe_exit,
    },
    original_client_activity::{
        ClientActivityLeases, ClientActivityRequest, decode_client_activity_request,
    },
    original_device_startup::{DisabledDeviceSubscription, decode_device_request},
    original_inert_sidebar::{
        InertSidebarRequest, InertSidebarStreams, decode_inert_sidebar_request,
    },
    success,
};
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
use super::{
    original_bound_startup::{
        original_generated_provider_mode_limits::GeneratedModeLimitsRequest,
        original_generated_provider_refresh::GeneratedProviderRefreshRequest,
    },
    original_generated_optional_startup::GeneratedOptionalStartupRequest,
    original_generated_workspace_read::GeneratedWorkspaceRead,
};
use crate::services::orch_engine::{
    client_thread_create_intake::{ClientThreadCreateIntake, ClientThreadCreateScope},
    command::ServerCommand,
    dormant_shell_owner::{
        dormant_project_delete::{EmptyProjectDelete, EmptyProjectDeleteError},
        dormant_project_title::EmptyProjectTitleUpdate,
    },
    ids::{CommandId, ProjectId},
};

const MAX_FRAME: usize = 4 * 1024;
const MAX_SNAPSHOT: usize = 128 * 1024;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;
const PROJECT_UPDATE_LIMIT: Duration = Duration::from_secs(4);

pub(in crate::auth) struct Lane {
    intake: ClientThreadCreateIntake,
    startup: Option<Box<(EnvironmentDescriptor, SocketAddr)>>,
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    startup_catalog: Option<Box<super::original_bound_startup::SyntheticCatalogRegistration>>,
}

impl Lane {
    pub(in crate::auth) fn new(intake: ClientThreadCreateIntake) -> Self {
        Self {
            intake,
            startup: None,
            #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
            startup_catalog: None,
        }
    }

    pub(in crate::auth) fn with_startup(
        mut self,
        environment: EnvironmentDescriptor,
        bind: SocketAddr,
    ) -> Self {
        self.startup = Some(Box::new((environment, bind)));
        self
    }

    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    pub(in crate::auth) fn with_synthetic_catalog(
        mut self,
        catalog: super::original_bound_startup::SyntheticCatalogRegistration,
    ) -> Self {
        self.startup_catalog = Some(Box::new(catalog));
        self
    }

    pub(in crate::auth) fn scope(&self) -> &ClientThreadCreateScope {
        self.intake.scope()
    }

    pub(in crate::auth) async fn original_projects(
        &self,
        expiry: Instant,
    ) -> crate::services::orchestration::db::Stored<
        crate::services::orch_engine::bound_acp_original_projects::BoundAcpOriginalProjectSnapshot,
    > {
        self.intake.original_projects(expiry).await
    }

    /// The HTTP caller must first establish live owner and operate scope.
    pub(in crate::auth) async fn delete_project(
        &self,
        project: ProjectId,
        command: CommandId,
        expiry: Instant,
    ) -> Result<EmptyProjectDelete, EmptyProjectDeleteError> {
        if project != self.scope().project {
            return Err(EmptyProjectDeleteError::Refused);
        }
        self.intake.delete_project(project, command, expiry).await
    }

    /// The HTTP caller supplies a live-owner check for the serialized writer.
    pub(in crate::auth) async fn update_project_title(
        &self,
        project: ProjectId,
        command: CommandId,
        title: String,
        expiry: Instant,
        live: Box<dyn FnOnce() -> bool + Send>,
    ) -> crate::services::orchestration::db::Stored<EmptyProjectTitleUpdate> {
        self.intake
            .update_project_title(project, command, title, expiry, live)
            .await
    }

    /// Called only after validating the original HTTP protocol and session.
    /// This is the actual HTTP shell shape, including its identity digest.
    pub(in crate::auth) async fn snapshot(
        &self,
        expiry: Instant,
        is_live: impl Fn() -> bool,
    ) -> Option<Value> {
        self.read_snapshot(expiry, &is_live).await
    }

    async fn read_snapshot(&self, expiry: Instant, is_live: &impl Fn() -> bool) -> Option<Value> {
        if !active(expiry, is_live) {
            return None;
        }
        let snapshot = self.intake.snapshot(expiry).await.ok()?;
        if !active(expiry, is_live) {
            return None;
        }
        let scope = self.scope();
        let projects = snapshot["projects"].as_array()?;
        let threads = snapshot["threads"].as_array()?;
        let scoped = match projects.as_slice() {
            [project] if project["id"] == scope.project.as_str() => {
                threads.is_empty()
                    || matches!(threads.as_slice(), [thread]
                        if thread["id"] == scope.thread.as_str()
                            && thread["projectId"] == scope.project.as_str())
            }
            // Only this same actor's SQLite projector produces an empty
            // project array after proving the exact owner tombstone.
            [] => threads.is_empty(),
            _ => false,
        };
        if !(scoped
            && snapshot["archivedThreads"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && valid_sequence(snapshot["snapshotSequence"].as_u64()?)
            && serde_json::to_vec(&snapshot).ok()?.len() <= MAX_SNAPSHOT)
        {
            return None;
        }
        Some(snapshot)
    }

    /// The caller proves exact currently live signed read+operate scope,
    /// both before the upgrade and each time this callback is consulted.
    pub(in crate::auth) async fn serve(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        is_live: impl Fn() -> bool + Clone + Send + Sync + 'static,
        config_auth: impl Fn() -> Option<AuthDescriptor>,
    ) -> Option<&'static str> {
        timeout_at(
            expiry.into(),
            self.run(socket, expiry, &is_live, config_auth),
        )
        .await
        .ok()
        .flatten()
    }

    async fn run(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        is_live: &(impl Fn() -> bool + Clone + Send + Sync + 'static),
        config_auth: impl Fn() -> Option<AuthDescriptor>,
    ) -> Option<&'static str> {
        let mut pending: Option<Value> = None;
        let mut config: Option<Value> = None;
        let mut lifecycle = Vec::new();
        let mut device: Option<DisabledDeviceSubscription> = None;
        let mut activity = ClientActivityLeases::default();
        let mut sidebar = InertSidebarStreams::default();
        let mut proved_workspace: Option<String> = None;
        #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
        let mut generated_config: Option<ConfigFixture> = None;
        let mut shell: Option<shell_stream::Subscription> = None;
        let mut poll = interval(Duration::from_millis(100));
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        while active(expiry, is_live) {
            let cursor = shell
                .as_ref()
                .and_then(shell_stream::Subscription::poll_cursor);
            let message = tokio::select! {
                message = socket.recv() => message,
                _ = poll.tick(), if cursor.is_some() => {
                    if !active(expiry, is_live) {
                        return None;
                    }
                    let cursor = cursor?;
                    let batch = self.intake.shell_stream_deltas(expiry, cursor).await;
                    if !active(expiry, is_live) {
                        return None;
                    }
                    let subscription = shell.as_mut()?;
                    let reply = match batch.ok().and_then(|batch| subscription.apply_live(batch).ok()) {
                        Some(reply) => reply,
                        None => {
                            let reply = shell_stream::unavailable(subscription.id());
                            shell = None;
                            Some(reply)
                        }
                    };
                    if let Some(reply) = reply {
                        socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                    }
                    continue;
                }
            };
            let Some(Ok(message)) = message else {
                return None;
            };
            if !active(expiry, is_live) {
                return None;
            }
            let frame = match message {
                Message::Text(raw) => {
                    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
                    if let Some(request) = GeneratedCreateStartupRead::decode(raw.as_str()) {
                        if config.is_none()
                            || self.startup_catalog.is_none()
                            || pending.as_ref() == Some(request.id())
                            || config.as_ref() == Some(request.id())
                            || lifecycle.contains(request.id())
                            || sidebar.is_active(request.id())
                            || device
                                .as_ref()
                                .is_some_and(|stream| stream.id() == request.id())
                            || shell
                                .as_ref()
                                .is_some_and(|stream| stream.id() == request.id())
                        {
                            return Some("Generated workspace read is not authorized");
                        }
                        let Some(fixture) = generated_config
                            .as_ref()
                            .filter(|fixture| fixture.has_live_synthetic_catalog())
                        else {
                            return Some("Generated workspace read is not authorized");
                        };
                        let reply = request.exit(fixture)?;
                        if !active(expiry, is_live) {
                            return None;
                        }
                        socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .ok()?;
                        continue;
                    }
                    if let Some(id) = decode_config_request(raw.as_str()) {
                        Frame::Config(id)
                    } else if let Some(id) = decode_lifecycle_request(raw.as_str()) {
                        Frame::Lifecycle(id)
                    } else if self.startup.is_some()
                        && let Some(request) = decode_inert_sidebar_request(raw.as_str())
                    {
                        Frame::InertSidebar(Box::new(request))
                    } else if self.startup.is_some()
                        && let Some(request) = decode_client_activity_request(raw.as_str())
                    {
                        Frame::ClientActivity(Box::new(request))
                    } else if self.startup.is_some()
                        && let Some(id) = decode_device_request(raw.as_str())
                    {
                        Frame::Device(id)
                    } else if let Some(id) = decode_probe_request(raw.as_str()) {
                        Frame::Probe(id)
                    } else if let Some((id, input)) = self
                        .startup
                        .as_ref()
                        .and_then(|_| shell_stream::decode(raw.as_str()))
                    {
                        Frame::StreamingShell(id, input)
                    } else if let Some(frame) = decode(raw.as_str()) {
                        frame
                    } else {
                        return Some("Unsupported or malformed client thread-create frame");
                    }
                }
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => return None,
                Message::Binary(_) => return Some("Expected a JSON RPC text frame"),
            };
            let initial_id = match &frame {
                Frame::Create(id, _)
                | Frame::Launch(id, _)
                | Frame::Labels(id, _, _)
                | Frame::Snapshot(id, _)
                | Frame::StreamingShell(id, _)
                | Frame::Config(id)
                | Frame::Probe(id)
                | Frame::Lifecycle(id)
                | Frame::Device(id)
                | Frame::ProjectTitle(id, _) => Some(id),
                Frame::ClientActivity(request) => Some(request.id()),
                Frame::InertSidebar(request) => Some(request.id()),
                _ => None,
            };
            if initial_id.is_some_and(|id| {
                pending.as_ref() == Some(id)
                    || config.as_ref() == Some(id)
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
                    let Some((environment, bind)) = self.startup.as_deref() else {
                        return Some("Unsupported or malformed client thread-create frame");
                    };
                    if config.is_some() {
                        return Some("A config subscription is already active");
                    }
                    let snapshot = self.read_snapshot(expiry, is_live).await?;
                    let [project] = snapshot["projects"].as_array()?.as_slice() else {
                        return Some("Generated server config is unavailable");
                    };
                    let Some(fixture) = project["workspaceRoot"].as_str().and_then(|workspace| {
                        ConfigFixture::from_generated_workspace(
                            environment.clone(),
                            *bind,
                            workspace,
                        )
                    }) else {
                        return Some("Generated server config is unavailable");
                    };
                    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
                    let fixture = match self.startup_catalog.as_deref() {
                        Some(catalog)
                            if project["id"].as_str() == Some(self.scope().project.as_str()) =>
                        {
                            fixture.with_synthetic_catalog(
                                *bind,
                                self.scope().project.as_str(),
                                catalog.clone(),
                            )?
                        }
                        Some(_) => return Some("Generated server config is unavailable"),
                        None => fixture,
                    };
                    let Some(reply) = fixture.snapshot_chunk(&id, config_auth()?) else {
                        return Some("Generated server config is unavailable");
                    };
                    config = Some(id);
                    proved_workspace = project["workspaceRoot"].as_str().map(str::to_owned);
                    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
                    if fixture.has_live_synthetic_catalog() {
                        generated_config = Some(fixture);
                    }
                    reply
                }
                Frame::InertSidebar(request) => {
                    sidebar.start(*request, proved_workspace.as_deref()?)?
                }
                Frame::ClientActivity(request) => {
                    let (environment, _) = self.startup.as_deref()?;
                    activity.report(
                        *request,
                        &environment.environment_id,
                        Some(self.scope().instance.as_str()),
                        proved_workspace.as_deref(),
                        None,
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
                    let Some((environment, bind)) = self.startup.as_deref() else {
                        return Some("Unsupported or malformed client thread-create frame");
                    };
                    if lifecycle.len() >= super::MAX_LIFECYCLE_SUBSCRIPTIONS {
                        return Some("Too many lifecycle subscriptions");
                    }
                    let Ok(projects) = self.original_projects(expiry).await else {
                        return Some("Generated project welcome is unavailable");
                    };
                    if !active(expiry, is_live)
                        || projects.project_id() != self.scope().project.as_str()
                    {
                        return None;
                    }
                    let Some(reply) = ConfigFixture::generated_lifecycle_chunk(
                        &id,
                        environment.clone(),
                        *bind,
                        &projects,
                        config_auth()?,
                    ) else {
                        return Some("Generated project welcome is unavailable");
                    };
                    lifecycle.push(id);
                    reply
                }
                Frame::ProjectTitle(id, input) => {
                    self.mutate_project_title(&id, input, expiry, is_live)
                        .await?
                }
                Frame::Create(id, command) => self.admit(&id, command, expiry, is_live).await?,
                Frame::Launch(id, input) => self.launch(&id, &input, expiry, is_live).await?,
                Frame::Labels(id, kind, ids) => {
                    if self.startup.is_none() {
                        return Some("Unsupported or malformed client thread-create frame");
                    }
                    if !active(expiry, is_live) {
                        return None;
                    }
                    let result = self.intake.original_labels(kind, ids, expiry).await;
                    super::thread_labels::reply(&id, result)
                }
                Frame::StreamingShell(id, input) => {
                    if shell.is_some() {
                        shell_stream::unavailable(&id)
                    } else {
                        let batch = self
                            .intake
                            .initial_shell_stream(
                                expiry,
                                input.after_sequence,
                                input.http_snapshot_fallback,
                                input.request_completion_marker,
                            )
                            .await;
                        if !active(expiry, is_live) {
                            return None;
                        }
                        match batch.ok().and_then(|batch| {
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
                Frame::Snapshot(id, _) if self.startup.is_some() => shell_stream::unavailable(&id),
                Frame::Snapshot(id, marker) => {
                    let snapshot = if pending.is_none() {
                        self.read_snapshot(expiry, is_live).await
                    } else {
                        None
                    };
                    match snapshot.and_then(|snapshot| snapshot_chunk(&id, snapshot, marker)) {
                        Some(reply) => {
                            pending = Some(id);
                            reply
                        }
                        None => snapshot_error(&id),
                    }
                }
                Frame::Ack(id) if device.as_ref().is_some_and(|stream| stream.ack(&id)) => continue,
                Frame::Ack(id) if sidebar.ack(&id) => continue,
                Frame::Ack(id) if lifecycle.contains(&id) => continue,
                Frame::Interrupt(id)
                    if device.as_ref().is_some_and(|stream| stream.id() == &id) =>
                {
                    device.take()?.interrupt(&id)?
                }
                Frame::Interrupt(id) if sidebar.is_active(&id) => sidebar.interrupt(&id)?,
                Frame::Interrupt(id) if lifecycle.contains(&id) => {
                    lifecycle.retain(|pending| pending != &id);
                    json!({"_tag":"Exit","requestId":id,
                        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
                }
                // Acknowledging the snapshot does not complete this stream.
                Frame::Ack(id) if config.as_ref() == Some(&id) => continue,
                Frame::Interrupt(id) if config.as_ref() == Some(&id) => {
                    config = None;
                    json!({"_tag":"Exit","requestId":id,
                        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
                }
                Frame::Ack(id) if pending.as_ref() == Some(&id) => {
                    pending = None;
                    // This lane is one-shot. Do not pretend to supply live
                    // shell deltas on a ledger potentially handed off.
                    success(&id, Value::Null)
                }
                Frame::Interrupt(id) if pending.as_ref() == Some(&id) => {
                    pending = None;
                    json!({"_tag":"Exit","requestId":id,
                        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
                }
                Frame::Ack(id) => {
                    let Some(reply) = shell_stream::ack(&mut shell, &id) else {
                        continue;
                    };
                    reply
                }
                Frame::Interrupt(id) => {
                    let Some(reply) = shell_stream::interrupt(&mut shell, &id) else {
                        continue;
                    };
                    reply
                }
            };
            if !active(expiry, is_live) {
                return None;
            }
            socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .ok()?;
        }
        None
    }

    async fn mutate_project_title<L>(
        &self,
        id: &Value,
        input: ProjectTitlePayload,
        expiry: Instant,
        is_live: &L,
    ) -> Option<Value>
    where
        L: Fn() -> bool + Clone + Send + Sync + 'static,
    {
        if !active(expiry, is_live) {
            return None;
        }
        let rejection = project_title_error(id, &input.command_id);
        let scope = self.scope();
        if self.startup.is_none()
            || input.project_id != scope.project
            || input.command_id == scope.command
            || input.command_id == scope.launch_command
            || !canonical_project_update_command(&input.command_id)
        {
            return Some(rejection);
        }
        let live = L::clone(is_live);
        let deadline = expiry.min(Instant::now() + PROJECT_UPDATE_LIMIT);
        let result = self
            .update_project_title(
                input.project_id,
                input.command_id,
                input.title,
                deadline,
                Box::new(live),
            )
            .await;
        if !active(expiry, is_live) {
            return None;
        }
        Some(match result {
            Ok(receipt) => success(id, receipt.project),
            Err(_) => rejection,
        })
    }

    async fn admit(
        &self,
        id: &Value,
        command: ServerCommand,
        expiry: Instant,
        is_live: &impl Fn() -> bool,
    ) -> Option<Value> {
        if !active(expiry, is_live) {
            return None;
        }
        let command_id = command.command_id().clone();
        let scope = self.scope();
        let sequence = if command_id == scope.command
            && command.thread_id() == &scope.thread
            && command.field("projectId").and_then(Value::as_str) == Some(scope.project.as_str())
        {
            self.intake.admit(command, expiry).await.ok()
        } else {
            None
        };
        if !active(expiry, is_live) {
            return None;
        }
        Some(
            match sequence.filter(|sequence| valid_sequence(*sequence)) {
                Some(value) => success(id, json!({"sequence":value})),
                None => failure(
                    id,
                    json!({
                        "_tag":"OrchestrationV2DispatchCommandError",
                        "commandId":command_id.as_str(),
                        "commandType":"thread.create",
                        "message":"The thread could not be created in this disposable project.",
                    }),
                ),
            },
        )
    }
    async fn launch(
        &self,
        id: &Value,
        input: &LaunchPayload,
        expiry: Instant,
        is_live: &impl Fn() -> bool,
    ) -> Option<Value> {
        if !active(expiry, is_live) {
            return None;
        }
        let result = match input.command(self.scope()) {
            Some(command) => self.intake.launch(command, expiry).await.ok(),
            None => None,
        };
        if !active(expiry, is_live) {
            return None;
        }
        Some(
            match result.filter(|value| {
                serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_SNAPSHOT)
            }) {
                Some(value) => success(id, value),
                None => failure(
                    id,
                    json!({
                        "_tag":"OrchestrationV2ThreadLaunchError",
                        "commandId": input.command_id,
                        "projectId": input.project_id,
                        "message":"Only root launches without an initial message are available for the offered thread.",
                    }),
                ),
            },
        )
    }
}

fn active(expiry: Instant, is_live: &impl Fn() -> bool) -> bool {
    Instant::now() < expiry && is_live()
}

fn snapshot_chunk(id: &Value, mut snapshot: Value, marker: bool) -> Option<Value> {
    // projectIdentities belongs only on the HTTP schema.
    snapshot.as_object_mut()?.remove("projectIdentities");
    let mut items = vec![json!({"kind":"snapshot","snapshot":snapshot})];
    if marker {
        items.push(json!({"kind":"synchronized"}));
    }
    let response = chunk(id, items);
    (serde_json::to_vec(&response).ok()?.len() <= MAX_SNAPSHOT).then_some(response)
}

fn snapshot_error(id: &Value) -> Value {
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2GetShellSnapshotError",
            "message":"The disposable client-create catalog snapshot is unavailable.",
        }),
    )
}

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
enum GeneratedCreateStartupRead {
    Workspace(GeneratedWorkspaceRead),
    ModeLimits(GeneratedModeLimitsRequest),
    Refresh(GeneratedProviderRefreshRequest),
    OptionalUnavailable(GeneratedOptionalStartupRequest),
}

#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
impl GeneratedCreateStartupRead {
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
        GeneratedOptionalStartupRequest::decode(raw).map(Self::OptionalUnavailable)
    }

    fn id(&self) -> &Value {
        match self {
            Self::Workspace(request) => request.id(),
            Self::ModeLimits(request) => request.id(),
            Self::Refresh(request) => request.id(),
            Self::OptionalUnavailable(request) => request.id(),
        }
    }

    fn exit(&self, fixture: &ConfigFixture) -> Option<Value> {
        match self {
            Self::Workspace(request) => request.workspace_exit(fixture.workspace(), |favicon| {
                fixture.generated_favicon_exit(favicon)
            }),
            Self::ModeLimits(request) => request.exit(fixture),
            Self::Refresh(request) => request.exit(fixture),
            Self::OptionalUnavailable(request) => Some(request.unavailable_exit()),
        }
    }
}

enum Frame {
    Ping,
    Config(Value),
    Probe(Value),
    Lifecycle(Value),
    Device(Value),
    ClientActivity(Box<ClientActivityRequest>),
    InertSidebar(Box<InertSidebarRequest>),
    Create(Value, ServerCommand),
    Launch(Value, Box<LaunchPayload>),
    ProjectTitle(Value, ProjectTitlePayload),
    Snapshot(Value, bool),
    StreamingShell(Value, shell_stream::Input),
    Labels(
        Value,
        crate::services::orch_engine::original_thread_labels::ThreadLabels,
        Vec<String>,
    ),
    Ack(Value),
    Interrupt(Value),
}

#[derive(Deserialize)]
#[serde(tag = "_tag", deny_unknown_fields)]
enum Control {
    Ping,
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

#[derive(Deserialize)]
enum RequestTag {
    Request,
}

#[derive(Deserialize)]
enum ShellMethod {
    #[serde(rename = "orchestration.subscribeShell")]
    Subscribe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellRequest {
    #[serde(rename = "_tag")]
    _kind: RequestTag,
    id: Value,
    #[serde(rename = "tag")]
    _method: ShellMethod,
    payload: ShellPayload,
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ShellPayload {
    #[serde(default)]
    request_completion_marker: bool,
}

#[derive(Deserialize)]
enum ProjectTitleMethod {
    #[serde(rename = "projects.mutate")]
    Mutate,
}

#[derive(Deserialize)]
enum ProjectTitleKind {
    #[serde(rename = "project.update")]
    Update,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectTitleRequest {
    #[serde(rename = "_tag")]
    _kind: RequestTag,
    id: Value,
    #[serde(rename = "tag")]
    _method: ProjectTitleMethod,
    payload: ProjectTitlePayload,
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectTitlePayload {
    #[serde(rename = "type")]
    _kind: ProjectTitleKind,
    command_id: CommandId,
    project_id: ProjectId,
    title: String,
}

fn canonical_project_update_command(command: &CommandId) -> bool {
    let text = command.as_str();
    text.len() == 36
        && Uuid::parse_str(text).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.to_string() == text
        })
}

fn project_title_error(id: &Value, command: &CommandId) -> Value {
    failure(
        id,
        json!({
            "_tag":"ProjectMutationError",
            "commandId":command.as_str(),
            "message":"The title could not be updated for the offered disposable project.",
        }),
    )
}

#[derive(Deserialize)]
enum LaunchMethod {
    #[serde(rename = "orchestration.launchThread")]
    Launch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchRequest {
    #[serde(rename = "_tag")]
    _kind: RequestTag,
    id: Value,
    #[serde(rename = "tag")]
    _method: LaunchMethod,
    payload: LaunchPayload,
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LaunchPayload {
    command_id: String,
    creation_source: Option<String>,
    thread_id: Option<String>,
    project_id: String,
    title: String,
    model_selection: LaunchModel,
    runtime_mode: String,
    interaction_mode: String,
    workspace_strategy: LaunchWorkspace,
    #[serde(default)]
    reuse_existing_thread: bool,
    #[serde(default)]
    generate_title: bool,
    #[serde(default, deserialize_with = "present")]
    initial_message: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LaunchModel {
    instance_id: Option<String>,
    provider: Option<String>,
    model: String,
    #[serde(default, deserialize_with = "present")]
    options: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum LaunchWorkspace {
    #[serde(rename = "root")]
    Root {
        #[serde(default, deserialize_with = "present")]
        branch: bool,
    },
    #[serde(rename = "existing_worktree")]
    ExistingWorktree {
        #[serde(rename = "worktreePath")]
        _path: String,
        #[serde(rename = "branch")]
        _branch: Option<String>,
    },
    #[serde(rename = "worktree")]
    Worktree {
        #[serde(rename = "baseRef")]
        _base: String,
        #[serde(rename = "branch")]
        _branch: Option<String>,
        #[serde(rename = "startFromOrigin")]
        _start_from_origin: Option<bool>,
        #[serde(rename = "repositories")]
        _repositories: Option<Vec<serde::de::IgnoredAny>>,
    },
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}

impl LaunchPayload {
    fn command(&self, scope: &ClientThreadCreateScope) -> Option<ServerCommand> {
        let instance_id = self
            .model_selection
            .instance_id
            .as_deref()
            .or(self.model_selection.provider.as_deref())?;
        let source = self.creation_source.as_deref().unwrap_or("web");
        if self.command_id != scope.launch_command.as_str()
            || self.thread_id.as_deref() != Some(scope.thread.as_str())
            || self.project_id != scope.project.as_str()
            || self.initial_message
            || self.generate_title
            || self.reuse_existing_thread
            || self.model_selection.options
            || instance_id != scope.instance.as_str()
            || self.model_selection.model != scope.model
            || self.runtime_mode != "approval-required"
            || !matches!(source, "web" | "mobile")
            || !matches!(self.interaction_mode.as_str(), "default" | "plan")
            || !matches!(
                self.workspace_strategy,
                LaunchWorkspace::Root { branch: false }
            )
        {
            return None;
        }
        ServerCommand::decode_client(&json!({
            "type":"thread.create",
            "commandId": self.command_id,
            "threadId": scope.thread,
            "projectId": self.project_id,
            "title": self.title,
            "createdBy":"user",
            "creationSource": source,
            "modelSelection":{"instanceId":instance_id,"model":self.model_selection.model},
            "runtimeMode":self.runtime_mode,
            "interactionMode":self.interaction_mode,
            "branch":null,
            "worktreePath":null,
        }))
        .ok()
    }
}

fn valid_id(id: &Value) -> bool {
    id.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || id
        .as_i64()
        .is_some_and(|number| number.unsigned_abs() <= MAX_SEQUENCE)
}

fn valid_sequence(sequence: u64) -> bool {
    (1..=MAX_SEQUENCE).contains(&sequence)
}

fn decode(raw: &str) -> Option<Frame> {
    if raw.len() > MAX_FRAME || !raw.trim_start().starts_with('{') {
        return None;
    }
    if let Ok(control) = serde_json::from_str::<Control>(raw) {
        return match control {
            Control::Ping => Some(Frame::Ping),
            Control::Ack { id } if valid_id(&id) => Some(Frame::Ack(id)),
            Control::Interrupt { id, interruptors } if valid_id(&id) && interruptors.is_empty() => {
                Some(Frame::Interrupt(id))
            }
            _ => None,
        };
    }
    if let Some((id, kind, ids)) = super::thread_labels::decode(raw) {
        return valid_id(&id).then_some(Frame::Labels(id, kind, ids));
    }
    if let Ok(shell) = serde_json::from_str::<ShellRequest>(raw) {
        return valid_id(&shell.id).then_some(Frame::Snapshot(
            shell.id,
            shell.payload.request_completion_marker,
        ));
    }
    if let Ok(request) = serde_json::from_str::<ProjectTitleRequest>(raw) {
        return valid_id(&request.id).then_some(Frame::ProjectTitle(request.id, request.payload));
    }
    if let Ok(launch) = serde_json::from_str::<LaunchRequest>(raw) {
        return valid_id(&launch.id).then_some(Frame::Launch(launch.id, Box::new(launch.payload)));
    }
    let (id, command) = dormant_shell::decode_client_create(raw).ok()?;
    Some(Frame::Create(id, command))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn create(scope: &ClientThreadCreateScope) -> Value {
        json!({
            "_tag":"Request","id":3,"tag":"orchestration.dispatchCommand","headers":[],
            "payload":{"type":"thread.create","commandId":scope.command,"projectId":scope.project,
                "threadId":scope.thread,"title":"Client-created","createdBy":"user",
                "creationSource":"web","runtimeMode":"approval-required",
                "interactionMode":"default","branch":null,"worktreePath":null,
                "modelSelection":{"instanceId":scope.instance,"model":scope.model}}
        })
    }

    #[test]
    fn project_title_wire_requires_only_the_original_title_update_fields() {
        const COMMAND: &str = "0f2a561c-66c0-49db-8baa-02d5c79fe8bb";
        let raw = format!(
            r#"{{"_tag":"Request","id":"title","tag":"projects.mutate","headers":[],
            "payload":{{"type":"project.update","commandId":"{COMMAND}","projectId":"owned","title":"New title"}}}}"#
        );
        let Some(Frame::ProjectTitle(id, input)) = decode(&raw) else {
            panic!("expected only a typed project title request");
        };
        assert_eq!(id, "title");
        assert_eq!(input.project_id.as_str(), "owned");
        assert_eq!(input.title, "New title");
        assert!(canonical_project_update_command(&input.command_id));
        assert_eq!(
            project_title_error(&id, &input.command_id)["exit"]["cause"][0]["error"]["commandId"],
            COMMAND
        );
        for changed in [
            raw.replace("project.update", "project.create"),
            raw.replace("project.update", "project.delete"),
            raw.replace(
                r#""title":"New title""#,
                r#""title":"old","title":"duplicate""#,
            ),
            raw.replace(
                r#""title":"New title""#,
                r#""title":"New title","scripts":[]"#,
            ),
            raw.replace(
                r#""title":"New title""#,
                r#""title":"New title","workspaceRoot":"/not-owned""#,
            ),
            raw.replace(r#","title":"New title""#, ""),
            raw.replace(r#""title":"New title""#, r#""title":null"#),
        ] {
            assert!(decode(&changed).is_none(), "{changed}");
        }
        let uppercase = raw.replace(COMMAND, &COMMAND.to_ascii_uppercase());
        let Some(Frame::ProjectTitle(_, input)) = decode(&uppercase) else {
            panic!("noncanonical domain IDs are refused by the handler");
        };
        assert!(!canonical_project_update_command(&input.command_id));
    }

    #[test]
    fn client_create_wire_refuses_send_launch_duplicate_fields_and_snapshot_resume() {
        let (intake, _actor) = ClientThreadCreateIntake::new().unwrap();
        let good = create(intake.scope());
        let wire = good.to_string();
        assert!(matches!(decode(&wire), Some(Frame::Create(id, _)) if id == 3));
        assert!(decode(&wire.replacen("\"id\":3", "\"id\":3,\"id\":4", 1)).is_none());
        assert!(
            decode(&wire.replacen("\"branch\":null", "\"branch\":null,\"branch\":null", 1))
                .is_none()
        );
        for kind in [
            "message.dispatch",
            "thread.launch",
            "launchThread",
            "thread.metadata.update",
        ] {
            let mut foreign = good.clone();
            foreign["payload"]["type"] = json!(kind);
            assert!(decode(&foreign.to_string()).is_none());
        }
        assert!(decode(r#"{"_tag":"Request","tag":"orchestration.subscribeShell","id":5,"payload":{"afterSequence":1}}"#).is_none());
        assert!(matches!(
            decode(r#"{"_tag":"Request","tag":"orchestration.subscribeShell","id":5,"payload":{"requestCompletionMarker":true}}"#),
            Some(Frame::Snapshot(id, true)) if id == 5
        ));
    }

    #[tokio::test]
    async fn client_create_lane_observes_exact_snapshot_and_original_receipts() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        let lane = Lane::new(intake);
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            assert!(lane.snapshot(expiry, || false).await.is_none());
            let before = lane.snapshot(expiry, || true).await.unwrap();
            assert_eq!(before["threads"], json!([]));
            let wire = create(lane.scope()).to_string();
            let request = || match decode(&wire).unwrap() {
                Frame::Create(id, command) => (id, command),
                _ => panic!("required original Create"),
            };
            let (id, command) = request();
            assert!(lane.admit(&id, command, expiry, &|| false).await.is_none());
            assert_eq!(lane.snapshot(expiry, || true).await.unwrap(), before);
            let (id, command) = request();
            let accepted = lane.admit(&id, command, expiry, &|| true).await.unwrap();
            let (id, command) = request();
            assert_eq!(
                accepted,
                lane.admit(&id, command, expiry, &|| true).await.unwrap()
            );
            let snapshot = lane.snapshot(expiry, || true).await.unwrap();
            assert_eq!(snapshot["threads"][0]["id"], lane.scope().thread.as_str());
            assert_eq!(
                snapshot["snapshotSequence"],
                accepted["exit"]["value"]["sequence"]
            );
            let frame = snapshot_chunk(&id, snapshot, true).unwrap();
            assert_eq!(frame["values"][0]["kind"], "snapshot");
            assert!(
                frame["values"][0]["snapshot"]
                    .get("projectIdentities")
                    .is_none()
            );
            assert_eq!(frame["values"][1]["kind"], "synchronized");
            drop(lane);
        });
    }
    fn root_launch(scope: &ClientThreadCreateScope) -> Value {
        json!({
            "_tag":"Request","id":6,"tag":"orchestration.launchThread","headers":[],
            "payload":{
                "commandId":scope.launch_command, "projectId":scope.project, "threadId":scope.thread,
                "title":"Root launch", "modelSelection":{"instanceId":scope.instance,"model":scope.model},
                "runtimeMode":"approval-required","interactionMode":"default","workspaceStrategy":{"type":"root"},
            }
        })
    }

    #[tokio::test]
    async fn original_empty_root_launch_reads_real_projection_and_replays_only_its_own_receipt() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        let supervisor = crate::services::orch_engine::client_thread_create_intake::ClientThreadCreateSupervisor::new(intake.clone());
        let lane = Lane::new(intake);
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            let pristine = lane.snapshot(expiry, || true).await.unwrap();
            let wire = root_launch(lane.scope());
            let decode_launch = |frame: &Value| match decode(&frame.to_string()).unwrap() {
                Frame::Launch(id, input) => (id, input),
                _ => panic!("expected original launch"),
            };
            // Even a canonical first-prompt request must not leave a half-created thread.
            for (field, value) in [
                ("initialMessage", json!({"text":"hi","attachments":[]})),
                ("generateTitle", json!(true)),
                ("reuseExistingThread", json!(true)),
                ("workspaceStrategy", json!({"type":"root","branch":"other"})),
                (
                    "workspaceStrategy",
                    json!({"type":"worktree","baseRef":"main"}),
                ),
                ("commandId", json!(lane.scope().command)),
            ] {
                let mut invalid = wire.clone();
                invalid["payload"][field] = value;
                let (id, input) = decode_launch(&invalid);
                let result = lane.launch(&id, &input, expiry, &|| true).await.unwrap();
                assert_eq!(
                    result["exit"]["cause"][0]["error"]["_tag"],
                    "OrchestrationV2ThreadLaunchError"
                );
            }
            assert_eq!(lane.snapshot(expiry, || true).await.unwrap(), pristine);
            let (id, input) = decode_launch(&wire);
            assert!(lane.launch(&id, &input, expiry, &|| false).await.is_none());
            assert_eq!(lane.snapshot(expiry, || true).await.unwrap(), pristine);

            let first = lane.launch(&id, &input, expiry, &|| true).await.unwrap();
            let result = &first["exit"]["value"];
            assert_eq!(result["resumed"], false);
            assert_eq!(result["threadId"], lane.scope().thread.as_str());
            assert_eq!(result["projection"]["thread"]["title"], "Root launch");
            assert_eq!(result["projection"]["messages"], json!([]));
            assert_eq!(result["projection"]["runs"], json!([]));
            assert!(result.get("sequence").is_none());
            let second = lane.launch(&id, &input, expiry, &|| true).await.unwrap();
            assert_eq!(second["exit"]["value"]["resumed"], true);
            assert_eq!(second["exit"]["value"]["projection"], result["projection"]);

            let mut altered = wire.clone();
            altered["payload"]["title"] = json!("Changed title");
            let (id, altered) = decode_launch(&altered);
            let failure = lane.launch(&id, &altered, expiry, &|| true).await.unwrap();
            assert_eq!(failure["exit"]["_tag"], "Failure");

            for command_id in [&lane.scope().launch_command, &lane.scope().command] {
                let mut cross = create(lane.scope());
                cross["payload"]["commandId"] = json!(command_id);
                cross["payload"]["title"] = json!("Root launch");
                let Frame::Create(id, command) = decode(&cross.to_string()).unwrap() else {
                    panic!("expected original dispatch Create");
                };
                let rejected = lane.admit(&id, command, expiry, &|| true).await.unwrap();
                assert_eq!(rejected["exit"]["_tag"], "Failure");
            }

            let snapshot = lane.snapshot(expiry, || true).await.unwrap();
            assert_eq!(snapshot["threads"].as_array().unwrap().len(), 1);
            let (owned, sequence) = supervisor.handoff(expiry).await.unwrap().into_parts();
            assert_eq!(owned.thread(), &lane.scope().thread);
            assert_eq!(snapshot["snapshotSequence"], sequence);
            drop(lane);
        });
    }
}
