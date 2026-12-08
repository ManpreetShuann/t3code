//! Explicit local-only HTTP ingress for renderer trace records.
use std::{
    future::{Future, poll_fn},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, HttpBody},
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::post,
};
use serde_json::json;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};

const PATH: &str = "/api/observability/v1/traces";
const SCOPE: &str = "orchestration:operate";
const MAX_BODY: usize = 128 * 1024;
const BODY_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) enum TraceIngestError {
    InvalidPayload,
    WriteFailed,
}

/// Mount only after the caller explicitly admits a real local recorder.
pub(super) fn routes<F, Fut>(recorder: F) -> Router<BrowserAuth>
where
    F: Fn(PathBuf, Vec<u8>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<(), TraceIngestError>> + Send + 'static,
{
    let concurrency = Arc::new(Semaphore::new(4));
    Router::new().route(
        PATH,
        post(move |State(auth): State<BrowserAuth>, request: Request| {
            ingest(auth, request, recorder, concurrency)
        }),
    )
}

async fn ingest<F, Fut>(
    auth: BrowserAuth,
    request: Request,
    recorder: F,
    concurrency: Arc<Semaphore>,
) -> Response
where
    F: Fn(PathBuf, Vec<u8>) -> Fut + Send,
    Fut: Future<Output = Result<(), TraceIngestError>> + Send,
{
    let (parts, body) = request.into_parts();
    let headers = &parts.headers;
    if parts.uri.scheme().is_some()
        || parts.uri.authority().is_some()
        || !auth.local_request(headers)
        || unique_header(headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return denied();
    }
    let Some(lane) = auth.workspace_services.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if let Some(response) = workspace_owner_denial(&auth, headers) {
        return response;
    }
    let Ok(_permit) = concurrency.try_acquire_owned() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let payload = match tokio::time::timeout(BODY_TIMEOUT, read_bounded(body)).await {
        Ok(Ok(payload)) => payload,
        Ok(Err(status)) => return no_store(status),
        Err(_) => return no_store(StatusCode::REQUEST_TIMEOUT),
    };
    // The session can expire while the body is in flight.
    if let Some(response) = workspace_owner_denial(&auth, headers) {
        return response;
    }
    match recorder(lane.state_dir.clone(), payload).await {
        Ok(()) => no_store(StatusCode::NO_CONTENT),
        Err(TraceIngestError::InvalidPayload) => no_store(StatusCode::BAD_REQUEST),
        Err(TraceIngestError::WriteFailed) => internal_failure(),
    }
}

fn workspace_owner_denial(auth: &BrowserAuth, headers: &HeaderMap) -> Option<Response> {
    let Ok(state) = auth.shared.state.lock() else {
        return Some(internal_failure());
    };
    let Some(session) =
        authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
            .filter(|session| session.workspace_services)
    else {
        return Some(denied());
    };
    if !session.response().permissions.contains(&SCOPE) {
        return Some(no_store((
            StatusCode::FORBIDDEN,
            Json(json!({
                "_tag": "EnvironmentScopeRequiredError", "code": "insufficient_scope",
                "requiredScope": SCOPE, "requiredPermission": SCOPE,
                "traceId": Uuid::new_v4().to_string(),
            })),
        )));
    }
    None
}

async fn read_bounded(body: Body) -> Result<Vec<u8>, StatusCode> {
    if body.size_hint().lower() > MAX_BODY as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut body = std::pin::pin!(body);
    let mut payload = Vec::new();
    while let Some(frame) = poll_fn(|cx| body.as_mut().poll_frame(cx)).await {
        if let Ok(data) = frame.map_err(|_| StatusCode::BAD_REQUEST)?.into_data() {
            if data.len() > MAX_BODY - payload.len() {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            payload.extend_from_slice(&data);
        }
    }
    Ok(payload)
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
    use axum::body::to_bytes;
    use tower::ServiceExt;

    const HOST: &str = "127.0.0.1:48159";
    const ORIGIN: &str = "http://127.0.0.1:48159";

    async fn cookie(router: &Router, nonce: &str) -> String {
        let bootstrap = router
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
        bootstrap.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn local_trace_route_requires_owner_and_real_record_before_204() {
        let dir = tempfile::tempdir().unwrap();
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let build_auth =
            || BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(&nonce)).unwrap();
        let auth = build_auth()
            .with_workspace_services(Lane {
                state_dir: dir.path().to_path_buf(),
                workspace_root: dir.path().to_path_buf(),
            })
            .unwrap();

        let default_router = super::super::routes(build_auth());
        assert_eq!(
            default_router
                .oneshot(Request::post(PATH).body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND,
        );

        let fixture_router = routes(|state_dir, body| async move {
            match body.as_slice() {
                b"synthetic-record" => std::fs::write(state_dir.join("record"), body)
                    .map_err(|_| TraceIngestError::WriteFailed),
                b"synthetic-write-failure" => Err(TraceIngestError::WriteFailed),
                _ => Err(TraceIngestError::InvalidPayload),
            }
        })
        .with_state(auth.clone())
        .merge(super::super::routes(auth));

        let selected_cookie = cookie(&fixture_router, &nonce).await;
        let send = |request| fixture_router.clone().oneshot(request);
        let request = || Request::post(PATH).header(header::HOST, HOST);
        let owner = || {
            request()
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &selected_cookie)
        };
        let oversized = || Body::from(vec![b'x'; MAX_BODY + 1]);
        assert_eq!(
            send(
                request()
                    .header(header::ORIGIN, ORIGIN)
                    .body(oversized())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(
                request()
                    .header(header::COOKIE, &selected_cookie)
                    .body(oversized())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                owner()
                    .header(header::ORIGIN, ORIGIN)
                    .body(oversized())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            send(
                owner()
                    .header(header::AUTHORIZATION, "Bearer unused")
                    .body(oversized())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(owner().header("dpop", "unused").body(oversized()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(owner().body(oversized()).unwrap())
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        for (body, status) in [
            ("synthetic-invalid", StatusCode::BAD_REQUEST),
            ("synthetic-write-failure", StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            assert_eq!(
                send(owner().body(Body::from(body)).unwrap())
                    .await
                    .unwrap()
                    .status(),
                status
            );
        }
        assert!(!dir.path().join("record").exists());

        let response = send(owner().body(Body::from("synthetic-record")).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
        assert_eq!(
            std::fs::read(dir.path().join("record")).unwrap(),
            b"synthetic-record"
        );
    }
    #[tokio::test]
    async fn opted_in_http_ingest_persists_canonical_record_seen_by_existing_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let auth = BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(&nonce))
            .unwrap()
            .with_workspace_services(Lane {
                state_dir: dir.path().to_path_buf(),
                workspace_root: dir.path().to_path_buf(),
            })
            .unwrap()
            .with_local_trace_ingest()
            .unwrap();
        let router = super::super::routes(auth);
        let selected_cookie = cookie(&router, &nonce).await;
        let send = |value: serde_json::Value| {
            router.clone().oneshot(
                Request::post(PATH)
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::COOKIE, &selected_cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(value.to_string()))
                    .unwrap(),
            )
        };

        let response = send(json!({"resourceSpans": []})).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!dir.path().join("logs").exists());

        let trace_id = "11111111111111111111111111111111";
        let response = send(json!({"resourceSpans": [{"scopeSpans": [{"spans": [{
            "name": "web.connectionStorage.saveQuery",
            "traceId": trace_id, "spanId": "2222222222222222",
            "startTimeUnixNano": "1000000", "endTimeUnixNano": "2000000",
            "status": {"code": 2, "message": "discard-synthetic-private-text"},
            "attributes": [{"key": "authorization", "value": {"stringValue": "discard-test-value"}}]
        }]}]}]}))
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let raw = std::fs::read_to_string(dir.path().join("logs/server.trace.ndjson")).unwrap();
        assert_eq!(raw.lines().count(), 1);
        assert!(raw.contains(trace_id));
        assert!(!raw.contains("discard-"));

        let context = Lane {
            state_dir: dir.path().to_path_buf(),
            workspace_root: dir.path().to_path_buf(),
        }
        .context(&["diagnostics:read"]);
        let Some(crate::services::Dispatch::Success(diagnostics)) =
            crate::services::server_misc::dispatch(
                &context,
                "server.getTraceDiagnostics",
                &json!({}),
            )
            .await
        else {
            panic!("existing trace diagnostics did not return a real result");
        };
        assert_eq!(diagnostics["failureCount"], 1);
        assert_eq!(diagnostics["latestFailures"][0]["traceId"], trace_id);
    }
}
