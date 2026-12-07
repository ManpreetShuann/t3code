//! Explicit opt-in HTTP adapter for one locally provisioned ACP owner. Never
//! merge this router into the default application or bind it off loopback.
//! This module does not create a server, open a provider or discover secrets.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use subtle::ConstantTimeEq;

use crate::services::orchestration::db::{StoreError, Stored};

use super::{
    bound_acp_actor::BoundAcpOwner,
    bound_acp_http_intake::BoundAcpHttpIntake,
    bound_acp_original_bounded::BoundAcpOriginalBounded,
    bound_acp_original_cursor::BoundAcpOriginalCursor,
    bound_acp_original_history::{BoundAcpOriginalHistory, BoundAcpOriginalHistoryPage},
    bound_acp_original_projects::BoundAcpOriginalProjectSnapshot,
    bound_acp_owned_store::BoundAcpCatalog,
    bound_acp_project_wire::{
        BOUND_PROJECT_MAX_SEND_BODY, BoundAcpProjectSend, bound_project_command_id,
        bound_project_thread_id, project_bound_acp_history, project_bound_acp_run,
    },
    bound_acp_route_status::BoundAcpRouteStatus,
    ids::{CommandId, RunId},
};

const BODY_LIMIT_TIME: Duration = Duration::from_secs(5);

/// Must come from trusted local provisioning, never a client request.
/// The caller controls a dedicated listener bound to this exact endpoint and
/// must supply a fresh cryptographically random 32-byte token as lowercase
/// hex. Keep the token in the Authorization header, not a URI or a cookie.
pub struct BoundAcpHttpConfig {
    pub bind: SocketAddr,
    pub origin: String,
    pub token: String,
    pub command: CommandId,
    pub stop_command: CommandId,
    pub intake: BoundAcpHttpIntake,
}

struct HttpState {
    authority: String,
    config: BoundAcpHttpConfig,
    run: RunId,
    owner: BoundAcpOwner,
    catalog: Option<BoundAcpCatalog>,
    original_projects: Option<BoundAcpOriginalProjectSnapshot>,
}

/// Construct the private router only. An exact loopback Host and same Origin
/// (including port), and one Bearer header are mandatory on every handler,
/// even for read-only status. A rejected request never polls the request body
/// or addresses the owner.
pub fn bound_acp_http_router(owner: BoundAcpOwner, config: BoundAcpHttpConfig) -> Stored<Router> {
    build_router(owner, config, None, None)
}

/// The app provisioning path alone may pair a scoped catalog snapshot with
/// the private router. Other test/proof owners retain their current routes.
pub(super) fn bound_acp_http_router_with_catalog(
    owner: BoundAcpOwner,
    config: BoundAcpHttpConfig,
    catalog: BoundAcpCatalog,
    original_projects: Option<BoundAcpOriginalProjectSnapshot>,
) -> Stored<Router> {
    build_router(owner, config, Some(catalog), original_projects)
}

fn build_router(
    owner: BoundAcpOwner,
    config: BoundAcpHttpConfig,
    catalog: Option<BoundAcpCatalog>,
    original_projects: Option<BoundAcpOriginalProjectSnapshot>,
) -> Stored<Router> {
    let authority = config.bind.to_string();
    if !config.bind.ip().is_loopback()
        || config.bind.port() == 0
        || config.origin != format!("http://{authority}")
        || config.token.len() != 64
        || !config
            .token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        || config.intake.thread() != owner.thread()
        || catalog.as_ref().is_some_and(|catalog| {
            let [thread] = catalog.snapshot().threads.as_slice() else {
                return true;
            };
            thread.id != owner.thread().as_str()
        })
        || bound_project_thread_id(owner.thread().as_str()).is_err()
        || config.command == config.stop_command
        || bound_project_command_id(config.command.as_str()).is_err()
        || bound_project_command_id(config.stop_command.as_str()).is_err()
    {
        return Err(StoreError(
            "invalid bound ACP private HTTP configuration".into(),
        ));
    }
    let run = config.intake.run_for(&config.command)?;
    let has_catalog = catalog.is_some();
    let has_original_projects = original_projects.is_some();
    let state = Arc::new(HttpState {
        authority,
        config,
        run,
        owner,
        catalog,
        original_projects,
    });
    let router = Router::new()
        .route("/bound-acp/send", post(send))
        .route("/bound-acp/{command}/stop", post(stop))
        .route("/bound-acp/{command}/status", get(status))
        .route("/bound-acp/{command}/history", get(history));
    let router = if has_catalog {
        router.route("/api/native-projects", get(catalog_snapshot))
    } else {
        router
    };
    let router = if has_original_projects {
        router
            .route("/api/projects", get(original_project_snapshot))
            .route(
                "/api/orchestration/threads/{threadId}/history",
                get(original_history),
            )
            .route(
                "/api/orchestration/threads/{threadId}/bounded",
                get(original_bounded),
            )
    } else {
        router
    };
    Ok(router.with_state(state))
}

async fn original_project_snapshot(
    State(state): State<Arc<HttpState>>,
    request: Request,
) -> Response {
    if !authorized(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    // Axum's GET router otherwise falls back to the same handler for HEAD.
    if request.method() != Method::GET {
        return private((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response());
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    // This immutable original-contract snapshot is not the native catalog.
    // Only the explicitly authorized request may access the scratch path.
    match state.original_projects.as_ref() {
        Some(projects) => private(Json(projects).into_response()),
        None => rejected(StatusCode::NOT_FOUND),
    }
}

/// Exact original bounded snapshot for the opt-in, completed owned thread.
/// This lane does not advertise compact fields or accept query options.
async fn original_bounded(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    if !authorized(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET {
        return private((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response());
    }
    if state.original_projects.is_none()
        || request.uri().path()
            != format!(
                "/api/orchestration/threads/{}/bounded",
                state.owner.thread().as_str()
            )
    {
        return rejected(StatusCode::NOT_FOUND);
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    match state.owner.original_bounded().await {
        Ok(BoundAcpOriginalBounded::Completed(snapshot)) => private(Json(snapshot).into_response()),
        Ok(BoundAcpOriginalBounded::Absent) => rejected(StatusCode::NOT_FOUND),
        Ok(BoundAcpOriginalBounded::Pending | BoundAcpOriginalBounded::Interrupted) | Err(_) => {
            rejected(StatusCode::CONFLICT)
        }
    }
}

/// A bounded first-turn page in the original response schema, strictly
/// anchored to the completed local timeline. No cursor is minted here.
async fn original_history(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    if !authorized_authority(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET {
        return private((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response());
    }
    // Compare the raw path before reading the body or addressing the actor.
    // Do not accept an encoded alias or route another thread into this owner.
    if state.original_projects.is_none()
        || request.uri().path()
            != format!(
                "/api/orchestration/threads/{}/history",
                state.owner.thread().as_str()
            )
    {
        return rejected(StatusCode::NOT_FOUND);
    }
    // Base64url needs neither percent encoding nor a form decoder. Extra
    // keys/values, an empty cursor, or any encoded alias are refused.
    let Some(cursor) = request
        .uri()
        .query()
        .and_then(|query| query.strip_prefix("cursor="))
        .and_then(|raw| BoundAcpOriginalCursor::decode(raw).ok())
    else {
        return rejected(StatusCode::BAD_REQUEST);
    };
    if let Err(response) = require_empty(request).await {
        return response;
    }
    match state.owner.original_history().await {
        Ok(BoundAcpOriginalHistory::Completed(page)) => original_history_slice(&page, &cursor),
        Ok(BoundAcpOriginalHistory::Absent) => rejected(StatusCode::NOT_FOUND),
        Ok(BoundAcpOriginalHistory::Pending | BoundAcpOriginalHistory::Interrupted) | Err(_) => {
            rejected(StatusCode::CONFLICT)
        }
    }
}

fn original_history_slice(
    page: &BoundAcpOriginalHistoryPage,
    cursor: &BoundAcpOriginalCursor,
) -> Response {
    if page.has_more_history || page.next_cursor.is_some() {
        return rejected(StatusCode::CONFLICT);
    }
    let Some(index) = usize::try_from(cursor.position)
        .ok()
        .filter(|index| *index < page.items.len())
    else {
        return rejected(StatusCode::BAD_REQUEST);
    };
    let item = &page.items[index];
    if item.visibility != "local" {
        return rejected(StatusCode::CONFLICT);
    }
    let Some(ordinal) = item.item["ordinal"].as_u64() else {
        return rejected(StatusCode::CONFLICT);
    };
    let expected = BoundAcpOriginalCursor {
        snapshot_sequence: page.snapshot_sequence,
        source_thread: item.source_thread_id.clone(),
        source_item: item.source_item_id.clone(),
        position: item.position,
        ordinal: Some(ordinal),
        inclusive: cursor.inclusive,
    };
    if cursor.require_exact_local(&expected).is_err() {
        return rejected(StatusCode::BAD_REQUEST);
    }
    let end = index + usize::from(cursor.inclusive);
    private(
        Json(json!({
            "snapshotSequence": page.snapshot_sequence,
            "items": &page.items[..end],
            "nextCursor": null,
            "hasMoreHistory": false,
        }))
        .into_response(),
    )
}

async fn catalog_snapshot(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    if !authorized(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    match state.catalog.as_ref() {
        Some(catalog) => private(Json(catalog.snapshot()).into_response()),
        None => rejected(StatusCode::NOT_FOUND),
    }
}

async fn send(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    if !authorized(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if unique_header(request.headers(), header::CONTENT_TYPE) != Some("application/json")
        || request.headers().contains_key(header::CONTENT_ENCODING)
    {
        return rejected(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let bytes = match tokio::time::timeout(
        BODY_LIMIT_TIME,
        to_bytes(request.into_body(), BOUND_PROJECT_MAX_SEND_BODY),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return rejected(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => return rejected(StatusCode::REQUEST_TIMEOUT),
    };
    let input = match serde_json::from_slice::<BoundAcpProjectSend>(&bytes) {
        Ok(input) if input.command_id() == &state.config.command => input,
        _ => return rejected(StatusCode::BAD_REQUEST),
    };
    let trusted = match state.config.intake.send(input.command_id(), input.text()) {
        Ok(trusted) if trusted.run == state.run => trusted,
        _ => return rejected(StatusCode::BAD_REQUEST),
    };
    projected_status(&state, state.owner.send(trusted).await).await
}

async fn stop(
    State(state): State<Arc<HttpState>>,
    Path(command): Path<String>,
    request: Request,
) -> Response {
    if let Err(response) = authorize_empty(&state, &command, request).await {
        return response;
    }
    let trusted = match state
        .config
        .intake
        .stop(&state.config.stop_command, &state.run)
    {
        Ok(trusted) => trusted,
        Err(_) => return rejected(StatusCode::CONFLICT),
    };
    // The owner independently requires the exact current Send's run. A
    // configured candidate run is not evidence that a Send was accepted.
    projected_status(&state, state.owner.stop(trusted).await).await
}

async fn status(
    State(state): State<Arc<HttpState>>,
    Path(command): Path<String>,
    request: Request,
) -> Response {
    if let Err(response) = authorize_empty(&state, &command, request).await {
        return response;
    }
    projected_status(&state, state.owner.status(&state.config.command).await).await
}

async fn history(
    State(state): State<Arc<HttpState>>,
    Path(command): Path<String>,
    request: Request,
) -> Response {
    if let Err(response) = authorize_empty(&state, &command, request).await {
        return response;
    }
    let history = match state.owner.history(&state.config.command).await {
        Ok(history) => history,
        Err(_) => return rejected(StatusCode::CONFLICT),
    };
    match project_bound_acp_history(&state.config.command, &history) {
        Ok(result) => private(Json(result).into_response()),
        Err(_) => rejected(StatusCode::CONFLICT),
    }
}

async fn projected_status(state: &HttpState, result: Stored<BoundAcpRouteStatus>) -> Response {
    let Ok(status) = result else {
        return rejected(StatusCode::CONFLICT);
    };
    let history = if matches!(&status, BoundAcpRouteStatus::Completed { .. }) {
        match state.owner.history(&state.config.command).await {
            Ok(history) => Some(history),
            Err(_) => return rejected(StatusCode::CONFLICT),
        }
    } else {
        None
    };
    match project_bound_acp_run(&state.config.command, &status, history.as_ref()) {
        Ok(result) => private(Json(result).into_response()),
        Err(_) => rejected(StatusCode::CONFLICT),
    }
}

async fn authorize_empty(
    state: &HttpState,
    command: &str,
    request: Request,
) -> Result<(), Response> {
    if !authorized(state, &request) {
        return Err(rejected(StatusCode::FORBIDDEN));
    }
    if command != state.config.command.as_str() {
        return Err(rejected(StatusCode::NOT_FOUND));
    }
    require_empty(request).await
}

async fn require_empty(request: Request) -> Result<(), Response> {
    match tokio::time::timeout(BODY_LIMIT_TIME, to_bytes(request.into_body(), 0)).await {
        Ok(Ok(bytes)) if bytes.is_empty() => Ok(()),
        Ok(_) => Err(rejected(StatusCode::BAD_REQUEST)),
        Err(_) => Err(rejected(StatusCode::REQUEST_TIMEOUT)),
    }
}

fn authorized(state: &HttpState, request: &Request) -> bool {
    request.uri().query().is_none() && authorized_authority(state, request)
}

fn authorized_authority(state: &HttpState, request: &Request) -> bool {
    let headers = request.headers();
    if request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || unique_header(headers, header::HOST) != Some(state.authority.as_str())
        || unique_header(headers, header::ORIGIN) != Some(state.config.origin.as_str())
    {
        return false;
    }
    unique_header(headers, header::AUTHORIZATION)
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|candidate| {
            candidate.len() == 64
                && bool::from(candidate.as_bytes().ct_eq(state.config.token.as_bytes()))
        })
}

fn unique_header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn rejected(status: StatusCode) -> Response {
    // Never expose DB errors, the owner's exact lease state, prompt or raw
    // peer responses in error details.
    private(status.into_response())
}

fn private(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}
