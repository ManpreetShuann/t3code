//! settings.json under the state directory, as apps/server/src/serverSettings.ts
//! keeps it: sparse (defaults stripped), pretty JSON, read leniently, with
//! cloud speech credentials moved to `secrets/<name>.bin` and only a marker
//! left in the file. Clients never receive a stored secret.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use serde_json::{Map, Value, json};

use super::{json_schema, patch};

pub const SECRET_REDACTED: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";
const VOICE_FIELDS: [&str; 4] = ["openai", "xai", "openrouter", "elevenlabs"];
/// Keys holding one whole value, compared and stored as a unit (plus every
/// key whose default is null).
const ATOMIC_KEYS: [&str; 8] = [
    "backgroundActivity",
    "automaticGitFetchInterval",
    "providerHealthRefreshInterval",
    "sourceControlWriterModelSelection",
    "reviewGuideModelSelection",
    "textGenerationModelSelection",
    "fallbackModelSelection",
    "pullRequestMergeMethod",
];
/// Keys with a non-null default whose null is still a value, not "use the default".
const NULL_IS_VALUE: [&str; 1] = ["sidebarAutoSettleAfterDays"];
/// Secret fields per group, read from the original's `secretSettingsFields`.
const PROVIDER_SECRET_FIELDS: [(&str, &[&str]); 2] = [
    ("antigravity", &["apiKey"]),
    ("opencode", &["serverPassword"]),
];
const SOURCE_CONTROL_SECRET_FIELDS: [(&str, &[&str]); 5] = [
    ("github", &["tokens", "signIns"]),
    ("tanstack-source", &["tokens", "signIns"]),
    ("gitcafe", &["token"]),
    ("bitbucket-server", &["token"]),
    ("bitbucket", &["accessToken", "apiToken"]),
];
const KNOWN_SECRET_PROVIDER_KINDS: [&str; 1] = ["one_password"];

pub struct SettingsError {
    pub operation: &'static str,
    pub cause: Option<String>,
    /// Normalizing reports `<memory>` as its path, as the original does.
    pub in_memory: bool,
    pub provider_instance_id: Option<String>,
}

impl SettingsError {
    pub fn new(operation: &'static str, cause: impl Into<String>) -> Self {
        Self {
            operation,
            cause: Some(cause.into()),
            in_memory: false,
            provider_instance_id: None,
        }
    }

    pub fn to_wire(&self, settings_path: &Path) -> Value {
        let mut error = json!({
            "_tag": "ServerSettingsError",
            "settingsPath": if self.in_memory { "<memory>".into() } else { settings_path.to_string_lossy() },
            "operation": self.operation,
        });
        if let Some(id) = &self.provider_instance_id {
            error["providerInstanceId"] = json!(id);
        }
        if let Some(cause) = &self.cause {
            error["cause"] = json!({"name": "Error", "message": cause});
        }
        error
    }
}

fn io_error(operation: &'static str) -> impl Fn(io::Error) -> SettingsError {
    move |error| SettingsError::new(operation, error.to_string())
}

pub fn settings_path(state_dir: &Path) -> PathBuf {
    state_dir.join("settings.json")
}

fn secret_path(state_dir: &Path, name: &str) -> PathBuf {
    state_dir.join("secrets").join(format!("{name}.bin"))
}

pub fn defaults() -> &'static Map<String, Value> {
    static DEFAULTS: OnceLock<Map<String, Value>> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        serde_json::from_str(include_str!("default-server-settings.json"))
            .expect("pinned default settings are valid JSON")
    })
}

pub fn patch_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        serde_json::from_str(include_str!("client-server-settings-patch.schema.json"))
            .expect("pinned patch schema is valid JSON")
    })
}

fn settings_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        serde_json::from_str(include_str!("server-settings.schema.json"))
            .expect("pinned settings schema is valid JSON")
    })
}

/// The fields of one project's overrides, from the pinned settings schema.
pub fn project_override_keys() -> &'static [String] {
    static KEYS: OnceLock<Vec<String>> = OnceLock::new();
    fn first_properties(value: &Value) -> Option<Vec<String>> {
        match value {
            Value::Object(map) => map
                .get("properties")
                .and_then(Value::as_object)
                .map(|properties| properties.keys().cloned().collect())
                .or_else(|| map.values().find_map(first_properties)),
            Value::Array(items) => items.iter().find_map(first_properties),
            _ => None,
        }
    }
    KEYS.get_or_init(|| {
        first_properties(&settings_schema()["properties"]["projectSettingsOverrides"])
            .unwrap_or_default()
    })
}

fn is_atomic(key: &str) -> bool {
    ATOMIC_KEYS.contains(&key) || defaults().get(key).is_some_and(Value::is_null)
}

pub fn is_secret_reference(value: &Value) -> bool {
    value.get("provider").is_some_and(Value::is_string)
        && value.get("reference").is_some_and(Value::is_string)
}

pub fn contains_secret_reference(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            is_secret_reference(value) || map.values().any(contains_secret_reference)
        }
        Value::Array(items) => items.iter().any(contains_secret_reference),
        _ => false,
    }
}

/// One process-wide write lock per file or directory, like the original's semaphores.
pub fn write_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    locks.entry(path.to_path_buf()).or_default().clone()
}

/// Comments and trailing commas removed, as `fromLenientJson` does.
pub fn lenient_json(text: &str) -> Option<Value> {
    serde_json::from_slice(&lenient_bytes(text)).ok()
}

/// The strict JSON text `lenient_json` parses, for a reader that needs the
/// document's key order.
pub fn lenient_bytes(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut stripped = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match &bytes[i..] {
            [b'"', ..] => {
                let end = string_end(bytes, i);
                stripped.extend_from_slice(&bytes[i..end]);
                i = end;
            }
            [b'/', b'/', ..] => {
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                stripped.push(b' ');
            }
            [b'/', b'*', ..] => match text[i + 2..].find("*/") {
                Some(close) => {
                    i += close + 4;
                    stripped.push(b' ');
                }
                None => {
                    stripped.extend_from_slice(&bytes[i..]);
                    i = bytes.len();
                }
            },
            [byte, ..] => {
                stripped.push(*byte);
                i += 1;
            }
            [] => break,
        }
    }
    let mut out = Vec::with_capacity(stripped.len());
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
                    .position(|b| !b.is_ascii_whitespace());
                let closes = next.is_some_and(|at| matches!(stripped[i + 1 + at], b'}' | b']'));
                let after_opener = out
                    .iter()
                    .rev()
                    .find(|b| !b.is_ascii_whitespace())
                    .is_some_and(|b| matches!(b, b'{' | b'['));
                if !closes || after_opener {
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
    out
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

pub struct Loaded {
    pub settings: Map<String, Value>,
    /// False when the file could not be decoded: settings are the restricted
    /// defaults and writes are refused so the file stays for repair.
    pub trusted: bool,
}

fn normalize_legacy_streaming_modes(value: &mut Value) {
    if value.get("responseStreamingMode").and_then(Value::as_str) == Some("token") {
        value["responseStreamingMode"] = "paragraph".into();
    }
    if let Some(overrides) = value
        .get_mut("projectSettingsOverrides")
        .and_then(Value::as_object_mut)
    {
        for entry in overrides.values_mut() {
            if entry.get("responseStreamingMode").and_then(Value::as_str) == Some("token") {
                entry["responseStreamingMode"] = "paragraph".into();
            }
        }
    }
}

/// Decodes stored settings over the defaults: missing keys and nulls take the
/// default, nested structs are filled field by field, and atomic keys are
/// taken whole. Used for the file and to normalize a patched result.
pub fn decode(mut value: Value) -> Result<Map<String, Value>, String> {
    normalize_legacy_streaming_modes(&mut value);
    json_schema::check(settings_schema(), &value)?;
    let Value::Object(file) = json_schema::project(settings_schema(), &value) else {
        return Err("expected an object".into());
    };
    let mut settings = defaults().clone();
    for (key, stored) in file {
        let default = defaults().get(&key);
        let merged = match (default, &stored) {
            (Some(default), Value::Null)
                if !default.is_null() && !NULL_IS_VALUE.contains(&key.as_str()) =>
            {
                default.clone()
            }
            (Some(default @ Value::Object(_)), Value::Object(_)) if !is_atomic(&key) => {
                fill(default, &stored)
            }
            _ => stored,
        };
        settings.insert(key, merged);
    }
    Ok(settings)
}

fn fill(default: &Value, stored: &Value) -> Value {
    match (default, stored) {
        (Value::Object(default), Value::Object(stored)) => {
            let mut next = default.clone();
            for (key, value) in stored {
                let merged = match (next.get(key), value) {
                    (Some(fallback), Value::Null) if !fallback.is_null() => fallback.clone(),
                    (Some(fallback @ Value::Object(_)), Value::Object(_)) => fill(fallback, value),
                    _ => value.clone(),
                };
                next.insert(key.clone(), merged);
            }
            Value::Object(next)
        }
        _ => stored.clone(),
    }
}

/// What a file that cannot be read safely decodes to: opt-in behaviour stays off.
fn restricted_defaults() -> Map<String, Value> {
    let mut settings = defaults().clone();
    for (key, value) in [
        ("continueThreadsAfterServerUpdate", json!(false)),
        ("usageHistoryRetentionDays", json!("unlimited")),
        ("requireConnectDeviceApproval", json!(true)),
        ("enablePreviewTunnel", json!(false)),
        ("enableAgentBrowserAccess", json!(false)),
        ("defaultRuntimeMode", json!("approval-required")),
        ("sidebarAutoSettleAfterDays", Value::Null),
        ("sidebarAutoSettleOnMerge", json!(false)),
    ] {
        settings.insert(key.into(), value);
    }
    settings
}

pub fn load(state_dir: &Path) -> Result<Loaded, SettingsError> {
    let (mut settings, trusted) = match fs::read_to_string(settings_path(state_dir)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => (defaults().clone(), true),
        Err(error) => return Err(io_error("read-file")(error)),
        Ok(text) => match lenient_json(&text).map(decode) {
            Some(Ok(settings)) => (settings, true),
            _ => (restricted_defaults(), false),
        },
    };
    let mode = patch::global_idle_compaction(&settings).to_owned();
    patch::with_idle_compaction(&mut settings, &mode);
    if trusted && has_inline_voice_secret(&settings) {
        let moved = persist_voice_secrets(state_dir, &settings, settings.clone())?;
        write_file(state_dir, &moved)?;
        settings = moved;
    }
    Ok(Loaded { settings, trusted })
}

/// Read only whether OpenAI, xAI, OpenRouter and ElevenLabs (in that order) are configured.
/// The caller supplies its trusted server state directory, never a request path.
/// Unlike `load`, this does not migrate settings or retrieve credential bytes.
pub(crate) fn read_cloud_voice_key_flags(state_dir: &Path) -> Result<[bool; 4], SettingsError> {
    #[cfg(not(unix))]
    {
        let _ = state_dir;
        Err(SettingsError::new(
            "read-file",
            "Unsupported settings storage",
        ))
    }
    #[cfg(unix)]
    {
        use std::{fs::File, io::Read as _, os::unix::fs::MetadataExt as _};

        use rustix::{
            fs::{AtFlags, FileType, Mode, OFlags, open, openat, statat},
            io::Errno,
        };

        const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
        const DIRECTORY: OFlags = OFlags::RDONLY
            .union(OFlags::DIRECTORY)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC);
        let unavailable = || SettingsError::new("read-file", "Settings storage is unavailable");
        let invalid = || SettingsError::new("decode", "Settings file is invalid");
        if !state_dir.is_absolute() || state_dir.parent().is_none() {
            return Err(unavailable());
        }
        let state = match open(state_dir, DIRECTORY, Mode::empty()) {
            Ok(state) => state,
            Err(Errno::NOENT) => return Ok([false; 4]),
            Err(_) => return Err(unavailable()),
        };
        let settings = match openat(
            &state,
            "settings.json",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(settings) => File::from(settings),
            Err(Errno::NOENT) => return Ok([false; 4]),
            Err(_) => return Err(unavailable()),
        };
        let metadata = settings.metadata().map_err(|_| unavailable())?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > MAX_SETTINGS_BYTES {
            return Err(unavailable());
        }
        let mut raw = String::new();
        let count = settings
            .take(MAX_SETTINGS_BYTES + 1)
            .read_to_string(&mut raw)
            .map_err(|_| invalid())?;
        if count as u64 != metadata.len() || count as u64 > MAX_SETTINGS_BYTES {
            return Err(unavailable());
        }
        let mut settings = lenient_json(&raw).ok_or_else(invalid)?;
        normalize_legacy_streaming_modes(&mut settings);
        json_schema::check(settings_schema(), &settings).map_err(|_| invalid())?;
        let credentials = &settings["cloudSpeechCredentials"];
        let mut flags = [false; 4];
        let mut secrets = None;
        for (flag, field) in flags.iter_mut().zip(VOICE_FIELDS) {
            let value = &credentials[field];
            *flag = match value.as_str() {
                Some(SECRET_REDACTED) => {
                    if secrets.is_none() {
                        match openat(&state, "secrets", DIRECTORY, Mode::empty()) {
                            Ok(directory) => secrets = Some(directory),
                            Err(Errno::NOENT) => continue,
                            Err(_) => return Err(unavailable()),
                        }
                    }
                    let name = format!("voice-cloud-{field}.bin");
                    match statat(
                        secrets.as_ref().ok_or_else(unavailable)?,
                        name.as_str(),
                        AtFlags::SYMLINK_NOFOLLOW,
                    ) {
                        Ok(stat)
                            if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                                && stat.st_nlink == 1 =>
                        {
                            stat.st_size > 0
                        }
                        Err(Errno::NOENT) => false,
                        _ => return Err(unavailable()),
                    }
                }
                Some(typed) => !typed.is_empty(),
                None => is_secret_reference(value),
            };
        }
        Ok(flags)
    }
}

/// The cloud speech key the secret store holds for `field`, or `None` when it
/// holds none; what the original's settings hold in place of the file's marker.
pub(crate) fn stored_voice_secret(state_dir: &Path, field: &str) -> Option<String> {
    fs::read_to_string(secret_path(state_dir, &format!("voice-cloud-{field}")))
        .ok()
        .filter(|value| !value.is_empty())
}

fn has_inline_voice_secret(settings: &Map<String, Value>) -> bool {
    VOICE_FIELDS.iter().any(|field| {
        settings["cloudSpeechCredentials"]
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty() && value != SECRET_REDACTED)
    })
}

/// `stripDefaultServerSettings`: what differs from the defaults, recursively.
fn strip_defaults(current: &Value, default: Option<&Value>) -> Option<Value> {
    match (current, default) {
        (Value::Object(current), Some(Value::Object(default))) => {
            let mut next = Map::new();
            for (key, value) in current {
                let kept = if is_atomic(key) {
                    (default.get(key) != Some(value)).then(|| value.clone())
                } else {
                    strip_defaults(value, default.get(key))
                };
                if let Some(kept) = kept {
                    next.insert(key.clone(), kept);
                }
            }
            (!next.is_empty()).then_some(Value::Object(next))
        }
        (_, Some(default)) if default == current => None,
        _ => Some(current.clone()),
    }
}

pub fn write_file(state_dir: &Path, settings: &Map<String, Value>) -> Result<(), SettingsError> {
    let sparse = strip_defaults(
        &Value::Object(settings.clone()),
        Some(&Value::Object(defaults().clone())),
    )
    .unwrap_or_else(|| json!({}));
    let text = serde_json::to_string_pretty(&sparse)
        .map_err(|e| SettingsError::new("write-file", e.to_string()))?;
    write_atomically(
        &settings_path(state_dir),
        format!("{text}\n").as_bytes(),
        None,
    )
    .map_err(io_error("write-file"))
}

pub fn write_atomically(path: &Path, contents: &[u8], mode: Option<u32>) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("no parent directory"))?;
    fs::create_dir_all(directory)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = directory.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    let written = (|| {
        use std::io::Write;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut file = options.open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

fn write_secret(state_dir: &Path, name: &str, value: &str) -> io::Result<()> {
    let directory = state_dir.join("secrets");
    fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    }
    write_atomically(&secret_path(state_dir, name), value.as_bytes(), Some(0o600))
}

fn secret_stored(state_dir: &Path, name: &str) -> bool {
    fs::metadata(secret_path(state_dir, name)).is_ok_and(|meta| meta.len() > 0)
}

fn remove_secret(state_dir: &Path, name: &str) -> io::Result<()> {
    match fs::remove_file(secret_path(state_dir, name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// `persistSettingsSecrets` for the cloud speech fields: a typed value goes to
/// the store and the file keeps the marker; an empty value removes the secret;
/// a reference stays in the file and the stored secret is dropped.
pub fn persist_voice_secrets(
    state_dir: &Path,
    current: &Map<String, Value>,
    mut next: Map<String, Value>,
) -> Result<Map<String, Value>, SettingsError> {
    let saved = current["cloudSpeechCredentials"].clone();
    let credentials = next
        .get_mut("cloudSpeechCredentials")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            SettingsError::new("normalize", "cloudSpeechCredentials is not an object")
        })?;
    for field in VOICE_FIELDS {
        let name = format!("voice-cloud-{field}");
        let value = credentials.get(field).cloned().unwrap_or_else(|| json!(""));
        // An older client echoes a reference as the marker; it keeps the reference.
        if value == SECRET_REDACTED && saved.get(field).is_some_and(is_secret_reference) {
            credentials.insert(field.into(), saved[field].clone());
            continue;
        }
        match value.as_str() {
            Some(SECRET_REDACTED) => {
                if let Some(inline) = saved
                    .get(field)
                    .and_then(Value::as_str)
                    .filter(|inline| !inline.is_empty() && *inline != SECRET_REDACTED)
                {
                    write_secret(state_dir, &name, inline).map_err(io_error("write-secret"))?;
                }
            }
            Some("") => {
                remove_secret(state_dir, &name).map_err(io_error("remove-secret"))?;
            }
            Some(typed) => {
                write_secret(state_dir, &name, typed).map_err(io_error("write-secret"))?;
                credentials.insert(field.into(), SECRET_REDACTED.into());
            }
            None => {
                remove_secret(state_dir, &name).map_err(io_error("remove-stale-secret"))?;
            }
        }
    }
    Ok(next)
}

fn redact_field(value: &Value) -> Value {
    match value {
        Value::String(text) if text.is_empty() => json!(""),
        Value::String(_) => SECRET_REDACTED.into(),
        // Older clients decode secret fields as strings, so a reference shows as saved.
        _ if is_secret_reference(value) => SECRET_REDACTED.into(),
        Value::Object(per_host) => per_host
            .iter()
            .map(|(host, entry)| (host.clone(), redact_field(entry)))
            .collect::<Map<_, _>>()
            .into(),
        _ => value.clone(),
    }
}

fn redact_fields(group: &mut Value, fields: &[&str]) {
    for field in fields {
        if let Some(value) = group.get_mut(*field) {
            *value = redact_field(value);
        }
    }
}

fn redact_variable(variable: &mut Value) {
    let Some(variable) = variable.as_object_mut() else {
        return;
    };
    let had_value = variable
        .get("value")
        .and_then(Value::as_str)
        .is_some_and(|v| !v.is_empty());
    let was_redacted = variable.remove("valueRedacted") == Some(Value::Bool(true));
    if variable.get("sensitive").and_then(Value::as_bool) == Some(true) {
        variable.insert("value".into(), json!(""));
        if had_value || was_redacted {
            variable.insert("valueRedacted".into(), json!(true));
        }
    }
}

fn redact_mcp_servers(servers: Option<&mut Value>) {
    for server in servers
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|s| s.values_mut())
    {
        let Some(transport) = server.get_mut("transport") else {
            continue;
        };
        for list in ["env", "headers"] {
            for variable in transport
                .get_mut(list)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                redact_variable(variable);
            }
        }
        if let Some(secret) = transport
            .get_mut("oauth")
            .and_then(|oauth| oauth.get_mut("clientSecret"))
        {
            redact_variable(secret);
        }
    }
}

/// `redactServerSettingsForClient` for a client without the secret-reference
/// and HTTP usage-source capabilities.
pub fn redact_for_client(state_dir: &Path, settings: &Map<String, Value>) -> Value {
    let mut out = settings.clone();
    if let Some(voice) = out.get_mut("cloudSpeechCredentials") {
        for field in VOICE_FIELDS {
            let Some(value) = voice.get_mut(field) else {
                continue;
            };
            let orphaned = value == SECRET_REDACTED
                && !secret_stored(state_dir, &format!("voice-cloud-{field}"));
            *value = if orphaned {
                json!("")
            } else {
                redact_field(value)
            };
        }
    }
    for instance in out
        .get_mut("providerInstances")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|instances| instances.values_mut())
    {
        let driver = instance
            .get("driver")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if let Some((_, fields)) = PROVIDER_SECRET_FIELDS
            .iter()
            .find(|(kind, _)| *kind == driver)
            && let Some(config) = instance.get_mut("config")
        {
            redact_fields(config, fields);
        }
        for variable in instance
            .get_mut("environment")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            redact_variable(variable);
        }
    }
    for (kind, host) in out
        .get_mut("sourceControlHosts")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|hosts| hosts.iter_mut())
    {
        if let Some((_, fields)) = SOURCE_CONTROL_SECRET_FIELDS
            .iter()
            .find(|(known, _)| known == kind)
        {
            redact_fields(host, fields);
        }
    }
    for (group, fields) in [
        ("usageLimitSources", ["managementKey"]),
        ("textGenerators", ["apiKey"]),
    ] {
        for entry in out
            .get_mut(group)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flat_map(|entries| entries.values_mut())
        {
            redact_fields(entry, &fields);
        }
    }
    for (group, fields) in [
        ("easDeviceHosts", ["accessToken"]),
        ("simlockDeviceHosts", ["agentToken"]),
    ] {
        for host in out
            .get_mut(group)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            redact_fields(host, &fields);
        }
    }
    redact_mcp_servers(out.get_mut("mcpServers"));
    for entry in out
        .get_mut("projectSettingsOverrides")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|entries| entries.values_mut())
    {
        redact_mcp_servers(entry.get_mut("mcpServers"));
    }
    if let Some(providers) = out
        .get_mut("secretProviders")
        .and_then(Value::as_object_mut)
    {
        for entry in providers.values_mut() {
            let known = entry
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|kind| KNOWN_SECRET_PROVIDER_KINDS.contains(&kind));
            if !known && let Some(entry) = entry.as_object_mut() {
                entry.remove("config");
            }
        }
    }
    // Older clients decode only "cliproxy" usage sources.
    if let Some(sources) = out
        .get_mut("usageLimitSources")
        .and_then(Value::as_object_mut)
    {
        sources.retain(|_, source| source.get("kind").and_then(Value::as_str) == Some("cliproxy"));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_json_drops_comments_and_trailing_commas() {
        let text = "{\n // note\n \"a\": \"http://x//y\", /* b */ \"b\": [1, 2,],\n}";
        assert_eq!(
            lenient_json(text),
            Some(json!({"a": "http://x//y", "b": [1, 2]}))
        );
        assert_eq!(lenient_json("[,1]"), None);
    }

    #[cfg(unix)]
    #[test]
    fn voice_flags_read_real_settings_without_migrating_or_resolving() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        assert_eq!(
            read_cloud_voice_key_flags(dir)
                .unwrap_or_else(|_| panic!("fixture settings flags must load")),
            [false; 4]
        );

        let body = json!({
            "responseStreamingMode": "token",
            "cloudSpeechCredentials": {
                "openai": "inline-fixture",
                "xai": SECRET_REDACTED,
                "openrouter": {"provider": "fixture", "reference": "op://does/not/exist"},
                "elevenlabs": ""
            }
        })
        .to_string();
        fs::write(settings_path(dir), &body).unwrap();
        assert_eq!(
            read_cloud_voice_key_flags(dir)
                .unwrap_or_else(|_| panic!("fixture settings flags must load")),
            [true, false, true, false]
        );
        assert!(!dir.join("secrets").exists());

        fs::create_dir(dir.join("secrets")).unwrap();
        let marker = secret_path(dir, "voice-cloud-xai");
        fs::write(&marker, b"").unwrap();
        assert_eq!(
            read_cloud_voice_key_flags(dir)
                .unwrap_or_else(|_| panic!("fixture settings flags must load")),
            [true, false, true, false]
        );
        fs::write(&marker, b"fixture").unwrap();
        assert_eq!(
            read_cloud_voice_key_flags(dir)
                .unwrap_or_else(|_| panic!("fixture settings flags must load")),
            [true, true, true, false]
        );
        assert_eq!(fs::read_to_string(settings_path(dir)).unwrap(), body);
        assert!(!secret_path(dir, "voice-cloud-openai").exists());
    }

    #[cfg(unix)]
    #[test]
    fn voice_flags_reject_malformed_unbounded_and_symlinked_storage() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let settings = settings_path(dir);
        fs::write(&settings, r#"{"cloudSpeechCredentials":{"xai":25}}"#).unwrap();
        assert!(read_cloud_voice_key_flags(dir).is_err());
        fs::File::create(&settings)
            .unwrap()
            .set_len(1024 * 1024 + 1)
            .unwrap();
        assert!(read_cloud_voice_key_flags(dir).is_err());

        fs::remove_file(&settings).unwrap();
        std::os::unix::fs::symlink(dir.join("other-settings"), &settings).unwrap();
        assert!(read_cloud_voice_key_flags(dir).is_err());

        fs::remove_file(&settings).unwrap();
        fs::write(
            &settings,
            json!({"cloudSpeechCredentials": {"xai": SECRET_REDACTED}}).to_string(),
        )
        .unwrap();
        fs::create_dir(dir.join("secrets")).unwrap();
        std::os::unix::fs::symlink(&settings, secret_path(dir, "voice-cloud-xai")).unwrap();
        assert!(read_cloud_voice_key_flags(dir).is_err());
    }

    #[test]
    fn elevenlabs_key_is_stored_apart_and_redacted() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let current = defaults().clone();
        let mut next = current.clone();
        next.get_mut("cloudSpeechCredentials").unwrap()["elevenlabs"] = json!("el-fixture");
        let Ok(saved) = persist_voice_secrets(dir, &current, next) else {
            panic!("persisting the ElevenLabs key failed");
        };
        assert_eq!(
            saved["cloudSpeechCredentials"]["elevenlabs"],
            SECRET_REDACTED
        );
        assert_eq!(
            fs::read_to_string(secret_path(dir, "voice-cloud-elevenlabs")).unwrap(),
            "el-fixture"
        );
        let client = redact_for_client(dir, &saved);
        assert_eq!(
            client["cloudSpeechCredentials"]["elevenlabs"],
            SECRET_REDACTED
        );
    }

    #[test]
    fn sparse_file_keeps_only_changes() {
        let mut settings = defaults().clone();
        settings.insert("enablePreviewTunnel".into(), json!(false));
        settings["storageCleanup"]["logsAfterDays"] = json!(3);
        let sparse = strip_defaults(
            &Value::Object(settings),
            Some(&Value::Object(defaults().clone())),
        );
        assert_eq!(
            sparse,
            Some(json!({"enablePreviewTunnel": false, "storageCleanup": {"logsAfterDays": 3}}))
        );
    }
}
