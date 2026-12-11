//! `subscribeAuthAccess` over the persisted pairing links and client sessions.
//!
//! Shapes `loadAuthAccessSnapshot` (apps/server/src/ws.ts): `toPairingLink` for
//! each link, and each session with the `current` flag of the connection that
//! asked. T3 Connect device trust is not ported, so `connectDevices` is empty.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{
    pairing::ActiveLink,
    real::RealAuth,
    sessions::{SessionRow, legacy_scopes},
};
use crate::services::server_misc::access::AccessFeed;

/// The access store as one connection sees it.
pub(super) struct SessionAccess {
    pub real: Arc<RealAuth>,
    pub current_session_id: String,
}

fn pairing_link_json(link: &ActiveLink) -> Value {
    let mut object = json!({
        "id": link.id,
        "scopes": legacy_scopes(&link.scopes),
        "permissions": link.scopes,
        "subject": link.subject,
        "createdAt": link.created_at,
        "expiresAt": link.expires_at,
    });
    if let Some(label) = link.label.as_deref().filter(|label| !label.is_empty()) {
        object["label"] = json!(label);
    }
    object
}

/// `toClientMetadata`: an empty field is left out.
fn client_json(row: &SessionRow) -> Value {
    let mut client = Map::new();
    let optional = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    for (key, value) in [
        ("label", optional(&row.client.label)),
        ("ipAddress", optional(&row.client.ip_address)),
        ("userAgent", optional(&row.client.user_agent)),
    ] {
        if let Some(value) = value {
            client.insert(key.into(), json!(value));
        }
    }
    client.insert("deviceType".into(), json!(row.client.device_type));
    for (key, value) in [
        ("os", optional(&row.client.os)),
        ("browser", optional(&row.client.browser)),
    ] {
        if let Some(value) = value {
            client.insert(key.into(), json!(value));
        }
    }
    Value::Object(client)
}

fn client_session_json(row: &SessionRow, connected: &[String], current: &str) -> Value {
    json!({
        "sessionId": row.session_id,
        "subject": row.subject,
        "scopes": legacy_scopes(&row.scopes),
        "permissions": row.scopes,
        "method": row.method,
        "client": client_json(row),
        "issuedAt": row.issued_at,
        "expiresAt": row.expires_at,
        "lastConnectedAt": row.last_connected_at,
        "connected": connected.contains(&row.session_id),
        "current": row.session_id == current,
    })
}

impl AccessFeed for SessionAccess {
    fn snapshot(&self) -> Result<Value, String> {
        let rows = self
            .real
            .access_rows()
            .map_err(|_| "Failed to load the access snapshot.".to_owned())?;
        Ok(json!({
            "pairingLinks": rows.links.iter().map(pairing_link_json).collect::<Vec<_>>(),
            "clientSessions": rows
                .clients
                .iter()
                .map(|row| client_session_json(row, &rows.connected, &self.current_session_id))
                .collect::<Vec<_>>(),
            "connectDevices": [],
        }))
    }

    fn changes(&self) -> watch::Receiver<u64> {
        self.real.watch_access()
    }
}
