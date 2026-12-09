//! Local-only effect RPC for the original browser's activity heartbeat. The
//! authorized fixture socket owns these leases, so disconnect drops them all.
//! Reports never start background work or authorize resource access.

use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

const MAX_REQUEST_BYTES: usize = 4 * 1024;
const MAX_SAFE_ID: u64 = (1 << 53) - 1;
const MAX_LEASES: usize = 16;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "server.reportClientActivity")]
    Report,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct ClientActivityRequest {
    #[serde(rename = "_tag")]
    _kind: Kind,
    #[serde(rename = "tag")]
    _method: Method,
    id: Value,
    payload: Report,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl ClientActivityRequest {
    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }
}

fn optional_key<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ClientKind {
    Web,
    DesktopRenderer,
    Mobile,
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum AppState {
    Active,
    Inactive,
    Background,
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum BackgroundBoolean {
    True,
    False,
    Unknown,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum Scope {
    ServerConfig {},
    ProviderStatus {
        #[serde(default, rename = "instanceId", deserialize_with = "optional_key")]
        instance_id: Option<String>,
    },
    VcsStatus {
        cwd: String,
    },
    GitRefs {
        cwd: String,
    },
    Diagnostics {},
    Thread {
        #[serde(rename = "threadId")]
        thread_id: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    #[serde(default, rename = "environmentId", deserialize_with = "optional_key")]
    environment_id: Option<String>,
    #[serde(rename = "clientId")]
    client_id: String,
    #[serde(rename = "clientKind")]
    _client_kind: ClientKind,
    #[serde(rename = "visible")]
    _visible: bool,
    #[serde(rename = "focused")]
    _focused: bool,
    #[serde(rename = "recentlyInteracted")]
    _recently_interacted: bool,
    #[serde(default, rename = "appState", deserialize_with = "optional_key")]
    _app_state: Option<AppState>,
    #[serde(default, rename = "lowPowerMode", deserialize_with = "optional_key")]
    _low_power_mode: Option<BackgroundBoolean>,
    scopes: Vec<Scope>,
    #[serde(default, rename = "ttlMs", deserialize_with = "optional_key")]
    ttl_ms: Option<f64>,
    #[serde(rename = "observedAt")]
    observed_at: String,
}

pub(in crate::auth) fn decode_client_activity_request(raw: &str) -> Option<ClientActivityRequest> {
    if raw.len() > MAX_REQUEST_BYTES || !raw.trim_start().starts_with('{') {
        return None;
    }
    let mut frame: ClientActivityRequest = serde_json::from_str(raw).ok()?;
    let valid_id = frame.id().as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || frame
        .id()
        .as_i64()
        .is_some_and(|id| id.unsigned_abs() <= MAX_SAFE_ID);
    let client_id = frame
        .payload
        .client_id
        .trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
    if !valid_id
        || client_id.is_empty()
        || client_id.encode_utf16().count() > 128
        || client_id.chars().any(char::is_control)
        || frame.payload.scopes.len() > 64
        || frame.payload.observed_at.len() > 64
        || frame
            .payload
            .observed_at
            .parse::<jiff::Timestamp>()
            .is_err()
        || frame.payload.ttl_ms.is_some_and(|ms| !ms.is_finite())
    {
        return None;
    }
    frame.payload.client_id = client_id.to_owned();
    Some(frame)
}

struct Lease {
    report: Report,
    expires_at: Instant,
}

/// A separate bounded store per authorized wire, not the ordinary server
/// background-policy registry. The stored reports have no side effects.
#[derive(Default)]
pub(in crate::auth) struct ClientActivityLeases {
    leases: Vec<Lease>,
}

impl ClientActivityLeases {
    /// Identifiers come from the already authenticated, disposable lane.
    /// No supplied scope path is opened or used as an access grant.
    pub(in crate::auth) fn report(
        &mut self,
        request: ClientActivityRequest,
        environment_id: &str,
        instance_id: Option<&str>,
        workspace: Option<&str>,
        thread_id: Option<&str>,
        now: Instant,
    ) -> Option<Value> {
        let ClientActivityRequest { id, payload, .. } = request;
        if payload
            .environment_id
            .as_deref()
            .is_some_and(|id| id != environment_id)
            || !payload.scopes.iter().all(|scope| match scope {
                Scope::ServerConfig {} | Scope::Diagnostics {} => true,
                Scope::ProviderStatus { instance_id: None } => true,
                Scope::ProviderStatus {
                    instance_id: Some(id),
                } => Some(id.as_str()) == instance_id,
                Scope::VcsStatus { cwd } | Scope::GitRefs { cwd } => {
                    Some(cwd.as_str()) == workspace
                }
                Scope::Thread { thread_id: id } => Some(id.as_str()) == thread_id,
            })
        {
            return None;
        }
        let ttl = Duration::from_secs_f64(
            payload.ttl_ms.unwrap_or(45_000.0).clamp(1_000.0, 120_000.0) / 1_000.0,
        );
        let expires_at = now.checked_add(ttl)?;
        self.leases
            .retain(|lease| lease.expires_at > now && lease.report.client_id != payload.client_id);
        if self.leases.len() >= MAX_LEASES {
            self.leases.remove(0);
        }
        self.leases.push(Lease {
            report: payload,
            expires_at,
        });
        Some(super::success(&id, Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn wire(client: &str) -> Value {
        json!({
            "_tag":"Request","tag":"server.reportClientActivity","id":"report","headers":[],
            "payload":{"environmentId":"environment","clientId":client,"clientKind":"web",
                "visible":true,"focused":false,"recentlyInteracted":true,"appState":"active",
                "observedAt":"2026-12-09T00:00:00.000Z","scopes":[{"type":"provider-status"}]}
        })
    }

    fn request(client: &str) -> ClientActivityRequest {
        decode_client_activity_request(&wire(client).to_string()).unwrap()
    }

    #[test]
    fn client_activity_decodes_only_a_bounded_pinned_request() {
        assert_eq!(request(" browser ").payload.client_id, "browser");
        for (field, value) in [
            ("clientKind", json!("bad")),
            ("visible", json!("true")),
            ("clientId", json!(" ")),
            ("observedAt", json!("bad timestamp")),
            ("appState", Value::Null),
            ("ttlMs", json!("1000")),
            ("scopes", json!([{"type":"thread"}])),
            (
                "scopes",
                json!([{"type":"server-config","threadId":"foreign"}]),
            ),
        ] {
            let mut frame = wire("browser");
            frame["payload"][field] = value;
            assert!(
                decode_client_activity_request(&frame.to_string()).is_none(),
                "{field}"
            );
        }
        assert!(
            decode_client_activity_request(&format!(
                "{}{}",
                " ".repeat(MAX_REQUEST_BYTES),
                wire("browser")
            ))
            .is_none()
        );
    }

    #[test]
    fn client_activity_receives_void_only_after_a_real_socket_scoped_lease() {
        let mut leases = ClientActivityLeases::default();
        let now = Instant::now();
        let mut frame = wire("browser");
        frame["payload"]["scopes"] = json!([{"type":"vcs-status","cwd":"/foreign"}]);
        let bad = decode_client_activity_request(&frame.to_string()).unwrap();
        assert!(
            leases
                .report(
                    bad,
                    "environment",
                    Some("model"),
                    Some("/owned"),
                    Some("thread"),
                    now
                )
                .is_none()
        );
        assert!(
            leases
                .report(request("other"), "other-environment", None, None, None, now)
                .is_none()
        );
        assert!(leases.leases.is_empty());
        let reply = leases.report(request("browser"), "environment", None, None, None, now);
        assert_eq!(
            reply,
            Some(
                json!({"_tag":"Exit","requestId":"report","exit":{"_tag":"Success","value":null}})
            )
        );
        assert_eq!(leases.leases[0].expires_at, now + Duration::from_secs(45));
        for index in 0..MAX_LEASES {
            let frame = request(&format!("client-{index}"));
            assert!(
                leases
                    .report(frame, "environment", None, None, None, now)
                    .is_some()
            );
        }
        assert_eq!(leases.leases.len(), MAX_LEASES);
        assert_eq!(leases.leases[0].report.client_id, "client-0");
        let later = now + Duration::from_secs(45);
        let mut short = request("new");
        short.payload.ttl_ms = Some(5.0);
        assert!(
            leases
                .report(short, "environment", None, None, None, later)
                .is_some()
        );
        assert_eq!(leases.leases.len(), 1);
        assert_eq!(leases.leases[0].expires_at, later + Duration::from_secs(1));
        let mut long = request("new");
        long.payload.ttl_ms = Some(150_000.0);
        assert!(
            leases
                .report(long, "environment", None, None, None, later)
                .is_some()
        );
        assert_eq!(leases.leases.len(), 1);
        assert_eq!(
            leases.leases[0].expires_at,
            later + Duration::from_secs(120)
        );
    }
}
