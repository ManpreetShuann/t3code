//! Typed refusal for an exact original browser workspace refresh on the local
//! synthetic fixture. No scan, provider process, or state change is performed.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{ConfigFixture, valid_request_id};

const MAX_FRAME_BYTES: usize = 8 * 1024;
const MAX_INSTANCE_BYTES: usize = 128;
const MAX_CWD_BYTES: usize = 4096;

#[derive(Deserialize)]
enum Kind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "server.refreshProviders")]
    WorkspaceRefresh,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payload {
    instance_id: String,
    cwd: String,
    workspace_snapshots_on_demand: bool,
    usage_limits_command: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::auth) struct GeneratedProviderRefreshRequest {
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

impl GeneratedProviderRefreshRequest {
    pub(in crate::auth) fn decode(raw: &str) -> Option<Self> {
        if raw.len() > MAX_FRAME_BYTES {
            return None;
        }
        let frame: Self = serde_json::from_str(raw).ok()?;
        let payload = &frame.payload;
        (valid_request_id(&frame.id)
            && bounded_field(&payload.instance_id, MAX_INSTANCE_BYTES)
            && bounded_field(&payload.cwd, MAX_CWD_BYTES)
            && payload.workspace_snapshots_on_demand
            && payload.usage_limits_command)
            .then_some(frame)
    }

    pub(in crate::auth) fn id(&self) -> &Value {
        &self.id
    }

    /// Requires an authenticated fixture socket and an unused active request ID.
    pub(in crate::auth) fn exit(&self, config: &ConfigFixture) -> Option<Value> {
        let registration = config.catalog.as_ref()?;
        let (alive, _) = registration.binding.get()?;
        let _driver = alive.upgrade()?;
        self.unavailable_exit(config.workspace(), &registration.instance)
    }

    fn unavailable_exit(&self, workspace: &str, instance: &str) -> Option<Value> {
        (self.payload.cwd == workspace && self.payload.instance_id == instance).then(|| {
            super::super::failure(
                self.id(),
                json!({
                    "_tag": "ProviderSetupError",
                    "instanceId": instance,
                    "operation": "refresh-workspace-snapshot",
                    "detail": "Workspace discovery is unavailable in this generated provider fixture."
                }),
            )
        })
    }
}

fn bounded_field(field: &str, limit: usize) -> bool {
    !field.is_empty()
        && field.len() <= limit
        && field.trim() == field
        && !field.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKSPACE: &str = "/tmp/t3-dormant-shell-only/workspace";
    const INSTANCE: &str = "dormant-shell-scratch";

    fn frame() -> Value {
        json!({
            "_tag": "Request",
            "id": 14,
            "tag": "server.refreshProviders",
            "payload": {
                "instanceId": INSTANCE,
                "cwd": WORKSPACE,
                "workspaceSnapshotsOnDemand": true,
                "usageLimitsCommand": true
            },
            "headers": [],
            "traceId": "ef4f2756dd1a387375f47ad5e0a42d7c",
            "spanId": "7928fa18044290ce",
            "sampled": true
        })
    }

    #[test]
    fn generated_provider_refresh_reports_typed_failure_only_for_exact_scope() {
        let request = GeneratedProviderRefreshRequest::decode(&frame().to_string()).unwrap();
        assert_eq!(request.id(), &json!(14));
        assert!(request.unavailable_exit("/tmp/other", INSTANCE).is_none());
        assert!(request.unavailable_exit(WORKSPACE, "other").is_none());
        let response = request.unavailable_exit(WORKSPACE, INSTANCE).unwrap();
        assert_eq!(response["requestId"], 14);
        assert_eq!(response["exit"]["_tag"], "Failure");
        assert_eq!(response["exit"]["cause"][0]["_tag"], "Fail");
        assert_eq!(
            response["exit"]["cause"][0]["error"]["_tag"],
            "ProviderSetupError"
        );
        assert_eq!(
            response["exit"]["cause"][0]["error"]["instanceId"],
            INSTANCE
        );
        assert_eq!(
            response["exit"]["cause"][0]["error"]["operation"],
            "refresh-workspace-snapshot"
        );
        assert!(response["exit"].get("value").is_none());
    }

    #[test]
    fn generated_provider_refresh_declines_explicit_discovery_and_unbounded_wire() {
        for forbidden in [
            "fresh",
            "reloadSecrets",
            "refreshModels",
            "modelCatalogOnly",
            "omitProviders",
            "limitsOnly",
            "providerCatalogsOnDemand",
            "machineCatalog",
        ] {
            let mut input = frame();
            input["payload"][forbidden] = json!(true);
            assert!(GeneratedProviderRefreshRequest::decode(&input.to_string()).is_none());
        }
        let mut input = frame();
        input["payload"]["workspaceSnapshotsOnDemand"] = json!(false);
        assert!(GeneratedProviderRefreshRequest::decode(&input.to_string()).is_none());
        let mut input = frame();
        input["payload"]["cwd"] = json!("");
        assert!(GeneratedProviderRefreshRequest::decode(&input.to_string()).is_none());
        let mut input = frame();
        input["id"] = json!(9_007_199_254_740_992_i64);
        assert!(GeneratedProviderRefreshRequest::decode(&input.to_string()).is_none());
        let mut input = frame();
        input["payload"]["cwd"] = json!("x".repeat(MAX_FRAME_BYTES));
        assert!(GeneratedProviderRefreshRequest::decode(&input.to_string()).is_none());
    }
}
