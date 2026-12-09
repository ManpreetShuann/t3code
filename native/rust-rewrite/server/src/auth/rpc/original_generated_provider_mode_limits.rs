//! Honest no-folder-overrides response for the running in-process provider.
//! Only a matching generated workspace and registered live instance qualify.
//! No provider calls, filesystem access, or inferred production capabilities.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{ConfigFixture, valid_request_id};

const MAX_FRAME: usize = 8 * 1024;
const MAX_WORKSPACE: usize = 4096;
const MAX_INSTANCE: usize = 128;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "server.getProviderRuntimeModeLimits")]
    RuntimeModeLimits,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    instance_id: String,
    cwd: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedModeLimitsRequest {
    #[serde(rename = "_tag")]
    _kind: Kind,
    id: Value,
    #[serde(rename = "tag")]
    _method: Method,
    payload: Payload,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl GeneratedModeLimitsRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_FRAME {
            return None;
        }
        let request: Self = serde_json::from_str(raw).ok()?;
        (valid_request_id(&request.id)
            && valid_field(&request.payload.cwd, MAX_WORKSPACE)
            && valid_field(&request.payload.instance_id, MAX_INSTANCE))
        .then_some(request)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    /// Caller must first enforce live authenticated socket and unique active ID.
    pub(in crate::auth) fn exit(&self, fixture: &ConfigFixture) -> Option<Value> {
        let registration = fixture.catalog.as_ref()?;
        // Keep the actual live-driver witness alive through response construction.
        let (alive, _) = registration.binding.get()?;
        let _driver = alive.upgrade()?;
        self.exact_scope_exit(fixture.workspace(), &registration.instance)
    }

    fn exact_scope_exit(&self, workspace: &str, instance: &str) -> Option<Value> {
        if self.payload.cwd != workspace || self.payload.instance_id != instance {
            return None;
        }
        // Like the pinned ProviderRegistry, a driver without the optional
        // cwd override callback yields no per-folder restrictions. This is
        // not the separate list of modes the driver supports.
        Some(super::super::success(self.id(), json!({"limits": []})))
    }
}

fn valid_field(field: &str, max: usize) -> bool {
    !field.is_empty()
        && field.len() <= max
        && field.trim() == field
        && !field.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet() -> Value {
        json!({
            "_tag": "Request",
            "id": 12,
            "tag": "server.getProviderRuntimeModeLimits",
            "payload": {
                "instanceId": "dormant-shell-scratch",
                "cwd": "/tmp/t3-dormant-shell-test/workspace"
            },
            "traceId": "f2b88998ed20ecb3d6ccb20e7f57ea4f",
            "spanId": "ee854dc694e0aafd",
            "sampled": true,
            "headers": []
        })
    }

    #[test]
    fn generated_provider_mode_limits_matches_pinned_socket_and_exact_scope() {
        let req = GeneratedModeLimitsRequest::decode(&packet().to_string()).unwrap();
        assert_eq!(req.id(), &json!(12));
        assert_eq!(
            req.exact_scope_exit(
                "/tmp/t3-dormant-shell-test/workspace",
                "dormant-shell-scratch"
            ),
            Some(super::super::super::success(
                req.id(),
                json!({"limits": []})
            ))
        );
        assert!(
            req.exact_scope_exit("/tmp/foreign/workspace", "dormant-shell-scratch")
                .is_none()
        );
        assert!(
            req.exact_scope_exit("/tmp/t3-dormant-shell-test/workspace", "another-instance")
                .is_none()
        );
    }

    #[test]
    fn generated_provider_mode_limits_rejects_wrong_envelopes_and_fields() {
        for (field, value) in [
            ("id", json!(1u64 << 53)),
            ("_tag", json!("Ping")),
            ("tag", json!("server.refreshProviders")),
            (
                "payload",
                json!({"cwd":"/tmp/workspace", "instanceId":"x", "run": true}),
            ),
            (
                "payload",
                json!({"cwd":"/tmp/workspace ", "instanceId":"x"}),
            ),
            (
                "payload",
                json!({"cwd":"/tmp/workspace", "instanceId":"x\n"}),
            ),
            ("payload", json!({"instanceId":"x"})),
            (
                "payload",
                json!({"cwd": "x".repeat(MAX_FRAME), "instanceId":"x"}),
            ),
        ] {
            let mut bad = packet();
            bad[field] = value;
            assert!(
                GeneratedModeLimitsRequest::decode(&bad.to_string()).is_none(),
                "{field}"
            );
        }
    }
}
