//! Metadata-only project pins. These commands never enter the generated or
//! wire composers, legacy workspace services, or original RPC.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{
    BrowserAuth, Failure, MAX_BODY_TIME, access, authorized, no_store, project_run_owner,
    store_request,
};
use crate::native_project_store::{ProjectPinCommand, ProjectStore, StoreError};

const PATH: &str = "/api/native-projects/project-pins";
const BODY_LIMIT: usize = 1024;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(read).head(refuse_head).post(dispatch))
}

async fn refuse_head() -> Response {
    no_store((
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "GET, POST")],
    ))
}

fn same_session(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    owner: Uuid,
    write: bool,
) -> Result<(), Failure> {
    if auth.synthetic_project_chat {
        return Err(Failure::Disabled);
    }
    authorized(auth, headers, write)?;
    if project_run_owner(auth, headers)? != owner {
        return Err(Failure::Unauthorized);
    }
    Ok(())
}

async fn read(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if auth.synthetic_project_chat {
        return Failure::Disabled.response();
    }
    let access = match access(&auth, &headers, &uri, false, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let read = store_request(access, ProjectStore::project_pins);
    let response = match tokio::time::timeout(MAX_BODY_TIME, read).await {
        Ok(response) => response,
        Err(_) => return Failure::Timeout.response(),
    };
    match same_session(&auth, &headers, owner, false) {
        Ok(()) => response,
        Err(error) => error.response(),
    }
}

async fn dispatch(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    mut request: Request,
) -> Response {
    if auth.synthetic_project_chat {
        return Failure::Disabled.response();
    }
    let (store, permit) = match access(&auth, request.headers(), request.uri(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let headers = request.headers().clone();
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let deadline = tokio::time::Instant::now() + MAX_BODY_TIME;
    DefaultBodyLimit::max(BODY_LIMIT).apply(&mut request);
    let command = match tokio::time::timeout_at(
        deadline,
        Json::<ProjectPinCommand>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(command))) => command,
        Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Failure::Oversize.response();
        }
        Ok(Err(_)) => return Failure::Invalid.response(),
        Err(_) => return Failure::Timeout.response(),
    };
    if let Err(error) = same_session(&auth, &headers, owner, true) {
        return error.response();
    }
    if tokio::time::Instant::now() >= deadline {
        return Failure::Timeout.response();
    }
    let write = store_request((store, permit), move |store| {
        if tokio::time::Instant::now() >= deadline {
            return Err(StoreError::Storage);
        }
        store.dispatch_project_pin(command)
    });
    // A timed-out wait never promises to cancel a SQLite transaction that
    // already began. The identical command ID can recover its durable receipt.
    let response = match tokio::time::timeout_at(deadline, write).await {
        Ok(response) => response,
        Err(_) => return Failure::Timeout.response(),
    };
    match same_session(&auth, &headers, owner, true) {
        Ok(()) => response,
        Err(error) => error.response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request as HttpRequest, request::Builder},
    };
    use serde_json::{Value, json};
    use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
    use tower::ServiceExt;

    use crate::{
        auth, native_project_store::Command, services::orch_engine::project_preview::PreviewActor,
    };

    const HOST: &str = "127.0.0.1:43831";
    const ORIGIN: &str = "http://127.0.0.1:43831";

    fn base_auth(nonce: &str) -> BrowserAuth {
        BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(nonce)).unwrap()
    }

    fn request(method: Method, path: &str, cookie: Option<&str>) -> Builder {
        let mut request = HttpRequest::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        request
    }

    async fn send(app: &Router, request: Builder, body: Body) -> Response {
        app.clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn pinned_json(response: Response, status: StatusCode) -> Value {
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert!(
            response
                .headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .is_none()
        );
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()
    }

    async fn login(app: &Router, nonce: &str) -> String {
        let response = send(
            app,
            request(Method::POST, AUTH_BROWSER_SESSION_PATH, None),
            Body::from(json!({"credential": nonce}).to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        cookie.split(';').next().unwrap().to_owned()
    }

    #[tokio::test]
    async fn metadata_pin_route_rejects_wrong_context_and_replays_exact_receipts() {
        let state = tempfile::tempdir().unwrap();
        let store = ProjectStore::open(state.path()).unwrap();
        let project_id = Uuid::new_v4().to_string();
        store
            .dispatch(Command::ProjectCreate {
                command_id: Uuid::new_v4().to_string(),
                project_id: project_id.clone(),
                title: "Disposable project".into(),
            })
            .unwrap();
        let nonce = "5".repeat(64);
        let app = auth::routes(base_auth(&nonce).with_project_metadata(store).unwrap());
        let pin_id = Uuid::new_v4().to_string();
        let pin = json!({
            "type":"project.update","commandId":pin_id,
            "projectId":project_id,"pinned":true
        });
        pinned_json(
            send(
                &app,
                request(Method::POST, PATH, None),
                Body::from(pin.to_string()),
            )
            .await,
            StatusCode::UNAUTHORIZED,
        )
        .await;
        let cookie = login(&app, &nonce).await;
        let request_pin = || request(Method::POST, PATH, Some(&cookie));
        for name in [header::HOST, header::ORIGIN] {
            pinned_json(
                send(
                    &app,
                    request_pin().header(name, "foreign.invalid"),
                    Body::from(pin.to_string()),
                )
                .await,
                StatusCode::FORBIDDEN,
            )
            .await;
        }
        let query = format!("{PATH}?unexpected=1");
        pinned_json(
            send(
                &app,
                request(Method::GET, &query, Some(&cookie)),
                Body::empty(),
            )
            .await,
            StatusCode::BAD_REQUEST,
        )
        .await;
        let head = send(
            &app,
            request(Method::HEAD, PATH, Some(&cookie)),
            Body::empty(),
        )
        .await;
        assert_eq!(head.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(head.headers()[header::ALLOW], "GET, POST");
        let mut other = pin.clone();
        other["autoPull"] = true.into();
        for invalid in [
            other.to_string(),
            format!(
                r#"{{"type":"project.update","commandId":"{pin_id}","projectId":"{project_id}","pinned":true,"pinned":false}}"#
            ),
        ] {
            pinned_json(
                send(&app, request_pin(), Body::from(invalid)).await,
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
        pinned_json(
            send(&app, request_pin(), Body::from(" ".repeat(BODY_LIMIT + 1))).await,
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
        let snapshot = || request(Method::GET, PATH, Some(&cookie));
        assert_eq!(
            pinned_json(send(&app, snapshot(), Body::empty()).await, StatusCode::OK).await,
            json!({"sequence":1,"pins":[]})
        );

        for _ in 0..2 {
            assert_eq!(
                pinned_json(
                    send(&app, request_pin(), Body::from(pin.to_string())).await,
                    StatusCode::OK,
                )
                .await,
                json!({"sequence":2})
            );
        }
        let pinned = pinned_json(send(&app, snapshot(), Body::empty()).await, StatusCode::OK).await;
        assert_eq!(pinned["sequence"], 2);
        assert_eq!(pinned["pins"][0]["projectId"], project_id);
        assert!(
            pinned["pins"][0]["pinnedAt"]
                .as_str()
                .unwrap()
                .ends_with('Z')
        );
        let mut unpin = pin;
        unpin["pinned"] = false.into();
        pinned_json(
            send(&app, request_pin(), Body::from(unpin.to_string())).await,
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(
            pinned_json(send(&app, snapshot(), Body::empty()).await, StatusCode::OK).await,
            pinned
        );
        unpin["commandId"] = Uuid::new_v4().to_string().into();
        assert_eq!(
            pinned_json(
                send(&app, request_pin(), Body::from(unpin.to_string())).await,
                StatusCode::OK,
            )
            .await,
            json!({"sequence":3})
        );
        assert_eq!(
            pinned_json(send(&app, snapshot(), Body::empty()).await, StatusCode::OK).await,
            json!({"sequence":3,"pins":[]})
        );
        assert_eq!(
            ProjectStore::open(state.path())
                .unwrap()
                .project_pins()
                .unwrap()
                .sequence,
            3
        );
    }

    #[tokio::test]
    async fn project_pin_routes_are_unmounted_for_default_synthetic_and_wire_composers() {
        let nonce = "6".repeat(64);
        let state = tempfile::tempdir().unwrap();
        let store = || ProjectStore::open(state.path()).unwrap();
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let modes = [
            base_auth(&nonce),
            base_auth(&nonce)
                .with_project_metadata(store())
                .unwrap()
                .with_synthetic_project_chat()
                .unwrap(),
            base_auth(&nonce)
                .with_generated_project_composer(
                    store(),
                    PreviewActor::new(project, vec![thread]).await.unwrap(),
                )
                .unwrap(),
            base_auth(&nonce)
                .with_generated_project_composer(
                    store(),
                    PreviewActor::with_wire_preview(project, vec![thread])
                        .await
                        .unwrap(),
                )
                .unwrap(),
            base_auth(&nonce)
                .with_generated_project_composer(
                    store(),
                    PreviewActor::with_wire_two_preview(project, vec![thread])
                        .await
                        .unwrap(),
                )
                .unwrap(),
        ];
        for mode in modes {
            let app = auth::routes(mode);
            let cookie = login(&app, &nonce).await;
            for method in [Method::GET, Method::POST, Method::HEAD] {
                let response =
                    send(&app, request(method, PATH, Some(&cookie)), Body::empty()).await;
                assert_eq!(response.status(), StatusCode::NOT_FOUND);
                assert!(response.headers().get(header::ALLOW).is_none());
            }
        }
        assert_eq!(store().project_pins().unwrap().sequence, 0);
    }
}
