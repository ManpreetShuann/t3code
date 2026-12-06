//! Payload checks in the shape of the Effect schemas in
//! packages/contracts/src/device.ts. Keys a schema does not name are dropped,
//! as Effect's default `onExcessProperty: "ignore"` does.

use serde_json::{Map, Value};

/// Why a payload does not decode, with the path of the offending field.
#[derive(Debug)]
pub struct Invalid(pub String);

pub type Decoded<T> = Result<T, Invalid>;

fn invalid<T>(path: &str, expected: &str) -> Decoded<T> {
    Err(Invalid(format!("{path}: expected {expected}")))
}

/// `String.prototype.trim`, which also strips the byte-order mark that
/// Rust's `char::is_whitespace` leaves in place.
fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn object<'a>(value: &'a Value, path: &str) -> Decoded<&'a Map<String, Value>> {
    match value {
        Value::Object(map) => Ok(map),
        _ => invalid(path, "an object"),
    }
}

fn at(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// A field that may be missing; JSON `null` is not "missing".
fn optional<'a, T>(
    map: &'a Map<String, Value>,
    path: &str,
    key: &str,
    decode: impl FnOnce(&'a Value, &str) -> Decoded<T>,
) -> Decoded<Option<T>> {
    match map.get(key) {
        None => Ok(None),
        Some(value) => decode(value, &at(path, key)).map(Some),
    }
}

fn required<'a, T>(
    map: &'a Map<String, Value>,
    path: &str,
    key: &str,
    decode: impl FnOnce(&'a Value, &str) -> Decoded<T>,
) -> Decoded<T> {
    match map.get(key) {
        None => Err(Invalid(format!("{}: is missing", at(path, key)))),
        Some(value) => decode(value, &at(path, key)),
    }
}

fn string(value: &Value, path: &str) -> Decoded<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        _ => invalid(path, "a string"),
    }
}

/// `TrimmedString`: trimmed on decode, blank allowed.
fn trimmed_string(value: &Value, path: &str) -> Decoded<String> {
    Ok(js_trim(&string(value, path)?).to_owned())
}

/// `TrimmedNonEmptyString`: trimmed on decode, blank refused.
fn trimmed(value: &Value, path: &str) -> Decoded<String> {
    let text = string(value, path)?;
    let trimmed = js_trim(&text);
    if trimmed.is_empty() {
        return invalid(path, "a non-blank string");
    }
    Ok(trimmed.to_owned())
}

/// A trimmed non-blank string within `max` UTF-16 code units, which is how
/// `Schema.isMaxLength` counts a JavaScript string.
fn bounded(value: &Value, path: &str, max: usize) -> Decoded<String> {
    let text = trimmed(value, path)?;
    if text.encode_utf16().count() > max {
        return invalid(path, &format!("at most {max} characters"));
    }
    Ok(text)
}

fn boolean(value: &Value, path: &str) -> Decoded<bool> {
    value
        .as_bool()
        .map_or_else(|| invalid(path, "a boolean"), Ok)
}

/// `Schema.Int`: a safe integer, written as `60000` or `60000.0`.
fn int(value: &Value, path: &str) -> Decoded<i64> {
    const SAFE: f64 = 9_007_199_254_740_991.0;
    match value.as_f64() {
        Some(number) if number.fract() == 0.0 && number.abs() <= SAFE => Ok(number as i64),
        _ => invalid(path, "an integer"),
    }
}

fn int_between(value: &Value, path: &str, min: i64, max: i64) -> Decoded<i64> {
    let number = int(value, path)?;
    if !(min..=max).contains(&number) {
        return invalid(path, &format!("an integer between {min} and {max}"));
    }
    Ok(number)
}

fn number_between(value: &Value, path: &str, min: f64, max: f64) -> Decoded<f64> {
    match value.as_f64() {
        Some(number) if number >= min && number <= max => Ok(number),
        Some(_) => invalid(path, &format!("a number between {min} and {max}")),
        None => invalid(path, "a number"),
    }
}

fn literal<'a>(value: &Value, path: &str, allowed: &[&'a str]) -> Decoded<&'a str> {
    let text = value.as_str().unwrap_or_default();
    allowed
        .iter()
        .find(|candidate| **candidate == text && value.is_string())
        .copied()
        .map_or_else(|| invalid(path, &format!("one of {allowed:?}")), Ok)
}

/// `DeviceHostId`: a trimmed non-blank string of at most 128 characters.
fn host_id(value: &Value, path: &str) -> Decoded<String> {
    bounded(value, path, 128)
}

/// `DeviceId`: a trimmed non-blank string of at most 256 characters.
fn device_id(value: &Value, path: &str) -> Decoded<String> {
    bounded(value, path, 256)
}

/// `ConfiguredDeviceHostId`: a host id a user may save, so not `local` and
/// written in the characters a directory name tolerates.
fn configured_host_id(value: &Value, path: &str) -> Decoded<String> {
    let id = host_id(value, path)?;
    let mut characters = id.chars();
    let starts_alphanumeric = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric());
    let rest_allowed = characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !starts_alphanumeric || !rest_allowed {
        return invalid(path, "an id of letters, digits, underscores and hyphens");
    }
    if id == "local" {
        return Err(Invalid(format!("{path}: The local host id is reserved.")));
    }
    Ok(id)
}

/// `SshDeviceHostConfig.target`: no whitespace, and not starting with `-`,
/// which `ssh` would read as a flag.
fn ssh_target(value: &Value, path: &str) -> Decoded<String> {
    let target = trimmed(value, path)?;
    let valid = !target.starts_with('-')
        && !target.chars().next().is_some_and(char::is_whitespace)
        && !target.chars().any(char::is_whitespace);
    if valid {
        Ok(target)
    } else {
        invalid(
            path,
            "a target with no whitespace that does not start with -",
        )
    }
}

/// A credential setting: the literal, or the secret reference to read it from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretValue {
    /// `TrimmedString`, so a blank value means "none saved".
    Literal(String),
    /// `SecretReference`: a provider slug and the path within it.
    Reference { provider: String, reference: String },
}

impl SecretValue {
    pub fn is_reference(&self) -> bool {
        matches!(self, Self::Reference { .. })
    }

    /// `settingsSecretLiteral`: the literal, or `""` for a reference.
    pub fn literal(&self) -> &str {
        match self {
            Self::Literal(text) => text,
            Self::Reference { .. } => "",
        }
    }
}

/// `SecretProviderSlug`: at most 64 characters, starting alphanumeric.
fn secret_provider(value: &Value, path: &str) -> Decoded<String> {
    let slug = bounded(value, path, 64)?;
    let mut characters = slug.chars();
    let valid = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(slug)
    } else {
        invalid(path, "a secret provider slug")
    }
}

/// `SecretReferencePath`: at most 1024 characters on one line.
fn secret_reference_path(value: &Value, path: &str) -> Decoded<String> {
    let reference = bounded(value, path, 1024)?;
    if reference.contains('\r') || reference.contains('\n') {
        return invalid(path, "a single-line reference");
    }
    Ok(reference)
}

/// `SettingsSecretValue`: the union of a trimmed string and a reference. The
/// union tries the string first, as the schema lists it first.
pub fn secret_value(value: &Value, path: &str) -> Decoded<SecretValue> {
    if value.is_string() {
        return Ok(SecretValue::Literal(trimmed_string(value, path)?));
    }
    let map = object(value, path)?;
    Ok(SecretValue::Reference {
        provider: required(map, path, "provider", secret_provider)?,
        reference: required(map, path, "reference", secret_reference_path)?,
    })
}

/// `Schema.Struct({})` of `subscribeDeviceState`.
pub fn empty(payload: &Value) -> Decoded<()> {
    object(payload, "payload")?;
    Ok(())
}

/// `SshDeviceHostConfig` of `device.testHost`.
#[derive(Debug)]
pub struct HostConfig {
    pub id: String,
    pub label: String,
    pub target: String,
    pub identity_file: Option<String>,
    pub port: Option<i64>,
}

pub fn test_host(payload: &Value) -> Decoded<HostConfig> {
    let map = object(payload, "payload")?;
    // `kind` carries a decoding default, so a host saved before Expo hosts
    // existed and carries none still decodes.
    if let Some(kind) = map.get("kind") {
        literal(kind, "kind", &["ssh"])?;
    }
    Ok(HostConfig {
        id: required(map, "", "id", configured_host_id)?,
        label: required(map, "", "label", trimmed)?,
        target: required(map, "", "target", ssh_target)?,
        identity_file: optional(map, "", "identityFile", trimmed)?,
        port: optional(map, "", "port", |value, path| {
            int_between(value, path, 1, 65_535)
        })?,
    })
}

/// `DeviceEasAccountInput`.
pub struct EasAccountInput {
    pub host_id: Option<String>,
    pub access_token: Option<SecretValue>,
}

pub fn eas_account(payload: &Value) -> Decoded<EasAccountInput> {
    let map = object(payload, "payload")?;
    Ok(EasAccountInput {
        host_id: optional(map, "", "hostId", host_id)?,
        access_token: optional(map, "", "accessToken", secret_value)?,
    })
}

/// `DeviceSimlockIdentityInput`.
pub struct SimlockIdentityInput {
    pub gateway_url: Option<String>,
    pub host_id: Option<String>,
    pub agent_token: Option<SecretValue>,
}

pub fn simlock_identity(payload: &Value) -> Decoded<SimlockIdentityInput> {
    let map = object(payload, "payload")?;
    Ok(SimlockIdentityInput {
        gateway_url: optional(map, "", "gatewayUrl", trimmed_string)?,
        host_id: optional(map, "", "hostId", host_id)?,
        agent_token: optional(map, "", "agentToken", secret_value)?,
    })
}

/// `DeviceListInput`.
pub struct ListInput {
    pub update_tool: Option<String>,
    pub inspect_only: bool,
    pub retry_host_id: Option<String>,
}

pub fn list(payload: &Value) -> Decoded<ListInput> {
    let map = object(payload, "payload")?;
    Ok(ListInput {
        update_tool: optional(map, "", "updateTool", |value, path| {
            literal(value, path, &["hub", "agent"]).map(str::to_owned)
        })?,
        inspect_only: optional(map, "", "inspectOnly", boolean)?.unwrap_or(false),
        retry_host_id: optional(map, "", "retryHostId", host_id)?,
    })
}

/// `DeviceConfigureInput`.
pub struct ConfigureInput {
    pub enabled: Option<bool>,
    pub agent_access_enabled: Option<bool>,
    pub onboarding_completed: Option<bool>,
}

pub fn configure(payload: &Value) -> Decoded<ConfigureInput> {
    let map = object(payload, "payload")?;
    Ok(ConfigureInput {
        enabled: optional(map, "", "enabled", boolean)?,
        agent_access_enabled: optional(map, "", "agentAccessEnabled", boolean)?,
        onboarding_completed: optional(map, "", "onboardingCompleted", boolean)?,
    })
}

fn platform(value: &Value, path: &str) -> Decoded<String> {
    literal(value, path, &["ios", "android"]).map(str::to_owned)
}

/// `DeviceOpenInput`.
pub struct OpenInput {
    pub thread_id: String,
    pub host_id: Option<String>,
    pub device_id: String,
    pub platform: String,
    pub boot: bool,
}

pub fn open(payload: &Value) -> Decoded<OpenInput> {
    let map = object(payload, "payload")?;
    Ok(OpenInput {
        thread_id: required(map, "", "threadId", trimmed)?,
        host_id: optional(map, "", "hostId", host_id)?,
        device_id: required(map, "", "deviceId", device_id)?,
        platform: required(map, "", "platform", platform)?,
        boot: optional(map, "", "boot", boolean)?.unwrap_or(true),
    })
}

/// `DeviceCloseInput`.
pub struct CloseInput {
    pub host_id: Option<String>,
    pub thread_id: String,
    pub device_id: Option<String>,
    pub shutdown: bool,
}

pub fn close(payload: &Value) -> Decoded<CloseInput> {
    let map = object(payload, "payload")?;
    Ok(CloseInput {
        host_id: optional(map, "", "hostId", host_id)?,
        thread_id: required(map, "", "threadId", trimmed)?,
        device_id: optional(map, "", "deviceId", device_id)?,
        shutdown: optional(map, "", "shutdown", boolean)?.unwrap_or(false),
    })
}

/// `DeviceShutdownInput`.
pub struct ShutdownInput {
    pub host_id: Option<String>,
    pub device_id: String,
    pub platform: String,
}

pub fn shutdown(payload: &Value) -> Decoded<ShutdownInput> {
    let map = object(payload, "payload")?;
    Ok(ShutdownInput {
        host_id: optional(map, "", "hostId", host_id)?,
        device_id: required(map, "", "deviceId", device_id)?,
        platform: required(map, "", "platform", platform)?,
    })
}

/// `DeviceDetailInput`, which is the bare device target.
pub struct DetailInput {
    pub host_id: Option<String>,
    pub device_id: String,
}

pub fn detail(payload: &Value) -> Decoded<DetailInput> {
    let map = object(payload, "payload")?;
    Ok(DetailInput {
        host_id: optional(map, "", "hostId", host_id)?,
        device_id: required(map, "", "deviceId", device_id)?,
    })
}

/// One member of the `DeviceActionInput` union.
pub enum Action {
    SetAppearance {
        value: String,
    },
    SetTextSize {
        value: String,
    },
    SetToggle {
        setting: String,
        value: bool,
    },
    SetLiquidGlass {
        value: String,
    },
    SetColorFilter {
        value: String,
    },
    SetOrientation {
        value: String,
    },
    SetLocation {
        latitude: f64,
        longitude: f64,
    },
    ClearLocation,
    SetPermission {
        app_id: String,
        permission: String,
        decision: String,
    },
    OpenUrl {
        url: String,
    },
    LaunchApp {
        app_id: String,
    },
    TerminateApp {
        app_id: String,
    },
    Shake,
    SendPush {
        app_id: String,
        payload: Value,
    },
}

impl Action {
    /// The `type` literal, which names the operation in every error.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SetAppearance { .. } => "setAppearance",
            Self::SetTextSize { .. } => "setTextSize",
            Self::SetToggle { .. } => "setToggle",
            Self::SetLiquidGlass { .. } => "setLiquidGlass",
            Self::SetColorFilter { .. } => "setColorFilter",
            Self::SetOrientation { .. } => "setOrientation",
            Self::SetLocation { .. } => "setLocation",
            Self::ClearLocation => "clearLocation",
            Self::SetPermission { .. } => "setPermission",
            Self::OpenUrl { .. } => "openUrl",
            Self::LaunchApp { .. } => "launchApp",
            Self::TerminateApp { .. } => "terminateApp",
            Self::Shake => "shake",
            Self::SendPush { .. } => "sendPush",
        }
    }
}

/// `DeviceActionInput`: a device target plus one of the fifteen actions.
pub struct ActionInput {
    pub host_id: Option<String>,
    pub device_id: String,
    pub action: Action,
}

const APPEARANCES: &[&str] = &["light", "dark"];
const TEXT_SIZES: &[&str] = &["small", "default", "large", "extra-large"];
const TOGGLES: &[&str] = &[
    "reduceMotion",
    "increaseContrast",
    "reduceTransparency",
    "showBorders",
    "voiceOver",
    "networkEnabled",
];
const COLOR_FILTERS: &[&str] = &["none", "grayscale", "red-green", "green-red", "blue-yellow"];
const ORIENTATIONS: &[&str] = &[
    "portrait",
    "landscape_left",
    "portrait_upside_down",
    "landscape_right",
];
const PERMISSIONS: &[&str] = &[
    "camera",
    "microphone",
    "photos",
    "contacts",
    "calendar",
    "reminders",
    "location",
    "notifications",
    "motion",
    "media-library",
    "faceid",
];
const DECISIONS: &[&str] = &["grant", "revoke", "reset"];
const ACTION_TYPES: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setLiquidGlass",
    "setColorFilter",
    "setOrientation",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
    "shake",
    "sendPush",
];

pub fn action(payload: &Value) -> Decoded<ActionInput> {
    let map = object(payload, "payload")?;
    let kind = required(map, "", "type", |value, path| {
        literal(value, path, ACTION_TYPES)
    })?;
    let app_id = |map: &Map<String, Value>| required(map, "", "appId", trimmed);
    let action = match kind {
        "setAppearance" => Action::SetAppearance {
            value: required(map, "", "value", |value, path| {
                literal(value, path, APPEARANCES).map(str::to_owned)
            })?,
        },
        "setTextSize" => Action::SetTextSize {
            value: required(map, "", "value", |value, path| {
                literal(value, path, TEXT_SIZES).map(str::to_owned)
            })?,
        },
        "setToggle" => Action::SetToggle {
            setting: required(map, "", "setting", |value, path| {
                literal(value, path, TOGGLES).map(str::to_owned)
            })?,
            value: required(map, "", "value", boolean)?,
        },
        "setLiquidGlass" => Action::SetLiquidGlass {
            value: required(map, "", "value", |value, path| {
                literal(value, path, &["clear", "tinted"]).map(str::to_owned)
            })?,
        },
        "setColorFilter" => Action::SetColorFilter {
            value: required(map, "", "value", |value, path| {
                literal(value, path, COLOR_FILTERS).map(str::to_owned)
            })?,
        },
        "setOrientation" => Action::SetOrientation {
            value: required(map, "", "value", |value, path| {
                literal(value, path, ORIENTATIONS).map(str::to_owned)
            })?,
        },
        "setLocation" => Action::SetLocation {
            latitude: required(map, "", "latitude", |value, path| {
                number_between(value, path, -90.0, 90.0)
            })?,
            longitude: required(map, "", "longitude", |value, path| {
                number_between(value, path, -180.0, 180.0)
            })?,
        },
        "clearLocation" => Action::ClearLocation,
        "setPermission" => Action::SetPermission {
            app_id: app_id(map)?,
            permission: required(map, "", "permission", |value, path| {
                literal(value, path, PERMISSIONS).map(str::to_owned)
            })?,
            decision: required(map, "", "decision", |value, path| {
                literal(value, path, DECISIONS).map(str::to_owned)
            })?,
        },
        "openUrl" => Action::OpenUrl {
            url: required(map, "", "url", trimmed)?,
        },
        "launchApp" => Action::LaunchApp {
            app_id: app_id(map)?,
        },
        "terminateApp" => Action::TerminateApp {
            app_id: app_id(map)?,
        },
        "shake" => Action::Shake,
        _ => Action::SendPush {
            app_id: app_id(map)?,
            payload: required(map, "", "payload", |value, path| match value {
                Value::String(_) | Value::Object(_) => Ok(value.clone()),
                _ => invalid(path, "a string or an object"),
            })?,
        },
    };
    Ok(ActionInput {
        host_id: optional(map, "", "hostId", host_id)?,
        device_id: required(map, "", "deviceId", device_id)?,
        action,
    })
}

/// `containsSecretReference`: whether a reference appears anywhere in the
/// payload, which raises what `device.easAccount` and `device.simlockIdentity`
/// require.
pub fn contains_secret_reference(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let is_reference = map.len() == 2
                && map
                    .get("provider")
                    .and_then(Value::as_str)
                    .is_some_and(|provider| {
                        secret_provider(&Value::String(provider.to_owned()), "provider").is_ok()
                    })
                && map
                    .get("reference")
                    .and_then(Value::as_str)
                    .is_some_and(|reference| {
                        secret_reference_path(&Value::String(reference.to_owned()), "reference")
                            .is_ok()
                    });
            is_reference || map.values().any(contains_secret_reference)
        }
        Value::Array(items) => items.iter().any(contains_secret_reference),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_saved_host_without_a_kind_still_decodes() {
        let host = test_host(&json!({
            "id": "studio",
            "label": " Studio Mac ",
            "target": "mac.local",
        }))
        .expect("the host decodes");
        assert_eq!(host.label, "Studio Mac");
        assert!(host.port.is_none());
    }

    #[test]
    fn the_local_host_id_is_reserved() {
        let error = test_host(&json!({"id": "local", "label": "x", "target": "h"}))
            .expect_err("local is refused");
        assert!(error.0.contains("reserved"));
    }

    #[test]
    fn a_target_may_not_start_with_a_flag() {
        assert!(test_host(&json!({"id": "a", "label": "x", "target": "-oProxy=y"})).is_err());
        assert!(test_host(&json!({"id": "a", "label": "x", "target": "a b"})).is_err());
    }

    #[test]
    fn open_defaults_to_booting() {
        let input = open(&json!({"threadId": "t1", "deviceId": "d1", "platform": "ios"}))
            .expect("the input decodes");
        assert!(input.boot);
        assert!(input.host_id.is_none());
    }

    #[test]
    fn a_secret_value_is_a_string_or_a_reference() {
        assert_eq!(
            secret_value(&json!(" token "), "t").unwrap(),
            SecretValue::Literal("token".to_owned())
        );
        assert_eq!(
            secret_value(&json!({"provider": "op", "reference": "op://a/b"}), "t").unwrap(),
            SecretValue::Reference {
                provider: "op".to_owned(),
                reference: "op://a/b".to_owned()
            }
        );
        assert!(secret_value(&json!(7), "t").is_err());
    }

    #[test]
    fn a_reference_anywhere_in_the_payload_is_found() {
        assert!(contains_secret_reference(
            &json!({"accessToken": {"provider": "op", "reference": "op://a/b"}})
        ));
        assert!(!contains_secret_reference(&json!({"accessToken": "token"})));
        // A struct with the right keys but a blank reference is not one.
        assert!(!contains_secret_reference(
            &json!({"provider": "op", "reference": ""})
        ));
    }

    #[test]
    fn every_action_type_decodes() {
        for payload in [
            json!({"deviceId": "d", "type": "setAppearance", "value": "dark"}),
            json!({"deviceId": "d", "type": "setTextSize", "value": "extra-large"}),
            json!({"deviceId": "d", "type": "setToggle", "setting": "voiceOver", "value": true}),
            json!({"deviceId": "d", "type": "setLiquidGlass", "value": "tinted"}),
            json!({"deviceId": "d", "type": "setColorFilter", "value": "grayscale"}),
            json!({"deviceId": "d", "type": "setOrientation", "value": "landscape_left"}),
            json!({"deviceId": "d", "type": "setLocation", "latitude": 1.5, "longitude": -2.5}),
            json!({"deviceId": "d", "type": "clearLocation"}),
            json!({"deviceId": "d", "type": "setPermission", "appId": "a", "permission": "camera", "decision": "grant"}),
            json!({"deviceId": "d", "type": "openUrl", "url": "https://x"}),
            json!({"deviceId": "d", "type": "launchApp", "appId": "a"}),
            json!({"deviceId": "d", "type": "terminateApp", "appId": "a"}),
            json!({"deviceId": "d", "type": "shake"}),
            json!({"deviceId": "d", "type": "sendPush", "appId": "a", "payload": "hi"}),
        ] {
            action(&payload).expect("the action decodes");
        }
    }

    #[test]
    fn a_latitude_outside_the_globe_is_refused() {
        assert!(
            action(
                &json!({"deviceId": "d", "type": "setLocation", "latitude": 91, "longitude": 0})
            )
            .is_err()
        );
    }

    #[test]
    fn an_unknown_toggle_is_refused_before_the_platform_decides() {
        assert!(
            action(
                &json!({"deviceId": "d", "type": "setToggle", "setting": "nope", "value": true})
            )
            .is_err()
        );
    }
}
