//! The auth HTTP routes of the persisted authority.
//!
//! Ports the `auth` endpoint group of `auth/http.ts` with the request and
//! response shapes of `packages/contracts/src/environmentHttp.ts`.

use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use t3_native_protocol::{AUTH_BROWSER_SESSION_PATH, AUTH_SESSION_PATH, AuthDescriptor};
use uuid::Uuid;

use super::{
    BrowserAuth, Session,
    real::{Failure, Presented, Principal, RealAuth, client_metadata, presented},
    sessions::{grant_scope, intern_scopes, iso, legacy_scopes, now_ms},
};

const SESSION_METHODS: &[&str] = &[METHOD_COOKIE, METHOD_BEARER];
const METHOD_COOKIE: &str = "browser-session-cookie";
const METHOD_BEARER: &str = "bearer-access-token";
const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const BOOTSTRAP_TOKEN_TYPE: &str = "urn:t3:params:oauth:token-type:environment-bootstrap";
const MAX_CACHED_SESSIONS: usize = 256;

/// What a handler may read of a verified session: the exact grant of the row.
#[derive(Clone, Copy)]
pub(super) struct Granted {
    pub legacy: &'static [&'static str],
    pub permissions: &'static [&'static str],
    pub method: &'static str,
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(AUTH_SESSION_PATH, get(get_session))
        .route(AUTH_BROWSER_SESSION_PATH, post(create_browser_session))
        .route("/oauth/token", post(token_exchange))
        .route("/api/auth/websocket-ticket", post(ticket_for_either))
        .route("/api/auth/websocket-ticket/media", post(ticket_for_media))
        .route("/api/auth/pairing-token", post(pairing_token))
        .route("/api/auth/pairing-links/revoke", post(revoke_pairing_link))
        .route("/api/auth/clients/revoke", post(revoke_client))
        .route(
            "/api/auth/clients/revoke-others",
            post(revoke_other_clients),
        )
        .route(
            "/api/auth/connect-devices/approve",
            post(approve_connect_device),
        )
        .route(
            "/api/auth/connect-devices/revoke",
            post(revoke_connect_device),
        )
}

pub(super) fn trace_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn credential_headers<T: IntoResponse>(body: T) -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::PRAGMA, "no-cache"),
        ],
        body,
    )
        .into_response()
}

pub(super) fn tagged(status: StatusCode, tag: &str, code: &str, extra: Value) -> Response {
    let mut body = json!({"_tag": tag, "code": code, "traceId": trace_id()});
    if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
        body.extend(extra.clone());
    }
    super::no_store((status, Json(body)))
}

/// `legacyParents` of contracts `auth.ts`, for `authScopeRequiredResponse`.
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

/// The tagged error body for `failure`; `internal_reason` names what failed
/// when the storage layer did.
pub(super) fn failure_response(failure: Failure, internal_reason: &str) -> Response {
    match failure {
        Failure::Missing => tagged(
            StatusCode::UNAUTHORIZED,
            "EnvironmentAuthInvalidError",
            "auth_invalid",
            json!({"reason": "missing_credential"}),
        ),
        Failure::Invalid => tagged(
            StatusCode::UNAUTHORIZED,
            "EnvironmentAuthInvalidError",
            "auth_invalid",
            json!({"reason": "invalid_credential"}),
        ),
        Failure::DpopChallenge(reason) => {
            let mut extra = json!({"reason": "invalid_credential"});
            if let (Some(reason), Some(extra)) = (reason, extra.as_object_mut()) {
                extra.insert("dpopFailureReason".into(), reason.into());
            }
            let mut response = tagged(
                StatusCode::UNAUTHORIZED,
                "EnvironmentAuthInvalidError",
                "auth_invalid",
                extra,
            );
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("DPoP"));
            response
        }
        Failure::ScopeRequired(permission) => tagged(
            StatusCode::FORBIDDEN,
            "EnvironmentScopeRequiredError",
            "insufficient_scope",
            json!({
                "requiredScope": legacy_parent(permission),
                "requiredPermission": permission,
            }),
        ),
        Failure::BadRequest(reason) => tagged(
            StatusCode::BAD_REQUEST,
            "EnvironmentRequestInvalidError",
            "invalid_request",
            json!({"reason": reason}),
        ),
        Failure::Forbidden(reason) => tagged(
            StatusCode::FORBIDDEN,
            "EnvironmentOperationForbiddenError",
            "operation_forbidden",
            json!({"reason": reason}),
        ),
        Failure::Internal => tagged(
            StatusCode::INTERNAL_SERVER_ERROR,
            "EnvironmentInternalError",
            "internal_error",
            json!({"reason": internal_reason}),
        ),
    }
}

/// A payload that does not decode: the original answers `HttpApiDecodeError`.
pub(super) fn decode_error() -> Response {
    super::no_store((
        StatusCode::BAD_REQUEST,
        Json(json!({
            "_tag": "HttpApiDecodeError",
            "issues": [],
            "message": "The request payload could not be decoded.",
        })),
    ))
}

fn descriptor_json(real: &RealAuth) -> Value {
    json!({
        "policy": real.policy,
        "bootstrapMethods": real.bootstrap_methods,
        "sessionMethods": SESSION_METHODS,
        "sessionCookieName": real.cookie_name,
        "serverUpdateScope": "environment:maintain",
    })
}

/// The descriptor the RPC `server.getConfig` snapshot carries.
pub(super) fn descriptor(real: &RealAuth) -> AuthDescriptor {
    AuthDescriptor {
        policy: real.policy,
        bootstrap_methods: real.bootstrap_methods,
        session_methods: SESSION_METHODS,
        session_cookie_name: real.cookie_name.clone(),
    }
}

/// Who a request is, or the response to refuse it with.
pub(super) fn local(
    auth: &BrowserAuth,
    headers: &HeaderMap,
) -> Result<std::sync::Arc<RealAuth>, Response> {
    if !auth.local_request(headers) {
        return Err(super::no_store(StatusCode::FORBIDDEN));
    }
    auth.real
        .clone()
        .ok_or_else(|| super::no_store(StatusCode::SERVICE_UNAVAILABLE))
}

pub(super) fn authenticated(
    real: &RealAuth,
    headers: &HeaderMap,
    internal_reason: &str,
) -> Result<Principal, Response> {
    real.authenticate(headers)
        .map_err(|failure| failure_response(failure, internal_reason))
}

pub(super) fn parse_json(body: &Bytes) -> Result<Value, Response> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(body).map_err(|_| decode_error())
}

/// A string field the original declares as `TrimmedNonEmptyString`.
pub(super) fn trimmed(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

async fn get_session(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    match real.authenticate(&headers) {
        Ok(principal) => super::no_store(Json(json!({
            "authenticated": true,
            "auth": descriptor_json(&real),
            "scopes": legacy_scopes(&principal.scopes),
            "permissions": principal.scopes,
            "sessionMethod": principal.method,
            "sessionId": principal.session_id,
            "expiresAt": iso(principal.expires_at_ms),
        }))),
        Err(Failure::Internal) => failure_response(Failure::Internal, "internal_error"),
        Err(_) => super::no_store(Json(json!({
            "authenticated": false,
            "auth": descriptor_json(&real),
        }))),
    }
}

/// `Cookies.set` with `sessionCookieOptions`: `Secure` only behind a TLS proxy.
fn session_cookie(headers: &HeaderMap, name: &str, token: &str, expires_at_ms: i64) -> String {
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("https"));
    format!(
        "{name}={token}; Path=/; Expires={}; HttpOnly; SameSite=Lax{}",
        http_date(expires_at_ms),
        if secure { "; Secure" } else { "" }
    )
}

/// An RFC 7231 date: `Tue, 15 Nov 1994 08:12:31 GMT`.
fn http_date(ms: i64) -> String {
    let date = time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000))
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        DAYS[usize::from(date.weekday().number_days_from_monday())],
        date.day(),
        MONTHS[usize::from(u8::from(date.month())) - 1],
        date.year(),
        date.hour(),
        date.minute(),
        date.second()
    )
}

fn peer(auth: &BrowserAuth) -> &str {
    auth.shared
        .authority
        .rsplit_once(':')
        .map_or(auth.shared.authority.as_str(), |(host, _)| host)
}

async fn create_browser_session(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let Ok(body) = parse_json(&body) else {
        return decode_error();
    };
    let Some(credential) = body.get("credential").and_then(trimmed) else {
        return decode_error();
    };
    let previous = super::session_cookie(&headers, &real.cookie_name);
    let client = client_metadata(&headers, peer(&auth), None, None, None);
    match real.browser_session(credential, client, previous) {
        Ok(issued) => {
            let mut response = credential_headers(Json(json!({
                "authenticated": true,
                "scopes": legacy_scopes(&issued.scopes),
                "permissions": issued.scopes,
                "sessionMethod": issued.method,
                "expiresAt": iso(issued.expires_at_ms),
            })));
            if let Ok(cookie) = HeaderValue::from_str(&session_cookie(
                &headers,
                &real.cookie_name,
                &issued.token,
                issued.expires_at_ms,
            )) {
                response.headers_mut().append(header::SET_COOKIE, cookie);
            }
            response
        }
        Err(failure) => failure_response(failure, "browser_session_issuance_failed"),
    }
}

/// `parseOAuthScope`: space-separated visible-ASCII tokens, deduplicated.
fn parse_oauth_scope(value: &str) -> Option<Vec<&str>> {
    if value.is_empty() {
        return None;
    }
    let mut scopes: Vec<&str> = Vec::new();
    for scope in value.split(' ') {
        if scope.is_empty()
            || !scope.bytes().all(|byte| {
                byte == 0x21 || (0x23..=0x5b).contains(&byte) || (0x5d..=0x7e).contains(&byte)
            })
        {
            return None;
        }
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    Some(scopes)
}

async fn token_exchange(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let form: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(&body).into_owned().collect();
    let field = |name: &str| {
        form.get(name)
            .map(|value| value.trim())
            .filter(|v| !v.is_empty())
    };
    let (Some(TOKEN_EXCHANGE_GRANT), Some(subject_token), Some(subject_type)) = (
        field("grant_type"),
        field("subject_token"),
        field("subject_token_type"),
    ) else {
        return decode_error();
    };
    if !matches!(subject_type, BOOTSTRAP_TOKEN_TYPE | ACCESS_TOKEN_TYPE)
        || field("requested_token_type") != Some(ACCESS_TOKEN_TYPE)
        || form
            .get("scope")
            .is_some_and(|value| value.trim().is_empty())
        || form
            .get("client_label")
            .is_some_and(|v| v.trim().is_empty())
        || form.get("client_os").is_some_and(|v| v.trim().is_empty())
        || field("client_device_type").is_some_and(|value| {
            !matches!(value, "desktop" | "mobile" | "tablet" | "bot" | "unknown")
        })
    {
        return decode_error();
    }
    let requested: Option<Vec<&'static str>> = match field("scope") {
        None => None,
        Some(scope) => match parse_oauth_scope(scope) {
            Some(names) => {
                let known: Vec<_> = names.iter().filter_map(|name| grant_scope(name)).collect();
                if known.is_empty() {
                    return failure_response(Failure::BadRequest("invalid_scope"), "");
                }
                Some(known)
            }
            None => return failure_response(Failure::BadRequest("invalid_scope"), ""),
        },
    };
    // A DPoP proof cannot be verified here, so it is refused rather than trusted.
    if headers.contains_key("dpop") {
        return failure_response(Failure::DpopChallenge(Some("invalid_proof")), "");
    }
    if subject_type == ACCESS_TOKEN_TYPE {
        return credential_headers(failure_response(
            if requested.is_some() {
                Failure::BadRequest("invalid_scope")
            } else {
                Failure::DpopChallenge(None)
            },
            "",
        ));
    }
    let client = client_metadata(
        &headers,
        peer(&auth),
        field("client_label"),
        field("client_device_type"),
        field("client_os"),
    );
    match real.bootstrap_access_token(subject_token, requested.as_deref(), client) {
        Ok(issued) => credential_headers(Json(json!({
            "access_token": issued.token,
            "issued_token_type": ACCESS_TOKEN_TYPE,
            "token_type": "Bearer",
            "expires_in": ((issued.expires_at_ms - now_ms()) / 1000).max(0),
            "scope": issued.scopes.join(" "),
        }))),
        Err(failure) => {
            credential_headers(failure_response(failure, "access_token_issuance_failed"))
        }
    }
}

/// `webSocketTicket` and `webSocketTicketFor`.
pub(super) fn mint_ticket(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    audience: Option<&str>,
) -> Response {
    let real = match local(auth, headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match real.websocket_ticket(&principal, audience) {
        Ok((ticket, expires_at)) => credential_headers(Json(json!({
            "ticket": ticket,
            "expiresAt": iso(expires_at),
        }))),
        Err(failure) => failure_response(failure, "websocket_ticket_issuance_failed"),
    }
}

async fn ticket_for_either(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    mint_ticket(&auth, &headers, None)
}

async fn ticket_for_media(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    mint_ticket(&auth, &headers, Some("media"))
}

async fn pairing_token(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, &headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Ok(body) = parse_json(&body) else {
        return decode_error();
    };
    let Some(fields) = body.as_object() else {
        return decode_error();
    };
    // MCP approval and peer-link credentials are not issued by this server.
    if fields.contains_key("access") || fields.contains_key("purpose") {
        return decode_error();
    }
    let label = match fields.get("label") {
        None => None,
        Some(value) => match trimmed(value) {
            Some(label) => Some(label),
            None => return decode_error(),
        },
    };
    let scopes = match fields.get("scopes") {
        None => None,
        Some(Value::Array(names)) => {
            let mut scopes = Vec::new();
            for name in names {
                match name.as_str().and_then(grant_scope) {
                    Some(scope) => scopes.push(scope),
                    None => return decode_error(),
                }
            }
            Some(scopes)
        }
        Some(_) => return decode_error(),
    };
    match real.pairing_credential(&principal, scopes, label) {
        Ok(link) => {
            let mut result = json!({
                "id": link.id,
                "credential": link.credential,
                "expiresAt": iso(link.expires_at_ms),
            });
            if let (Some(label), Some(result)) = (link.label, result.as_object_mut()) {
                result.insert("label".into(), label.into());
            }
            credential_headers(Json(result))
        }
        Err(failure) => failure_response(failure, "pairing_credential_issuance_failed"),
    }
}

async fn revoke_pairing_link(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, &headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Some(id) = parse_json(&body)
        .ok()
        .and_then(|body| body.get("id").and_then(trimmed).map(str::to_owned))
    else {
        return decode_error();
    };
    match real.revoke_pairing_link(&principal, &id) {
        Ok(revoked) => super::no_store(Json(json!({"revoked": revoked}))),
        Err(failure) => failure_response(failure, "pairing_link_revoke_failed"),
    }
}

async fn revoke_client(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, &headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Some(target) = parse_json(&body)
        .ok()
        .and_then(|body| body.get("sessionId").and_then(trimmed).map(str::to_owned))
    else {
        return decode_error();
    };
    match real.revoke_client(&principal, &target) {
        Ok(revoked) => super::no_store(Json(json!({"revoked": revoked}))),
        Err(failure) => failure_response(failure, "client_session_revoke_failed"),
    }
}

async fn approve_connect_device(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, &headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Some(id) = parse_json(&body).ok().and_then(|body| {
        body.get("pairingLinkId")
            .and_then(trimmed)
            .map(str::to_owned)
    }) else {
        return decode_error();
    };
    match real.approve_connect_device(&principal, &id) {
        Ok(approved) => super::no_store(Json(json!({"approved": approved}))),
        Err(failure) => failure_response(failure, "connect_device_approve_failed"),
    }
}

async fn revoke_connect_device(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, &headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    let Some(thumbprint) = parse_json(&body).ok().and_then(|body| {
        body.get("proofKeyThumbprint")
            .and_then(trimmed)
            .map(str::to_owned)
    }) else {
        return decode_error();
    };
    match real.revoke_connect_device(&principal, &thumbprint) {
        Ok(revoked) => super::no_store(Json(json!({"revoked": revoked}))),
        Err(failure) => failure_response(failure, "connect_device_revoke_failed"),
    }
}

async fn revoke_other_clients(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    let real = match local(&auth, &headers) {
        Ok(real) => real,
        Err(response) => return response,
    };
    let principal = match authenticated(&real, &headers, "internal_error") {
        Ok(principal) => principal,
        Err(response) => return response,
    };
    match real.revoke_other_clients(&principal) {
        Ok(count) => super::no_store(Json(json!({"revokedCount": count}))),
        Err(failure) => failure_response(failure, "client_session_revoke_failed"),
    }
}

/// The handler-facing view of a verified session: the same `Session` the
/// fixture lane keeps, with the grant the database row holds.
fn cached_session(principal: &Principal, digest: [u8; 32], now: Instant) -> Session {
    let remaining = (principal.expires_at_ms - now_ms()).max(0) as u64;
    Session {
        id: Uuid::parse_str(&principal.session_id).unwrap_or_else(|_| Uuid::nil()),
        digest,
        deadline: now + Duration::from_millis(remaining),
        expires_at: iso(principal.expires_at_ms),
        fixture_operate: false,
        fixture_acp_write: false,
        project_metadata_write: false,
        generated_project_composer: false,
        project_acp_drafts: false,
        synthetic_project_chat: false,
        workspace_services: true,
        granted: Some(Granted {
            legacy: intern_scopes(&legacy_scopes(&principal.scopes)),
            permissions: intern_scopes(&principal.scopes),
            method: principal.method,
        }),
    }
}

/// Finds the verified session of the cookie this request carries.
pub(super) fn cached<'a>(
    sessions: &'a [Session],
    headers: &HeaderMap,
    cookie_name: &str,
    now: Instant,
) -> Option<&'a Session> {
    use subtle::ConstantTimeEq as _;
    let cookie = super::session_cookie(headers, cookie_name)?;
    let presented: [u8; 32] = Sha256::digest(cookie).into();
    sessions
        .iter()
        .find(|entry| entry.deadline > now && bool::from(entry.digest.ct_eq(&presented)))
}

/// Verifies the request's credential against the database on every request
/// and hands the result to the older handlers, which read `authenticated_session`.
/// A bearer token reaches them as the session cookie.
pub(super) async fn authenticate(
    State(auth): State<BrowserAuth>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(real) = auth.real.clone()
        && let Some(credential) = presented(request.headers(), &real.cookie_name)
    {
        let token = credential.token().to_owned();
        let bearer = matches!(credential, Presented::Bearer(_));
        let digest: [u8; 32] = Sha256::digest(&token).into();
        let verified = real.authenticate(request.headers());
        if let Ok(mut state) = auth.shared.state.lock() {
            let now = Instant::now();
            state
                .real_sessions
                .retain(|entry| entry.deadline > now && entry.digest != digest);
            if let Ok(principal) = &verified {
                if state.real_sessions.len() >= MAX_CACHED_SESSIONS {
                    state.real_sessions.remove(0);
                }
                state
                    .real_sessions
                    .push(cached_session(principal, digest, now));
            }
        }
        if bearer
            && verified.is_ok()
            && let Ok(cookie) = HeaderValue::from_str(&format!("{}={token}", real.cookie_name))
        {
            request.headers_mut().append(header::COOKIE, cookie);
        }
    }
    next.run(request).await
}
