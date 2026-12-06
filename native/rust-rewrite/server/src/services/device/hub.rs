//! apps/server/src/device/DeviceHubOperations.ts: discovery and lifecycle for
//! the devices a ready host can run, spoken to expo-device-hub over HTTP, with
//! the `adb` and `emulator` fallbacks the original adds where the hub is
//! silent.

use std::time::Duration;

use serde_json::{Value, json};

use super::errors::{self, BootReason, OperationReason, bound_diagnostics};
use super::http::{self, Request};
use super::run::{Options, Runner};

const BOOT_TIMEOUT: Duration = Duration::from_secs(180);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);
/// The hub's Android shutdown waits up to 30 s for the emulator to leave adb.
const ANDROID_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(45);
const ADB_DEVICES_TIMEOUT_MS: u64 = 10_000;
/// Let the hub's own 30 s simctl timeout report its cause first.
const LIST_TIMEOUT_SECONDS: u64 = 40;

/// expo-device-hub 0.22.1 returns no Android devices when avdmanager fails.
const AVDMANAGER_LIST_FAILED: &str = "[android-utils] Failed to run `avdmanager list avd`";

/// The simulator listing failures expo-device-hub reports only as text.
const SIMULATOR_LIST_FAILED_PREFIXES: &[&str] = &[
    "[apple-utils] Failed to run `xcrun simctl list devices",
    "[apple-utils] Failed to parse JSON output:",
    "[apple-utils] Failed to list devices:",
    "[apple-utils] `xcrun simctl list devices --json` did not respond within ",
];

/// A simulator the hub reports; `simctl io` on the default display is the
/// fallback for a runtime whose numeric display ids Xcode 26 rejects.
const DEFAULT_DISPLAY_SCREENSHOT: &str = r#"f=$(mktemp -t t3-screenshot) || exit 1
trap 'rm -f "$f"' 0
xcrun simctl io "$1" screenshot --type=png "$f" >/dev/null && base64 -i "$f""#;

/// One device as the hub lists it, which is `DeviceSummary` without its host.
#[derive(Clone, Debug, PartialEq)]
pub struct HostDevice {
    pub id: String,
    pub name: String,
    pub version: String,
    pub platform: String,
    pub booted: bool,
    pub physical: bool,
}

impl HostDevice {
    pub fn to_summary(&self, host_id: &str) -> Value {
        json!({
            "hostId": host_id,
            "id": self.id,
            "platform": self.platform,
            "name": self.name,
            "version": self.version,
            "booted": self.booted,
            "physical": self.physical,
        })
    }

    fn decode(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.to_owned(),
            name: value.get("name")?.as_str()?.to_owned(),
            version: value.get("version")?.as_str()?.to_owned(),
            platform: match value.get("platform")?.as_str()? {
                platform @ ("ios" | "android") => platform.to_owned(),
                _ => return None,
            },
            booted: value.get("booted")?.as_bool()?,
            physical: value.get("physical")?.as_bool()?,
        })
    }
}

/// What one listing found, as `DeviceOperations.list` answers.
pub struct Listing {
    pub devices: Vec<HostDevice>,
    pub detail: Option<String>,
    pub android_discovery_incomplete: bool,
    pub incomplete_platforms: Vec<String>,
}

/// The hub a ready host serves, and the host command runner its fallbacks use.
pub struct Hub {
    pub host_id: String,
    pub origin: String,
    pub token: Option<String>,
    pub runner: Runner,
    pub ios_available: bool,
    pub android_available: bool,
    /// Gates listing AVDs, which the hub does not report until they boot.
    pub avds_available: bool,
}

/// Hub diagnostics quote a `util.inspect` of Node's exec error; the stack
/// follows the first frame, so only the lines before it are kept.
fn error_head(error: &str) -> String {
    let lines: Vec<&str> = error.split(['\r', '\n']).collect();
    let first_frame = lines.iter().position(|line| {
        line.trim_start().starts_with("at ") && line.starts_with(char::is_whitespace)
    });
    let kept = match first_frame {
        Some(index) => &lines[..index],
        None => &lines[..],
    };
    kept.iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn vendor_prefix(platform: &str) -> &'static str {
    if platform == "ios" {
        "/vendor/serve-sim"
    } else {
        "/vendor/serve-emu"
    }
}

/// `runsOnXcode26Runtime`: a version whose major is 26 or lower.
fn runs_on_xcode_26_runtime(version: &str) -> bool {
    version
        .strip_prefix("iOS ")
        .and_then(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        })
        .is_some_and(|major| major <= 26)
}

/// `[key]: [value]` of `adb shell getprop`.
fn getprop_entry(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    let rest = line.strip_prefix('[')?;
    let (key, rest) = rest.split_once("]: [")?;
    let value = rest.strip_suffix(']')?;
    Some((key.to_owned(), value.to_owned()))
}

impl Hub {
    fn request<'a>(&self, method: &'a str, url: &'a str) -> Request<'a> {
        let mut request = match method {
            "POST" => Request::post(url),
            _ => Request::get(url),
        };
        if let Some(token) = &self.token {
            request = request.bearer(token);
        }
        request
    }

    async fn hub_json(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        operation: &str,
        timeout: Duration,
    ) -> Result<Value, Value> {
        let url = format!("{}{path}", self.origin);
        let mut request = self.request(method, &url).timeout(timeout);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = http::send(request).await.map_err(|_| {
            errors::operation_failed(
                operation,
                OperationReason::RequestFailed,
                None,
                json!("The device hub did not answer."),
            )
        })?;
        if !response.is_ok() {
            return Err(errors::operation_failed(
                operation,
                OperationReason::RequestFailed,
                None,
                json!(format!("The device hub answered HTTP {}.", response.status)),
            ));
        }
        serde_json::from_slice::<Value>(&response.body).map_err(|_| {
            errors::operation_failed(
                operation,
                OperationReason::RequestFailed,
                None,
                json!("The device hub's answer could not be read."),
            )
        })
    }

    /// Booting alone does not attach a serve-sim helper; the grid start does
    /// both and is idempotent for a booted simulator.
    async fn attach_ios_stream(&self, udid: &str) -> Result<Value, Value> {
        self.hub_json(
            "POST",
            &format!("{}/grid/api/start", vendor_prefix("ios")),
            Some(&json!({"udid": udid})),
            "attach stream",
            BOOT_TIMEOUT,
        )
        .await
    }

    /// Mirrors the hub's own adb discovery for when it skips it.
    async fn list_adb_devices(&self) -> Option<Vec<HostDevice>> {
        let listed = self.runner.run("adb", &["devices", "-l"]).await;
        if !listed.ok() {
            return None;
        }
        let serials: Vec<String> = listed
            .stdout
            .split(['\r', '\n'])
            .filter_map(|line| {
                let mut columns = line.split_whitespace();
                match (columns.next(), columns.next()) {
                    (Some(serial), Some("device")) if !serial.is_empty() => Some(serial.to_owned()),
                    _ => None,
                }
            })
            .collect();
        let mut devices = Vec::new();
        for serial in serials {
            let getprop = self
                .runner
                .run("adb", &["-s", &serial, "shell", "getprop"])
                .await;
            let props: std::collections::HashMap<String, String> = getprop
                .stdout
                .split(['\r', '\n'])
                .filter_map(getprop_entry)
                .collect();
            let emulator = props.get("ro.kernel.qemu").map(String::as_str) == Some("1")
                || props.get("ro.boot.qemu").map(String::as_str) == Some("1");
            let avd_name = if emulator {
                let named = self
                    .runner
                    .run("adb", &["-s", &serial, "emu", "avd", "name"])
                    .await;
                named
                    .stdout
                    .split(['\r', '\n'])
                    .map(str::trim)
                    .find(|line| !line.is_empty() && *line != "OK" && !line.starts_with("KO"))
                    .map(str::to_owned)
            } else {
                None
            };
            let model = props.get("ro.product.model");
            let manufacturer = props.get("ro.product.manufacturer");
            let release = props.get("ro.build.version.release");
            let name = if emulator {
                avd_name.unwrap_or_else(|| serial.clone())
            } else {
                match model {
                    Some(model) => [manufacturer.map(String::as_str), Some(model.as_str())]
                        .into_iter()
                        .flatten()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" "),
                    None => serial.clone(),
                }
            };
            let version = match release {
                Some(release) if !release.is_empty() => {
                    let numeric = release.chars().all(|c| c.is_ascii_digit());
                    if numeric {
                        format!("Android {release}.0")
                    } else {
                        format!("Android {release}")
                    }
                }
                _ => "Android".to_owned(),
            };
            devices.push(HostDevice {
                id: serial.clone(),
                name,
                platform: "android".to_owned(),
                version,
                booted: true,
                physical: !emulator,
            });
        }
        Some(devices)
    }

    pub async fn list(&self) -> Result<Listing, Value> {
        let url = format!("{}/api/devices", self.origin);
        let response = http::send(
            self.request("GET", &url)
                .timeout(Duration::from_secs(LIST_TIMEOUT_SECONDS)),
        )
        .await;
        // A listing that did not answer in time keeps the last known devices.
        let hub_list = match response {
            Err(http::Failure::TimedOut) => {
                let mut incomplete = Vec::new();
                if self.ios_available {
                    incomplete.push("ios".to_owned());
                }
                if self.android_available {
                    incomplete.push("android".to_owned());
                }
                return Ok(Listing {
                    devices: Vec::new(),
                    detail: Some(format!(
                        "The device hub did not answer within {LIST_TIMEOUT_SECONDS} seconds."
                    )),
                    android_discovery_incomplete: false,
                    incomplete_platforms: incomplete,
                });
            }
            Err(http::Failure::Transport) => {
                return Err(errors::operation_failed(
                    "list",
                    OperationReason::RequestFailed,
                    None,
                    json!("The device hub did not answer."),
                ));
            }
            Ok(response) if !response.is_ok() => {
                return Err(errors::operation_failed(
                    "list",
                    OperationReason::RequestFailed,
                    None,
                    json!(format!("The device hub answered HTTP {}.", response.status)),
                ));
            }
            Ok(response) => serde_json::from_slice::<Value>(&response.body).map_err(|_| {
                errors::operation_failed(
                    "list",
                    OperationReason::RequestFailed,
                    None,
                    json!("The device hub's listing could not be read."),
                )
            })?,
        };
        let listed = |key: &str| -> Vec<HostDevice> {
            hub_list
                .get(key)
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(HostDevice::decode).collect())
                .unwrap_or_default()
        };
        let simulators = listed("simulators");
        let mut devices: Vec<HostDevice> = simulators.clone();
        devices.extend(listed("emulators"));
        let hub_errors: Vec<(String, String)> = hub_list
            .get("errors")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|error| {
                        Some((
                            error.get("message")?.as_str()?.to_owned(),
                            error
                                .get("error")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut details: Vec<String> = hub_errors
            .iter()
            .filter(|(message, error)| self.is_worth_reporting(message, error))
            .map(|(message, error)| {
                let head = error_head(error);
                bound_diagnostics(&if head.is_empty() {
                    message.clone()
                } else {
                    format!("{message} {head}")
                })
            })
            .collect();
        let mut android_discovery_incomplete = false;
        if self.android_available
            && hub_errors
                .iter()
                .any(|(message, _)| message.starts_with(AVDMANAGER_LIST_FAILED))
        {
            match self.list_adb_devices().await {
                None => {
                    android_discovery_incomplete = true;
                    details.push("Could not list Android devices (adb devices -l).".to_owned());
                }
                Some(found) => devices.extend(found),
            }
        }
        if self.avds_available {
            let avds = self.runner.run("emulator", &["-list-avds"]).await;
            // Discovered devices stay listed; the AVDs that could not be
            // listed are a warning.
            if !avds.ok() {
                android_discovery_incomplete = true;
                details.push(format!(
                    "Could not list Android virtual devices (emulator -list-avds, exit code {}). Discovered devices remain available.",
                    avds.code
                ));
            }
            let names = if avds.ok() {
                avds.stdout
            } else {
                String::new()
            };
            for name in names
                .split(['\r', '\n'])
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                let already = devices
                    .iter()
                    .any(|device| device.platform == "android" && device.name == name);
                if !already {
                    devices.push(HostDevice {
                        id: name.to_owned(),
                        name: name.to_owned(),
                        platform: "android".to_owned(),
                        version: "Android".to_owned(),
                        booted: false,
                        physical: false,
                    });
                }
            }
        }
        let simulators_unlisted = simulators.is_empty()
            && hub_errors.iter().any(|(message, _)| {
                SIMULATOR_LIST_FAILED_PREFIXES
                    .iter()
                    .any(|prefix| message.starts_with(prefix))
            });
        Ok(Listing {
            devices,
            detail: if details.is_empty() {
                None
            } else {
                Some(details.join("\n"))
            },
            android_discovery_incomplete,
            incomplete_platforms: if simulators_unlisted {
                vec!["ios".to_owned()]
            } else {
                Vec::new()
            },
        })
    }

    /// The hub's failed probes the original hides, because the host summary
    /// already explains each of them.
    fn is_worth_reporting(&self, message: &str, error: &str) -> bool {
        if !self.android_available && message.starts_with("[android-utils] ") {
            return false;
        }
        if !self.avds_available && message.starts_with(AVDMANAGER_LIST_FAILED) {
            return false;
        }
        // CoreSimulator can retain deleted devices; their optional usage
        // timestamps are absent.
        let retained_device = message
            .strip_prefix("[apple-utils] Failed to read CoreSimulator plist at ")
            .is_some_and(|path| {
                path.ends_with("/device.plist:")
                    && path.contains("/CoreSimulator/Devices/")
                    && path
                        .rsplit_once("/CoreSimulator/Devices/")
                        .is_some_and(|(_, rest)| {
                            rest.strip_suffix("/device.plist:")
                                .is_some_and(|udid| !udid.contains('/'))
                        })
            })
            && (error.starts_with("Error: ENOENT:")
                || error.contains("code: 'ENOENT'")
                || error.contains("code: \"ENOENT\""));
        !retained_device
    }

    pub async fn boot(&self, device: &HostDevice) -> Result<String, Value> {
        let result = self
            .hub_json(
                "POST",
                "/api/devices/boot",
                Some(&json!({
                    "platform": device.platform,
                    "id": device.id,
                    "name": device.name,
                })),
                "boot",
                BOOT_TIMEOUT,
            )
            .await?;
        if result.get("ok").and_then(Value::as_bool) != Some(true) {
            // Keep the hub's launch command and nested failure available.
            let mut parts: Vec<String> = Vec::new();
            if let Some(error) = result.get("error").and_then(Value::as_str) {
                parts.push(error.to_owned());
            }
            for error in result
                .get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                for key in ["message", "error"] {
                    if let Some(text) = error.get(key).and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    }
                }
            }
            let diagnostics = parts
                .into_iter()
                .filter(|part| !part.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            let bounded = bound_diagnostics(&diagnostics);
            return Err(errors::boot_failed(
                &self.host_id,
                &device.id,
                BootReason::classify(&diagnostics),
                (!diagnostics.is_empty()).then_some(bounded.as_str()),
                result,
            ));
        }
        if device.platform == "ios" {
            self.attach_ios_stream(&device.id).await?;
        }
        // An Android AVD changes id when it boots, so the hub's id wins.
        Ok(result
            .get("serial")
            .and_then(Value::as_str)
            .or_else(|| result.get("id").and_then(Value::as_str))
            .unwrap_or(&device.id)
            .to_owned())
    }

    /// Prepares the stream of a device that is already booted.
    pub async fn attach(&self, device: &HostDevice) -> Result<(), Value> {
        if device.platform == "ios" {
            self.attach_ios_stream(&device.id).await?;
        }
        Ok(())
    }

    /// The hub rejects a shutdown once `adb emu kill` has no serial left, as
    /// on a retry after an exit that outlasted the request. Like the hub,
    /// count an emulator as off once adb no longer lists its serial.
    async fn emulator_exited(&self, serial: &str) -> bool {
        let looks_like_emulator = serial
            .strip_prefix("emulator-")
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()));
        if !looks_like_emulator {
            return false;
        }
        let listed = self
            .runner
            .run_with(
                "adb",
                &["devices"],
                &Options::timeout(ADB_DEVICES_TIMEOUT_MS),
            )
            .await;
        listed.ok()
            && !listed
                .stdout
                .split(['\r', '\n'])
                .any(|line| line.split_whitespace().next() == Some(serial))
    }

    pub async fn shutdown(&self, device_id: &str, platform: &str) -> Result<(), Value> {
        let post = |path: String, body: Value, timeout: Duration| async move {
            let result = self
                .hub_json("POST", &path, Some(&body), "shutdown", timeout)
                .await?;
            if result.get("ok").and_then(Value::as_bool) == Some(true) {
                Ok(())
            } else {
                Err(errors::operation_failed(
                    "shutdown",
                    OperationReason::HubRejected,
                    None,
                    result,
                ))
            }
        };
        if platform == "ios" {
            // serve-sim's shutdown closes its capture session before it runs
            // `simctl shutdown`; the hub's generic shutdown can leave that
            // session cached. serve-sim runs simctl bare, though, so a
            // simulator that is already off fails there.
            let outcome = post(
                format!("{}/grid/api/shutdown", vendor_prefix("ios")),
                json!({"udid": device_id}),
                Duration::from_secs(15),
            )
            .await;
            if let Err(error) = outcome {
                let already_off = self.list().await.is_ok_and(|listing| {
                    listing
                        .devices
                        .iter()
                        .any(|candidate| candidate.id == device_id && !candidate.booted)
                });
                if !already_off {
                    return Err(error);
                }
            }
            return Ok(());
        }
        let outcome = post(
            "/api/devices/shutdown".to_owned(),
            json!({"platform": platform, "id": device_id}),
            ANDROID_SHUTDOWN_TIMEOUT,
        )
        .await;
        if let Err(error) = outcome
            && !self.emulator_exited(device_id).await
        {
            return Err(error);
        }
        Ok(())
    }

    /// `simctl io` on the default display, for a runtime whose numeric display
    /// ids Xcode 26 rejects.
    async fn default_display_screenshot(&self, udid: &str) -> Result<Vec<u8>, Value> {
        let capture = self
            .runner
            .run_with(
                "sh",
                &["-c", DEFAULT_DISPLAY_SCREENSHOT, "sh", udid],
                &Options {
                    timeout_ms: Some(SCREENSHOT_TIMEOUT.as_millis() as u64),
                    max_output_bytes: Some(64 * 1024 * 1024),
                    stdin: None,
                },
            )
            .await;
        if !capture.ok() {
            return Err(errors::operation_failed(
                "screenshot",
                OperationReason::CommandFailed,
                Some(capture.code),
                json!(capture.stderr.trim()),
            ));
        }
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(capture.stdout.trim())
            .map_err(|_| {
                errors::operation_failed(
                    "screenshot",
                    OperationReason::CommandFailed,
                    Some(capture.code),
                    json!("The capture was not base64."),
                )
            })
    }

    pub async fn screenshot(&self, device: &HostDevice) -> Result<Vec<u8>, Value> {
        let url = format!(
            "{}{}/api/screenshot?device={}",
            self.origin,
            vendor_prefix(&device.platform),
            encode_query_component(&device.id)
        );
        let response = http::send(self.request("POST", &url).timeout(SCREENSHOT_TIMEOUT)).await;
        let rejected = match response {
            Ok(response) if response.is_ok() => return Ok(response.body),
            Ok(response) => errors::operation_failed(
                "screenshot",
                OperationReason::HubRejected,
                None,
                json!(format!("The device hub answered HTTP {}.", response.status)),
            ),
            Err(_) => errors::operation_failed(
                "screenshot",
                OperationReason::RequestFailed,
                None,
                json!("The device hub did not answer."),
            ),
        };
        let hub_rejected = rejected.get("reason").and_then(Value::as_str) == Some("hub_rejected");
        if device.platform == "ios" && runs_on_xcode_26_runtime(&device.version) && hub_rejected {
            return self.default_display_screenshot(&device.id).await;
        }
        Err(rejected)
    }
}

/// `encodeURIComponent` for the one query value the hub takes.
fn encode_query_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let keep = byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(byte);
        if keep {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `extractPng` of DeviceService.ts: a hub answer that is not a whole PNG is
/// rejected rather than passed on.
pub fn extract_png(bytes: &[u8]) -> Option<&[u8]> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    const END: [u8; 8] = [0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D'];
    let start = bytes
        .windows(SIGNATURE.len())
        .position(|window| window == SIGNATURE)?;
    let rest = &bytes[start..];
    let end = rest.windows(END.len()).position(|window| window == END)?;
    // IEND's four-byte CRC follows its type.
    let finish = end + END.len() + 4;
    (finish <= rest.len()).then(|| &rest[..finish])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inspected_node_error_keeps_only_its_head() {
        let error = "Error: spawn failed\n  at one (a.js:1)\n  at two (b.js:2)";
        assert_eq!(error_head(error), "Error: spawn failed");
        assert_eq!(error_head(""), "");
    }

    #[test]
    fn getprop_lines_decode() {
        assert_eq!(
            getprop_entry("[ro.product.model]: [Pixel 8]"),
            Some(("ro.product.model".to_owned(), "Pixel 8".to_owned()))
        );
        assert_eq!(
            getprop_entry("[ro.empty]: []"),
            Some(("ro.empty".to_owned(), String::new()))
        );
        assert_eq!(getprop_entry("nonsense"), None);
    }

    #[test]
    fn xcode_26_runtimes_are_recognised() {
        assert!(runs_on_xcode_26_runtime("iOS 26.0"));
        assert!(runs_on_xcode_26_runtime("iOS 18.2"));
        assert!(!runs_on_xcode_26_runtime("iOS 27.0"));
        assert!(!runs_on_xcode_26_runtime("Android 15"));
    }

    #[test]
    fn a_retained_core_simulator_device_is_not_reported() {
        let hub = Hub {
            host_id: "local".to_owned(),
            origin: "http://127.0.0.1:1".to_owned(),
            token: None,
            runner: Runner::local(),
            ios_available: true,
            android_available: true,
            avds_available: true,
        };
        assert!(!hub.is_worth_reporting(
            "[apple-utils] Failed to read CoreSimulator plist at /Users/a/Library/Developer/CoreSimulator/Devices/ABC/device.plist:",
            "Error: ENOENT: no such file",
        ));
        assert!(hub.is_worth_reporting("[apple-utils] Something else", ""));
    }

    #[test]
    fn a_missing_android_sdks_hub_probes_are_hidden() {
        let hub = Hub {
            host_id: "local".to_owned(),
            origin: "http://127.0.0.1:1".to_owned(),
            token: None,
            runner: Runner::local(),
            ios_available: true,
            android_available: false,
            avds_available: false,
        };
        assert!(!hub.is_worth_reporting("[android-utils] adb missing", ""));
        assert!(!hub.is_worth_reporting(AVDMANAGER_LIST_FAILED, ""));
    }

    #[test]
    fn a_whole_png_is_extracted_from_a_longer_body() {
        let mut body = b"junk".to_vec();
        body.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        body.extend_from_slice(b"IDATdata");
        body.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D']);
        body.extend_from_slice(&[1, 2, 3, 4]);
        body.extend_from_slice(b"trailing");
        let png = extract_png(&body).expect("a png");
        assert_eq!(png.len(), 8 + 8 + 8 + 4);
        assert_eq!(png[0], 0x89);
        assert!(extract_png(b"not a png").is_none());
    }

    #[test]
    fn a_device_id_is_encoded_for_the_query() {
        assert_eq!(encode_query_component("ABC-123"), "ABC-123");
        assert_eq!(encode_query_component("a b/c"), "a%20b%2Fc");
    }

    #[test]
    fn a_hub_device_decodes_only_with_every_field() {
        let value = json!({
            "id": "udid", "name": "iPhone", "version": "iOS 18.0",
            "platform": "ios", "booted": true, "physical": false,
        });
        assert_eq!(
            HostDevice::decode(&value).expect("a device").id,
            "udid".to_owned()
        );
        let mut missing = value.clone();
        missing.as_object_mut().unwrap().remove("booted");
        assert!(HostDevice::decode(&missing).is_none());
        let mut wrong = value;
        wrong["platform"] = json!("web");
        assert!(HostDevice::decode(&wrong).is_none());
    }
}
