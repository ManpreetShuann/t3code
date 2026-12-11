//! The cloud speech routes of the original's `voice` HTTP group
//! (apps/server/src/speech/http.ts) on the workspace owner lane: saving a key,
//! OpenRouter's transcription catalog, cloud dictation and the hosted
//! read-aloud catalogs. `services::cloud_speech` owns the behavior; this
//! module authenticates, applies the dictation body limit and encodes replies.
//! OpenRouter sign-in is not mounted: it names the environment's label, which
//! this server does not describe yet.
use std::{sync::OnceLock, time::Instant};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::services::{
    ServiceContext,
    cloud_speech::{self, CloudSpeech, CurlTransport, MAX_TRANSCRIBE_BODY_BYTES, RouteFailure},
};

const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
/// A key or reference payload is a few kilobytes at most.
const MAX_KEY_BODY: usize = 64 * 1024;

fn speech() -> &'static CloudSpeech<CurlTransport> {
    static SPEECH: OnceLock<CloudSpeech<CurlTransport>> = OnceLock::new();
    SPEECH.get_or_init(|| CloudSpeech::new(CurlTransport))
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/voice/cloud/{provider}/key", post(set_key))
        .route("/api/voice/cloud/openrouter/models", get(cloud_models))
        .route("/api/voice/cloud/{provider}/transcribe", post(transcribe))
        .route(
            "/api/voice/synthesis/{provider}/models",
            get(synthesis_models),
        )
}

/// With the persisted authority, a cookie or bearer session as
/// `EnvironmentAuthenticatedAuth` takes it; otherwise local-owner cookie
/// sessions only, as the other workspace-lane routes.
fn authorize(auth: &BrowserAuth, headers: &HeaderMap) -> Result<ServiceContext, Response> {
    if auth.real.is_some() {
        let lane = auth
            .workspace_services
            .as_ref()
            .ok_or_else(|| no_store(StatusCode::NOT_FOUND))?;
        let caller = super::real_routes::caller(auth, headers)?;
        return Ok(lane.context(&caller.principal.scopes));
    }
    if !auth.local_request(headers)
        || match unique_header(headers, header::ORIGIN) {
            Some(Some(origin)) => origin != auth.shared.origin,
            Some(None) => unique_header(headers, FETCH_SITE) != Some(Some("same-origin")),
            None => true,
        }
    {
        return Err(no_store(StatusCode::FORBIDDEN));
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return Err(denied());
    }
    let lane = auth
        .workspace_services
        .as_ref()
        .ok_or_else(|| no_store(StatusCode::NOT_FOUND))?;
    let state = auth
        .shared
        .state
        .lock()
        .map_err(|_| failure(RouteFailure::Internal))?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .filter(|session| session.workspace_services)
        .ok_or_else(denied)?;
    Ok(lane.context(session.response().permissions))
}

fn failure(error: RouteFailure) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    match error.body(&Uuid::new_v4().to_string()) {
        Some(body) => no_store((status, Json(body))),
        None => no_store(status),
    }
}

fn reply(result: Result<serde_json::Value, RouteFailure>) -> Response {
    match result {
        Ok(value) => no_store(Json(value)),
        Err(error) => failure(error),
    }
}

async fn read_body(body: Body, limit: usize) -> Result<axum::body::Bytes, Response> {
    axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| no_store(StatusCode::PAYLOAD_TOO_LARGE))
}

async fn set_key(
    State(auth): State<BrowserAuth>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let ctx = match authorize(&auth, &headers) {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    let payload = match read_body(body, MAX_KEY_BODY).await {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    match cloud_speech::route_set_key(&ctx, &provider, &payload).await {
        Ok(()) => no_store(StatusCode::NO_CONTENT),
        Err(error) => failure(error),
    }
}

async fn cloud_models(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    match authorize(&auth, &headers) {
        Ok(ctx) => reply(cloud_speech::route_cloud_models(speech(), &ctx).await),
        Err(response) => response,
    }
}

async fn transcribe(
    State(auth): State<BrowserAuth>,
    Path(provider): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let ctx = match authorize(&auth, &headers) {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    // `EnvironmentVoiceBodyLimit`: a declared length over the limit is bad audio.
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    if declared.is_some_and(|length| length > MAX_TRANSCRIBE_BODY_BYTES as u64) {
        return failure(RouteFailure::Invalid("invalid_audio"));
    }
    let body = match read_body(body, MAX_TRANSCRIBE_BODY_BYTES).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    reply(cloud_speech::route_transcribe(speech(), &ctx, &provider, query.as_deref(), &body).await)
}

async fn synthesis_models(
    State(auth): State<BrowserAuth>,
    Path(provider): Path<String>,
    headers: HeaderMap,
) -> Response {
    let ctx = match authorize(&auth, &headers) {
        Ok(ctx) => ctx,
        Err(response) => return response,
    };
    match cloud_speech::route_synthesis_models(speech(), &ctx, &provider).await {
        Some(result) => reply(result),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
