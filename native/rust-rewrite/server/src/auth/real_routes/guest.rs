//! `/api/guest/*`, as `guest/http.ts` serves it to a guest's browser.
//!
//! A guest link only opens through T3 Connect: a share records the Connect
//! hostname that was serving it, and `GuestShareService.authorize` refuses
//! every token whose share is not served by the hostname the running tunnel
//! reports. This server has no tunnel, so no token can ever authorize, and
//! `guestShare.create` already answers `connect_unavailable`. Each route
//! therefore does what the original does up to that check (path and body
//! validation, the order of checks, the headers) and answers the refusal the
//! service gives. A token is `invalid` unless it carries this server's
//! signature, in which case its share cannot be live and the answer is
//! `inactive`; an invite for a share the store no longer holds would be
//! `invalid` in the original, and is `inactive` here.

use axum::{
    Router,
    body::Body,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::{auth::BrowserAuth, services::orch_engine::guest::failure};

const JSON_MAX_BODY_BYTES: usize = 64 * 1024;
const NAME_MAX_LENGTH: usize = 40;
const SIGNING_SECRET: &str = "guest-share-signing-key.bin";
const INVITE_SIGNATURE_BYTES: usize = 16;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/guest/redeem", post(redeem))
        .route("/api/guest/session", get(session))
        .route("/api/guest/messages", post(messages))
        .route("/api/guest/stream", get(stream))
        .route("/api/guest/render", get(item_route))
        .route("/api/guest/item", get(item_route))
        .route("/api/guest/history", get(history))
        .route("/api/guest/command-output", get(item_route))
        .route("/api/guest/attachment", get(attachment))
        .route("/api/guest/media", get(media))
}

#[derive(Clone, Copy)]
enum Reason {
    Invalid,
    Inactive,
    TooLarge,
}

impl Reason {
    fn code(self) -> &'static str {
        match self {
            Reason::Invalid => "invalid",
            Reason::Inactive => "inactive",
            Reason::TooLarge => "too_large",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Reason::Invalid => "This guest link is not valid.",
            Reason::Inactive => failure::INACTIVE,
            Reason::TooLarge => "Attached files can total up to 10 MB per message.",
        }
    }

    fn status(self) -> StatusCode {
        match self {
            Reason::TooLarge => StatusCode::BAD_REQUEST,
            _ => StatusCode::FORBIDDEN,
        }
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn refusal(reason: Reason) -> Response {
    no_store(
        (
            reason.status(),
            axum::Json(json!({ "reason": reason.code(), "message": reason.message() })),
        )
            .into_response(),
    )
}

fn bad_request() -> Response {
    no_store(
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({
                "reason": "invalid",
                "message": "The request was not valid.",
            })),
        )
            .into_response(),
    )
}

fn query_value(query: &Option<String>, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// `sessionFor`: the cookie of the share the request names.
fn session_token(headers: &HeaderMap, query: &Option<String>) -> String {
    let Some(share) = query_value(query, "share") else {
        return String::new();
    };
    let wanted = format!("t3_guest_{share}");
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            (name.trim() == wanted).then(|| value.trim().to_owned())
        })
        .unwrap_or_default()
}

fn tag(key: &[u8], payload: &str) -> Option<Vec<u8>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(payload.as_bytes());
    Some(mac.finalize().into_bytes().to_vec())
}

fn is_entity_id(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

/// `GuestShareService.authorize` on a server without a Connect hostname.
fn refused(state_dir: &std::path::Path, token: &str, invite: bool) -> Reason {
    let mut parts = token.split('.');
    let (Some(payload), Some(signature), None) = (parts.next(), parts.next(), parts.next()) else {
        return Reason::Invalid;
    };
    if payload.is_empty() || signature.is_empty() {
        return Reason::Invalid;
    }
    let Ok(key) = std::fs::read(state_dir.join("secrets").join(SIGNING_SECRET)) else {
        return Reason::Invalid;
    };
    if key.is_empty() {
        return Reason::Invalid;
    }
    let Ok(presented) = URL_SAFE_NO_PAD.decode(signature) else {
        return Reason::Invalid;
    };
    let genuine = if invite {
        tag(&key, &format!("guest-invite:{payload}")).is_some_and(|expected| {
            let truncated = &expected[..INVITE_SIGNATURE_BYTES];
            presented.len() == INVITE_SIGNATURE_BYTES && bool::from(presented.ct_eq(truncated))
        })
    } else {
        tag(&key, payload).is_some_and(|expected| {
            presented.len() == expected.len() && bool::from(presented.ct_eq(&expected))
        })
    };
    if !genuine {
        return Reason::Invalid;
    }
    if invite {
        return Reason::Inactive;
    }
    let claims = URL_SAFE_NO_PAD
        .decode(payload)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    match claims {
        Some(claims)
            if claims.get("kind").and_then(Value::as_str) == Some("session")
                && is_entity_id(claims.get("threadId"))
                && is_entity_id(claims.get("shareId")) =>
        {
            Reason::Inactive
        }
        _ => Reason::Invalid,
    }
}

fn state_dir(auth: &BrowserAuth) -> Option<std::path::PathBuf> {
    auth.workspace_services
        .as_ref()
        .map(|lane| lane.state_dir.clone())
}

fn session_refusal(auth: &BrowserAuth, headers: &HeaderMap, query: &Option<String>) -> Response {
    let Some(state_dir) = state_dir(auth) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    refusal(refused(&state_dir, &session_token(headers, query), false))
}

fn has(query: &Option<String>, name: &str) -> bool {
    query_value(query, name).is_some_and(|value| !value.is_empty())
}

/// `GuestRedeemRequest`: both fields are trimmed text, the name one short line.
fn decoded_redeem(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let credential = value.get("credential")?.as_str()?.trim();
    let name = value.get("name")?.as_str()?.trim();
    let breaking = |character: char| {
        character.is_control()
            || matches!(
                character,
                '\u{2028}' | '\u{2029}' | '\u{61c}' | '\u{200e}' | '\u{200f}'
            )
            || ('\u{202a}'..='\u{202e}').contains(&character)
            || ('\u{2066}'..='\u{2069}').contains(&character)
    };
    if credential.is_empty()
        || name.is_empty()
        || name.encode_utf16().count() > NAME_MAX_LENGTH
        || name.chars().any(breaking)
    {
        return None;
    }
    Some(credential.to_owned())
}

async fn redeem(State(auth): State<BrowserAuth>, headers: HeaderMap, body: Body) -> Response {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .unwrap_or(0.0);
    if declared > JSON_MAX_BODY_BYTES as f64 {
        return bad_request();
    }
    let Ok(bytes) = axum::body::to_bytes(body, JSON_MAX_BODY_BYTES).await else {
        return bad_request();
    };
    let Some(credential) = decoded_redeem(&bytes) else {
        return bad_request();
    };
    let Some(state_dir) = state_dir(&auth) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    refusal(refused(&state_dir, &credential, true))
}

async fn session(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    session_refusal(&auth, &headers, &query)
}

async fn messages(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    session_refusal(&auth, &headers, &query)
}

async fn stream(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    session_refusal(&auth, &headers, &query)
}

/// Render, item and command output each name one item.
async fn item_route(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !has(&query, "item") {
        return bad_request();
    }
    session_refusal(&auth, &headers, &query)
}

async fn history(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !has(&query, "cursor") {
        return bad_request();
    }
    session_refusal(&auth, &headers, &query)
}

async fn attachment(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !has(&query, "id") {
        return bad_request();
    }
    session_refusal(&auth, &headers, &query)
}

async fn media(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    if !has(&query, "path") {
        return bad_request();
    }
    session_refusal(&auth, &headers, &query)
}
