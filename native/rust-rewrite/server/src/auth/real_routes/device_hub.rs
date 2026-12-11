//! `/api/device-hub/*`, as `device/DeviceHubProxy.ts` guards it.
//!
//! The path allowlist, the method table and the read-or-operate scope split are
//! the original's. The proxy to a running hub is not: this server does not
//! start a device hub for the browser routes, so a request that passes every
//! check meets the original's answer for a hub that is not running.

use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use regex::Regex;
use std::sync::OnceLock;

use super::media_caller;
use crate::auth::BrowserAuth;

const PREFIX: &str = "/api/device-hub";
const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";

struct Allowlists {
    allowed: Vec<Regex>,
    mutable: Vec<Regex>,
    websocket: Vec<Regex>,
    controls_device: Regex,
}

fn patterns(sources: &[&str]) -> Vec<Regex> {
    sources
        .iter()
        .map(|source| Regex::new(source).expect("a device hub path pattern"))
        .collect()
}

fn allowlists() -> &'static Allowlists {
    static LISTS: OnceLock<Allowlists> = OnceLock::new();
    LISTS.get_or_init(|| Allowlists {
        allowed: patterns(&[
            r"^/api/devices$",
            r"^/vendor/serve-sim/api$",
            r"^/vendor/serve-sim/api/screenshot$",
            r"^/vendor/serve-sim/api/event-log(/events)?$",
            r"^/vendor/serve-sim/helper/[^/]+/(stream\.mjpeg|stream\.avcc|config|health|ax|foreground)$",
            r"^/vendor/serve-sim/helper/[^/]+/panel/(1|3)/stream\.avcc$",
            r"^/vendor/serve-sim/helper/[^/]+/webrtc/(offer|close)$",
            r"^/vendor/serve-sim/appstate$",
            r"^/vendor/serve-emu/api$",
            r"^/vendor/serve-emu/api/(devices|screenshot|stream-mode|stream-settings|accessibility|fold)$",
            r"^/vendor/serve-emu/health$",
        ]),
        mutable: patterns(&[
            r"^/vendor/serve-sim/api/screenshot$",
            r"^/vendor/serve-sim/helper/[^/]+/webrtc/(offer|close)$",
            r"^/vendor/serve-emu/webrtc/(offer|close)$",
            r"^/vendor/serve-emu/api/(screenshot|stream-mode|stream-settings)$",
            r"^/vendor/serve-emu/api/fold$",
        ]),
        websocket: patterns(&[
            r"^/api/devices/ws$",
            r"^/vendor/serve-sim/helper/ws$",
            r"^/vendor/serve-emu/ws$",
        ]),
        controls_device: Regex::new(r"/api/(stream-(mode|settings)|fold)$")
            .expect("the device control pattern"),
    })
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/device-hub", any(proxy))
        .route("/api/device-hub/", any(proxy))
        .route("/api/device-hub/{*rest}", any(proxy))
}

fn text(status: StatusCode, body: &'static str) -> Response {
    (status, body).into_response()
}

async fn proxy(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let hub_path = match uri.path().strip_prefix(PREFIX) {
        Some("") | None => "/",
        Some(rest) => rest,
    };
    let lists = allowlists();
    let upgrade = headers
        .get(axum::http::header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let matches = |paths: &[Regex]| paths.iter().any(|pattern| pattern.is_match(hub_path));
    let allowed = if upgrade {
        matches(&lists.websocket)
    } else {
        matches(&lists.allowed) || matches(&lists.mutable)
    };
    if !allowed {
        return text(StatusCode::NOT_FOUND, "Not Found");
    }
    let read_only = method == Method::GET || method == Method::HEAD;
    let table = if read_only {
        &lists.allowed
    } else {
        &lists.mutable
    };
    if !upgrade && !matches(table) {
        return text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed");
    }
    let controls_device = (upgrade && hub_path != "/api/devices/ws")
        || (!read_only && lists.controls_device.is_match(hub_path));
    let ticket = super::ticket_of(query.as_deref());
    let permission = if controls_device { OPERATE } else { READ };
    if let Err(response) = media_caller(&auth, &headers, ticket.as_deref(), permission) {
        return response;
    }
    text(StatusCode::SERVICE_UNAVAILABLE, "Device hub is not running")
}
