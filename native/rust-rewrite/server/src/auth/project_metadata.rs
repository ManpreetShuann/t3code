//! Private loopback metadata API for native Rust projects and threads.
//! The names are metadata only: neither endpoint opens a workspace,
//! constructs a path, launches a provider, or implements the old RPC wire.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::{FromRequest, Request, State},
    http::{HeaderMap, StatusCode, Uri, header::ORIGIN},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{BrowserAuth, authenticated_session, no_store, unique_header};
use crate::native_project_store::{Command, ProjectStore, StoreError};

const SNAPSHOT_PATH: &str = "/api/native-projects";
const DISPATCH_PATH: &str = "/api/native-projects/dispatch";
const MAX_ACTIVE_REQUESTS: usize = 4;
const MAX_BODY_TIME: Duration = Duration::from_secs(3);

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(SNAPSHOT_PATH, get(snapshot))
        .route(DISPATCH_PATH, post(dispatch))
        .layer(Extension(Arc::new(Semaphore::new(MAX_ACTIVE_REQUESTS))))
        .layer(middleware::from_fn(no_cache))
}

async fn no_cache(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

fn exact_origin(auth: &BrowserAuth, headers: &HeaderMap) -> bool {
    auth.local_request(headers)
        && unique_header(headers, ORIGIN) == Some(Some(auth.shared.origin.as_str()))
}

fn authorized(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    write: bool,
) -> Result<Arc<ProjectStore>, Failure> {
    let store = auth.project_metadata.as_ref().ok_or(Failure::Disabled)?;
    if !exact_origin(auth, headers) {
        return Err(Failure::Forbidden);
    }
    let state = auth.shared.state.lock().map_err(|_| Failure::Busy)?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .ok_or(Failure::Unauthorized)?;
    if write && !session.project_metadata_write {
        return Err(Failure::Forbidden);
    }
    Ok(store.clone())
}

#[derive(Debug)]
enum Failure {
    Disabled,
    Forbidden,
    Unauthorized,
    Invalid,
    Oversize,
    Timeout,
    Busy,
    Store(StoreError),
}

#[derive(Serialize)]
struct ErrorBody {
    code: &'static str,
}

impl Failure {
    fn response(self) -> Response {
        let (status, code) = match self {
            Self::Disabled => (StatusCode::NOT_FOUND, "metadata_unavailable"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::Invalid | Self::Store(StoreError::Invalid) => {
                (StatusCode::BAD_REQUEST, "invalid_metadata_request")
            }
            Self::Oversize => (StatusCode::PAYLOAD_TOO_LARGE, "metadata_request_too_large"),
            Self::Timeout => (StatusCode::REQUEST_TIMEOUT, "metadata_request_timeout"),
            Self::Store(StoreError::NotFound) => (StatusCode::NOT_FOUND, "metadata_not_found"),
            Self::Store(StoreError::Conflict) => (StatusCode::CONFLICT, "metadata_conflict"),
            Self::Store(StoreError::Limit) => (StatusCode::CONFLICT, "metadata_limit"),
            Self::Store(StoreError::Storage) | Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "metadata_busy_or_unavailable",
            ),
        };
        no_store((status, Json(ErrorBody { code })))
    }
}

fn access(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    uri: &Uri,
    write: bool,
    slots: Arc<Semaphore>,
) -> Result<(Arc<ProjectStore>, OwnedSemaphorePermit), Failure> {
    let store = authorized(auth, headers, write)?;
    if uri.query().is_some() {
        return Err(Failure::Invalid);
    }
    let permit = slots.try_acquire_owned().map_err(|_| Failure::Busy)?;
    Ok((store, permit))
}

async fn store_request<T>(
    (store, permit): (Arc<ProjectStore>, OwnedSemaphorePermit),
    perform: impl FnOnce(&ProjectStore) -> Result<T, StoreError> + Send + 'static,
) -> Response
where
    T: Serialize + Send + 'static,
{
    // Keep the slot even if the request is cancelled while its DB operation
    // runs; otherwise client disconnects could exceed the worker bound.
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        perform(&store)
    })
    .await
    {
        Ok(Ok(value)) => no_store(Json(value)),
        Ok(Err(error)) => Failure::Store(error).response(),
        Err(_) => Failure::Busy.response(),
    }
}

async fn snapshot(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    match access(&auth, &headers, &uri, false, slots) {
        Ok(access) => store_request(access, ProjectStore::snapshot).await,
        Err(error) => error.response(),
    }
}

async fn dispatch(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    // Check origin and session before polling potentially slow or malformed
    // input. Hold a worker slot across both parsing and any subsequent write.
    let access = match access(&auth, request.headers(), request.uri(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let command = match tokio::time::timeout(
        MAX_BODY_TIME,
        Json::<Command>::from_request(request, &()),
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
    store_request(access, move |store| store.dispatch(command)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, header::HOST};
    use uuid::Uuid;

    #[test]
    fn requires_single_exact_origin_and_host_for_metadata() {
        let auth = BrowserAuth::new("127.0.0.1:43831".parse().unwrap(), Uuid::nil(), None).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("127.0.0.1:43831"));
        assert!(!exact_origin(&auth, &headers));
        headers.insert(ORIGIN, HeaderValue::from_static("http://127.0.0.1:43832"));
        assert!(!exact_origin(&auth, &headers));
        headers.insert(ORIGIN, HeaderValue::from_static("http://127.0.0.1:43831"));
        assert!(exact_origin(&auth, &headers));

        let mut duplicate_origin = headers.clone();
        duplicate_origin.append(ORIGIN, HeaderValue::from_static("http://127.0.0.1:43831"));
        assert!(!exact_origin(&auth, &duplicate_origin));
        headers.append(HOST, HeaderValue::from_static("127.0.0.1:43831"));
        assert!(!exact_origin(&auth, &headers));

        assert!(matches!(
            authorized(&auth, &HeaderMap::new(), true),
            Err(Failure::Disabled)
        ));
    }
}
