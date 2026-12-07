//! One finite read against synthetic storage on a dedicated authenticated socket.
use axum::{
    Json, Router,
    extract::{
        Query, State, WebSocketUpgrade,
        rejection::QueryRejection,
        ws::{CloseFrame, Message, WebSocket, close_code, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::Semaphore;

use super::{
    BrowserAuth, denied, failure, incompatible, no_store, search_lane_fixture::SearchFixture,
    search_lane_state::SearchLaneState,
};
use crate::services::orchestration::{decode, thread_find};

const METHOD: &str = "orchestration.searchThreadStream";
const MESSAGE_LIMIT: usize = 4 * 1024;
const LIFETIME: Duration = Duration::from_secs(15);
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;
static CONNECTIONS: Semaphore = Semaphore::const_new(8);

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/auth/websocket-ticket/search-fixture", post(mint))
        .route("/ws/search-fixture", get(upgrade))
}

async fn mint(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    match auth.mint_search_ticket(&headers) {
        Ok((ticket, expires_at)) => {
            no_store(Json(json!({"ticket":ticket, "expiresAt":expires_at})))
        }
        Err(response) => response,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpgradeQuery {
    orchestration_protocol: Option<String>,
    ws_ticket: Option<String>,
}

async fn upgrade(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    query: Result<Query<UpgradeQuery>, QueryRejection>,
    socket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return no_store(StatusCode::BAD_REQUEST);
    };
    let Ok(socket) = socket else {
        return denied();
    };
    let Some(ticket) = query.ws_ticket else {
        return denied();
    };
    if query.orchestration_protocol.as_deref() != Some("2") {
        return incompatible();
    }
    let Ok(permit) = CONNECTIONS.try_acquire() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let parent = match auth.consume_search_ticket(&headers, &ticket) {
        Ok(parent) => parent,
        Err(response) => return response,
    };
    no_store(
        socket
            .max_frame_size(MESSAGE_LIMIT)
            .max_message_size(MESSAGE_LIMIT)
            .on_upgrade(move |mut socket| async move {
                let _permit = permit;
                let close = tokio::time::timeout(
                    LIFETIME,
                    serve(&mut socket, || auth.search_session_active(parent)),
                )
                .await;
                let reason = match close {
                    Ok(Ok(())) => None,
                    Ok(Err(())) => Some("Unsupported or malformed fixture RPC frame"),
                    Err(_) => Some("Search fixture deadline exceeded"),
                };
                let frame = reason.map(|reason| CloseFrame {
                    code: close_code::POLICY,
                    reason: reason.into(),
                });
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    socket.send(Message::Close(frame)),
                )
                .await;
            }),
    )
}

#[derive(Deserialize)]
#[serde(tag = "_tag")]
enum Frame {
    Request {
        id: Value,
        tag: String,
        payload: Value,
    },
    Ack {
        #[serde(rename = "requestId")]
        request_id: Value,
    },
    Interrupt {
        #[serde(rename = "requestId")]
        request_id: Value,
    },
    Ping,
}

fn valid_id(id: &Value) -> bool {
    id.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 128)
        || id
            .as_i64()
            .is_some_and(|i| i.unsigned_abs() <= MAX_SAFE_INT)
        || id.as_u64().is_some_and(|i| i <= MAX_SAFE_INT)
}

fn search_error(id: &Value, cause: &'static str) -> Value {
    failure(
        id,
        json!({"_tag":"OrchestrationV2SearchThreadError", "cause":cause}),
    )
}

fn read_search(
    payload: &Value,
) -> Result<Option<crate::services::orch_engine::search_stream::FrozenThreadSearch>, &'static str> {
    let parsed = decode::search_thread(payload).map_err(|_| "Invalid search request")?;
    let to_usize = |n| usize::try_from(n).map_err(|_| "Invalid search request");
    let request = thread_find::Request {
        thread_id: parsed.thread_id,
        query: parsed.query,
        index: parsed.index.map(to_usize).transpose()?,
        offset: parsed.offset,
        start: parsed
            .start
            .map(|(id, n)| to_usize(n).map(|n| (id, n)))
            .transpose()?,
    };
    SearchFixture::new()
        .and_then(|fixture| fixture.snapshot(&request))
        .map_err(|_| "Search unavailable")
}

async fn serve(socket: &mut WebSocket, session_active: impl Fn() -> bool) -> Result<(), ()> {
    let mut lane = SearchLaneState::default();
    let mut accepted = false;
    while let Some(Ok(message)) = socket.recv().await {
        if !session_active() {
            return Ok(());
        }
        let text = match message {
            Message::Text(text) => text,
            Message::Close(_) => return Ok(()),
            Message::Binary(_) => return Err(()),
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        let frame: Frame = serde_json::from_str(text.as_str()).map_err(|_| ())?;
        let reply = match frame {
            Frame::Ping => Some(json!({"_tag":"Pong"})),
            Frame::Request { id, tag, payload } => {
                if accepted || tag != METHOD || !valid_id(&id) {
                    return Err(());
                }
                accepted = true;
                let reservation = lane.reserve(id.clone()).map_err(|_| ())?;
                // Tiny fixed in-memory seed only. No user database, paths, provider, or general dispatcher.
                match read_search(&payload) {
                    Ok(Some(frozen)) => {
                        lane.ready(reservation, frozen.provisional(), frozen.complete())
                    }
                    Ok(None) => Some(search_error(&id, "Thread not found")),
                    Err(reason) => Some(search_error(&id, reason)),
                }
            }
            Frame::Ack { request_id } if valid_id(&request_id) => lane.ack(&request_id),
            Frame::Interrupt { request_id } if valid_id(&request_id) => lane.interrupt(&request_id),
            Frame::Ack { .. } | Frame::Interrupt { .. } => return Err(()),
        };
        if let Some(reply) = reply {
            if !session_active() {
                return Ok(());
            }
            let terminal = reply["_tag"] == "Exit";
            if socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .is_err()
                || terminal
            {
                return Ok(());
            }
        }
    }
    Ok(())
}
