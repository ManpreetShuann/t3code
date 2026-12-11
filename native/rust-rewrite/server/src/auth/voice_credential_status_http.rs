//! Pinned cloud-speech configuration flags on the explicit workspace owner lane.
use std::time::Instant;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::Response,
    routing::get,
};
use serde_json::json;
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::services::settings::read_cloud_voice_key_flags;

const PATH: &str = "/api/voice/cloud/keys";
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const SCOPE: &str = "orchestration:operate";

pub(super) fn routes(enabled: bool) -> Router<BrowserAuth> {
    if enabled {
        Router::new().route(PATH, get(cloud_key_status))
    } else {
        Router::new()
    }
}

async fn cloud_key_status(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if auth.real.is_some() {
        let Some(lane) = auth.workspace_services.as_ref() else {
            return no_store(StatusCode::NOT_FOUND);
        };
        let caller = match super::real_routes::caller(&auth, &headers) {
            Ok(caller) => caller,
            Err(response) => return response,
        };
        if let Err(response) = caller.require(SCOPE) {
            return response;
        }
        return key_flags(lane.state_dir.clone()).await;
    }
    if !auth.local_request(&headers)
        || match unique_header(&headers, header::ORIGIN) {
            Some(Some(origin)) => origin != auth.shared.origin,
            Some(None) => unique_header(&headers, FETCH_SITE) != Some(Some("same-origin")),
            None => true,
        }
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return denied();
    }
    let Some(lane) = auth.workspace_services.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    {
        let Ok(state) = auth.shared.state.lock() else {
            return internal_failure();
        };
        let Some(session) =
            authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
                .filter(|session| session.workspace_services)
        else {
            return denied();
        };
        if !session.response().permissions.contains(&SCOPE) {
            return no_store((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "_tag": "EnvironmentScopeRequiredError", "code": "insufficient_scope",
                    "requiredScope": SCOPE, "requiredPermission": SCOPE,
                    "traceId": Uuid::new_v4().to_string(),
                })),
            ));
        }
    }
    key_flags(lane.state_dir.clone()).await
}

async fn key_flags(state_dir: std::path::PathBuf) -> Response {
    match tokio::task::spawn_blocking(move || read_cloud_voice_key_flags(&state_dir)).await {
        Ok(Ok([openai, xai, openrouter, elevenlabs])) => no_store(Json(json!({
            "openai": openai,
            "xai": xai,
            "openrouter": openrouter,
            "elevenlabs": elevenlabs,
        }))),
        _ => internal_failure(),
    }
}

fn internal_failure() -> Response {
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag": "EnvironmentInternalError", "code": "internal_error",
            "reason": "internal_error", "traceId": Uuid::new_v4().to_string(),
        })),
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::services::Lane;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    const HOST: &str = "127.0.0.1:48159";
    const ORIGIN: &str = "http://127.0.0.1:48159";

    fn auth(nonce: &str) -> BrowserAuth {
        BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(nonce)).unwrap()
    }

    async fn read(router: &Router, origin: &str, cookie: Option<&str>, bearer: bool) -> Response {
        let mut req = Request::get(PATH)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, origin);
        if let Some(cookie) = cookie {
            req = req.header(header::COOKIE, cookie);
        }
        if bearer {
            req = req.header(header::AUTHORIZATION, "Bearer unused");
        }
        router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn workspace_voice_key_flags_are_real_private_and_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let normal = super::super::routes(auth(&nonce));
        assert_eq!(
            read(&normal, ORIGIN, None, false).await.status(),
            StatusCode::NOT_FOUND
        );

        let scoped = super::super::routes(
            auth(&nonce)
                .with_workspace_services(Lane {
                    state_dir: dir.path().to_path_buf(),
                    workspace_root: dir.path().to_path_buf(),
                })
                .unwrap(),
        );
        assert_eq!(
            read(&scoped, ORIGIN, None, false).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let bootstrap = scoped
            .clone()
            .oneshot(
                Request::post(t3_native_protocol::AUTH_BROWSER_SESSION_PATH)
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"credential": nonce}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bootstrap.status(), StatusCode::OK);
        let cookie = bootstrap.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert_eq!(
            read(&scoped, "https://foreign.invalid", Some(cookie), false)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            read(&scoped, ORIGIN, Some(cookie), true).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let response = read(&scoped, ORIGIN, Some(cookie), false).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"openai": false, "xai": false, "openrouter": false, "elevenlabs": false})
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let settings = dir.path().join("settings.json");
        let persisted = r#"{"cloudSpeechCredentials":{"xai":"test-only-unused-value"}}"#;
        std::fs::write(&settings, persisted).unwrap();
        let response = read(&scoped, ORIGIN, Some(cookie), false).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            json!({"openai": false, "xai": true, "openrouter": false, "elevenlabs": false}),
        );
        assert_eq!(std::fs::read_to_string(settings).unwrap(), persisted);
        assert!(!dir.path().join("secrets").exists());
    }
}
