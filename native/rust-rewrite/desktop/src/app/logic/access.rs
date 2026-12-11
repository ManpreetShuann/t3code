//! Who can reach this environment, after `subscribeAuthAccess` and `ConnectionsSettings.logic.ts`
//! / `AuthorizedClientsSettings.tsx`: the stream's snapshot and upserts folded into client
//! sessions and pairing links, and the labels the original shows for them.

use serde_json::{Value, json};

use super::snooze::parse_iso;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClientSession {
    pub(crate) session_id: String,
    pub(crate) subject: String,
    pub(crate) label: Option<String>,
    pub(crate) device_type: String,
    pub(crate) os: Option<String>,
    pub(crate) browser: Option<String>,
    pub(crate) ip_address: Option<String>,
    pub(crate) scopes: Vec<String>,
    pub(crate) issued_at: String,
    pub(crate) last_connected_at: Option<String>,
    pub(crate) connected: bool,
    pub(crate) current: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PairingLink {
    pub(crate) id: String,
    pub(crate) label: Option<String>,
    pub(crate) subject: String,
    pub(crate) created_at: String,
    pub(crate) expires_at: String,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

impl ClientSession {
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        let client = value.get("client").cloned().unwrap_or_else(|| json!({}));
        Some(Self {
            session_id: text(value, "sessionId")?,
            subject: text(value, "subject").unwrap_or_default(),
            label: text(&client, "label"),
            device_type: text(&client, "deviceType").unwrap_or_else(|| "unknown".into()),
            os: text(&client, "os"),
            browser: text(&client, "browser"),
            ip_address: text(&client, "ipAddress"),
            scopes: value
                .get("scopes")
                .and_then(Value::as_array)
                .map(|scopes| scopes.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
                .unwrap_or_default(),
            issued_at: text(value, "issuedAt").unwrap_or_default(),
            last_connected_at: text(value, "lastConnectedAt"),
            connected: value.get("connected").and_then(Value::as_bool).unwrap_or(false),
            current: value.get("current").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// The row's heading: the client's label, else its OS and browser, else its subject.
    pub(crate) fn title(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        let joined = [self.os.as_deref(), self.browser.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        if joined.is_empty() { self.subject.clone() } else { joined }
    }

    /// Device type, OS, browser and address, as the original lists them under the heading.
    pub(crate) fn device_line(&self) -> String {
        let mut bits: Vec<String> = Vec::new();
        if self.device_type != "unknown" {
            let mut chars = self.device_type.chars();
            if let Some(first) = chars.next() {
                bits.push(first.to_uppercase().chain(chars).collect());
            }
        }
        bits.extend(
            [&self.os, &self.browser, &self.ip_address]
                .into_iter()
                .flatten()
                .cloned(),
        );
        bits.join(" · ")
    }

    pub(crate) fn is_live(&self) -> bool {
        self.current || self.connected
    }
}

impl PairingLink {
    fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            id: text(value, "id")?,
            label: text(value, "label"),
            subject: text(value, "subject").unwrap_or_default(),
            created_at: text(value, "createdAt").unwrap_or_default(),
            expires_at: text(value, "expiresAt").unwrap_or_default(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Access {
    pub(crate) clients: Vec<ClientSession>,
    pub(crate) links: Vec<PairingLink>,
    pub(crate) synchronized: bool,
}

fn time(text: &str) -> i64 {
    parse_iso(text).unwrap_or(i64::MIN)
}

impl Access {
    /// Fold one `AuthAccessStreamEvent`; true when something changed.
    pub(crate) fn apply(&mut self, event: &Value) -> bool {
        let payload = &event["payload"];
        match event.get("type").and_then(Value::as_str) {
            Some("snapshot") => {
                self.clients = payload["clientSessions"]
                    .as_array()
                    .map(|list| list.iter().filter_map(ClientSession::from_value).collect())
                    .unwrap_or_default();
                self.links = payload["pairingLinks"]
                    .as_array()
                    .map(|list| list.iter().filter_map(PairingLink::from_value).collect())
                    .unwrap_or_default();
                self.synchronized = true;
                true
            }
            Some("clientUpserted") => {
                let Some(client) = ClientSession::from_value(payload) else { return false };
                match self.clients.iter_mut().find(|c| c.session_id == client.session_id) {
                    Some(existing) => *existing = client,
                    None => self.clients.push(client),
                }
                true
            }
            Some("clientRemoved") => {
                let before = self.clients.len();
                let id = payload["sessionId"].as_str().unwrap_or_default();
                self.clients.retain(|client| client.session_id != id);
                self.clients.len() != before
            }
            Some("pairingLinkUpserted") => {
                let Some(link) = PairingLink::from_value(payload) else { return false };
                match self.links.iter_mut().find(|l| l.id == link.id) {
                    Some(existing) => *existing = link,
                    None => self.links.push(link),
                }
                true
            }
            Some("pairingLinkRemoved") => {
                let before = self.links.len();
                let id = payload["id"].as_str().unwrap_or_default();
                self.links.retain(|link| link.id != id);
                self.links.len() != before
            }
            _ => false,
        }
    }

    /// `sortDesktopClientSessions`: this device, then connected ones, then newest issued.
    pub(crate) fn sorted_clients(&self) -> Vec<&ClientSession> {
        let mut list: Vec<&ClientSession> = self.clients.iter().collect();
        list.sort_by(|a, b| {
            b.current
                .cmp(&a.current)
                .then_with(|| b.connected.cmp(&a.connected))
                .then_with(|| time(&b.issued_at).cmp(&time(&a.issued_at)))
        });
        list
    }

    /// `sortDesktopPairingLinks`: newest first.
    pub(crate) fn sorted_links(&self) -> Vec<&PairingLink> {
        let mut list: Vec<&PairingLink> = self.links.iter().collect();
        list.sort_by(|a, b| time(&b.created_at).cmp(&time(&a.created_at)));
        list
    }

    /// `summarizeAuthorizedClients`.
    pub(crate) fn summary(&self) -> String {
        let plural = |count: usize, one: &str, other: &str| {
            format!("{count} {}", if count == 1 { one } else { other })
        };
        let mut parts = vec![plural(self.clients.len(), "client", "clients")];
        if !self.links.is_empty() {
            parts.push(plural(self.links.len(), "pairing link", "pairing links"));
        }
        parts.join(" · ")
    }
}

/// The link a new device opens or pastes: `<origin>/pair#token=<credential>`.
pub(crate) fn pairing_url(origin: &str, credential: &str) -> String {
    format!("{}/pair#token={credential}", origin.trim_end_matches('/'))
}

/// The `POST /api/auth/pairing-token` body; a blank label is left off.
pub(crate) fn create_link_body(label: &str) -> Value {
    let label = label.trim();
    if label.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::json!({"label": label})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(id: &str, issued: &str, connected: bool, current: bool) -> Value {
        json!({"sessionId": id, "subject": "owner", "scopes": ["orchestration:read"],
               "method": "browser-session-cookie", "client": {"deviceType": "desktop", "os": "macOS", "browser": "Chrome", "ipAddress": "10.0.0.2"},
               "issuedAt": issued, "expiresAt": "2027-01-01T00:00:00.000Z", "lastConnectedAt": null,
               "connected": connected, "current": current})
    }

    fn snapshot(clients: Vec<Value>, links: Vec<Value>) -> Value {
        json!({"version": 1, "revision": 1, "type": "snapshot",
               "payload": {"clientSessions": clients, "pairingLinks": links}})
    }

    #[test]
    fn the_stream_folds_into_clients_and_links() {
        let mut access = Access::default();
        assert!(access.apply(&snapshot(
            vec![client("a", "2026-01-01T00:00:00.000Z", false, false), client("b", "2026-01-02T00:00:00.000Z", true, false)],
            vec![json!({"id": "l1", "subject": "owner", "createdAt": "2026-01-01T00:00:00.000Z", "expiresAt": "2026-01-02T00:00:00.000Z", "scopes": []})],
        )));
        assert!(access.synchronized);
        assert!(access.apply(&json!({"type": "clientUpserted", "payload": client("c", "2026-01-03T00:00:00.000Z", false, true)})));
        assert!(access.apply(&json!({"type": "clientUpserted", "payload": client("a", "2026-01-01T00:00:00.000Z", true, false)})));
        assert!(access.apply(&json!({"type": "clientRemoved", "payload": {"sessionId": "b"}})));
        assert!(!access.apply(&json!({"type": "clientRemoved", "payload": {"sessionId": "b"}})));
        assert!(access.apply(&json!({"type": "pairingLinkRemoved", "payload": {"id": "l1"}})));
        assert_eq!(access.clients.len(), 2);
        assert!(access.links.is_empty());
        assert!(access.clients.iter().find(|c| c.session_id == "a").unwrap().connected);
    }

    #[test]
    fn clients_sort_this_device_then_connected_then_newest() {
        let mut access = Access::default();
        access.apply(&snapshot(
            vec![
                client("old", "2026-01-01T00:00:00.000Z", false, false),
                client("new", "2026-01-05T00:00:00.000Z", false, false),
                client("live", "2026-01-02T00:00:00.000Z", true, false),
                client("me", "2026-01-01T00:00:00.000Z", false, true),
            ],
            vec![],
        ));
        let order: Vec<&str> = access.sorted_clients().iter().map(|c| c.session_id.as_str()).collect();
        assert_eq!(order, ["me", "live", "new", "old"]);
    }

    #[test]
    fn labels_follow_the_original_rows() {
        let mut one = ClientSession::from_value(&client("a", "2026-01-01T00:00:00.000Z", false, false)).unwrap();
        assert_eq!(one.title(), "macOS · Chrome");
        assert_eq!(one.device_line(), "Desktop · macOS · Chrome · 10.0.0.2");
        one.label = Some("Work laptop".into());
        assert_eq!(one.title(), "Work laptop");
        one.label = None;
        one.os = None;
        one.browser = None;
        assert_eq!(one.title(), "owner");
        one.device_type = "unknown".into();
        one.ip_address = None;
        assert_eq!(one.device_line(), "");
    }

    #[test]
    fn the_summary_counts_clients_and_links() {
        let mut access = Access::default();
        assert_eq!(access.summary(), "0 clients");
        access.apply(&snapshot(
            vec![client("a", "2026-01-01T00:00:00.000Z", false, false)],
            vec![
                json!({"id": "l1", "subject": "o", "createdAt": "2026-01-01T00:00:00.000Z", "expiresAt": "2026-01-02T00:00:00.000Z"}),
                json!({"id": "l2", "subject": "o", "createdAt": "2026-01-03T00:00:00.000Z", "expiresAt": "2026-01-04T00:00:00.000Z"}),
            ],
        ));
        assert_eq!(access.summary(), "1 client · 2 pairing links");
        assert_eq!(access.sorted_links()[0].id, "l2");
    }

    #[test]
    fn a_new_link_is_the_pair_route_with_the_token_in_the_hash() {
        assert_eq!(pairing_url("http://host:3773/", "abc"), "http://host:3773/pair#token=abc");
        assert_eq!(create_link_body("  "), serde_json::json!({}));
        assert_eq!(create_link_body(" Tablet "), serde_json::json!({"label": "Tablet"}));
    }
}
