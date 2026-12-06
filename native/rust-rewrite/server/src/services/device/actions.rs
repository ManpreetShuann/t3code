//! apps/server/src/device/DeviceActions.ts: the typed actions a device
//! accepts, and the detail read back from it. serve-sim's preview socket
//! accepts shell commands, so only these typed actions reach the host.
//!
//! Every command here is `xcrun simctl` or `adb`, neither of which exists on
//! Linux CI; the tests drive them through stub executables on a per-test PATH.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::decode::Action;
use super::errors::{self, OperationReason};
use super::run::{Options, Output, Runner};

/// What a ready host lends an action: its runner and the serve-sim helpers.
pub struct Target {
    pub runner: Runner,
    pub node_path: PathBuf,
    pub serve_sim_ax_settings: Option<PathBuf>,
    pub serve_sim_cli: Option<PathBuf>,
}

const IOS_ACTIONS: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setLiquidGlass",
    "setColorFilter",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
    "sendPush",
];

const ANDROID_ACTIONS: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setOrientation",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
];

const IOS_TOGGLES: &[&str] = &[
    "reduceMotion",
    "increaseContrast",
    "reduceTransparency",
    "showBorders",
    "voiceOver",
];
const ANDROID_TOGGLES: &[&str] = &["reduceMotion", "networkEnabled"];

/// `IOS_TEXT_SIZES`: the content-size category each size maps to.
fn ios_text_size(size: &str) -> &'static str {
    match size {
        "small" => "small",
        "large" => "extra-extra-large",
        "extra-large" => "accessibility-large",
        _ => "large",
    }
}

/// `ANDROID_TEXT_SIZES`: the `font_scale` each size maps to.
fn android_text_size(size: &str) -> &'static str {
    match size {
        "small" => "0.85",
        "large" => "1.15",
        "extra-large" => "1.3",
        _ => "1.0",
    }
}

/// `textSizeFromIos`.
fn text_size_from_ios(category: &str) -> &'static str {
    match category {
        "small" => "small",
        "extra-extra-large" => "large",
        "accessibility-large" => "extra-large",
        "large" => "default",
        _ => {
            if category.starts_with("accessibility") {
                "extra-large"
            } else if category == "extra-small" || category == "medium" {
                "small"
            } else if category.contains("extra") {
                "large"
            } else {
                "default"
            }
        }
    }
}

/// `textSizeFromAndroid`.
fn text_size_from_android(scale: f64) -> &'static str {
    if scale <= 0.9 {
        "small"
    } else if scale >= 1.25 {
        "extra-large"
    } else if scale >= 1.1 {
        "large"
    } else {
        "default"
    }
}

/// `IOS_TOGGLE_OPTIONS`: the serve-sim option each toggle sets.
fn ios_toggle_option(setting: &str) -> Option<&'static str> {
    Some(match setting {
        "reduceMotion" => "reduce-motion",
        "increaseContrast" => "increase-contrast",
        "reduceTransparency" => "reduce-transparency",
        "showBorders" => "show-borders",
        "voiceOver" => "voiceover",
        _ => return None,
    })
}

/// `IOS_TCC_SERVICES`: the privacy service each permission maps to.
fn ios_tcc_service(permission: &str) -> Option<&'static str> {
    Some(match permission {
        "camera" => "camera",
        "microphone" => "microphone",
        "photos" => "photos",
        "contacts" => "contacts",
        "calendar" => "calendar",
        "reminders" => "reminders",
        "motion" => "motion",
        "media-library" => "media-library",
        "faceid" => "faceid",
        _ => return None,
    })
}

/// `ANDROID_PERMISSIONS`: the Android permissions each one covers.
fn android_permissions(permission: &str) -> Option<&'static [&'static str]> {
    Some(match permission {
        "camera" => &["android.permission.CAMERA"],
        "microphone" => &["android.permission.RECORD_AUDIO"],
        "photos" => &[
            "android.permission.READ_MEDIA_IMAGES",
            "android.permission.READ_EXTERNAL_STORAGE",
        ],
        "contacts" => &[
            "android.permission.READ_CONTACTS",
            "android.permission.WRITE_CONTACTS",
        ],
        "calendar" => &[
            "android.permission.READ_CALENDAR",
            "android.permission.WRITE_CALENDAR",
        ],
        "location" => &[
            "android.permission.ACCESS_FINE_LOCATION",
            "android.permission.ACCESS_COARSE_LOCATION",
        ],
        "notifications" => &["android.permission.POST_NOTIFICATIONS"],
        "motion" => &["android.permission.ACTIVITY_RECOGNITION"],
        _ => return None,
    })
}

/// Android numbers rotations from the display's natural orientation and the
/// emulator's accelerometer reports gravity in that same frame, so both tables
/// are keyed by the orientation a portrait-native device shows at each
/// rotation.
fn android_gravity(orientation: &str) -> &'static str {
    match orientation {
        "landscape_left" => "9.81:0:0",
        "portrait_upside_down" => "0:-9.81:0",
        "landscape_right" => "-9.81:0:0",
        _ => "0:9.81:0",
    }
}

fn android_rotation(orientation: &str) -> &'static str {
    match orientation {
        "landscape_left" => "1",
        "portrait_upside_down" => "2",
        "landscape_right" => "3",
        _ => "0",
    }
}

/// A landscape-native tablet sits a quarter turn further along that sequence:
/// its portrait is rotation 3 and its landscape is rotation 0.
fn android_landscape_native(orientation: &str) -> &'static str {
    match orientation {
        "landscape_left" => "portrait",
        "portrait_upside_down" => "landscape_left",
        "landscape_right" => "portrait_upside_down",
        _ => "landscape_right",
    }
}

/// `wm size` reports the natural-orientation size; an `Override size:` line is
/// what the window manager uses and is printed after `Physical size:`.
fn is_landscape_native(wm_size: Option<&str>) -> bool {
    let Some(text) = wm_size else { return false };
    let mut last: Option<(u64, u64)> = None;
    let mut rest = text;
    while let Some(at) = rest.find("size: ") {
        let after = &rest[at + "size: ".len()..];
        let width: String = after.chars().take_while(char::is_ascii_digit).collect();
        let tail = &after[width.len()..];
        if !width.is_empty()
            && let Some(tail) = tail.strip_prefix('x')
        {
            let height: String = tail.chars().take_while(char::is_ascii_digit).collect();
            if !height.is_empty()
                && let (Ok(width), Ok(height)) = (width.parse::<u64>(), height.parse::<u64>())
            {
                last = Some((width, height));
            }
        }
        rest = after;
    }
    last.is_some_and(|(width, height)| width > height)
}

/// `supportsAction`.
fn supports(platform: &str, action: &Action) -> bool {
    let actions = if platform == "ios" {
        IOS_ACTIONS
    } else {
        ANDROID_ACTIONS
    };
    if !actions.contains(&action.kind()) {
        return false;
    }
    match action {
        Action::SetToggle { setting, .. } => {
            let toggles = if platform == "ios" {
                IOS_TOGGLES
            } else {
                ANDROID_TOGGLES
            };
            toggles.contains(&setting.as_str())
        }
        _ => true,
    }
}

/// `ok(operation)`: non-zero is a failed command, with its exit code.
fn ok(operation: &str, result: Output) -> Result<String, Value> {
    if result.code == 0 {
        Ok(result.stdout)
    } else {
        Err(errors::operation_failed(
            operation,
            OperationReason::CommandFailed,
            Some(result.code),
            json!({
                "code": result.code,
                "stdout": result.stdout,
                "stderr": result.stderr,
            }),
        ))
    }
}

/// `adb shell` joins arguments without escaping before the device's shell
/// parses them.
fn android_shell_word(value: &str) -> String {
    let bare = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || "@%+=:,./-".contains(c));
    if bare {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

impl Target {
    /// `simctl`: the subcommand, then the udid, then the rest.
    async fn simctl(&self, udid: &str, args: &[&str], operation: &str) -> Result<String, Value> {
        let mut argv: Vec<&str> = vec!["simctl"];
        argv.extend(args.iter().take(1));
        argv.push(udid);
        argv.extend(args.iter().skip(1));
        ok(operation, self.runner.run("xcrun", &argv).await)
    }

    /// `axSettings`: the serve-sim accessibility helper, spawned in the
    /// simulator.
    async fn ax_settings(&self, udid: &str, args: &[&str]) -> Result<String, Value> {
        let Some(helper) = &self.serve_sim_ax_settings else {
            return Err(errors::action_unavailable("accessibility", "ios", true));
        };
        let helper = helper.to_string_lossy().into_owned();
        let mut argv: Vec<&str> = vec!["simctl", "spawn", udid, &helper];
        argv.extend(args.iter().copied());
        ok("accessibility", self.runner.run("xcrun", &argv).await)
    }

    /// `serveSimPermissions`: simctl lacks notification permissions, so
    /// serve-sim edits the BulletinBoard plist.
    async fn serve_sim_permissions(
        &self,
        udid: &str,
        decision: &str,
        permission: &str,
        app_id: &str,
    ) -> Result<String, Value> {
        let Some(cli) = &self.serve_sim_cli else {
            return Err(errors::action_unavailable("permission", "ios", true));
        };
        let cli = cli.to_string_lossy().into_owned();
        let node = self.node_path.to_string_lossy().into_owned();
        ok(
            "permission",
            self.runner
                .run(
                    &node,
                    &[
                        &cli,
                        "permissions",
                        decision,
                        permission,
                        app_id,
                        "-d",
                        udid,
                    ],
                )
                .await,
        )
    }

    /// `adb -s <serial> ...`.
    async fn adb(&self, serial: &str, args: &[&str], operation: &str) -> Result<String, Value> {
        let mut argv: Vec<&str> = vec!["-s", serial];
        argv.extend(args.iter().copied());
        ok(operation, self.runner.run("adb", &argv).await)
    }

    async fn shell(&self, serial: &str, args: &[&str], operation: &str) -> Result<String, Value> {
        let quoted: Vec<String> = args.iter().map(|arg| android_shell_word(arg)).collect();
        let mut argv: Vec<&str> = vec!["shell"];
        argv.extend(quoted.iter().map(String::as_str));
        self.adb(serial, &argv, operation).await
    }

    /// `runDeviceAction`.
    pub async fn run_action(
        &self,
        platform: &str,
        device_id: &str,
        action: &Action,
    ) -> Result<(), Value> {
        if !supports(platform, action) {
            return Err(errors::action_unavailable(action.kind(), platform, false));
        }
        // Boxed: each platform's action table is a long chain of awaits, and
        // both futures would otherwise sit on this one frame.
        if platform == "ios" {
            Box::pin(self.run_ios(device_id, action)).await
        } else {
            Box::pin(self.run_android(device_id, action)).await
        }
    }

    async fn run_ios(&self, udid: &str, action: &Action) -> Result<(), Value> {
        match action {
            Action::SetAppearance { value } => {
                self.simctl(udid, &["ui", "appearance", value], "appearance")
                    .await?;
            }
            Action::SetTextSize { value } => {
                self.simctl(
                    udid,
                    &["ui", "content_size", ios_text_size(value)],
                    "text size",
                )
                .await?;
            }
            Action::SetToggle { setting, value } => {
                if setting == "increaseContrast" {
                    let state = if *value { "enabled" } else { "disabled" };
                    self.simctl(
                        udid,
                        &["ui", "increase_contrast", state],
                        "increase contrast",
                    )
                    .await?;
                } else {
                    let option = ios_toggle_option(setting)
                        .ok_or_else(|| errors::action_unavailable("setToggle", "ios", false))?;
                    let state = if *value { "on" } else { "off" };
                    self.ax_settings(udid, &["set", option, state]).await?;
                }
            }
            Action::SetLiquidGlass { value } => {
                self.ax_settings(udid, &["set", "liquid-glass", value])
                    .await?;
            }
            Action::SetColorFilter { value } => {
                self.ax_settings(udid, &["set", "color-filter", value])
                    .await?;
            }
            Action::SetLocation {
                latitude,
                longitude,
            } => {
                let at = format!("{},{}", number(*latitude), number(*longitude));
                self.simctl(udid, &["location", "set", &at], "location")
                    .await?;
            }
            Action::ClearLocation => {
                self.simctl(udid, &["location", "clear"], "location")
                    .await?;
            }
            Action::SetPermission {
                app_id,
                permission,
                decision,
            } => {
                if permission == "notifications" {
                    self.serve_sim_permissions(udid, decision, permission, app_id)
                        .await?;
                } else {
                    let service = if permission == "location" {
                        Some("location")
                    } else {
                        ios_tcc_service(permission)
                    };
                    let Some(service) = service else {
                        return Err(errors::action_unavailable("permission", "ios", false));
                    };
                    self.simctl(udid, &["privacy", decision, service, app_id], "permission")
                        .await?;
                }
            }
            Action::OpenUrl { url } => {
                self.simctl(udid, &["openurl", url], "open url").await?;
            }
            Action::LaunchApp { app_id } => {
                self.simctl(udid, &["launch", app_id], "launch").await?;
            }
            Action::TerminateApp { app_id } => {
                self.simctl(udid, &["terminate", app_id], "terminate")
                    .await?;
            }
            Action::SendPush { app_id, payload } => {
                let payload = match payload {
                    Value::String(alert) => json!({"aps": {"alert": alert}}),
                    other => other.clone(),
                };
                let Value::Object(_) = &payload else {
                    return Err(errors::operation_failed(
                        "push",
                        OperationReason::InvalidPayload,
                        None,
                        payload,
                    ));
                };
                let encoded = payload.to_string();
                let result = self
                    .runner
                    .run_with(
                        "xcrun",
                        &["simctl", "push", udid, app_id, "-"],
                        &Options::stdin(&encoded),
                    )
                    .await;
                ok("push", result)?;
            }
            Action::Shake | Action::SetOrientation { .. } => {
                return Err(errors::action_unavailable(action.kind(), "ios", false));
            }
        }
        Ok(())
    }

    async fn run_android(&self, serial: &str, action: &Action) -> Result<(), Value> {
        match action {
            Action::SetAppearance { value } => {
                let night = if value == "dark" { "yes" } else { "no" };
                self.shell(serial, &["cmd", "uimode", "night", night], "appearance")
                    .await?;
            }
            Action::SetTextSize { value } => {
                self.shell(
                    serial,
                    &[
                        "settings",
                        "put",
                        "system",
                        "font_scale",
                        android_text_size(value),
                    ],
                    "text size",
                )
                .await?;
            }
            Action::SetToggle { setting, value } => match setting.as_str() {
                "networkEnabled" => {
                    let state = if *value { "enable" } else { "disable" };
                    self.shell(serial, &["svc", "wifi", state], "network")
                        .await?;
                    self.shell(serial, &["svc", "data", state], "network")
                        .await?;
                }
                "reduceMotion" => {
                    let scale = if *value { "0" } else { "1" };
                    for key in [
                        "animator_duration_scale",
                        "transition_animation_scale",
                        "window_animation_scale",
                    ] {
                        self.shell(
                            serial,
                            &["settings", "put", "global", key, scale],
                            "reduce motion",
                        )
                        .await?;
                    }
                }
                _ => {
                    return Err(errors::action_unavailable("setToggle", "android", false));
                }
            },
            Action::SetOrientation { value } => {
                let wm_size = self
                    .shell(serial, &["wm", "size"], "orientation")
                    .await
                    .ok();
                let rotation = if is_landscape_native(wm_size.as_deref()) {
                    android_landscape_native(value)
                } else {
                    value.as_str()
                };
                // `user-rotation lock` only rotates window content on recent
                // images; the display the encoder captures stays put. Tilting
                // the emulator's accelerometer rotates it for real, so that is
                // used whenever the target is an emulator.
                if serial.starts_with("emulator-") {
                    self.shell(
                        serial,
                        &["settings", "put", "system", "accelerometer_rotation", "1"],
                        "orientation",
                    )
                    .await?;
                    self.shell(
                        serial,
                        &["cmd", "window", "user-rotation", "free"],
                        "orientation",
                    )
                    .await?;
                    self.adb(
                        serial,
                        &[
                            "emu",
                            "sensor",
                            "set",
                            "acceleration",
                            android_gravity(rotation),
                        ],
                        "orientation",
                    )
                    .await?;
                } else {
                    self.shell(
                        serial,
                        &[
                            "cmd",
                            "window",
                            "user-rotation",
                            "lock",
                            android_rotation(rotation),
                        ],
                        "orientation",
                    )
                    .await?;
                }
            }
            Action::SetLocation {
                latitude,
                longitude,
            } => {
                self.adb(
                    serial,
                    &["emu", "geo", "fix", &number(*longitude), &number(*latitude)],
                    "location",
                )
                .await?;
            }
            // The emulator cannot clear location; keep the fix and refresh the
            // reading.
            Action::ClearLocation => {}
            Action::SetPermission {
                app_id,
                permission,
                decision,
            } => {
                let Some(permissions) = android_permissions(permission) else {
                    return Err(errors::action_unavailable("permission", "android", false));
                };
                let verb = if decision == "grant" {
                    "grant"
                } else {
                    "revoke"
                };
                // `pm` rejects a permission the app or system image does not
                // declare, and Photos lists both the Android 13 and the older
                // storage permission, so fail only when none of them applied.
                let mut failure: Option<Value> = None;
                let mut any_success = false;
                for permission in permissions {
                    let result = self
                        .shell(serial, &["pm", verb, app_id, permission], "permission")
                        .await;
                    match result {
                        Ok(_) => any_success = true,
                        Err(error) => failure = failure.or(Some(error)),
                    }
                }
                if let Some(failure) = failure
                    && !any_success
                {
                    return Err(failure);
                }
            }
            Action::OpenUrl { url } => {
                self.shell(
                    serial,
                    &["am", "start", "-a", "android.intent.action.VIEW", "-d", url],
                    "open url",
                )
                .await?;
            }
            Action::LaunchApp { app_id } => {
                self.shell(
                    serial,
                    &[
                        "monkey",
                        "-p",
                        app_id,
                        "-c",
                        "android.intent.category.LAUNCHER",
                        "1",
                    ],
                    "launch",
                )
                .await?;
            }
            Action::TerminateApp { app_id } => {
                self.shell(serial, &["am", "force-stop", app_id], "terminate")
                    .await?;
            }
            Action::SetLiquidGlass { .. }
            | Action::SetColorFilter { .. }
            | Action::Shake
            | Action::SendPush { .. } => {
                return Err(errors::action_unavailable(action.kind(), "android", false));
            }
        }
        Ok(())
    }

    /// `readDeviceDetail`: the settings and foreground app a device reports.
    /// Every read is quiet: a command that fails leaves its field absent.
    pub async fn read_detail(&self, platform: &str, device_id: &str) -> (Value, Value) {
        if platform == "ios" {
            Box::pin(self.read_ios(device_id)).await
        } else {
            Box::pin(self.read_android(device_id)).await
        }
    }

    async fn read_ios(&self, udid: &str) -> (Value, Value) {
        let mut settings = Map::new();
        let ui_value = async |option: &str| -> Option<String> {
            self.simctl(udid, &["ui", option], option)
                .await
                .ok()
                .map(|out| out.trim().to_lowercase())
        };
        let appearance = ui_value("appearance").await;
        let content_size = ui_value("content_size").await;
        let contrast = ui_value("increase_contrast").await;
        let ax_status: Option<BTreeMap<String, String>> = self
            .ax_settings(udid, &["status"])
            .await
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());
        if let Some(appearance) = appearance.as_deref()
            && (appearance == "light" || appearance == "dark")
        {
            settings.insert("appearance".to_owned(), json!(appearance));
        }
        if let Some(category) = content_size.as_deref().filter(|value| !value.is_empty()) {
            settings.insert("textSize".to_owned(), json!(text_size_from_ios(category)));
        }
        if let Some(contrast) = contrast.as_deref().filter(|value| !value.is_empty()) {
            settings.insert("increaseContrast".to_owned(), json!(contrast == "enabled"));
        }
        if let Some(status) = ax_status {
            let on_off = |key: &str| -> Option<bool> {
                match status.get(key).map(String::as_str) {
                    Some("on") => Some(true),
                    Some("off") => Some(false),
                    _ => None,
                }
            };
            for (key, field) in [
                ("reduce-motion", "reduceMotion"),
                ("reduce-transparency", "reduceTransparency"),
                ("show-borders", "showBorders"),
                ("voiceover", "voiceOver"),
            ] {
                if let Some(value) = on_off(key) {
                    settings.insert(field.to_owned(), json!(value));
                }
            }
            if let Some(glass) = status.get("liquid-glass").map(String::as_str)
                && (glass == "clear" || glass == "tinted")
            {
                settings.insert("liquidGlass".to_owned(), json!(glass));
            }
            if let Some(filter) = status.get("color-filter").map(String::as_str)
                && is_color_filter(filter)
            {
                settings.insert("colorFilter".to_owned(), json!(filter));
            }
        }
        (Value::Object(settings), Value::Null)
    }

    async fn read_android(&self, serial: &str) -> (Value, Value) {
        let read = async |args: &[&str]| -> Option<String> {
            let quoted: Vec<String> = args.iter().map(|arg| android_shell_word(arg)).collect();
            let mut argv: Vec<&str> = vec!["shell"];
            argv.extend(quoted.iter().map(String::as_str));
            self.adb(serial, &argv, args.first().copied().unwrap_or("shell"))
                .await
                .ok()
                .map(|out| out.trim().to_owned())
        };
        let night = read(&["cmd", "uimode", "night"]).await;
        let font_scale = read(&["settings", "get", "system", "font_scale"]).await;
        let animator = read(&["settings", "get", "global", "animator_duration_scale"]).await;
        let wifi = read(&["settings", "get", "global", "wifi_on"]).await;
        // API 36 dropped focus from `dumpsys window windows`; use the
        // unfiltered dump.
        let focus = read(&["dumpsys", "window"]).await;
        let mut settings = Map::new();
        match night.as_deref() {
            Some(night) if night.contains("yes") => {
                settings.insert("appearance".to_owned(), json!("dark"));
            }
            Some(night) if night.contains("no") => {
                settings.insert("appearance".to_owned(), json!("light"));
            }
            _ => {}
        }
        if let Some(scale) = font_scale
            .as_deref()
            .filter(|value| !value.is_empty() && *value != "null")
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|scale| scale.is_finite())
        {
            settings.insert("textSize".to_owned(), json!(text_size_from_android(scale)));
        }
        if let Some(animator) = animator.as_deref().filter(|value| *value != "null") {
            let zero = animator.parse::<f64>().is_ok_and(|value| value == 0.0);
            settings.insert("reduceMotion".to_owned(), json!(zero));
        }
        if let Some(wifi) = wifi.as_deref()
            && (wifi == "1" || wifi == "0")
        {
            settings.insert("networkEnabled".to_owned(), json!(wifi == "1"));
        }
        let foreground = focus
            .as_deref()
            .and_then(focused_package)
            .map(|id| json!({"id": id}))
            .unwrap_or(Value::Null);
        (Value::Object(settings), foreground)
    }
}

/// `isColorFilter`.
fn is_color_filter(value: &str) -> bool {
    matches!(
        value,
        "none" | "grayscale" | "red-green" | "green-red" | "blue-yellow"
    )
}

/// `/m(?:CurrentFocus|FocusedApp)=\w+\{[^ ]+ u\d+ ([^/ ]+)\//`
fn focused_package(dump: &str) -> Option<String> {
    for key in ["mCurrentFocus=", "mFocusedApp="] {
        let mut rest = dump;
        while let Some(at) = rest.find(key) {
            let after = &rest[at + key.len()..];
            rest = after;
            // `\w+\{`
            let word: String = after
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if word.is_empty() {
                continue;
            }
            let Some(body) = after[word.len()..].strip_prefix('{') else {
                continue;
            };
            // `[^ ]+ u\d+ `
            let Some((first, body)) = body.split_once(' ') else {
                continue;
            };
            if first.is_empty() {
                continue;
            }
            let Some((user, body)) = body.split_once(' ') else {
                continue;
            };
            let digits = user.strip_prefix('u').unwrap_or_default();
            if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            // `([^/ ]+)\/`
            let package: String = body
                .chars()
                .take_while(|c| *c != '/' && *c != ' ')
                .collect();
            if !package.is_empty() && body[package.len()..].starts_with('/') {
                return Some(package);
            }
        }
    }
    None
}

/// `String(value)` of a JavaScript number, so `12.0` reads as `12`.
fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e21 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            runner: Runner::local(),
            node_path: PathBuf::from("node"),
            serve_sim_ax_settings: None,
            serve_sim_cli: None,
        }
    }

    #[test]
    fn each_platform_takes_only_its_own_actions() {
        let shake = Action::Shake;
        assert!(!supports("ios", &shake));
        assert!(!supports("android", &shake));
        let push = Action::SendPush {
            app_id: "app".to_owned(),
            payload: json!("hi"),
        };
        assert!(supports("ios", &push));
        assert!(!supports("android", &push));
        let orientation = Action::SetOrientation {
            value: "portrait".to_owned(),
        };
        assert!(!supports("ios", &orientation));
        assert!(supports("android", &orientation));
    }

    #[test]
    fn a_toggle_is_checked_against_its_platforms_set() {
        let contrast = Action::SetToggle {
            setting: "increaseContrast".to_owned(),
            value: true,
        };
        assert!(supports("ios", &contrast));
        assert!(!supports("android", &contrast));
        let network = Action::SetToggle {
            setting: "networkEnabled".to_owned(),
            value: true,
        };
        assert!(!supports("ios", &network));
        assert!(supports("android", &network));
    }

    #[test]
    fn text_sizes_map_both_ways() {
        assert_eq!(ios_text_size("default"), "large");
        assert_eq!(text_size_from_ios("large"), "default");
        assert_eq!(
            text_size_from_ios("accessibility-extra-large"),
            "extra-large"
        );
        assert_eq!(text_size_from_ios("extra-small"), "small");
        assert_eq!(text_size_from_ios("unknown"), "default");
        assert_eq!(android_text_size("extra-large"), "1.3");
        assert_eq!(text_size_from_android(0.85), "small");
        assert_eq!(text_size_from_android(1.0), "default");
        assert_eq!(text_size_from_android(1.15), "large");
        assert_eq!(text_size_from_android(1.3), "extra-large");
    }

    #[test]
    fn a_landscape_native_display_is_read_from_the_last_size_line() {
        let portrait = "Physical size: 1080x2340";
        assert!(!is_landscape_native(Some(portrait)));
        let overridden = "Physical size: 1080x2340\nOverride size: 2340x1080";
        assert!(is_landscape_native(Some(overridden)));
        assert!(!is_landscape_native(None));
        assert!(!is_landscape_native(Some("no sizes here")));
    }

    #[test]
    fn a_landscape_native_rotation_shifts_a_quarter_turn() {
        assert_eq!(android_landscape_native("portrait"), "landscape_right");
        assert_eq!(android_rotation("landscape_right"), "3");
        assert_eq!(android_gravity("portrait_upside_down"), "0:-9.81:0");
    }

    #[test]
    fn shell_words_are_quoted_only_when_they_need_it() {
        assert_eq!(android_shell_word("com.example.app"), "com.example.app");
        assert_eq!(android_shell_word("a b"), "'a b'");
        assert_eq!(android_shell_word("it's"), "'it'\\''s'");
        assert_eq!(android_shell_word(""), "''");
    }

    #[test]
    fn the_foreground_package_is_read_from_the_dump() {
        let dump = "  mCurrentFocus=Window{abc u0 com.example.app/com.example.MainActivity}";
        assert_eq!(focused_package(dump).as_deref(), Some("com.example.app"));
        let app = "mFocusedApp=ActivityRecord{def u0 com.other/.Main t12}";
        assert_eq!(focused_package(app).as_deref(), Some("com.other"));
        assert_eq!(focused_package("mCurrentFocus=null"), None);
        assert_eq!(focused_package("nothing"), None);
    }

    #[test]
    fn a_number_prints_as_javascript_would() {
        assert_eq!(number(12.0), "12");
        assert_eq!(number(-37.42), "-37.42");
        assert_eq!(number(0.0), "0");
    }

    #[tokio::test]
    async fn the_accessibility_helper_is_reported_missing() {
        let error = target()
            .ax_settings("udid", &["status"])
            .await
            .expect_err("no helper");
        assert_eq!(error["_tag"], json!("DeviceActionUnavailableError"));
        assert_eq!(error["reason"], json!("helper_missing"));
        assert_eq!(error["operation"], json!("accessibility"));
    }

    #[tokio::test]
    async fn an_unsupported_action_fails_before_any_command_runs() {
        let error = target()
            .run_action("android", "emulator-5554", &Action::Shake)
            .await
            .expect_err("unsupported");
        assert_eq!(error["reason"], json!("unsupported"));
        assert_eq!(error["platform"], json!("android"));
    }

    #[tokio::test]
    async fn clearing_location_on_android_runs_nothing() {
        // The emulator cannot clear location, so this succeeds with no adb.
        target()
            .run_action("android", "emulator-5554", &Action::ClearLocation)
            .await
            .expect("a no-op");
    }
}
