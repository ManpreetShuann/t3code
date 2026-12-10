//! apps/server/src/device/DeviceService.ts: the published `DeviceServiceState`
//! and the state machine over it. Every change bumps `revision` and goes to
//! every subscriber, so `subscribeDeviceState` sees the same sequence the
//! original's PubSub publishes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, mpsc};

use super::actions::Target;
use super::decode::{self, Action, SecretValue};
use super::eas::{self, EasHost};
use super::errors;
use super::hub::{self, HostDevice, Hub};
use super::local::{self, LOCAL_DEVICE_HOST_ID, LocalHost};
use super::run::{Options, Runner};
use super::settings::{self, HostSetting};
use super::simlock::{self, SimlockHost};
use super::ssh;

pub const DEVICE_HUB_ROUTE_PREFIX: &str = "/api/device-hub";
/// `list`'s per-host concurrency.
const LIST_CONCURRENCY: usize = 4;

/// One host's entry in `hostStatuses`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostStatus {
    pub status: String,
    pub detail: Option<String>,
    pub android_discovery_incomplete: bool,
    pub incomplete_platforms: Vec<String>,
}

impl HostStatus {
    fn to_json(&self) -> Value {
        let mut value = json!({"status": self.status});
        let object = value.as_object_mut().expect("an object");
        if let Some(detail) = &self.detail {
            object.insert("detail".to_owned(), json!(detail));
        }
        if self.android_discovery_incomplete {
            object.insert("androidDiscoveryIncomplete".to_owned(), json!(true));
        }
        if !self.incomplete_platforms.is_empty() {
            object.insert(
                "incompletePlatforms".to_owned(),
                json!(self.incomplete_platforms),
            );
        }
        value
    }
}

/// One open device session.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub thread_id: String,
    pub host_id: String,
    pub device_id: String,
    pub platform: String,
    pub opened_at: String,
}

impl Session {
    fn to_json(&self) -> Value {
        json!({
            "threadId": self.thread_id,
            "hostId": self.host_id,
            "deviceId": self.device_id,
            "platform": self.platform,
            "openedAt": self.opened_at,
        })
    }

    /// `sessionKey`: a session's identity, so a reopen is a new session.
    fn key(&self) -> String {
        format!(
            "{}\0{}\0{}\0{}",
            self.host_id, self.device_id, self.thread_id, self.opened_at
        )
    }
}

/// The published state, which travels as `DeviceServiceState`.
#[derive(Clone, Debug)]
pub struct Published {
    pub hosts: Vec<Value>,
    pub host_status: String,
    pub host_status_detail: Option<String>,
    pub host_statuses: BTreeMap<String, HostStatus>,
    pub devices: Vec<Value>,
    pub sessions: Vec<Session>,
    pub booting_devices: Vec<Value>,
    pub onboarding_completed: bool,
    pub agent_access_enabled: bool,
    pub revision: i64,
    /// `supportsToolUpdate` is set only where a tool installer exists.
    pub supports_tool_update: bool,
}

impl Published {
    fn new(flags: &settings::Flags, hosts: Vec<Value>) -> Self {
        Self {
            hosts,
            host_status: if flags.enabled { "idle" } else { "disabled" }.to_owned(),
            host_status_detail: None,
            host_statuses: BTreeMap::new(),
            devices: Vec::new(),
            sessions: Vec::new(),
            booting_devices: Vec::new(),
            onboarding_completed: flags.onboarding_completed,
            agent_access_enabled: flags.agent_access_enabled,
            revision: 0,
            supports_tool_update: true,
        }
    }

    /// Expo host summaries travel as `easHosts` and Simlock's as
    /// `simlockHosts`: clients from before those hosts decode `hosts` with a
    /// `local | ssh` kind and would reject the whole state.
    pub fn to_wire(&self) -> Value {
        let of_kind = |kinds: &[&str]| -> Vec<Value> {
            self.hosts
                .iter()
                .filter(|host| {
                    host.get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| kinds.contains(&kind))
                })
                .cloned()
                .collect()
        };
        let mut statuses = Map::new();
        for (host_id, status) in &self.host_statuses {
            statuses.insert(host_id.clone(), status.to_json());
        }
        let mut state = json!({
            "supportsHostRetry": true,
            "supportsToolUpdate": self.supports_tool_update,
            "supportsToolInspection": true,
            "supportsEasHosts": true,
            "supportsSimlockHosts": true,
            "hosts": of_kind(&["local", "ssh"]),
            "easHosts": of_kind(&["eas"]),
            "simlockHosts": of_kind(&["simlock"]),
            "hostStatus": self.host_status,
            "hostStatuses": Value::Object(statuses),
            "devices": self.devices,
            "sessions": self.sessions.iter().map(Session::to_json).collect::<Vec<_>>(),
            "onboardingCompleted": self.onboarding_completed,
            "agentAccessEnabled": self.agent_access_enabled,
            "hubBasePath": DEVICE_HUB_ROUTE_PREFIX,
            "revision": self.revision,
        });
        let object = state.as_object_mut().expect("an object");
        if let Some(detail) = &self.host_status_detail {
            object.insert("hostStatusDetail".to_owned(), json!(detail));
        }
        if !self.booting_devices.is_empty() {
            object.insert("bootingDevices".to_owned(), json!(self.booting_devices));
        }
        state
    }
}

/// The remote hub of an SSH host, reachable while the forward lives.
pub struct SshRunning {
    /// `ssh -L`. The server holds the only write end of its stdin, so the
    /// remote side sees EOF and exits with this server rather than lingering.
    /// Dropping this child kills it.
    forward: tokio::process::Child,
    hub_origin: String,
    hub_token: String,
    node_path: PathBuf,
    /// The local daemon origin, its token and the remote agent-device entry.
    agent: Option<(String, String, PathBuf)>,
    serve_sim_ax_settings: Option<PathBuf>,
    serve_sim_cli: Option<PathBuf>,
    with_agent: bool,
}

/// One configured or built-in host.
pub enum Host {
    Local(LocalHost),
    Ssh {
        config: ssh::Config,
        owner: String,
        /// The last probe's summary, which `list` republishes.
        summary: Mutex<Value>,
        running: tokio::sync::Mutex<Option<SshRunning>>,
    },
    Eas(EasHost),
    Simlock(SimlockHost),
}

impl Host {
    pub fn id(&self) -> &str {
        match self {
            Self::Local(_) => LOCAL_DEVICE_HOST_ID,
            Self::Ssh { config, .. } => &config.id,
            Self::Eas(host) => &host.id,
            Self::Simlock(host) => &host.id,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Local(_) => local::LOCAL_DEVICE_HOST_LABEL,
            Self::Ssh { config, .. } => &config.label,
            Self::Eas(host) => &host.label,
            Self::Simlock(host) => &host.label,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Local(_) => "local",
            Self::Ssh { .. } => "ssh",
            Self::Eas(_) => "eas",
            Self::Simlock(_) => "simlock",
        }
    }

    /// Hosts that end devices themselves (Expo stops a session at its limits,
    /// a Simlock lease expires), so a session on a device the host no longer
    /// lists is dropped.
    fn ends_devices(&self) -> bool {
        match self {
            Self::Eas(host) => host.ends_devices(),
            Self::Simlock(host) => host.ends_devices(),
            Self::Local(_) | Self::Ssh { .. } => false,
        }
    }

    pub async fn summary(&self) -> Value {
        match self {
            Self::Local(host) => host.summary().await,
            Self::Ssh { summary, .. } => summary.lock().expect("the summary lock").clone(),
            Self::Eas(host) => host.summary(),
            // Simlock serves both platforms, and a held lease keeps its own
            // platform available even where that is ever narrowed.
            Self::Simlock(host) => {
                let leased = host.leased_platforms();
                let mut platforms: Vec<&str> = vec!["ios", "android"];
                for platform in &leased {
                    if !platforms.contains(&platform.as_str()) {
                        platforms.push(platform);
                    }
                }
                host.summary(&platforms)
            }
        }
    }

    /// Stops whatever this host is running here: the local hub, or the remote
    /// hub and the forward that reaches it. With `agent_only`, the device hub
    /// stays up and only the agent daemon goes.
    async fn stop(&self, agent_only: bool) {
        match self {
            Self::Local(host) => {
                if agent_only {
                    host.stop_agent().await;
                } else {
                    host.stop().await;
                }
            }
            Self::Ssh {
                config,
                owner,
                running,
                ..
            } => {
                let mut held = running.lock().await;
                // Nothing was started here, so there is nothing to stop; a hub
                // another server started is not this server's to end.
                if held.is_none() {
                    return;
                }
                if !agent_only {
                    // Dropping the forward kills it, and the remote side exits
                    // on its stdin's EOF.
                    *held = None;
                } else if let Some(alive) = held.as_mut() {
                    alive.agent = None;
                    alive.with_agent = false;
                }
                // A remote stop that fails leaves the remote hub running; say
                // so rather than reporting a clean stop.
                if let Err(error) = config.stop(owner, agent_only).await {
                    eprintln!(
                        "device: could not stop the remote device tools on {}: {}",
                        config.id,
                        error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("no reason given")
                    );
                }
            }
            // Expo and Simlock end their own sessions; `close` and `shutdown`
            // are what stop a device there.
            Self::Eas(_) | Self::Simlock(_) => {}
        }
    }
}

/// The service for one state directory, shared by every connection so a
/// subscription sees another connection's changes.
pub struct Service {
    pub state_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub base_dir: PathBuf,
    state: Mutex<Published>,
    updates: broadcast::Sender<Value>,
    hosts: Mutex<Vec<Arc<Host>>>,
    /// The host configurations the registry was built from.
    configured: Mutex<Vec<HostSetting>>,
    /// Open and close publish under this, so an old close never releases a
    /// reopened claim.
    lifecycle: tokio::sync::Mutex<()>,
    /// The detail a partial listing left, which a later `ready` restores.
    discovery_details: Mutex<BTreeMap<String, String>>,
}

static REGISTRY: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Service>>>> = OnceLock::new();

/// The service for this state directory, as `preview.rs` shares its sessions.
pub fn shared(state_dir: &Path, workspace_root: &Path, base_dir: &Path) -> Arc<Service> {
    let registry = REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = registry.lock().expect("the device registry");
    guard
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| Arc::new(Service::new(state_dir, workspace_root, base_dir)))
        .clone()
}

/// The service for this state directory if one was started. Sessions live in
/// its memory, so a directory with none has no session to release.
pub fn existing(state_dir: &Path) -> Option<Arc<Service>> {
    REGISTRY
        .get()?
        .lock()
        .expect("the device registry")
        .get(state_dir)
        .cloned()
}

impl Service {
    fn new(state_dir: &Path, workspace_root: &Path, base_dir: &Path) -> Self {
        let flags = settings::flags(state_dir).unwrap_or(settings::Flags {
            enabled: false,
            agent_access_enabled: false,
            onboarding_completed: false,
        });
        let (updates, _) = broadcast::channel(256);
        Self {
            state_dir: state_dir.to_path_buf(),
            workspace_root: workspace_root.to_path_buf(),
            base_dir: base_dir.to_path_buf(),
            state: Mutex::new(Published::new(&flags, Vec::new())),
            updates,
            hosts: Mutex::new(Vec::new()),
            configured: Mutex::new(Vec::new()),
            lifecycle: tokio::sync::Mutex::new(()),
            discovery_details: Mutex::new(BTreeMap::new()),
        }
    }

    /// `publish`: `revision + 1`, then every subscriber.
    pub fn publish(&self, update: impl FnOnce(&mut Published)) -> Value {
        let wire = {
            let mut state = self.state.lock().expect("the state lock");
            update(&mut state);
            state.revision += 1;
            state.to_wire()
        };
        // A send with no subscriber is not an error.
        let _ = self.updates.send(wire.clone());
        wire
    }

    pub fn snapshot(&self) -> Value {
        self.state.lock().expect("the state lock").to_wire()
    }

    /// `stateStream`: subscribe before reading so no change is lost.
    pub fn subscribe(&self) -> (Value, broadcast::Receiver<Value>) {
        let receiver = self.updates.subscribe();
        (self.snapshot(), receiver)
    }

    /// `subscribeDeviceState` as the lane serves it: the state now, then each
    /// change. A subscriber that falls behind is sent the newest state rather
    /// than dropped, because the state is a snapshot and only the last one
    /// matters.
    pub fn stream(&self) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
        let (initial, mut updates) = self.subscribe();
        let (batches, receiver) = mpsc::channel(16);
        tokio::spawn(async move {
            loop {
                match updates.recv().await {
                    Ok(state) => {
                        if batches.send(vec![state]).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        (vec![initial], receiver)
    }

    /// `setHostStatus`, which keeps what a partial listing learned and mirrors
    /// the local host into the legacy `hostStatus` fields.
    pub fn set_host_status(&self, host_id: &str, status: &str, detail: Option<&str>) -> Value {
        if !self.has_host(host_id) {
            return self.snapshot();
        }
        let remembered = self
            .discovery_details
            .lock()
            .expect("the discovery lock")
            .get(host_id)
            .cloned();
        self.publish(|state| {
            let previous = state
                .host_statuses
                .get(host_id)
                .cloned()
                .unwrap_or_default();
            // A host that went ready after a partial listing keeps that
            // listing's detail.
            let detail = detail.map(str::to_owned).or_else(|| {
                if status == "ready"
                    && (previous.android_discovery_incomplete
                        || !previous.incomplete_platforms.is_empty())
                {
                    remembered
                } else {
                    None
                }
            });
            if host_id == LOCAL_DEVICE_HOST_ID {
                state.host_status = status.to_owned();
                state.host_status_detail = detail.clone();
            }
            state.host_statuses.insert(
                host_id.to_owned(),
                HostStatus {
                    status: status.to_owned(),
                    detail,
                    android_discovery_incomplete: previous.android_discovery_incomplete,
                    incomplete_platforms: previous.incomplete_platforms,
                },
            );
        })
    }

    fn has_host(&self, host_id: &str) -> bool {
        self.hosts
            .lock()
            .expect("the host lock")
            .iter()
            .any(|host| host.id() == host_id)
    }

    fn host(&self, host_id: &str) -> Option<Arc<Host>> {
        self.hosts
            .lock()
            .expect("the host lock")
            .iter()
            .find(|host| host.id() == host_id)
            .cloned()
    }

    fn all_hosts(&self) -> Vec<Arc<Host>> {
        self.hosts.lock().expect("the host lock").clone()
    }

    /// `resolveHost`: the named host, or the local one.
    pub fn resolve_host(&self, host_id: Option<&str>) -> Result<Arc<Host>, Value> {
        let id = host_id.unwrap_or(LOCAL_DEVICE_HOST_ID);
        self.host(id)
            .ok_or_else(|| errors::host_unavailable(id, None, "Unknown host."))
    }

    /// `reconcile`: build the host registry from the settings file. The
    /// original subscribes to a settings stream; this reads the file at every
    /// dispatch instead, which the settings family owns.
    pub async fn reconcile(&self) -> Result<(), Value> {
        let configured = settings::hosts(&self.state_dir).map_err(|failed| {
            errors::operation_failed(
                "configure",
                errors::OperationReason::SettingsFailed,
                None,
                json!(failed.0),
            )
        })?;
        let unchanged = {
            let previous = self.configured.lock().expect("the configured lock");
            previous.len() == configured.len()
                && previous
                    .iter()
                    .zip(configured.iter())
                    .all(|(left, right)| left.same_as(right))
        };
        if unchanged && !self.all_hosts().is_empty() {
            return Ok(());
        }
        let mut hosts: Vec<Arc<Host>> = Vec::new();
        // The local host is always first, and keeps its running hub across a
        // reconcile.
        let local = self
            .all_hosts()
            .into_iter()
            .find(|host| matches!(**host, Host::Local(_)));
        hosts.push(local.unwrap_or_else(|| {
            Arc::new(Host::Local(LocalHost::new(
                self.base_dir.clone(),
                self.state_dir.clone(),
                Some(self.workspace_root.clone()),
            )))
        }));
        let environment_id = std::fs::read_to_string(self.state_dir.join("environment-id"))
            .unwrap_or_else(|_| self.state_dir.to_string_lossy().into_owned());
        let state_dir = self.state_dir.to_string_lossy().into_owned();
        for setting in &configured {
            // A host whose fields did not change keeps its live state.
            let existing = self
                .all_hosts()
                .into_iter()
                .find(|host| host.id() == setting.id() && host.kind() == setting.kind());
            if let Some(existing) = existing
                && self
                    .configured
                    .lock()
                    .expect("the configured lock")
                    .iter()
                    .any(|previous| previous.same_as(setting))
            {
                hosts.push(existing);
                continue;
            }
            hosts.push(Arc::new(match setting {
                HostSetting::Ssh {
                    id,
                    label,
                    target,
                    identity_file,
                    port,
                } => Host::Ssh {
                    config: ssh::Config {
                        id: id.clone(),
                        label: label.clone(),
                        target: target.clone(),
                        identity_file: identity_file.clone(),
                        port: port.and_then(|port| u16::try_from(port).ok()),
                    },
                    owner: ssh::owner_for(environment_id.trim(), &state_dir, id),
                    running: tokio::sync::Mutex::new(None),
                    // Until the host has been probed, nothing is known to be
                    // reachable there, so both platforms say so.
                    summary: Mutex::new(json!({
                        "id": id,
                        "label": label,
                        "kind": "ssh",
                        "platforms": ssh::Config::unreachable_platforms(),
                        "hubInstalled": false,
                        "agentDeviceInstalled": false,
                    })),
                },
                HostSetting::Eas {
                    id,
                    label,
                    app_id,
                    max_session_minutes,
                    idle_minutes,
                    max_concurrent_sessions,
                    ..
                } => Host::Eas(EasHost::new(
                    id,
                    label,
                    app_id.clone(),
                    *max_session_minutes,
                    *idle_minutes,
                    *max_concurrent_sessions,
                    &self.state_dir,
                )),
                HostSetting::Simlock {
                    id,
                    label,
                    gateway_url,
                    max_leases,
                    max_lease_minutes,
                    ..
                } => Host::Simlock(SimlockHost::new(
                    id,
                    label,
                    gateway_url,
                    *max_leases,
                    *max_lease_minutes,
                    &self.state_dir,
                )),
            }));
        }
        let mut summaries = Vec::with_capacity(hosts.len());
        for host in &hosts {
            summaries.push(host.summary().await);
        }
        let live_ids: Vec<String> = hosts.iter().map(|host| host.id().to_owned()).collect();
        *self.hosts.lock().expect("the host lock") = hosts;
        *self.configured.lock().expect("the configured lock") = configured;
        self.publish(|state| {
            state.hosts = summaries;
            // A host that is gone takes its status, devices and sessions with
            // it.
            state
                .host_statuses
                .retain(|host_id, _| live_ids.contains(host_id));
            state.devices.retain(|device| {
                device
                    .get("hostId")
                    .and_then(Value::as_str)
                    .is_some_and(|host_id| live_ids.contains(&host_id.to_owned()))
            });
            state
                .sessions
                .retain(|session| live_ids.contains(&session.host_id));
        });
        Ok(())
    }

    /// The hub operations of a ready SSH host. Its platforms come from the
    /// host's own probe, which reports Android available only when the remote
    /// SDK has both `adb` and `emulator`, so that answer gates AVD listing
    /// too.
    fn ssh_readiness(
        &self,
        config: &ssh::Config,
        owner: &str,
        alive: &SshRunning,
        platforms: &Value,
    ) -> Readiness {
        let available = |platform: &str| -> bool {
            platforms
                .as_array()
                .and_then(|entries| {
                    entries
                        .iter()
                        .find(|entry| {
                            entry.get("platform").and_then(Value::as_str) == Some(platform)
                        })
                        .and_then(|entry| entry.get("available").and_then(Value::as_bool))
                })
                .unwrap_or(false)
        };
        let android = available("android");
        let runner = config.device_runner(owner);
        Readiness {
            host_id: config.id.clone(),
            node_path: alive.node_path.clone(),
            operations: Operations::Hub(Hub {
                host_id: config.id.clone(),
                origin: alive.hub_origin.clone(),
                token: Some(alive.hub_token.clone()),
                runner: runner.clone(),
                ios_available: available("ios"),
                android_available: android,
                avds_available: android,
            }),
            serve_sim_ax_settings: alive.serve_sim_ax_settings.clone(),
            serve_sim_cli: alive.serve_sim_cli.clone(),
            runner,
            routes_own_stream: false,
            agent: alive.agent.clone(),
        }
    }

    fn flags(&self) -> Result<settings::Flags, Value> {
        settings::flags(&self.state_dir).map_err(|failed| {
            errors::operation_failed(
                "configure",
                errors::OperationReason::SettingsFailed,
                None,
                json!(failed.0),
            )
        })
    }

    /// `readiness`: the host, ready to answer, with its status published as it
    /// comes up.
    pub async fn readiness(&self, host: &Host) -> Result<Readiness, Value> {
        if !self.flags()?.enabled {
            return Err(errors::host_unavailable(
                host.id(),
                Some(host.label()),
                "Device support is off. Enable it in the Device panel before installing or starting device tools.",
            ));
        }
        // Starting a host is a deep chain of awaits; boxing keeps each
        // future off its caller's frame, which a 2 MiB worker stack needs.
        let outcome = Box::pin(self.ensure_ready(host)).await;
        match outcome {
            Ok(ready) => {
                self.set_host_status(host.id(), "ready", None);
                Ok(ready)
            }
            Err(error) => {
                let detail = errors::host_status_detail(&error);
                self.set_host_status(host.id(), "failed", Some(&detail));
                Err(error)
            }
        }
    }

    async fn ensure_ready(&self, host: &Host) -> Result<Readiness, Value> {
        match host {
            Host::Local(local) => {
                let host_id = local.id().to_owned();
                let phase = |status: &str, detail: Option<&str>| {
                    self.set_host_status(&host_id, status, detail);
                };
                let ready = if self.flags()?.agent_access_enabled {
                    Box::pin(local.ensure_agent_ready(&phase)).await?
                } else {
                    Box::pin(local.ensure_ready(&phase)).await?
                };
                let hub = local.operations(&ready);
                Ok(Readiness {
                    host_id,
                    node_path: ready.node_path.clone(),
                    operations: Operations::Hub(hub),
                    serve_sim_ax_settings: ready.helpers.serve_sim_ax_settings.clone(),
                    serve_sim_cli: ready.helpers.serve_sim_cli.clone(),
                    runner: local.runner(),
                    routes_own_stream: false,
                    agent: ready.agent_device.as_ref().map(|agent| {
                        (
                            agent.base_url.clone(),
                            agent.token.clone(),
                            agent.entry_path.clone(),
                        )
                    }),
                })
            }
            Host::Ssh {
                config,
                owner,
                summary,
                running,
            } => {
                let with_agent = self.flags()?.agent_access_enabled;
                let mut held = running.lock().await;
                // A live forward whose hub still answers is reused, so a
                // listing does not restart the remote hub each time.
                if let Some(alive) = held.as_ref()
                    && alive.with_agent == with_agent
                    && local::process_alive(alive.forward.id())
                    && local::wait_for_http_ready(&alive.hub_origin, "/readyz", 2_000)
                        .await
                        .is_ok()
                {
                    let platforms = summary
                        .lock()
                        .expect("the summary lock")
                        .get("platforms")
                        .cloned()
                        .unwrap_or_else(|| json!([]));
                    return Ok(self.ssh_readiness(config, owner, alive, &platforms));
                }
                // A forward that died takes the readiness with it.
                *held = None;
                self.set_host_status(&config.id, "starting", None);
                let started = Box::pin(config.start(owner, with_agent)).await?;
                *summary.lock().expect("the summary lock") =
                    started.probe.summary(&config.id, &config.label);
                let hub_port = local::reserve_loopback_port().map_err(|cause| {
                    errors::host_failed(&config.id, "reserving a port for the hub", json!(cause))
                })?;
                let daemon = match started.daemon_port {
                    None => None,
                    Some(remote) => {
                        let local = local::reserve_loopback_port().map_err(|cause| {
                            errors::host_failed(
                                &config.id,
                                "reserving a port for the agent daemon",
                                json!(cause),
                            )
                        })?;
                        Some((local, remote))
                    }
                };
                let args = config.forward_args(hub_port, started.hub_port, daemon);
                let forward = tokio::process::Command::new(if cfg!(target_os = "windows") {
                    "ssh.exe"
                } else {
                    "ssh"
                })
                .args(&args)
                // The server holds the only write end, so the remote `cat`
                // sees EOF when this server exits.
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|cause| {
                    errors::host_failed(
                        &config.id,
                        "forwarding the device hub's port",
                        json!(cause.to_string()),
                    )
                })?;
                let hub_origin = format!("http://127.0.0.1:{hub_port}");
                let alive = SshRunning {
                    forward,
                    hub_origin: hub_origin.clone(),
                    hub_token: started.hub_token.clone(),
                    node_path: PathBuf::from(&started.probe.node_path),
                    agent: daemon.and_then(|(local, _)| started.agent(local)),
                    serve_sim_ax_settings: started.serve_sim_ax_settings.clone(),
                    serve_sim_cli: started.serve_sim_cli.clone(),
                    with_agent,
                };
                if let Err(cause) =
                    local::wait_for_http_ready(&hub_origin, "/readyz", SSH_FORWARD_READY_MS).await
                {
                    // Dropping the forward kills it, so a failed start leaves
                    // no stray ssh behind.
                    drop(alive);
                    return Err(errors::host_failed(
                        &config.id,
                        "waiting for the forwarded device hub to answer",
                        json!(cause),
                    ));
                }
                let readiness = self.ssh_readiness(config, owner, &alive, &started.probe.platforms);
                *held = Some(alive);
                Ok(readiness)
            }
            Host::Eas(eas) => {
                let saved =
                    settings::saved_eas_token(&self.state_dir, &eas.id).map_err(|failed| {
                        errors::host_unavailable(&eas.id, Some(&eas.label), failed.0)
                    })?;
                let credential = eas::resolve_credential(&saved).map_err(|error| {
                    let reason = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("No Expo credential on the server.");
                    errors::host_unavailable(&eas.id, Some(&eas.label), reason)
                })?;
                Ok(Readiness {
                    host_id: eas.id.clone(),
                    node_path: PathBuf::from("node"),
                    operations: Operations::Eas(eas::Api::new(credential)),
                    serve_sim_ax_settings: None,
                    serve_sim_cli: None,
                    runner: Runner::local(),
                    routes_own_stream: true,
                    agent: None,
                })
            }
            Host::Simlock(host) => {
                let saved =
                    settings::saved_simlock_host(&self.state_dir, &host.id).map_err(|failed| {
                        errors::host_unavailable(&host.id, Some(&host.label), failed.0)
                    })?;
                let saved = saved
                    .as_ref()
                    .map(|(gateway, token)| (gateway.as_str(), token));
                let token = simlock::resolve_token(&host.gateway_url, saved)
                    .map_err(|error| {
                        let reason = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("Its agent token could not be read.");
                        errors::host_unavailable(&host.id, Some(&host.label), reason)
                    })?
                    .ok_or_else(|| {
                        errors::host_unavailable(
                            &host.id,
                            Some(&host.label),
                            "No agent token for this gateway on this machine.",
                        )
                    })?;
                Ok(Readiness {
                    host_id: host.id.clone(),
                    node_path: PathBuf::from("node"),
                    operations: Operations::Simlock(token.0),
                    serve_sim_ax_settings: None,
                    serve_sim_cli: None,
                    runner: Runner::local(),
                    routes_own_stream: true,
                    agent: None,
                })
            }
        }
    }

    /// `refresh`: list the host's devices and publish them, keeping the
    /// platforms a partial listing could not see.
    pub async fn refresh(&self, host: &Host, ready: &Readiness) -> Result<Value, Value> {
        // A session opened while the listing ran is on a device the listing
        // could not have seen yet; only sessions from before it can be pruned.
        let before: Vec<String> = self
            .state
            .lock()
            .expect("the state lock")
            .sessions
            .iter()
            .map(Session::key)
            .collect();
        let listing = Box::pin(self.fetch_devices(host, ready)).await?;
        let mut summaries = Vec::new();
        for other in self.all_hosts() {
            summaries.push(other.summary().await);
        }
        let _permit = self.lifecycle.lock().await;
        if !self.flags()?.enabled || !self.has_host(ready.host_id.as_str()) {
            return Ok(self.snapshot());
        }
        let partial =
            !listing.incomplete_platforms.is_empty() || listing.android_discovery_incomplete;
        {
            let mut details = self.discovery_details.lock().expect("the discovery lock");
            match (&listing.detail, partial) {
                (Some(detail), true) => {
                    details.insert(ready.host_id.clone(), detail.clone());
                }
                _ => {
                    details.remove(&ready.host_id);
                }
            }
        }
        let host_id = ready.host_id.clone();
        let ends_devices = host.ends_devices();
        let listed: Vec<Value> = listing
            .devices
            .iter()
            .map(|device| device.to_summary(&host_id))
            .collect();
        let listed_ids: Vec<String> = listing
            .devices
            .iter()
            .map(|device| device.id.clone())
            .collect();
        Ok(self.publish(move |state| {
            state.hosts = summaries;
            if host_id == LOCAL_DEVICE_HOST_ID {
                state.host_status_detail = listing.detail.clone();
            }
            let mut devices: Vec<Value> = state
                .devices
                .iter()
                .filter(|device| {
                    let same_host =
                        device.get("hostId").and_then(Value::as_str) == Some(host_id.as_str());
                    let platform = device
                        .get("platform")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    // A platform that could not be listed keeps its last
                    // known devices.
                    !same_host || listing.incomplete_platforms.contains(&platform.to_owned())
                })
                .cloned()
                .collect();
            devices.extend(listed.into_iter().filter(|device| {
                let platform = device
                    .get("platform")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                !listing.incomplete_platforms.contains(&platform.to_owned())
            }));
            state.devices = devices;
            // A host that ends devices itself leaves sessions on devices it no
            // longer lists with nothing to stream. Other hosts can miss a
            // device for one listing, so theirs stay.
            if ends_devices {
                state.sessions.retain(|session| {
                    session.host_id != host_id
                        || !before.contains(&session.key())
                        || listed_ids.contains(&session.device_id)
                });
            }
            state.host_statuses.insert(
                host_id.clone(),
                HostStatus {
                    status: "ready".to_owned(),
                    detail: listing.detail.clone(),
                    android_discovery_incomplete: listing.android_discovery_incomplete,
                    incomplete_platforms: listing.incomplete_platforms.clone(),
                },
            );
        }))
    }

    async fn fetch_devices(&self, host: &Host, ready: &Readiness) -> Result<hub::Listing, Value> {
        match (&ready.operations, host) {
            (Operations::Hub(hub), _) => hub.list().await,
            (Operations::Eas(api), Host::Eas(eas)) => {
                // A session a crash left behind is still billed by Expo and
                // nothing here can stream it, so a listing stops it first.
                eas.reap(api).await;
                Ok(hub::Listing {
                    devices: eas.list(),
                    detail: None,
                    android_discovery_incomplete: false,
                    incomplete_platforms: Vec::new(),
                })
            }
            (Operations::Simlock(token), Host::Simlock(simlock)) => {
                // A lease expires on its own, so each listing renews the ones
                // this server still holds; one Simlock has ended stops being
                // listed.
                for lease in simlock.leases() {
                    if let Err(failure) = simlock.renew(&lease).await {
                        eprintln!(
                            "device: could not renew a Simlock lease on {}: {}",
                            simlock.id,
                            simlock::describe_gateway_failure(
                                failure,
                                &simlock.gateway_url,
                                "this environment"
                            )
                        );
                    }
                }
                let devices = simlock.devices(token).await?;
                Ok(hub::Listing {
                    devices: simlock.with_leases(devices),
                    detail: None,
                    android_discovery_incomplete: false,
                    incomplete_platforms: Vec::new(),
                })
            }
            _ => Err(errors::host_unavailable(
                host.id(),
                Some(host.label()),
                "Unknown host.",
            )),
        }
    }

    /// `list`: bring every host up, list its devices, and answer with the
    /// state that resulted.
    pub async fn list(&self) -> Result<Value, Value> {
        self.reconcile().await?;
        if !self.flags()?.enabled {
            return Ok(self.snapshot());
        }
        let hosts = self.all_hosts();
        for chunk in hosts.chunks(LIST_CONCURRENCY) {
            let mut running = Vec::new();
            for host in chunk {
                running.push(Box::pin(self.refresh_host(host.clone())));
            }
            futures_lite_join(running).await;
        }
        Ok(self.snapshot())
    }

    /// One host's part of `list`, whose failure only sets that host's status.
    async fn refresh_host(&self, host: Arc<Host>) {
        let outcome = match Box::pin(self.readiness(&host)).await {
            Err(error) => Err(error),
            Ok(ready) => Box::pin(self.refresh(&host, &ready)).await.map(|_| ()),
        };
        if let Err(error) = outcome {
            let detail = errors::host_status_detail(&error);
            self.set_host_status(host.id(), "failed", Some(&detail));
        }
    }

    /// `inspect`: refresh the host summaries alone, without starting anything.
    pub async fn inspect(&self) -> Result<Value, Value> {
        self.reconcile().await?;
        let mut summaries = Vec::new();
        for host in self.all_hosts() {
            summaries.push(host.summary().await);
        }
        Ok(self.publish(|state| state.hosts = summaries))
    }

    /// `retryHost`: bring one host up again.
    pub async fn retry_host(&self, host_id: &str) -> Result<Value, Value> {
        self.reconcile().await?;
        let host = self.resolve_host(Some(host_id))?;
        if !self.flags()?.enabled {
            return Ok(self.snapshot());
        }
        self.refresh_host(host).await;
        Ok(self.snapshot())
    }

    /// `updateTool`: install the pinned tool, then report the inspection that
    /// follows. npm's stderr can carry registry credentials, so only the
    /// reason and the exit code travel.
    pub async fn update_tool(&self, tool: &str) -> Result<Value, Value> {
        let package = if tool == "hub" {
            super::toolchain::DEVICE_HUB_PACKAGE
        } else {
            super::toolchain::AGENT_DEVICE_PACKAGE
        };
        {
            let _permit = self.lifecycle.lock().await;
            super::toolchain::ensure(&self.base_dir, package)
                .await
                .map_err(|cause| {
                    errors::operation_failed(
                        "update device tool",
                        if cause.npm_missing {
                            errors::OperationReason::PackageManagerMissing
                        } else {
                            errors::OperationReason::CommandFailed
                        },
                        cause.exit_code,
                        cause.to_json(),
                    )
                })?;
        }
        self.inspect().await
    }

    /// `configure`: write the three flags, stop what the new flags turn off,
    /// and answer with a fresh listing.
    pub async fn configure(
        &self,
        enabled: Option<bool>,
        agent_access_enabled: Option<bool>,
        onboarding_completed: Option<bool>,
    ) -> Result<Value, Value> {
        self.reconcile().await?;
        let current = self.flags()?;
        let next_enabled = enabled.unwrap_or(current.enabled);
        let next_agent = agent_access_enabled.unwrap_or(current.agent_access_enabled);
        let next_onboarding = onboarding_completed.unwrap_or(current.onboarding_completed);
        {
            let _permit = self.lifecycle.lock().await;
            settings::write_flags(
                &self.state_dir,
                enabled,
                agent_access_enabled,
                onboarding_completed,
            )
            .await
            .map_err(|failed| {
                errors::operation_failed(
                    "configure",
                    errors::OperationReason::SettingsFailed,
                    None,
                    json!(failed.0),
                )
            })?;
            for host in self.all_hosts() {
                if !next_enabled {
                    host.stop(false).await;
                } else if agent_access_enabled == Some(false) {
                    host.stop(true).await;
                }
            }
            self.publish(|state| {
                state.host_status = if next_enabled { "idle" } else { "disabled" }.to_owned();
                state.host_status_detail = None;
                state.host_statuses.clear();
                if !next_enabled {
                    state.devices.clear();
                    state.sessions.clear();
                    state.booting_devices.clear();
                }
                state.agent_access_enabled = next_agent;
                state.onboarding_completed = next_onboarding;
            });
        }
        Box::pin(self.list()).await
    }

    fn find_device(&self, host_id: &str, device_id: &str) -> Option<Value> {
        self.state
            .lock()
            .expect("the state lock")
            .devices
            .iter()
            .find(|device| {
                device.get("hostId").and_then(Value::as_str) == Some(host_id)
                    && device.get("id").and_then(Value::as_str) == Some(device_id)
            })
            .cloned()
    }

    /// `ensurePlatform`.
    async fn ensure_platform(&self, host: &Host, platform: &str) -> Result<(), Value> {
        let summary = host.summary().await;
        let availability =
            summary
                .get("platforms")
                .and_then(Value::as_array)
                .and_then(|platforms| {
                    platforms
                        .iter()
                        .find(|entry| {
                            entry.get("platform").and_then(Value::as_str) == Some(platform)
                        })
                        .cloned()
                });
        match availability {
            // A host that has not reported its platforms yet is checked by the
            // listing that follows.
            None => Ok(()),
            Some(entry) if entry.get("available").and_then(Value::as_bool) == Some(true) => Ok(()),
            Some(entry) => Err(errors::platform_unavailable(
                host.id(),
                platform,
                entry
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("This platform is unavailable on that host."),
            )),
        }
    }

    /// `open`: bring the host up, boot the device if it is off, and record the
    /// session.
    pub async fn open(&self, input: &decode::OpenInput, now: &str) -> Result<Value, Value> {
        self.reconcile().await?;
        let host = self.resolve_host(input.host_id.as_deref())?;
        self.ensure_platform(&host, &input.platform).await?;
        let ready = self.readiness(&host).await?;
        self.refresh(&host, &ready).await?;
        let mut device = self
            .find_device(host.id(), &input.device_id)
            .ok_or_else(|| errors::not_found(host.id(), &input.device_id))?;
        let platform = device
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let booted = device.get("booted").and_then(Value::as_bool) == Some(true);
        let physical = device.get("physical").and_then(Value::as_bool) == Some(true);
        // Hosts that route their own streams never encode emulator video with
        // serve-emu's ffmpeg.
        if platform == "android" && !physical && !ready.routes_own_stream {
            self.require_libx264(&ready, host.id()).await?;
        }
        if !booted && input.boot {
            let booting = {
                let mut entry = device.clone();
                entry
                    .as_object_mut()
                    .expect("an object")
                    .insert("threadId".to_owned(), json!(input.thread_id));
                entry
            };
            let host_id = host.id().to_owned();
            let device_id = input.device_id.clone();
            self.publish(|state| {
                state.booting_devices.retain(|entry| {
                    !(entry.get("hostId").and_then(Value::as_str) == Some(host_id.as_str())
                        && entry.get("id").and_then(Value::as_str) == Some(device_id.as_str()))
                });
                state.booting_devices.push(booting);
            });
            let booted_id = Box::pin(self.boot(&host, &ready, &device, input)).await;
            let host_id = host.id().to_owned();
            let device_id = input.device_id.clone();
            self.publish(|state| {
                state.booting_devices.retain(|entry| {
                    !(entry.get("hostId").and_then(Value::as_str) == Some(host_id.as_str())
                        && entry.get("id").and_then(Value::as_str) == Some(device_id.as_str()))
                });
            });
            let booted_id = booted_id?;
            self.refresh(&host, &ready).await?;
            // Retained entries predate the boot, so only a complete listing
            // confirms the booted device.
            let incomplete = self
                .state
                .lock()
                .expect("the state lock")
                .host_statuses
                .get(host.id())
                .map(|status| status.incomplete_platforms.contains(&platform))
                .unwrap_or(false);
            device = if incomplete {
                None
            } else {
                self.find_device(host.id(), &booted_id)
                    .or_else(|| self.find_device(host.id(), &input.device_id))
            }
            .ok_or_else(|| errors::not_found(host.id(), &booted_id))?;
        } else if booted {
            self.attach(&host, &ready, &device).await?;
        }
        let device_id = device
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(&input.device_id)
            .to_owned();
        let session = Session {
            thread_id: input.thread_id.clone(),
            host_id: host.id().to_owned(),
            device_id,
            platform,
            opened_at: now.to_owned(),
        };
        let _permit = self.lifecycle.lock().await;
        if !self.flags()?.enabled {
            return Err(errors::host_unavailable(
                host.id(),
                Some(host.label()),
                "Device support was turned off while the device was opening.",
            ));
        }
        let published = session.clone();
        self.publish(move |state| {
            state.sessions.retain(|existing| {
                !(existing.thread_id == published.thread_id
                    && existing.host_id == published.host_id
                    && existing.device_id == published.device_id)
            });
            state.sessions.push(published);
        });
        Ok(session.to_json())
    }

    /// The ffmpeg probe `open` runs on the device host, the way its hub
    /// resolves the override.
    async fn require_libx264(&self, ready: &Readiness, host_id: &str) -> Result<(), Value> {
        const PROBE: &str = r#"const { spawnSync } = require("node:child_process");
  const result = spawnSync(process.env.SERVE_EMU_FFMPEG?.trim() || "ffmpeg", ["-hide_banner", "-encoders"], {
    stdio: "inherit", timeout: 10000, killSignal: "SIGKILL",
  });
  process.exitCode = result.error ? 1 : (result.status ?? 1);"#;
        let node = ready.node_path.to_string_lossy().into_owned();
        let encoders = ready
            .runner
            .run_with(&node, &["-e", PROBE], &Options::timeout(20_000))
            .await;
        if encoders.code != 0 {
            return Err(errors::platform_unavailable(
                host_id,
                "android",
                "Android emulator video needs working ffmpeg with the libx264 encoder. Install it on the device host's PATH or set SERVE_EMU_FFMPEG there, then retry opening the emulator. After changing PATH or SERVE_EMU_FFMPEG, turn device support off and on for SSH hosts, or restart the local environment server.",
            ));
        }
        if !lists_libx264(&encoders.combined()) {
            return Err(errors::platform_unavailable(
                host_id,
                "android",
                "Android emulator video needs the libx264 encoder. Install an ffmpeg build that includes libx264 on the device host, then retry opening the emulator. After changing PATH or SERVE_EMU_FFMPEG, turn device support off and on for SSH hosts, or restart the local environment server.",
            ));
        }
        Ok(())
    }

    async fn boot(
        &self,
        host: &Host,
        ready: &Readiness,
        device: &Value,
        input: &decode::OpenInput,
    ) -> Result<String, Value> {
        let host_device = device_from_summary(device)
            .ok_or_else(|| errors::not_found(host.id(), &input.device_id))?;
        match (&ready.operations, host) {
            (Operations::Hub(hub), _) => hub.boot(&host_device).await,
            (Operations::Eas(api), Host::Eas(eas)) => {
                let suffix = random_suffix();
                let name = format!("T3 Code · {} · {suffix}", eas.label);
                eas.boot(api, &host_device, None, &name).await
            }
            (Operations::Simlock(token), Host::Simlock(simlock)) => {
                let node = local::resolve_node()?;
                let entry = super::toolchain::ensure(
                    &self.base_dir,
                    super::toolchain::AGENT_DEVICE_PACKAGE,
                )
                .await
                .map_err(|cause| {
                    errors::host_failed(host.id(), "installing agent tools", cause.to_json())
                })?;
                simlock
                    .open(
                        simlock::Cli {
                            node: &node,
                            entry: &entry.entry_path,
                        },
                        &host_device,
                        token,
                        Some(&self.workspace_root),
                        &random_suffix(),
                    )
                    .await
            }
            _ => Err(errors::host_unavailable(
                host.id(),
                Some(host.label()),
                "Unknown host.",
            )),
        }
    }

    async fn attach(&self, host: &Host, ready: &Readiness, device: &Value) -> Result<(), Value> {
        let Some(host_device) = device_from_summary(device) else {
            return Ok(());
        };
        match (&ready.operations, host) {
            (Operations::Hub(hub), _) => hub.attach(&host_device).await,
            // Expo and Simlock devices stream from their own hosts, which need
            // no attach.
            _ => Ok(()),
        }
    }

    /// `close`: end the thread's sessions, optionally powering their devices
    /// off.
    pub async fn close(&self, input: &decode::CloseInput) -> Result<(), Value> {
        self.reconcile().await?;
        let closing: Vec<Session> = {
            let _permit = self.lifecycle.lock().await;
            let state = self.state.lock().expect("the state lock");
            state
                .sessions
                .iter()
                .filter(|session| {
                    session.thread_id == input.thread_id
                        && input
                            .host_id
                            .as_deref()
                            .is_none_or(|host_id| session.host_id == host_id)
                        && input
                            .device_id
                            .as_deref()
                            .is_none_or(|device_id| session.device_id == device_id)
                })
                .cloned()
                .collect()
        };
        // With `shutdown`, every thread's session on those devices ends,
        // because the device is powered off for all of them.
        let ending: Vec<Session> = if input.shutdown {
            let state = self.state.lock().expect("the state lock");
            state
                .sessions
                .iter()
                .filter(|session| {
                    closing.iter().any(|closed| {
                        closed.host_id == session.host_id && closed.device_id == session.device_id
                    })
                })
                .cloned()
                .collect()
        } else {
            closing.clone()
        };
        if input.shutdown {
            for session in &closing {
                let host = self.resolve_host(Some(&session.host_id))?;
                let ready = self.readiness(&host).await?;
                self.shutdown_device(&host, &ready, &session.device_id, &session.platform)
                    .await?;
            }
        }
        let ended = ending.clone();
        self.publish(move |state| {
            state
                .sessions
                .retain(|session| !ended.iter().any(|end| end == session));
        });
        if input.shutdown {
            for session in &closing {
                if let Some(host) = self.host(&session.host_id)
                    && let Ok(ready) = self.readiness(&host).await
                {
                    // Discovery that is unavailable after a shutdown leaves
                    // the state as it is.
                    let _ = self.refresh(&host, &ready).await;
                }
            }
        }
        Ok(())
    }

    /// `shutdown`: sessions retire before the power-off.
    pub async fn shutdown(&self, input: &decode::ShutdownInput) -> Result<(), Value> {
        self.reconcile().await?;
        let host = self.resolve_host(input.host_id.as_deref())?;
        let host_id = host.id().to_owned();
        let device_id = input.device_id.clone();
        self.publish(move |state| {
            state
                .sessions
                .retain(|session| !(session.host_id == host_id && session.device_id == device_id));
        });
        let ready = self.readiness(&host).await?;
        self.shutdown_device(&host, &ready, &input.device_id, &input.platform)
            .await?;
        let _ = self.refresh(&host, &ready).await;
        Ok(())
    }

    async fn shutdown_device(
        &self,
        host: &Host,
        ready: &Readiness,
        device_id: &str,
        platform: &str,
    ) -> Result<(), Value> {
        match (&ready.operations, host) {
            (Operations::Hub(hub), _) => hub.shutdown(device_id, platform).await?,
            (Operations::Eas(api), Host::Eas(eas)) => eas.shutdown(api, device_id).await?,
            (Operations::Simlock(_), Host::Simlock(simlock)) => {
                let node = local::resolve_node()?;
                let entry = super::toolchain::ensure(
                    &self.base_dir,
                    super::toolchain::AGENT_DEVICE_PACKAGE,
                )
                .await
                .map_err(|cause| {
                    errors::host_failed(host.id(), "installing agent tools", cause.to_json())
                })?;
                simlock
                    .close(
                        simlock::Cli {
                            node: &node,
                            entry: &entry.entry_path,
                        },
                        device_id,
                    )
                    .await?;
            }
            _ => {
                return Err(errors::host_unavailable(
                    host.id(),
                    Some(host.label()),
                    "Unknown host.",
                ));
            }
        }
        let host_id = ready.host_id.clone();
        let device_id = device_id.to_owned();
        self.publish(move |state| {
            for device in &mut state.devices {
                let same = device.get("hostId").and_then(Value::as_str) == Some(host_id.as_str())
                    && device.get("id").and_then(Value::as_str) == Some(device_id.as_str());
                if same {
                    device
                        .as_object_mut()
                        .expect("an object")
                        .insert("booted".to_owned(), json!(false));
                }
            }
        });
        Ok(())
    }

    /// `resolveDevice`: the ready host and the device, listing again when the
    /// state does not hold it.
    async fn resolve_device(
        &self,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<(Arc<Host>, Readiness, Value), Value> {
        let host = self.resolve_host(host_id)?;
        let ready = self.readiness(&host).await?;
        if let Some(device) = self.find_device(host.id(), device_id) {
            return Ok((host, ready, device));
        }
        self.refresh(&host, &ready).await?;
        let device = self
            .find_device(host.id(), device_id)
            .ok_or_else(|| errors::not_found(host.id(), device_id))?;
        Ok((host, ready, device))
    }

    /// `detail`: the settings and foreground app a device reports.
    pub async fn detail(
        &self,
        host_id: Option<&str>,
        device_id: &str,
        now: &str,
    ) -> Result<Value, Value> {
        self.reconcile().await?;
        let (_, ready, device) = Box::pin(self.resolve_device(host_id, device_id)).await?;
        let platform = device
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let device_id = device
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(device_id)
            .to_owned();
        let (settings, foreground) = ready.target().read_detail(platform, &device_id).await;
        Ok(json!({
            "hostId": ready.host_id,
            "deviceId": device_id,
            "settings": settings,
            "foregroundApp": foreground,
            "readAt": now,
        }))
    }

    /// `action`: run the typed action, then read the detail back.
    pub async fn action(
        &self,
        host_id: Option<&str>,
        device_id: &str,
        action: &Action,
        now: &str,
    ) -> Result<Value, Value> {
        self.reconcile().await?;
        let (_, ready, device) = Box::pin(self.resolve_device(host_id, device_id)).await?;
        let platform = device
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let device_id = device
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(device_id)
            .to_owned();
        ready
            .target()
            .run_action(&platform, &device_id, action)
            .await?;
        let (settings, foreground) = ready.target().read_detail(&platform, &device_id).await;
        Ok(json!({
            "hostId": ready.host_id,
            "deviceId": device_id,
            "settings": settings,
            "foregroundApp": foreground,
            "readAt": now,
        }))
    }

    /// `screenshot`: a PNG of the device as it is now, with the device
    /// summary it was taken from. The device-hub route and the agent's device
    /// tools read this; it is not one of the RPC methods.
    pub async fn screenshot(
        &self,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<(Value, Vec<u8>), Value> {
        self.reconcile().await?;
        let (host, ready, device) = Box::pin(self.resolve_device(host_id, device_id)).await?;
        let bytes = match (&ready.operations, &*host) {
            (Operations::Hub(hub), _) => {
                let host_device = device_from_summary(&device)
                    .ok_or_else(|| errors::not_found(host.id(), device_id))?;
                hub.screenshot(&host_device).await?
            }
            (Operations::Eas(_), Host::Eas(eas)) => {
                eas.screenshot(
                    device
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or(device_id),
                )
                .await?
            }
            // agent-device takes a Simlock screenshot through the gateway;
            // this port does not drive that command yet.
            (Operations::Simlock(_), _) => {
                return Err(errors::operation_failed(
                    "screenshot",
                    errors::OperationReason::RequestFailed,
                    None,
                    json!("Screenshots of Simlock devices are not available from this server."),
                ));
            }
            _ => {
                return Err(errors::host_unavailable(
                    host.id(),
                    Some(host.label()),
                    "Unknown host.",
                ));
            }
        };
        // The hub can answer with a partial body; a truncated PNG would reach
        // the panel as a broken image.
        let png = hub::extract_png(&bytes).ok_or_else(|| {
            errors::operation_failed(
                "screenshot",
                errors::OperationReason::HubRejected,
                None,
                json!(format!(
                    "The hub returned {} bytes without a complete PNG.",
                    bytes.len()
                )),
            )
        })?;
        Ok((device, png.to_vec()))
    }

    /// The agent daemon a device is driven through: its base URL, its token
    /// and the device id that daemon selects the device by. The agent's device
    /// tools read this; it is not one of the RPC methods.
    pub async fn agent_endpoint(
        &self,
        host_id: Option<&str>,
        device_id: &str,
    ) -> Result<(String, String, String), Value> {
        self.reconcile().await?;
        if !self.flags()?.agent_access_enabled {
            return Err(errors::host_unavailable(
                host_id.unwrap_or(LOCAL_DEVICE_HOST_ID),
                None,
                "Agent device access is off. Turn it on in the Device panel.",
            ));
        }
        let (host, ready, device) = self.resolve_device(host_id, device_id).await?;
        let resolved = device
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(device_id)
            .to_owned();
        match (&ready.operations, &*host) {
            (Operations::Eas(_), Host::Eas(eas)) => eas.agent_endpoint(&resolved),
            (Operations::Hub(_), _) => match &ready.agent {
                Some((base_url, token, _)) => Ok((base_url.clone(), token.clone(), resolved)),
                None => Err(errors::host_unavailable(
                    host.id(),
                    Some(host.label()),
                    "Its agent daemon is not running. Turn agent device access on and open the device again.",
                )),
            },
            // A Simlock device is driven by the agent-device CLI against the
            // gateway, not by a daemon of this server's.
            _ => Err(errors::host_unavailable(
                host.id(),
                Some(host.label()),
                "This host does not expose an agent daemon.",
            )),
        }
    }

    /// `testHost`: probe one configured SSH host without adding it.
    pub async fn test_host(&self, config: ssh::Config) -> Result<Value, Value> {
        let environment_id = std::fs::read_to_string(self.state_dir.join("environment-id"))
            .unwrap_or_else(|_| self.state_dir.to_string_lossy().into_owned());
        let owner = ssh::owner_for(
            environment_id.trim(),
            &self.state_dir.to_string_lossy(),
            &config.id,
        );
        config.probe(&owner).await
    }

    /// `easAccount`: the Expo account a credential signs in as.
    pub async fn eas_account(
        &self,
        host_id: Option<&str>,
        entered: Option<&SecretValue>,
    ) -> Result<Value, Value> {
        let saved = match host_id {
            None => SecretValue::Literal(String::new()),
            Some(host_id) => settings::saved_eas_token(&self.state_dir, host_id)
                .map_err(|failed| errors::eas_account_failed(failed.0))?,
        };
        let value = entered.cloned().unwrap_or(saved);
        let credential = eas::resolve_credential(&value).map_err(|error| {
            errors::eas_account_failed(
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("The Expo credential could not be read."),
            )
        })?;
        let source = credential.source;
        let viewer = eas::Api::new(credential)
            .viewer()
            .await
            // Only bounded text reaches the browser: a category for what Expo
            // answered, never Expo's own text.
            .map_err(|error| errors::eas_account_failed(&expo_reason(&error)))?;
        Ok(json!({
            "signedInAs": viewer.get("name").cloned().unwrap_or(Value::Null),
            "credentialSource": match source {
                eas::Source::Settings => "settings",
                eas::Source::Env => "env",
                eas::Source::EasLogin => "eas-login",
            },
            "apps": viewer.get("apps").cloned().unwrap_or(json!([])),
        }))
    }

    /// `simlockIdentity`: who a Simlock gateway says a token is.
    pub async fn simlock_identity(
        &self,
        host_id: Option<&str>,
        gateway_url: Option<&str>,
        entered: Option<&SecretValue>,
    ) -> Result<Value, Value> {
        let machine = {
            let base = std::env::var("AGENT_DEVICE_DAEMON_BASE_URL").ok();
            let auth = std::env::var("AGENT_DEVICE_DAEMON_AUTH_TOKEN").ok();
            simlock::machine_token(base.as_deref(), auth.as_deref())
        };
        let gateway = gateway_url
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
            .or_else(|| machine.as_ref().map(|(gateway, _)| gateway.clone()))
            .map(|url| url.trim_end_matches('/').to_owned());
        let Some(gateway) = gateway else {
            return Err(errors::simlock_identity_failed(
                "This machine's agent-device does not point at a Simlock gateway.",
            ));
        };
        let saved = match host_id {
            None => None,
            Some(host_id) => settings::saved_simlock_host(&self.state_dir, host_id)
                .map_err(|_| errors::simlock_identity_failed("Could not read the saved token."))?,
        };
        let had_saved_token = saved.as_ref().is_some_and(
            |(_, token)| !matches!(token, SecretValue::Literal(value) if value.is_empty()),
        );
        let token = match entered {
            Some(SecretValue::Literal(literal)) if !literal.is_empty() => {
                Some((literal.clone(), "entered".to_owned()))
            }
            Some(SecretValue::Reference { provider, .. }) => {
                return Err(errors::simlock_identity_failed(
                    &errors::secret_unresolved_message(provider),
                ));
            }
            _ => {
                let saved = saved
                    .as_ref()
                    .map(|(gateway, token)| (gateway.as_str(), token));
                simlock::resolve_token(&gateway, saved)
                    .map_err(|error| {
                        errors::simlock_identity_failed(
                            error
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("Could not read the saved token."),
                        )
                    })?
                    .map(|(token, source)| {
                        (
                            token,
                            match source {
                                simlock::Source::Settings => "settings".to_owned(),
                                simlock::Source::Env => "env".to_owned(),
                            },
                        )
                    })
            }
        };
        let Some((token, source)) = token else {
            return Err(errors::simlock_identity_failed(if had_saved_token {
                "The saved token is for another gateway. Enter one for this gateway."
            } else {
                "No agent token for this gateway on this machine."
            }));
        };
        let owner = if source == "env" {
            "this machine"
        } else {
            "this environment"
        };
        let (name, role) = simlock::identity(&gateway, &token)
            .await
            .map_err(|failure| {
                errors::simlock_identity_failed(&simlock::describe_gateway_failure(
                    failure, &gateway, owner,
                ))
            })?;
        if role != "agent" {
            return Err(errors::simlock_identity_failed(&format!(
                "That is a {role} token. Create one with --role agent."
            )));
        }
        Ok(json!({
            "gatewayUrl": gateway,
            "signedInAs": name,
            "tokenSource": source,
        }))
    }
}

/// What `easAccount` reports for an `ExpoApiError`, which never quotes Expo.
fn expo_reason(error: &Value) -> String {
    if error.get("_tag").and_then(Value::as_str) != Some("ExpoApiError") {
        return error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("The Expo account check could not be completed.")
            .to_owned();
    }
    let status = error.get("status").and_then(Value::as_u64);
    if status == Some(401) || status == Some(403) {
        return format!("Expo rejected the credential (HTTP {}).", status.unwrap());
    }
    if error.get("rejected").and_then(Value::as_bool) == Some(true) {
        "Expo refused the account check.".to_owned()
    } else {
        "Could not complete the Expo account check.".to_owned()
    }
}

/// `/^\s*V\S*[ \t]+libx264(?:[ \t]|$)/m` over `ffmpeg -encoders`.
fn lists_libx264(output: &str) -> bool {
    output.lines().any(|line| {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('V') else {
            return false;
        };
        // `\S*` then one or more spaces or tabs.
        let flags: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
        let rest = &rest[flags.len()..];
        let spaces = rest.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if spaces == 0 {
            return false;
        }
        let rest = &rest[spaces..];
        match rest.strip_prefix("libx264") {
            None => false,
            Some(after) => after.is_empty() || after.starts_with([' ', '\t']),
        }
    })
}

fn device_from_summary(device: &Value) -> Option<HostDevice> {
    Some(HostDevice {
        id: device.get("id")?.as_str()?.to_owned(),
        name: device.get("name")?.as_str()?.to_owned(),
        version: device.get("version")?.as_str()?.to_owned(),
        platform: device.get("platform")?.as_str()?.to_owned(),
        booted: device.get("booted")?.as_bool()?,
        physical: device.get("physical")?.as_bool()?,
    })
}

/// The six hex characters the original's session names end with.
fn random_suffix() -> String {
    let mut bytes = [0u8; 3];
    getrandom::fill(&mut bytes).expect("random bytes");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Await every future, as `Effect.forEach` with a concurrency does.
async fn futures_lite_join<F: Future<Output = ()>>(futures: Vec<F>) {
    // tokio::join! takes a fixed arity, so a chunk is awaited in order; the
    // concurrency bound is what the original's listing guarantees.
    for future in futures {
        future.await;
    }
}

/// What a ready host lends the operations that run against it.
pub struct Readiness {
    pub host_id: String,
    pub node_path: PathBuf,
    pub operations: Operations,
    pub serve_sim_ax_settings: Option<PathBuf>,
    pub serve_sim_cli: Option<PathBuf>,
    pub runner: Runner,
    /// Hosts that route their own streams never encode emulator video here.
    pub routes_own_stream: bool,
    /// The agent daemon's origin, its token and the agent-device entry, when
    /// agent device access is on and the host has one.
    pub agent: Option<(String, String, PathBuf)>,
}

impl Readiness {
    fn target(&self) -> Target {
        Target {
            runner: self.runner.clone(),
            node_path: self.node_path.clone(),
            serve_sim_ax_settings: self.serve_sim_ax_settings.clone(),
            serve_sim_cli: self.serve_sim_cli.clone(),
        }
    }
}

/// Where a ready host's device operations go.
pub enum Operations {
    Hub(Hub),
    Eas(eas::Api),
    /// The gateway's agent token, which every Simlock call carries.
    Simlock(String),
}

/// How long the forwarded hub of an SSH host has to answer before the start
/// is called off: a remote hub has just been installed and launched, so the
/// first answer can be slow.
const SSH_FORWARD_READY_MS: u64 = 60_000;

#[cfg(test)]
mod tests {
    use super::*;

    fn flags() -> settings::Flags {
        settings::Flags {
            enabled: true,
            agent_access_enabled: false,
            onboarding_completed: true,
        }
    }

    #[test]
    fn the_wire_state_splits_hosts_by_kind() {
        let mut published = Published::new(
            &flags(),
            vec![
                json!({"id": "local", "kind": "local"}),
                json!({"id": "mac", "kind": "ssh"}),
                json!({"id": "cloud", "kind": "eas"}),
                json!({"id": "lab", "kind": "simlock"}),
            ],
        );
        published.revision = 3;
        let wire = published.to_wire();
        assert_eq!(wire["hosts"].as_array().unwrap().len(), 2);
        assert_eq!(wire["easHosts"][0]["id"], json!("cloud"));
        assert_eq!(wire["simlockHosts"][0]["id"], json!("lab"));
        assert_eq!(wire["hostStatus"], json!("idle"));
        assert_eq!(wire["hubBasePath"], json!("/api/device-hub"));
        assert_eq!(wire["revision"], json!(3));
        // Optional fields are absent rather than null.
        assert!(wire.get("hostStatusDetail").is_none());
        assert!(wire.get("bootingDevices").is_none());
    }

    #[test]
    fn a_disabled_state_says_so() {
        let published = Published::new(
            &settings::Flags {
                enabled: false,
                agent_access_enabled: false,
                onboarding_completed: false,
            },
            Vec::new(),
        );
        let wire = published.to_wire();
        assert_eq!(wire["hostStatus"], json!("disabled"));
        assert_eq!(wire["onboardingCompleted"], json!(false));
        assert_eq!(wire["agentAccessEnabled"], json!(false));
        assert_eq!(wire["revision"], json!(0));
    }

    #[test]
    fn a_host_status_carries_only_what_it_has() {
        let bare = HostStatus {
            status: "idle".to_owned(),
            ..HostStatus::default()
        };
        assert_eq!(bare.to_json(), json!({"status": "idle"}));
        let partial = HostStatus {
            status: "ready".to_owned(),
            detail: Some("Could not list AVDs.".to_owned()),
            android_discovery_incomplete: true,
            incomplete_platforms: vec!["ios".to_owned()],
        };
        assert_eq!(
            partial.to_json(),
            json!({
                "status": "ready",
                "detail": "Could not list AVDs.",
                "androidDiscoveryIncomplete": true,
                "incompletePlatforms": ["ios"],
            })
        );
    }

    #[test]
    fn a_sessions_key_is_its_identity() {
        let session = Session {
            thread_id: "t1".to_owned(),
            host_id: "local".to_owned(),
            device_id: "udid".to_owned(),
            platform: "ios".to_owned(),
            opened_at: "2026-01-01T00:00:00Z".to_owned(),
        };
        assert_eq!(
            session.key(),
            "local\u{0}udid\u{0}t1\u{0}2026-01-01T00:00:00Z".to_owned()
        );
        let reopened = Session {
            opened_at: "2026-01-01T00:01:00Z".to_owned(),
            ..session.clone()
        };
        assert_ne!(session.key(), reopened.key());
        assert_eq!(session.to_json()["threadId"], json!("t1"));
    }

    #[test]
    fn the_libx264_line_is_recognised() {
        let encoders = " V..... libx264              H.264\n V..... libx265              H.265";
        assert!(lists_libx264(encoders));
        // A decoder line, or a name that only starts with libx264, does not
        // count.
        assert!(!lists_libx264(" A..... aac                  AAC"));
        assert!(!lists_libx264(" V..... libx264rgb           H.264 rgb"));
        assert!(!lists_libx264("libx264"));
        assert!(lists_libx264("V..... libx264"));
    }

    #[test]
    fn an_expo_failure_never_quotes_expos_own_text() {
        let rejected = json!({
            "_tag": "ExpoApiError",
            "status": 401,
            "detail": "the access token was rejected (HTTP 401)",
        });
        assert_eq!(
            expo_reason(&rejected),
            "Expo rejected the credential (HTTP 401)."
        );
        let refused = json!({"_tag": "ExpoApiError", "rejected": true, "detail": "no seats"});
        assert_eq!(expo_reason(&refused), "Expo refused the account check.");
        let uncertain = json!({"_tag": "ExpoApiError", "detail": "unreachable"});
        assert_eq!(
            expo_reason(&uncertain),
            "Could not complete the Expo account check."
        );
        // A credential error's own guidance is what the user acts on.
        let not_signed_in = eas::not_signed_in();
        assert!(expo_reason(&not_signed_in).starts_with("No Expo credential on the server"));
    }

    #[test]
    fn a_device_summary_round_trips() {
        let device = HostDevice {
            id: "udid".to_owned(),
            name: "iPhone".to_owned(),
            version: "iOS 18.0".to_owned(),
            platform: "ios".to_owned(),
            booted: true,
            physical: false,
        };
        let summary = device.to_summary("local");
        assert_eq!(summary["hostId"], json!("local"));
        assert_eq!(device_from_summary(&summary), Some(device));
        assert_eq!(device_from_summary(&json!({"id": "x"})), None);
    }

    #[test]
    fn a_random_suffix_is_six_hex_characters() {
        let suffix = random_suffix();
        assert_eq!(suffix.len(), 6);
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(suffix, random_suffix());
    }

    #[tokio::test]
    async fn a_publish_bumps_the_revision_and_reaches_subscribers() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        let (initial, mut updates) = service.subscribe();
        assert_eq!(initial["revision"], json!(0));
        service.publish(|state| state.onboarding_completed = true);
        let next = updates.recv().await.expect("an update");
        assert_eq!(next["revision"], json!(1));
        assert_eq!(next["onboardingCompleted"], json!(true));
        assert_eq!(service.snapshot()["revision"], json!(1));
    }

    #[tokio::test]
    async fn a_status_for_an_unknown_host_changes_nothing() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        let before = service.snapshot();
        let after = service.set_host_status("nobody", "ready", None);
        assert_eq!(before["revision"], after["revision"]);
        assert_eq!(after["hostStatuses"], json!({}));
    }

    #[tokio::test]
    async fn an_unknown_host_is_refused_by_name() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        let Err(error) = service.resolve_host(Some("mac")) else {
            panic!("an unknown host should be refused");
        };
        assert_eq!(error["_tag"], json!("DeviceHostUnavailableError"));
        assert_eq!(
            error["message"],
            json!("Device host mac is unavailable: Unknown host.")
        );
    }

    #[tokio::test]
    async fn the_local_host_is_always_in_the_registry() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        service.reconcile().await.expect("reconciled");
        let hosts = service.all_hosts();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].id(), "local");
        assert_eq!(hosts[0].kind(), "local");
        let state = service.snapshot();
        assert_eq!(state["hosts"][0]["kind"], json!("local"));
        assert_eq!(state["hosts"][0]["label"], json!("This machine"));
    }

    #[tokio::test]
    async fn a_configured_ssh_host_joins_the_registry() {
        let directory = tempfile::tempdir().expect("a temp dir");
        std::fs::write(
            directory.path().join("settings.json"),
            json!({
                "deviceHosts": [{"id": "mac", "label": "Studio Mac", "target": "mac.local"}],
            })
            .to_string(),
        )
        .expect("settings");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        service.reconcile().await.expect("reconciled");
        let ids: Vec<String> = service
            .all_hosts()
            .iter()
            .map(|host| host.id().to_owned())
            .collect();
        assert_eq!(ids, vec!["local".to_owned(), "mac".to_owned()]);
        let state = service.snapshot();
        assert_eq!(state["hosts"][1]["id"], json!("mac"));
        assert_eq!(state["hosts"][1]["kind"], json!("ssh"));
    }

    #[tokio::test]
    async fn a_host_that_goes_away_takes_its_devices_and_sessions() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let settings_path = directory.path().join("settings.json");
        std::fs::write(
            &settings_path,
            json!({"deviceHosts": [{"id": "mac", "label": "Mac", "target": "mac.local"}]})
                .to_string(),
        )
        .expect("settings");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        service.reconcile().await.expect("reconciled");
        service.publish(|state| {
            state.devices.push(json!({"hostId": "mac", "id": "udid"}));
            state.sessions.push(Session {
                thread_id: "t1".to_owned(),
                host_id: "mac".to_owned(),
                device_id: "udid".to_owned(),
                platform: "ios".to_owned(),
                opened_at: "now".to_owned(),
            });
            state
                .host_statuses
                .insert("mac".to_owned(), HostStatus::default());
        });
        std::fs::write(&settings_path, json!({"deviceHosts": []}).to_string()).expect("settings");
        service.reconcile().await.expect("reconciled");
        let state = service.snapshot();
        assert_eq!(state["devices"], json!([]));
        assert_eq!(state["sessions"], json!([]));
        assert_eq!(state["hostStatuses"], json!({}));
    }

    #[tokio::test]
    async fn configure_writes_the_flags_and_publishes_them() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        // Support stays off, so the listing that follows starts nothing.
        service
            .configure(None, None, Some(true))
            .await
            .expect("configured");
        let state = service.snapshot();
        assert_eq!(state["onboardingCompleted"], json!(true));
        assert_eq!(state["hostStatus"], json!("disabled"));
        let flags = settings::flags(directory.path()).expect("flags");
        assert!(!flags.enabled);
        assert!(flags.onboarding_completed);
        // Turning it off clears the devices and the sessions.
        service.publish(|state| {
            state.devices.push(json!({"hostId": "local", "id": "udid"}));
            state.sessions.push(Session {
                thread_id: "t1".to_owned(),
                host_id: "local".to_owned(),
                device_id: "udid".to_owned(),
                platform: "ios".to_owned(),
                opened_at: "now".to_owned(),
            });
        });
        service
            .configure(Some(false), None, None)
            .await
            .expect("off");
        let state = service.snapshot();
        assert_eq!(state["hostStatus"], json!("disabled"));
        assert_eq!(state["devices"], json!([]));
        assert_eq!(state["sessions"], json!([]));
        assert_eq!(state["onboardingCompleted"], json!(true));
    }

    #[tokio::test]
    async fn a_listing_with_support_off_only_answers_the_state() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        let state = service.list().await.expect("a listing");
        assert_eq!(state["hostStatus"], json!("disabled"));
        assert_eq!(state["devices"], json!([]));
    }

    #[tokio::test]
    async fn readiness_with_support_off_says_how_to_turn_it_on() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let service = Service::new(directory.path(), directory.path(), directory.path());
        service.reconcile().await.expect("reconciled");
        let host = service.resolve_host(None).expect("the local host");
        let Err(error) = service.readiness(&host).await else {
            panic!("readiness should be refused while support is off");
        };
        assert!(
            error["reason"]
                .as_str()
                .unwrap()
                .starts_with("Device support is off.")
        );
    }

    #[tokio::test]
    async fn one_service_is_shared_per_state_directory() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let first = shared(directory.path(), directory.path(), directory.path());
        let second = shared(directory.path(), directory.path(), directory.path());
        assert!(Arc::ptr_eq(&first, &second));
        let (_, mut updates) = second.subscribe();
        first.publish(|state| state.onboarding_completed = true);
        let seen = updates.recv().await.expect("an update");
        assert_eq!(seen["onboardingCompleted"], json!(true));
    }
}
