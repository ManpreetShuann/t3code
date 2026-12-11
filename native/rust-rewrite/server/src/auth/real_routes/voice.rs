//! The local dictation routes of the `voice` group in `speech/http.ts`.
//!
//! The local speech engine is a native whisper runtime this server does not
//! host, so each route authenticates, checks its scope and decodes its payload
//! as the original does, then answers `speech_unavailable`: what the original's
//! `mapSpeechError` answers when the platform cannot run the engine. The cloud
//! routes live in `voice_cloud_http`; hosted read-aloud streaming, math
//! speech, local read-aloud models and OpenRouter sign-in are not mounted.

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::Value;

use super::caller;
use crate::{
    auth::{BrowserAuth, real::Failure, real_http},
    services::cloud_speech::{MAX_TRANSCRIBE_BODY_BYTES, decode_request},
};

const OPERATE: &str = "orchestration:operate";
const SETTINGS_WRITE: &str = "settings:write";
const FILESYSTEM_READ: &str = "filesystem:read";

/// The payload field each route declares.
#[derive(Clone, Copy)]
enum Payload {
    ModelId,
    Path,
    Field(&'static str),
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/voice/status", get(status))
        .route("/api/voice/models", get(models))
        .route("/api/voice/models/prepare", post(prepare_model))
        .route("/api/voice/models/unload", post(unload_model))
        .route("/api/voice/models/download", post(download_model))
        .route("/api/voice/models/select", post(select_model))
        .route("/api/voice/models/cancel", post(cancel_model))
        .route("/api/voice/models/remove", post(remove_model))
        .route("/api/voice/models/link", post(link_models))
        .route("/api/voice/acceleration", post(update_acceleration))
        .route(
            "/api/voice/model-unload-timeout",
            post(update_model_unload_timeout),
        )
        .route("/api/voice/transcribe", post(transcribe))
}

fn unavailable() -> Response {
    real_http::failure_response(Failure::BadRequest("speech_unavailable"), "internal_error")
}

fn decodes(payload: Payload, body: &Bytes) -> Result<(), Response> {
    let value = real_http::parse_json(body)?;
    let present = match payload {
        Payload::ModelId => value.get("modelId").and_then(real_http::trimmed).is_some(),
        Payload::Path => value.get("path").and_then(real_http::trimmed).is_some(),
        Payload::Field(name) => value.get(name).is_some_and(|field| !Value::is_null(field)),
    };
    if present {
        Ok(())
    } else {
        Err(real_http::decode_error())
    }
}

fn guarded(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    scopes: &[&'static str],
) -> Result<(), Response> {
    let caller = caller(auth, headers)?;
    scopes.iter().try_for_each(|scope| caller.require(scope))
}

/// Authentication, then the payload decode HttpApi runs before the handler,
/// then the handler's scope guard.
fn refuse(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    payload: Option<(Payload, &Bytes)>,
    scopes: &[&'static str],
) -> Response {
    let result = caller(auth, headers).and_then(|_| match payload {
        Some((payload, body)) => decodes(payload, body),
        None => Ok(()),
    });
    match result.and_then(|()| guarded(auth, headers, scopes)) {
        Ok(()) => unavailable(),
        Err(response) => response,
    }
}

async fn status(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    refuse(&auth, &headers, None, &[OPERATE])
}

async fn models(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    refuse(&auth, &headers, None, &[OPERATE])
}

async fn prepare_model(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    refuse(&auth, &headers, None, &[OPERATE])
}

async fn unload_model(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    refuse(&auth, &headers, None, &[SETTINGS_WRITE])
}

async fn download_model(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::ModelId, &body)),
        &[SETTINGS_WRITE],
    )
}

async fn select_model(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::ModelId, &body)),
        &[SETTINGS_WRITE],
    )
}

async fn cancel_model(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::ModelId, &body)),
        &[SETTINGS_WRITE],
    )
}

async fn remove_model(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::ModelId, &body)),
        &[SETTINGS_WRITE],
    )
}

/// The request names a path on this machine, so it also needs filesystem read.
async fn link_models(State(auth): State<BrowserAuth>, headers: HeaderMap, body: Bytes) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::Path, &body)),
        &[SETTINGS_WRITE, FILESYSTEM_READ],
    )
}

async fn update_acceleration(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::Field("acceleration"), &body)),
        &[SETTINGS_WRITE],
    )
}

async fn update_model_unload_timeout(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    refuse(
        &auth,
        &headers,
        Some((Payload::Field("timeout"), &body)),
        &[SETTINGS_WRITE],
    )
}

/// `EnvironmentVoiceBodyLimit`, then `parseAudio` once the scope passes.
async fn transcribe(State(auth): State<BrowserAuth>, headers: HeaderMap, body: Body) -> Response {
    if let Err(response) = caller(&auth, &headers) {
        return response;
    }
    let invalid_audio =
        || real_http::failure_response(Failure::BadRequest("invalid_audio"), "internal_error");
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<f64>().ok());
    if declared.is_some_and(|length| length > MAX_TRANSCRIBE_BODY_BYTES as f64) {
        return invalid_audio();
    }
    let body = match axum::body::to_bytes(body, MAX_TRANSCRIBE_BODY_BYTES).await {
        Ok(body) => body,
        Err(_) => return crate::auth::no_store(StatusCode::PAYLOAD_TOO_LARGE),
    };
    if let Err(response) = guarded(&auth, &headers, &[OPERATE]) {
        return response;
    }
    if decode_request(&body).is_none() {
        return invalid_audio();
    }
    unavailable()
}
