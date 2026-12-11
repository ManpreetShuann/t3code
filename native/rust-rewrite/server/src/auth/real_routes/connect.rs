//! `/api/connect/*` and `/api/t3-connect/*`, as `cloud/http.ts` serves them.
//!
//! This server never links to T3 Connect: it holds no relay secrets, no tunnel
//! runtime and no cloud mint key. Each route therefore answers what the
//! original answers for an environment that was never linked, and the routes
//! whose work is the relay round trip itself are refused after the scope check.

use std::sync::{Mutex, OnceLock};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};

use super::{Caller, caller};
use crate::auth::{BrowserAuth, no_store, real_http, sessions};

const RELAY_READ: &str = "relay:read";
const RELAY_WRITE: &str = "relay:write";
const RELAY_CONFIGURE: &str = "relay:configure";

/// `ConnectReachability.latest`.
fn latest() -> &'static Mutex<Option<Value>> {
    static LATEST: OnceLock<Mutex<Option<Value>>> = OnceLock::new();
    LATEST.get_or_init(|| Mutex::new(None))
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/connect/link-proof", post(link_proof))
        .route("/api/connect/relay-config", post(relay_config))
        .route("/api/connect/link-state", get(link_state))
        .route("/api/connect/reachability", post(check_reachability))
        .route("/api/connect/unlink", post(unlink))
        .route("/api/connect/preferences", post(preferences))
        .route(
            "/api/connect/live-activity-preference",
            post(live_activity_preference),
        )
        .route("/api/t3-connect/health", post(health))
        .route("/api/t3-connect/mint-credential", post(mint_credential))
}

fn message(status: StatusCode, tag: &str, text: &str) -> Response {
    no_store((status, Json(json!({"_tag": tag, "message": text}))))
}

/// `CloudLink.credential` responses are never cached.
fn credential(status: StatusCode, body: Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        axum::http::header::PRAGMA,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    response
}

fn unavailable(what: &str) -> Response {
    message(
        StatusCode::INTERNAL_SERVER_ERROR,
        "EnvironmentHttpInternalServerError",
        &format!("T3 Connect {what} is not available on this server."),
    )
}

fn scoped(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    permission: &'static str,
) -> Result<Caller, Response> {
    let caller = caller(auth, headers)?;
    caller.require(permission)?;
    Ok(caller)
}

async fn link_proof(State(auth): State<BrowserAuth>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(response) = scoped(&auth, &headers, RELAY_CONFIGURE) {
        return response;
    }
    if let Err(response) = real_http::parse_json(&body) {
        return response;
    }
    unavailable("link proofs")
}

async fn relay_config(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = scoped(&auth, &headers, RELAY_CONFIGURE) {
        return response;
    }
    if let Err(response) = real_http::parse_json(&body) {
        return response;
    }
    unavailable("relay configuration")
}

async fn link_state(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    let caller = match scoped(&auth, &headers, RELAY_READ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let linkable_here =
        caller.principal.holds(RELAY_CONFIGURE) && caller.principal.holds(RELAY_WRITE);
    let mut state = json!({
        "linked": false,
        "linkRevoked": false,
        "cloudUserId": null,
        "relayUrl": null,
        "relayIssuer": null,
        "managedTunnelActive": false,
        "publishAgentActivity": false,
        "holdWebhooksWhileOffline": false,
        "linkableHere": linkable_here,
    });
    if let Some(reachability) = latest().lock().ok().and_then(|latest| latest.clone())
        && let Some(state) = state.as_object_mut()
    {
        state.insert("reachability".into(), reachability);
    }
    no_store(Json(state))
}

async fn check_reachability(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if let Err(response) = scoped(&auth, &headers, RELAY_READ) {
        return response;
    }
    let result = json!({
        "status": "unreachable",
        "checkedAt": sessions::iso(sessions::now_ms()),
        "cause": "not_linked",
        "reason": "The server has not set up a T3 Connect tunnel.",
        "hint": null,
        "fix": "Run `t3 connect`, then restart T3 Code so it applies the link.",
    });
    if let Ok(mut latest) = latest().lock() {
        *latest = Some(result.clone());
    }
    no_store(Json(result))
}

async fn unlink(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if let Err(response) = scoped(&auth, &headers, RELAY_WRITE) {
        return response;
    }
    no_store(Json(
        json!({"ok": true, "endpointRuntimeStatus": {"status": "disabled"}}),
    ))
}

async fn preferences(State(auth): State<BrowserAuth>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(response) = scoped(&auth, &headers, RELAY_WRITE) {
        return response;
    }
    match real_http::parse_json(&body) {
        Ok(payload)
            if payload
                .get("publishAgentActivity")
                .is_some_and(Value::is_boolean) =>
        {
            unavailable("preferences")
        }
        Ok(_) => real_http::decode_error(),
        Err(response) => response,
    }
}

/// An environment with no link has no cloud user to update, so the original
/// answers `{ ok: false }` without contacting a relay.
async fn live_activity_preference(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = scoped(&auth, &headers, RELAY_WRITE) {
        return response;
    }
    match real_http::parse_json(&body) {
        Ok(payload)
            if payload
                .get("liveActivitiesEnabled")
                .is_some_and(Value::is_boolean) =>
        {
            no_store(Json(json!({"ok": false})))
        }
        Ok(_) => real_http::decode_error(),
        Err(response) => response,
    }
}

/// Both relay-signed routes read the cloud mint key first, and an unlinked
/// environment has none installed.
fn mint_key_missing() -> Response {
    credential(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({
            "_tag": "EnvironmentHttpInternalServerError",
            "message": "Cloud mint public key is not installed for this environment.",
        }),
    )
}

async fn health(body: Bytes) -> Response {
    match real_http::parse_json(&body) {
        Ok(payload) if payload.get("proof").is_some_and(Value::is_string) => mint_key_missing(),
        Ok(_) => real_http::decode_error(),
        Err(response) => response,
    }
}

async fn mint_credential(body: Bytes) -> Response {
    match real_http::parse_json(&body) {
        Ok(payload) if payload.get("proof").is_some_and(Value::is_string) => mint_key_missing(),
        Ok(_) => real_http::decode_error(),
        Err(response) => response,
    }
}
