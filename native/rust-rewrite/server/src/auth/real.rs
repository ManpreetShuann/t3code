//! The persisted authority behind the HTTP routes and `/ws` when the server
//! runs with real workspace services.
//!
//! Ports the session and pairing operations of `auth/EnvironmentAuth.ts` onto
//! [`sessions`](super::sessions) and [`pairing`](super::pairing). The caller
//! holds no lock while calling in: one mutex on the state database serializes
//! every operation, which stands in for the original's `connectTrustLock` and
//! revoke-others counter, because a credential is spent and its session issued
//! in one transaction.

use std::{
    io,
    path::Path,
    sync::{Mutex, MutexGuard},
};

use axum::http::{HeaderMap, header};
use tokio::sync::watch;

use super::{
    pairing::{self, ConsumeError, ConsumeInput, IssuedLink, SeededGrant},
    sessions::{
        self, ClientMeta, Connected, IssueInput, Issued, METHOD_BEARER, METHOD_BROWSER,
        STANDARD_CLIENT_SCOPES, SessionError, Signer, Verified, now_ms,
    },
};
use crate::services::orchestration::db::Store;

/// `MCP_CLIENT_SUBJECT`: sessions only the MCP endpoint accepts.
const MCP_CLIENT_SUBJECT: &str = "mcp-client";

/// An `EnvironmentAuthInvalidError`, scope or request failure, in the form the
/// HTTP layer turns into the original's tagged error bodies.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// `ServerAuthMissingCredentialError`: 401 `missing_credential`.
    Missing,
    /// `ServerAuthInvalidCredentialError`: 401 `invalid_credential`.
    Invalid,
    /// An invalid credential on a DPoP request: adds `www-authenticate: DPoP`.
    DpopChallenge(Option<&'static str>),
    /// `EnvironmentScopeRequiredError` for this permission.
    ScopeRequired(&'static str),
    /// `EnvironmentRequestInvalidError` with this reason.
    BadRequest(&'static str),
    /// `EnvironmentOperationForbiddenError` with this reason.
    Forbidden(&'static str),
    /// `EnvironmentInternalError`; the HTTP layer picks the reason.
    Internal,
}

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Internal
    }
}

fn from_session(error: SessionError) -> Failure {
    match error {
        SessionError::Invalid(_) => Failure::Invalid,
        SessionError::Internal => Failure::Internal,
    }
}

fn from_consume(error: ConsumeError) -> Failure {
    match error {
        ConsumeError::Invalid => Failure::Invalid,
        ConsumeError::ScopeNotGranted => Failure::BadRequest("scope_not_granted"),
        ConsumeError::Internal => Failure::Internal,
    }
}

/// `AuthenticatedSession`.
#[derive(Clone, Debug)]
pub(super) struct Principal {
    pub session_id: String,
    pub subject: String,
    pub method: &'static str,
    pub scopes: Vec<&'static str>,
    pub expires_at_ms: i64,
}

impl Principal {
    pub(super) fn holds(&self, scope: &str) -> bool {
        self.scopes.contains(&scope)
    }
}

impl From<Verified> for Principal {
    fn from(verified: Verified) -> Self {
        Self {
            session_id: verified.session_id,
            subject: verified.subject,
            method: verified.method,
            scopes: verified.scopes,
            expires_at_ms: verified.expires_at_ms,
        }
    }
}

/// `selectRequestCredential` for the sources this port serves.
pub(super) enum Presented<'a> {
    Cookie(&'a str),
    Bearer(&'a str),
    /// A proof-of-possession token; verifying its proof is not ported.
    Dpop(&'a str),
}

impl<'a> Presented<'a> {
    pub(super) fn token(&self) -> &'a str {
        match self {
            Self::Cookie(token) | Self::Bearer(token) | Self::Dpop(token) => token,
        }
    }
}

fn authorization_token<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let prefix = value.get(..scheme.len() + 1)?;
    if !prefix[..scheme.len()].eq_ignore_ascii_case(scheme) || !prefix.ends_with(' ') {
        return None;
    }
    let token = value[scheme.len() + 1..].trim();
    (!token.is_empty()).then_some(token)
}

/// Cookie first, then the bearer header, then a DPoP header.
pub(super) fn presented<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<Presented<'a>> {
    if let Some(cookie) = super::session_cookie(headers, cookie_name).filter(|c| !c.is_empty()) {
        return Some(Presented::Cookie(cookie));
    }
    if let Some(token) = authorization_token(headers, "Bearer") {
        return Some(Presented::Bearer(token));
    }
    authorization_token(headers, "DPoP").map(Presented::Dpop)
}

/// `deriveAuthClientMetadata` for a request whose peer is this loopback server.
pub(super) fn client_metadata(
    headers: &HeaderMap,
    peer: &str,
    label: Option<&str>,
    device_type: Option<&str>,
    os: Option<&str>,
) -> ClientMeta {
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let lowered = user_agent.map(str::to_ascii_lowercase);
    let has = |needles: &[&str]| {
        lowered
            .as_deref()
            .is_some_and(|agent| needles.iter().any(|needle| agent.contains(needle)))
    };
    // A loopback peer is a local reverse proxy; trust only the entry it appended.
    let forwarded = headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next_back())
        .map(str::trim)
        .map(|value| value.strip_prefix("::ffff:").unwrap_or(value))
        .filter(|value| value.parse::<std::net::IpAddr>().is_ok());
    let device_type = device_type.map(str::to_owned).unwrap_or_else(|| {
        if lowered.is_none() {
            "unknown"
        } else if has(&["bot", "crawler", "spider", "slurp", "curl", "wget"]) {
            "bot"
        } else if has(&["ipad", "tablet"]) {
            "tablet"
        } else if has(&["iphone", "mobile"]) {
            "mobile"
        } else {
            "desktop"
        }
        .to_owned()
    });
    let os = os.map(str::to_owned).or_else(|| {
        if has(&["iphone", "ipad", "ipod"]) {
            Some("iOS")
        } else if has(&["android"]) {
            Some("Android")
        } else if has(&["mac os x", "macintosh"]) {
            Some("macOS")
        } else if has(&["windows nt"]) {
            Some("Windows")
        } else if has(&["linux"]) {
            Some("Linux")
        } else {
            None
        }
        .map(str::to_owned)
    });
    let browser = lowered.as_deref().and_then(|agent| {
        let any = |needles: &[&str]| needles.iter().any(|needle| agent.contains(needle));
        if any(&["edg/", "edge/", "edga/", "edgios/"]) {
            Some("Edge")
        } else if any(&["opr/", "opios/"]) {
            Some("Opera")
        } else if any(&["firefox/", "fxios/"]) {
            Some("Firefox")
        } else if agent.contains("electron/") {
            Some("Electron")
        } else if any(&["chrome/", "crios/"]) {
            Some("Chrome")
        } else if agent.contains("safari/") {
            Some("Safari")
        } else {
            None
        }
        .map(str::to_owned)
    });
    ClientMeta {
        label: label.map(str::to_owned),
        ip_address: Some(forwarded.unwrap_or(peer).to_owned()),
        user_agent: user_agent.map(str::to_owned),
        device_type,
        os,
        browser,
    }
}

pub(super) struct AccessRows {
    pub links: Vec<pairing::ActiveLink>,
    pub clients: Vec<sessions::SessionRow>,
    pub connected: Vec<String>,
}

pub(super) struct RealAuth {
    store: Mutex<Store>,
    signer: Signer,
    seeded: Option<SeededGrant>,
    connected: Connected,
    access_changes: watch::Sender<u64>,
    pub cookie_name: String,
    pub policy: &'static str,
    pub bootstrap_methods: &'static [&'static str],
}

impl RealAuth {
    /// Opens the state database and the signing key under `state_dir`. A
    /// desktop bootstrap credential becomes the seeded desktop grant.
    pub(super) fn open(
        state_dir: &Path,
        desktop_credential: Option<&str>,
        cookie_name: &str,
    ) -> io::Result<Self> {
        let store = Store::open(state_dir).map_err(|error| io::Error::other(error.0))?;
        Ok(Self {
            store: Mutex::new(store),
            signer: Signer::open(state_dir)?,
            seeded: desktop_credential.map(|credential| SeededGrant::new(credential, now_ms())),
            connected: Connected::default(),
            access_changes: watch::channel(0).0,
            cookie_name: cookie_name.to_owned(),
            policy: if desktop_credential.is_some() {
                "desktop-managed-local"
            } else {
                "loopback-browser"
            },
            bootstrap_methods: if desktop_credential.is_some() {
                &["desktop-bootstrap"]
            } else {
                &["one-time-token"]
            },
        })
    }

    /// Tells every `subscribeAuthAccess` stream to look again.
    fn access_changed(&self) {
        self.access_changes.send_modify(|ticks| *ticks += 1);
    }

    pub(super) fn watch_access(&self) -> watch::Receiver<u64> {
        self.access_changes.subscribe()
    }

    /// What `loadAuthAccessSnapshot` lists: the unspent pairing links and the
    /// active sessions in `bySessionPriority` order, with the connected ids.
    pub(super) fn access_rows(&self) -> rusqlite::Result<AccessRows> {
        let now = now_ms();
        let connected = self.connected.ids();
        let db = self.db();
        let links = pairing::list_active(db.connection(), now)?;
        let mut clients = sessions::list_active(db.connection(), now, &connected)?;
        drop(db);
        // Sessions that can manage access, then connected ones, then the newest.
        clients.sort_by_key(|row| {
            (
                !row.scopes.contains(&"access:write"),
                !connected.contains(&row.session_id),
                std::cmp::Reverse(sessions::parse_iso(&row.issued_at).unwrap_or(0)),
            )
        });
        Ok(AccessRows {
            links,
            clients,
            connected,
        })
    }

    fn db(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `SessionStore.verify` plus the rejections `authenticateToken` adds.
    fn verify_session(&self, token: &str, now: i64) -> Result<Principal, Failure> {
        let verified = {
            let db = self.db();
            sessions::verify(db.connection(), &self.signer, token, now).map_err(from_session)?
        };
        if verified.subject == MCP_CLIENT_SUBJECT {
            return Err(Failure::Invalid);
        }
        Ok(verified.into())
    }

    /// `authenticateRequest`. A DPoP credential never verifies: its proof check
    /// is not ported, so it is refused rather than trusted.
    pub(super) fn authenticate(&self, headers: &HeaderMap) -> Result<Principal, Failure> {
        match presented(headers, &self.cookie_name) {
            None => Err(Failure::Missing),
            Some(Presented::Dpop(_)) => Err(Failure::DpopChallenge(Some("invalid_proof"))),
            Some(credential) => {
                if headers.contains_key("dpop") {
                    return Err(Failure::DpopChallenge(Some("invalid_proof")));
                }
                self.verify_session(credential.token(), now_ms())
            }
        }
    }

    /// `createBrowserSession`.
    pub(super) fn browser_session(
        &self,
        credential: &str,
        client: ClientMeta,
        previous_token: Option<&str>,
    ) -> Result<Issued, Failure> {
        let now = now_ms();
        let db = self.db();
        let tx = db.connection().unchecked_transaction()?;
        let previous = previous_token
            .map(|token| sessions::verify(&tx, &self.signer, token, now))
            .and_then(|result| match result {
                Ok(session) => Some(Ok(session)),
                Err(SessionError::Invalid(_)) => None,
                Err(SessionError::Internal) => Some(Err(Failure::Internal)),
            })
            .transpose()?;
        let grant = pairing::consume(
            &tx,
            self.seeded.as_ref(),
            credential,
            &ConsumeInput::default(),
            now,
        )
        .map_err(from_consume)?;
        let mut input = IssueInput::new(&grant.subject, METHOD_BROWSER, grant.scopes);
        input.replace_session_id = previous
            .filter(|session| session.method == METHOD_BROWSER)
            .map(|session| session.session_id);
        input.client = ClientMeta {
            label: grant.label.or(client.label.clone()),
            ..client
        };
        let issued = sessions::issue(&tx, &self.signer, input).map_err(from_session)?;
        tx.commit()?;
        drop(db);
        self.access_changed();
        Ok(issued)
    }

    /// `exchangeBootstrapCredentialForAccessToken` without a proof key.
    pub(super) fn bootstrap_access_token(
        &self,
        credential: &str,
        requested: Option<&[&'static str]>,
        client: ClientMeta,
    ) -> Result<Issued, Failure> {
        let now = now_ms();
        let db = self.db();
        let tx = db.connection().unchecked_transaction()?;
        let grant = pairing::consume(
            &tx,
            self.seeded.as_ref(),
            credential,
            &ConsumeInput {
                requested_scopes: requested,
                ..ConsumeInput::default()
            },
            now,
        )
        .map_err(from_consume)?;
        let granted: Vec<&'static str> = match requested {
            None => grant.scopes.clone(),
            Some(requested) => {
                let mut kept = Vec::new();
                for scope in requested {
                    if grant.scopes.contains(scope) && !kept.contains(scope) {
                        kept.push(*scope);
                    }
                }
                kept
            }
        };
        if granted.is_empty() {
            return Err(Failure::BadRequest("scope_not_granted"));
        }
        let mut input = IssueInput::new(&grant.subject, METHOD_BEARER, granted);
        input.replace_active_for_subject = grant.method == pairing::METHOD_DESKTOP;
        input.client = ClientMeta {
            label: grant.label.or(client.label.clone()),
            ..client
        };
        let issued = sessions::issue(&tx, &self.signer, input).map_err(from_session)?;
        tx.commit()?;
        drop(db);
        self.access_changed();
        Ok(issued)
    }

    /// `issueWebSocketTicket`: `audience` is `rpc` or `media`, or none for a ticket valid for either.
    pub(super) fn websocket_ticket(
        &self,
        principal: &Principal,
        audience: Option<&str>,
    ) -> Result<(String, i64), Failure> {
        sessions::issue_websocket_token(&self.signer, &principal.session_id, audience, now_ms())
            .map_err(from_session)
    }

    /// The ticket half of `authenticateWebSocketUpgrade`.
    pub(super) fn verify_ticket(&self, ticket: &str, route: &str) -> Result<Principal, Failure> {
        let verified = {
            let db = self.db();
            sessions::verify_websocket_token(db.connection(), &self.signer, ticket, now_ms())
                .map_err(from_session)?
        };
        if verified.subject == MCP_CLIENT_SUBJECT
            || verified
                .audience
                .as_deref()
                .is_some_and(|audience| audience != route)
        {
            return Err(Failure::Invalid);
        }
        Ok(verified.into())
    }

    /// `startup` pairing credential: administrative scopes for a browser on this machine.
    pub(super) fn startup_pairing(&self) -> Result<IssuedLink, Failure> {
        let db = self.db();
        let link = pairing::issue_one_time_token(
            db.connection(),
            &sessions::ADMINISTRATIVE_CLIENT_SCOPES,
            pairing::SUBJECT_ADMINISTRATIVE_BOOTSTRAP,
            None,
            pairing::DEFAULT_ONE_TIME_TOKEN_TTL_MS,
            now_ms(),
        )
        .map_err(|_| Failure::Internal)?;
        drop(db);
        self.access_changed();
        Ok(link)
    }

    /// The scope checks and issuance of the `pairingCredential` endpoint.
    pub(super) fn pairing_credential(
        &self,
        principal: &Principal,
        scopes: Option<Vec<&'static str>>,
        label: Option<&str>,
    ) -> Result<IssuedLink, Failure> {
        if !principal.holds("access:write") {
            return Err(Failure::ScopeRequired("access:write"));
        }
        let delegated = scopes.unwrap_or_else(|| STANDARD_CLIENT_SCOPES.to_vec());
        let mut unique = delegated.clone();
        unique.sort_unstable();
        unique.dedup();
        if delegated.is_empty() || unique.len() != delegated.len() {
            return Err(Failure::BadRequest("invalid_scope"));
        }
        if let Some(missing) = delegated.iter().find(|scope| !principal.holds(scope)) {
            return Err(Failure::ScopeRequired(missing));
        }
        let db = self.db();
        let link = pairing::issue_one_time_token(
            db.connection(),
            &delegated,
            pairing::SUBJECT_ONE_TIME,
            label,
            pairing::DEFAULT_ONE_TIME_TOKEN_TTL_MS,
            now_ms(),
        )
        .map_err(|_| Failure::Internal)?;
        drop(db);
        self.access_changed();
        Ok(link)
    }

    /// `revokePairingLink`.
    pub(super) fn revoke_pairing_link(
        &self,
        principal: &Principal,
        id: &str,
    ) -> Result<bool, Failure> {
        if !principal.holds("access:write") {
            return Err(Failure::ScopeRequired("access:write"));
        }
        let revoked = pairing::revoke(self.db().connection(), id, now_ms())?;
        if revoked {
            self.access_changed();
        }
        Ok(revoked)
    }

    /// `revokeClientSession`.
    pub(super) fn revoke_client(
        &self,
        principal: &Principal,
        target: &str,
    ) -> Result<bool, Failure> {
        if !principal.holds("access:write") {
            return Err(Failure::ScopeRequired("access:write"));
        }
        if principal.session_id == target {
            return Err(Failure::Forbidden("current_session_revoke_not_allowed"));
        }
        let revoked = sessions::revoke(self.db().connection(), target, now_ms())?;
        if revoked {
            self.access_changed();
        }
        Ok(revoked)
    }

    /// `revokeOtherClientSessions`.
    pub(super) fn revoke_other_clients(&self, principal: &Principal) -> Result<usize, Failure> {
        if !principal.holds("access:write") {
            return Err(Failure::ScopeRequired("access:write"));
        }
        let revoked = {
            let db = self.db();
            sessions::revoke_all_except(db.connection(), &principal.session_id, now_ms())?
        };
        if !revoked.is_empty() {
            self.access_changed();
        }
        Ok(revoked.len())
    }

    /// `approveConnectDevice`.
    pub(super) fn approve_connect_device(
        &self,
        principal: &Principal,
        pairing_link_id: &str,
    ) -> Result<bool, Failure> {
        if !principal.holds("access:write") {
            return Err(Failure::ScopeRequired("access:write"));
        }
        Ok(pairing::approve_connect_request(
            self.db().connection(),
            pairing_link_id,
            now_ms(),
        )?)
    }

    /// `revokeConnectDevice`: stops trusting the key and ends the sessions it holds.
    pub(super) fn revoke_connect_device(
        &self,
        principal: &Principal,
        proof_key_thumbprint: &str,
    ) -> Result<bool, Failure> {
        if !principal.holds("access:write") {
            return Err(Failure::ScopeRequired("access:write"));
        }
        let now = now_ms();
        let db = self.db();
        let removed = pairing::revoke_connect_device(db.connection(), proof_key_thumbprint, now)?;
        let revoked_sessions =
            sessions::revoke_by_proof_key(db.connection(), proof_key_thumbprint, now)?;
        Ok(removed || revoked_sessions > 0)
    }

    /// `markConnected`: the first open socket stamps `last_connected_at`.
    pub(super) fn mark_connected(&self, session_id: &str) {
        if self.connected.open(session_id) {
            sessions::set_last_connected(self.db().connection(), session_id, now_ms());
            self.access_changed();
        }
    }

    /// `markDisconnected`: the last close stamps it again.
    pub(super) fn mark_disconnected(&self, session_id: &str) {
        self.connected.close(session_id);
        sessions::set_last_connected(self.db().connection(), session_id, now_ms());
        self.access_changed();
    }

    /// Whether the session still exists unrevoked and unexpired (`awaitInvalidation`).
    pub(super) fn is_live(&self, session_id: &str) -> bool {
        let now = now_ms();
        sessions::get_row(self.db().connection(), session_id)
            .ok()
            .flatten()
            .is_some_and(|row| row.revoked_at.is_none() && row.expires_at_ms() > now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth() -> (tempfile::TempDir, RealAuth) {
        let dir = tempfile::tempdir().unwrap();
        let auth = RealAuth::open(dir.path(), None, "cookie").unwrap();
        (dir, auth)
    }

    fn admin(auth: &RealAuth) -> (Issued, Principal) {
        let link = auth.startup_pairing().unwrap();
        let issued = auth
            .browser_session(&link.credential, ClientMeta::unknown(), None)
            .unwrap();
        let principal = auth.verify_session(&issued.token, now_ms()).unwrap();
        (issued, principal)
    }

    #[test]
    fn a_pairing_code_redeems_once_and_the_session_verifies() {
        let (_dir, auth) = auth();
        let link = auth.startup_pairing().unwrap();
        let first = auth
            .browser_session(&link.credential, ClientMeta::unknown(), None)
            .unwrap();
        assert_eq!(
            auth.browser_session(&link.credential, ClientMeta::unknown(), None)
                .unwrap_err(),
            Failure::Invalid
        );
        let principal = auth.verify_session(&first.token, now_ms()).unwrap();
        assert_eq!(principal.subject, "administrative-bootstrap");
        assert!(principal.holds("relay:configure"));
    }

    #[test]
    fn a_dashed_lowercase_code_is_normalized() {
        let (_dir, auth) = auth();
        let link = auth.startup_pairing().unwrap();
        let typed = format!(
            "{}-{}-{}",
            &link.credential[..4],
            &link.credential[4..8],
            &link.credential[8..]
        )
        .to_ascii_lowercase();
        assert!(
            auth.browser_session(&typed, ClientMeta::unknown(), None)
                .is_ok()
        );
    }

    #[test]
    fn the_database_never_holds_the_raw_pairing_code() {
        let (_dir, auth) = auth();
        let link = auth.startup_pairing().unwrap();
        let stored: String = auth
            .db()
            .connection()
            .query_row("SELECT credential FROM auth_pairing_links", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(stored.starts_with("sha256:"));
        assert!(!stored.contains(&link.credential));
    }

    #[test]
    fn a_revoked_link_and_a_revoked_session_stop_working() {
        let (_dir, auth) = auth();
        let (_, owner) = admin(&auth);
        let link = auth
            .pairing_credential(&owner, None, Some("phone"))
            .unwrap();
        assert!(auth.revoke_pairing_link(&owner, &link.id).unwrap());
        assert_eq!(
            auth.bootstrap_access_token(&link.credential, None, ClientMeta::unknown())
                .unwrap_err(),
            Failure::Invalid
        );
        let link = auth.pairing_credential(&owner, None, None).unwrap();
        let token = auth
            .bootstrap_access_token(&link.credential, None, ClientMeta::unknown())
            .unwrap();
        assert_eq!(token.method, METHOD_BEARER);
        assert!(auth.verify_session(&token.token, now_ms()).is_ok());
        assert!(auth.revoke_client(&owner, &token.session_id).unwrap());
        assert_eq!(
            auth.verify_session(&token.token, now_ms()).unwrap_err(),
            Failure::Invalid
        );
    }

    #[test]
    fn delegation_cannot_exceed_the_caller_and_the_caller_cannot_revoke_itself() {
        let (_dir, auth) = auth();
        let (_, owner) = admin(&auth);
        let narrow = auth
            .pairing_credential(&owner, Some(vec!["orchestration:read"]), None)
            .unwrap();
        let reader = auth
            .bootstrap_access_token(&narrow.credential, None, ClientMeta::unknown())
            .unwrap();
        let reader = auth.verify_session(&reader.token, now_ms()).unwrap();
        assert_eq!(
            auth.pairing_credential(&reader, None, None).unwrap_err(),
            Failure::ScopeRequired("access:write")
        );
        assert_eq!(
            auth.pairing_credential(&owner, Some(vec![]), None)
                .unwrap_err(),
            Failure::BadRequest("invalid_scope")
        );
        assert_eq!(
            auth.revoke_client(&owner, &owner.session_id).unwrap_err(),
            Failure::Forbidden("current_session_revoke_not_allowed")
        );
    }

    #[test]
    fn a_token_exchange_can_narrow_scopes_but_not_widen_them() {
        let (_dir, auth) = auth();
        let (_, owner) = admin(&auth);
        let link = auth
            .pairing_credential(&owner, Some(vec!["orchestration:read"]), None)
            .unwrap();
        assert_eq!(
            auth.bootstrap_access_token(
                &link.credential,
                Some(&["orchestration:operate"]),
                ClientMeta::unknown()
            )
            .unwrap_err(),
            Failure::BadRequest("scope_not_granted")
        );
        let issued = auth
            .bootstrap_access_token(
                &link.credential,
                Some(&["orchestration:read"]),
                ClientMeta::unknown(),
            )
            .unwrap();
        assert_eq!(issued.scopes, vec!["orchestration:read"]);
    }

    #[test]
    fn revoke_others_keeps_only_the_caller_and_tickets_follow_their_session() {
        let (_dir, auth) = auth();
        let (_, owner) = admin(&auth);
        let (other, _) = admin(&auth);
        let (ticket, _) = auth.websocket_ticket(&owner, Some("rpc")).unwrap();
        assert!(auth.verify_ticket(&ticket, "rpc").is_ok());
        assert!(matches!(
            auth.verify_ticket(&ticket, "media"),
            Err(Failure::Invalid)
        ));
        assert_eq!(auth.revoke_other_clients(&owner).unwrap(), 1);
        assert!(auth.verify_session(&other.token, now_ms()).is_err());
        assert!(auth.verify_ticket(&ticket, "rpc").is_ok());
        assert!(auth.is_live(&owner.session_id));
    }

    #[test]
    fn sessions_survive_reopening_the_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let token = {
            let auth = RealAuth::open(dir.path(), None, "cookie").unwrap();
            admin(&auth).0.token
        };
        let reopened = RealAuth::open(dir.path(), None, "cookie").unwrap();
        assert!(reopened.verify_session(&token, now_ms()).is_ok());
    }

    #[test]
    fn the_desktop_credential_is_reusable_and_replaces_its_previous_bearer_session() {
        let dir = tempfile::tempdir().unwrap();
        let credential = "ab".repeat(32);
        let auth = RealAuth::open(dir.path(), Some(&credential), "cookie").unwrap();
        let first = auth
            .bootstrap_access_token(&credential, None, ClientMeta::unknown())
            .unwrap();
        let second = auth
            .bootstrap_access_token(&credential, None, ClientMeta::unknown())
            .unwrap();
        assert!(auth.verify_session(&first.token, now_ms()).is_err());
        assert!(auth.verify_session(&second.token, now_ms()).is_ok());
        assert_eq!(auth.policy, "desktop-managed-local");
    }

    #[test]
    fn credential_selection_prefers_the_cookie_then_bearer_then_dpop() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "bEaReR  token-b ".parse().unwrap());
        assert!(matches!(
            presented(&headers, "c"),
            Some(Presented::Bearer("token-b"))
        ));
        headers.insert(header::COOKIE, "c=token-c".parse().unwrap());
        assert!(matches!(
            presented(&headers, "c"),
            Some(Presented::Cookie("token-c"))
        ));
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "DPoP token-d".parse().unwrap());
        assert!(matches!(
            presented(&headers, "c"),
            Some(Presented::Dpop("token-d"))
        ));
        headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert!(presented(&headers, "c").is_none());
    }

    #[test]
    fn client_metadata_infers_the_device_from_the_user_agent() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::USER_AGENT,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit Mobile Safari/604.1"
                .parse()
                .unwrap(),
        );
        headers.insert("x-forwarded-for", "10.0.0.9, 203.0.113.7".parse().unwrap());
        let meta = client_metadata(&headers, "127.0.0.1", None, None, None);
        assert_eq!(meta.device_type, "mobile");
        assert_eq!(meta.os.as_deref(), Some("iOS"));
        assert_eq!(meta.browser.as_deref(), Some("Safari"));
        assert_eq!(meta.ip_address.as_deref(), Some("203.0.113.7"));
    }
}
