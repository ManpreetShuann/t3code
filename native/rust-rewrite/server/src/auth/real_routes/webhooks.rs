//! `/api/hooks/:hookId/:token`, as `scheduledTasks/webhookRoute.ts` serves it.
//!
//! The route carries no session: the URL token is the credential, and a wrong
//! token is indistinguishable from an unknown hook. It reads the request and
//! maps what `ScheduledTasks::trigger_webhook` answers to the original's
//! statuses. A task that coalesces deliveries into windows is refused with a
//! 503: that dispatcher is not ported.

use axum::{
    Router,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

use crate::{
    auth::BrowserAuth,
    services::scheduled::{WebhookOutcome, WebhookTrigger, trigger_webhook},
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

async fn deliver(
    State(auth): State<BrowserAuth>,
    method: Method,
    Path((hook_id, token)): Path<(String, String)>,
    RawQuery(query): RawQuery,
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
    let trigger = WebhookTrigger {
        hook_id,
        token,
        method: method.as_str().to_owned(),
        query: query.unwrap_or_default(),
        headers: request_headers(&headers),
        body: body.to_vec(),
    };
    let Ok(outcome) =
        tokio::task::spawn_blocking(move || trigger_webhook(&state_dir, trigger)).await
    else {
        return error(500, "internal_error", "error");
    };
    match outcome {
        WebhookOutcome::Accepted {
            delivery_id,
            outcome,
        } => reply(202, json!({ "deliveryId": delivery_id }), outcome, &[]),
        WebhookOutcome::NotFound => error(404, "hook_not_found", "not_found"),
        WebhookOutcome::RejectedSignature => error(401, "invalid_signature", "rejected_signature"),
        WebhookOutcome::Disabled => error(409, "hook_disabled", "disabled"),
        WebhookOutcome::RateLimited(outcome) => error(429, outcome, outcome),
        WebhookOutcome::Error => error(500, "internal_error", "error"),
        WebhookOutcome::Unavailable => error(503, "delivery_unavailable", "error"),
    }
}

/// Node joins repeated headers with a comma, drops cookies, and reads bytes as Latin-1.
fn request_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        if name == header::COOKIE {
            continue;
        }
        let name = name.as_str().to_lowercase();
        let value: String = value
            .as_bytes()
            .iter()
            .map(|byte| char::from(*byte))
            .collect();
        match merged.iter_mut().find(|(held, _)| *held == name) {
            Some((_, held)) => {
                held.push_str(", ");
                held.push_str(&value);
            }
            None => merged.push((name, value)),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::scheduled::WEBHOOK_ROUTE_PREFIX;

    #[test]
    fn route_matches_the_path_tasks_advertise() {
        assert!(HOOK_ROUTE.starts_with(&format!("{WEBHOOK_ROUTE_PREFIX}/")));
    }
}
