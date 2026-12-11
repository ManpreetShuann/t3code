//! Real workspace services for the original WebSocket methods.
//!
//! Each family module exposes `pub async fn dispatch(ctx, tag, payload)` and
//! returns `None` for a tag it does not own, so the RPC connection can try
//! families in turn without a central method table that every family edits.

pub mod agent_mcp_servers;
pub mod cloud_speech;
pub mod device;
pub mod files;
pub mod misc_ops;
pub mod orch_engine;
pub mod orchestration;
pub mod peer_links;
pub mod preview;
pub mod provider_instances;
pub mod provider_management;
pub mod provider_refresh;
pub mod provider_snapshots;
pub mod pull_request_keys;
pub mod pull_request_poller;
pub mod pull_requests;
pub mod scheduled;
pub mod server_misc;
pub mod settings;
pub mod source_control;
pub mod terminal;
pub mod vcs;
pub mod workspace;

use std::path::PathBuf;

use serde_json::Value;
use tokio::sync::mpsc;

/// Where a server with `--workspace-services` serves its families from.
pub struct Lane {
    pub state_dir: PathBuf,
    pub workspace_root: PathBuf,
}

impl Lane {
    pub fn context(&self, granted_scopes: &[&str]) -> ServiceContext {
        ServiceContext {
            state_dir: self.state_dir.clone(),
            workspace_root: self.workspace_root.clone(),
            granted_scopes: granted_scopes
                .iter()
                .map(|scope| scope.to_string())
                .collect(),
        }
    }
}

/// Scopes use the original names, such as `orchestration:read`.
pub struct ServiceContext {
    pub state_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub granted_scopes: Vec<String>,
}

impl ServiceContext {
    pub fn has_scope(&self, scope: &str) -> bool {
        self.granted_scopes.iter().any(|granted| granted == scope)
    }
}

pub enum Dispatch {
    /// `Exit` with `Success`.
    Success(Value),
    /// `Exit` with `Failure`/`Fail`; the value is the original tagged error.
    Failure(Value),
    /// A stream: `initial` is sent as the first `Chunk`, then each batch
    /// from `updates` as a further `Chunk` until the sender drops.
    Stream {
        initial: Vec<Value>,
        updates: mpsc::Receiver<Vec<Value>>,
    },
}

const STREAM_FAILURE_KEY: &str = "__streamFailure";

/// The batch a stream sends to end with the original's tagged error instead
/// of a clean exit. The RPC lane answers it as the request's `Failure`.
pub fn stream_failure(error: Value) -> Vec<Value> {
    vec![serde_json::json!({ STREAM_FAILURE_KEY: error })]
}

/// The error a batch built by [`stream_failure`] carries.
pub fn as_stream_failure(batch: &[Value]) -> Option<&Value> {
    match batch {
        [only] => only.as_object()?.get(STREAM_FAILURE_KEY),
        _ => None,
    }
}

/// Every scope a local owner session holds in the original.
pub const OWNER_PERMISSIONS: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "filesystem:read",
    "filesystem:write",
    "source-control:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
    "relay:configure",
];

/// The subset of [`OWNER_PERMISSIONS`] that older clients know as `scopes`.
pub const OWNER_LEGACY_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "terminal:operate",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
];

/// Older clients only decode the original scope enum, so a denial names the
/// legacy parent in `requiredScope` (contracts `authScopeRequiredResponse`).
fn legacy_parent(permission: &str) -> &str {
    match permission {
        "filesystem:read" | "diagnostics:read" => "orchestration:read",
        "settings:write"
        | "providers:manage"
        | "environment:maintain"
        | "preview:operate"
        | "source-control:write"
        | "filesystem:write" => "orchestration:operate",
        "terminal:read" => "terminal:operate",
        "relay:configure" => "relay:write",
        other => other,
    }
}

/// The original authorization error for a missing scope.
pub fn missing_scope(scope: &str) -> Dispatch {
    Dispatch::Failure(serde_json::json!({
        "_tag": "EnvironmentAuthorizationError",
        "requiredScope": legacy_parent(scope),
        "requiredPermission": scope,
        "message": format!("The authenticated token is missing required scope: {scope}."),
    }))
}

/// Try each family in turn. `viewer` identifies the connection, which the
/// terminal family uses to keep per-viewer grid size and paste state.
pub async fn route(
    ctx: &ServiceContext,
    viewer: &str,
    tag: &str,
    payload: &Value,
) -> Option<Dispatch> {
    if let Some(reply) = terminal::dispatch_for_viewer(ctx, viewer, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = files::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = vcs::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = source_control::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = settings::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = pull_requests::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = preview::dispatch_for_viewer(ctx, viewer, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = workspace::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = server_misc::dispatch_for_viewer(ctx, viewer, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = device::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = peer_links::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = misc_ops::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = provider_management::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = provider_refresh::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = orchestration::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = orch_engine::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = agent_mcp_servers::dispatch(ctx, tag, payload).await {
        return Some(reply);
    }
    scheduled::dispatch(ctx, tag, payload).await
}
