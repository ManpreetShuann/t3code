//! `/api/hooks/:hookId/:token`, as `scheduledTasks/webhookRoute.ts` serves it.
//!
//! The route carries no session: the URL token is the credential, and a wrong
//! token is indistinguishable from an unknown hook. Everything up to the
//! signature check is ported. A delivery that passes it would be filtered,
//! rate limited, deduplicated, rendered into a prompt and started as a run by
//! `ScheduledTaskService.triggerWebhook`, which needs the orchestration engine
//! this server does not host, so it is refused with a 503 and not logged.

use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, alphabet, engine};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{
    auth::BrowserAuth,
    services::scheduled::{
        schedule::Schedule,
        store::{Store, Task},
    },
};

/// `WEBHOOK_MAX_BODY_BYTES`: the relay enforces the same cap.
pub const WEBHOOK_MAX_BODY_BYTES: usize = 1024 * 1024;
const OUTCOME_HEADER: HeaderName = HeaderName::from_static("x-t3-hook-outcome");
/// `Workflows.HOOK_PREFIX`.
const WORKFLOW_HOOK_PREFIX: &str = "wf-";
const HOOK_ROUTE: &str = "/api/hooks/{hook_id}/{token}";

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(
        HOOK_ROUTE,
        get(deliver).post(deliver).put(deliver).patch(deliver),
    )
}

fn reply(
    status: u16,
    body: Value,
    outcome: &str,
    extra: &[(&'static str, &'static str)],
) -> Response {
    let mut response = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        axum::Json(body),
    )
        .into_response();
    let headers = response.headers_mut();
    for (name, value) in extra {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    if let Ok(value) = HeaderValue::from_str(outcome) {
        headers.insert(OUTCOME_HEADER, value);
    }
    response
}

fn error(status: u16, code: &str, outcome: &str) -> Response {
    reply(status, json!({ "error": code }), outcome, &[])
}

/// `constantTimeEquals`: both sides are hashed so length does not leak.
fn constant_time_equals(left: &str, right: &str) -> bool {
    let left: [u8; 32] = Sha256::digest(left).into();
    let right: [u8; 32] = Sha256::digest(right).into();
    bool::from(left.ct_eq(&right))
}

/// `Hex.decode` of effect: even length, hex digits only.
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    hex::decode(text).ok()
}

/// `Base64.decode` of effect: the standard alphabet, padded, with trailing bits ignored.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    const LENIENT: engine::GeneralPurpose = engine::GeneralPurpose::new(
        &alphabet::STANDARD,
        engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(engine::DecodePaddingMode::RequireCanonical),
    );
    LENIENT.decode(text).ok()
}

/// `verifyWebhookSignature`: HMAC-SHA256 of the body under the task's secret.
pub fn verify_signature(
    header_name: &str,
    prefix: &str,
    encoding: &str,
    secret: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> bool {
    let wanted = header_name.to_lowercase();
    let Some((_, received)) = headers.iter().find(|(name, _)| *name == wanted) else {
        return false;
    };
    let value = js_trim(received);
    if !prefix.is_empty() && !value.to_lowercase().starts_with(&prefix.to_lowercase()) {
        return false;
    }
    // `slice(prefix.length)` counts UTF-16 units; a prefix that matches case-insensitively
    // is the same length in both cases for the ASCII prefixes signatures use.
    let candidate: String = value.chars().skip(prefix.chars().count()).collect();
    let tag = if encoding == "hex" {
        decode_hex(&candidate.to_lowercase())
    } else {
        decode_base64(&candidate)
    };
    let Some(tag) = tag else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&tag).is_ok()
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|character: char| character.is_whitespace() || character == '\u{feff}')
}

async fn deliver(
    State(auth): State<BrowserAuth>,
    method: Method,
    Path((hook_id, token)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // The router answers HEAD with the GET route; link checkers probe with HEAD.
    if method == Method::HEAD {
        return reply(
            405,
            json!({ "error": "method_not_allowed" }),
            "method_not_allowed",
            &[("allow", "GET, POST, PUT, PATCH")],
        );
    }
    // `Number(header ?? "0")`.
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .map(|value| value.to_str().unwrap_or("NaN").trim())
        .map_or(Some(0.0), |text| {
            if text.is_empty() {
                Some(0.0)
            } else {
                text.parse::<f64>().ok().filter(|number| number.is_finite())
            }
        });
    if declared.is_none_or(|length| length > WEBHOOK_MAX_BODY_BYTES as f64) {
        return error(413, "body_too_large", "body_too_large");
    }
    let Ok(body) = axum::body::to_bytes(body, WEBHOOK_MAX_BODY_BYTES).await else {
        return error(413, "body_too_large_or_unreadable", "body_too_large");
    };
    let Some(lane) = auth.workspace_services.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // The workflows service this server runs holds no hook, so a workflow hook is one that is not there.
    if hook_id.starts_with(WORKFLOW_HOOK_PREFIX) {
        return error(404, "hook_not_found", "not_found");
    }
    let state_dir = lane.state_dir.clone();
    let lookup = tokio::task::spawn_blocking(move || {
        let store = Store::open(&state_dir).ok()?;
        store.find(&hook_id).ok()
    })
    .await
    .ok()
    .flatten();
    let Some(found) = lookup else {
        return error(500, "internal_error", "error");
    };
    // A wrong token is indistinguishable from an unknown hook.
    let Some(row) = found.filter(|row| {
        row.webhook_token
            .as_deref()
            .is_some_and(|stored| constant_time_equals(&token, stored))
    }) else {
        return error(404, "hook_not_found", "not_found");
    };
    let task: &Task = &row.task;
    let Schedule::Webhook(webhook) = &task.schedule else {
        return error(404, "hook_not_found", "not_found");
    };
    if !task.enabled {
        return error(409, "hook_disabled", "disabled");
    }
    if let Some(signature) = &webhook.signature {
        let received: Vec<(String, String)> = headers
            .iter()
            .filter(|(name, _)| *name != header::COOKIE)
            .filter_map(|(name, value)| {
                Some((
                    name.as_str().to_lowercase(),
                    value.to_str().ok()?.to_owned(),
                ))
            })
            .collect();
        let verified = row.webhook_secret.as_deref().is_some_and(|secret| {
            verify_signature(
                &signature.header,
                &signature.prefix,
                &signature.encoding,
                secret,
                &received,
                &body,
            )
        });
        if !verified {
            return error(401, "invalid_signature", "rejected_signature");
        }
    }
    error(503, "delivery_unavailable", "error")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::scheduled::WEBHOOK_ROUTE_PREFIX;

    fn signed(secret: &str, body: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        mac.finalize().into_bytes().to_vec()
    }

    #[test]
    fn route_matches_the_path_tasks_advertise() {
        assert!(HOOK_ROUTE.starts_with(&format!("{WEBHOOK_ROUTE_PREFIX}/")));
    }

    #[test]
    fn signatures_follow_the_original_encodings() {
        let tag = signed("shh", b"body");
        let hex = hex::encode(&tag);
        let base64 = base64::engine::general_purpose::STANDARD.encode(&tag);
        let header = |value: String| vec![("x-sig".to_owned(), value)];
        let check = |encoding: &str, prefix: &str, value: String| {
            verify_signature("X-Sig", prefix, encoding, "shh", &header(value), b"body")
        };
        assert!(check(
            "hex",
            "sha256=",
            format!("SHA256={}", hex.to_uppercase())
        ));
        assert!(check("hex", "", format!("  {hex} ")));
        assert!(check("base64", "v1,", format!("v1,{base64}")));
        assert!(!check("hex", "sha256=", hex.clone()));
        assert!(!check("hex", "", hex[..hex.len() - 1].to_owned()));
        assert!(!check(
            "base64",
            "",
            base64.trim_end_matches('=').to_owned()
        ));
        assert!(!verify_signature(
            "X-Sig",
            "",
            "hex",
            "other",
            &header(hex),
            b"body"
        ));
        assert!(!verify_signature("X-Sig", "", "hex", "shh", &[], b"body"));
    }
}
