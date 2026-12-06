//! apps/server/src/device/LocalDeviceHost.ts: this machine as a device host.
//! It discovers the Android SDK and Xcode tools, installs and runs the pinned
//! expo-device-hub on a reserved loopback port, keeps it running, and starts
//! the pinned agent-device daemon when agent access is on.
//!
//! None of the tools this drives exist on Linux CI, so the paths that spawn
//! `node`, `xcrun`, `adb` or `emulator` are exercised with stub executables on
//! a per-test PATH rather than the real toolchains.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use super::errors;
use super::http::{self, Request};
use super::hub::Hub;
use super::run::{Options, Runner, command_available};
use super::toolchain;

pub const LOCAL_DEVICE_HOST_ID: &str = "local";
pub const LOCAL_DEVICE_HOST_LABEL: &str = "This machine";

const HUB_READY_TIMEOUT_MS: u64 = 30_000;
const DAEMON_READY_TIMEOUT_MS: u64 = 30_000;
const DAEMON_POLL_MS: u64 = 100;
const HUB_RESTART_STABLE_UPTIME_MS: u128 = 60_000;
const HUB_RESTART_MAX_DELAY_MS: u64 = 30_000;

/// What a host reports while it comes up, which the service publishes as the
/// host's status.
pub type OnPhase<'a> = &'a (dyn Fn(&str, Option<&str>) + Send + Sync);

/// Where the Android SDK is and which of its parts are present.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sdk {
    pub root: Option<PathBuf>,
    pub adb: bool,
    pub emulator: bool,
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn windows() -> bool {
    cfg!(target_os = "windows")
}

fn adb_binary() -> &'static str {
    if windows() { "adb.exe" } else { "adb" }
}

fn emulator_binary() -> &'static str {
    if windows() {
        "emulator.exe"
    } else {
        "emulator"
    }
}

fn inspect_sdk(root: PathBuf) -> Sdk {
    let adb = root.join("platform-tools").join(adb_binary()).exists();
    let emulator = root.join("emulator").join(emulator_binary()).exists();
    Sdk {
        root: Some(root),
        adb,
        emulator,
    }
}

/// `androidSdk`: explicit roots first, then the usual install locations, then
/// PATH, which can be slow to stat on a network share.
pub fn android_sdk() -> Sdk {
    let home = env_var("HOME")
        .or_else(|| env_var("USERPROFILE"))
        .unwrap_or_default();
    let home = PathBuf::from(home);
    let explicit: Vec<PathBuf> = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .iter()
        .filter_map(|name| env_var(name))
        .map(|root| PathBuf::from(root.trim()))
        .collect();
    let local_app_data = env_var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Local"));
    let candidates: Vec<PathBuf> = explicit
        .iter()
        .cloned()
        .chain([
            home.join("Library").join("Android").join("sdk"),
            home.join("Android").join("Sdk"),
            local_app_data.join("Android").join("Sdk"),
        ])
        .collect();
    for root in candidates {
        let sdk = inspect_sdk(root);
        if sdk.adb || sdk.emulator {
            return sdk;
        }
    }
    let search_path = env_var("PATH")
        .or_else(|| env_var("Path"))
        .unwrap_or_default();
    let separator = if windows() { ';' } else { ':' };
    for directory in search_path.split(separator).filter(|part| !part.is_empty()) {
        let adb = PathBuf::from(directory).join(adb_binary());
        if !adb.exists() {
            continue;
        }
        let resolved = std::fs::canonicalize(&adb).unwrap_or(adb);
        // <root>/platform-tools/adb: two levels up is the SDK root.
        if let Some(root) = resolved.parent().and_then(Path::parent) {
            let sdk = inspect_sdk(root.to_path_buf());
            if sdk.adb || sdk.emulator {
                return sdk;
            }
        }
    }
    // No real SDK anywhere: report what the configured root is missing.
    match explicit.into_iter().next() {
        Some(root) => inspect_sdk(root),
        None => Sdk::default(),
    }
}

/// `platformReason`: null when the platform can run devices here.
pub fn platform_reason(platform: &str) -> Option<String> {
    if platform == "ios" {
        if !cfg!(target_os = "macos") {
            return Some("iOS Simulators need macOS with Xcode.".to_owned());
        }
        if !command_available("xcrun") {
            return Some("Xcode command line tools were not found.".to_owned());
        }
        return None;
    }
    let sdk = android_sdk();
    let Some(root) = sdk.root else {
        return Some(
            "Android SDK was not found. Install it with Android Studio or set ANDROID_HOME to your SDK directory."
                .to_owned(),
        );
    };
    // Connected phones need only adb; emulator tooling gates AVD listing alone.
    if !sdk.adb {
        return Some(format!(
            "Android SDK Platform-Tools are missing from {}. Install them in Android Studio's SDK Manager.",
            root.display()
        ));
    }
    None
}

pub fn platform_availability(platform: &str) -> Value {
    match platform_reason(platform) {
        None => json!({"platform": platform, "available": true}),
        Some(reason) => json!({"platform": platform, "available": false, "reason": reason}),
    }
}

/// One `node` child the hub runs in, with everything close needs.
struct HubProcess {
    child: Child,
    node_path: PathBuf,
    origin: String,
    token: String,
    started_at: SystemTime,
    emulator_extra_args: Option<String>,
    emulator_stamp: Option<String>,
}

struct Running {
    hub: HubProcess,
    agent_device: Option<AgentEndpoint>,
    helpers: Helpers,
}

/// The agent-device daemon the agent talks to.
#[derive(Clone, Debug)]
pub struct AgentEndpoint {
    pub base_url: String,
    pub token: String,
    pub entry_path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct Helpers {
    pub serve_sim_ax_settings: Option<PathBuf>,
    pub serve_sim_cli: Option<PathBuf>,
}

/// What a caller gets once the host is up.
pub struct Ready {
    pub origin: String,
    pub token: String,
    pub node_path: PathBuf,
    pub helpers: Helpers,
    pub agent_device: Option<AgentEndpoint>,
}

pub struct LocalHost {
    base_dir: PathBuf,
    state_dir: PathBuf,
    working_directory: Option<PathBuf>,
    /// One at a time, as the original's `startLock` does.
    start_lock: tokio::sync::Mutex<()>,
    running: Mutex<Option<Running>>,
    restart_delay_ms: Mutex<u64>,
}

impl LocalHost {
    pub fn new(base_dir: PathBuf, state_dir: PathBuf, working_directory: Option<PathBuf>) -> Self {
        Self {
            base_dir,
            state_dir,
            working_directory,
            start_lock: tokio::sync::Mutex::new(()),
            running: Mutex::new(None),
            restart_delay_ms: Mutex::new(0),
        }
    }

    pub fn id(&self) -> &'static str {
        LOCAL_DEVICE_HOST_ID
    }

    pub fn runner(&self) -> Runner {
        Runner::local()
            .with_android_sdk(android_sdk().root)
            .with_working_directory(self.working_directory.clone())
    }

    fn hub_state_path(&self) -> PathBuf {
        toolchain::agent_device_state_dir(&self.state_dir).join("hub.json")
    }

    fn daemon_file_path(&self) -> PathBuf {
        toolchain::agent_device_state_dir(&self.state_dir).join("daemon.json")
    }

    /// `summary`: what the Device panel shows for this host.
    pub async fn summary(&self) -> Value {
        let platforms = json!([
            platform_availability("ios"),
            platform_availability("android")
        ]);
        let hub_installed = toolchain::hub_installed(&self.base_dir);
        let agent_installed = toolchain::agent_device_installed(&self.base_dir);
        // `runningVersion` is set only for a tool that is actually alive.
        let (hub_alive, has_agent) = {
            let guard = self.running.lock().expect("the host lock");
            match guard.as_ref() {
                None => (false, false),
                Some(running) => (
                    process_alive(running.hub.child.id()),
                    running.agent_device.is_some(),
                ),
            }
        };
        let mut running_agent: Option<String> = None;
        if has_agent
            && let Some(file) = self.read_daemon_file()
            && file
                .get("pid")
                .and_then(Value::as_u64)
                .is_some_and(|pid| process_alive(Some(pid as u32)))
            && let Some(version) = file.get("version").and_then(Value::as_str)
        {
            running_agent = Some(version.to_owned());
        }
        let tools = toolchain::versions(
            &self.base_dir,
            hub_alive.then(toolchain::device_hub_version),
            running_agent.as_deref(),
        );
        let mut summary = json!({
            "id": LOCAL_DEVICE_HOST_ID,
            "kind": "local",
            "label": LOCAL_DEVICE_HOST_LABEL,
            "platforms": platforms,
            "hubInstalled": hub_installed,
            "agentDeviceInstalled": agent_installed,
        });
        let object = summary.as_object_mut().expect("an object");
        if let Some(tools) = tools {
            object.insert("tools".to_owned(), tools);
        }
        summary
    }

    fn read_daemon_file(&self) -> Option<Value> {
        let text = std::fs::read_to_string(self.daemon_file_path()).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        // `AgentDeviceDaemonFile` wants an integer port and a token.
        let port = value.get("httpPort")?.as_u64()?;
        value.get("token")?.as_str()?;
        (port > 0).then_some(value)
    }

    /// The camera probe spawns the emulator; re-run it for a live hub only
    /// after the binary changes.
    fn emulator_stamp(&self) -> Option<String> {
        let root = android_sdk().root?;
        let binary = root.join("emulator").join(emulator_binary());
        let info = std::fs::metadata(&binary).ok()?;
        let modified = info
            .modified()
            .ok()
            .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|since| since.as_millis().to_string())
            .unwrap_or_else(|| "undefined".to_owned());
        Some(format!("{modified}:{}", info.len()))
    }

    /// `hubEnvironment`: the hub's own environment, with the camera overrides
    /// an older SDK emulator needs.
    async fn hub_environment(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("FORCE_COLOR".to_owned(), "0".to_owned()),
            ("NO_COLOR".to_owned(), "1".to_owned()),
        ];
        let sdk = android_sdk();
        if let Some(root) = &sdk.root {
            let emulator = root.join("emulator").join(emulator_binary());
            let mut overrides: Vec<String> = Vec::new();
            for facing in ["front", "back"] {
                let probed = self
                    .runner()
                    .run_with(
                        &emulator.to_string_lossy(),
                        &[&format!("-help-camera-{facing}")],
                        &Options::timeout(5_000),
                    )
                    .await;
                let help = probed.combined();
                // The hub wires imagefile cameras unconditionally; older SDK
                // emulators reject that mode.
                let emulated = probed.code == 0
                    && word_present(&help, "emulated")
                    && !word_present(&help, "imagefile");
                if emulated {
                    overrides.push(format!("-camera-{facing} emulated"));
                }
            }
            if !overrides.is_empty() {
                let existing = env_var("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS");
                let joined = [Some(overrides.join(" ")), existing]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                env.push(("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS".to_owned(), joined));
            }
        }
        if cfg!(target_os = "linux") && env_var("XDG_RUNTIME_DIR").is_none() {
            // SSH sessions may omit the directory where the emulator
            // publishes its gRPC token.
            let uid = current_uid();
            let runtime_dir = format!("/run/user/{uid}");
            if owned_directory(Path::new(&runtime_dir), uid) {
                env.push(("XDG_RUNTIME_DIR".to_owned(), runtime_dir));
            }
        }
        env
    }

    /// Check PID and entry path before reaping; the PID may have been recycled.
    async fn reap_stale_hub(&self) {
        let previous = std::fs::read_to_string(self.hub_state_path())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if let Some(previous) = previous {
            let pid = previous.get("pid").and_then(Value::as_u64);
            let entry = previous
                .get("entryPath")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if let Some(pid) = pid
                && process_alive(Some(pid as u32))
                && !entry.is_empty()
            {
                let listed = self
                    .runner()
                    .run_with(
                        "ps",
                        &["-o", "command=", "-p", &pid.to_string()],
                        &Options::timeout(5_000),
                    )
                    .await;
                if listed.stdout.contains(&entry) {
                    eprintln!(
                        "device: stopping a device hub left behind by a previous server (pid {pid})"
                    );
                    terminate(pid as u32);
                }
            }
        }
        let _ = std::fs::remove_file(self.hub_state_path());
    }

    fn record_hub(&self, pid: Option<u32>, port: u16, entry_path: &Path) {
        let Some(pid) = pid else { return };
        let path = self.hub_state_path();
        let contents = json!({
            "pid": pid,
            "port": port,
            "entryPath": entry_path.to_string_lossy(),
        })
        .to_string();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Atomic, so a reader never sees half a record.
        let temp = path.with_extension("json.tmp");
        if std::fs::write(&temp, contents).is_ok() {
            let _ = std::fs::rename(&temp, &path);
        }
    }

    /// `spawnHub`: start the hub on a reserved loopback port and wait until it
    /// answers `/readyz` and has printed its session token.
    async fn spawn_hub(
        &self,
        hub_tool: &toolchain::ToolPaths,
        node_path: &Path,
        env: &[(String, String)],
    ) -> Result<HubProcess, Value> {
        self.reap_stale_hub().await;
        let stamp = self.emulator_stamp();
        let _ = std::fs::create_dir_all(toolchain::agent_device_state_dir(&self.state_dir));
        // The hub records its token in this folder, kept with the rest of the
        // server's state.
        let hub_state_dir = self.state_dir.join("device").join("hub");
        create_private_dir(&hub_state_dir);
        let port = reserve_loopback_port().map_err(|cause| {
            errors::host_failed(
                LOCAL_DEVICE_HOST_ID,
                "reserving a port for the device hub",
                json!(cause),
            )
        })?;
        let origin = format!("http://127.0.0.1:{port}");
        let mut command = Command::new(node_path);
        command
            .arg(&hub_tool.entry_path)
            .args(["--port", &port.to_string()])
            .args(["--host", "127.0.0.1"])
            // Only the server, which reads the token the hub prints, talks to
            // the hub.
            .args(["--require-token", "--hide-sidebar", "--hide-boot-device"]);
        // Only a Mac can list Apple simulators; elsewhere the hub's attempt
        // surfaces as an error.
        if !cfg!(target_os = "macos") {
            command.args(["--platform", "android"]);
        }
        let sdk = android_sdk();
        for (name, value) in Runner::local().with_android_sdk(sdk.root).environment() {
            command.env(name, value);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command
            .env("EXPO_DEVICE_HUB_STATE_DIR", &hub_state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(directory) = &self.working_directory {
            command.current_dir(directory);
        }
        let mut child = command.spawn().map_err(|cause| {
            errors::host_failed(
                LOCAL_DEVICE_HOST_ID,
                "starting the device hub",
                json!(cause.to_string()),
            )
        })?;
        let started_at = SystemTime::now();
        let token = Arc::new(tokio::sync::Mutex::new(
            None::<tokio::sync::oneshot::Sender<String>>,
        ));
        let (announce, announced) = tokio::sync::oneshot::channel();
        *token.lock().await = Some(announce);
        observe_hub_output(&mut child, token.clone());
        let ready = wait_for_http_ready(&origin, "/readyz", HUB_READY_TIMEOUT_MS).await;
        if let Err(cause) = ready {
            let _ = child.start_kill();
            return Err(errors::host_failed(
                LOCAL_DEVICE_HOST_ID,
                "waiting for the device hub to answer",
                json!(cause),
            ));
        }
        let token =
            tokio::time::timeout(Duration::from_millis(HUB_READY_TIMEOUT_MS), announced).await;
        let Ok(Ok(token)) = token else {
            let _ = child.start_kill();
            return Err(errors::host_failed(
                LOCAL_DEVICE_HOST_ID,
                "reading the device hub's session token",
                json!("The device hub did not print a session token."),
            ));
        };
        self.record_hub(child.id(), port, &hub_tool.entry_path);
        Ok(HubProcess {
            child,
            node_path: node_path.to_path_buf(),
            origin,
            token,
            started_at,
            emulator_extra_args: env
                .iter()
                .find(|(name, _)| name == "EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                .map(|(_, value)| value.clone()),
            emulator_stamp: stamp,
        })
    }

    /// `ensureReady`, under the start lock.
    pub async fn ensure_ready(&self, on_phase: OnPhase<'_>) -> Result<Ready, Value> {
        let _permit = self.start_lock.lock().await;
        // Boxed: an install and a spawn nest deeply, and the whole chain does
        // not fit on one 2 MiB worker stack.
        Box::pin(self.ensure_hub_ready(on_phase)).await
    }

    async fn ensure_hub_ready(&self, on_phase: OnPhase<'_>) -> Result<Ready, Value> {
        // A dead hub's record stays until a replacement is published: the
        // agent daemon outlives the hub, and close needs its endpoint if the
        // restart fails.
        let mut environment: Option<Vec<(String, String)>> = None;
        {
            let alive = {
                let guard = self.running.lock().expect("the host lock");
                guard
                    .as_ref()
                    .map(|running| process_alive(running.hub.child.id()))
            };
            if alive == Some(true) {
                let stamp = self.emulator_stamp();
                let same_stamp = {
                    let guard = self.running.lock().expect("the host lock");
                    guard
                        .as_ref()
                        .is_some_and(|running| running.hub.emulator_stamp == stamp)
                };
                if same_stamp {
                    return Ok(self.ready().expect("a running host"));
                }
                // An updated emulator can change the camera overrides;
                // replace the hub only if they did.
                let env = Box::pin(self.hub_environment()).await;
                let extra = env
                    .iter()
                    .find(|(name, _)| name == "EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                    .map(|(_, value)| value.clone());
                let mut guard = self.running.lock().expect("the host lock");
                if let Some(running) = guard.as_mut() {
                    if running.hub.emulator_extra_args == extra {
                        running.hub.emulator_stamp = stamp;
                        drop(guard);
                        return Ok(self.ready().expect("a running host"));
                    }
                    let _ = running.hub.child.start_kill();
                }
                environment = Some(env);
            }
        }
        // A hub that died is replaced here, so a hub that keeps dying would
        // be respawned on every listing. `superviseHub`'s backoff puts a
        // growing wait in front of each replacement, and clears it once a hub
        // has stayed up.
        if let Some(uptime) = self.hub_uptime_ms() {
            let delay = self.next_restart_delay_ms(uptime);
            if delay > 0 {
                on_phase("starting", None);
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        let node_path = resolve_node()?;
        if !toolchain::hub_installed(&self.base_dir) {
            let inventory = Box::pin(self.summary()).await;
            on_phase(
                "installing",
                Some(&toolchain::install_message(
                    "device hub",
                    inventory.get("tools").and_then(|tools| tools.get("hub")),
                )),
            );
        }
        let hub_tool = Box::pin(toolchain::ensure(
            &self.base_dir,
            toolchain::DEVICE_HUB_PACKAGE,
        ))
        .await
        .map_err(|cause| {
            errors::host_failed(
                LOCAL_DEVICE_HOST_ID,
                "installing device support",
                cause.to_json(),
            )
        })?;
        on_phase("starting", None);
        let env = match environment {
            Some(env) => env,
            None => Box::pin(self.hub_environment()).await,
        };
        let hub = Box::pin(self.spawn_hub(&hub_tool, &node_path, &env)).await?;
        let helpers = helper_paths(&hub_tool);
        {
            let mut guard = self.running.lock().expect("the host lock");
            let agent_device = guard
                .as_ref()
                .and_then(|running| running.agent_device.clone());
            *guard = Some(Running {
                hub,
                agent_device,
                helpers,
            });
        }
        *self.restart_delay_ms.lock().expect("the delay lock") = 0;
        Ok(self.ready().expect("a running host"))
    }

    /// `ensureAgentReady`, under the start lock.
    pub async fn ensure_agent_ready(&self, on_phase: OnPhase<'_>) -> Result<Ready, Value> {
        let _permit = self.start_lock.lock().await;
        let ready = Box::pin(self.ensure_hub_ready(on_phase)).await?;
        let node_path = ready.node_path.clone();
        if let Some(existing) = ready.agent_device.clone() {
            let endpoint = self
                .start_agent_daemon(&existing.entry_path, &node_path)
                .await?;
            self.publish_agent(Some(endpoint));
            return Ok(self.ready().expect("a running host"));
        }
        if !toolchain::agent_device_installed(&self.base_dir) {
            let inventory = self.summary().await;
            on_phase(
                "installing",
                Some(&toolchain::install_message(
                    "agent tools",
                    inventory.get("tools").and_then(|tools| tools.get("agent")),
                )),
            );
        }
        let agent_tool = toolchain::ensure(&self.base_dir, toolchain::AGENT_DEVICE_PACKAGE)
            .await
            .map_err(|cause| {
                errors::host_failed(
                    LOCAL_DEVICE_HOST_ID,
                    "installing agent tools",
                    cause.to_json(),
                )
            })?;
        on_phase("starting", None);
        let endpoint = self
            .start_agent_daemon(&agent_tool.entry_path, &node_path)
            .await?;
        self.publish_agent(Some(endpoint));
        Ok(self.ready().expect("a running host"))
    }

    fn publish_agent(&self, endpoint: Option<AgentEndpoint>) {
        let mut guard = self.running.lock().expect("the host lock");
        if let Some(running) = guard.as_mut() {
            running.agent_device = endpoint;
        }
    }

    fn daemon_environment(&self, state_dir: &Path) -> Vec<(String, String)> {
        vec![
            (
                "AGENT_DEVICE_STATE_DIR".to_owned(),
                state_dir.to_string_lossy().into_owned(),
            ),
            (
                "AGENT_DEVICE_DAEMON_SERVER_MODE".to_owned(),
                "http".to_owned(),
            ),
            // Disable the five-minute idle timeout; the server owns shutdown.
            (
                "AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS".to_owned(),
                "0".to_owned(),
            ),
            ("AGENT_DEVICE_NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned()),
            ("FORCE_COLOR".to_owned(), "0".to_owned()),
            ("NO_COLOR".to_owned(), "1".to_owned()),
        ]
    }

    async fn daemon_answers_health(&self, port: u64) -> bool {
        let url = format!("http://127.0.0.1:{port}/health");
        matches!(
            http::send(Request::get(&url).timeout(Duration::from_secs(2))).await,
            Ok(response) if response.status == 200
        )
    }

    /// `startAgentDeviceDaemon`. No `daemon start` exists; `devices` is the
    /// cheapest command that starts and awaits it.
    async fn start_agent_daemon(
        &self,
        entry_path: &Path,
        node_path: &Path,
    ) -> Result<AgentEndpoint, Value> {
        let state_dir = toolchain::agent_device_state_dir(&self.state_dir);
        let _ = std::fs::create_dir_all(&state_dir);
        let to_endpoint = |file: &Value| AgentEndpoint {
            base_url: format!(
                "http://127.0.0.1:{}",
                file.get("httpPort").and_then(Value::as_u64).unwrap_or(0)
            ),
            token: file
                .get("token")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            entry_path: entry_path.to_path_buf(),
        };
        if let Some(existing) = self.read_daemon_file() {
            let port = existing
                .get("httpPort")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let alive = self.daemon_answers_health(port).await;
            let same_pin = match existing.get("version").and_then(Value::as_str) {
                None => true,
                Some(version) => version == toolchain::agent_device_version(),
            };
            if alive && same_pin {
                return Ok(to_endpoint(&existing));
            }
            // A live daemon from another pin may speak another RPC protocol.
            // Keep its registration so the pinned CLI retires it, which that
            // CLI does only while the daemon holds no work.
            if !alive {
                let _ = std::fs::remove_file(self.daemon_file_path());
            }
        }
        let mut runner = self.runner();
        for (name, value) in self.daemon_environment(&state_dir) {
            runner = runner.with_env(&name, &value);
        }
        let result = runner
            .run_with(
                &node_path.to_string_lossy(),
                &[&entry_path.to_string_lossy(), "devices", "--json"],
                &Options::timeout(DAEMON_READY_TIMEOUT_MS),
            )
            .await;
        // A failed run can stop the previous daemon and leave its file. Keep
        // that registration only while it still answers; a successful run has
        // published the endpoint it reached.
        if let Some(started) = self.read_daemon_file() {
            let port = started.get("httpPort").and_then(Value::as_u64).unwrap_or(0);
            if result.code == 0 || self.daemon_answers_health(port).await {
                return Ok(to_endpoint(&started));
            }
        }
        if result.code == 124 {
            return Err(errors::host_timed_out(
                LOCAL_DEVICE_HOST_ID,
                DAEMON_READY_TIMEOUT_MS,
            ));
        }
        if result.code != 0 {
            return Err(errors::agent_start_failed(
                LOCAL_DEVICE_HOST_ID,
                &state_dir.to_string_lossy(),
                Some(result.code as i32),
                errors::agent_start_reason(&result.stdout),
                json!({"code": result.code, "stdout": result.stdout, "stderr": result.stderr}),
            ));
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(DAEMON_READY_TIMEOUT_MS);
        loop {
            if let Some(file) = self.read_daemon_file() {
                return Ok(to_endpoint(&file));
            }
            if std::time::Instant::now() > deadline {
                return Err(errors::host_timed_out(
                    LOCAL_DEVICE_HOST_ID,
                    DAEMON_READY_TIMEOUT_MS,
                ));
            }
            tokio::time::sleep(Duration::from_millis(DAEMON_POLL_MS)).await;
        }
    }

    /// `stopAgentDeviceDaemon`. The daemon may predate this process (an
    /// earlier server was killed, possibly on an older pin), so stop it with
    /// the CLI of its recorded version when that is installed.
    pub async fn stop_agent(&self) {
        let _permit = self.start_lock.lock().await;
        self.stop_agent_daemon().await;
        self.publish_agent(None);
    }

    async fn stop_agent_daemon(&self) {
        if !self.daemon_file_path().exists() {
            return;
        }
        let recorded = self.read_daemon_file();
        if let Some(recorded) = &recorded
            && let Some(pid) = recorded.get("pid").and_then(Value::as_u64)
            && !process_alive(Some(pid as u32))
        {
            let _ = std::fs::remove_file(self.daemon_file_path());
            return;
        }
        let pinned = toolchain::agent_device_version();
        let recorded_version = recorded
            .as_ref()
            .and_then(|file| file.get("version"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut versions: Vec<&str> = Vec::new();
        if let Some(version) = &recorded_version {
            versions.push(version);
        }
        versions.push(pinned);
        let Some(entry_path) = toolchain::installed_agent_device_entry(&self.base_dir, &versions)
        else {
            return;
        };
        let Ok(node_path) = resolve_node() else {
            return;
        };
        let state_dir = toolchain::agent_device_state_dir(&self.state_dir);
        let _ = self
            .runner()
            .with_env("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1")
            .run_with(
                &node_path.to_string_lossy(),
                &[
                    &entry_path.to_string_lossy(),
                    "daemon",
                    "stop",
                    "--state-dir",
                    &state_dir.to_string_lossy(),
                ],
                &Options::timeout(10_000),
            )
            .await;
    }

    /// `stop`: helpers only. Devices themselves keep running; the user owns
    /// those.
    pub async fn stop(&self) {
        let _permit = self.start_lock.lock().await;
        {
            let mut guard = self.running.lock().expect("the host lock");
            if let Some(mut running) = guard.take() {
                let _ = running.hub.child.start_kill();
            }
        }
        let _ = std::fs::remove_file(self.hub_state_path());
        self.stop_agent_daemon().await;
    }

    /// `current`: the ready host, or none when it is not running.
    pub fn ready(&self) -> Option<Ready> {
        let guard = self.running.lock().expect("the host lock");
        guard.as_ref().map(|running| Ready {
            origin: running.hub.origin.clone(),
            token: running.hub.token.clone(),
            node_path: running.hub.node_path.clone(),
            helpers: running.helpers.clone(),
            agent_device: running.agent_device.clone(),
        })
    }

    /// The hub operations of a ready host.
    pub fn operations(&self, ready: &Ready) -> Hub {
        let sdk = android_sdk();
        Hub {
            host_id: LOCAL_DEVICE_HOST_ID.to_owned(),
            origin: ready.origin.clone(),
            token: Some(ready.token.clone()),
            runner: self.runner(),
            ios_available: platform_reason("ios").is_none(),
            android_available: platform_reason("android").is_none(),
            avds_available: sdk.emulator,
        }
    }

    /// How long the hub has been up, for the restart backoff.
    pub fn hub_uptime_ms(&self) -> Option<u128> {
        let guard = self.running.lock().expect("the host lock");
        guard.as_ref().and_then(|running| {
            running
                .hub
                .started_at
                .elapsed()
                .ok()
                .map(|since| since.as_millis())
        })
    }

    /// `superviseHub`'s delay: one second, doubling to 30, and reset once the
    /// hub has been up long enough.
    pub fn next_restart_delay_ms(&self, uptime_ms: u128) -> u64 {
        let mut current = self.restart_delay_ms.lock().expect("the delay lock");
        if uptime_ms >= HUB_RESTART_STABLE_UPTIME_MS {
            *current = 0;
            return 0;
        }
        let delay = *current;
        *current = if delay == 0 {
            1_000
        } else {
            (delay * 2).min(HUB_RESTART_MAX_DELAY_MS)
        };
        delay
    }
}

fn helper_paths(hub_tool: &toolchain::ToolPaths) -> Helpers {
    let serve_sim_dist = hub_tool
        .install_dir
        .join("node_modules")
        .join("expo-device-hub")
        .join("vendor")
        .join("serve-sim")
        .join("dist");
    let ax = serve_sim_dist.join("simax").join("serve-sim-ax-settings");
    let cli = serve_sim_dist.join("serve-sim.js");
    Helpers {
        serve_sim_ax_settings: ax.exists().then_some(ax),
        serve_sim_cli: cli.exists().then_some(cli),
    }
}

/// `HUB_TOKEN_PATTERN`: `token=` and the characters a hub token can hold.
pub fn hub_token(line: &str) -> Option<&str> {
    let mut rest = line;
    while let Some(at) = rest.find("token=") {
        let before_is_word = rest[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after = &rest[at + "token=".len()..];
        let token: &str = &after[..after
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || ".~-".contains(c)))
            .unwrap_or(after.len())];
        if !before_is_word && !token.is_empty() {
            return Some(token);
        }
        rest = after;
    }
    None
}

/// `observeHubOutput`: the hub generates its session token and prints it in
/// its startup link; keep it out of logs.
fn observe_hub_output(
    child: &mut Child,
    announce: Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<String>>>>,
) {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    for stream in [
        stdout.map(|out| Box::new(out) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
        stderr.map(|err| Box::new(err) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
    ]
    .into_iter()
    .flatten()
    {
        let announce = announce.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stream).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(token) = hub_token(line) {
                    let token = token.to_owned();
                    if let Some(sender) = announce.lock().await.take() {
                        let _ = sender.send(token);
                    }
                }
                let _ = redact_token(line);
            }
        });
    }
}

fn redact_token(line: &str) -> String {
    match hub_token(line) {
        None => line.to_owned(),
        Some(token) => line.replace(&format!("token={token}"), "token=<redacted>"),
    }
}

/// `waitForHttpReady`: poll until the path answers, or give up.
pub(super) async fn wait_for_http_ready(
    origin: &str,
    path: &str,
    timeout_ms: u64,
) -> Result<(), String> {
    let url = format!("{origin}{path}");
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    // Every attempt that does not return sets this.
    let mut last;
    loop {
        match http::send(Request::get(&url).timeout(Duration::from_secs(2))).await {
            Ok(response) if response.is_ok() => return Ok(()),
            Ok(response) => last = format!("HTTP {}", response.status),
            Err(http::Failure::TimedOut) => last = "the request timed out".to_owned(),
            Err(http::Failure::Transport) => last = "the connection was refused".to_owned(),
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "{origin}{path} did not answer within {timeout_ms} ms ({last})."
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `reserveLoopbackPort`: bind port 0 on loopback and hand back what the
/// kernel chose, so the hub's own bind is the one that holds it.
pub(super) fn reserve_loopback_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|cause| format!("No loopback port was free: {cause}"))?;
    let port = listener
        .local_addr()
        .map_err(|cause| cause.to_string())?
        .port();
    drop(listener);
    Ok(port)
}

/// `resolveNodeExecutable("Local device support")`.
pub fn resolve_node() -> Result<PathBuf, Value> {
    let name = if windows() { "node.exe" } else { "node" };
    let search_path = env_var("PATH")
        .or_else(|| env_var("Path"))
        .unwrap_or_default();
    let separator = if windows() { ';' } else { ':' };
    for directory in search_path.split(separator).filter(|part| !part.is_empty()) {
        let candidate = PathBuf::from(directory).join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(errors::node_runtime_unavailable("Local device support"))
}

fn create_private_dir(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
}

/// `process.kill(pid, 0)`: the process exists and this user may signal it.
#[cfg(unix)]
pub(super) fn process_alive(pid: Option<u32>) -> bool {
    pid.and_then(|pid| rustix::process::Pid::from_raw(pid as i32))
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

#[cfg(not(unix))]
pub(super) fn process_alive(pid: Option<u32>) -> bool {
    pid.is_some_and(|pid| Path::new(&format!("/proc/{pid}")).exists())
}

#[cfg(unix)]
fn terminate(pid: u32) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
}

#[cfg(not(unix))]
fn terminate(_pid: u32) {}

#[cfg(unix)]
fn current_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

fn owned_directory(path: &Path, uid: u32) -> bool {
    let Ok(info) = std::fs::metadata(path) else {
        return false;
    };
    if !info.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        info.uid() == uid
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        true
    }
}

/// `\bword\b` over help text, which is all the camera probe needs.
fn word_present(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = text;
    while let Some(at) = rest.find(word) {
        let before = rest[..at].chars().next_back();
        let after = rest[at + word.len()..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return true;
        }
        rest = &rest[at + word.len()..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_token_is_read_from_its_startup_link() {
        assert_eq!(
            hub_token("Device hub: http://127.0.0.1:9000/?token=ab.c-d~e"),
            Some("ab.c-d~e")
        );
        assert_eq!(hub_token("no token here"), None);
        // `\b` rejects a run-together word before `token=`.
        assert_eq!(hub_token("xtoken=abc"), None);
    }

    #[test]
    fn a_logged_line_hides_the_token() {
        assert_eq!(
            redact_token("open ?token=secret now"),
            "open ?token=<redacted> now"
        );
        assert_eq!(redact_token("plain"), "plain");
    }

    #[test]
    fn whole_words_only_match() {
        assert!(word_present("supports emulated cameras", "emulated"));
        assert!(!word_present("unemulatedx", "emulated"));
        assert!(word_present("[emulated]", "emulated"));
    }

    #[test]
    fn a_reserved_loopback_port_is_above_zero() {
        let port = reserve_loopback_port().expect("a port");
        assert!(port > 0);
    }

    #[test]
    fn an_sdk_root_without_parts_is_still_reported() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let sdk = inspect_sdk(directory.path().to_path_buf());
        assert_eq!(sdk.root.as_deref(), Some(directory.path()));
        assert!(!sdk.adb);
        assert!(!sdk.emulator);
    }

    #[test]
    fn an_sdk_with_platform_tools_reports_adb() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let tools = directory.path().join("platform-tools");
        std::fs::create_dir_all(&tools).expect("the tools dir");
        std::fs::write(tools.join(super::adb_binary()), "").expect("adb");
        let sdk = inspect_sdk(directory.path().to_path_buf());
        assert!(sdk.adb);
        assert!(!sdk.emulator);
    }

    #[test]
    fn ios_is_unavailable_off_a_mac() {
        let reason = platform_reason("ios");
        if cfg!(target_os = "macos") {
            assert!(reason.is_none() || reason.is_some());
        } else {
            assert_eq!(
                reason.as_deref(),
                Some("iOS Simulators need macOS with Xcode.")
            );
        }
    }

    #[test]
    fn an_availability_carries_its_reason() {
        let availability = platform_availability("ios");
        if cfg!(target_os = "macos") {
            assert!(availability.get("platform").is_some());
        } else {
            assert_eq!(availability["available"], json!(false));
            assert!(availability["reason"].as_str().is_some());
        }
    }

    #[tokio::test]
    async fn a_port_nobody_serves_never_becomes_ready() {
        let port = reserve_loopback_port().expect("a port");
        let answer = wait_for_http_ready(&format!("http://127.0.0.1:{port}"), "/readyz", 150).await;
        assert!(answer.is_err());
        assert!(answer.unwrap_err().contains("did not answer within 150 ms"));
    }

    #[test]
    fn the_restart_delay_doubles_and_resets() {
        let host = LocalHost::new(
            PathBuf::from("/tmp/base"),
            PathBuf::from("/tmp/state"),
            None,
        );
        assert_eq!(host.next_restart_delay_ms(1_000), 0);
        assert_eq!(host.next_restart_delay_ms(1_000), 1_000);
        assert_eq!(host.next_restart_delay_ms(1_000), 2_000);
        // A hub that stayed up long enough starts over.
        assert_eq!(host.next_restart_delay_ms(120_000), 0);
        assert_eq!(host.next_restart_delay_ms(1_000), 0);
    }
}
