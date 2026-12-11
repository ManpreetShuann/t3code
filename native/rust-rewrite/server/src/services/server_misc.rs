//! The `server_misc` family: resource telemetry, usage, trace diagnostics,
//! client-activity leases, the npm release check, the OTLP endpoint check, the
//! secret-source check, the agent tool list, the attachment store, asset URLs
//! and the MCP-app requests, as apps/server/src/ws.ts wires each of them.
//!
//! Scopes follow apps/server/src/auth/RpcAuthorization.ts and
//! packages/contracts/src/clientRpcPermissions.ts: a method's scopes are
//! checked before its payload is decoded, except `assets.createUrl`, whose
//! scope the resource tag decides.

pub mod access;
pub mod activity;
pub mod assets;
pub mod attachments;
mod http;
mod mcp_apps;
mod npm;
mod otlp;
mod secrets;
pub mod signer;
mod telemetry;
mod tools;
mod trace;
#[cfg(target_os = "linux")]
pub(crate) mod trace_ingest;
#[cfg(target_os = "linux")]
pub(crate) mod trace_ingest_store;
mod usage;
mod wire;

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};

pub fn invalid_payload(tag: &str, message: impl Into<String>) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "RpcInvalidPayload",
        "reason": "InvalidPayload",
        "method": tag,
        "message": message.into(),
    }))
}

/// The first missing scope is the one reported, as `requiredScopesForRpcCall`
/// returns them in order and the middleware checks that order.
fn require(ctx: &ServiceContext, scopes: &[&str]) -> Result<(), Dispatch> {
    match scopes.iter().find(|scope| !ctx.has_scope(scope)) {
        Some(scope) => Err(missing_scope(scope)),
        None => Ok(()),
    }
}

/// `t3 doctor --base-dir <baseDir>`; the state directory is `<baseDir>/userdata`.
fn compact_command(ctx: &ServiceContext) -> String {
    let base_dir = ctx
        .state_dir
        .parent()
        .unwrap_or(&ctx.state_dir)
        .to_string_lossy()
        .into_owned();
    format!("t3 doctor --base-dir {base_dir}")
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    dispatch_for_viewer(ctx, "owner", tag, payload).await
}

/// `viewer` identifies the connection, which the client-activity leases are
/// keyed by, as the original keys them by session and RPC client.
pub async fn dispatch_for_viewer(
    ctx: &ServiceContext,
    viewer: &str,
    tag: &str,
    payload: &Value,
) -> Option<Dispatch> {
    macro_rules! guard {
        ($scopes:expr) => {
            if let Err(denied) = require(ctx, $scopes) {
                return Some(denied);
            }
        };
    }
    macro_rules! decoded {
        ($result:expr) => {
            match $result {
                Ok(value) => value,
                Err(message) => return Some(invalid_payload(tag, message)),
            }
        };
    }

    match tag {
        // ── Resource telemetry ───────────────────────────────────────
        "server.getProcessResourceHistory" => {
            guard!(&["diagnostics:read"]);
            let input = decoded!(telemetry::decode_history_input(payload));
            Some(Dispatch::Success(telemetry::process_resource_history(
                &input,
            )))
        }
        "server.getResourceTelemetryHistory" => {
            guard!(&["diagnostics:read"]);
            let input = decoded!(telemetry::decode_history_input(payload));
            Some(Dispatch::Success(telemetry::resource_telemetry_history(
                &input,
            )))
        }
        "server.retryResourceTelemetry" => {
            // A retry restarts the telemetry source, which is maintenance.
            guard!(&["environment:maintain", "diagnostics:read"]);
            decoded!(wire::empty_struct(payload));
            Some(Dispatch::Success(telemetry::retry()))
        }
        "subscribeResourceTelemetry" => {
            guard!(&["diagnostics:read"]);
            decoded!(wire::empty_struct(payload));
            let (initial, updates) = telemetry::subscribe();
            Some(Dispatch::Stream { initial, updates })
        }

        // ── Usage ────────────────────────────────────────────────────
        "server.getUsageSummary" => {
            guard!(&["diagnostics:read"]);
            let input = decoded!(usage::decode_summary(payload));
            Some(match usage::summary(&ctx.state_dir, &input).await {
                Ok(summary) => Dispatch::Success(summary),
                Err(error) => Dispatch::Failure(error),
            })
        }
        "server.refreshUsageRates" => {
            guard!(&["diagnostics:read"]);
            decoded!(wire::empty_struct(payload));
            Some(Dispatch::Success(
                usage::refresh_rates(&ctx.state_dir).await,
            ))
        }

        // ── Diagnostics and maintenance ──────────────────────────────
        "server.getTraceDiagnostics" => {
            guard!(&["diagnostics:read"]);
            decoded!(wire::empty_struct(payload));
            Some(Dispatch::Success(trace::read(&ctx.state_dir)))
        }
        "server.reclaimDatabaseSpace" => {
            guard!(&["environment:maintain"]);
            decoded!(wire::empty_struct(payload));
            // Reclaiming needs a hook that restarts this server; without one
            // the original's own first branch tells the user what to run.
            Some(Dispatch::Failure(json!({
                "_tag": "DatabaseReclaimError",
                "reason": format!("Stop T3 Code on this machine, then run: {}", compact_command(ctx)),
            })))
        }
        "server.reportClientActivity" => {
            guard!(&["orchestration:read"]);
            let report = decoded!(activity::decode(payload));
            activity::report(viewer, &report);
            Some(Dispatch::Success(Value::Null))
        }

        // ── Outside checks ───────────────────────────────────────────
        "server.getNpmRelease" => {
            guard!(&["orchestration:read"]);
            let spec = match npm::decode_spec(payload) {
                Ok(spec) => spec,
                // The original maps a bad spec to its own typed error.
                Err(_) => {
                    return Some(Dispatch::Failure(npm::error(
                        "Invalid release version or track.",
                    )));
                }
            };
            Some(match npm::get(&spec).await {
                Ok(Some(release)) => Dispatch::Success(release),
                Ok(None) => Dispatch::Success(Value::Null),
                Err(error) => Dispatch::Failure(error),
            })
        }
        "server.checkOtlpEndpoint" => {
            guard!(&["settings:write"]);
            let input = decoded!(otlp::decode(payload));
            Some(Dispatch::Success(otlp::check(&input).await))
        }
        "server.checkSecretSource" => {
            // Checking a source resolves a caller-named reference and applies
            // it to providers, so it takes both grants.
            guard!(&["settings:write", "providers:manage"]);
            let input = decoded!(secrets::decode(payload));
            Some(Dispatch::Success(
                secrets::check(&ctx.state_dir, &input).await,
            ))
        }
        "tools.list" => {
            guard!(&["orchestration:read"]);
            let input = decoded!(tools::decode(payload));
            Some(match tools::list(&ctx.state_dir, &input) {
                Ok(list) => Dispatch::Success(list),
                Err(error) => Dispatch::Failure(error),
            })
        }

        // ── Attachments and assets ───────────────────────────────────
        "attachments.createUploadUrl" => {
            guard!(&["orchestration:operate"]);
            let request = decoded!(attachments::decode_upload_request(payload));
            Some(
                match attachments::issue_upload_url(&ctx.state_dir, &request) {
                    Ok(result) => Dispatch::Success(result),
                    Err(cause) => Dispatch::Failure(json!({
                        "_tag": "AttachmentUploadSigningKeyError",
                        "cause": { "name": "Error", "message": cause },
                    })),
                },
            )
        }
        "attachments.delete" => {
            guard!(&["orchestration:operate"]);
            let fields = decoded!(wire::object(payload, "payload"));
            let attachment_id = decoded!(wire::trimmed_non_empty(
                fields.get("attachmentId"),
                "attachmentId"
            ));
            decoded!(wire::max_length(&attachment_id, 256, "attachmentId"));
            attachments::delete_pending(&ctx.state_dir, &attachment_id);
            Some(Dispatch::Success(Value::Null))
        }
        "assets.createUrl" => {
            let request = decoded!(assets::decode(payload));
            guard!(&[assets::required_scope(&request)]);
            Some(match assets::create_url(&ctx.state_dir, &request) {
                Ok(result) => Dispatch::Success(result),
                Err(error) => Dispatch::Failure(error),
            })
        }
        "assets.persistChatAttachments" => {
            guard!(&["orchestration:operate"]);
            let request = decoded!(attachments::decode_persist_request(payload));
            Some(
                match attachments::persist_chat_attachments(&ctx.state_dir, &request) {
                    attachments::PersistOutcome::Persisted(attachments) => {
                        Dispatch::Success(json!({ "attachments": attachments }))
                    }
                    attachments::PersistOutcome::Failed(message) => Dispatch::Failure(json!({
                        "_tag": "PersistChatAttachmentsError",
                        "message": message,
                    })),
                },
            )
        }

        // ── MCP apps ─────────────────────────────────────────────────
        "mcpApps.callTool" => {
            guard!(&["orchestration:operate"]);
            let target = decoded!(mcp_apps::decode_call_tool(payload));
            Some(Dispatch::Failure(mcp_apps::not_an_app(&target)))
        }
        "mcpApps.toolInfo" => {
            guard!(&["orchestration:read"]);
            let target = decoded!(mcp_apps::decode_tool_info(payload));
            Some(Dispatch::Failure(mcp_apps::not_an_app(&target)))
        }
        "mcpApps.readResource" => {
            guard!(&["orchestration:read"]);
            let target = decoded!(mcp_apps::decode_read_resource(payload));
            Some(Dispatch::Failure(mcp_apps::not_an_app(&target)))
        }
        "mcpApps.updateModelContext" => {
            guard!(&["orchestration:operate"]);
            let target = decoded!(mcp_apps::decode_update_model_context(payload));
            Some(Dispatch::Failure(mcp_apps::not_an_app(&target)))
        }

        // ── Access ───────────────────────────────────────────────────
        "subscribeAuthAccess" => {
            guard!(&["access:read"]);
            decoded!(wire::empty_struct(payload));
            // Pairing links and client sessions live in the auth store, which
            // this lane does not serve, so there is nothing to stream.
            Some(Dispatch::Failure(json!({
                "_tag": "AuthAccessStreamError",
                "message": "This server does not keep an access store.",
            })))
        }

        _ => None,
    }
}
