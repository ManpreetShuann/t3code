#[cfg(unix)]
#[path = "rpc/client_create_lane.rs"]
pub(super) mod client_create_lane;
#[cfg(unix)]
#[path = "rpc/client_create_shell_stream.rs"]
mod client_create_shell_stream;
#[path = "dormant_projection.rs"]
pub(super) mod dormant_projection;
#[path = "rpc/dormant_shell.rs"]
pub(super) mod dormant_shell;
#[path = "rpc/native_metadata.rs"]
pub(super) mod native_metadata;
#[path = "rpc/native_shell.rs"]
pub(super) mod native_shell;
#[cfg(unix)]
pub(super) mod original_bound_dispatch;
#[cfg(unix)]
#[path = "rpc/original_bound_startup.rs"]
pub(super) mod original_bound_startup;
#[cfg(unix)]
#[path = "rpc/original_bound_thread_replay.rs"]
mod original_bound_thread_replay;
#[cfg(unix)]
#[path = "rpc/original_client_activity.rs"]
mod original_client_activity;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_cookie_upgrade_query.rs"]
mod original_cookie_upgrade_query;
#[cfg(unix)]
#[path = "rpc/original_device_startup.rs"]
mod original_device_startup;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_generated_favicon.rs"]
mod original_generated_favicon;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_generated_optional_config.rs"]
mod original_generated_optional_config;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_generated_optional_startup.rs"]
mod original_generated_optional_startup;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_generated_vcs_refs.rs"]
mod original_generated_vcs_refs;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_generated_visit.rs"]
mod original_generated_visit;
#[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
#[path = "rpc/original_generated_workspace_read.rs"]
mod original_generated_workspace_read;
#[cfg(unix)]
#[path = "rpc/original_inert_sidebar.rs"]
mod original_inert_sidebar;
mod real_upgrade;
#[path = "rpc/search_lane_fixture.rs"]
mod search_lane_fixture;
#[path = "rpc/search_lane_socket.rs"]
mod search_lane_socket;
#[path = "rpc/search_lane_state.rs"]
mod search_lane_state;
#[path = "rpc/service_lane.rs"]
mod service_lane;
#[cfg(unix)]
mod thread_labels;

pub(super) fn search_lane_routes(authored: bool) -> Router<BrowserAuth> {
    search_lane_socket::routes(authored)
}

use axum::{
    Json, Router,
    extract::{
        Path, Query, State, WebSocketUpgrade,
        rejection::QueryRejection,
        ws::{CloseFrame, Message, WebSocket, close_code, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use t3_native_protocol::{AuthDescriptor, EnvironmentDescriptor};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, descriptor, no_store, thread_fixture};
use crate::{
    acp_catalog::{CatalogAgent, CatalogHost, MAX_AGENTS, search_catalog},
    lifecycle_fixture::launch_fixture_welcome,
    settings_read_fixture::read_only_server_settings_fixture,
};

const TICKET_TTL: Duration = Duration::from_secs(30);
const MAX_PENDING_TICKETS: usize = 32;
const MAX_MESSAGE_BYTES: usize = 4096;
/// File writes and terminal pastes travel in one frame on the services lane.
const MAX_SERVICE_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_LIFECYCLE_SUBSCRIPTIONS: usize = 8;

pub(super) struct Ticket {
    digest: [u8; 32],
    parent: Uuid,
    deadline: Instant,
}

pub(super) fn ticket_routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/auth/websocket-ticket/rpc", post(mint))
        .route("/ws", get(upgrade))
}

/// The discoverable phase uses the same strict original handler for both
/// RPC ticket URLs, and keeps upgrade on the one-use ticket path.
#[cfg(unix)]
pub(super) fn discoverable_phased_ticket_routes() -> Router<BrowserAuth> {
    original_ticket_compat_routes()
        .route("/api/auth/websocket-ticket/rpc", post(original_rpc_ticket))
        .route("/ws", get(upgrade))
}

/// Only the existing exact RPC ticket URL and upgrade are mounted here.
#[cfg(unix)]
pub(super) fn private_first_message_ticket_routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/auth/websocket-ticket/rpc", post(original_rpc_ticket))
        .route("/ws", get(upgrade))
}

/// Original HTTP entry points for the generated signed local browser.
/// Issue only a local RPC ticket. Media and remote credentials do not
/// pass through to the ordinary cookie-backed mint.
#[cfg(unix)]
pub(super) fn original_ticket_compat_routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/auth/websocket-ticket", post(original_rpc_ticket))
        .route(
            "/api/auth/websocket-ticket/{use}",
            post(original_ticket_for),
        )
}

#[cfg(unix)]
async fn original_rpc_ticket(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if uri.query().is_some()
        || ((auth.phased_discovery.is_some() || auth.uses_developer_first_message_fixture())
            && (uri.scheme().is_some() || uri.authority().is_some()))
        || headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key("dpop")
    {
        return denied();
    }
    mint(State(auth), headers).await
}

#[cfg(unix)]
async fn original_ticket_for(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    uri: Uri,
    axum::extract::Path(usage): axum::extract::Path<String>,
) -> Response {
    match usage.as_str() {
        "rpc" => original_rpc_ticket(State(auth), headers, uri).await,
        "media" => {
            if !auth.local_request(&headers) || !metadata_compat_origin(&auth, &headers) {
                return no_store(StatusCode::FORBIDDEN);
            }
            if uri.query().is_some()
                || (auth.phased_discovery.is_some()
                    && (uri.scheme().is_some() || uri.authority().is_some()))
                || headers.contains_key(header::AUTHORIZATION)
                || headers.contains_key("dpop")
            {
                return denied();
            }
            let Ok(state) = auth.shared.state.lock() else {
                return no_store(StatusCode::SERVICE_UNAVAILABLE);
            };
            let Some(session) =
                authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
            else {
                return denied();
            };
            if !auth
                .project_rpc_event_shell
                .as_ref()
                .and_then(|lane| super::resolve_event_lane(lane, &state))
                .is_some_and(|lane| lane.allowed_session(session))
            {
                return no_store(StatusCode::FORBIDDEN);
            }
            no_store(StatusCode::NOT_IMPLEMENTED)
        }
        _ => no_store(StatusCode::NOT_FOUND),
    }
}

pub(super) fn routes(include_fixture_shell: bool) -> Router<BrowserAuth> {
    let router = ticket_routes();
    let router = if include_fixture_shell {
        router.route("/api/orchestration/shell", get(http_shell))
    } else {
        router
    };
    let router = router.route(
        "/api/orchestration/threads/{thread_id}/bounded",
        get(http_bounded),
    );
    // The workspace-service lane serves history from its own store.
    if include_fixture_shell {
        router.route(
            "/api/orchestration/threads/{thread_id}/history",
            get(http_history),
        )
    } else {
        router
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShellQuery {
    omit_older_settled: Option<String>,
}

async fn http_shell(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    query: Result<Query<ShellQuery>, QueryRejection>,
) -> Response {
    if let Some(shell) = &auth.project_rpc_shell_compat {
        return shell.read(&auth, &method, &uri, &headers).await;
    }
    http_fixture_read(
        auth,
        headers,
        "orchestration_snapshot_failed",
        move |store| {
            // Return a full snapshot even with resumeFrom; shell deltas are not served yet.
            let Query(query) = query.map_err(|_| thread_fixture::HistoryError::Storage)?;
            store.shell_snapshot(query.omit_older_settled.as_deref() == Some("1"))
        },
    )
    .await
}

async fn http_bounded(
    State(auth): State<BrowserAuth>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<thread_fixture::BoundedQuery>, QueryRejection>,
) -> Response {
    http_fixture_read(
        auth,
        headers,
        "orchestration_thread_bounded_snapshot_failed",
        move |store| {
            let Query(query) = query.map_err(|_| thread_fixture::HistoryError::InvalidCursor)?;
            store.bounded_snapshot(&thread_id, query)
        },
    )
    .await
}

async fn http_history(
    State(auth): State<BrowserAuth>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    query: Result<Query<thread_fixture::HistoryQuery>, QueryRejection>,
) -> Response {
    http_fixture_read(
        auth,
        headers,
        "orchestration_thread_history_failed",
        move |store| {
            let Query(query) = query.map_err(|_| thread_fixture::HistoryError::InvalidCursor)?;
            store.history(&thread_id, query)
        },
    )
    .await
}

async fn http_fixture_read(
    auth: BrowserAuth,
    headers: HeaderMap,
    reason: &'static str,
    read: impl FnOnce(&thread_fixture::FixtureStore) -> Result<Value, thread_fixture::HistoryError>
    + Send
    + 'static,
) -> Response {
    if !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    {
        let Ok(state) = auth.shared.state.lock() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        if authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
            .is_none()
        {
            return denied();
        }
    }
    if super::unique_header(
        &headers,
        axum::http::HeaderName::from_static("x-t3-orchestration-protocol"),
    ) != Some(Some("2"))
    {
        return incompatible();
    }
    let result = match auth.test_thread {
        Some(store) => tokio::task::spawn_blocking(move || read(&store))
            .await
            .unwrap_or(Err(thread_fixture::HistoryError::Storage)),
        None => Err(thread_fixture::HistoryError::MissingThread),
    };
    let (status, tag, code, reason) = match result {
        Ok(value) => return no_store(Json(value)),
        Err(thread_fixture::HistoryError::InvalidCursor) => (
            StatusCode::BAD_REQUEST,
            "EnvironmentRequestInvalidError",
            "invalid_request",
            "invalid_history_cursor",
        ),
        Err(thread_fixture::HistoryError::MissingThread) => (
            StatusCode::NOT_FOUND,
            "EnvironmentResourceNotFoundError",
            "not_found",
            "thread_not_found",
        ),
        Err(thread_fixture::HistoryError::Storage) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "EnvironmentInternalError",
            "internal_error",
            reason,
        ),
    };
    no_store((
        status,
        Json(json!({
            "_tag": tag, "code": code, "reason": reason, "traceId": Uuid::new_v4().to_string(),
        })),
    ))
}

fn incompatible() -> Response {
    no_store((
        StatusCode::UPGRADE_REQUIRED,
        Json(json!({
            "code": "orchestration_protocol_incompatible",
            "message": "Update this client to one that supports orchestration protocol 2.",
            "orchestrationProtocolVersion": 2,
        })),
    ))
}

fn metadata_compat_origin(auth: &BrowserAuth, headers: &HeaderMap) -> bool {
    (auth.project_rpc_metadata_lane.is_none() && auth.project_rpc_event_shell.is_none())
        || super::unique_header(headers, header::ORIGIN) == Some(Some(auth.shared.origin.as_str()))
}

async fn mint(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if !auth.local_request(&headers) || !metadata_compat_origin(&auth, &headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    if auth.real.is_some() {
        return super::real_http::mint_ticket(&auth, &headers, Some("rpc"));
    }
    #[cfg(unix)]
    if auth
        .project_rpc_event_shell
        .as_deref()
        .is_some_and(|lane| matches!(lane, super::EventShellLane::Phased(_)))
        && (headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop"))
    {
        return denied();
    }
    let Ok(mut state) = auth.shared.state.lock() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now = Instant::now();
    let Some(session) = authenticated_session(&state, &headers, &auth.shared.cookie_name, now)
    else {
        return denied();
    };
    if auth.project_rpc_event_shell.as_ref().is_some_and(|lane| {
        super::resolve_event_lane(lane, &state)
            .is_none_or(|active| !active.allowed_session(session))
    }) || (auth.project_rpc_metadata_lane.is_some() && !session.project_metadata_write)
        || ((auth.test_dormant_projection.is_some() || auth.project_rpc_dormant_create.is_some())
            && !session.response().scopes.contains(&"orchestration:read"))
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    let parent = session.id;
    let ttl = TICKET_TTL.min(session.deadline - now);
    state
        .tickets
        .retain(|ticket| ticket.deadline > now && ticket.parent == parent);
    if state.tickets.len() == MAX_PENDING_TICKETS {
        return no_store(StatusCode::TOO_MANY_REQUESTS);
    }
    let Some(expires_at) = time::Duration::try_from(ttl)
        .ok()
        .and_then(|ttl| OffsetDateTime::now_utc().checked_add(ttl))
        .and_then(|date| date.format(&Rfc3339).ok())
    else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    state.tickets.push(Ticket {
        parent,
        deadline: now + ttl,
        digest: Sha256::digest(&token).into(),
    });
    no_store(Json(json!({"ticket": token, "expiresAt": expires_at})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeQuery {
    orchestration_protocol: Option<String>,
    ws_ticket: Option<String>,
}

// Unlike a short-lived ticket, a browser cookie is ambient authority. Its
// fixture-only upgrade always requires a single explicit same-origin header.
fn web_fixture_cookie_session<'a>(
    auth: &BrowserAuth,
    state: &'a super::AuthState,
    headers: &HeaderMap,
    now: Instant,
) -> Option<&'a super::Session> {
    if !auth.test_web_startup
        || !auth
            .test_thread
            .as_ref()
            .is_some_and(|store| !store.writable)
        || !auth.local_request(headers)
        || super::unique_header(headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
        || headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key("dpop")
    {
        return None;
    }

    authenticated_session(state, headers, &auth.shared.cookie_name, now)
        .filter(|session| !session.fixture_operate && !session.fixture_acp_write)
}

/// Called after a successful WebSocket upgrade authentication. Only the
/// exact-origin ticketless cookie path grants these inert fixture views.
fn read_only_web_environment(
    auth: &BrowserAuth,
    uses_ticket: bool,
    can_read: bool,
) -> Option<EnvironmentDescriptor> {
    if uses_ticket || !can_read || !auth.test_web_startup {
        return None;
    }
    auth.config
        .as_ref()
        .map(|source| &source.environment)
        .filter(|environment| environment.orchestration_protocol_version == Some(2))
        .cloned()
}

async fn upgrade(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    uri: Uri,
    query: Result<Query<UpgradeQuery>, axum::extract::rejection::QueryRejection>,
    socket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !auth.local_request(&headers) || !metadata_compat_origin(&auth, &headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    #[cfg(unix)]
    if auth.uses_developer_first_message_fixture()
        && (uri.scheme().is_some() || uri.authority().is_some())
    {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let Ok(Query(query)) = query else {
        return no_store(StatusCode::BAD_REQUEST);
    };
    if query.orchestration_protocol.as_deref() != Some("2") {
        return incompatible();
    }
    if let Some(real) = auth.real.clone() {
        return real_upgrade::upgrade(auth, real, headers, query.ws_ticket, socket).await;
    }
    // This branch never supplies a synthetic ticket or enables other
    // ticket-only lanes. No request containing a ticket can use it.
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    let stock_cookie_upgrade = auth.private_stock_cookie_upgrade
        && auth.phased_discovery.is_some()
        && matches!(
            auth.project_rpc_event_shell.as_deref(),
            Some(super::EventShellLane::Phased(_))
        )
        && query.ws_ticket.is_none()
        && original_cookie_upgrade_query::is_stock_cookie_upgrade_query(&uri)
        && super::unique_header(&headers, header::ORIGIN)
            == Some(Some(auth.shared.origin.as_str()))
        && !headers.contains_key(header::AUTHORIZATION)
        && !headers.contains_key("dpop");
    #[cfg(not(all(target_os = "linux", feature = "private-first-message-fixture")))]
    let stock_cookie_upgrade = false;
    if let Some(lane) = auth.project_rpc_event_shell.as_deref() {
        let query_allowed = match lane {
            #[cfg(unix)]
            super::EventShellLane::Phased(_) if auth.phased_discovery.is_some() => {
                original_bound_startup::allowed_configured_upgrade_query(&uri)
            }
            #[cfg(unix)]
            super::EventShellLane::BoundDispatch { lane, .. } if lane.has_startup_config() => {
                original_bound_startup::allowed_configured_upgrade_query(&uri)
            }
            _ => dormant_shell::allowed_upgrade_query(&uri),
        };
        if !query_allowed && !stock_cookie_upgrade {
            return no_store(StatusCode::BAD_REQUEST);
        }
    }
    let Ok(socket) = socket else {
        return denied();
    };
    let ticket_digest: Option<[u8; 32]> = match query.ws_ticket {
        Some(ticket) if ticket.len() == 64 => Some(Sha256::digest(ticket).into()),
        // A present but malformed ticket must never fall back to the cookie path.
        Some(_) => return denied(),
        None => None,
    };
    // No provider probing occurs here. The opt-in catalog is only a static
    // preview row for the disposable thread workspace, not an installation claim.
    let fixture_catalog = auth.test_thread.is_some()
        && std::env::var_os("T3_NATIVE_TEST_PROVIDER_CATALOG").is_some_and(|value| value == "1");
    // Only enable the baseline in disposable workspaces. Never load the path
    // printed in the original descriptor or register any shortcut actions.
    let fixture_keybindings = auth.test_thread.is_some()
        && std::env::var_os("T3_NATIVE_TEST_KEYBINDINGS").is_some_and(|value| value == "1");
    let (
        expiry,
        session_parent,
        configuration,
        web_startup_environment,
        fixture_operate,
        can_read,
        metadata_compat,
        dormant_projection,
        services,
        event_shell,
    ) = {
        let Ok(mut state) = auth.shared.state.lock() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        let now = Instant::now();
        let eligible = if ticket_digest.is_some() {
            state
                .session
                .as_ref()
                .filter(|session| session.deadline > now)
        } else if stock_cookie_upgrade {
            authenticated_session(&state, &headers, &auth.shared.cookie_name, now)
        } else {
            web_fixture_cookie_session(&auth, &state, &headers, now)
        };
        let Some(session) = eligible else {
            return denied();
        };
        let event_shell = match &auth.project_rpc_event_shell {
            Some(outer) => {
                let Some(active) = super::resolve_event_lane(outer, &state) else {
                    return denied();
                };
                if (ticket_digest.is_none() && !stock_cookie_upgrade)
                    || !active.allowed_session(session)
                {
                    return denied();
                }
                #[cfg(unix)]
                if stock_cookie_upgrade
                    && !matches!(
                        active.as_ref(),
                        super::EventShellLane::ClientCreate(_)
                            | super::EventShellLane::BoundDispatch { .. }
                    )
                {
                    return denied();
                }
                #[cfg(unix)]
                if (matches!(outer.as_ref(), super::EventShellLane::Phased(_))
                    || auth.uses_developer_first_message_fixture())
                    && (headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop"))
                {
                    return denied();
                }
                Some(active)
            }
            None => None,
        };
        let metadata_compat = if let Some(lane) = auth.project_rpc_metadata_lane.as_ref() {
            let scoped_create = auth.project_rpc_dormant_create.is_some();
            if ticket_digest.is_none()
                || !session.project_metadata_write
                || (scoped_create && !session.response().scopes.contains(&"orchestration:read"))
            {
                return denied();
            }
            Some(native_metadata::ConnectionLane::new(
                lane.clone(),
                session.deadline,
                !scoped_create && auth.project_rpc_title_compat,
                !scoped_create && auth.project_rpc_archive_compat && !auth.synthetic_project_chat,
                !scoped_create && auth.project_rpc_pin_compat && !auth.synthetic_project_chat,
            ))
        } else {
            None
        };
        let parent = session.id;
        let expiry = session.deadline;
        let fixture_operate = ticket_digest.is_some() && session.fixture_operate;
        let can_read = session.response().scopes.contains(&"orchestration:read");
        // Real services answer only over a ticketed socket from the owner session.
        let services = match (&auth.workspace_services, ticket_digest.is_some()) {
            (Some(lane), true) => Some(Arc::new(lane.context(session.response().permissions))),
            (Some(_), false) => return denied(),
            (None, _) => None,
        };
        let dormant_projection = if let Some(lane) = auth.test_dormant_projection.as_ref() {
            if ticket_digest.is_none() || !can_read {
                return denied();
            }
            Some(lane.clone())
        } else {
            None
        };
        if let Some(digest) = ticket_digest {
            let Some(index) = state.tickets.iter().position(|ticket| {
                ticket.parent == parent
                    && ticket.deadline > now
                    && bool::from(ticket.digest.ct_eq(&digest))
            }) else {
                return denied();
            };
            state.tickets.swap_remove(index);
        }
        let configuration = auth.config.as_ref().map(|source| {
            source.snapshot(
                descriptor(&state, &auth.shared.cookie_name, now),
                fixture_catalog,
                fixture_keybindings,
            )
        });
        let web_startup_environment =
            read_only_web_environment(&auth, ticket_digest.is_some(), can_read);
        (
            expiry,
            parent,
            configuration,
            web_startup_environment,
            fixture_operate,
            can_read,
            metadata_compat,
            dormant_projection,
            services,
            event_shell,
        )
    };
    let native_keybindings_scratch = services
        .as_ref()
        .and(auth.native_keybindings_scratch.clone());
    #[cfg(unix)]
    let event_outer = auth.project_rpc_event_shell;
    let test_thread = auth.test_thread;
    #[cfg(unix)]
    let shared = auth.shared;
    #[cfg(not(unix))]
    let _ = session_parent;
    let message_limit = if services.is_some() {
        MAX_SERVICE_MESSAGE_BYTES
    } else {
        MAX_MESSAGE_BYTES
    };
    no_store(
        socket
            .max_frame_size(message_limit)
            .max_message_size(message_limit)
            .on_upgrade(move |mut socket| async move {
                let close = if let Some(lane) = event_shell {
                    #[cfg(unix)]
                    let config_auth = || {
                        let state = shared.state.lock().ok()?;
                        let session = state.session.as_ref()?;
                        let now = Instant::now();
                        (event_outer.as_ref().is_some_and(|outer| {
                            super::event_phase_is_current(&state, outer, &lane)
                        }) && session.id == session_parent
                            && session.deadline == expiry
                            && session.deadline > now
                            && lane.allowed_session(session))
                        .then(|| descriptor(&state, &shared.cookie_name, now))
                    };
                    match lane.as_ref() {
                        super::EventShellLane::Dormant(lane) => {
                            tokio::time::timeout_at(
                                expiry.into(),
                                lane.serve(&mut socket, expiry, fixture_operate),
                            )
                            .await
                        }
                        #[cfg(unix)]
                        super::EventShellLane::ClientCreate(create) => {
                            let live_shared = shared.clone();
                            let live_outer = event_outer.clone();
                            let live_phase = lane.clone();
                            let is_live = move || {
                                live_shared.state.lock().is_ok_and(|state| {
                                    live_outer.as_ref().is_some_and(|outer| {
                                        super::event_phase_is_current(&state, outer, &live_phase)
                                    }) && state.session.as_ref().is_some_and(|session| {
                                        session.id == session_parent
                                            && session.deadline == expiry
                                            && session.deadline > Instant::now()
                                            && live_phase.allowed_session(session)
                                    })
                                })
                            };
                            tokio::time::timeout_at(
                                expiry.into(),
                                create.serve(&mut socket, expiry, is_live, config_auth),
                            )
                            .await
                        }
                        #[cfg(all(unix, any(test, feature = "private-first-message-fixture")))]
                        super::EventShellLane::FirstMessageFixture(first) => {
                            let active = || {
                                shared.state.lock().is_ok_and(|state| {
                                    event_outer.as_ref().is_some_and(|outer| {
                                        super::event_phase_is_current(&state, outer, &lane)
                                    }) && state.session.as_ref().is_some_and(|session| {
                                        session.id == session_parent
                                            && session.deadline == expiry
                                            && session.deadline > Instant::now()
                                            && lane.allowed_session(session)
                                    })
                                })
                            };
                            tokio::time::timeout_at(
                                expiry.into(),
                                client_create_lane::first_message_fixture_socket::serve(
                                    first,
                                    &mut socket,
                                    active,
                                ),
                            )
                            .await
                        }
                        // A routing marker is never a selected handler.
                        #[cfg(unix)]
                        super::EventShellLane::Phased(_) => Ok(Some("Session expired")),
                        #[cfg(unix)]
                        super::EventShellLane::BoundDispatch { lane: dispatch, .. } => {
                            let is_live = || {
                                shared.state.lock().is_ok_and(|state| {
                                    event_outer.as_ref().is_some_and(|outer| {
                                        super::event_phase_is_current(&state, outer, &lane)
                                    }) && state.session.as_ref().is_some_and(|session| {
                                        session.id == session_parent
                                            && session.deadline == expiry
                                            && session.deadline > Instant::now()
                                            && lane.allowed_session(session)
                                    })
                                })
                            };
                            tokio::time::timeout_at(
                                expiry.into(),
                                dispatch.serve(&mut socket, expiry, is_live, config_auth),
                            )
                            .await
                        }
                    }
                } else {
                    tokio::time::timeout_at(
                        expiry.into(),
                        serve(
                            &mut socket,
                            Connection {
                                configuration,
                                web_startup_environment,
                                test_thread,
                                fixture_operate,
                                can_read,
                                fixture_catalog,
                                metadata_compat,
                                dormant_projection,
                                services,
                                native_keybindings_scratch,
                                ..Default::default()
                            },
                        ),
                    )
                    .await
                }
                .unwrap_or(Some("Session expired"));
                if let Some(reason) = close {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(1),
                        socket.send(Message::Close(Some(CloseFrame {
                            code: close_code::POLICY,
                            reason: reason.into(),
                        }))),
                    )
                    .await;
                }
            }),
    )
}

pub(super) struct ConfigSource {
    pub environment: EnvironmentDescriptor,
    pub cwd: PathBuf,
    pub state_dir: PathBuf,
}

impl ConfigSource {
    fn snapshot(
        &self,
        auth: AuthDescriptor,
        fixture_catalog: bool,
        fixture_keybindings: bool,
    ) -> Value {
        let resolved;
        let bindings = if fixture_keybindings {
            default_keybinding_state()
        } else {
            resolved = Self::resolved_keybindings(&self.state_dir);
            &resolved
        };
        json!({
            "environment": self.environment,
            "auth": auth,
            "cwd": self.cwd.to_string_lossy(),
            "keybindingsConfigPath": self.state_dir.join("keybindings.json").to_string_lossy(),
            "keybindings": bindings.keybindings,
            "issues": bindings.issues,
            "providers": if fixture_catalog {
                public_provider_catalog(true)
            } else {
                crate::services::provider_snapshots::snapshots(&self.state_dir)
            },
            "availableEditors": [],
            "observability": {
                "logsDirectoryPath": self.state_dir.join("logs").to_string_lossy(),
                "localTracingEnabled": false,
                "otlpTracesEnabled": false,
                "otlpMetricsEnabled": false,
                "otlpLogsEnabled": false,
            },
            "settings": {},
        })
    }
}

impl ConfigSource {
    /// `Keybindings.loadConfigState`: the defaults, with the rules in the
    /// keybindings file placed over them; a missing file leaves the defaults.
    fn resolved_keybindings(state_dir: &std::path::Path) -> crate::keybinding_config::KeybindingsState {
        let text = match std::fs::read_to_string(state_dir.join("keybindings.json")) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(String::new()),
        };
        crate::keybinding_config::resolve_keybindings(text.as_deref())
    }
}

fn default_keybinding_state() -> &'static crate::keybinding_config::KeybindingsState {
    static DEFAULTS: std::sync::OnceLock<crate::keybinding_config::KeybindingsState> =
        std::sync::OnceLock::new();
    DEFAULTS.get_or_init(|| crate::keybinding_config::resolve_keybindings(None))
}

fn public_provider_catalog(fixture_enabled: bool) -> Vec<Value> {
    if !fixture_enabled {
        return Vec::new();
    }
    // Emit from an explicit allowlist, not a provider config/session record.
    // Avoid implicit model selectors, auth metadata, or host runtime paths.
    let checked_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into());
    [
        ("rust-fixture-codex", "codex", "Codex (test fixture)"),
        (
            "rust-fixture-acp",
            "acpRegistry",
            "ACP Registry (test fixture)",
        ),
    ]
    .into_iter()
    .map(|(instance_id, driver, display_name)| {
        json!({
            "instanceId": instance_id,
            "driver": driver,
            "displayName": display_name,
            "enabled": false,
            "installed": false,
            "version": null,
            "status": "disabled",
            "auth": {"status":"unknown"},
            "checkedAt": checked_at,
            "message": "Synthetic catalog entry; no provider runtime is configured.",
            "availability": "unavailable",
            "models": [],
            "slashCommands": [],
            "skills": [],
        })
    })
    .collect()
}

fn fixture_registry_agents() -> &'static [CatalogAgent] {
    static AGENTS: OnceLock<[CatalogAgent; 2]> = OnceLock::new();
    AGENTS.get_or_init(|| {
        [
            CatalogAgent {
                id: "rust-fixture-atlas".into(),
                name: "Atlas (test fixture)".into(),
                version: "1.0.0".into(),
                description: "Synthetic ACP search entry for documentation.".into(),
                authors: vec!["T3 Rust fixture".into()],
                license: None,
                website: None,
                repository: None,
                icon: None,
                binaries: Default::default(),
                npx: true,
                uvx: false,
            },
            CatalogAgent {
                id: "rust-fixture-beacon".into(),
                name: "Beacon (test fixture)".into(),
                version: "1.0.0".into(),
                description: "Synthetic ACP search entry for code.".into(),
                authors: vec!["T3 Rust fixture".into()],
                license: None,
                website: None,
                repository: None,
                icon: None,
                binaries: Default::default(),
                npx: false,
                uvx: true,
            },
        ]
    })
}

#[derive(Default)]
struct Connection {
    configuration: Option<Value>,
    config_subscription: Option<Value>,
    web_startup_environment: Option<EnvironmentDescriptor>,
    lifecycle_subscriptions: Vec<Value>,
    thread_subscription: Option<Subscription>,
    shell_subscription: Option<Subscription>,
    test_thread: Option<Arc<thread_fixture::FixtureStore>>,
    fixture_operate: bool,
    can_read: bool,
    fixture_catalog: bool,
    metadata_compat: Option<native_metadata::ConnectionLane>,
    dormant_projection: Option<Arc<dormant_projection::DormantLane>>,
    services: Option<Arc<crate::services::ServiceContext>>,
    access: Option<Arc<dyn crate::services::server_misc::access::AccessFeed>>,
    native_keybindings_scratch: Option<Arc<crate::services::settings::ScratchStore>>,
}

struct Subscription {
    id: Value,
    cursor: u64,
    awaiting_ack: bool,
    finish_after_ack: bool,
}

async fn serve(socket: &mut WebSocket, mut connection: Connection) -> Option<&'static str> {
    // Register before any snapshot read so commits during initialization cannot be missed.
    let mut updates = connection
        .test_thread
        .as_ref()
        .map(|store| store.watch_updates());
    let mut shell_updates = connection
        .test_thread
        .as_ref()
        .map(|store| store.watch_updates());
    let mut service_calls = service_lane::Calls::new(
        connection.services.clone(),
        connection.native_keybindings_scratch.clone(),
    )
    .with_access(connection.access.clone());
    if connection.access.is_some() {
        service_calls.configuration = connection.configuration.take().map(Arc::new);
    }
    loop {
        let poll_live = connection
            .thread_subscription
            .as_ref()
            .is_some_and(|sub| !sub.awaiting_ack);
        let poll_shell = connection
            .shell_subscription
            .as_ref()
            .is_some_and(|sub| !sub.awaiting_ack && !sub.finish_after_ack);
        let frame = tokio::select! {
            frame = socket.recv() => frame,
            Some(reply) = service_calls.next_reply() => {
                socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                continue;
            }
            changed = async {
                shell_updates.as_mut().expect("fixture shell has a watcher").changed().await
            }, if poll_shell => {
                if changed.is_err() { return None; }
                let (state, reply) = tokio::task::spawn_blocking(move || {
                    let reply = connection.catch_up_shell();
                    (connection, reply)
                }).await.ok()?;
                connection = state;
                if let Some(reply) = reply {
                    socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                }
                continue;
            }
            changed = async {
                // The branch is disabled without an active subscription; a
                // subscription can only exist on a fixture-enabled connection.
                updates.as_mut().expect("fixture subscription has a watcher").changed().await
            }, if poll_live => {
                if changed.is_err() { return None; }
                let (state, reply) = tokio::task::spawn_blocking(move || {
                    let reply = connection.catch_up_thread();
                    (connection, reply)
                }).await.ok()?;
                connection = state;
                if let Some(reply) = reply {
                    socket.send(Message::Text(reply.to_string().into())).await.ok()?;
                }
                continue;
            }
        };
        let Some(Ok(frame)) = frame else {
            return None;
        };
        let message = match frame {
            Message::Text(text) => {
                match service_calls.handle(text.as_str()) {
                    service_lane::Handled::Reply(reply) => {
                        socket
                            .send(Message::Text(reply.to_string().into()))
                            .await
                            .ok()?;
                        continue;
                    }
                    service_lane::Handled::Pending => continue,
                    service_lane::Handled::NotMine => {}
                }
                let metadata_reply = if let Some(lane) = &connection.metadata_compat {
                    lane.handle(text.as_str(), connection.can_read).await
                } else {
                    None
                };
                let reply = if let Some(reply) = metadata_reply {
                    reply.map(Some)
                } else if connection.test_thread.is_some() {
                    // A fixture request can touch SQLite and must not block the async reactor.
                    let (state, reply) = tokio::task::spawn_blocking(move || {
                        let reply = connection.handle_message(text.as_str());
                        (connection, reply)
                    })
                    .await
                    .ok()?;
                    connection = state;
                    reply
                } else {
                    connection.handle_message(text.as_str())
                };
                match reply {
                    Ok(Some(reply)) => Message::Text(reply.to_string().into()),
                    Ok(None) => continue,
                    Err(()) => return Some("Unsupported or malformed RPC frame"),
                }
            }
            Message::Binary(_) => return Some("Expected a JSON RPC text frame"),
            Message::Close(_) => return None,
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        socket.send(message).await.ok()?;
    }
}

impl Connection {
    fn catch_up_shell(&mut self) -> Option<Value> {
        let sub = self.shell_subscription.as_mut()?;
        match self.test_thread.as_ref()?.live_shell(sub.cursor) {
            Ok((sequence, values)) => {
                sub.cursor = sequence;
                sub.awaiting_ack = !values.is_empty();
                (!values.is_empty()).then(|| chunk(&sub.id, values))
            }
            Err(error) => {
                let sub = self.shell_subscription.take()?;
                Some(failure(&sub.id, error))
            }
        }
    }

    fn catch_up_thread(&mut self) -> Option<Value> {
        let sub = self.thread_subscription.as_mut()?;
        match self.test_thread.as_ref()?.live_items(sub.cursor) {
            Ok((sequence, items)) => {
                sub.cursor = sequence;
                sub.awaiting_ack = !items.is_empty();
                (!items.is_empty()).then(|| chunk(&sub.id, items))
            }
            Err(error) => {
                let sub = self.thread_subscription.take()?;
                Some(failure(&sub.id, error))
            }
        }
    }

    fn handle_message(&mut self, message: &str) -> Result<Option<Value>, ()> {
        let request: Value = serde_json::from_str(message).map_err(|_| ())?;
        match request.get("_tag").and_then(Value::as_str) {
            Some("Ping") => Ok(Some(json!({"_tag": "Pong"}))),
            Some("Request") => self.handle_request(&request),
            Some("Ack" | "Interrupt") => {
                let id = rpc_id(&request, "requestId")?;
                // A control frame may already be in flight when a request ends.
                if request["_tag"] == "Ack" {
                    if let Some(sub) = self
                        .thread_subscription
                        .as_mut()
                        .filter(|sub| &sub.id == id)
                    {
                        sub.awaiting_ack = false;
                    }
                    if let Some(sub) = self.shell_subscription.as_mut().filter(|sub| &sub.id == id)
                    {
                        if sub.finish_after_ack {
                            self.shell_subscription = None;
                            return Ok(Some(success(id, Value::Null)));
                        }
                        sub.awaiting_ack = false;
                    }
                    return Ok(None);
                }
                if self.config_subscription.as_ref() == Some(id) {
                    self.config_subscription = None;
                } else if let Some(index) = self
                    .lifecycle_subscriptions
                    .iter()
                    .position(|active| active == id)
                {
                    self.lifecycle_subscriptions.swap_remove(index);
                } else if self
                    .thread_subscription
                    .as_ref()
                    .is_some_and(|sub| &sub.id == id)
                {
                    self.thread_subscription = None;
                } else if self
                    .shell_subscription
                    .as_ref()
                    .is_some_and(|sub| &sub.id == id)
                {
                    self.shell_subscription = None;
                } else {
                    return Ok(None);
                }
                Ok(Some(json!({
                    "_tag": "Exit", "requestId": id,
                    "exit": {"_tag": "Failure", "cause": [{"_tag": "Interrupt", "fiberId": null}]},
                })))
            }
            _ => Err(()),
        }
    }

    fn handle_request(&mut self, request: &Value) -> Result<Option<Value>, ()> {
        let id = rpc_id(request, "id")?;
        if self.config_subscription.as_ref() == Some(id)
            || self.lifecycle_subscriptions.contains(id)
            || self
                .thread_subscription
                .as_ref()
                .is_some_and(|sub| &sub.id == id)
            || self
                .shell_subscription
                .as_ref()
                .is_some_and(|sub| &sub.id == id)
        {
            return Err(());
        }
        let payload = request
            .get("payload")
            .and_then(Value::as_object)
            .ok_or(())?;
        let tag = request.get("tag").and_then(Value::as_str);
        if let Some(lane) = &self.dormant_projection {
            if tag != Some("orchestration.getThreadProjection") || !self.can_read {
                return Err(());
            }
            let input = serde_json::from_value::<dormant_projection::GetProjection>(
                request["payload"].clone(),
            )
            .map_err(|_| ())?;
            return Ok(Some(match lane.read(input) {
                Ok(projection) => success(id, projection),
                Err(error) => failure(id, error),
            }));
        }
        match tag {
            Some("server.probe") if payload.is_empty() => {
                let time = OffsetDateTime::now_utc().format(&Rfc3339).map_err(|_| ())?;
                Ok(Some(success(id, json!({"serverTime": time}))))
            }
            Some("server.searchAcpRegistry") => {
                let query = payload.get("query").and_then(Value::as_str).ok_or(())?;
                let limit = payload
                    .get("limit")
                    .map(|value| {
                        let number = value.as_f64().ok_or(())?;
                        if number.fract() == 0.0 && (1.0..=MAX_AGENTS as f64).contains(&number) {
                            Ok(number as usize)
                        } else {
                            Err(())
                        }
                    })
                    .transpose()?;
                let response = if !self.can_read {
                    failure(
                        id,
                        json!({
                            "_tag": "EnvironmentAuthorizationError",
                            "requiredScope": "orchestration:read",
                            "requiredPermission": "orchestration:read",
                            "message": "The authenticated token is missing required scope: orchestration:read.",
                        }),
                    )
                } else if !self.fixture_catalog {
                    failure(
                        id,
                        json!({
                            "_tag": "AcpRegistryOperationError",
                            "reason": "registry_unavailable",
                            "message": "Registry search is available only in the opt-in disposable fixture.",
                        }),
                    )
                } else {
                    // Synthetic host flags describe the offline index, not the executing host.
                    let host = CatalogHost {
                        target: None,
                        npm: true,
                        uv: true,
                    };
                    let result = search_catalog(fixture_registry_agents(), query, limit, host)
                        .map_err(|_| ())?;
                    success(id, serde_json::to_value(result).map_err(|_| ())?)
                };
                Ok(Some(response))
            }
            Some("server.getConfig") if payload.is_empty() => {
                Ok(Some(success(id, self.configuration.clone().ok_or(())?)))
            }
            Some("orchestration.getThreadTitles")
                if self.can_read
                    && !self.fixture_operate
                    && self.test_thread.is_some()
                    && payload.len() == 1
                    && payload
                        .get("threadIds")
                        .and_then(Value::as_array)
                        .is_some_and(Vec::is_empty) =>
            {
                // The native shell probes with an empty list. Never perform
                // title lookup or open a workspace on this fixture lane.
                Ok(Some(success(id, json!({}))))
            }
            Some("server.getSettings")
                if payload.is_empty()
                    && (self.web_startup_environment.is_some()
                        || (self.can_read
                            && !self.fixture_operate
                            && self.test_thread.is_some())) =>
            {
                // No user settings or private state are read or changed.
                let fixture =
                    serde_json::to_value(read_only_server_settings_fixture()).map_err(|_| ())?;
                Ok(Some(success(id, fixture)))
            }
            Some("subscribeServerConfig")
                if self.config_subscription.is_none()
                    && payload.values().all(Value::is_boolean) =>
            {
                let mut config = self.configuration.clone().ok_or(())?;
                if payload.get("omitKeybindings").and_then(Value::as_bool) == Some(true)
                    && let Some(keybindings) = config.get_mut("keybindings")
                {
                    *keybindings = json!([]);
                }
                self.config_subscription = Some(id.clone());
                Ok(Some(json!({
                    "_tag": "Chunk", "requestId": id,
                    "values": [{"version": 1, "type": "snapshot", "config": config}],
                })))
            }
            Some("subscribeServerLifecycle")
                if payload.is_empty()
                    && self.lifecycle_subscriptions.len() < MAX_LIFECYCLE_SUBSCRIPTIONS =>
            {
                let environment = self.web_startup_environment.as_ref().ok_or(())?;
                let welcome =
                    serde_json::to_value(launch_fixture_welcome(environment)).map_err(|_| ())?;
                // The original stream remains open after the snapshot. The
                // fixture has no live lifecycle source, so Ack is a no-op.
                self.lifecycle_subscriptions.push(id.clone());
                Ok(Some(chunk(id, vec![welcome])))
            }
            Some("orchestration.dispatchCommand") if self.fixture_operate => {
                let input = serde_json::from_value::<thread_fixture::TestCommand>(
                    request["payload"].clone(),
                )
                .map_err(|_| ())?;
                let reply = match input.submit(self.test_thread.as_deref().ok_or(())?) {
                    Ok(sequence) => success(id, json!({"sequence": sequence})),
                    Err(error) => failure(id, error),
                };
                Ok(Some(reply))
            }
            Some("orchestration.getThreadProjection") if self.test_thread.is_some() => {
                let input = serde_json::from_value::<thread_fixture::GetProjection>(
                    request["payload"].clone(),
                )
                .map_err(|_| ())?;
                Ok(Some(
                    match input.read(self.test_thread.as_deref().ok_or(())?) {
                        Ok(projection) => success(id, projection),
                        Err(error) => failure(id, error),
                    },
                ))
            }
            Some("orchestration.subscribeShell")
                if self.test_thread.is_some() && self.shell_subscription.is_none() =>
            {
                let input = serde_json::from_value::<thread_fixture::ShellSubscribe>(
                    request["payload"].clone(),
                )
                .map_err(|_| ())?;
                if !input.valid() {
                    return Err(());
                }
                match input.initial_items(self.test_thread.as_deref().ok_or(())?) {
                    Ok((cursor, items, finish_after_ack)) => {
                        let awaiting_ack = !items.is_empty();
                        self.shell_subscription = Some(Subscription {
                            id: id.clone(),
                            cursor,
                            awaiting_ack,
                            finish_after_ack,
                        });
                        Ok(awaiting_ack.then(|| chunk(id, items)))
                    }
                    Err(error) => Ok(Some(failure(id, error))),
                }
            }
            Some("orchestration.subscribeThread")
                if self.test_thread.is_some() && self.thread_subscription.is_none() =>
            {
                let input =
                    serde_json::from_value::<thread_fixture::Subscribe>(request["payload"].clone())
                        .map_err(|_| ())?;
                match input.initial_items(self.test_thread.as_deref().ok_or(())?) {
                    Ok((cursor, items)) => {
                        let awaiting_ack = !items.is_empty();
                        self.thread_subscription = Some(Subscription {
                            id: id.clone(),
                            cursor,
                            awaiting_ack,
                            finish_after_ack: false,
                        });
                        Ok(awaiting_ack.then(|| chunk(id, items)))
                    }
                    Err(error) => Ok(Some(failure(id, error))),
                }
            }
            _ => Err(()),
        }
    }
}

fn rpc_id<'a>(frame: &'a Value, key: &str) -> Result<&'a Value, ()> {
    frame
        .get(key)
        .filter(|id| id.is_string() || id.is_i64() || id.is_u64())
        .ok_or(())
}

fn chunk(id: &Value, items: Vec<Value>) -> Value {
    json!({"_tag":"Chunk", "requestId":id, "values":items})
}

fn failure(id: &Value, error: Value) -> Value {
    json!({
        "_tag": "Exit", "requestId": id,
        "exit": {"_tag": "Failure", "cause": [{"_tag": "Fail", "error": error}]},
    })
}

fn success(id: &Value, value: Value) -> Value {
    json!({
        "_tag": "Exit", "requestId": id,
        "exit": {"_tag": "Success", "value": value},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_fixture_cookie_requires_exact_origin_host_and_read_only_session() {
        use axum::http::HeaderValue;

        let workspace = tempfile::tempdir().unwrap();
        let mut auth =
            BrowserAuth::new("127.0.0.1:12345".parse().unwrap(), Uuid::new_v4(), None).unwrap();
        auth.test_thread = Some(Arc::new(
            thread_fixture::FixtureStore::open(workspace.path(), false).unwrap(),
        ));
        let now = Instant::now();
        let token = "z".repeat(64);
        let mut state = super::super::AuthState {
            session: Some(super::super::Session {
                id: Uuid::new_v4(),
                digest: Sha256::digest(&token).into(),
                deadline: now + Duration::from_secs(10),
                expires_at: String::new(),
                fixture_operate: false,
                fixture_acp_write: false,
                project_metadata_write: false,
                generated_project_composer: false,
                project_acp_drafts: false,
                synthetic_project_chat: false,
                workspace_services: false,
                granted: None,
            }),
            real_sessions: vec![],
            bootstrap: None,
            tickets: vec![],
            search_tickets: vec![],
            #[cfg(unix)]
            phased_lane: None,
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:12345"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:12345"),
        );
        headers.insert(
            header::COOKIE,
            format!("{}={token}", auth.shared.cookie_name)
                .parse()
                .unwrap(),
        );
        let check = |auth: &BrowserAuth, state: &super::super::AuthState, headers: &HeaderMap| {
            web_fixture_cookie_session(auth, state, headers, now).is_some()
        };
        assert!(!check(&auth, &state, &headers));
        auth.test_web_startup = true;
        assert!(check(&auth, &state, &headers));
        for name in [header::HOST, header::ORIGIN, header::COOKIE] {
            let mut missing = headers.clone();
            missing.remove(&name);
            assert!(!check(&auth, &state, &missing));
            let mut duplicate = headers.clone();
            duplicate.append(&name, headers[&name].clone());
            assert!(!check(&auth, &state, &duplicate));
            let mut wrong = headers.clone();
            wrong.insert(name, HeaderValue::from_static("null"));
            assert!(!check(&auth, &state, &wrong));
        }
        for name in [
            header::AUTHORIZATION,
            header::HeaderName::from_static("dpop"),
        ] {
            let mut mixed = headers.clone();
            mixed.insert(name, HeaderValue::from_static("other"));
            assert!(!check(&auth, &state, &mixed));
        }

        state.session.as_mut().unwrap().fixture_operate = true;
        assert!(!check(&auth, &state, &headers));
        state.session.as_mut().unwrap().fixture_operate = false;
        state.session.as_mut().unwrap().fixture_acp_write = true;
        assert!(!check(&auth, &state, &headers));
        state.session.as_mut().unwrap().fixture_acp_write = false;
        state.session.as_mut().unwrap().deadline = now;
        assert!(!check(&auth, &state, &headers));
        state.session.as_mut().unwrap().deadline = now + Duration::from_secs(10);
        auth.test_thread = Some(Arc::new(
            thread_fixture::FixtureStore::open(workspace.path(), true).unwrap(),
        ));
        assert!(!check(&auth, &state, &headers));
        auth.test_thread = None;
        assert!(!check(&auth, &state, &headers));
    }

    #[test]
    fn effect_rpc_probe_frame_keeps_the_request_id_and_reports_time() {
        for id in [json!("23"), json!(24)] {
            let frame = json!({"_tag":"Request","id":id,"tag":"server.probe","payload":{}});
            let reply = Connection::default()
                .handle_message(&frame.to_string())
                .unwrap()
                .unwrap();
            assert_eq!(reply["_tag"], "Exit");
            assert_eq!(reply["requestId"], id);
            assert_eq!(reply["exit"]["_tag"], "Success");
            OffsetDateTime::parse(
                reply["exit"]["value"]["serverTime"].as_str().unwrap(),
                &Rfc3339,
            )
            .unwrap();
        }
    }

    #[test]
    fn config_subscription_tracks_ack_and_interrupt_without_closing_socket() {
        let config = json!({"providers": []});
        let mut connection = Connection {
            configuration: Some(config.clone()),
            ..Default::default()
        };
        let subscribe = r#"{"_tag":"Request","id":"config","tag":"subscribeServerConfig","payload":{"omitKeybindings":true}}"#;
        let message = connection.handle_message(subscribe).unwrap().unwrap();
        assert_eq!(
            message,
            json!({
                "_tag":"Chunk", "requestId":"config",
                "values":[{"version":1,"type":"snapshot","config":config}],
            })
        );
        assert!(connection.handle_message(subscribe).is_err());
        assert_eq!(
            connection.handle_message(r#"{"_tag":"Ack","requestId":"config"}"#),
            Ok(None)
        );
        assert_eq!(
            connection.handle_message(r#"{"_tag":"Interrupt","requestId":"unrelated"}"#),
            Ok(None)
        );
        assert_eq!(connection.config_subscription, Some(json!("config")));
        let interrupted = connection
            .handle_message(r#"{"_tag":"Interrupt","requestId":"config"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(interrupted["exit"]["cause"][0]["_tag"], "Interrupt");
        assert!(connection.config_subscription.is_none());
        assert!(connection.handle_message(subscribe).is_ok());
    }

    fn web_test_environment() -> EnvironmentDescriptor {
        serde_json::from_value(json!({
            "environmentId": "test-fixture-environment",
            "label": "Launch Check Test",
            "platform": {"os": "linux", "arch": "x64"},
            "serverVersion": "0.0.0",
            "orchestrationProtocolVersion": 2,
            "capabilities": {"repositoryIdentity": false}
        }))
        .unwrap()
    }

    #[test]
    fn config_providers_come_from_the_saved_instances_unless_the_fixture_lane_asks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            json!({"providerInstances": {
                "atlas": {"driver": "acpRegistry", "config": {"agentId": "atlas"}},
            }})
            .to_string(),
        )
        .unwrap();
        let source = ConfigSource {
            environment: web_test_environment(),
            cwd: PathBuf::from("/never-read/cwd"),
            state_dir: dir.path().to_path_buf(),
        };
        let descriptor = || AuthDescriptor {
            policy: "test",
            bootstrap_methods: &[],
            session_methods: &[],
            session_cookie_name: "cookie".into(),
        };
        let config = source.snapshot(descriptor(), false, false);
        assert_eq!(config["providers"][0]["instanceId"], "atlas");
        assert_eq!(config["providers"].as_array().unwrap().len(), 1);
        let fixture = source.snapshot(descriptor(), true, false);
        assert_eq!(fixture["providers"][0]["instanceId"], "rust-fixture-codex");

        let defaults = crate::keybinding_config::resolve_keybindings(None);
        assert!(!defaults.keybindings.is_empty());
        assert_eq!(
            config["keybindings"],
            serde_json::to_value(&defaults.keybindings).unwrap()
        );
        assert_eq!(config["issues"], json!([]));
        std::fs::write(
            dir.path().join("keybindings.json"),
            r#"[{"key":"mod+j","command":"terminal.toggle"}, {"nope": 1}]"#,
        )
        .unwrap();
        let custom = source.snapshot(descriptor(), false, false);
        let rules = custom["keybindings"].as_array().unwrap();
        let last = rules.last().unwrap();
        assert_eq!(last["command"], "terminal.toggle");
        assert_eq!(last["shortcut"]["key"], "j");
        assert_eq!(custom["issues"][0]["kind"], "keybindings.invalid-entry");
        std::fs::write(dir.path().join("keybindings.json"), "{").unwrap();
        let malformed = source.snapshot(descriptor(), false, false);
        assert_eq!(malformed["issues"][0]["kind"], "keybindings.malformed-config");
        assert_eq!(malformed["keybindings"].as_array().unwrap().len(), defaults.keybindings.len());
    }

    #[test]
    fn browser_settings_rpc_returns_only_the_exact_read_only_fixture() {
        let empty =
            r#"{"_tag":"Request","id":"settings-1","tag":"server.getSettings","payload":{}}"#;
        let mut auth =
            BrowserAuth::new("127.0.0.1:12345".parse().unwrap(), Uuid::new_v4(), None).unwrap();

        let mut connection = Connection::default();
        assert!(connection.handle_message(empty).is_err());
        auth.config = Some(Arc::new(ConfigSource {
            environment: web_test_environment(),
            cwd: PathBuf::from("/never-read/cwd"),
            state_dir: PathBuf::from("/never-read/settings-state"),
        }));
        assert!(read_only_web_environment(&auth, false, true).is_none());
        auth.test_web_startup = true;
        for (uses_ticket, can_read) in [(true, true), (true, false), (false, false)] {
            connection.web_startup_environment =
                read_only_web_environment(&auth, uses_ticket, can_read);
            assert!(connection.handle_message(empty).is_err());
        }
        connection.web_startup_environment = read_only_web_environment(&auth, false, true);

        for invalid in [
            r#"{"_tag":"Request","id":"settings-1","tag":"server.getSettings"}"#,
            r#"{"_tag":"Request","id":"settings-1","tag":"server.getSettings","payload":null}"#,
            r#"{"_tag":"Request","id":"settings-1","tag":"server.getSettings","payload":[]}"#,
            r#"{"_tag":"Request","id":"settings-1","tag":"server.getSettings","payload":{"path":"unrecognized"}}"#,
            r#"{"_tag":"Request","id":"settings-1","tag":"server.updateSettings","payload":{"patch":{}}}"#,
        ] {
            assert!(connection.handle_message(invalid).is_err());
        }
        let fixture: Value = serde_json::from_str(include_str!(
            "../../fixtures/read-only-server-settings.json"
        ))
        .unwrap();
        let reply = connection.handle_message(empty).unwrap().unwrap();
        assert_eq!(reply, success(&json!("settings-1"), fixture));
    }

    #[test]
    fn native_app_can_only_probe_settings_and_empty_titles_on_the_read_only_fixture() {
        let state = tempfile::tempdir().unwrap();
        let mut connection = Connection {
            test_thread: Some(Arc::new(
                thread_fixture::FixtureStore::open(state.path(), false).unwrap(),
            )),
            ..Default::default()
        };
        let request = |tag, payload| {
            json!({"_tag":"Request","id":"shell-probe","tag":tag,"payload":payload}).to_string()
        };
        let titles = request("orchestration.getThreadTitles", json!({"threadIds":[]}));
        let settings = request("server.getSettings", json!({}));
        assert!(connection.handle_message(&titles).is_err());
        assert!(connection.handle_message(&settings).is_err());
        connection.can_read = true;
        assert_eq!(
            connection.handle_message(&titles).unwrap(),
            Some(success(&json!("shell-probe"), json!({})))
        );
        let fixture: Value = serde_json::from_str(include_str!(
            "../../fixtures/read-only-server-settings.json"
        ))
        .unwrap();
        assert_eq!(
            connection.handle_message(&settings).unwrap(),
            Some(success(&json!("shell-probe"), fixture))
        );
        for invalid in [
            request(
                "orchestration.getThreadTitles",
                json!({"threadIds":["launch-check-thread"]}),
            ),
            request(
                "orchestration.getThreadTitles",
                json!({"threadIds":[],"extra":true}),
            ),
            request("orchestration.getThreadTitles", json!({"threadIds":null})),
            request("server.getSettings", json!({"extra":true})),
            request("server.updateSettings", json!({"patch":{}})),
        ] {
            assert!(connection.handle_message(&invalid).is_err(), "{invalid}");
        }
        connection.fixture_operate = true;
        assert!(connection.handle_message(&titles).is_err());
        assert!(connection.handle_message(&settings).is_err());
        connection.fixture_operate = false;
        connection.test_thread = None;
        assert!(connection.handle_message(&titles).is_err());
        assert!(connection.handle_message(&settings).is_err());
    }

    #[test]
    fn browser_lifecycle_welcome_is_opt_in_and_keeps_its_stream_id_until_interrupt() {
        let subscribe = |id: &str, payload: Value| {
            json!({"_tag":"Request","id":id,"tag":"subscribeServerLifecycle","payload":payload})
                .to_string()
        };
        let request = subscribe("lifecycle", json!({}));
        assert!(Connection::default().handle_message(&request).is_err());
        let environment = web_test_environment();
        let welcome = serde_json::to_value(launch_fixture_welcome(&environment)).unwrap();
        let mut connection = Connection {
            web_startup_environment: Some(environment),
            config_subscription: Some(json!("other-stream")),
            ..Default::default()
        };
        for invalid in [json!(null), json!({"unsafe": true})] {
            assert!(
                connection
                    .handle_message(&subscribe("lifecycle", invalid))
                    .is_err()
            );
        }
        assert!(
            connection
                .handle_message(&subscribe("other-stream", json!({})))
                .is_err()
        );
        let expected = chunk(&json!("lifecycle"), vec![welcome]);
        assert_eq!(
            connection.handle_message(&request),
            Ok(Some(expected.clone()))
        );
        assert_eq!(
            connection.handle_message(r#"{"_tag":"Ack","requestId":"lifecycle"}"#),
            Ok(None)
        );
        assert!(connection.handle_message(&request).is_err());
        let second = connection
            .handle_message(&subscribe("second", json!({})))
            .unwrap()
            .unwrap();
        assert_eq!(second["requestId"], "second");
        for i in 2..MAX_LIFECYCLE_SUBSCRIPTIONS {
            assert!(
                connection
                    .handle_message(&subscribe(&format!("stream-{i}"), json!({})))
                    .is_ok()
            );
        }
        assert!(
            connection
                .handle_message(&subscribe("overflow", json!({})))
                .is_err()
        );
        let probe = |id: &str| {
            json!({"_tag":"Request","tag":"server.probe","id":id,"payload":{}}).to_string()
        };
        assert!(connection.handle_message(&probe("lifecycle")).is_err());
        assert!(connection.handle_message(&probe("free")).is_ok());

        let interrupt = r#"{"_tag":"Interrupt","requestId":"lifecycle"}"#;
        let reply = connection.handle_message(interrupt).unwrap().unwrap();
        assert_eq!(reply["requestId"], "lifecycle");
        assert_eq!(reply["exit"]["cause"][0]["_tag"], "Interrupt");
        assert_eq!(connection.handle_message(interrupt), Ok(None));
        assert_eq!(connection.config_subscription, Some(json!("other-stream")));
        assert!(
            connection
                .lifecycle_subscriptions
                .contains(&json!("second"))
        );
        assert_eq!(connection.handle_message(&request), Ok(Some(expected)));
    }

    #[test]
    fn synthetic_thread_is_opt_in_and_rejects_invalid_cursors_and_flags() {
        let frame = |payload: Value| {
            json!({"_tag":"Request", "id":"fixture", "tag":"orchestration.subscribeThread", "payload":payload})
                .to_string()
        };
        let valid = json!({"threadId":"launch-check-thread"});
        assert!(
            Connection::default()
                .handle_message(&frame(valid.clone()))
                .is_err()
        );
        let state = tempfile::tempdir().unwrap();
        let mut connection = Connection {
            test_thread: Some(Arc::new(
                thread_fixture::FixtureStore::open(state.path(), false).unwrap(),
            )),
            ..Default::default()
        };
        for key in [
            "afterSequence",
            "acceptCompactIds",
            "requestCompletionMarker",
        ] {
            for invalid in [json!(null), json!(-1), json!("1")] {
                let mut payload = valid.clone();
                payload[key] = invalid;
                assert!(connection.handle_message(&frame(payload)).is_err());
            }
        }
        let result = connection.handle_message(&frame(valid)).unwrap().unwrap();
        assert_eq!(result["values"].as_array().unwrap().len(), 1);
        assert_eq!(result["values"][0]["kind"], "snapshot");
    }

    #[test]
    fn acp_catalog_checks_read_scope_and_fixture_gate_without_closing_socket() {
        let frame = json!({"_tag":"Request","id":"catalog","tag":"server.searchAcpRegistry","payload":{"query":""}}).to_string();
        let fail = |conn: &mut Connection| {
            conn.handle_message(&frame).unwrap().unwrap()["exit"]["cause"][0]["error"].clone()
        };
        let error = fail(&mut Connection {
            fixture_catalog: true,
            ..Default::default()
        });
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
        assert_eq!(error["requiredScope"], "orchestration:read");
        assert_eq!(error["requiredPermission"], "orchestration:read");
        let error = fail(&mut Connection {
            can_read: true,
            ..Default::default()
        });
        assert_eq!(error["_tag"], "AcpRegistryOperationError");
        assert_eq!(error["reason"], "registry_unavailable");
    }

    #[test]
    fn ping_only_and_probe_do_not_enable_mutations_or_invalid_frames() {
        assert_eq!(
            Connection::default().handle_message(r#"{"_tag":"Ping"}"#),
            Ok(Some(json!({"_tag":"Pong"})))
        );
        for frame in [
            r#"{"_tag":"Request","id":"1","tag":"projects.writeFile","payload":{}}"#,
            r#"{"_tag":"Request","id":"1","tag":"server.probe","payload":null}"#,
            r#"{"_tag":"Request","id":[],"tag":"server.probe","payload":{}}"#,
            "nonsense",
        ] {
            assert!(Connection::default().handle_message(frame).is_err());
        }
    }
}
