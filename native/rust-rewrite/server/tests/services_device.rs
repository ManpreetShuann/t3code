//! Behaviour tests for the device family.
//!
//! This machine has none of the tools the original drives, so each is faked by
//! a stub executable on PATH: `adb`, `emulator`, `ffmpeg` and `ssh`, under a
//! stub Android SDK root. The device hub itself is a small Node program
//! installed into the test's own state directory exactly where
//! `expo-device-hub`'s pin goes, so the server installs nothing, starts it,
//! waits for `/readyz`, reads its session token from its output and drives its
//! HTTP API as it would the real one. The Simlock gateway is a loopback HTTP
//! server inside the test. Nothing here reaches the network, and no real
//! simulator, emulator, phone, Expo account or Simlock gateway is involved.
//!
//! PATH is process-wide, so the tool stubs answer the same way for every test
//! and what a test varies it varies through its own hub program, which reads
//! the reply file in its own state directory.
//!
//! What cannot be covered here: every iOS path. `platformReason` reports iOS
//! unavailable off macOS whatever is on PATH, so a stub `xcrun` would never be
//! reached; `xcrun simctl`, serve-sim and the Xcode 26 screenshot fallback are
//! exercised only by the unit tests of `hub.rs` and `actions.rs`, never end to
//! end. The same holds for `avdmanager`, which only the hub itself runs.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::device::{self, device_services};
use t3_native_server::services::{Dispatch, ServiceContext};
use tempfile::TempDir;
use tokio::sync::mpsc;

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const SETTINGS_WRITE: &str = "settings:write";
const ALL_SCOPES: [&str; 4] = [READ, OPERATE, SETTINGS_WRITE, "providers:manage"];

/// The pins the server installs, read from the same file it compiles in, so a
/// bumped pin moves the test's tool trees with it.
const PINNED: &str = include_str!("../src/services/device/device-tool-versions.json");

fn pinned(package: &str) -> String {
    serde_json::from_str::<Value>(PINNED).expect("the pins are JSON")[package]
        .as_str()
        .expect("a pinned version")
        .to_owned()
}

/// Where this test binary's stubs live. PATH is process-wide, so there is one
/// set of them and they answer the same way for every test.
fn stub_root() -> PathBuf {
    std::env::temp_dir().join(format!("t3-device-stubs-{}", std::process::id()))
}

fn write_executable(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the stub directory");
    }
    std::fs::write(path, contents).expect("write the stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("make the stub executable");
    }
}

fn install_stubs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let root = stub_root();
        let log = root.join("calls.log");
        // Each stub writes to one absolute log, because `adb` is reached both
        // through the SDK and through PATH and the two have different parents.
        let adb = ADB.replace("__LOG__", &log.display().to_string());
        let ssh = SSH.replace("__LOG__", &root.join("ssh-calls.log").display().to_string());
        // An Android SDK whose two tools are the stubs, so `androidSdk` finds a
        // root with both and the local host reports Android available.
        let platform_tools = root.join("sdk").join("platform-tools");
        write_executable(&platform_tools.join("adb"), &adb);
        write_executable(
            &root.join("sdk").join("emulator").join("emulator"),
            EMULATOR,
        );
        write_executable(&root.join("adb"), &adb);
        write_executable(&root.join("ffmpeg"), FFMPEG);
        write_executable(&root.join("ssh"), &ssh);
        let inherited = std::env::var("PATH").unwrap_or_default();
        // SAFETY: every test calls this before it starts a process, and `Once`
        // makes the others wait until PATH and the SDK root are in place.
        unsafe {
            std::env::set_var(
                "PATH",
                format!(
                    "{}:{}:{inherited}",
                    platform_tools.display(),
                    root.display()
                ),
            );
            std::env::set_var("ANDROID_HOME", root.join("sdk"));
            std::env::remove_var("ANDROID_SDK_ROOT");
            // A real credential in this environment would be spent instead of
            // the test's.
            std::env::remove_var("EXPO_TOKEN");
            std::env::remove_var("AGENT_DEVICE_DAEMON_BASE_URL");
            std::env::remove_var("AGENT_DEVICE_DAEMON_AUTH_TOKEN");
            std::env::remove_var("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS");
        }
    });
}

/// `adb`. Every call is appended to the log, and the answers are the shapes
/// the original parses.
const ADB: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "__LOG__" 2>/dev/null
if [ "$1" = "-s" ]; then shift 2; fi
if [ "$1" = "devices" ]; then
  echo "List of devices attached"
  echo "emulator-5554          device product:sdk_gphone64_x86_64 model:Pixel_7 device:emu64x"
  exit 0
fi
if [ "$1" = "emu" ] && [ "$2" = "avd" ] && [ "$3" = "name" ]; then
  echo "Pixel_7_API_34"
  echo "OK"
  exit 0
fi
if [ "$1" = "shell" ] && [ "$2" = "getprop" ]; then
  echo "[ro.kernel.qemu]: [1]"
  echo "[ro.product.model]: [sdk_gphone64_x86_64]"
  echo "[ro.product.manufacturer]: [Google]"
  echo "[ro.build.version.release]: [14]"
  exit 0
fi
if [ "$1" = "shell" ]; then
  shift
  case "$*" in
    "cmd uimode night") echo "Night mode: no"; exit 0 ;;
    "settings get system font_scale") echo "1.0"; exit 0 ;;
    "settings get global animator_duration_scale") echo "1.0"; exit 0 ;;
    "settings get global wifi_on") echo "1"; exit 0 ;;
    "dumpsys window")
      echo "  mCurrentFocus=Window{1 u0 com.example.app/com.example.app.MainActivity}"
      exit 0 ;;
  esac
  exit 0
fi
exit 0
"#;

/// `emulator`. `-help-camera-front|back` reports an emulated camera, which is
/// what makes the host add its camera overrides.
const EMULATOR: &str = r#"#!/bin/sh
case "$1" in
  -help-camera-front|-help-camera-back) echo "emulated   simulate a camera"; exit 0 ;;
  -list-avds) echo "Pixel_7_API_34"; echo "Tablet_API_33"; exit 0 ;;
esac
exit 0
"#;

/// `ffmpeg`, which `open` probes for the libx264 encoder before it streams an
/// emulator.
const FFMPEG: &str = r#"#!/bin/sh
if [ "$1" = "-hide_banner" ] && [ "$2" = "-encoders" ]; then
  echo "Encoders:"
  echo " V..... libx264              libx264 H.264 / AVC"
  exit 0
fi
exit 0
"#;

/// `ssh`. The bootstrap arrives on stdin with its mode already substituted, so
/// the stub answers by the mode it reads there and never runs anything.
const SSH: &str = r#"#!/bin/sh
script="$(cat)"
printf '%s\n' "$*" >> "__LOG__" 2>/dev/null
case "$script" in
  *'const mode = "probe"'*)
    cat <<'JSON'
{"nodePath":"/usr/bin/node","platforms":[{"platform":"ios","available":false,"reason":"iOS Simulators need macOS with Xcode."},{"platform":"android","available":true}],"tools":{"hub":{"requiredVersion":"9.9.9","installedVersions":["9.9.9"],"runningVersion":null},"agent":{"requiredVersion":"8.8.8","installedVersions":[],"runningVersion":null}}}
JSON
    exit 0 ;;
esac
echo "ssh: the stub was asked for an unexpected mode" >&2
exit 1
"#;

/// The device hub. It answers the endpoints the server calls and reads what to
/// report from `hub-reply.json` beside the state directory it was given, so
/// each test shapes its own hub without touching another's.
const HUB: &str = r#"import http from "node:http";
import fs from "node:fs";
import path from "node:path";

const stateDir = process.env.EXPO_DEVICE_HUB_STATE_DIR ?? ".";
const replyPath = path.join(stateDir, "..", "hub-reply.json");
const callsPath = path.join(stateDir, "..", "hub-calls.log");
const port = Number(process.argv[process.argv.indexOf("--port") + 1]);
const token = "stub-hub-token-abc123";

// A one-pixel PNG, so the server's own PNG check has a whole file.
const PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
  "base64",
);

const reply = () => {
  try {
    return JSON.parse(fs.readFileSync(replyPath, "utf8"));
  } catch {
    return {};
  }
};

const server = http.createServer((request, response) => {
  const url = new URL(request.url, "http://127.0.0.1");
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    const body = Buffer.concat(chunks).toString("utf8");
    const send = (status, value, raw) => {
      response.writeHead(status, {
        "content-type": raw ? "image/png" : "application/json",
      });
      response.end(raw ?? JSON.stringify(value));
    };
    if (url.pathname === "/readyz") return send(200, { ok: true });
    if (request.headers.authorization !== `Bearer ${token}`) {
      return send(401, { error: "unauthorized" });
    }
    fs.appendFileSync(
      callsPath,
      `${JSON.stringify({ method: request.method, path: url.pathname, body })}\n`,
    );
    const configured = reply();
    if (url.pathname === "/api/devices") {
      return send(
        200,
        configured.devices ?? { simulators: [], emulators: [], errors: [] },
      );
    }
    if (url.pathname === "/api/devices/boot") {
      return send(200, configured.boot ?? { ok: true });
    }
    if (url.pathname === "/api/devices/shutdown") {
      return send(200, configured.shutdown ?? { ok: true });
    }
    if (url.pathname.endsWith("/api/screenshot")) return send(200, undefined, PNG);
    return send(404, { error: "not found" });
  });
});

server.listen(port, "127.0.0.1", () => {
  // The server reads the token out of this line, as it does the real hub's.
  console.log(`Device hub ready at http://127.0.0.1:${port}/?token=${token}`);
});
// A test binary that exits leaves this orphaned, so it watches for that and
// stops, and stops anyway after a minute.
const parent = process.ppid;
setInterval(() => {
  if (process.ppid !== parent) process.exit(0);
}, 500).unref();
setTimeout(() => process.exit(0), 60_000);
"#;

struct Lane {
    directory: TempDir,
}

impl Lane {
    fn new() -> Self {
        install_stubs();
        Self {
            directory: tempfile::tempdir().expect("a temp dir"),
        }
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn context(&self, scopes: &[&str]) -> ServiceContext {
        ServiceContext {
            state_dir: self.path().to_path_buf(),
            workspace_root: self.path().to_path_buf(),
            granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        }
    }

    fn settings(&self, settings: Value) {
        std::fs::write(self.path().join("settings.json"), settings.to_string())
            .expect("write the settings");
    }

    /// Installs a tool tree where the pin goes, with the sentinel that proves
    /// it, so the server's own install is a no-op and no npm runs.
    fn install_tool(&self, package: &str, entry: &[&str], program: Option<&str>) {
        let version = pinned(package);
        let install = self.path().join("tools").join(package).join(&version);
        let mut path = install.join("node_modules").join(package);
        for part in entry {
            path = path.join(part);
        }
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the tool directory");
        std::fs::write(&path, program.unwrap_or("process.exit(0);\n")).expect("the tool entry");
        std::fs::write(install.join(".install-complete"), &version).expect("the sentinel");
    }

    /// The device hub, where `expo-device-hub`'s pin goes.
    fn install_hub(&self, reply: Value) {
        self.install_tool("expo-device-hub", &["dist", "server", "cli.mjs"], Some(HUB));
        std::fs::create_dir_all(self.path().join("device")).expect("the device directory");
        std::fs::write(
            self.path().join("device").join("hub-reply.json"),
            reply.to_string(),
        )
        .expect("the hub's reply");
    }

    fn hub_calls(&self) -> Vec<Value> {
        std::fs::read_to_string(self.path().join("device").join("hub-calls.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn hub_call(&self, path: &str) -> Value {
        self.hub_calls()
            .into_iter()
            .find(|call| call["path"] == json!(path))
            .unwrap_or_else(|| panic!("the hub was never asked for {path}"))
    }

    async fn call(&self, scopes: &[&str], tag: &str, payload: Value) -> Dispatch {
        device::dispatch(&self.context(scopes), tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is not owned by the device family"))
    }

    async fn ok(&self, tag: &str, payload: Value) -> Value {
        match self.call(&ALL_SCOPES, tag, payload).await {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} answered with a stream"),
        }
    }

    async fn err(&self, tag: &str, payload: Value) -> Value {
        match self.call(&ALL_SCOPES, tag, payload).await {
            Dispatch::Failure(error) => {
                // No device error carries the text its getter builds; the
                // contract declares none, and a strict client would reject it.
                if error["_tag"] != json!("DeviceInvalidPayload") {
                    assert_eq!(error.get("message"), None, "{tag} sent a message: {error}");
                }
                error
            }
            Dispatch::Success(value) => panic!("{tag} unexpectedly succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} answered with a stream"),
        }
    }

    /// Turns device support on, which is what lets anything start.
    async fn enable(&self) -> Value {
        self.ok(
            "device.configure",
            json!({"enabled": true, "onboardingCompleted": true}),
        )
        .await
    }
}

fn body_of(call: &Value) -> Value {
    serde_json::from_str(call["body"].as_str().expect("a body")).expect("a JSON body")
}

/// One Android emulator, listed as the hub lists it.
fn one_emulator() -> Value {
    json!({
        "devices": {
            "simulators": [],
            "emulators": [{
                "id": "Pixel_7_API_34",
                "name": "Pixel 7 API 34",
                "version": "Android 14",
                "platform": "android",
                "booted": false,
                "physical": false,
            }],
            "errors": [],
        },
        "boot": {"ok": true, "serial": "emulator-5554"},
        "shutdown": {"ok": true},
    })
}

fn device_named<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    state["devices"]
        .as_array()?
        .iter()
        .find(|device| device["id"] == json!(id))
}

fn local_host(state: &Value) -> &Value {
    state["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .find(|host| host["id"] == json!("local"))
        .expect("the local host")
}

#[tokio::test]
async fn with_support_off_nothing_starts_and_the_state_says_disabled() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    let state = lane.ok("device.list", json!({})).await;
    assert_eq!(state["hostStatus"], json!("disabled"));
    assert_eq!(state["devices"], json!([]));
    assert_eq!(state["hostStatuses"], json!({}));
    // The hub was never asked for anything.
    assert!(lane.hub_calls().is_empty());
    // Opening a device says how to turn support on rather than starting it.
    let error = lane
        .err(
            "device.open",
            json!({"threadId": "t1", "deviceId": "Pixel_7_API_34", "platform": "android"}),
        )
        .await;
    assert_eq!(error["_tag"], json!("DeviceHostUnavailableError"));
    assert!(
        error["reason"]
            .as_str()
            .expect("a reason")
            .starts_with("Device support is off."),
        "{error}"
    );
    assert!(lane.hub_calls().is_empty());
}

#[tokio::test]
async fn enabling_support_starts_the_hub_and_lists_what_it_reports() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    let state = lane.enable().await;
    assert_eq!(state["hostStatus"], json!("ready"));
    assert_eq!(state["hostStatuses"]["local"]["status"], json!("ready"));
    assert_eq!(state["onboardingCompleted"], json!(true));
    assert_eq!(state["hubBasePath"], json!("/api/device-hub"));
    let device = device_named(&state, "Pixel_7_API_34").expect("the emulator is listed");
    assert_eq!(device["hostId"], json!("local"));
    assert_eq!(device["platform"], json!("android"));
    assert_eq!(device["name"], json!("Pixel 7 API 34"));
    assert_eq!(device["booted"], json!(false));
    // The one host is the local one, with Android available through the stub
    // SDK and iOS unavailable off macOS.
    let host = local_host(&state);
    assert_eq!(host["kind"], json!("local"));
    let platform = |name: &str| -> Value {
        host["platforms"]
            .as_array()
            .expect("platforms")
            .iter()
            .find(|entry| entry["platform"] == json!(name))
            .expect("the platform")
            .clone()
    };
    assert_eq!(platform("android")["available"], json!(true));
    assert_eq!(platform("ios")["available"], json!(false));
    assert_eq!(host["hubInstalled"], json!(true));
    assert_eq!(host["agentDeviceInstalled"], json!(false));
    // The summary is taken after the hub came up, so its pin is running.
    assert_eq!(
        host["tools"]["hub"]["runningVersion"],
        json!(pinned("expo-device-hub"))
    );
    assert_eq!(host["tools"]["agent"]["runningVersion"], Value::Null);
    // The hub's session token never travels in the state.
    assert!(!state.to_string().contains("stub-hub-token"));
    // And the hub was asked for its devices.
    lane.hub_call("/api/devices");
}

#[tokio::test]
async fn a_hub_that_cannot_list_avds_falls_back_to_adb_and_the_emulator() {
    let lane = Lane::new();
    lane.install_hub(json!({
        "devices": {
            "simulators": [],
            "emulators": [],
            "errors": [{
                "message": "[android-utils] Failed to run `avdmanager list avd`",
                "error": "Error: ENOENT: no such file or directory\n    at spawn (node:child_process:1)",
            }],
        },
    }));
    let state = lane.enable().await;
    // adb's own discovery found the running emulator, named by its AVD.
    let running = device_named(&state, "emulator-5554").expect("adb's emulator");
    assert_eq!(running["name"], json!("Pixel_7_API_34"));
    assert_eq!(running["version"], json!("Android 14.0"));
    assert_eq!(running["booted"], json!(true));
    assert_eq!(running["physical"], json!(false));
    // `emulator -list-avds` added the AVDs that are not running.
    let idle = device_named(&state, "Tablet_API_33").expect("the other AVD");
    assert_eq!(idle["booted"], json!(false));
    // The failure itself is reported, and only the head of the hub's stack.
    let detail = state["hostStatuses"]["local"]["detail"]
        .as_str()
        .expect("a detail");
    assert!(detail.contains("avdmanager list avd"), "{detail}");
    assert!(!detail.contains("at spawn"), "{detail}");
    assert_eq!(state["hostStatuses"]["local"]["status"], json!("ready"));
}

#[tokio::test]
async fn opening_an_emulator_boots_it_and_records_the_session() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    let session = lane
        .ok(
            "device.open",
            json!({
                "threadId": "thread-1",
                "deviceId": "Pixel_7_API_34",
                "platform": "android",
            }),
        )
        .await;
    assert_eq!(session["threadId"], json!("thread-1"));
    assert_eq!(session["hostId"], json!("local"));
    assert_eq!(session["platform"], json!("android"));
    // The listing after the boot still names the AVD, so that is the device
    // the session holds.
    assert_eq!(session["deviceId"], json!("Pixel_7_API_34"));
    assert!(session["openedAt"].as_str().expect("a time").ends_with('Z'));
    let body = body_of(&lane.hub_call("/api/devices/boot"));
    assert_eq!(body["id"], json!("Pixel_7_API_34"));
    assert_eq!(body["name"], json!("Pixel 7 API 34"));
    assert_eq!(body["platform"], json!("android"));
    let state = lane.ok("device.list", json!({})).await;
    assert_eq!(state["sessions"][0]["threadId"], json!("thread-1"));
    // Nothing is left marked as booting.
    assert!(state.get("bootingDevices").is_none(), "{state}");
}

#[tokio::test]
async fn a_boot_the_hub_refuses_is_reported_with_what_it_said() {
    let lane = Lane::new();
    let mut reply = one_emulator();
    reply["boot"] = json!({
        "ok": false,
        "error": "Cannot launch AVD in snapshot mode: the snapshot is stale",
    });
    lane.install_hub(reply);
    lane.enable().await;
    let error = lane
        .err(
            "device.open",
            json!({
                "threadId": "thread-1",
                "deviceId": "Pixel_7_API_34",
                "platform": "android",
            }),
        )
        .await;
    assert_eq!(error["_tag"], json!("DeviceBootError"));
    assert_eq!(error["deviceId"], json!("Pixel_7_API_34"));
    assert_eq!(error["hostId"], json!("local"));
    assert!(
        error["diagnostics"]
            .as_str()
            .expect("diagnostics")
            .contains("snapshot is stale"),
        "{error}"
    );
    // A refused boot leaves no session and nothing marked as booting.
    let state = lane.ok("device.list", json!({})).await;
    assert_eq!(state["sessions"], json!([]));
    assert!(state.get("bootingDevices").is_none(), "{state}");
}

#[tokio::test]
async fn closing_with_a_shutdown_powers_the_device_off_for_every_thread() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    for thread in ["thread-1", "thread-2"] {
        lane.ok(
            "device.open",
            json!({
                "threadId": thread,
                "deviceId": "Pixel_7_API_34",
                "platform": "android",
            }),
        )
        .await;
    }
    assert_eq!(
        lane.ok("device.list", json!({})).await["sessions"]
            .as_array()
            .expect("sessions")
            .len(),
        2
    );
    // Closing one thread without a shutdown leaves the other open.
    lane.ok("device.close", json!({"threadId": "thread-1"}))
        .await;
    let state = lane.ok("device.list", json!({})).await;
    assert_eq!(state["sessions"].as_array().expect("sessions").len(), 1);
    assert_eq!(state["sessions"][0]["threadId"], json!("thread-2"));
    // Closing with a shutdown powers the device off, so every thread's session
    // on it goes.
    lane.ok(
        "device.close",
        json!({"threadId": "thread-2", "shutdown": true}),
    )
    .await;
    let state = lane.ok("device.list", json!({})).await;
    assert_eq!(state["sessions"], json!([]));
    let body = body_of(&lane.hub_call("/api/devices/shutdown"));
    assert_eq!(body["id"], json!("Pixel_7_API_34"));
    assert_eq!(body["platform"], json!("android"));
}

#[tokio::test]
async fn a_shutdown_retires_the_sessions_on_that_device() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    lane.ok(
        "device.open",
        json!({"threadId": "t1", "deviceId": "Pixel_7_API_34", "platform": "android"}),
    )
    .await;
    lane.ok(
        "device.shutdown",
        json!({"deviceId": "Pixel_7_API_34", "platform": "android"}),
    )
    .await;
    let state = lane.ok("device.list", json!({})).await;
    assert_eq!(state["sessions"], json!([]));
    body_of(&lane.hub_call("/api/devices/shutdown"));
}

#[tokio::test]
async fn a_devices_detail_and_an_action_go_through_adb() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    let detail = lane
        .ok("device.detail", json!({"deviceId": "Pixel_7_API_34"}))
        .await;
    assert_eq!(detail["hostId"], json!("local"));
    assert_eq!(detail["deviceId"], json!("Pixel_7_API_34"));
    assert_eq!(detail["settings"]["appearance"], json!("light"));
    assert_eq!(detail["settings"]["textSize"], json!("default"));
    assert_eq!(detail["settings"]["reduceMotion"], json!(false));
    assert_eq!(detail["settings"]["networkEnabled"], json!(true));
    assert_eq!(detail["foregroundApp"]["id"], json!("com.example.app"));
    assert!(detail["readAt"].as_str().expect("a time").ends_with('Z'));
    // An action runs and the detail is read back afterwards.
    let after = lane
        .ok(
            "device.action",
            json!({
                "deviceId": "Pixel_7_API_34",
                "type": "setAppearance",
                "value": "dark",
            }),
        )
        .await;
    assert_eq!(after["deviceId"], json!("Pixel_7_API_34"));
    let calls = std::fs::read_to_string(stub_root().join("calls.log")).unwrap_or_default();
    assert!(
        calls.contains("cmd uimode night yes"),
        "the appearance action never reached adb: {calls}"
    );
}

#[tokio::test]
async fn an_action_for_a_device_that_is_gone_is_refused_by_name() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    let error = lane
        .err(
            "device.action",
            json!({"deviceId": "Nexus_5", "type": "shake"}),
        )
        .await;
    assert_eq!(error["_tag"], json!("DeviceNotFoundError"));
    assert_eq!(error["deviceId"], json!("Nexus_5"));
    assert_eq!(error["hostId"], json!("local"));
}

#[tokio::test]
async fn inspecting_reports_what_is_installed_without_starting_the_hub() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.install_tool("agent-device", &["bin", "agent-device.mjs"], None);
    // Support is on, so a listing would start the hub; inspecting must not.
    lane.settings(json!({"enableDeviceSupport": true}));
    let state = lane.ok("device.list", json!({"inspectOnly": true})).await;
    let tools = &local_host(&state)["tools"];
    assert_eq!(
        tools["hub"]["installedVersions"],
        json!([pinned("expo-device-hub")])
    );
    assert_eq!(
        tools["agent"]["installedVersions"],
        json!([pinned("agent-device")])
    );
    assert_eq!(
        tools["hub"]["requiredVersion"],
        json!(pinned("expo-device-hub"))
    );
    assert_eq!(tools["hub"]["runningVersion"], Value::Null);
    assert_eq!(local_host(&state)["agentDeviceInstalled"], json!(true));
    assert_eq!(state["devices"], json!([]));
    assert!(lane.hub_calls().is_empty());
}

#[tokio::test]
async fn the_state_stream_carries_each_change_in_turn() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    let Dispatch::Stream {
        initial,
        mut updates,
    } = lane
        .call(&ALL_SCOPES, "subscribeDeviceState", json!({}))
        .await
    else {
        panic!("subscribeDeviceState should answer with a stream");
    };
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0]["revision"], json!(0));
    assert_eq!(initial[0]["hostStatus"], json!("disabled"));
    lane.enable().await;
    // Every change arrives, in order, until the devices show up.
    let mut revision = 0;
    let mut listed = false;
    while let Ok(Some(batch)) = tokio::time::timeout(Duration::from_secs(60), updates.recv()).await
    {
        for state in batch {
            let next = state["revision"].as_i64().expect("a revision");
            assert!(next > revision, "the revision went backwards");
            revision = next;
            if device_named(&state, "Pixel_7_API_34").is_some() {
                assert_eq!(state["hostStatuses"]["local"]["status"], json!("ready"));
                listed = true;
            }
        }
        if listed {
            break;
        }
    }
    assert!(listed, "the stream never carried the listed emulator");
}

#[tokio::test]
async fn turning_support_off_clears_the_devices_and_the_sessions() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    lane.ok(
        "device.open",
        json!({"threadId": "t1", "deviceId": "Pixel_7_API_34", "platform": "android"}),
    )
    .await;
    let state = lane.ok("device.configure", json!({"enabled": false})).await;
    assert_eq!(state["hostStatus"], json!("disabled"));
    assert_eq!(state["devices"], json!([]));
    assert_eq!(state["sessions"], json!([]));
    // The flag was written, so a restart stays off, and the onboarding flag
    // the earlier call set was kept.
    let written: Value = serde_json::from_str(
        &std::fs::read_to_string(lane.path().join("settings.json")).expect("the settings"),
    )
    .expect("JSON settings");
    assert_eq!(written["enableDeviceSupport"], json!(false));
    assert_eq!(written["deviceOnboardingCompleted"], json!(true));
}

#[tokio::test]
async fn a_screenshot_comes_back_as_a_whole_png() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    let services = device_services(lane.path(), lane.path(), lane.path());
    let (device, png) = services
        .screenshot(None, "Pixel_7_API_34")
        .await
        .expect("a screenshot");
    assert_eq!(device["id"], json!("Pixel_7_API_34"));
    assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    assert!(
        png.ends_with(b"IEND\xae\x42\x60\x82"),
        "{} bytes",
        png.len()
    );
}

#[tokio::test]
async fn an_agent_endpoint_needs_agent_access_to_be_on() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.enable().await;
    let services = device_services(lane.path(), lane.path(), lane.path());
    let error = services
        .agent_endpoint(None, "Pixel_7_API_34")
        .await
        .expect_err("agent access is off");
    assert_eq!(error["_tag"], json!("DeviceHostUnavailableError"));
    assert!(
        error["reason"]
            .as_str()
            .expect("a reason")
            .starts_with("Agent device access is off."),
        "{error}"
    );
}

#[tokio::test]
async fn testing_an_ssh_host_probes_it_and_answers_its_summary() {
    let lane = Lane::new();
    let summary = lane
        .ok(
            "device.testHost",
            json!({
                "id": "studio",
                "label": "Studio Mac",
                "target": "mac.local",
            }),
        )
        .await;
    assert_eq!(summary["id"], json!("studio"));
    assert_eq!(summary["label"], json!("Studio Mac"));
    assert_eq!(summary["kind"], json!("ssh"));
    // The stub reports the hub's pin installed and the agent's missing.
    assert_eq!(summary["hubInstalled"], json!(true));
    assert_eq!(summary["agentDeviceInstalled"], json!(false));
    let android = summary["platforms"]
        .as_array()
        .expect("platforms")
        .iter()
        .find(|entry| entry["platform"] == json!("android"))
        .expect("android");
    assert_eq!(android["available"], json!(true));
    // Host key checking was left at the user's own setting, so an unknown key
    // fails closed instead of being accepted.
    let calls = std::fs::read_to_string(stub_root().join("ssh-calls.log")).unwrap_or_default();
    assert!(
        !calls.contains("StrictHostKeyChecking"),
        "the probe set host key checking itself: {calls}"
    );
    assert!(calls.contains("BatchMode=yes"), "{calls}");
}

#[tokio::test]
async fn a_configured_ssh_host_is_listed_before_it_is_reachable() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    lane.settings(json!({
        "enableDeviceSupport": true,
        "deviceHosts": [{"id": "studio", "label": "Studio Mac", "target": "mac.local"}],
    }));
    let state = lane.ok("device.list", json!({"inspectOnly": true})).await;
    let host = state["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .find(|host| host["id"] == json!("studio"))
        .expect("the ssh host");
    assert_eq!(host["kind"], json!("ssh"));
    assert_eq!(host["hubInstalled"], json!(false));
    // Nothing is known to be reachable there yet, so both platforms say so.
    for entry in host["platforms"].as_array().expect("platforms") {
        assert_eq!(entry["available"], json!(false));
        assert!(
            entry["reason"]
                .as_str()
                .expect("a reason")
                .contains("Test its SSH connection"),
            "{entry}"
        );
    }
}

#[tokio::test]
async fn an_expo_account_without_a_credential_says_what_to_save() {
    let lane = Lane::new();
    let error = lane.err("device.easAccount", json!({})).await;
    assert_eq!(error["_tag"], json!("DeviceEasAccountError"));
    let reason = error["reason"].as_str().expect("a reason");
    assert!(reason.contains("EXPO_TOKEN"), "{reason}");
    // The original builds `message` from a getter, so it is not on the wire:
    // the client's own getter says the same thing from `reason`.
    assert_eq!(error.get("message"), None, "{error}");
}

#[tokio::test]
async fn an_expo_credential_behind_a_reference_is_refused_by_provider() {
    let lane = Lane::new();
    let error = lane
        .err(
            "device.easAccount",
            json!({"accessToken": {"provider": "1password", "reference": "op://v/i/f"}}),
        )
        .await;
    assert_eq!(error["_tag"], json!("DeviceEasAccountError"));
    assert!(
        error["reason"]
            .as_str()
            .expect("a reason")
            .contains("1password"),
        "{error}"
    );
}

#[tokio::test]
async fn a_secret_reference_without_the_provider_scope_is_refused() {
    let lane = Lane::new();
    let refused = lane
        .call(
            &[READ, OPERATE, SETTINGS_WRITE],
            "device.easAccount",
            json!({"accessToken": {"provider": "1password", "reference": "op://v/i/f"}}),
        )
        .await;
    match refused {
        Dispatch::Failure(error) => {
            assert_eq!(error["_tag"], json!("EnvironmentAuthorizationError"));
            assert_eq!(error["requiredPermission"], json!("providers:manage"));
        }
        _ => panic!("a secret reference needs the provider scope"),
    }
}

/// A Simlock gateway on loopback that answers `GET /v1/identity`.
fn gateway(answer: &'static str, status: u16) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a loopback port");
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
            let mut line = String::new();
            // Read the request line and its headers, which end at a blank one.
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let reason = if status == 200 { "OK" } else { "Error" };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                answer.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    origin
}

fn simlock_settings(lane: &Lane, origin: &str, token: &str) {
    lane.settings(json!({
        "simlockDeviceHostsEnabled": true,
        "simlockDeviceHosts": [{
            "id": "lab",
            "label": "Lab",
            "gatewayUrl": origin,
            "agentToken": token,
        }],
    }));
}

#[tokio::test]
async fn a_simlock_identity_comes_from_the_gateway() {
    let lane = Lane::new();
    let origin = gateway(r#"{"name":"lab-agent","role":"agent"}"#, 200);
    simlock_settings(&lane, &origin, "agent-token-xyz");
    let identity = lane
        .ok(
            "device.simlockIdentity",
            json!({"hostId": "lab", "gatewayUrl": origin}),
        )
        .await;
    assert_eq!(identity["signedInAs"], json!("lab-agent"));
    assert_eq!(identity["tokenSource"], json!("settings"));
    assert_eq!(identity["gatewayUrl"], json!(origin));
}

#[tokio::test]
async fn a_simlock_token_of_the_wrong_role_says_how_to_make_one() {
    let lane = Lane::new();
    let origin = gateway(r#"{"name":"someone","role":"admin"}"#, 200);
    simlock_settings(&lane, &origin, "admin-token");
    let error = lane
        .err(
            "device.simlockIdentity",
            json!({"hostId": "lab", "gatewayUrl": origin}),
        )
        .await;
    assert_eq!(error["_tag"], json!("DeviceSimlockIdentityError"));
    assert_eq!(
        error["reason"],
        json!("That is a admin token. Create one with --role agent.")
    );
}

#[tokio::test]
async fn a_gateway_that_refuses_the_token_never_quotes_its_own_text() {
    let lane = Lane::new();
    let origin = gateway(r#"{"error":"token 7f3a revoked by admin@lab"}"#, 401);
    simlock_settings(&lane, &origin, "stale-token");
    let error = lane
        .err(
            "device.simlockIdentity",
            json!({"hostId": "lab", "gatewayUrl": origin}),
        )
        .await;
    let reason = error["reason"].as_str().expect("a reason");
    assert!(!reason.contains("7f3a"), "{reason}");
    assert!(!reason.contains("admin@lab"), "{reason}");
    assert!(reason.contains("refused the agent token"), "{reason}");
}

#[tokio::test]
async fn each_method_checks_its_own_scope() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    let refused = |reply: Dispatch| -> String {
        match reply {
            Dispatch::Failure(error) => {
                assert_eq!(error["_tag"], json!("EnvironmentAuthorizationError"));
                error["requiredPermission"]
                    .as_str()
                    .expect("a permission")
                    .to_owned()
            }
            _ => panic!("the call should have been refused"),
        }
    };
    for (tag, payload) in [
        ("device.configure", json!({"enabled": true})),
        (
            "device.testHost",
            json!({"id": "a", "label": "A", "target": "h"}),
        ),
        ("device.easAccount", json!({})),
        ("device.simlockIdentity", json!({})),
    ] {
        assert_eq!(
            refused(lane.call(&[READ, OPERATE], tag, payload).await),
            "settings:write",
            "{tag}"
        );
    }
    for (tag, payload) in [
        (
            "device.open",
            json!({"threadId": "t", "deviceId": "d", "platform": "android"}),
        ),
        ("device.close", json!({"threadId": "t"})),
        (
            "device.shutdown",
            json!({"deviceId": "d", "platform": "android"}),
        ),
        ("device.action", json!({"deviceId": "d", "type": "shake"})),
    ] {
        assert_eq!(
            refused(lane.call(&[READ, SETTINGS_WRITE], tag, payload).await),
            "orchestration:operate",
            "{tag}"
        );
    }
    for (tag, payload) in [
        ("device.list", json!({})),
        ("device.detail", json!({"deviceId": "d"})),
        ("subscribeDeviceState", json!({})),
    ] {
        assert_eq!(
            refused(lane.call(&[OPERATE, SETTINGS_WRITE], tag, payload).await),
            "orchestration:read",
            "{tag}"
        );
    }
    // Retrying a host or installing a tool raises a read to an operate.
    for payload in [
        json!({"retryHostId": "local"}),
        json!({"updateTool": "hub"}),
    ] {
        assert_eq!(
            refused(lane.call(&[READ], "device.list", payload).await),
            "orchestration:operate"
        );
    }
    // Nothing ran: the hub was never started.
    assert!(lane.hub_calls().is_empty());
}

#[tokio::test]
async fn a_payload_that_fails_its_schema_is_refused_before_anything_runs() {
    let lane = Lane::new();
    lane.install_hub(one_emulator());
    for (tag, payload) in [
        ("device.open", json!({"threadId": "t1"})),
        (
            "device.open",
            json!({"threadId": "t1", "deviceId": "d", "platform": "windows"}),
        ),
        ("device.detail", json!({})),
        (
            "device.action",
            json!({"deviceId": "d", "type": "levitate"}),
        ),
        ("device.list", json!({"updateTool": "everything"})),
        ("device.testHost", json!({"id": "a", "label": "A"})),
        ("subscribeDeviceState", json!([])),
    ] {
        let error = lane.err(tag, payload.clone()).await;
        assert_eq!(
            error["_tag"],
            json!("DeviceInvalidPayload"),
            "{tag} accepted {payload}"
        );
    }
    assert!(lane.hub_calls().is_empty());
}

/// One payload and one reply of each kind for every owned method, pinned so
/// `tools/verify-device.mjs` can decode them with the original schemas. Set
/// `T3_UPDATE_FIXTURES=1` to rewrite the file after an intended change.
const FIXTURE_FILE: &str = "device-wire.json";
/// What the recorded times and the Simlock gateway's port become, so the file
/// does not change from one run to the next.
const FIXTURE_TIME: &str = "2025-01-02T03:04:05.678Z";
const FIXTURE_PORT: u16 = 7722;

struct Recorder {
    wire: serde_json::Map<String, Value>,
    lane: Lane,
}

impl Recorder {
    fn record(&mut self, tag: &str, kind: &str, value: Value) {
        self.wire
            .entry(tag.to_owned())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("an object")
            .entry(kind.to_owned())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("an array")
            .push(value);
    }

    async fn call(&mut self, tag: &str, payload: Value) -> Dispatch {
        self.record(tag, "payloads", payload.clone());
        self.lane.call(&ALL_SCOPES, tag, payload).await
    }

    async fn ok(&mut self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Success(value) => {
                self.record(tag, "success", value.clone());
                value
            }
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn err(&mut self, tag: &str, payload: Value) {
        match self.call(tag, payload).await {
            Dispatch::Failure(error) => self.record(tag, "error", error),
            Dispatch::Success(value) => panic!("{tag} succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} streamed"),
        }
    }

    async fn stream(&mut self, tag: &str, payload: Value) -> mpsc::Receiver<Vec<Value>> {
        match self.call(tag, payload).await {
            Dispatch::Stream { initial, updates } => {
                for item in initial {
                    self.record(tag, "success", item);
                }
                updates
            }
            Dispatch::Success(value) => panic!("{tag} answered {value}"),
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
        }
    }
}

/// Linux only: off macOS the local host reports iOS unavailable with a fixed
/// reason, which is what the pinned host summaries hold.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_pinned_wire_fixture_matches_live_replies() {
    let gateway_port = {
        // A gateway on the pinned port, so the recorded URL is stable. Another
        // test's gateway takes a free port instead.
        let origin = gateway(r#"{"name":"lab-agent","role":"agent"}"#, 200);
        origin
            .rsplit_once(':')
            .expect("a port")
            .1
            .parse::<u16>()
            .expect("a number")
    };
    let mut wire = Recorder {
        wire: serde_json::Map::new(),
        lane: Lane::new(),
    };
    wire.lane.install_hub(one_emulator());
    wire.lane
        .install_tool("agent-device", &["bin", "agent-device.mjs"], None);

    let mut updates = wire.stream("subscribeDeviceState", json!({})).await;
    wire.ok("device.list", json!({"inspectOnly": true})).await;
    wire.ok(
        "device.configure",
        json!({"enabled": true, "agentAccessEnabled": false, "onboardingCompleted": true}),
    )
    .await;
    wire.ok("device.list", json!({"retryHostId": "local"}))
        .await;
    wire.ok(
        "device.open",
        json!({
            "threadId": "thread-a",
            "hostId": "local",
            "deviceId": "Pixel_7_API_34",
            "platform": "android",
            "boot": true,
        }),
    )
    .await;
    wire.ok(
        "device.detail",
        json!({"hostId": "local", "deviceId": "Pixel_7_API_34"}),
    )
    .await;
    wire.ok(
        "device.action",
        json!({
            "hostId": "local",
            "deviceId": "Pixel_7_API_34",
            "type": "setAppearance",
            "value": "dark",
        }),
    )
    .await;
    wire.ok(
        "device.close",
        json!({
            "hostId": "local",
            "threadId": "thread-a",
            "deviceId": "Pixel_7_API_34",
            "shutdown": false,
        }),
    )
    .await;
    wire.ok(
        "device.shutdown",
        json!({"hostId": "local", "deviceId": "Pixel_7_API_34", "platform": "android"}),
    )
    .await;
    wire.ok(
        "device.testHost",
        json!({
            "kind": "ssh",
            "id": "studio",
            "label": "Studio Mac",
            "target": "mac.local",
            "port": 22,
        }),
    )
    .await;
    // The two refusals every method has in common, and one of each credential
    // check's own.
    wire.err(
        "device.detail",
        json!({"hostId": "local", "deviceId": "Nexus_5"}),
    )
    .await;
    wire.err(
        "device.open",
        json!({
            "threadId": "thread-a",
            "hostId": "nowhere",
            "deviceId": "Pixel_7_API_34",
            "platform": "android",
        }),
    )
    .await;
    wire.err("device.easAccount", json!({})).await;
    wire.err(
        "device.simlockIdentity",
        json!({"gatewayUrl": "http://127.0.0.1:1/"}),
    )
    .await;
    // The Simlock gateway this test started answers the identity check.
    let origin = format!("http://127.0.0.1:{gateway_port}");
    wire.lane.settings(json!({
        "enableDeviceSupport": true,
        "simlockDeviceHostsEnabled": true,
        "simlockDeviceHosts": [{
            "id": "lab", "label": "Lab", "gatewayUrl": origin, "agentToken": "agent-token-xyz",
        }],
    }));
    wire.ok(
        "device.simlockIdentity",
        json!({"hostId": "lab", "gatewayUrl": origin}),
    )
    .await;

    // Every state the methods above published, in order. A listing republishes
    // the same hosts and devices under a new revision, so only a state that
    // differs in something other than its revision is pinned.
    let mut published = 0;
    let mut previous: Option<Value> = None;
    while let Ok(Some(batch)) = tokio::time::timeout(Duration::from_secs(2), updates.recv()).await {
        for state in batch {
            published += 1;
            let mut shape = state.clone();
            shape.as_object_mut().expect("an object").remove("revision");
            if previous.as_ref() == Some(&shape) {
                continue;
            }
            previous = Some(shape);
            wire.record("subscribeDeviceState", "success", state);
        }
    }
    assert!(published >= 8, "only {published} states were published");

    let state_dir = wire.lane.path().to_string_lossy().into_owned();
    let pinned = serde_json::to_string(&Value::Object(std::mem::take(&mut wire.wire)))
        .expect("the recording is JSON")
        .replace(&gateway_port.to_string(), &FIXTURE_PORT.to_string())
        .replace(&state_dir, "/state");
    let mut pinned: Value = serde_json::from_str(&pinned).expect("still JSON");
    pin_times(&mut pinned);
    let pinned = format!(
        "{}\n",
        serde_json::to_string_pretty(&pinned).expect("pretty JSON")
    );

    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(FIXTURE_FILE);
    if std::env::var("T3_UPDATE_FIXTURES").is_ok() {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the directory");
        std::fs::write(&path, &pinned).expect("the fixture");
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        committed, pinned,
        "fixtures/{FIXTURE_FILE} is out of date; rerun with T3_UPDATE_FIXTURES=1"
    );
}

/// Replaces the two recorded times, which move with the clock.
fn pin_times(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                if (key == "openedAt" || key == "readAt") && field.is_string() {
                    *field = json!(FIXTURE_TIME);
                } else {
                    pin_times(field);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                pin_times(item);
            }
        }
        _ => {}
    }
}
