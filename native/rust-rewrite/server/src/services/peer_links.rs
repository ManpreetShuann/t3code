//! The links this environment holds to the user's other machines:
//! `peerLinks.*` of the original WebSocket API.
//!
//! Linking signs this environment in to the peer's `/mcp` as an outside agent
//! with a pairing code from the peer, over the same MCP OAuth flow an outside
//! agent uses and without a browser (`peer/PeerLinks.ts`). The peer's session
//! token is kept beside the link under `state_dir/peer_links/`, where the
//! original keeps it in the server secret store and the link in its
//! `peer_environment_links` table.
//!
//! Three methods read a linked environment's thread over the link
//! (`peer/PeerThreadRelay.ts`), two ask the linked environment for a pairing
//! credential (`peer/PeerClientPairing.ts`), and one answers the card an
//! agent raises to ask for a link (`peer/PeerLinkRequests.ts`).

#[path = "peer_links/clock.rs"]
pub mod clock;
#[path = "peer_links/decode.rs"]
mod decode;
#[path = "peer_links/host.rs"]
mod host;
#[path = "peer_links/http.rs"]
mod http;
#[path = "peer_links/links.rs"]
pub mod links;
#[path = "peer_links/peer.rs"]
mod peer;
#[path = "peer_links/relay.rs"]
mod relay;
#[path = "peer_links/requests.rs"]
pub mod requests;

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use decode::Invalid;
use links::{StorageError, StoredLink};
use peer::{Descriptor, LinkFailure};

const ACCESS_READ: &str = "access:read";
const ACCESS_WRITE: &str = "access:write";
const ORCHESTRATION_READ: &str = "orchestration:read";

/// Each owned method and the scope the original's `RpcAuthorization` and
/// `clientRpcPermissions` require of a client.
const METHODS: &[(&str, &str)] = &[
    ("peerLinks.list", ACCESS_READ),
    // Names only, so a client that reads threads can open a linked environment's.
    ("peerLinks.names", ORCHESTRATION_READ),
    ("peerLinks.link", ACCESS_WRITE),
    ("peerLinks.unlink", ACCESS_WRITE),
    // A linked environment's thread is read as this one's own are.
    ("peerLinks.subscribeThread", ORCHESTRATION_READ),
    ("peerLinks.threadHistoryPage", ORCHESTRATION_READ),
    ("peerLinks.threadItem", ORCHESTRATION_READ),
    ("peerLinks.pairClient", ACCESS_WRITE),
    ("peerLinks.pairLink", ACCESS_WRITE),
    ("peerLinks.answerRequest", ACCESS_WRITE),
];

/// What this environment's Connections calls the client that asked. The lane
/// carries no session identity, so every ask uses the original's own
/// fallback.
const CLIENT_LABEL: &str = "T3 Code client";

/// `None` for a tag this family does not own.
pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    PeerLinks::default().dispatch(ctx, tag, payload).await
}

/// The family's one piece of configuration: which hosts count as this machine.
/// Tests serve their peers on loopback, so they narrow it, as the original's
/// `LoopbackHost` reference lets them.
pub struct PeerLinks {
    own_loopback: fn(&str) -> bool,
}

impl Default for PeerLinks {
    fn default() -> Self {
        Self {
            own_loopback: host::is_local_loopback,
        }
    }
}

impl PeerLinks {
    pub fn new(own_loopback: fn(&str) -> bool) -> Self {
        Self { own_loopback }
    }

    pub async fn dispatch(
        &self,
        ctx: &ServiceContext,
        tag: &str,
        payload: &Value,
    ) -> Option<Dispatch> {
        let (_, scope) = METHODS.iter().find(|(method, _)| *method == tag)?;
        Some(self.run(ctx, scope, tag, payload).await)
    }

    /// A payload is decoded before the scope is checked, as the original's RPC
    /// server does, and `peerLinks.pairLink` needs its access to know which
    /// scopes the caller must hold.
    async fn run(&self, ctx: &ServiceContext, scope: &str, tag: &str, payload: &Value) -> Dispatch {
        macro_rules! decoded {
            ($decode:expr) => {
                match $decode {
                    Ok(value) => value,
                    Err(Invalid(message)) => return invalid_payload(tag, message),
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
        match tag {
            "peerLinks.list" => {
                decoded!(decode::empty_struct(payload));
                authorized!();
                self.list(&ctx.state_dir).await
            }
            "peerLinks.names" => {
                decoded!(decode::empty_struct(payload));
                authorized!();
                names(&ctx.state_dir)
            }
            "peerLinks.link" => {
                let input = decoded!(decode::create_input(payload));
                authorized!();
                match self.link(&ctx.state_dir, &input).await {
                    Ok(link) => Dispatch::Success(link.to_wire()),
                    Err(failure) => Dispatch::Failure(failure),
                }
            }
            "peerLinks.unlink" => {
                let environment_id = decoded!(decode::environment_id(payload));
                authorized!();
                self.unlink(&ctx.state_dir, &environment_id).await
            }
            "peerLinks.pairClient" => {
                let environment_id = decoded!(decode::environment_id(payload));
                authorized!();
                self.pair(&ctx.state_dir, &environment_id, None).await
            }
            "peerLinks.pairLink" => {
                let input = decoded!(decode::link_pairing_input(payload));
                authorized!();
                // Handing out access takes holding it: the caller gets back a
                // credential it can spend itself.
                for held in mcp_client_scopes(&input.access) {
                    if !ctx.has_scope(held) {
                        return missing_scope(held);
                    }
                }
                self.pair(&ctx.state_dir, &input.environment_id, Some(&input.access))
                    .await
            }
            "peerLinks.threadHistoryPage" => {
                let input = decoded!(decode::thread_history_page(payload));
                authorized!();
                relay::history_page(self, &ctx.state_dir, &input).await
            }
            "peerLinks.threadItem" => {
                let input = decoded!(decode::thread_item(payload));
                authorized!();
                relay::item(self, &ctx.state_dir, &input).await
            }
            "peerLinks.subscribeThread" => {
                let input = decoded!(decode::subscribe_thread(payload));
                authorized!();
                relay::subscribe(self, &ctx.state_dir, &input).await
            }
            _ => {
                let input = decoded!(decode::answer_input(payload));
                authorized!();
                requests::answer(self, &ctx.state_dir, &input).await
            }
        }
    }

    /// Whether the Linked environments beta (Settings → Labs) is on here.
    /// Unreadable settings leave it off, as the original's
    /// `orElseSucceed(() => false)` does.
    pub fn enabled(&self, state_dir: &Path) -> bool {
        std::fs::read_to_string(state_dir.join("settings.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|settings| {
                settings
                    .get("linkedEnvironmentsEnabled")
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false)
    }

    async fn list(&self, state_dir: &Path) -> Dispatch {
        let links = match links::load(state_dir) {
            Ok(links) => links,
            Err(error) => return Dispatch::Failure(links::storage_failure(&error)),
        };
        let now = clock::now();
        let mut summaries = Vec::with_capacity(links.len());
        for link in links {
            summaries.push(self.status_of(state_dir, link, &now).await);
        }
        Dispatch::Success(json!({"links": summaries}))
    }

    /// `statusOf`: whether a link can be used now, as worked out when it is
    /// listed. A listing waits [`peer::LIST_PROBE_TIMEOUT`] on the addresses.
    async fn status_of(&self, state_dir: &Path, link: StoredLink, now: &str) -> Value {
        let summary = |link: &StoredLink, status: &str| {
            let mut value = link.to_wire();
            if let Some(map) = value.as_object_mut() {
                map.insert("status".into(), json!(status));
            }
            value
        };
        if !link.is_live(now) {
            return summary(&link, "expired");
        }
        // A race over no addresses never settles.
        if link.urls.is_empty() {
            return summary(&link, "unreachable");
        }
        match race_answers(
            &link.urls,
            &link.environment_id,
            Some(peer::LIST_PROBE_TIMEOUT),
        )
        .await
        {
            None => summary(&link, "unreachable"),
            Some((_, answered)) => {
                let mut link = link;
                if answered.label != link.label {
                    links::set_label(state_dir, &link.environment_id, &answered.label);
                    link.label = answered.label;
                }
                summary(&link, "reachable")
            }
        }
    }

    /// `link`: the addresses that answer as the machine the user picked
    /// receive the pairing code, and nothing else does.
    async fn link(
        &self,
        state_dir: &Path,
        input: &decode::CreateInput,
    ) -> Result<StoredLink, Value> {
        if !self.enabled(state_dir) {
            return Err(links::peer_link_error(
                "disabled",
                links::LINKED_ENVIRONMENTS_OFF,
                None,
            ));
        }
        let urls = input.urls();
        let answering = match &input.expected_environment_id {
            None => peer::answering_at(&urls).await,
            Some(environment_id) => {
                let name = input
                    .expected_label
                    .clone()
                    .unwrap_or_else(|| environment_id.clone());
                peer::answering_as(&urls, environment_id, &name, self.own_loopback).await
            }
        }
        .map_err(|failure| failure.to_wire())?;
        let stored = links::find(state_dir, &answering.peer.environment_id)
            .map_err(|error| links::storage_failure(&error))?;
        let now = clock::now();
        let current = stored.filter(|link| link.is_live(&now));
        // Anything can answer as a linked machine, so an address alone renews
        // its link only where the link already reaches it, and never moves it.
        if let Some(current) = &current
            && input.expected_environment_id.is_none()
            && !current.urls.contains(&answering.primary)
        {
            return Err(links::peer_link_error(
                "pairing_rejected",
                &format!(
                    "{} answers as {}, which is already linked at another address. If {} moved, forget that link first.",
                    answering.primary, current.label, current.label
                ),
                None,
            ));
        }
        if Some(answering.peer.environment_id.clone()) == links::self_environment_id(state_dir) {
            return Err(links::peer_link_error(
                "self",
                "That address is this environment.",
                None,
            ));
        }
        if !answering.peer.link_limits_hold() {
            return Err(links::peer_link_error(
                "incompatible",
                &format!(
                    "{} runs a T3 Code version that cannot keep a linked agent's limits. Update it, then link again.",
                    answering.peer.label
                ),
                None,
            ));
        }
        let client_name = format!("{}{}", links::LINK_CLIENT_NAME_PREFIX, links::SELF_LABEL);
        let issued = peer::sign_in(&answering.primary, input, &client_name)
            .await
            .map_err(|failure| failure.to_wire())?;
        let now = clock::now();
        let link = StoredLink {
            environment_id: answering.peer.environment_id.clone(),
            secret_name: peer::new_secret_name(),
            label: answering.peer.label.clone(),
            urls: answering.origins.clone(),
            access: input.access.clone(),
            linked_at: now.clone(),
            expires_at: clock::plus_seconds(&now, issued.expires_in),
            last_reached_at: Some(now),
            last_error: None,
            fenced: true,
        };
        // The token goes under a name of its own before the record points at
        // it, so the record and its token are replaced together.
        links::put_token(state_dir, &link.secret_name, &issued.access_token)
            .map_err(|error| links::storage_failure(&error))?;
        let previous = match links::upsert(state_dir, &link) {
            Ok(previous) => previous,
            Err(error) => {
                // A token no record names could never be removed.
                links::remove_token(state_dir, &link.secret_name);
                return Err(links::storage_failure(&error));
            }
        };
        // Linking again replaces the old token.
        if let Some(previous) = previous
            && previous.secret_name != link.secret_name
        {
            links::remove_token(state_dir, &previous.secret_name);
        }
        Ok(link)
    }

    /// `unlink`: forgets the link here, then asks the peer to end the link's
    /// session.
    async fn unlink(&self, state_dir: &Path, environment_id: &str) -> Dispatch {
        let removed = match links::remove(state_dir, environment_id) {
            Ok(removed) => removed,
            Err(error) => return Dispatch::Failure(links::storage_failure(&error)),
        };
        let Some(link) = removed else {
            return Dispatch::Success(json!({"removed": false, "endedThere": false}));
        };
        // Unreadable only skips the revocation; the token is still removed.
        let token = links::read_token(state_dir, &link.secret_name);
        links::remove_token(state_dir, &link.secret_name);
        let mut ended_there = false;
        if let Some(token) = token {
            // A race over no addresses never settles.
            if !link.urls.is_empty() {
                // An address can change hands after linking; only the linked
                // peer may see the token.
                if let Some((origin, _)) =
                    race_answers(&link.urls, &link.environment_id, None).await
                {
                    ended_there = peer::revoke(&origin, &token).await;
                }
            }
        }
        Dispatch::Success(json!({"removed": true, "endedThere": ended_there}))
    }

    /// `PeerClientPairing.ask`: gets a client of this environment a pairing
    /// credential for an environment this one links to. `link_access` is set
    /// when the pairing is for a link from another environment.
    async fn pair(
        &self,
        state_dir: &Path,
        environment_id: &str,
        link_access: Option<&str>,
    ) -> Dispatch {
        if !self.enabled(state_dir) {
            return Dispatch::Failure(links::peer_link_error(
                "disabled",
                links::LINKED_ENVIRONMENTS_OFF,
                None,
            ));
        }
        let stored = match links::find(state_dir, environment_id) {
            Ok(stored) => stored,
            Err(error) => return Dispatch::Failure(links::storage_failure(&error)),
        };
        let Some(stored) = stored else {
            return Dispatch::Failure(links::peer_link_error(
                "unknown_link",
                "This environment is no longer linked to that one.",
                None,
            ));
        };
        if !stored.is_live(&clock::now()) {
            return Dispatch::Failure(links::peer_link_error(
                "expired",
                &expired_message(&stored.label),
                None,
            ));
        }
        let unsupported = |reason: &str, name: &str| {
            Dispatch::Success(json!({
                "type": "unsupported",
                "environmentId": stored.environment_id,
                "label": name,
                "urls": stored.urls,
                "reason": reason,
            }))
        };
        // The linked environment refuses this too; asking would only spend a
        // round trip.
        if stored.access != "full-access" {
            return unsupported("link_access", &stored.label);
        }
        let Ok(resolved) = self.resolve(state_dir, environment_id).await else {
            return unsupported("unreachable", &stored.label);
        };
        if !resolved.peer.link_client_pairing
            // One from before this would read the request as a client's and
            // pair the client instead.
            || (link_access.is_some() && !resolved.peer.link_pairing_for_link)
        {
            return unsupported("version", &resolved.link.label);
        }
        let request = match link_access {
            None => json!({"scopes": [], "clientLabel": CLIENT_LABEL}),
            Some(access) => json!({
                "scopes": [],
                "clientLabel": CLIENT_LABEL,
                "link": {"access": access},
            }),
        };
        match peer::client_pairing(&resolved.url, &resolved.token, &request).await {
            Ok(credential) => Dispatch::Success(json!({
                "type": "credential",
                "environmentId": stored.environment_id,
                "label": resolved.link.label,
                "urls": stored.urls,
                "credential": credential.credential,
                "expiresAt": credential.expires_at,
            })),
            Err(peer::PairingRefusal::Unreachable) => {
                unsupported("unreachable", &resolved.link.label)
            }
            Err(peer::PairingRefusal::Refused) => unsupported("refused", &resolved.link.label),
        }
    }

    /// `resolve`: an address that answers as the linked peer, with its token,
    /// ready to call.
    pub(crate) async fn resolve(
        &self,
        state_dir: &Path,
        environment_id: &str,
    ) -> Result<Resolved, LinkFailure> {
        let not_linked = || {
            LinkFailure::new(
                "unknown_link",
                format!(
                    "This environment is not linked to {environment_id}. t3_environment_links lists the linked ones."
                ),
            )
        };
        let row = read_link(state_dir, environment_id)?;
        let Some(link) = row else {
            return Err(not_linked());
        };
        if !link.is_live(&clock::now()) {
            return Err(LinkFailure::new("expired", expired_message(&link.label)));
        }
        let Some(token) = links::read_token(state_dir, &link.secret_name) else {
            // An unlink between the two reads removes the record before its token.
            if read_link(state_dir, environment_id)?.is_none() {
                return Err(not_linked());
            }
            return Err(LinkFailure::new(
                "unknown_link",
                format!(
                    "The link to {} lost its credential. Link it again.",
                    link.label
                ),
            ));
        };
        // The token goes only to an address that still answers as this peer,
        // so one that now answers as another machine never receives it. The
        // addresses race, so a silent one never delays one that answers.
        let answered = if link.urls.is_empty() {
            None
        } else {
            race_answers(&link.urls, environment_id, None).await
        };
        let Some((url, peer)) = answered else {
            return Err(LinkFailure::unreachable(format!(
                "{} did not answer at {}.",
                link.label,
                link.urls.join(", ")
            )));
        };
        // A link made before the peer had to fence linked work, or a peer
        // moved back to such a version, would carry work past those limits.
        if !peer.link_limits_hold() {
            return Err(LinkFailure::new(
                "incompatible",
                format!(
                    "{} runs a T3 Code version that cannot keep a linked agent's limits. Update it, then link again.",
                    link.label
                ),
            ));
        }
        let mut link = link;
        if peer.label != link.label {
            links::set_label(state_dir, environment_id, &peer.label);
            link.label = peer.label.clone();
        }
        Ok(Resolved {
            link,
            url,
            token,
            peer,
        })
    }
}

/// A usable link: where to reach the peer and the token to send there.
pub(crate) struct Resolved {
    pub link: StoredLink,
    /// The first address that answered as this peer.
    pub url: String,
    pub token: String,
    /// What the peer said it can do when it answered.
    pub peer: Descriptor,
}

fn read_link(state_dir: &Path, environment_id: &str) -> Result<Option<StoredLink>, LinkFailure> {
    links::find(state_dir, environment_id).map_err(|error: StorageError| {
        eprintln!("Peer link storage failed: {}", error.0);
        LinkFailure::new(
            "storage",
            "Linked environments could not be read or saved here. The server log has details.",
        )
    })
}

fn expired_message(label: &str) -> String {
    format!("The link to {label} expired. Link it again with a new pairing code from {label}.")
}

/// The unexpired links' names, from what is stored, without asking any peer.
fn names(state_dir: &Path) -> Dispatch {
    match links::load(state_dir) {
        Err(error) => Dispatch::Failure(links::storage_failure(&error)),
        Ok(links) => {
            let now = clock::now();
            let names: Vec<Value> = links
                .iter()
                .filter(|link| link.is_live(&now))
                .map(|link| json!({"environmentId": link.environment_id, "label": link.label}))
                .collect();
            Dispatch::Success(json!({"links": names}))
        }
    }
}

/// The first address that answers as `environment_id`, with what it answered.
/// Every address is tried at once, so a silent one never delays one that
/// answers; `cap` bounds the whole race, as a listing bounds it.
async fn race_answers(
    urls: &[String],
    environment_id: &str,
    cap: Option<Duration>,
) -> Option<(String, Descriptor)> {
    let (sender, mut answers) = tokio::sync::mpsc::channel(urls.len().max(1));
    let mut probes = Vec::with_capacity(urls.len());
    for url in urls {
        let url = url.clone();
        let environment_id = environment_id.to_owned();
        let sender = sender.clone();
        probes.push(tokio::spawn(async move {
            let _ = sender
                .send(peer::answers_as(&url, &environment_id).await)
                .await;
        }));
    }
    drop(sender);
    let race = async {
        while let Some(answer) = answers.recv().await {
            if let Some(answered) = answer {
                return Some(answered);
            }
        }
        None
    };
    let answered = match cap {
        None => race.await,
        Some(cap) => tokio::time::timeout(cap, race).await.unwrap_or(None),
    };
    for probe in probes {
        probe.abort();
    }
    answered
}

/// The scopes an agent session gets for an access level, and a pairing code
/// must carry (`mcpClientScopes`).
fn mcp_client_scopes(access: &str) -> &'static [&'static str] {
    match access {
        "read-only" => &["orchestration:read"],
        "full-access" => &[
            "orchestration:read",
            "orchestration:operate",
            "settings:write",
            "source-control:write",
        ],
        _ => &["orchestration:read", "orchestration:operate"],
    }
}

/// The original rejects a payload that fails its schema in the RPC layer,
/// before any handler runs; the lane turns this tag into that defect.
fn invalid_payload(tag: &str, message: String) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "RpcInvalidPayload",
        "reason": "InvalidPayload",
        "method": tag,
        "message": message,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_owned_method_names_the_scope_the_original_requires() {
        assert_eq!(METHODS.len(), 10);
        assert_eq!(
            METHODS
                .iter()
                .filter(|(_, scope)| *scope == ACCESS_WRITE)
                .count(),
            5
        );
        assert_eq!(mcp_client_scopes("read-only"), &["orchestration:read"]);
        assert_eq!(mcp_client_scopes("full-access").len(), 4);
        assert_eq!(mcp_client_scopes("auto").len(), 2);
    }
}
