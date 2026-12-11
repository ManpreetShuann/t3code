//! `POST /api/pull-requests/diff`, as `pullRequest/http.ts` serves it: the change request's patch
//! over HTTP, where large patches benefit from compression and flow control.
//!
//! Order follows HttpApi: the session, then the payload decode, then the handler's scope guard.
//! Both of the service's failures answer 503 with the tagged error.

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};

use super::caller;
use crate::{
    auth::{BrowserAuth, real_http},
    services::pull_requests::{DiffInput, read_diff},
};

const ORCHESTRATION_READ: &str = "orchestration:read";

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route("/api/pull-requests/diff", post(diff))
}

async fn diff(State(auth): State<BrowserAuth>, headers: HeaderMap, body: Bytes) -> Response {
    let caller = match caller(&auth, &headers) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let input = match real_http::parse_json(&body)
        .and_then(|payload| DiffInput::decode(&payload).map_err(|_| real_http::decode_error()))
    {
        Ok(input) => input,
        Err(response) => return response,
    };
    if let Err(response) = caller.require(ORCHESTRATION_READ) {
        return response;
    }
    let Some(lane) = auth.workspace_services.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match read_diff(&lane.state_dir, &input).await {
        Ok(result) => Json(result).into_response(),
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, Json(error)).into_response(),
    }
}
