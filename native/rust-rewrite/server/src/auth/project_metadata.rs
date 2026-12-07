//! Private loopback metadata API for native Rust projects and threads.
//! The metadata endpoints do not open workspaces or launch providers. An
//! explicitly enabled, separately scoped viewer can read a bound Git index.

#[path = "project_appearance.rs"]
mod project_appearance;

#[path = "project_composer_draft.rs"]
mod project_composer_draft;

#[path = "project_composer_preferences.rs"]
mod project_composer_preferences;

#[path = "project_git_head.rs"]
mod project_git_head;

#[path = "project_git_index.rs"]
mod project_git_index;

#[path = "project_runs.rs"]
mod project_runs;

#[path = "project_thread_pins.rs"]
mod project_thread_pins;

#[path = "project_transcript_search.rs"]
mod project_transcript_search;

use std::{
    collections::HashSet,
    future::pending,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Request, State},
    http::{HeaderMap, StatusCode, Uri, header::ORIGIN},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use super::{
    BrowserAuth, GeneratedProjectComposer, authenticated_session, no_store, unique_header,
};
use crate::{
    acp_transport::PromptStopReason,
    fixture_acp_peer::run_fixture_choice,
    native_project_store::{
        ChatPage, ChatPreparation, ChatRequest, ChatTurn, Command, ProjectStore, StoreError,
    },
    services::orch_engine::project_preview::{PreviewActorStatus, PreviewActorTurn, PreviewError},
};

const SNAPSHOT_PATH: &str = "/api/native-projects";
const DISPATCH_PATH: &str = "/api/native-projects/dispatch";
const TURNS_PATH: &str = "/api/native-projects/threads/{thread_id}/turns";
const MAX_TURN_TIME: Duration = Duration::from_secs(3);
const MAX_TURN_REPLY: usize = 1024;
const MAX_CHAT_BODY: usize = 2048;
const MAX_ACTIVE_REQUESTS: usize = 4;
const MAX_BODY_TIME: Duration = Duration::from_secs(3);

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(SNAPSHOT_PATH, get(snapshot))
        .route(DISPATCH_PATH, post(dispatch))
        .route(TURNS_PATH, get(history).post(send_turn))
        .merge(project_runs::routes())
        .merge(project_git_index::routes())
        .merge(project_git_head::routes())
        .merge(project_appearance::routes())
        .merge(project_composer_preferences::routes())
        .merge(project_composer_draft::routes())
        .merge(project_transcript_search::routes())
        .merge(project_thread_pins::routes())
        .layer(Extension(Arc::new(project_runs::Runs::new())))
        .layer(Extension(Arc::new(ActiveThreads::default())))
        .layer(Extension(Arc::new(Semaphore::new(MAX_ACTIVE_REQUESTS))))
        .layer(middleware::from_fn(no_cache))
}

// The generated catalog and engine have their own opt-in, read-only project
// domain. Omit legacy handlers entirely rather than joining stores or relying
// on ordinary metadata-write checks.
pub(super) fn generated_routes() -> Router<BrowserAuth> {
    Router::new()
        .route(SNAPSHOT_PATH, get(generated_snapshot))
        .route(TURNS_PATH, get(generated_history))
        .merge(project_runs::generated_routes())
        .merge(project_composer_preferences::generated_routes())
        .layer(Extension(Arc::new(project_runs::Runs::new())))
        .layer(Extension(Arc::new(ActiveThreads::default())))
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

fn authorize_generated(
    auth: &BrowserAuth,
    headers: &HeaderMap,
) -> Result<(Arc<GeneratedProjectComposer>, Uuid), Failure> {
    let generated = auth
        .generated_project_composer
        .as_ref()
        .ok_or(Failure::Disabled)?;
    if !exact_origin(auth, headers) {
        return Err(Failure::Forbidden);
    }
    let state = auth.shared.state.lock().map_err(|_| Failure::Busy)?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .ok_or(Failure::Unauthorized)?;
    if !session.generated_project_composer {
        return Err(Failure::Forbidden);
    }
    Ok((generated.clone(), session.id))
}

fn generated_chat_turn(turn: PreviewActorTurn) -> Option<ChatTurn> {
    let PreviewActorStatus::Completed { reply, .. } = turn.status else {
        return None;
    };
    Some(ChatTurn {
        ordinal: 1,
        command_id: turn.command.to_string(),
        text: turn.prompt,
        reply,
        profile: Default::default(),
        model: Default::default(),
        mode: Default::default(),
    })
}

fn generated_read_failure(error: PreviewError) -> Failure {
    match error {
        PreviewError::Invalid => Failure::Store(StoreError::NotFound),
        PreviewError::State => Failure::Busy,
    }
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
    FixtureFailed,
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
            Self::FixtureFailed => (StatusCode::BAD_GATEWAY, "synthetic_turn_failed"),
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

async fn generated_snapshot(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (generated, owner) = match authorize_generated(&auth, &headers) {
        Ok(scope) => scope,
        Err(error) => return error.response(),
    };
    if uri.query().is_some() {
        return Failure::Invalid.response();
    }
    let Ok(permit) = slots.try_acquire_owned() else {
        return Failure::Busy.response();
    };
    let response = store_request((generated.catalog.clone(), permit), ProjectStore::snapshot).await;
    if !authorize_generated(&auth, &headers).is_ok_and(|(_, current)| current == owner) {
        return Failure::Unauthorized.response();
    }
    response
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

#[derive(Default)]
struct ActiveThreads(Mutex<HashSet<String>>);

struct PendingTurn {
    threads: Arc<ActiveThreads>,
    id: String,
}

impl ActiveThreads {
    fn start(self: Arc<Self>, id: String) -> Result<PendingTurn, Failure> {
        if !self.0.lock().map_err(|_| Failure::Busy)?.insert(id.clone()) {
            return Err(Failure::Busy);
        }
        Ok(PendingTurn { threads: self, id })
    }
}

impl Drop for PendingTurn {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.threads.0.lock() {
            entries.remove(&self.id);
        }
    }
}

fn authorize_chat(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    write: bool,
    slots: Arc<Semaphore>,
) -> Result<(Arc<ProjectStore>, OwnedSemaphorePermit), Failure> {
    if !auth.synthetic_project_chat {
        return Err(Failure::Disabled);
    }
    let store = authorized(auth, headers, write)?;
    let permit = slots.try_acquire_owned().map_err(|_| Failure::Busy)?;
    Ok((store, permit))
}

fn project_run_owner(auth: &BrowserAuth, headers: &HeaderMap) -> Result<Uuid, Failure> {
    let state = auth.shared.state.lock().map_err(|_| Failure::Busy)?;
    authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .map(|session| session.id)
        .ok_or(Failure::Unauthorized)
}

fn before_cursor(query: Option<&str>) -> Result<Option<u64>, Failure> {
    query
        .map(|query| {
            let value = query.strip_prefix("before=").ok_or(Failure::Invalid)?;
            if value.is_empty()
                || value.len() > 2
                || value.starts_with('0')
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(Failure::Invalid);
            }
            value.parse::<u64>().map_err(|_| Failure::Invalid)
        })
        .transpose()
}

async fn history(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Path(thread_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let access = match authorize_chat(&auth, &headers, false, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    let before = match before_cursor(uri.query()) {
        Ok(cursor) => cursor,
        Err(error) => return error.response(),
    };
    store_request(access, move |store| store.chat_history(&thread_id, before)).await
}

async fn generated_history(
    State(auth): State<BrowserAuth>,
    Path(thread_id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let (generated, owner) = match authorize_generated(&auth, &headers) {
        Ok(scope) => scope,
        Err(error) => return error.response(),
    };
    if !project_runs::canonical_uuid(&thread_id) {
        return Failure::Invalid.response();
    }
    let Ok(thread) = Uuid::try_parse(&thread_id) else {
        return Failure::Invalid.response();
    };
    let before = match before_cursor(uri.query()) {
        Ok(cursor) if cursor.is_none_or(|value| value <= 64) => cursor,
        _ => return Failure::Invalid.response(),
    };
    let result = generated.actor.first(thread).await;
    if !authorize_generated(&auth, &headers).is_ok_and(|(_, current)| current == owner) {
        return Failure::Unauthorized.response();
    }
    match result {
        Ok(turn) => no_store(Json(ChatPage {
            turns: turn
                .filter(|_| before != Some(1))
                .and_then(generated_chat_turn)
                .into_iter()
                .collect(),
            before: None,
        })),
        Err(error) => generated_read_failure(error).response(),
    }
}

async fn send_turn(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Extension(threads): Extension<Arc<ActiveThreads>>,
    Extension(runs): Extension<Arc<project_runs::Runs>>,
    Path(thread_id): Path<String>,
    mut request: Request,
) -> Response {
    let (store, permit) = match authorize_chat(&auth, request.headers(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    if request.uri().query().is_some() {
        return Failure::Invalid.response();
    }
    DefaultBodyLimit::max(MAX_CHAT_BODY).apply(&mut request);
    let input = match tokio::time::timeout(
        MAX_BODY_TIME,
        Json::<ChatRequest>::from_request(request, &()),
    )
    .await
    {
        Ok(Ok(Json(input))) => input,
        Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Failure::Oversize.response();
        }
        Ok(Err(_)) => return Failure::Invalid.response(),
        Err(_) => return Failure::Timeout.response(),
    };
    let turn = match threads.start(thread_id.clone()) {
        Ok(turn) => turn,
        Err(error) => return error.response(),
    };
    match runs.reserved(&thread_id, &input.command_id) {
        Ok(false) => {}
        Ok(true) => return Failure::Store(StoreError::Conflict).response(),
        Err(error) => return error.response(),
    }
    let probe_store = store.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        let result = probe_store.prepare_chat(&thread_id, &input);
        (result, thread_id, input, permit, turn)
    })
    .await;
    let (thread_id, input, permit, turn, generation) = match prepared {
        Ok((Ok(ChatPreparation::Replay(turn)), _, _, _, _)) => return no_store(Json(turn)),
        Ok((Ok(ChatPreparation::Pending(generation)), thread_id, input, permit, turn)) => {
            (thread_id, input, permit, turn, generation)
        }
        Ok((Err(error), _, _, _, _)) => return Failure::Store(error).response(),
        Err(_) => return Failure::Busy.response(),
    };

    // The requester selects fixed in-memory fixture options and bounded
    // literal text, never paths, credentials, programs or providers.
    let mut reply = String::new();
    let mut overflow = false;
    let done = tokio::time::timeout(
        MAX_TURN_TIME,
        run_fixture_choice(
            input.profile,
            input.model,
            input.mode,
            &input.text,
            pending(),
            |chunk| {
                if reply.len().saturating_add(chunk.len()) > MAX_TURN_REPLY {
                    overflow = true;
                } else {
                    reply.push_str(chunk);
                }
            },
        ),
    )
    .await;
    if overflow || !matches!(done, Ok(Ok(PromptStopReason::EndTurn))) {
        return Failure::FixtureFailed.response();
    }
    store_request((store, permit), move |store| {
        let _turn = turn;
        store.commit_chat(&thread_id, &input, &reply, generation)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, header::HOST};
    use uuid::Uuid;

    #[test]
    fn generated_history_projection_exposes_only_the_exact_completed_turn() {
        let command = Uuid::parse_str("875475af-9deb-499f-b3ae-bdad1f8d5071").unwrap();
        let project = |status| {
            generated_chat_turn(PreviewActorTurn {
                command,
                prompt: "generated prompt".to_owned(),
                status,
            })
        };
        for status in [
            PreviewActorStatus::Missing,
            PreviewActorStatus::Running,
            PreviewActorStatus::Failed,
            PreviewActorStatus::Interrupted,
        ] {
            assert!(project(status).is_none());
        }
        let turn = project(PreviewActorStatus::Completed {
            reply: "durable reply".to_owned(),
            completed_at: "2026-12-07T00:00:00Z".to_owned(),
        })
        .unwrap();
        assert_eq!(
            serde_json::to_value(turn).unwrap(),
            serde_json::json!({
                "ordinal": 1,
                "commandId": command.to_string(),
                "text": "generated prompt",
                "reply": "durable reply"
            })
        );
    }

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
