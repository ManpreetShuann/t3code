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
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::services::orchestration::db::{StoreError, Stored};

use super::{
    bound_acp_actor::{BoundAcpOwner, BoundAcpTwoTurnRead},
    bound_acp_http_intake::BoundAcpHttpIntake,
    bound_acp_native_history::{BoundAcpNativeHistory, BoundAcpNativeTurn},
    bound_acp_original_bounded::BoundAcpOriginalBounded,
    bound_acp_original_cursor::BoundAcpOriginalCursor,
    bound_acp_original_history::{BoundAcpOriginalHistory, BoundAcpOriginalHistoryItem},
    bound_acp_original_projects::BoundAcpOriginalProjectSnapshot,
    bound_acp_owned_store::BoundAcpCatalog,
    bound_acp_project_wire::{
        BOUND_PROJECT_MAX_SEND_BODY, BoundAcpProjectPhase, BoundAcpProjectSend,
        bound_project_command_id, bound_project_thread_id, project_bound_acp_history,
        project_bound_acp_run,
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

/// Distinct explicit private mode. Neither request bodies nor query options
/// can add a slot, and the second slot never acquires its own Stop route.
pub struct BoundAcpTwoSlotHttpConfig {
    pub first: BoundAcpHttpConfig,
    pub second_command: CommandId,
}

/// Trusted local opt-in. The stop receipt ID is never a client parameter.
pub(super) struct BoundAcpTwoSlotStoppableHttpConfig {
    pub two_slot: BoundAcpTwoSlotHttpConfig,
    pub second_stop_command: CommandId,
}

struct SecondHttpSlot {
    command: CommandId,
    run: RunId,
    stop_command: Option<CommandId>,
}

enum OriginalSurface {
    None,
    SelectedNaturalOnly,
    SelectedSecondStoppable,
    Projects(BoundAcpOriginalProjectSnapshot),
    #[cfg(unix)]
    GeneratedTwoTurnHistory,
}

struct HttpState {
    authority: String,
    config: BoundAcpHttpConfig,
    run: RunId,
    owner: BoundAcpOwner,
    catalog: Option<BoundAcpCatalog>,
    original_projects: Option<BoundAcpOriginalProjectSnapshot>,
    second: Option<SecondHttpSlot>,
    generated_two_turn_history: bool,
}

/// Construct the private router only. An exact loopback Host and same Origin
/// (including port), and one Bearer header are mandatory on every handler,
/// even for read-only status. A rejected request never polls the request body
/// or addresses the owner.
pub fn bound_acp_http_router(owner: BoundAcpOwner, config: BoundAcpHttpConfig) -> Stored<Router> {
    build_router(owner, config, None, OriginalSurface::None, None, None)
}

/// Ordinary private routes with exactly two preissued ordered slots. This
/// never mounts the original contract routes or attaches a retained owner.
pub fn bound_acp_two_slot_http_router(
    owner: BoundAcpOwner,
    config: BoundAcpTwoSlotHttpConfig,
) -> Stored<Router> {
    build_router(
        owner,
        config.first,
        None,
        OriginalSurface::None,
        Some(config.second_command),
        None,
    )
}

pub(super) fn bound_acp_two_slot_http_router_with_catalog(
    owner: BoundAcpOwner,
    config: BoundAcpTwoSlotHttpConfig,
    catalog: BoundAcpCatalog,
) -> Stored<Router> {
    build_router(
        owner,
        config.first,
        Some(catalog),
        OriginalSurface::None,
        Some(config.second_command),
        None,
    )
}

pub(super) fn bound_acp_selected_natural_two_slot_router(
    owner: BoundAcpOwner,
    config: BoundAcpTwoSlotHttpConfig,
    catalog: BoundAcpCatalog,
) -> Stored<Router> {
    build_router(
        owner,
        config.first,
        Some(catalog),
        OriginalSurface::SelectedNaturalOnly,
        Some(config.second_command),
        None,
    )
}

pub(super) fn bound_acp_selected_second_stoppable_two_slot_router(
    owner: BoundAcpOwner,
    config: BoundAcpTwoSlotStoppableHttpConfig,
    catalog: BoundAcpCatalog,
) -> Stored<Router> {
    build_router(
        owner,
        config.two_slot.first,
        Some(catalog),
        OriginalSurface::SelectedSecondStoppable,
        Some(config.two_slot.second_command),
        Some(config.second_stop_command),
    )
}

pub(super) fn bound_acp_two_slot_stoppable_http_router_with_catalog(
    owner: BoundAcpOwner,
    config: BoundAcpTwoSlotStoppableHttpConfig,
    catalog: BoundAcpCatalog,
) -> Stored<Router> {
    build_router(
        owner,
        config.two_slot.first,
        Some(catalog),
        OriginalSurface::None,
        Some(config.two_slot.second_command),
        Some(config.second_stop_command),
    )
}

/// An isolated generated Event Shell owner may expose only the original
/// history cursor read of two settled turns, never the project surfaces.
#[cfg(unix)]
pub(super) fn bound_acp_generated_two_turn_history_router(
    owner: BoundAcpOwner,
    config: BoundAcpTwoSlotStoppableHttpConfig,
    catalog: BoundAcpCatalog,
) -> Stored<Router> {
    build_router(
        owner,
        config.two_slot.first,
        Some(catalog),
        OriginalSurface::GeneratedTwoTurnHistory,
        Some(config.two_slot.second_command),
        Some(config.second_stop_command),
    )
}

/// The app provisioning path alone may pair a scoped catalog snapshot with
/// the private router. Other test/proof owners retain their current routes.
pub(super) fn bound_acp_http_router_with_catalog(
    owner: BoundAcpOwner,
    config: BoundAcpHttpConfig,
    catalog: BoundAcpCatalog,
    original_projects: Option<BoundAcpOriginalProjectSnapshot>,
) -> Stored<Router> {
    build_router(
        owner,
        config,
        Some(catalog),
        original_projects.map_or(OriginalSurface::None, OriginalSurface::Projects),
        None,
        None,
    )
}

fn build_router(
    owner: BoundAcpOwner,
    config: BoundAcpHttpConfig,
    catalog: Option<BoundAcpCatalog>,
    original: OriginalSurface,
    second_command: Option<CommandId>,
    second_stop_command: Option<CommandId>,
) -> Stored<Router> {
    let selected_second_stoppable = matches!(original, OriginalSurface::SelectedSecondStoppable);
    let (original_projects, generated_two_turn_history, selected_natural_only) = match original {
        OriginalSurface::None | OriginalSurface::SelectedSecondStoppable => (None, false, false),
        OriginalSurface::SelectedNaturalOnly => (None, false, true),
        OriginalSurface::Projects(snapshot) => (Some(snapshot), false, false),
        #[cfg(unix)]
        OriginalSurface::GeneratedTwoTurnHistory => (None, true, false),
    };
    let authority = config.bind.to_string();
    let exact_owner_slots = match (owner.ordered_commands(), &second_command) {
        (None, None) => true,
        (Some((first, second)), Some(configured_second)) => {
            first == &config.command && second == configured_second
        }
        _ => false,
    };
    if !exact_owner_slots
        || selected_natural_only != owner.selected_natural_only()
        || selected_second_stoppable != owner.selected_second_stoppable()
        || (selected_second_stoppable
            && (catalog.is_none() || second_command.is_none() || second_stop_command.is_none()))
        || (selected_natural_only
            && (catalog.is_none() || second_command.is_none() || second_stop_command.is_some()))
        || (generated_two_turn_history
            && (catalog.is_none() || second_command.is_none() || second_stop_command.is_none()))
        || owner.ordered_second_stop_command() != second_stop_command.as_ref()
        || second_stop_command.as_ref().is_some_and(|stop| {
            second_command.as_ref().is_none_or(|second| stop == second)
                || stop == &config.command
                || stop == &config.stop_command
                || bound_project_command_id(stop.as_str()).is_err()
        })
        || !config.bind.ip().is_loopback()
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
        || second_command.as_ref().is_some_and(|second| {
            original_projects.is_some()
                || second == &config.command
                || second == &config.stop_command
                || bound_project_command_id(second.as_str()).is_err()
        })
    {
        return Err(StoreError(
            "invalid bound ACP private HTTP configuration".into(),
        ));
    }
    let run = config.intake.run_for(&config.command)?;
    let second = second_command
        .map(|command| -> Stored<SecondHttpSlot> {
            let second_run = config.intake.run_for(&command)?;
            if second_run == run {
                return Err(StoreError("ambiguous bound ACP private slot run".into()));
            }
            Ok(SecondHttpSlot {
                command,
                run: second_run,
                stop_command: second_stop_command,
            })
        })
        .transpose()?;
    let has_second = second.is_some();
    let has_catalog = catalog.is_some();
    let has_original_projects = original_projects.is_some();
    let state = Arc::new(HttpState {
        authority,
        config,
        run,
        owner,
        catalog,
        original_projects,
        second,
        generated_two_turn_history,
    });
    let router = Router::new()
        .route("/bound-acp/send", post(send))
        .route("/bound-acp/{command}/status", get(status))
        .route("/bound-acp/{command}/history", get(history));
    let router = if selected_natural_only {
        router
    } else if selected_second_stoppable {
        let second = state
            .second
            .as_ref()
            .ok_or_else(|| StoreError("missing selected second slot".into()))?;
        // Only the canonical second Send URL exists. The distinct Stop
        // receipt is kept private and cannot address a different slot.
        router.route(
            &format!("/bound-acp/{}/stop", second.command),
            post(selected_second_stop),
        )
    } else {
        router.route("/bound-acp/{command}/stop", post(stop))
    };
    let router = if has_catalog {
        router.route("/api/native-projects", get(catalog_snapshot))
    } else {
        router
    };
    let router = if has_second {
        router
            .route(
                "/bound-acp/{command}/two-turn-history",
                get(two_turn_history),
            )
            .route("/bound-acp/{command}/eligibility", get(second_eligibility))
    } else {
        router
    };
    let router = if has_original_projects {
        router
            .route("/api/projects", get(original_project_snapshot))
            .route(
                "/api/orchestration/threads/{threadId}",
                get(original_detail),
            )
            .route(
                "/api/orchestration/threads/{threadId}/transcript",
                get(original_transcript),
            )
            .route(
                "/api/orchestration/threads/{threadId}/bounded",
                get(original_bounded),
            )
    } else {
        router
    };
    let router = if has_original_projects || generated_two_turn_history {
        router.route(
            "/api/orchestration/threads/{threadId}/history",
            get(original_history),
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

/// The private proof permits one complete, local, settled turn, with the same
/// scoped snapshot as the bounded reader. It is not a general thread export.
#[derive(Clone, Copy)]
pub(crate) enum OriginalThreadView {
    Detail,
    Transcript,
    Bounded,
}

impl OriginalThreadView {
    fn path(self, owned_thread_id: &str) -> String {
        let suffix = match self {
            Self::Detail => "",
            Self::Transcript => "/transcript",
            Self::Bounded => "/bounded",
        };
        format!("/api/orchestration/threads/{owned_thread_id}{suffix}")
    }

    pub(crate) fn project(self, mut bounded: Value, owned_thread_id: &str) -> Option<Value> {
        if matches!(self, Self::Bounded) {
            return Some(bounded);
        }
        // Never describe a partial page as the full detail/transcript.
        if bounded.get("hasMoreHistory") != Some(&Value::Bool(false))
            || bounded.get("historyCursor") != Some(&Value::Null)
        {
            return None;
        }
        let projection = bounded.get_mut("projection")?.take();
        if projection["thread"]["id"].as_str()? != owned_thread_id {
            return None;
        }
        if matches!(self, Self::Detail) {
            // The pinned original sends only these top-level fields.
            let sequence = bounded["snapshotSequence"].as_u64()?;
            return Some(json!({"snapshotSequence": sequence, "projection": projection}));
        }
        // Same title, update timestamp, and ordered visible items as the
        // original transcript. No provider state or cwd is exposed.
        let updated_at = projection["updatedAt"].as_str()?;
        let title = projection["thread"]["title"].as_str()?;
        let items = projection["visibleTurnItems"].as_array()?;
        Some(json!({
            "threadId": owned_thread_id,
            "title": title,
            "updatedAt": updated_at,
            "items": items,
        }))
    }
}

async fn original_detail(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    original_thread_view(state, request, OriginalThreadView::Detail).await
}

async fn original_transcript(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    original_thread_view(state, request, OriginalThreadView::Transcript).await
}

async fn original_bounded(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    original_thread_view(state, request, OriginalThreadView::Bounded).await
}

async fn original_thread_view(
    state: Arc<HttpState>,
    request: Request,
    view: OriginalThreadView,
) -> Response {
    if !authorized(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET {
        return private((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response());
    }
    // Compare the complete raw path before polling the body or addressing
    // the actor. Encoded aliases and all other thread IDs are refused.
    let owned_thread = state.owner.thread().as_str();
    if state.original_projects.is_none() || request.uri().path() != view.path(owned_thread) {
        return rejected(StatusCode::NOT_FOUND);
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    match state.owner.original_bounded().await {
        Ok(BoundAcpOriginalBounded::Completed(snapshot)) => {
            match view.project(*snapshot, owned_thread) {
                Some(snapshot) => private(Json(snapshot).into_response()),
                None => rejected(StatusCode::CONFLICT),
            }
        }
        Ok(BoundAcpOriginalBounded::Absent) => rejected(StatusCode::NOT_FOUND),
        Ok(BoundAcpOriginalBounded::Pending | BoundAcpOriginalBounded::Interrupted) | Err(_) => {
            rejected(StatusCode::CONFLICT)
        }
    }
}

/// A bounded original-format page strictly anchored to the completed local
/// timeline. No cursor is minted here. Generated two-slot mode must prove
/// both turns have settled naturally before releasing any history.
async fn original_history(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    if !authorized_authority(&state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if request.method() != Method::GET {
        return private((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response());
    }
    // Compare the raw path before reading the body or addressing the actor.
    // Do not accept an encoded alias or route another thread into this owner.
    if (state.original_projects.is_none() && !state.generated_two_turn_history)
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
    use super::bound_acp_actor::BoundAcpOriginalHistoryRead as Read;
    let result = state.owner.original_history().await;
    if state.generated_two_turn_history {
        return match result {
            Ok(Read::Two(page)) => {
                original_history_slice(page.snapshot_sequence, &page.items, &cursor)
            }
            _ => rejected(StatusCode::CONFLICT),
        };
    }
    project_original_single_history(result, &cursor)
}

/// Read one exact, plain-text original history page from a scoped owner.
/// The caller must already have authorized and matched the owning thread.
#[cfg(unix)]
pub(crate) async fn original_single_history_for_owner(
    owner: &BoundAcpOwner,
    raw_cursor: &str,
) -> Response {
    let Ok(cursor) = BoundAcpOriginalCursor::decode(raw_cursor) else {
        return rejected(StatusCode::BAD_REQUEST);
    };
    let response = project_original_single_history(owner.original_history().await, &cursor);
    // An empty receipt describes the first Send, not deletion of the thread.
    if response.status() == StatusCode::NOT_FOUND {
        return rejected(StatusCode::CONFLICT);
    }
    response
}

fn project_original_single_history(
    result: Stored<super::bound_acp_actor::BoundAcpOriginalHistoryRead>,
    cursor: &BoundAcpOriginalCursor,
) -> Response {
    use super::bound_acp_actor::BoundAcpOriginalHistoryRead as Read;
    match result {
        Ok(Read::One(BoundAcpOriginalHistory::Completed(page))) => {
            if page.has_more_history || page.next_cursor.is_some() {
                return rejected(StatusCode::CONFLICT);
            }
            original_history_slice(page.snapshot_sequence, &page.items, cursor)
        }
        Ok(Read::One(BoundAcpOriginalHistory::Absent)) => rejected(StatusCode::NOT_FOUND),
        Ok(Read::One(BoundAcpOriginalHistory::Pending | BoundAcpOriginalHistory::Interrupted))
        | Ok(Read::Two(_))
        | Err(_) => rejected(StatusCode::CONFLICT),
    }
}

fn original_history_slice(
    snapshot_sequence: u64,
    items: &[BoundAcpOriginalHistoryItem],
    cursor: &BoundAcpOriginalCursor,
) -> Response {
    let Some(index) = usize::try_from(cursor.position)
        .ok()
        .filter(|index| *index < items.len())
    else {
        return rejected(StatusCode::BAD_REQUEST);
    };
    let item = &items[index];
    if item.visibility != "local" {
        return rejected(StatusCode::CONFLICT);
    }
    let Some(ordinal) = item.item["ordinal"].as_u64() else {
        return rejected(StatusCode::CONFLICT);
    };
    let expected = BoundAcpOriginalCursor {
        snapshot_sequence,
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
            "snapshotSequence": snapshot_sequence,
            "items": &items[..end],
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
        Ok(input) => input,
        _ => return rejected(StatusCode::BAD_REQUEST),
    };
    let command = input.command_id();
    let (expected_run, second) = if command == &state.config.command {
        (&state.run, false)
    } else if let Some(slot) = state
        .second
        .as_ref()
        .filter(|slot| &slot.command == command)
    {
        (&slot.run, true)
    } else {
        return rejected(StatusCode::BAD_REQUEST);
    };
    let trusted = match state.config.intake.send(input.command_id(), input.text()) {
        Ok(trusted) if &trusted.run == expected_run => trusted,
        _ => return rejected(StatusCode::BAD_REQUEST),
    };
    let status = state.owner.send(trusted).await;
    if second {
        projected_second_status(&state, command, status, false).await
    } else {
        projected_status(&state, status).await
    }
}

async fn selected_second_stop(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    let Some(slot) = state.second.as_ref().filter(|slot| {
        state.owner.selected_second_stoppable()
            && request.uri().path() == format!("/bound-acp/{}/stop", slot.command)
    }) else {
        return unauthorized_or_missing(&state, &request);
    };
    let Some(stop) = slot.stop_command.as_ref() else {
        return unauthorized_or_missing(&state, &request);
    };
    stop_second(&state, slot, stop, request).await
}

async fn stop_second(
    state: &HttpState,
    slot: &SecondHttpSlot,
    stop_command: &CommandId,
    request: Request,
) -> Response {
    if !authorized(state, &request) {
        return rejected(StatusCode::FORBIDDEN);
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    let Ok(trusted) = state.config.intake.stop(stop_command, &slot.run) else {
        return rejected(StatusCode::CONFLICT);
    };
    projected_second_status(state, &slot.command, state.owner.stop(trusted).await, false).await
}

async fn stop(
    State(state): State<Arc<HttpState>>,
    Path(command): Path<String>,
    request: Request,
) -> Response {
    if state.second.is_some() && request.uri().path() != format!("/bound-acp/{command}/stop") {
        return unauthorized_or_missing(&state, &request);
    }
    if let Some((slot, stop_command)) = state.second.as_ref().and_then(|slot| {
        slot.stop_command
            .as_ref()
            .filter(|_| slot.command.as_str() == command)
            .map(|stop| (slot, stop))
    }) {
        return stop_second(&state, slot, stop_command, request).await;
    }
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
    if let Some(slot) = state.second.as_ref() {
        if let Err(response) = authorize_slot_read(&state, &request, &command, "status", false) {
            return response;
        }
        if command == slot.command.as_str() {
            if let Err(response) = require_empty(request).await {
                return response;
            }
            return projected_second_status(
                &state,
                &slot.command,
                state.owner.status(&slot.command).await,
                state.owner.selected_second_stoppable(),
            )
            .await;
        }
    }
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
    if let Some(slot) = state.second.as_ref() {
        if let Err(response) = authorize_slot_read(&state, &request, &command, "history", false) {
            return response;
        }
        if command == slot.command.as_str() {
            if let Err(response) = require_empty(request).await {
                return response;
            }
            return projected_second_history(&state, &slot.command).await;
        }
    }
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

async fn projected_second_status(
    state: &HttpState,
    command: &CommandId,
    result: Stored<BoundAcpRouteStatus>,
    expose_running_prefix: bool,
) -> Response {
    use BoundAcpProjectPhase as P;
    let phase = match result {
        Ok(BoundAcpRouteStatus::Unknown) => P::Unknown,
        Ok(BoundAcpRouteStatus::Unconfirmed) => P::Unconfirmed,
        // Only the authorized selected-stoppable status GET can see a running prefix.
        Ok(status @ BoundAcpRouteStatus::Running { .. }) if expose_running_prefix => {
            return match project_bound_acp_run(command, &status, None) {
                Ok(run) => private(Json(run).into_response()),
                Err(_) => rejected(StatusCode::CONFLICT),
            };
        }
        Ok(BoundAcpRouteStatus::Running { .. }) => P::Running,
        Ok(BoundAcpRouteStatus::Completed {
            reply,
            completed_at,
        }) => {
            let Ok(BoundAcpNativeHistory::Completed(turn)) = state.owner.history(command).await
            else {
                return rejected(StatusCode::CONFLICT);
            };
            if turn.reply != reply || turn.completed_at != completed_at {
                return rejected(StatusCode::CONFLICT);
            }
            let Some((phase, turn)) = second_completed(command, &turn) else {
                return rejected(StatusCode::CONFLICT);
            };
            return private(
                Json(json!({
                    "phase":phase,"text":turn.map_or("", |draft| draft.reply.as_str()),"turn":turn,
                }))
                .into_response(),
            );
        }
        Ok(BoundAcpRouteStatus::Stopping) if second_stop_enabled(state, command) => P::Stopping,
        Ok(BoundAcpRouteStatus::Interrupted) if second_stop_enabled(state, command) => P::Stopped,
        Ok(BoundAcpRouteStatus::Stopping | BoundAcpRouteStatus::Interrupted) | Err(_) => {
            return rejected(StatusCode::CONFLICT);
        }
    };
    private(Json(json!({"phase":phase,"text":"","turn":null})).into_response())
}

fn second_stop_enabled(state: &HttpState, command: &CommandId) -> bool {
    state
        .second
        .as_ref()
        .is_some_and(|slot| &slot.command == command && slot.stop_command.is_some())
}

async fn projected_second_history(state: &HttpState, command: &CommandId) -> Response {
    use BoundAcpProjectPhase as P;
    let history = match state.owner.history(command).await {
        Ok(history) => history,
        Err(_) => return rejected(StatusCode::CONFLICT),
    };
    let (phase, turn) = match &history {
        BoundAcpNativeHistory::Absent => (P::Unknown, None),
        BoundAcpNativeHistory::Pending => (P::Unconfirmed, None),
        BoundAcpNativeHistory::Interrupted if second_stop_enabled(state, command) => {
            (P::Stopped, None)
        }
        BoundAcpNativeHistory::Interrupted => return rejected(StatusCode::CONFLICT),
        BoundAcpNativeHistory::Completed(turn) => {
            let Some(pair) = second_completed(command, turn) else {
                return rejected(StatusCode::CONFLICT);
            };
            pair
        }
    };
    private(
        Json(json!({"phase":phase,"turns":turn.into_iter().collect::<Vec<_>>(),"before":null}))
            .into_response(),
    )
}

async fn second_eligibility(
    State(state): State<Arc<HttpState>>,
    Path(command): Path<String>,
    request: Request,
) -> Response {
    if let Err(response) = authorize_slot_read(&state, &request, &command, "eligibility", true) {
        return response;
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    match state.owner.second_send_eligible().await {
        Ok(eligible) => private(Json(json!({"eligible":eligible})).into_response()),
        Err(_) => rejected(StatusCode::CONFLICT),
    }
}

async fn two_turn_history(
    State(state): State<Arc<HttpState>>,
    Path(command): Path<String>,
    request: Request,
) -> Response {
    if let Err(response) = authorize_slot_read(&state, &request, &command, "two-turn-history", true)
    {
        return response;
    }
    if let Err(response) = require_empty(request).await {
        return response;
    }
    let Some(second) = state.second.as_ref() else {
        return rejected(StatusCode::NOT_FOUND);
    };
    let Ok(BoundAcpTwoTurnRead::Completed(pair)) = state.owner.two_turn_history().await else {
        return rejected(StatusCode::CONFLICT);
    };
    let [first, last] = &pair.turns;
    if first.command_id != state.config.command
        || last.command_id != second.command
        || first.ordinal != 1
        || last.ordinal != 2
        || pair.turns.iter().any(|turn| {
            !displayable(&turn.text, 512)
                || !displayable(&turn.reply, 1024)
                || !canonical_completed(&turn.completed_at)
        })
    {
        return rejected(StatusCode::CONFLICT);
    }
    private(Json(pair).into_response())
}

fn second_completed<'a>(
    command: &CommandId,
    turn: &'a BoundAcpNativeTurn,
) -> Option<(BoundAcpProjectPhase, Option<&'a BoundAcpNativeTurn>)> {
    use BoundAcpProjectPhase as P;
    if &turn.command_id != command
        || turn.ordinal != 2
        || !canonical_completed(&turn.completed_at)
        || !displayable(&turn.text, 512)
    {
        return None;
    }
    Some(if displayable(&turn.reply, 1024) {
        (P::Completed, Some(turn))
    } else {
        (P::CompletedUnavailable, None)
    })
}

fn canonical_completed(value: &str) -> bool {
    value.len() == 24
        && value
            .parse::<jiff::Timestamp>()
            .is_ok_and(|at| at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value)
}

fn displayable(value: &str, max: usize) -> bool {
    value.len() <= max && !value.trim().is_empty() && value.chars().all(|ch| {
        (!ch.is_control() || matches!(ch, '\n' | '\t'))
            && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

fn authorize_slot_read(
    state: &HttpState,
    request: &Request,
    command: &str,
    suffix: &str,
    second_only: bool,
) -> Result<(), Response> {
    if !authorized(state, request) {
        return Err(rejected(StatusCode::FORBIDDEN));
    }
    if request.method() != Method::GET {
        return Err(private(
            (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response(),
        ));
    }
    let second = state
        .second
        .as_ref()
        .is_some_and(|slot| slot.command.as_str() == command);
    if request.uri().path() != format!("/bound-acp/{command}/{suffix}")
        || !(second || !second_only && command == state.config.command.as_str())
    {
        return Err(rejected(StatusCode::NOT_FOUND));
    }
    Ok(())
}

fn unauthorized_or_missing(state: &HttpState, request: &Request) -> Response {
    if authorized(state, request) {
        rejected(StatusCode::NOT_FOUND)
    } else {
        rejected(StatusCode::FORBIDDEN)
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

#[cfg(test)]
mod original_thread_view_tests {
    use super::*;

    const THREAD: &str = "00000000-0000-4000-8000-000000000001";

    fn bounded() -> Value {
        json!({
            "snapshotSequence": 7,
            "projection": {
                "thread":{"id":THREAD,"title":"Generated title"},
                "visibleTurnItems":[{"position":0},{"position":1}],
                "providerSessions":[{"id":"not-for-export"}],
                "updatedAt":"2026-12-08T03:00:00.000Z",
            },
            "historyCursor":null,
            "hasMoreHistory":false,
            "latestLocalTurnOrdinal":1,
        })
    }

    #[test]
    fn exact_detail_and_export_from_one_full_scoped_projection() {
        let original = bounded();
        assert_eq!(
            OriginalThreadView::Detail.project(original.clone(), THREAD),
            Some(json!({"snapshotSequence":7,"projection":original["projection"]}))
        );
        assert_eq!(
            OriginalThreadView::Transcript.project(original.clone(), THREAD),
            Some(json!({
                "threadId":THREAD,
                "title":"Generated title",
                "items":[{"position":0},{"position":1}],
                "updatedAt":"2026-12-08T03:00:00.000Z",
            }))
        );
        assert_eq!(
            OriginalThreadView::Bounded.project(original.clone(), THREAD),
            Some(original)
        );
        assert_eq!(
            OriginalThreadView::Detail.path(THREAD),
            format!("/api/orchestration/threads/{THREAD}")
        );
        assert_eq!(
            OriginalThreadView::Transcript.path(THREAD),
            format!("/api/orchestration/threads/{THREAD}/transcript")
        );
    }

    #[test]
    fn neither_full_view_accepts_other_threads_or_partial_history() {
        for view in [OriginalThreadView::Detail, OriginalThreadView::Transcript] {
            assert!(view.project(bounded(), "not-the-owner").is_none());
            let mut partial = bounded();
            partial["hasMoreHistory"] = Value::Bool(true);
            assert!(view.project(partial, THREAD).is_none());
            let mut cursor = bounded();
            cursor["historyCursor"] = Value::String("a-page".to_owned());
            assert!(view.project(cursor, THREAD).is_none());
        }
    }
}

#[cfg(test)]
mod original_history_tests {
    use super::*;
    use crate::services::orch_engine::ids::{ThreadId, TurnItemId};

    #[tokio::test]
    async fn exact_two_turn_cursor_slices_without_accepting_a_stale_or_foreign_anchor() {
        let seq = 50;
        let thread = ThreadId::new("proved-local-thread");
        let items: [_; 4] = std::array::from_fn(|position| {
            let id = TurnItemId::new(format!("proved-item-{position}"));
            BoundAcpOriginalHistoryItem {
                position: position as u64,
                visibility: "local",
                source_thread_id: thread.clone(),
                source_item_id: id.clone(),
                item: json!({"id":id, "ordinal": position + 1}),
            }
        });
        let mut cursor = BoundAcpOriginalCursor {
            snapshot_sequence: seq,
            source_thread: thread,
            source_item: items[3].source_item_id.clone(),
            position: 3,
            ordinal: Some(4),
            inclusive: true,
        };
        for count in [4, 3] {
            let response = original_history_slice(seq, &items, &cursor);
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
            let page: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(page["snapshotSequence"], seq);
            assert_eq!(page["items"], json!(&items[..count]));
            assert_eq!(page["nextCursor"], Value::Null);
            assert_eq!(page["hasMoreHistory"], false);
            cursor.inclusive = false;
        }
        for bad in [
            BoundAcpOriginalCursor {
                snapshot_sequence: seq - 1,
                ..cursor.clone()
            },
            BoundAcpOriginalCursor {
                ordinal: Some(3),
                ..cursor.clone()
            },
            BoundAcpOriginalCursor {
                source_item: items[2].source_item_id.clone(),
                ..cursor.clone()
            },
            BoundAcpOriginalCursor {
                source_thread: ThreadId::new("foreign-thread"),
                ..cursor
            },
        ] {
            assert_eq!(
                original_history_slice(seq, &items, &bad).status(),
                StatusCode::BAD_REQUEST
            );
        }
    }
}
