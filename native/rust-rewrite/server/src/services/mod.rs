//! Real workspace services for the original WebSocket methods.
//!
//! Each family module exposes `pub async fn dispatch(ctx, tag, payload)` and
//! returns `None` for a tag it does not own, so the RPC connection can try
//! families in turn without a central method table that every family edits.

pub mod files;
pub mod scheduled;
pub mod settings;
pub mod terminal;
pub mod vcs;

use std::path::PathBuf;

use serde_json::Value;
use tokio::sync::mpsc;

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

/// The original authorization error for a missing scope.
pub fn missing_scope(scope: &str) -> Dispatch {
    Dispatch::Failure(serde_json::json!({
        "_tag": "EnvironmentAuthorizationError",
        "requiredScope": scope,
        "requiredPermission": scope,
        "message": format!("The authenticated token is missing required scope: {scope}."),
    }))
}
