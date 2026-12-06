//! The device family's tagged errors, with the `message` the original's
//! getters build. A client reads `message`, so the text is part of the wire.

use serde_json::{Value, json};

/// `DeviceHostUnavailableError` of packages/contracts/src/device.ts.
pub fn host_unavailable(host_id: &str, host_label: Option<&str>, reason: &str) -> Value {
    let named = host_label.map_or_else(
        || format!("Device host {host_id}"),
        std::string::ToString::to_string,
    );
    let mut error = json!({
        "_tag": "DeviceHostUnavailableError",
        "hostId": host_id,
        "reason": reason,
        "message": format!("{named} is unavailable: {reason}"),
    });
    if let Some(label) = host_label {
        error["hostLabel"] = json!(label);
    }
    error
}

/// `DevicePlatformUnavailableError`.
pub fn platform_unavailable(host_id: &str, platform: &str, reason: &str) -> Value {
    json!({
        "_tag": "DevicePlatformUnavailableError",
        "hostId": host_id,
        "platform": platform,
        "reason": reason,
        "message": format!("{platform} devices are unavailable on host {host_id}: {reason}"),
    })
}

/// `DeviceNotFoundError`.
pub fn not_found(host_id: &str, device_id: &str) -> Value {
    json!({
        "_tag": "DeviceNotFoundError",
        "hostId": host_id,
        "deviceId": device_id,
        "message": format!("Device {device_id} was not found on host {host_id}."),
    })
}

/// Why a device would not boot, as `DeviceBootError.reason` names it.
#[derive(Clone, Copy)]
pub enum BootReason {
    DiskSpace,
    Timeout,
    LaunchFailed,
}

impl BootReason {
    fn tag(self) -> &'static str {
        match self {
            Self::DiskSpace => "disk_space",
            Self::Timeout => "timeout",
            Self::LaunchFailed => "launch_failed",
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::DiskSpace => "There is not enough free disk space on its device host.",
            Self::Timeout => "The device did not become ready in time.",
            Self::LaunchFailed => "The simulator or emulator could not start.",
        }
    }

    /// The original classifies the hub's diagnostics by these patterns, in
    /// this order.
    pub fn classify(diagnostics: &str) -> Self {
        let lower = diagnostics.to_lowercase();
        let disk = (lower.contains("insufficient")
            && (lower.contains("disk") || lower.contains("space")))
            || (lower.contains("not enough")
                && (lower.contains("disk") || lower.contains("space")))
            || lower.contains("no space left");
        if disk {
            return Self::DiskSpace;
        }
        if lower.contains("timed out") || lower.contains("timeout") || lower.contains("timed-out") {
            return Self::Timeout;
        }
        Self::LaunchFailed
    }
}

/// The hub's diagnostics are bounded the way `boundDiagnostics` bounds them.
pub fn bound_diagnostics(text: &str) -> String {
    if text.chars().count() > 2_000 {
        let head: String = text.chars().take(1_999).collect();
        format!("{head}\u{2026}")
    } else {
        text.to_owned()
    }
}

/// `DeviceBootError`.
pub fn boot_failed(
    host_id: &str,
    device_id: &str,
    reason: BootReason,
    diagnostics: Option<&str>,
    cause: Value,
) -> Value {
    let summary = format!(
        "Device {device_id} failed to boot: {}",
        reason.explanation()
    );
    let message = match diagnostics {
        Some(detail) => format!("{summary}\n\n{detail}"),
        None => format!(
            "{summary} The device host sent no details. Try again or open another device; if it keeps failing, check the device on that host."
        ),
    };
    let mut error = json!({
        "_tag": "DeviceBootError",
        "hostId": host_id,
        "deviceId": device_id,
        "reason": reason.tag(),
        "cause": cause,
        "message": message,
    });
    if let Some(detail) = diagnostics {
        error["diagnostics"] = json!(detail);
    }
    error
}

/// Why a device operation failed, as `DeviceOperationError.reason` names it.
#[derive(Clone, Copy)]
pub enum OperationReason {
    CommandFailed,
    RequestFailed,
    InvalidPayload,
    SettingsFailed,
    HubRejected,
    PackageManagerMissing,
}

impl OperationReason {
    fn tag(self) -> &'static str {
        match self {
            Self::CommandFailed => "command_failed",
            Self::RequestFailed => "request_failed",
            Self::InvalidPayload => "invalid_payload",
            Self::SettingsFailed => "settings_failed",
            Self::HubRejected => "hub_rejected",
            Self::PackageManagerMissing => "package_manager_missing",
        }
    }

    fn explanation(self, exit_code: Option<i64>) -> String {
        match self {
            Self::CommandFailed => match exit_code {
                Some(code) => format!("The device command failed (exit code {code})."),
                None => "The device command failed.".to_owned(),
            },
            Self::RequestFailed => {
                "Could not communicate with device support. Try refreshing devices.".to_owned()
            }
            Self::InvalidPayload => "The device request could not be encoded.".to_owned(),
            Self::SettingsFailed => "Could not read or save device settings.".to_owned(),
            Self::HubRejected => "The device hub could not complete the request.".to_owned(),
            Self::PackageManagerMissing => {
                "Device support needs npm, which is not on the T3 server's PATH. Install npm (it comes with Node.js from nodejs.org), restart T3 Code, then retry."
                    .to_owned()
            }
        }
    }
}

/// `DeviceOperationError`.
pub fn operation_failed(
    operation: &str,
    reason: OperationReason,
    exit_code: Option<i64>,
    cause: Value,
) -> Value {
    let mut error = json!({
        "_tag": "DeviceOperationError",
        "operation": operation,
        "reason": reason.tag(),
        "cause": cause,
        "message": format!("Device {operation} failed: {}", reason.explanation(exit_code)),
    });
    if let Some(code) = exit_code {
        error["exitCode"] = json!(code);
    }
    error
}

/// `DeviceActionUnavailableError`.
pub fn action_unavailable(operation: &str, platform: &str, helper_missing: bool) -> Value {
    let message = if helper_missing {
        format!(
            "Device {operation} requires a helper missing from this install. Set up device support again."
        )
    } else {
        format!("Device {operation} is not supported on {platform}.")
    };
    json!({
        "_tag": "DeviceActionUnavailableError",
        "operation": operation,
        "platform": platform,
        "reason": if helper_missing { "helper_missing" } else { "unsupported" },
        "message": message,
    })
}

/// `DeviceEasAccountError`, whose `message` is its reason.
pub fn eas_account_failed(reason: &str) -> Value {
    json!({
        "_tag": "DeviceEasAccountError",
        "reason": reason,
        "message": reason,
    })
}

/// `DeviceSimlockIdentityError`, whose `message` is its reason.
pub fn simlock_identity_failed(reason: &str) -> Value {
    json!({
        "_tag": "DeviceSimlockIdentityError",
        "reason": reason,
        "message": reason,
    })
}

/// `SettingsSecretUnresolvedError`'s message, which both credential checks
/// pass through as their reason.
pub fn secret_unresolved_message(provider: &str) -> String {
    format!(
        "Could not read the credential from the secret provider \"{provider}\". Unlock or fix it in Settings, then try again."
    )
}

/// `detail` of the original's readiness and listing catches: a host that says
/// why it is unavailable gives that reason, and any other failure gives its
/// `message`, which every one of these errors builds from its own fields.
pub fn host_status_detail(error: &Value) -> String {
    let field = |name: &str| error.get(name).and_then(Value::as_str);
    if error.get("_tag").and_then(Value::as_str) == Some("DeviceHostUnavailableError")
        && let Some(reason) = field("reason")
    {
        return reason.to_owned();
    }
    field("message")
        .unwrap_or("The device host could not be started.")
        .to_owned()
}

/// `DeviceHostError` of DeviceHost.ts.
pub fn host_failed(host_id: &str, step: &str, cause: Value) -> Value {
    json!({
        "_tag": "DeviceHostError",
        "hostId": host_id,
        "step": step,
        "cause": cause,
        "message": format!("Device host {host_id} failed while {step}."),
    })
}

/// `DeviceHostTimeoutError` of DeviceHost.ts.
pub fn host_timed_out(host_id: &str, timeout_ms: u64) -> Value {
    json!({
        "_tag": "DeviceHostTimeoutError",
        "hostId": host_id,
        "timeoutMs": timeout_ms,
        "message": format!(
            "Device host {host_id} did not start agent tools within {timeout_ms} ms."
        ),
    })
}

/// Why agent tools would not start, as `AgentDeviceStartError.reason`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AgentStartReason {
    DaemonLockNotDirectory,
    DaemonRegistrationUnproven,
    DaemonRetirementUnconfirmed,
    CommandFailed,
}

impl AgentStartReason {
    fn tag(self) -> &'static str {
        match self {
            Self::DaemonLockNotDirectory => "daemon_lock_not_directory",
            Self::DaemonRegistrationUnproven => "daemon_registration_unproven",
            Self::DaemonRetirementUnconfirmed => "daemon_retirement_unconfirmed",
            Self::CommandFailed => "command_failed",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::DaemonLockNotDirectory => {
                "Daemon registration ownership could not be verified: daemon.lock is not a directory."
            }
            Self::DaemonRegistrationUnproven => {
                "Daemon registration ownership could not be verified."
            }
            Self::DaemonRetirementUnconfirmed => "Daemon replacement could not be confirmed.",
            Self::CommandFailed => "The AgentDevice startup command failed.",
        }
    }
}

/// The `--json` failure agent-device prints, read as the original reads it.
pub fn agent_start_reason(stdout: &str) -> AgentStartReason {
    let details = serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|value| value.get("error")?.get("details").cloned());
    let Some(details) = details else {
        return AgentStartReason::CommandFailed;
    };
    match details.get("reason").and_then(Value::as_str) {
        Some("daemon_registration_unproven") => {
            let inspection = details
                .get("inspection")
                .and_then(|inspection| inspection.get("reason"))
                .and_then(Value::as_str);
            if inspection == Some("non-directory") {
                AgentStartReason::DaemonLockNotDirectory
            } else {
                AgentStartReason::DaemonRegistrationUnproven
            }
        }
        Some("daemon_retirement_unconfirmed") => AgentStartReason::DaemonRetirementUnconfirmed,
        _ => AgentStartReason::CommandFailed,
    }
}

/// `AgentDeviceStartError` of DeviceHost.ts.
pub fn agent_start_failed(
    host_id: &str,
    state_dir: &str,
    exit_code: Option<i32>,
    reason: AgentStartReason,
    cause: Value,
) -> Value {
    let exit = match exit_code {
        None => String::new(),
        Some(code) => format!(" (exit code {code})"),
    };
    let recovery = if reason == AgentStartReason::CommandFailed {
        format!("Inspect daemon diagnostics in {state_dir}.")
    } else {
        format!(
            "Inspect daemon.lock and daemon diagnostics in {state_dir}. Stop older clients and daemons with their original CLI before manually repairing retained state."
        )
    };
    json!({
        "_tag": "AgentDeviceStartError",
        "hostId": host_id,
        "stateDir": state_dir,
        "exitCode": exit_code,
        "reason": reason.tag(),
        "cause": cause,
        "message": format!(
            "Agent tools failed to start{exit}. {} {recovery}",
            reason.detail()
        ),
    })
}

/// `NodeRuntimeUnavailableError` of packages/shared/src/nodeRuntime.ts.
pub fn node_runtime_unavailable(feature: &str) -> Value {
    json!({
        "_tag": "NodeRuntimeUnavailableError",
        "feature": feature,
        "message": format!(
            "{feature} requires Node.js. Install Node.js and make sure node is on PATH, then retry."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_unavailable_names_the_label_when_there_is_one() {
        let labelled = host_unavailable("ssh-1", Some("Studio Mac"), "Unknown host.");
        assert_eq!(
            labelled["message"],
            json!("Studio Mac is unavailable: Unknown host.")
        );
        assert_eq!(labelled["hostLabel"], json!("Studio Mac"));
        let bare = host_unavailable("ssh-1", None, "Unknown host.");
        assert_eq!(
            bare["message"],
            json!("Device host ssh-1 is unavailable: Unknown host.")
        );
        assert!(bare.get("hostLabel").is_none());
    }

    #[test]
    fn boot_failures_are_classified_like_the_original() {
        assert!(matches!(
            BootReason::classify("No space left on device"),
            BootReason::DiskSpace
        ));
        assert!(matches!(
            BootReason::classify("the boot timed out"),
            BootReason::Timeout
        ));
        assert!(matches!(
            BootReason::classify("something else"),
            BootReason::LaunchFailed
        ));
    }

    #[test]
    fn a_boot_without_diagnostics_asks_the_user_to_retry() {
        let error = boot_failed("local", "udid", BootReason::Timeout, None, Value::Null);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("The device host sent no details.")
        );
        assert!(error.get("diagnostics").is_none());
    }

    #[test]
    fn an_operation_names_its_exit_code() {
        let error = operation_failed(
            "appearance",
            OperationReason::CommandFailed,
            Some(70),
            Value::Null,
        );
        assert_eq!(
            error["message"],
            json!("Device appearance failed: The device command failed (exit code 70).")
        );
        assert_eq!(error["exitCode"], json!(70));
    }
    #[test]
    fn an_agent_start_failure_reads_its_reason_from_the_json() {
        let unproven = r#"{"error":{"details":{"reason":"daemon_registration_unproven"}}}"#;
        assert_eq!(
            agent_start_reason(unproven),
            AgentStartReason::DaemonRegistrationUnproven
        );
        let lock = r#"{"error":{"details":{"reason":"daemon_registration_unproven","inspection":{"reason":"non-directory"}}}}"#;
        assert_eq!(
            agent_start_reason(lock),
            AgentStartReason::DaemonLockNotDirectory
        );
        assert_eq!(
            agent_start_reason("not json"),
            AgentStartReason::CommandFailed
        );
    }

    #[test]
    fn an_agent_start_error_points_at_the_state_directory() {
        let error = agent_start_failed(
            "local",
            "/state/agent-device",
            Some(1),
            AgentStartReason::CommandFailed,
            Value::Null,
        );
        assert_eq!(
            error["message"],
            json!(
                "Agent tools failed to start (exit code 1). The AgentDevice startup command failed. Inspect daemon diagnostics in /state/agent-device."
            )
        );
    }

    #[test]
    fn a_host_failure_names_the_step() {
        let error = host_failed("local", "starting the device hub", Value::Null);
        assert_eq!(
            error["message"],
            json!("Device host local failed while starting the device hub.")
        );
    }
}
