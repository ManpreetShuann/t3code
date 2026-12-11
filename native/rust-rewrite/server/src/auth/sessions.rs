//! Persisted environment sessions, as the original keeps them in `auth_sessions`.
//!
//! Ports `auth/SessionStore.ts` and `persistence/AuthSessions.ts`: a session is a
//! signed claims token (`base64url(json).base64url(hmac)`) plus a database row
//! that holds its scopes, client and revocation. Verifying a token checks the
//! signature, then reads the row, so revoking a row ends the session at once.
//! The signing key lives in `<state>/secrets/server-signing-key.bin`.

use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const SIGNING_SECRET_NAME: &str = "server-signing-key";
/// `DEFAULT_SESSION_TTL`.
pub(super) const DEFAULT_SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// `DEFAULT_WEBSOCKET_TOKEN_TTL`.
pub(super) const WEBSOCKET_TOKEN_TTL_MS: i64 = 5 * 60 * 1000;

pub(super) const METHOD_BROWSER: &str = "browser-session-cookie";
pub(super) const METHOD_BEARER: &str = "bearer-access-token";
const METHODS: [&str; 3] = [METHOD_BROWSER, METHOD_BEARER, "dpop-access-token"];

/// Every `AuthEnvironmentScope`, including the retired `review:write`.
pub(super) const ALL_SCOPES: [&str; 18] = [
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
    "review:write",
    "source-control:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
    "relay:configure",
];

/// `AuthStandardClientScopes`.
pub(super) const STANDARD_CLIENT_SCOPES: [&str; 16] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "source-control:write",
    "filesystem:read",
    "filesystem:write",
    "relay:read",
    "access:read",
    "access:write",
    "relay:write",
];

/// `AuthAdministrativeClientScopes`.
pub(super) const ADMINISTRATIVE_CLIENT_SCOPES: [&str; 17] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "source-control:write",
    "filesystem:read",
    "filesystem:write",
    "relay:read",
    "access:read",
    "access:write",
    "relay:write",
    "relay:configure",
];

/// The scopes older clients decode (`legacyScopes` in contracts `auth.ts`).
const LEGACY_SCOPES: [&str; 8] = [
    "orchestration:read",
    "orchestration:operate",
    "terminal:operate",
    "review:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
];

pub(super) fn scope_static(name: &str) -> Option<&'static str> {
    ALL_SCOPES.iter().copied().find(|scope| *scope == name)
}

/// `AuthGrantScope`: every scope except the retired `review:write`.
pub(super) fn grant_scope(name: &str) -> Option<&'static str> {
    scope_static(name).filter(|scope| *scope != "review:write")
}

/// `authScopeResponse(scopes).scopes`.
pub(super) fn legacy_scopes(scopes: &[&'static str]) -> Vec<&'static str> {
    scopes
        .iter()
        .copied()
        .filter(|scope| LEGACY_SCOPES.contains(scope))
        .collect()
}

/// The service lane and the older handlers hold scope lists as `&'static`
/// slices, so each distinct list is leaked once and reused.
pub(super) fn intern_scopes(scopes: &[&'static str]) -> &'static [&'static str] {
    static TABLE: OnceLock<Mutex<Vec<&'static [&'static str]>>> = OnceLock::new();
    let mut table = TABLE
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(found) = table.iter().find(|known| **known == scopes) {
        return found;
    }
    let leaked: &'static [&'static str] = Box::leak(scopes.to_vec().into_boxed_slice());
    table.push(leaked);
    leaked
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// `DateTime.formatIso`: `2026-01-02T03:04:05.678Z`, the form the original stores.
pub(super) fn iso(ms: i64) -> String {
    let nanos = i128::from(ms) * 1_000_000;
    let date = time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.year(),
        u8::from(date.month()),
        date.day(),
        date.hour(),
        date.minute(),
        date.second(),
        date.millisecond()
    )
}

pub(super) fn parse_iso(text: &str) -> Option<i64> {
    let date =
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(date.unix_timestamp_nanos() / 1_000_000).ok()
}

#[derive(Debug)]
pub(super) enum SessionError {
    /// A `SessionCredentialInvalidError`: the credential is unusable.
    Invalid(&'static str),
    /// A storage or key failure; never shown to the client.
    Internal,
}

impl From<rusqlite::Error> for SessionError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Internal
    }
}

pub(super) type SessionResult<T> = Result<T, SessionError>;

/// The server's signing key and the HMAC over a payload (`PayloadSigner.fromSecret`).
pub(super) struct Signer(Vec<u8>);

impl Signer {
    /// `getOrCreateRandom("server-signing-key", 32)` in the secrets directory.
    pub(super) fn open(state_dir: &Path) -> io::Result<Self> {
        let directory = state_dir.join("secrets");
        std::fs::create_dir_all(&directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        }
        let path = directory.join(format!("{SIGNING_SECRET_NAME}.bin"));
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => return Ok(Self(bytes)),
            Ok(_) => std::fs::remove_file(&path)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut key = [0_u8; 32];
        getrandom::fill(&mut key).map_err(|_| io::Error::other("no secure random source"))?;
        let temporary = directory.join(format!("{SIGNING_SECRET_NAME}.bin.{}.tmp", Uuid::new_v4()));
        let written = (|| -> io::Result<()> {
            use std::io::Write as _;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&key)?;
            file.sync_all()
        })();
        // `link` publishes the whole file or fails, so a racing reader never sees a partial key.
        let published = written.and_then(|()| std::fs::hard_link(&temporary, &path));
        let _ = std::fs::remove_file(&temporary);
        match published {
            Ok(()) => Ok(Self(key.to_vec())),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let bytes = std::fs::read(&path)?;
                if bytes.is_empty() {
                    Err(io::Error::other("signing key is empty"))
                } else {
                    Ok(Self(bytes))
                }
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(test)]
    pub(super) fn from_bytes(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }

    fn mac(&self) -> HmacSha256 {
        HmacSha256::new_from_slice(&self.0).expect("HMAC accepts any key length")
    }

    pub(super) fn sign(&self, payload: &str) -> String {
        let mut mac = self.mac();
        mac.update(payload.as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    /// `PayloadSigner.verify`: an undecodable signature is a plain mismatch.
    fn verify(&self, payload: &str, signature: &str) -> bool {
        let Ok(tag) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        let mut mac = self.mac();
        mac.update(payload.as_bytes());
        mac.verify_slice(&tag).is_ok()
    }
}

#[derive(Serialize, Deserialize)]
struct SessionClaims {
    v: u8,
    kind: String,
    sid: String,
    sub: String,
    scopes: Vec<String>,
    method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jkt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rtc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plk: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rnw: Option<u8>,
    iat: i64,
    exp: i64,
}

#[derive(Serialize, Deserialize)]
struct WebSocketClaims {
    v: u8,
    kind: String,
    sid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aud: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jkt: Option<String>,
    iat: i64,
    exp: i64,
}

fn encode_token<T: Serialize>(signer: &Signer, claims: &T) -> SessionResult<String> {
    let json = serde_json::to_vec(claims).map_err(|_| SessionError::Internal)?;
    let payload = URL_SAFE_NO_PAD.encode(json);
    let signature = signer.sign(&payload);
    Ok(format!("{payload}.{signature}"))
}

/// `token.split(".")` keeps the first two parts and ignores any further ones.
fn split_token(token: &str) -> Option<(&str, &str)> {
    let mut parts = token.split('.');
    let payload = parts.next().filter(|part| !part.is_empty())?;
    let signature = parts.next().filter(|part| !part.is_empty())?;
    Some((payload, signature))
}

fn decode_claims<T: for<'de> Deserialize<'de>>(payload: &str) -> Option<T> {
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Who a session was issued to; none of it has an authorization role.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ClientMeta {
    pub label: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub device_type: String,
    pub os: Option<String>,
    pub browser: Option<String>,
}

impl ClientMeta {
    pub(super) fn unknown() -> Self {
        Self {
            device_type: "unknown".into(),
            ..Self::default()
        }
    }
}

/// An `auth_sessions` row.
#[derive(Clone, Debug)]
pub(super) struct SessionRow {
    pub session_id: String,
    pub subject: String,
    pub scopes: Vec<&'static str>,
    pub method: &'static str,
    pub client: ClientMeta,
    pub issued_at: String,
    pub expires_at: String,
    pub last_connected_at: Option<String>,
    pub revoked_at: Option<String>,
}

impl SessionRow {
    pub(super) fn expires_at_ms(&self) -> i64 {
        parse_iso(&self.expires_at).unwrap_or(0)
    }
}

const SESSION_COLUMNS: &str = "session_id, subject, scopes, method, client_label, \
    client_ip_address, client_user_agent, client_device_type, client_os, client_browser, \
    issued_at, expires_at, last_connected_at, revoked_at";

fn decode_scopes(text: &str) -> Option<Vec<&'static str>> {
    let names: Vec<String> = serde_json::from_str(text).ok()?;
    names.iter().map(|name| scope_static(name)).collect()
}

fn session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SessionRow>> {
    let scopes: String = row.get(2)?;
    let method: String = row.get(3)?;
    let (Some(scopes), Some(method)) = (
        decode_scopes(&scopes),
        METHODS.iter().copied().find(|known| *known == method),
    ) else {
        return Ok(None);
    };
    Ok(Some(SessionRow {
        session_id: row.get(0)?,
        subject: row.get(1)?,
        scopes,
        method,
        client: ClientMeta {
            label: row.get(4)?,
            ip_address: row.get(5)?,
            user_agent: row.get(6)?,
            device_type: row.get(7)?,
            os: row.get(8)?,
            browser: row.get(9)?,
        },
        issued_at: row.get(10)?,
        expires_at: row.get(11)?,
        last_connected_at: row.get(12)?,
        revoked_at: row.get(13)?,
    }))
}

/// `AuthSessionRepository.getById`. A row that no longer decodes counts as missing.
pub(super) fn get_row(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<SessionRow>> {
    conn.query_row(
        &format!("SELECT {SESSION_COLUMNS} FROM auth_sessions WHERE session_id = ?1"),
        [session_id],
        session_from_row,
    )
    .optional()
    .map(Option::flatten)
}

pub(super) struct IssueInput {
    pub subject: String,
    pub method: &'static str,
    pub scopes: Vec<&'static str>,
    pub client: ClientMeta,
    pub ttl_ms: i64,
    /// `replaceSessionId`: revoke this session of the same method with the new one.
    pub replace_session_id: Option<String>,
    /// `replaceActiveForSubjectAndMethod`.
    pub replace_active_for_subject: bool,
}

impl IssueInput {
    pub(super) fn new(subject: &str, method: &'static str, scopes: Vec<&'static str>) -> Self {
        Self {
            subject: subject.to_owned(),
            method,
            scopes,
            client: ClientMeta::unknown(),
            ttl_ms: DEFAULT_SESSION_TTL_MS,
            replace_session_id: None,
            replace_active_for_subject: false,
        }
    }
}

#[cfg_attr(test, derive(Debug))]
pub(super) struct Issued {
    pub session_id: String,
    pub token: String,
    pub method: &'static str,
    pub client: ClientMeta,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub scopes: Vec<&'static str>,
    pub replaced: Vec<String>,
}

/// `SessionStore.issue`.
pub(super) fn issue(
    conn: &Connection,
    signer: &Signer,
    input: IssueInput,
) -> SessionResult<Issued> {
    let session_id = Uuid::new_v4().to_string();
    let issued_at = now_ms();
    let expires_at = issued_at + input.ttl_ms;
    let claims = SessionClaims {
        v: 1,
        kind: "session".into(),
        sid: session_id.clone(),
        sub: input.subject.clone(),
        scopes: input
            .scopes
            .iter()
            .map(|scope| (*scope).to_owned())
            .collect(),
        method: input.method.to_owned(),
        jkt: None,
        rtc: None,
        plk: None,
        rnw: None,
        iat: issued_at,
        exp: expires_at,
    };
    let token = encode_token(signer, &claims)?;
    let revoked_at = iso(issued_at);
    let mut replaced = Vec::new();
    if input.replace_session_id.is_some() || input.replace_active_for_subject {
        let (selector, value) = match &input.replace_session_id {
            Some(id) => ("session_id", id.as_str()),
            None => ("subject", input.subject.as_str()),
        };
        let mut statement = conn.prepare(&format!(
            "UPDATE auth_sessions SET revoked_at = ?1 WHERE {selector} = ?2 AND method = ?3 \
             AND revoked_at IS NULL AND expires_at > ?1 RETURNING session_id"
        ))?;
        replaced = statement
            .query_map(params![revoked_at, value, input.method], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
    }
    let client = &input.client;
    conn.execute(
        "INSERT INTO auth_sessions (session_id, subject, scopes, method, client_label, \
         client_ip_address, client_user_agent, client_device_type, client_os, client_browser, \
         issued_at, expires_at, revoked_at, proof_key_thumbprint) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL)",
        params![
            session_id,
            input.subject,
            serde_json::to_string(&claims.scopes).map_err(|_| SessionError::Internal)?,
            input.method,
            client.label,
            client.ip_address,
            client.user_agent,
            client.device_type,
            client.os,
            client.browser,
            iso(issued_at),
            iso(expires_at),
        ],
    )?;
    Ok(Issued {
        session_id,
        token,
        method: input.method,
        client: input.client,
        issued_at_ms: issued_at,
        expires_at_ms: expires_at,
        scopes: input.scopes,
        replaced,
    })
}

pub(super) struct Verified {
    pub session_id: String,
    pub subject: String,
    pub method: &'static str,
    pub scopes: Vec<&'static str>,
    pub client: ClientMeta,
    pub expires_at_ms: i64,
    pub audience: Option<String>,
}

fn method_static(name: &str) -> Option<&'static str> {
    METHODS.iter().copied().find(|known| *known == name)
}

/// `SessionStore.verify`. Scopes come from the row, never from the token.
pub(super) fn verify(
    conn: &Connection,
    signer: &Signer,
    token: &str,
    now: i64,
) -> SessionResult<Verified> {
    let (payload, signature) =
        split_token(token).ok_or(SessionError::Invalid("malformed session token"))?;
    if !signer.verify(payload, signature) {
        return Err(SessionError::Invalid("invalid session token signature"));
    }
    let claims: SessionClaims =
        decode_claims(payload).ok_or(SessionError::Invalid("invalid session token payload"))?;
    if (claims.v != 1 && claims.v != 2)
        || claims.kind != "session"
        || method_static(&claims.method).is_none()
        || claims
            .scopes
            .iter()
            .any(|scope| scope_static(scope).is_none())
    {
        return Err(SessionError::Invalid("invalid session token payload"));
    }
    // A peer link's session keeps its deadline in the row; this port issues none.
    let row_holds_deadline = claims.plk == Some(1);
    if !row_holds_deadline && claims.exp <= now {
        return Err(SessionError::Invalid("session token expired"));
    }
    let row = get_row(conn, &claims.sid)?.ok_or(SessionError::Invalid("unknown session token"))?;
    if row.revoked_at.is_some() {
        return Err(SessionError::Invalid("session token revoked"));
    }
    if row_holds_deadline && row.expires_at_ms() <= now {
        return Err(SessionError::Invalid("session token expired"));
    }
    Ok(Verified {
        expires_at_ms: if row_holds_deadline {
            row.expires_at_ms()
        } else {
            claims.exp
        },
        session_id: claims.sid,
        subject: claims.sub,
        method: method_static(&claims.method).ok_or(SessionError::Internal)?,
        scopes: row.scopes,
        client: row.client,
        audience: None,
    })
}

/// `SessionStore.issueWebSocketToken`.
pub(super) fn issue_websocket_token(
    signer: &Signer,
    session_id: &str,
    audience: Option<&str>,
    now: i64,
) -> SessionResult<(String, i64)> {
    let expires_at = now + WEBSOCKET_TOKEN_TTL_MS;
    let claims = WebSocketClaims {
        v: 1,
        kind: "websocket".into(),
        sid: session_id.to_owned(),
        aud: audience.map(str::to_owned),
        jkt: None,
        iat: now,
        exp: expires_at,
    };
    Ok((encode_token(signer, &claims)?, expires_at))
}

/// `SessionStore.verifyWebSocketToken`.
pub(super) fn verify_websocket_token(
    conn: &Connection,
    signer: &Signer,
    token: &str,
    now: i64,
) -> SessionResult<Verified> {
    let (payload, signature) =
        split_token(token).ok_or(SessionError::Invalid("malformed websocket token"))?;
    if !signer.verify(payload, signature) {
        return Err(SessionError::Invalid("invalid websocket token signature"));
    }
    let claims: WebSocketClaims =
        decode_claims(payload).ok_or(SessionError::Invalid("invalid websocket token payload"))?;
    if claims.v != 1 || claims.kind != "websocket" {
        return Err(SessionError::Invalid("invalid websocket token payload"));
    }
    if claims.exp <= now {
        return Err(SessionError::Invalid("websocket token expired"));
    }
    let row =
        get_row(conn, &claims.sid)?.ok_or(SessionError::Invalid("unknown websocket session"))?;
    if row.expires_at_ms() <= now {
        return Err(SessionError::Invalid("websocket session expired"));
    }
    if row.revoked_at.is_some() {
        return Err(SessionError::Invalid("websocket session revoked"));
    }
    Ok(Verified {
        expires_at_ms: row.expires_at_ms(),
        method: row.method,
        session_id: row.session_id,
        subject: row.subject,
        scopes: row.scopes,
        client: row.client,
        audience: claims.aud,
    })
}

/// `AuthSessionRepository.listActive`: not revoked, and unexpired or connected.
pub(super) fn list_active(
    conn: &Connection,
    now: i64,
    connected: &[String],
) -> rusqlite::Result<Vec<SessionRow>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SESSION_COLUMNS} FROM auth_sessions WHERE revoked_at IS NULL \
         ORDER BY issued_at DESC, session_id DESC"
    ))?;
    let now = iso(now);
    let rows = statement
        .query_map([], session_from_row)?
        .filter_map(|row| row.transpose())
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter(|row| row.expires_at > now || connected.contains(&row.session_id))
        .collect())
}

/// `AuthSessionRepository.revoke`.
pub(super) fn revoke(conn: &Connection, session_id: &str, now: i64) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE auth_sessions SET revoked_at = ?2 WHERE session_id = ?1 AND revoked_at IS NULL",
        params![session_id, iso(now)],
    )? > 0)
}

/// `AuthSessionRepository.revokeAllExcept`: the ids it revoked.
pub(super) fn revoke_all_except(
    conn: &Connection,
    current: &str,
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare(
        "UPDATE auth_sessions SET revoked_at = ?2 WHERE session_id <> ?1 \
         AND revoked_at IS NULL RETURNING session_id",
    )?;
    statement
        .query_map(params![current, iso(now)], |row| row.get(0))?
        .collect()
}

/// `AuthSessionRepository.revokeByProofKey`: how many sessions it revoked.
pub(super) fn revoke_by_proof_key(
    conn: &Connection,
    proof_key_thumbprint: &str,
    now: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE auth_sessions SET revoked_at = ?2 WHERE proof_key_thumbprint = ?1 \
         AND revoked_at IS NULL",
        params![proof_key_thumbprint, iso(now)],
    )
}

/// `AuthSessionRepository.setLastConnectedAt`.
pub(super) fn set_last_connected(conn: &Connection, session_id: &str, now: i64) {
    let _ = conn.execute(
        "UPDATE auth_sessions SET last_connected_at = ?2 WHERE session_id = ?1 \
         AND revoked_at IS NULL",
        params![session_id, iso(now)],
    );
}

/// Sockets currently open per session (`connectedSessionsRef`).
#[derive(Default)]
pub(super) struct Connected(Mutex<HashMap<String, usize>>);

impl Connected {
    /// True when this is the session's first open socket.
    pub(super) fn open(&self, session_id: &str) -> bool {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = map.entry(session_id.to_owned()).or_insert(0);
        *count += 1;
        *count == 1
    }

    pub(super) fn ids(&self) -> Vec<String> {
        let map = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.keys().cloned().collect()
    }

    pub(super) fn close(&self, session_id: &str) {
        let mut map = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = map.get_mut(session_id) {
            *count -= 1;
            if *count == 0 {
                map.remove(session_id);
            }
        }
    }
}

/// Signs fixed claims the way `signClaims` does; pinned against the original.
#[cfg(test)]
pub(super) fn sign_fixture_session(
    signer: &Signer,
    sid: &str,
    subject: &str,
    scopes: &[&str],
    method: &str,
    iat: i64,
    exp: i64,
) -> String {
    let claims = SessionClaims {
        v: 1,
        kind: "session".into(),
        sid: sid.into(),
        sub: subject.into(),
        scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        method: method.into(),
        jkt: None,
        rtc: None,
        plk: None,
        rnw: None,
        iat,
        exp,
    };
    encode_token(signer, &claims).unwrap()
}

#[cfg(test)]
pub(super) fn sign_fixture_websocket(
    signer: &Signer,
    sid: &str,
    audience: Option<&str>,
    iat: i64,
    exp: i64,
) -> String {
    let claims = WebSocketClaims {
        v: 1,
        kind: "websocket".into(),
        sid: sid.into(),
        aud: audience.map(str::to_owned),
        jkt: None,
        iat,
        exp,
    };
    encode_token(signer, &claims).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orchestration::db::Store;
    use serde_json::Value;

    fn fixtures() -> Value {
        serde_json::from_str(include_str!("../../fixtures/auth-real-wire.json")).unwrap()
    }

    fn fixture_signer(fixtures: &Value) -> Signer {
        Signer::from_bytes(&hex::decode(fixtures["signingKeyHex"].as_str().unwrap()).unwrap())
    }

    #[test]
    fn tokens_match_the_ones_the_original_format_signs() {
        let fixtures = fixtures();
        let signer = fixture_signer(&fixtures);
        let session = &fixtures["signed"]["session"];
        let claims = &session["claims"];
        assert_eq!(
            sign_fixture_session(
                &signer,
                claims["sid"].as_str().unwrap(),
                claims["sub"].as_str().unwrap(),
                &["orchestration:read", "filesystem:read"],
                claims["method"].as_str().unwrap(),
                claims["iat"].as_i64().unwrap(),
                claims["exp"].as_i64().unwrap(),
            ),
            session["token"].as_str().unwrap()
        );
        for (name, audience) in [
            ("websocket", Some("rpc")),
            ("websocketWithoutAudience", None),
        ] {
            let signed = &fixtures["signed"][name];
            let claims = &signed["claims"];
            assert_eq!(
                sign_fixture_websocket(
                    &signer,
                    claims["sid"].as_str().unwrap(),
                    audience,
                    claims["iat"].as_i64().unwrap(),
                    claims["exp"].as_i64().unwrap(),
                ),
                signed["token"].as_str().unwrap(),
                "{name}"
            );
        }
    }

    fn insert(conn: &Connection, sid: &str, expires_at: &str) {
        conn.execute(
            "INSERT INTO auth_sessions (session_id, subject, scopes, method, client_device_type, \
             issued_at, expires_at) VALUES (?1, 'one-time-token', \
             '[\"orchestration:read\",\"filesystem:read\"]', 'bearer-access-token', 'unknown', \
             '2026-01-01T00:00:00.000Z', ?2)",
            params![sid, expires_at],
        )
        .unwrap();
    }

    #[test]
    fn a_signed_token_needs_a_live_row_and_takes_its_scopes_from_it() {
        let fixtures = fixtures();
        let signer = fixture_signer(&fixtures);
        let store = Store::open_memory().unwrap();
        let conn = store.connection();
        let session = &fixtures["signed"]["session"];
        let token = session["token"].as_str().unwrap();
        let sid = session["claims"]["sid"].as_str().unwrap();
        let (iat, exp) = (
            session["claims"]["iat"].as_i64().unwrap(),
            session["claims"]["exp"].as_i64().unwrap(),
        );
        assert!(matches!(
            verify(conn, &signer, token, iat + 1),
            Err(SessionError::Invalid(_))
        ));
        insert(conn, sid, &iso(exp));
        let verified = verify(conn, &signer, token, iat + 1).unwrap();
        assert_eq!(verified.scopes, ["orchestration:read", "filesystem:read"]);
        assert_eq!(verified.method, METHOD_BEARER);
        assert!(matches!(
            verify(conn, &signer, token, exp),
            Err(SessionError::Invalid(_))
        ));
        assert!(revoke(conn, sid, iat).unwrap());
        assert!(!revoke(conn, sid, iat).unwrap());
        assert!(matches!(
            verify(conn, &signer, token, iat + 1),
            Err(SessionError::Invalid(_))
        ));
    }

    #[test]
    fn a_token_signed_with_another_key_or_cut_short_is_refused() {
        let fixtures = fixtures();
        let signer = fixture_signer(&fixtures);
        let store = Store::open_memory().unwrap();
        let conn = store.connection();
        let session = &fixtures["signed"]["session"];
        let token = session["token"].as_str().unwrap();
        insert(
            conn,
            session["claims"]["sid"].as_str().unwrap(),
            "2999-01-01T00:00:00.000Z",
        );
        let now = session["claims"]["iat"].as_i64().unwrap() + 1;
        let other = Signer::from_bytes(&[9; 32]);
        assert!(verify(conn, &other, token, now).is_err());
        let (payload, _) = token.split_once('.').unwrap();
        assert!(verify(conn, &signer, payload, now).is_err());
        assert!(verify(conn, &signer, &format!("{token}x"), now).is_err());
        assert!(verify(conn, &signer, "", now).is_err());
        assert!(verify(conn, &signer, &format!("{token}.extra"), now).is_ok());
    }

    #[test]
    fn a_websocket_ticket_follows_its_session_and_expires_in_five_minutes() {
        let fixtures = fixtures();
        let signer = fixture_signer(&fixtures);
        let store = Store::open_memory().unwrap();
        let conn = store.connection();
        let ticket = &fixtures["signed"]["websocket"];
        let token = ticket["token"].as_str().unwrap();
        let sid = ticket["claims"]["sid"].as_str().unwrap();
        let iat = ticket["claims"]["iat"].as_i64().unwrap();
        insert(conn, sid, "2999-01-01T00:00:00.000Z");
        let verified = verify_websocket_token(conn, &signer, token, iat + 1).unwrap();
        assert_eq!(verified.audience.as_deref(), Some("rpc"));
        assert!(
            verify_websocket_token(conn, &signer, token, iat + WEBSOCKET_TOKEN_TTL_MS).is_err()
        );
        let (issued, expires) = issue_websocket_token(&signer, sid, Some("rpc"), iat).unwrap();
        assert_eq!(issued, token);
        assert_eq!(expires, iat + 300_000);
        assert!(
            verify(conn, &signer, token, iat + 1).is_err(),
            "a ticket is not a session token"
        );
        assert!(revoke(conn, sid, iat).unwrap());
        assert!(verify_websocket_token(conn, &signer, token, iat + 1).is_err());
    }

    #[test]
    fn issuing_can_replace_the_previous_session_of_the_same_method() {
        let signer = Signer::from_bytes(&[3; 32]);
        let store = Store::open_memory().unwrap();
        let conn = store.connection();
        let scopes = vec!["orchestration:read"];
        let first = issue(
            conn,
            &signer,
            IssueInput::new("desktop-bootstrap", METHOD_BEARER, scopes.clone()),
        )
        .unwrap();
        let mut again = IssueInput::new("desktop-bootstrap", METHOD_BEARER, scopes);
        again.replace_active_for_subject = true;
        let second = issue(conn, &signer, again).unwrap();
        assert_eq!(second.replaced, [first.session_id.clone()]);
        assert!(verify(conn, &signer, &first.token, now_ms()).is_err());
        assert!(verify(conn, &signer, &second.token, now_ms()).is_ok());
        assert_eq!(list_active(conn, now_ms(), &[]).unwrap().len(), 1);
        assert_eq!(
            revoke_all_except(conn, "nobody", now_ms()).unwrap().len(),
            1
        );
    }

    #[test]
    fn iso_round_trips_and_orders_as_text() {
        let ms = 1_767_225_600_123;
        assert_eq!(iso(ms), "2026-01-01T00:00:00.123Z");
        assert_eq!(parse_iso(&iso(ms)), Some(ms));
        assert!(iso(ms) < iso(ms + 1));
    }

    #[test]
    fn the_signing_key_is_created_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let first = Signer::open(dir.path()).unwrap();
        let second = Signer::open(dir.path()).unwrap();
        assert_eq!(first.sign("payload"), second.sign("payload"));
        let key = std::fs::read(dir.path().join("secrets/server-signing-key.bin")).unwrap();
        assert_eq!(key.len(), 32);
    }

    #[test]
    fn scope_tables_follow_the_contracts() {
        assert_eq!(ALL_SCOPES.len(), 18);
        assert_eq!(STANDARD_CLIENT_SCOPES.len(), 16);
        assert_eq!(ADMINISTRATIVE_CLIENT_SCOPES.len(), 17);
        assert_eq!(grant_scope("review:write"), None);
        assert_eq!(scope_static("review:write"), Some("review:write"));
        assert_eq!(
            legacy_scopes(&ADMINISTRATIVE_CLIENT_SCOPES),
            [
                "orchestration:read",
                "orchestration:operate",
                "terminal:operate",
                "relay:read",
                "access:read",
                "access:write",
                "relay:write"
            ]
        );
        let mut administrative = ADMINISTRATIVE_CLIENT_SCOPES.to_vec();
        let mut owner = crate::services::OWNER_PERMISSIONS.to_vec();
        administrative.sort_unstable();
        owner.sort_unstable();
        assert_eq!(administrative, owner);
    }
}
