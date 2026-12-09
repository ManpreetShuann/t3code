//! Explicit policy failures for optional stock startup features not provided by
//! the authenticated generated fixture. Never scans listeners, runs a CLI,
//! opens a task store, or reads archive data.

use serde::Deserialize;
use serde_json::{Map, Value, json};

const MAX_FRAME: usize = 4096;
const MAX_WIRE_ID: u64 = (1 << 53) - 1;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "subscribeDiscoveredLocalServers")]
    LocalServers,
    #[serde(rename = "scheduledTasks.subscribe")]
    ScheduledTasks,
    #[serde(rename = "server.discoverSourceControl")]
    SourceControl,
    #[serde(rename = "orchestration.getArchivedShellSnapshot")]
    ArchivedShell,
}

/// Deliberately admits only the exact empty payload produced by the stock
/// startup path. In particular, even an empty configuredUrls field is outside
/// the observed request shape; no caller-supplied URL is parsed or used.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedOptionalStartupRequest {
    #[serde(rename = "_tag")]
    _kind: Kind,
    id: Value,
    #[serde(rename = "tag")]
    method: Method,
    payload: Map<String, Value>,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace: Option<String>,
    #[serde(rename = "spanId")]
    _span: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl GeneratedOptionalStartupRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_FRAME {
            return None;
        }
        let request: Self = serde_json::from_str(raw).ok()?;
        let valid_id = request.id.as_str().is_some_and(|text| {
            !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
        }) || request
            .id
            .as_i64()
            .is_some_and(|id| id.unsigned_abs() <= MAX_WIRE_ID);
        (valid_id && request.payload.is_empty()).then_some(request)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    /// Caller must prove the owning live generated fixture and reject an
    /// already-active request ID. This immediately terminates unary and stream
    /// requests without falsely claiming an empty stream snapshot.
    pub(in crate::auth) fn unavailable_exit(&self) -> Value {
        let error = match self.method {
            Method::LocalServers => json!({
                "_tag": "EnvironmentAuthorizationError",
                "requiredScope": "orchestration:read",
                "message": "Host listener discovery is not permitted by this generated fixture."
            }),
            Method::SourceControl => json!({
                "_tag": "EnvironmentAuthorizationError",
                "requiredScope": "orchestration:read",
                "message": "Host source-control discovery is not permitted by this generated fixture."
            }),
            Method::ScheduledTasks => json!({
                "_tag": "ScheduledTaskError",
                "message": "This generated fixture does not provide a scheduled-task store."
            }),
            Method::ArchivedShell => json!({
                "_tag": "OrchestrationV2GetShellSnapshotError",
                "message": "Archived shell snapshots are not available in this generated fixture."
            }),
        };
        super::failure(self.id(), error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(tag: &str) -> Value {
        json!({"_tag":"Request","id":13,"tag":tag,"payload":{},"headers":[],
           "traceId":"f2b88998ed20ecb3d6ccb20e7f57ea4f","spanId":"ee854dc694e0aafd","sampled":true})
    }

    #[test]
    fn generated_optional_startup_uses_exact_method_error_codecs() {
        for (method, error, host_denial) in [
            (
                "subscribeDiscoveredLocalServers",
                "EnvironmentAuthorizationError",
                true,
            ),
            (
                "server.discoverSourceControl",
                "EnvironmentAuthorizationError",
                true,
            ),
            ("scheduledTasks.subscribe", "ScheduledTaskError", false),
            (
                "orchestration.getArchivedShellSnapshot",
                "OrchestrationV2GetShellSnapshotError",
                false,
            ),
        ] {
            let r = GeneratedOptionalStartupRequest::decode(&frame(method).to_string()).unwrap();
            assert_eq!(r.id(), &json!(13));
            let reply = r.unavailable_exit();
            assert_eq!(reply["_tag"], "Exit");
            assert_eq!(reply["requestId"], 13);
            assert_eq!(reply["exit"]["_tag"], "Failure");
            assert_eq!(reply["exit"]["cause"][0]["_tag"], "Fail");
            let detail = &reply["exit"]["cause"][0]["error"];
            assert_eq!(detail["_tag"], error);
            assert!(
                detail["message"]
                    .as_str()
                    .unwrap()
                    .contains("generated fixture")
            );
            assert_eq!(
                detail["requiredScope"].as_str(),
                host_denial.then_some("orchestration:read")
            );
        }
    }

    #[test]
    fn generated_optional_startup_rejects_other_operations_and_probe_arguments() {
        let method = "subscribeDiscoveredLocalServers";
        for payload in [
            json!({"configuredUrls":[]}),
            json!({"configuredUrls":["https://invalid.example"]}),
            json!({"extra":true}),
            Value::Null,
            json!([]),
        ] {
            let mut v = frame(method);
            v["payload"] = payload;
            assert!(GeneratedOptionalStartupRequest::decode(&v.to_string()).is_none());
        }
        for id in [json!(1_u64 << 53), json!(""), json!("bad\n"), json!(true)] {
            let mut v = frame(method);
            v["id"] = id;
            assert!(GeneratedOptionalStartupRequest::decode(&v.to_string()).is_none());
        }
        for tag in [
            "scheduledTasks.upsert",
            "server.refreshProviders",
            "orchestration.getShellSnapshot",
        ] {
            assert!(GeneratedOptionalStartupRequest::decode(&frame(tag).to_string()).is_none());
        }
        let mut v = frame(method);
        v["headers"] = json!([["k", "x".repeat(MAX_FRAME)]]);
        assert!(GeneratedOptionalStartupRequest::decode(&v.to_string()).is_none());
    }
}
