//! The `device.*` methods and `subscribeDeviceState`.
//!
//! apps/server/src/ws.ts wires each tag to `DeviceService`; the scopes are the
//! ones `apps/server/src/auth/RpcAuthorization.ts` requires, including the two
//! it raises when a payload carries a secret reference.

mod actions;
mod decode;
mod eas;
mod errors;
mod http;
mod hub;
mod local;
mod run;
mod settings;
mod simlock;
mod ssh;
mod state;
mod toolchain;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use decode::Invalid;

/// One state directory's device services. The methods below go through this,
/// and so do the two callers that are not RPC methods: the device-hub HTTP
/// route, which serves a device's screenshot, and the agent's device tools,
/// which drive a device through its agent daemon.
pub use state::Service as DeviceServices;
pub use state::existing as existing_device_services;
pub use state::shared as device_services;

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";
const SETTINGS_WRITE: &str = "settings:write";
const PROVIDERS_MANAGE: &str = "providers:manage";

/// Each owned method and the scope `requiredScopeForRpcMethod` gives it.
const METHODS: &[(&str, &str)] = &[
    ("device.configure", SETTINGS_WRITE),
    ("device.testHost", SETTINGS_WRITE),
    ("device.easAccount", SETTINGS_WRITE),
    ("device.simlockIdentity", SETTINGS_WRITE),
    ("device.list", READ),
    ("device.open", OPERATE),
    ("device.close", OPERATE),
    ("device.shutdown", OPERATE),
    ("device.detail", READ),
    ("device.action", OPERATE),
    ("subscribeDeviceState", READ),
];

/// The original rejects a payload that fails its schema in the RPC layer,
/// before any handler runs; the lane turns this tag into that defect. This one
/// stands for a schema defect rather than a contract error, so its text is the
/// whole of it and travels as `message`.
fn invalid_payload(message: &str) -> Dispatch {
    Dispatch::Failure(json!({"_tag": "DeviceInvalidPayload", "message": message}))
}

/// Every device error builds its `message` from a getter over its own fields,
/// so the original never puts that text on the wire: the RPC encodes the
/// declared fields alone and the client's own getter builds the sentence
/// again. The family carries the text on the value, as the getter is there to
/// be read, and this takes it off on the way out.
fn failure(mut error: Value) -> Dispatch {
    if let Some(fields) = error.as_object_mut() {
        fields.remove("message");
    }
    Dispatch::Failure(error)
}

/// Where the pinned device tools are installed, as `config.baseDir` is.
fn base_dir(ctx: &ServiceContext) -> PathBuf {
    ctx.state_dir.clone()
}

fn service(ctx: &ServiceContext) -> Arc<state::Service> {
    state::shared(&ctx.state_dir, &ctx.workspace_root, &base_dir(ctx))
}

/// `None` for a tag this family does not own. A payload is decoded before the
/// scope is checked, as the original's RPC server does.
pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    let (_, scope) = METHODS.iter().find(|(method, _)| *method == tag)?;
    Some(run(ctx, scope, tag, payload).await)
}

async fn run(ctx: &ServiceContext, scope: &str, tag: &str, payload: &Value) -> Dispatch {
    macro_rules! decoded {
        ($decode:expr) => {
            match $decode {
                Ok(value) => value,
                Err(Invalid(message)) => return invalid_payload(&message),
            }
        };
    }
    macro_rules! authorized {
        () => {
            if !ctx.has_scope(scope) {
                return missing_scope(scope);
            }
        };
    }
    let reply = |result: Result<Value, Value>| match result {
        Ok(value) => Dispatch::Success(value),
        Err(error) => failure(error),
    };
    match tag {
        "device.configure" => {
            let input = decoded!(decode::configure(payload));
            authorized!();
            reply(
                Box::pin(service(ctx).configure(
                    input.enabled,
                    input.agent_access_enabled,
                    input.onboarding_completed,
                ))
                .await,
            )
        }
        "device.testHost" => {
            let input = decoded!(decode::test_host(payload));
            authorized!();
            reply(
                Box::pin(service(ctx).test_host(ssh::Config {
                    id: input.id,
                    label: input.label,
                    target: input.target,
                    identity_file: input.identity_file,
                    port: input.port.and_then(|port| u16::try_from(port).ok()),
                }))
                .await,
            )
        }
        "device.easAccount" => {
            let input = decoded!(decode::eas_account(payload));
            authorized!();
            // The server sends the credential it is given to a URL the caller
            // names, as a saved setting would, so a reference also needs the
            // scope that reads secrets.
            if decode::contains_secret_reference(payload) && !ctx.has_scope(PROVIDERS_MANAGE) {
                return missing_scope(PROVIDERS_MANAGE);
            }
            reply(
                Box::pin(
                    service(ctx).eas_account(input.host_id.as_deref(), input.access_token.as_ref()),
                )
                .await,
            )
        }
        "device.simlockIdentity" => {
            let input = decoded!(decode::simlock_identity(payload));
            authorized!();
            if decode::contains_secret_reference(payload) && !ctx.has_scope(PROVIDERS_MANAGE) {
                return missing_scope(PROVIDERS_MANAGE);
            }
            reply(
                Box::pin(service(ctx).simlock_identity(
                    input.host_id.as_deref(),
                    input.gateway_url.as_deref(),
                    input.agent_token.as_ref(),
                ))
                .await,
            )
        }
        "device.list" => {
            let input = decoded!(decode::list(payload));
            authorized!();
            // Inspecting reads what is installed without starting anything.
            if input.inspect_only && input.update_tool.is_none() {
                return reply(Box::pin(service(ctx).inspect()).await);
            }
            // Installing a tool or retrying a host can start processes, so
            // either needs the operate scope on top of the read one.
            if (input.update_tool.is_some() || input.retry_host_id.is_some())
                && !ctx.has_scope(OPERATE)
            {
                return missing_scope(OPERATE);
            }
            let service = service(ctx);
            reply(match (&input.update_tool, &input.retry_host_id) {
                (Some(tool), _) => Box::pin(service.update_tool(tool)).await,
                (None, Some(host_id)) => Box::pin(service.retry_host(host_id)).await,
                (None, None) => Box::pin(service.list()).await,
            })
        }
        "device.open" => {
            let input = decoded!(decode::open(payload));
            authorized!();
            reply(Box::pin(service(ctx).open(&input, &now_iso())).await)
        }
        "device.close" => {
            let input = decoded!(decode::close(payload));
            authorized!();
            match Box::pin(service(ctx).close(&input)).await {
                Ok(()) => Dispatch::Success(Value::Null),
                Err(error) => failure(error),
            }
        }
        "device.shutdown" => {
            let input = decoded!(decode::shutdown(payload));
            authorized!();
            match Box::pin(service(ctx).shutdown(&input)).await {
                Ok(()) => Dispatch::Success(Value::Null),
                Err(error) => failure(error),
            }
        }
        "device.detail" => {
            let input = decoded!(decode::detail(payload));
            authorized!();
            reply(
                Box::pin(service(ctx).detail(
                    input.host_id.as_deref(),
                    &input.device_id,
                    &now_iso(),
                ))
                .await,
            )
        }
        "device.action" => {
            let input = decoded!(decode::action(payload));
            authorized!();
            reply(
                Box::pin(service(ctx).action(
                    input.host_id.as_deref(),
                    &input.device_id,
                    &input.action,
                    &now_iso(),
                ))
                .await,
            )
        }
        _ => {
            decoded!(decode::empty(payload));
            authorized!();
            let (initial, updates) = service(ctx).stream();
            Dispatch::Stream { initial, updates }
        }
    }
}

/// `DateTime.formatIso(DateTime.now)`, which is JavaScript's `toISOString`.
fn now_iso() -> String {
    format!("{:.3}", jiff::Timestamp::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(directory: &std::path::Path, scopes: &[&str]) -> ServiceContext {
        ServiceContext {
            state_dir: directory.to_path_buf(),
            workspace_root: directory.to_path_buf(),
            granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        }
    }

    fn failure(reply: Dispatch) -> Value {
        match reply {
            Dispatch::Failure(error) => error,
            Dispatch::Success(_) => panic!("expected a failure"),
            Dispatch::Stream { .. } => panic!("expected a failure"),
        }
    }

    fn success(reply: Dispatch) -> Value {
        match reply {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("expected a success, got {error}"),
            Dispatch::Stream { .. } => panic!("expected a success"),
        }
    }

    #[tokio::test]
    async fn an_unowned_tag_is_left_to_another_family() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), super::super::OWNER_PERMISSIONS);
        assert!(dispatch(&ctx, "files.read", &json!({})).await.is_none());
        assert!(
            dispatch(&ctx, "device.screenshot", &json!({}))
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn every_owned_tag_answers() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), super::super::OWNER_PERMISSIONS);
        for (tag, _) in METHODS {
            assert!(
                dispatch(&ctx, tag, &json!({})).await.is_some(),
                "{tag} was not answered"
            );
        }
    }

    #[tokio::test]
    async fn a_missing_scope_is_refused_before_any_work() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), &["orchestration:read"]);
        let error = failure(
            dispatch(&ctx, "device.configure", &json!({"enabled": true}))
                .await
                .expect("owned"),
        );
        assert_eq!(error["_tag"], json!("EnvironmentAuthorizationError"));
        assert_eq!(error["requiredPermission"], json!("settings:write"));
        // Nothing was written, because the scope is checked first.
        assert!(!directory.path().join("settings.json").exists());
    }

    #[tokio::test]
    async fn a_payload_is_decoded_before_the_scope_is_checked() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), &[]);
        let error = failure(
            dispatch(&ctx, "device.open", &json!({"threadId": "t1"}))
                .await
                .expect("owned"),
        );
        assert_eq!(error["_tag"], json!("DeviceInvalidPayload"));
    }

    #[tokio::test]
    async fn retrying_a_host_needs_the_operate_scope() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), &["orchestration:read"]);
        // A plain listing is readable.
        let state = success(
            dispatch(&ctx, "device.list", &json!({}))
                .await
                .expect("owned"),
        );
        assert_eq!(state["hostStatus"], json!("disabled"));
        for payload in [
            json!({"retryHostId": "local"}),
            json!({"updateTool": "hub"}),
        ] {
            let error = failure(
                dispatch(&ctx, "device.list", &payload)
                    .await
                    .expect("owned"),
            );
            assert_eq!(error["requiredPermission"], json!("orchestration:operate"));
        }
        // Inspecting stays readable.
        let inspected = success(
            dispatch(&ctx, "device.list", &json!({"inspectOnly": true}))
                .await
                .expect("owned"),
        );
        assert_eq!(inspected["hosts"][0]["id"], json!("local"));
    }

    #[tokio::test]
    async fn a_secret_reference_also_needs_the_provider_scope() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), &["settings:write"]);
        let payload = json!({
            "accessToken": {"provider": "1password", "reference": "op://vault/item/field"},
        });
        let error = failure(
            dispatch(&ctx, "device.easAccount", &payload)
                .await
                .expect("owned"),
        );
        assert_eq!(error["requiredPermission"], json!("providers:manage"));
        let payload = json!({
            "gatewayUrl": "https://gateway.example",
            "agentToken": {"provider": "1password", "reference": "op://vault/item/field"},
        });
        let error = failure(
            dispatch(&ctx, "device.simlockIdentity", &payload)
                .await
                .expect("owned"),
        );
        assert_eq!(error["requiredPermission"], json!("providers:manage"));
    }

    #[tokio::test]
    async fn the_state_stream_opens_with_the_state_now() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), super::super::OWNER_PERMISSIONS);
        let reply = dispatch(&ctx, "subscribeDeviceState", &json!({}))
            .await
            .expect("owned");
        let Dispatch::Stream {
            initial,
            mut updates,
        } = reply
        else {
            panic!("expected a stream");
        };
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0]["revision"], json!(0));
        assert_eq!(initial[0]["hubBasePath"], json!("/api/device-hub"));
        // A later change reaches the open stream.
        success(
            dispatch(
                &ctx,
                "device.configure",
                &json!({"onboardingCompleted": true}),
            )
            .await
            .expect("owned"),
        );
        // `configure` publishes the host registry before the flags, so the
        // flag shows on one of the batches that follow, not the first.
        let mut revision = 0;
        let mut completed = false;
        while let Some(batch) = updates.recv().await {
            assert_eq!(batch.len(), 1);
            let next = batch[0]["revision"].as_i64().expect("a revision");
            assert!(next > revision, "the revision never goes backwards");
            revision = next;
            if batch[0]["onboardingCompleted"] == json!(true) {
                completed = true;
                break;
            }
        }
        assert!(completed, "the flag never reached the stream");
    }

    #[tokio::test]
    async fn an_unknown_host_is_reported_as_unavailable() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), super::super::OWNER_PERMISSIONS);
        let error = failure(
            dispatch(
                &ctx,
                "device.shutdown",
                &json!({"hostId": "mac", "deviceId": "udid", "platform": "ios"}),
            )
            .await
            .expect("owned"),
        );
        assert_eq!(error["_tag"], json!("DeviceHostUnavailableError"));
        assert_eq!(error["hostId"], json!("mac"));
    }

    #[tokio::test]
    async fn closing_a_thread_with_no_session_succeeds() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let ctx = context(directory.path(), super::super::OWNER_PERMISSIONS);
        let reply = dispatch(&ctx, "device.close", &json!({"threadId": "t1"}))
            .await
            .expect("owned");
        assert_eq!(success(reply), Value::Null);
    }
}
