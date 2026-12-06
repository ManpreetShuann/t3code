//! The device family's view of server settings: the three flags
//! `DeviceService.readDeviceSettings` reads, the three configured host lists
//! `configuredHosts` reconciles from, and the credential each saved host
//! holds.
//!
//! The settings family keeps its own store private, so this reads and writes
//! `settings.json` itself, with the same leniency (comments and trailing
//! commas) and the same atomic replace, and keeps every other key untouched.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};

use super::decode::SecretValue;
use crate::services::settings::SECRET_REDACTED;

/// `enableDeviceSupport`, `enableAgentDeviceAccess` and
/// `deviceOnboardingCompleted`, which all default to off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flags {
    pub enabled: bool,
    pub agent_access_enabled: bool,
    pub onboarding_completed: bool,
}

/// One saved host, in the kind-tagged shape `configuredHosts` builds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostSetting {
    Ssh {
        id: String,
        label: String,
        target: String,
        identity_file: Option<String>,
        port: Option<i64>,
    },
    Eas {
        id: String,
        label: String,
        /// The Expo project sessions run under when the project's app config
        /// names none.
        app_id: Option<String>,
        access_token: SecretValue,
        max_session_minutes: i64,
        idle_minutes: i64,
        max_concurrent_sessions: i64,
    },
    Simlock {
        id: String,
        label: String,
        gateway_url: String,
        agent_token: SecretValue,
        max_leases: i64,
        max_lease_minutes: i64,
    },
}

impl HostSetting {
    pub fn id(&self) -> &str {
        match self {
            Self::Ssh { id, .. } | Self::Eas { id, .. } | Self::Simlock { id, .. } => id,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Ssh { .. } => "ssh",
            Self::Eas { .. } => "eas",
            Self::Simlock { .. } => "simlock",
        }
    }

    /// `unchanged` of `DeviceService.reconcile`: an SSH host is the same host
    /// while the fields that reach `ssh` are; every other kind compares whole,
    /// because a changed limit or credential must replace the host.
    pub fn same_as(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Ssh {
                    label,
                    target,
                    identity_file,
                    port,
                    ..
                },
                Self::Ssh {
                    label: other_label,
                    target: other_target,
                    identity_file: other_identity,
                    port: other_port,
                    ..
                },
            ) => {
                label == other_label
                    && target == other_target
                    && identity_file == other_identity
                    && port == other_port
            }
            (left, right) => left == right,
        }
    }
}

/// Why the settings file could not be read or written; the family reports it
/// as `DeviceOperationError` with reason `settings_failed`.
#[derive(Debug)]
pub struct Failed(pub &'static str);

pub fn settings_path(state_dir: &Path) -> PathBuf {
    state_dir.join("settings.json")
}

/// One lock per settings file, so two device writes never interleave. The
/// settings family holds its own lock, which this cannot share; a write here
/// keeps every key it did not change, so a race loses at most one flag.
fn write_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    type Registry = Mutex<std::collections::HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<Registry> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(locks.entry(path.to_path_buf()).or_default())
}

fn flag(settings: &Map<String, Value>, key: &str) -> bool {
    settings.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn string_field(host: &Value, key: &str) -> Option<String> {
    host.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn is_secret_reference(value: &Value) -> bool {
    value.get("provider").and_then(Value::as_str).is_some()
        && value.get("reference").and_then(Value::as_str).is_some()
}

/// A credential field as it sits in the settings file: a literal, the marker
/// for one kept in the secret store, or a reference.
fn secret_field(host: &Value, key: &str) -> SecretValue {
    match host.get(key) {
        Some(Value::String(text)) => SecretValue::Literal(text.trim().to_owned()),
        Some(value) if is_secret_reference(value) => SecretValue::Reference {
            provider: value["provider"].as_str().unwrap_or_default().to_owned(),
            reference: value["reference"].as_str().unwrap_or_default().to_owned(),
        },
        _ => SecretValue::Literal(String::new()),
    }
}

/// The secret-store slot a saved credential lives in, as
/// apps/server/src/settingsSecrets.ts names it.
pub fn secret_slot(kind: &str, host_id: &str, field: &str) -> String {
    let prefix = if kind == "simlock" {
        "simlock-device-host"
    } else {
        "device-host"
    };
    format!(
        "{prefix}-{}-{}",
        URL_SAFE_NO_PAD.encode(host_id),
        URL_SAFE_NO_PAD.encode(field)
    )
}

/// The literal a saved credential holds. The settings file keeps the marker
/// for a literal in the secret store, so that store is read for it; a
/// reference stays a reference for the caller to resolve or refuse.
fn resolve_saved(
    state_dir: &Path,
    kind: &str,
    host_id: &str,
    field: &str,
    value: &SecretValue,
) -> SecretValue {
    match value {
        SecretValue::Literal(text) if text == SECRET_REDACTED => {
            let slot = secret_slot(kind, host_id, field);
            let path = state_dir.join("secrets").join(format!("{slot}.bin"));
            SecretValue::Literal(
                std::fs::read_to_string(path)
                    .map(|stored| stored.trim().to_owned())
                    .unwrap_or_default(),
            )
        }
        other => other.clone(),
    }
}

/// The settings file's own object. A missing file is the defaults; a file that
/// cannot be decoded is refused, so it stays on disk for repair.
fn read_settings(state_dir: &Path) -> Result<Map<String, Value>, Failed> {
    let path = settings_path(state_dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(_) => return Err(Failed("read")),
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    match lenient_json(&raw) {
        Some(Value::Object(settings)) => Ok(settings),
        _ => Err(Failed("decode")),
    }
}

/// Comments and trailing commas removed, as the original's `fromLenientJson`
/// does before parsing.
fn lenient_json(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut stripped: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let end = string_end(bytes, i);
            stripped.extend_from_slice(&bytes[i..end]);
            i = end;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                i += 1;
            }
            stripped.push(b' ');
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            match text[i + 2..].find("*/") {
                Some(close) => {
                    i += close + 4;
                    stripped.push(b' ');
                }
                None => {
                    stripped.extend_from_slice(&bytes[i..]);
                    i = bytes.len();
                }
            }
        } else {
            stripped.push(bytes[i]);
            i += 1;
        }
    }
    let mut out: Vec<u8> = Vec::with_capacity(stripped.len());
    let mut i = 0;
    while i < stripped.len() {
        match stripped[i] {
            b'"' => {
                let end = string_end(&stripped, i);
                out.extend_from_slice(&stripped[i..end]);
                i = end;
            }
            b',' => {
                let next = stripped[i + 1..]
                    .iter()
                    .position(|byte| !byte.is_ascii_whitespace());
                let closes = next.is_some_and(|at| matches!(stripped[i + 1 + at], b'}' | b']'));
                if !closes {
                    out.push(b',');
                }
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    serde_json::from_slice(&out).ok()
}

fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

pub fn flags(state_dir: &Path) -> Result<Flags, Failed> {
    let settings = read_settings(state_dir)?;
    Ok(Flags {
        enabled: flag(&settings, "enableDeviceSupport"),
        agent_access_enabled: flag(&settings, "enableAgentDeviceAccess"),
        onboarding_completed: flag(&settings, "deviceOnboardingCompleted"),
    })
}

/// `configuredHosts` of `DeviceService.make`: the SSH hosts first, then the
/// Expo hosts, then the Simlock hosts when they are switched on. An id a
/// later list repeats stays the first list's.
/// `Schema.Int.check(isBetween).pipe(withDecodingDefaultKey)`: the saved value
/// when it is a safe integer in range, and the schema's default otherwise.
fn bounded_int(host: &Value, key: &str, minimum: i64, maximum: i64, default: i64) -> i64 {
    match host.get(key) {
        None | Some(Value::Null) => default,
        Some(value) => value
            .as_f64()
            .filter(|number| number.fract() == 0.0)
            .map(|number| number as i64)
            .filter(|number| *number >= minimum && *number <= maximum)
            .unwrap_or(default),
    }
}

pub fn hosts(state_dir: &Path) -> Result<Vec<HostSetting>, Failed> {
    let settings = read_settings(state_dir)?;
    let list = |key: &str| {
        settings
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut configured: Vec<HostSetting> = Vec::new();
    for host in list("deviceHosts") {
        let (Some(id), Some(label), Some(target)) = (
            string_field(&host, "id"),
            string_field(&host, "label"),
            string_field(&host, "target"),
        ) else {
            continue;
        };
        configured.push(HostSetting::Ssh {
            id,
            label,
            target,
            identity_file: string_field(&host, "identityFile"),
            port: host.get("port").and_then(Value::as_i64),
        });
    }
    let later = list("easDeviceHosts")
        .into_iter()
        .map(|host| (false, host))
        .chain(
            if flag(&settings, "simlockDeviceHostsEnabled") {
                list("simlockDeviceHosts")
            } else {
                Vec::new()
            }
            .into_iter()
            .map(|host| (true, host)),
        );
    for (simlock, host) in later {
        let (Some(id), Some(label)) = (string_field(&host, "id"), string_field(&host, "label"))
        else {
            continue;
        };
        if configured.iter().any(|existing| existing.id() == id) {
            continue;
        }
        if simlock {
            let Some(gateway_url) = string_field(&host, "gatewayUrl") else {
                continue;
            };
            let agent_token = resolve_saved(
                state_dir,
                "simlock",
                &id,
                "agentToken",
                &secret_field(&host, "agentToken"),
            );
            configured.push(HostSetting::Simlock {
                id,
                label,
                gateway_url,
                agent_token,
                max_leases: bounded_int(&host, "maxLeases", 1, 20, 2),
                max_lease_minutes: bounded_int(&host, "maxLeaseMinutes", 5, 240, 60),
            });
        } else {
            let access_token = resolve_saved(
                state_dir,
                "eas",
                &id,
                "accessToken",
                &secret_field(&host, "accessToken"),
            );
            let max_session_minutes = bounded_int(&host, "maxSessionMinutes", 1, 115, 30);
            let idle_minutes = bounded_int(&host, "idleMinutes", 1, 60, 10);
            // Expo requires the idle limit to be smaller than the session
            // limit, so a pair that is not is not a configured host.
            if idle_minutes >= max_session_minutes {
                continue;
            }
            configured.push(HostSetting::Eas {
                id,
                label,
                app_id: string_field(&host, "appId"),
                access_token,
                max_session_minutes,
                idle_minutes,
                max_concurrent_sessions: bounded_int(&host, "maxConcurrentSessions", 1, 20, 2),
            });
        }
    }
    Ok(configured)
}

/// The credential the Expo host a `device.easAccount` names holds, or `""`
/// when it names no saved host, as the original's `saved` is.
pub fn saved_eas_token(state_dir: &Path, host_id: &str) -> Result<SecretValue, Failed> {
    Ok(hosts(state_dir)?
        .into_iter()
        .find_map(|host| match host {
            HostSetting::Eas {
                id, access_token, ..
            } if id == host_id => Some(access_token),
            _ => None,
        })
        .unwrap_or_else(|| SecretValue::Literal(String::new())))
}

/// The Simlock host a `device.simlockIdentity` names, with its gateway.
pub fn saved_simlock_host(
    state_dir: &Path,
    host_id: &str,
) -> Result<Option<(String, SecretValue)>, Failed> {
    Ok(hosts(state_dir)?.into_iter().find_map(|host| match host {
        HostSetting::Simlock {
            id,
            gateway_url,
            agent_token,
            ..
        } if id == host_id => Some((gateway_url, agent_token)),
        _ => None,
    }))
}

/// `device.configure`'s `settings.updateSettings`: only the keys the input
/// names are written, and the rest of the file is kept.
pub async fn write_flags(
    state_dir: &Path,
    enabled: Option<bool>,
    agent_access_enabled: Option<bool>,
    onboarding_completed: Option<bool>,
) -> Result<(), Failed> {
    let path = settings_path(state_dir);
    let lock = write_lock(&path);
    let _held = lock.lock().await;
    let mut settings = read_settings(state_dir)?;
    for (key, value) in [
        ("enableDeviceSupport", enabled),
        ("enableAgentDeviceAccess", agent_access_enabled),
        ("deviceOnboardingCompleted", onboarding_completed),
    ] {
        if let Some(value) = value {
            settings.insert(key.to_owned(), json!(value));
        }
    }
    let contents = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(settings)).map_err(|_| Failed("encode"))?
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| Failed("write"))?;
    }
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&temporary, contents.as_bytes()).map_err(|_| Failed("write"))?;
    std::fs::rename(&temporary, &path).map_err(|_| {
        let _ = std::fs::remove_file(&temporary);
        Failed("write")
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_settings(value: Value) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = root.path().join("state");
        std::fs::create_dir_all(&state).expect("the state dir");
        std::fs::write(
            settings_path(&state),
            serde_json::to_string(&value).unwrap(),
        )
        .expect("the settings file");
        (root, state)
    }

    #[test]
    fn flags_default_to_off() {
        let (_root, state) = with_settings(json!({}));
        assert_eq!(
            flags(&state).expect("flags"),
            Flags {
                enabled: false,
                agent_access_enabled: false,
                onboarding_completed: false,
            }
        );
    }

    #[test]
    fn a_missing_file_reads_as_the_defaults() {
        let root = tempfile::tempdir().expect("a temp dir");
        assert!(!flags(root.path()).expect("flags").enabled);
        assert!(hosts(root.path()).expect("hosts").is_empty());
    }

    #[test]
    fn comments_and_trailing_commas_are_tolerated() {
        let root = tempfile::tempdir().expect("a temp dir");
        std::fs::write(
            settings_path(root.path()),
            "{\n // on\n \"enableDeviceSupport\": true,\n}\n",
        )
        .unwrap();
        assert!(flags(root.path()).expect("flags").enabled);
    }

    #[test]
    fn a_file_that_cannot_be_decoded_is_refused() {
        let root = tempfile::tempdir().expect("a temp dir");
        std::fs::write(settings_path(root.path()), "{ not json").unwrap();
        assert!(flags(root.path()).is_err());
    }

    #[test]
    fn simlock_hosts_are_listed_only_when_they_are_switched_on() {
        let value = json!({
            "deviceHosts": [{"kind": "ssh", "id": "studio", "label": "Studio", "target": "mac.local"}],
            "easDeviceHosts": [{"kind": "eas", "id": "cloud", "label": "Cloud", "accessToken": "tok"}],
            "simlockDeviceHosts": [{"kind": "simlock", "id": "lab", "label": "Lab", "gatewayUrl": "https://g.test"}],
        });
        let (_root, state) = with_settings(value.clone());
        let listed = hosts(&state).expect("hosts");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id(), "studio");
        assert_eq!(listed[1].kind(), "eas");

        let mut enabled = value;
        enabled["simlockDeviceHostsEnabled"] = json!(true);
        let (_root, state) = with_settings(enabled);
        let listed = hosts(&state).expect("hosts");
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[2].kind(), "simlock");
    }

    #[test]
    fn an_id_a_later_list_repeats_stays_the_first_lists() {
        let (_root, state) = with_settings(json!({
            "deviceHosts": [{"kind": "ssh", "id": "shared", "label": "Ssh", "target": "h"}],
            "easDeviceHosts": [{"kind": "eas", "id": "shared", "label": "Eas"}],
        }));
        let listed = hosts(&state).expect("hosts");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].kind(), "ssh");
    }

    #[test]
    fn a_marker_is_read_from_the_secret_store() {
        let (_root, state) = with_settings(json!({
            "easDeviceHosts": [{"kind": "eas", "id": "cloud", "label": "Cloud", "accessToken": SECRET_REDACTED}],
        }));
        let slot = secret_slot("eas", "cloud", "accessToken");
        std::fs::create_dir_all(state.join("secrets")).unwrap();
        std::fs::write(
            state.join("secrets").join(format!("{slot}.bin")),
            "stored\n",
        )
        .unwrap();
        assert_eq!(
            saved_eas_token(&state, "cloud").expect("a token"),
            SecretValue::Literal("stored".to_owned())
        );
    }

    #[test]
    fn the_slot_name_matches_the_originals_base64url() {
        // base64url("cloud") and base64url("accessToken") with no padding.
        assert_eq!(
            secret_slot("eas", "cloud", "accessToken"),
            "device-host-Y2xvdWQ-YWNjZXNzVG9rZW4"
        );
        assert!(secret_slot("simlock", "lab", "agentToken").starts_with("simlock-device-host-"));
    }

    #[test]
    fn a_reference_stays_a_reference() {
        let (_root, state) = with_settings(json!({
            "easDeviceHosts": [{
                "kind": "eas", "id": "cloud", "label": "Cloud",
                "accessToken": {"provider": "op", "reference": "op://vault/expo"},
            }],
        }));
        assert!(
            saved_eas_token(&state, "cloud")
                .expect("a token")
                .is_reference()
        );
    }

    #[tokio::test]
    async fn writing_a_flag_keeps_the_rest_of_the_file() {
        let (_root, state) = with_settings(json!({
            "deviceHosts": [{"kind": "ssh", "id": "studio", "label": "Studio", "target": "h"}],
            "defaultTheme": "dark",
        }));
        write_flags(&state, Some(true), None, Some(true))
            .await
            .expect("the write");
        let flags = flags(&state).expect("flags");
        assert!(flags.enabled);
        assert!(flags.onboarding_completed);
        assert!(!flags.agent_access_enabled);
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(settings_path(&state)).unwrap()).unwrap();
        assert_eq!(written["defaultTheme"], json!("dark"));
        assert_eq!(hosts(&state).expect("hosts").len(), 1);
    }

    #[test]
    fn an_ssh_host_is_unchanged_while_its_ssh_fields_are() {
        let left = HostSetting::Ssh {
            id: "a".to_owned(),
            label: "A".to_owned(),
            target: "h".to_owned(),
            identity_file: None,
            port: None,
        };
        // Only the id differs, which never reaches `ssh`.
        let same = HostSetting::Ssh {
            id: "b".to_owned(),
            label: "A".to_owned(),
            target: "h".to_owned(),
            identity_file: None,
            port: None,
        };
        assert!(left.same_as(&same));
        let moved = HostSetting::Ssh {
            id: "a".to_owned(),
            label: "A".to_owned(),
            target: "other".to_owned(),
            identity_file: None,
            port: None,
        };
        assert!(!left.same_as(&moved));
    }
}
