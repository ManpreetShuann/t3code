//! The same scoped original ProjectSnapshot before and after generated
//! Create→Bound handoff. A read asks the current durable owner, not the
//! pre-Send shell, another route's workspace catalog, or a cached fixture.

use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderName, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use serde_json::json;
use uuid::Uuid;

use super::{
    BrowserAuth, EventShellLane, authenticated_session, denied, event_phase_is_current, no_store,
    resolve_event_lane, unique_header,
};

const PATH: &str = "/api/projects";
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const READ_LIMIT: Duration = Duration::from_secs(5);

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(snapshot))
}

async fn snapshot(State(auth): State<BrowserAuth>, request: Request) -> Response {
    if request.method() != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    let headers = request.headers();
    if request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || !auth.local_request(headers)
        || match unique_header(headers, header::ORIGIN) {
            Some(Some(origin)) => origin != auth.shared.origin,
            Some(None) => unique_header(headers, FETCH_SITE) != Some(Some("same-origin")),
            None => true,
        }
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return denied();
    }
    let Some(outer) = auth
        .project_rpc_event_shell
        .as_ref()
        .filter(|lane| matches!(lane.as_ref(), EventShellLane::Phased(_)))
    else {
        return no_store(StatusCode::NOT_FOUND);
    };
    let (session_id, expiry, phase) = {
        let Ok(state) = auth.shared.state.lock() else {
            return failed();
        };
        let Some(session) =
            authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
                .filter(|session| outer.allowed_session(session))
        else {
            return denied();
        };
        let Some(phase) = resolve_event_lane(outer, &state) else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        (session.id, session.deadline, phase)
    };
    if request.uri().path() != PATH || request.uri().query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let live = || {
        auth.shared.state.lock().is_ok_and(|state| {
            event_phase_is_current(&state, outer, &phase)
                && state.session.as_ref().is_some_and(|session| {
                    session.id == session_id
                        && session.deadline == expiry
                        && expiry > Instant::now()
                        && phase.allowed_session(session)
                })
        })
    };
    let limit = expiry.min(Instant::now() + READ_LIMIT);
    let result = tokio::time::timeout_at(limit.into(), async {
        if !matches!(to_bytes(request.into_body(), 0).await, Ok(bytes) if bytes.is_empty()) {
            return no_store(StatusCode::BAD_REQUEST);
        }
        if !live() {
            return denied();
        }
        let result = match phase.as_ref() {
            EventShellLane::ClientCreate(lane) => lane.original_projects(limit).await,
            EventShellLane::BoundDispatch { lane, .. } => {
                lane.owner_for_read().original_projects().await
            }
            _ => return failed(),
        };
        match result {
            Ok(projects) if projects.project_id() == outer.project_id() => no_store(Json(projects)),
            _ => failed(),
        }
    })
    .await;
    if !live() {
        return denied();
    }
    match result {
        Ok(response) => response,
        Err(_) => no_store(StatusCode::REQUEST_TIMEOUT),
    }
}

fn failed() -> Response {
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag":"EnvironmentInternalError", "code":"internal_error",
            "reason":"project_snapshot_failed", "traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

// Used by the real phased Create/Send listener acceptance test on both
// sides of trusted activation, again after the startup snapshot has closed.
#[cfg(test)]
pub(super) mod wire_test {
    use std::net::SocketAddr;

    use axum::{Router, body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    use super::{PATH, StatusCode, header, to_bytes};

    pub(crate) async fn assert_snapshot(
        router: &Router,
        address: SocketAddr,
        cookie: &str,
        project: &str,
    ) -> Value {
        for (cookie, origin, explicit, expected) in [
            (
                None,
                format!("http://{address}"),
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                Some(cookie),
                "http://foreign.invalid".to_owned(),
                None,
                StatusCode::FORBIDDEN,
            ),
            (
                Some(cookie),
                format!("http://{address}"),
                Some("Bearer unsupported"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                Some(cookie),
                format!("http://{address}"),
                None,
                StatusCode::OK,
            ),
        ] {
            let mut request = Request::get(PATH)
                .header(header::HOST, address.to_string())
                .header(header::ORIGIN, origin);
            if let Some(cookie) = cookie {
                request = request.header(header::COOKIE, cookie);
            }
            if let Some(explicit) = explicit {
                request = request.header(header::AUTHORIZATION, explicit);
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            if expected == StatusCode::OK {
                let body = to_bytes(response.into_body(), 32 * 1024).await.unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                let (status, wire) =
                    super::super::phased_bound_reads::wire_test::get(address, PATH, cookie, false)
                        .await;
                assert_eq!(status, 200);
                let wire: Value = serde_json::from_slice(&wire).unwrap();
                assert_eq!(body["projects"], wire["projects"]);
                let [row] = body["projects"].as_array().unwrap().as_slice() else {
                    panic!("one verified durable project");
                };
                assert_eq!(row["id"], project);
                assert_eq!(row["defaultModelSelection"], Value::Null);
                assert_eq!(row["scripts"], serde_json::json!([]));
                assert!(
                    body["updatedAt"]
                        .as_str()
                        .unwrap()
                        .parse::<jiff::Timestamp>()
                        .is_ok()
                );
                return row.clone();
            }
        }
        unreachable!("includes authorized ProjectSnapshot")
    }
}
