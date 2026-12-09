//! Cold original shell snapshot for the explicitly configured Linux workspace
//! owner. This route does not promise a socket replay or mount any fixture.
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use serde_json::json;
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::services::orchestration::workspace_shell_http::read_workspace_shell;

const PATH: &str = "/api/orchestration/shell";
const PROTOCOL: HeaderName = HeaderName::from_static("x-t3-orchestration-protocol");
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const READ_SCOPE: &str = "orchestration:read";
const READ_DEADLINE: Duration = Duration::from_secs(5);
const MAX_QUERY_BYTES: usize = 256;
const MAX_CURSOR: u64 = 9_007_199_254_740_991;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(snapshot))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    id: Uuid,
    expires: Instant,
}

fn authorize(auth: &BrowserAuth, headers: &HeaderMap) -> Result<Owner, Box<Response>> {
    let origin = unique_header(headers, header::ORIGIN);
    let fetch_site = unique_header(headers, FETCH_SITE);
    let same_origin = match (origin, fetch_site) {
        (Some(Some(origin)), Some(None | Some("same-origin"))) => origin == auth.shared.origin,
        (Some(None), Some(Some("same-origin"))) => true,
        _ => false,
    };
    if !auth.local_request(headers) || !same_origin {
        return Err(Box::new(no_store(StatusCode::FORBIDDEN)));
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return Err(Box::new(denied()));
    }
    let state = auth
        .shared
        .state
        .lock()
        .map_err(|_| Box::new(snapshot_failed(StatusCode::INTERNAL_SERVER_ERROR)))?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .filter(|session| session.workspace_services)
        .ok_or_else(|| Box::new(denied()))?;
    if !session.response().scopes.contains(&READ_SCOPE) {
        return Err(Box::new(no_store((
            StatusCode::FORBIDDEN,
            Json(json!({
                "_tag":"EnvironmentScopeRequiredError",
                "code":"insufficient_scope",
                "requiredScope":READ_SCOPE,
                "requiredPermission":READ_SCOPE,
                "traceId":Uuid::new_v4().to_string(),
            })),
        ))));
    }
    Ok(Owner {
        id: session.id,
        expires: session.deadline,
    })
}

async fn snapshot(State(auth): State<BrowserAuth>, request: Request) -> Response {
    let Some(lane) = auth.workspace_services.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if request.method() != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    if request.uri().scheme().is_some() || request.uri().authority().is_some() {
        return no_store(StatusCode::FORBIDDEN);
    }
    let before = match authorize(&auth, request.headers()) {
        Ok(owner) => owner,
        Err(response) => return *response,
    };
    if unique_header(request.headers(), PROTOCOL) != Some(Some("2")) {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code":"orchestration_protocol_incompatible",
                "message":"Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion":2,
            })),
        ));
    }
    let query = match decode_query(request.uri().query().unwrap_or("")) {
        Some(query) => query,
        None => return no_store(StatusCode::BAD_REQUEST),
    };
    let (parts, body) = request.into_parts();
    let now = Instant::now();
    let deadline = tokio::time::Instant::from_std(before.expires.min(now + READ_DEADLINE));
    let empty = tokio::time::timeout_at(deadline, to_bytes(body, 0)).await;
    if !matches!(authorize(&auth, &parts.headers), Ok(current) if current == before) {
        return denied();
    }
    match empty {
        Ok(Ok(bytes)) if bytes.is_empty() => {}
        Ok(_) => return no_store(StatusCode::BAD_REQUEST),
        Err(_) => return no_store(StatusCode::REQUEST_TIMEOUT),
    }
    if query == ShellQuery::UnsupportedCompaction {
        return snapshot_failed(StatusCode::NOT_IMPLEMENTED);
    }
    // A valid resume cursor may only receive a real cold snapshot here. No
    // promise of a resumable replay is made by this isolated HTTP owner.
    let result = tokio::time::timeout_at(deadline, read_workspace_shell(lane)).await;
    if !matches!(authorize(&auth, &parts.headers), Ok(current) if current == before) {
        return denied();
    }
    match result {
        Ok(Ok(value)) => no_store(Json(value)),
        Ok(Err(_)) => snapshot_failed(StatusCode::INTERNAL_SERVER_ERROR),
        Err(_) => snapshot_failed(StatusCode::SERVICE_UNAVAILABLE),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellQuery {
    Cold,
    UnsupportedCompaction,
}

fn decode_query(raw: &str) -> Option<ShellQuery> {
    if raw.is_empty() {
        return Some(ShellQuery::Cold);
    }
    if raw.len() > MAX_QUERY_BYTES {
        return None;
    }
    let (mut idle, mut older, mut resume) = (None, None, None);
    for pair in raw.split('&') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "omitIdleSubagents" if idle.is_none() => idle = Some(decode_flag(value)?),
            "omitOlderSettled" if older.is_none() => older = Some(decode_flag(value)?),
            "resumeFrom"
                if resume.is_none()
                    && !value.is_empty()
                    && value.bytes().all(|ch| ch.is_ascii_digit()) =>
            {
                let cursor = value
                    .parse::<u64>()
                    .ok()
                    .filter(|cursor| *cursor <= MAX_CURSOR)?;
                resume = Some(cursor);
            }
            _ => return None,
        }
    }
    if idle == Some(true) || older == Some(true) {
        Some(ShellQuery::UnsupportedCompaction)
    } else {
        Some(ShellQuery::Cold)
    }
}

fn decode_flag(value: &str) -> Option<bool> {
    match value {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn snapshot_failed(status: StatusCode) -> Response {
    no_store((
        status,
        Json(json!({
            "_tag":"EnvironmentInternalError",
            "code":"internal_error",
            "reason":"orchestration_snapshot_failed",
            "traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{HeaderValue, Uri},
    };
    use t3_native_protocol::BrowserSessionRequest;
    use tower::ServiceExt;

    use crate::services::Lane;

    const HOST: &str = "127.0.0.1:48262";
    const ORIGIN: &str = "http://127.0.0.1:48262";

    fn base() -> (BrowserAuth, String, HeaderMap) {
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let auth = BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(&nonce)).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        headers.insert(PROTOCOL, HeaderValue::from_static("2"));
        (auth, nonce, headers)
    }

    async fn request(
        router: &Router,
        method: Method,
        uri: &str,
        headers: &HeaderMap,
        body: Body,
    ) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(uri.parse::<Uri>().unwrap())
            .body(body)
            .unwrap();
        *request.headers_mut() = headers.clone();
        router.clone().oneshot(request).await.unwrap()
    }

    async fn get(router: &Router, uri: &str, headers: &HeaderMap) -> Response {
        request(router, Method::GET, uri, headers, Body::empty()).await
    }

    async fn value(response: Response, status: StatusCode) -> serde_json::Value {
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn authenticate(auth: BrowserAuth, nonce: String, headers: &mut HeaderMap) {
        let response = super::super::create_session(
            State(auth),
            headers.clone(),
            Json(BrowserSessionRequest { credential: nonce }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
    }

    #[test]
    fn strict_query_has_no_false_resume_or_compaction() {
        use ShellQuery::{Cold, UnsupportedCompaction};
        for okay in [
            "",
            "resumeFrom=0",
            "omitIdleSubagents=0&resumeFrom=9007199254740991",
        ] {
            assert_eq!(decode_query(okay), Some(Cold), "{okay}");
        }
        for compact in ["omitIdleSubagents=1", "resumeFrom=8&omitOlderSettled=1"] {
            assert_eq!(
                decode_query(compact),
                Some(UnsupportedCompaction),
                "{compact}"
            );
        }
        for bad in [
            "resumeFrom=-1",
            "resumeFrom=9007199254740992",
            "resumeFrom=1&resumeFrom=2",
            "resumeFrom=%31",
            "resumeFrom=",
            "resumeFrom=1&",
            "omitOlderSettled=true",
            "omitOlderSettled=0&omitOlderSettled=0",
            "unknown=x",
        ] {
            assert_eq!(decode_query(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn private_workspace_shell_fails_closed_without_an_owner() {
        let temp = tempfile::tempdir().unwrap();
        let (ordinary, ordinary_nonce, mut ordinary_headers) = base();
        let default_router = super::super::routes(ordinary.clone());
        assert_eq!(
            get(&default_router, PATH, &ordinary_headers).await.status(),
            StatusCode::UNAUTHORIZED
        );
        authenticate(ordinary, ordinary_nonce, &mut ordinary_headers).await;
        assert_eq!(
            value(
                get(&default_router, PATH, &ordinary_headers).await,
                StatusCode::NOT_FOUND
            )
            .await["reason"],
            "thread_not_found"
        );

        let (auth, nonce, mut headers) = base();
        let state_dir = temp.path().join("state");
        let auth = auth
            .with_workspace_services(Lane {
                workspace_root: temp.path().to_path_buf(),
                state_dir: state_dir.clone(),
            })
            .unwrap();
        let router = super::super::routes(auth.clone());
        assert_eq!(
            get(&router, PATH, &headers).await.status(),
            StatusCode::UNAUTHORIZED
        );
        authenticate(auth.clone(), nonce, &mut headers).await;

        let mut bad_headers = headers.clone();
        bad_headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://foreign.invalid"),
        );
        assert_eq!(
            get(&router, PATH, &bad_headers).await.status(),
            StatusCode::FORBIDDEN
        );
        bad_headers = headers.clone();
        bad_headers.append(PROTOCOL, HeaderValue::from_static("2"));
        assert_eq!(
            get(&router, PATH, &bad_headers).await.status(),
            StatusCode::UPGRADE_REQUIRED
        );
        assert_eq!(
            request(&router, Method::HEAD, PATH, &headers, Body::empty())
                .await
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            request(&router, Method::GET, PATH, &headers, Body::from("body"))
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get(
                &router,
                &format!("{PATH}?resumeFrom=1&resumeFrom=2"),
                &headers
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        let compact = get(&router, &format!("{PATH}?omitOlderSettled=1"), &headers).await;
        assert_eq!(
            value(compact, StatusCode::NOT_IMPLEMENTED).await["reason"],
            "orchestration_snapshot_failed"
        );
        headers.remove(header::ORIGIN);
        headers.insert(FETCH_SITE, HeaderValue::from_static("same-origin"));
        let missing = get(&router, &format!("{PATH}?resumeFrom=0"), &headers).await;
        assert_eq!(
            value(missing, StatusCode::INTERNAL_SERVER_ERROR).await["reason"],
            "orchestration_snapshot_failed"
        );
        assert!(!state_dir.join("statev2.sqlite").exists());

        auth.shared
            .state
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        assert_eq!(
            get(&router, PATH, &headers).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
}
