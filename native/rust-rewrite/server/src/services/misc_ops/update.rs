//! `server.updateServer`, `server.updateServerWithProgress` and
//! `server.commitDesktopUpdate`, as apps/server/src/cloud/selfUpdate.ts serves
//! them.
//!
//! The original's `update` resolves a capability before it looks at the
//! request: `desktop-managed` when the server runs as the desktop app's
//! backend, `boot-service` when a launcher supervises it, and none otherwise.
//! A launcher announces itself over the Node IPC channel it started the server
//! on (`serviceLauncherClient.ts` reads `T3_SERVICE_LAUNCHER_CONTEXT` only
//! while `process.connected`), and this server has neither that channel nor a
//! desktop app, so the capability is none and the original's own first branch
//! answers. `commitDesktopUpdate` goes straight to the desktop app, which is
//! equally absent, and `DesktopAppUpdate.commit` refuses an unknown request id.

use serde_json::{Value, json};

use super::wire;

/// `ServerSelfUpdateInput`.
pub fn decode_self_update(payload: &Value) -> Result<(), String> {
    let fields = wire::object(payload, "payload")?;
    wire::trimmed_non_empty(fields.get("targetVersion"), "targetVersion")?;
    wire::optional_literal(fields.get("channel"), &["latest", "nightly"], "channel")?;
    wire::optional_integer(
        fields.get("targetDatabaseMigration"),
        "targetDatabaseMigration",
    )?;
    wire::optional_boolean(fields.get("stageOnly"), "stageOnly")?;
    Ok(())
}

/// `DesktopUpdateCommitInput`.
pub fn decode_commit(payload: &Value) -> Result<String, String> {
    let fields = wire::object(payload, "payload")?;
    wire::trimmed_non_empty(fields.get("requestId"), "requestId")
}

/// The original's refusal when no launcher supervises this server. Its message
/// is a getter over `reason`, so only `reason` goes on the wire.
pub fn unmanaged_server() -> Value {
    json!({
        "_tag": "ServerSelfUpdateError",
        "reason": "Remote updates require the T3 Code background service. \
    Run `t3 service install` on the server machine.",
    })
}

/// `DesktopAppUpdate.commit` on a server that is not a desktop backend.
pub fn no_desktop_update() -> Value {
    json!({
        "_tag": "ServerSelfUpdateError",
        "reason": "This server cannot commit a desktop app update.",
    })
}
