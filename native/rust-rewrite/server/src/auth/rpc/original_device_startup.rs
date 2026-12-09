//! The pinned device-state stream for an already authenticated disposable
//! local fixture. This fixture never creates a device service, host, session,
//! or device-hub route; its disabled state is immutable for its lifetime.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_REQUEST_BYTES: usize = 4 * 1024;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "subscribeDeviceState")]
    Subscribe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "_tag")]
    _kind: Kind,
    #[serde(rename = "tag")]
    _method: Method,
    id: Value,
    payload: Value,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

/// Pinned WsSubscribeDeviceStateRpc takes exactly an empty object and the
/// same effect envelope as other startup methods. The lane owns authorization.
pub(in crate::auth) fn decode_device_request(raw: &str) -> Option<Value> {
    if raw.len() > MAX_REQUEST_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    let frame: Request = serde_json::from_str(raw).ok()?;
    if !frame
        .payload
        .as_object()
        .is_some_and(|payload| payload.is_empty())
    {
        return None;
    }
    let valid_id = frame.id.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || frame
        .id
        .as_i64()
        .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_ID);
    valid_id.then_some(frame.id)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DisabledDeviceState {
    supports_host_retry: bool,
    supports_tool_update: bool,
    supports_tool_inspection: bool,
    supports_eas_hosts: bool,
    supports_simlock_hosts: bool,
    hosts: [Value; 0],
    eas_hosts: [Value; 0],
    simlock_hosts: [Value; 0],
    host_status: &'static str,
    host_statuses: serde_json::Map<String, Value>,
    devices: [Value; 0],
    sessions: [Value; 0],
    onboarding_completed: bool,
    agent_access_enabled: bool,
    hub_base_path: &'static str,
    revision: u8,
}

impl DisabledDeviceState {
    fn disposable_fixture() -> Self {
        Self {
            supports_host_retry: false,
            supports_tool_update: false,
            supports_tool_inspection: false,
            supports_eas_hosts: false,
            supports_simlock_hosts: false,
            hosts: [],
            eas_hosts: [],
            simlock_hosts: [],
            host_status: "disabled",
            host_statuses: serde_json::Map::new(),
            devices: [],
            sessions: [],
            onboarding_completed: false,
            agent_access_enabled: false,
            // The pinned shape requires a path even while disabled. This is
            // its conventional identifier, not a capability or a mounted route.
            hub_base_path: "/api/device-hub",
            revision: 0,
        }
    }
}

/// One dormant stream per connection, retained until interrupt/connection
/// close. ACK consumes the initial chunk, not the subscription.
pub(in crate::auth) struct DisabledDeviceSubscription {
    id: Value,
}

impl DisabledDeviceSubscription {
    pub(in crate::auth) fn start(id: Value) -> (Self, Value) {
        let reply = super::chunk(&id, vec![json!(DisabledDeviceState::disposable_fixture())]);
        (Self { id }, reply)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    pub(in crate::auth) fn ack(&self, id: &Value) -> bool {
        self.id() == id
    }

    /// The caller removes this stream after sending its interruption exit.
    pub(in crate::auth) fn interrupt(&self, id: &Value) -> Option<Value> {
        (self.id() == id).then(|| {
            json!({"_tag":"Exit","requestId":id,
                   "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_device_startup_is_an_exact_bounded_request() {
        let raw = r#"{"_tag":"Request","id":"device","tag":"subscribeDeviceState","headers":[],"payload":{}}"#;
        assert_eq!(decode_device_request(raw), Some(json!("device")));
        for invalid in [
            raw.replace("subscribeDeviceState", "device.list"),
            raw.replace(r#""device""#, "9007199254740992"),
            raw.replace(r#""device""#, r#""\n""#),
            raw.replace("{}", r#"{"hostId":"foreign"}"#),
            raw.replace("{}", "null"),
            raw.replace("{}", "[]"),
            raw.replace("{}", r#"{}, "payload": {}"#),
            format!("{}{raw}", " ".repeat(MAX_REQUEST_BYTES)),
        ] {
            assert!(decode_device_request(&invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn device_startup_chunk_has_only_disabled_local_state_and_acks_keep_it_open() {
        let id = json!("device");
        let (stream, chunk) = DisabledDeviceSubscription::start(id.clone());
        assert_eq!(
            chunk,
            json!({"_tag":"Chunk","requestId":"device","values":[{
                "supportsHostRetry":false,"supportsToolUpdate":false,
                "supportsToolInspection":false,"supportsEasHosts":false,"supportsSimlockHosts":false,
                "hosts":[],"easHosts":[],"simlockHosts":[],"hostStatus":"disabled","hostStatuses":{},
                "devices":[],"sessions":[],"onboardingCompleted":false,"agentAccessEnabled":false,
                "hubBasePath":"/api/device-hub","revision":0
            }]})
        );
        assert_eq!(stream.id(), &id);
        assert!(!stream.ack(&json!("other")));
        assert!(stream.ack(&id));
        assert!(stream.interrupt(&json!(1)).is_none());
        assert_eq!(
            stream.interrupt(&id).unwrap(),
            json!({"_tag":"Exit","requestId":"device","exit":{
                "_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]
            }})
        );
    }
}
