//! One finite read on a dedicated authenticated socket. Only the retained
//! authored lane may read exact turn-item details; the fixed fixture is search-only.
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
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{
    BrowserAuth, denied, failure, incompatible, no_store, search_lane_fixture::SearchFixture,
    search_lane_state::SearchLaneState, success,
};
use crate::services::{
    orch_engine::{
        bound_acp_retained_snapshot::RetainedAuthoredSearch, search_stream::FrozenThreadSearch,
    },
    orchestration::{decode, thread_find},
};

const METHOD: &str = "orchestration.searchThreadStream";
const GET_TURN_ITEM: &str = "orchestration.getTurnItem";
const MESSAGE_LIMIT: usize = 4 * 1024;
const LIFETIME: Duration = Duration::from_secs(15);
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;
static CONNECTIONS: Semaphore = Semaphore::const_new(8);
static AUTHORED_CONNECTIONS: Semaphore = Semaphore::const_new(8);

pub(super) fn routes(authored: bool) -> Router<BrowserAuth> {
    if authored {
        // Match the original client transport only on this isolated
        // listener, with no generic dispatcher or standard ticket table.
        Router::new()
            .route("/api/auth/websocket-ticket/rpc", post(mint))
            .route("/ws", get(upgrade))
    } else {
        Router::new()
            .route("/api/auth/websocket-ticket/search-fixture", post(mint))
            .route("/ws/search-fixture", get(upgrade))
    }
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
    let connections = if auth.authored_search.is_some() {
        &AUTHORED_CONNECTIONS
    } else {
        &CONNECTIONS
    };
    let Ok(permit) = connections.try_acquire() else {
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
                let authored = auth.authored_search.clone();
                let close = tokio::time::timeout(
                    LIFETIME,
                    serve(&mut socket, || auth.search_session_active(parent), authored),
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

#[derive(Deserialize)]
enum TurnItemRequestKind {
    Request,
}

#[derive(Deserialize)]
enum TurnItemMethod {
    #[serde(rename = "orchestration.getTurnItem")]
    Get,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnItemFrame {
    #[serde(rename = "_tag")]
    _kind: TurnItemRequestKind,
    id: Value,
    #[serde(rename = "tag")]
    _method: TurnItemMethod,
    payload: TurnItemInput,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TurnItemInput {
    thread_id: String,
    item_id: String,
    // Like the pinned reader, revision is an advisory string. It grants no
    // authority and does not change the lookup or durable proof.
    #[serde(default, rename = "revision", deserialize_with = "present_revision")]
    _revision: Option<String>,
}

fn present_revision<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(decoder).map(Some)
}

fn decode_turn_item(raw: &str) -> Result<TurnItemFrame, ()> {
    if raw.len() > MESSAGE_LIMIT {
        return Err(());
    }
    let frame: TurnItemFrame = serde_json::from_str(raw).map_err(|_| ())?;
    if !valid_id(&frame.id)
        || frame
            .id
            .as_str()
            .is_some_and(|id| id.chars().any(char::is_control))
        || !Uuid::try_parse(&frame.payload.thread_id).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == frame.payload.thread_id
        })
        || frame.payload.item_id.is_empty()
        || frame.payload.item_id.trim() != frame.payload.item_id
        || frame.payload.item_id.chars().any(char::is_control)
    {
        return Err(());
    }
    Ok(frame)
}

async fn read_turn_item(raw: &str, authority: &Arc<RetainedAuthoredSearch>) -> Result<Value, ()> {
    // Decode the original frame, not the intermediary routing value: JSON
    // duplicate payload keys must not end up selecting a different item.
    let frame = decode_turn_item(raw)?;
    let TurnItemInput {
        thread_id, item_id, ..
    } = frame.payload;
    let requested = thread_id.clone();
    let authority = authority.clone();
    let result =
        tokio::task::spawn_blocking(move || authority.turn_item(&requested, &item_id)).await;
    Ok(match result {
        Ok(Ok(item)) => success(&frame.id, item),
        _ => failure(
            &frame.id,
            json!({
                "_tag":"OrchestrationV2GetThreadProjectionError",
                "threadId":thread_id,
                "message":"Failed to load turn item",
            }),
        ),
    })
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

fn decode_search(payload: &Value) -> Result<thread_find::Request, &'static str> {
    let parsed = decode::search_thread(payload).map_err(|_| "Invalid search request")?;
    let to_usize = |n| usize::try_from(n).map_err(|_| "Invalid search request");
    Ok(thread_find::Request {
        thread_id: parsed.thread_id,
        query: parsed.query,
        index: parsed.index.map(to_usize).transpose()?,
        offset: parsed.offset,
        start: parsed
            .start
            .map(|(id, n)| to_usize(n).map(|n| (id, n)))
            .transpose()?,
    })
}

fn authored_payload_supported(payload: &Value) -> bool {
    let Some(fields) = payload.as_object() else {
        return false;
    };
    fields.keys().all(|key| matches!(
        key.as_str(), "threadId" | "theme" | "skills" | "query" | "index" | "offset" | "start"
    ))
        // The supported rows are authored text, not skill- or tool-surface
        // renderings. Never silently ignore actual skill-name substitutions.
        && fields.get("theme").is_none_or(|value| matches!(value.as_str(), Some("dark" | "light")))
        && fields.get("skills").is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
        && fields.get("start").is_none_or(|value| value.as_object().is_some_and(|anchor| {
            anchor.len() == 2 && anchor.contains_key("entryId") && anchor.contains_key("occurrence")
        }))
}

async fn read_search(
    payload: &Value,
    authored: Option<&Arc<RetainedAuthoredSearch>>,
) -> Result<Option<FrozenThreadSearch>, &'static str> {
    if authored.is_some() && !authored_payload_supported(payload) {
        return Err("Invalid search request");
    }
    let request = decode_search(payload)?;
    if let Some(authority) = authored {
        let authority = authority.clone();
        return tokio::task::spawn_blocking(move || authority.snapshot(&request))
            .await
            .map_err(|_| "Search unavailable")?
            .map_err(|_| "Search unavailable");
    }
    SearchFixture::new()
        .and_then(|fixture| fixture.snapshot(&request))
        .map_err(|_| "Search unavailable")
}

async fn serve(
    socket: &mut WebSocket,
    session_active: impl Fn() -> bool,
    authored: Option<Arc<RetainedAuthoredSearch>>,
) -> Result<(), ()> {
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
            Frame::Request { tag, .. } if tag == GET_TURN_ITEM => {
                if accepted {
                    return Err(());
                }
                let authority = authored.as_ref().ok_or(())?;
                Some(read_turn_item(text.as_str(), authority).await?)
            }
            Frame::Request { id, tag, payload } => {
                if accepted || tag != METHOD || !valid_id(&id) {
                    return Err(());
                }
                accepted = true;
                let reservation = lane.reserve(id.clone()).map_err(|_| ())?;
                match read_search(&payload, authored.as_ref()).await {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_item_unary_uses_original_shape_and_rejects_ambiguous_selection() {
        let raw = r#"{"_tag":"Request","id":"item","tag":"orchestration.getTurnItem","headers":[],"payload":{"threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e","itemId":"turn-item:message:example"}}"#;
        let decoded = decode_turn_item(raw).unwrap();
        assert_eq!(decoded.payload.item_id, "turn-item:message:example");
        assert!(decoded.payload._revision.is_none());
        let revised = raw.replace(r#""itemId":"#, r#""revision":"old-hint","itemId":"#);
        assert_eq!(
            decode_turn_item(&revised)
                .unwrap()
                .payload
                ._revision
                .as_deref(),
            Some("old-hint")
        );
        for invalid in [
            raw.replace(r#""itemId":"#, r#""itemId":"other","itemId":"#),
            raw.replace(r#""threadId":"#, r#""threadId":null,"threadId":"#),
            raw.replace(r#""id":"item""#, r#""id":"other","id":"item""#),
            raw.replace(r#""itemId":"#, r#""revision":null,"itemId":"#),
            raw.replace(
                r#""itemId":"#,
                r#""revision":"old","revision":"new","itemId":"#,
            ),
            raw.replace(r#""itemId":"#, r#""cursor":"guess","itemId":"#),
            raw.replace("8af174af", "8AF174AF"),
            raw.replace("turn-item:message:example", " turn-item:message:example"),
            raw.replace(GET_TURN_ITEM, METHOD),
        ] {
            assert!(decode_turn_item(&invalid).is_err());
        }
    }

    #[test]
    fn authored_search_accepts_original_plain_navigation_and_rejects_unproved_options() {
        let plain = json!({
            "threadId":"existing-id", "query":"résumé", "theme":"dark", "skills":[],
            "start":{"entryId":"real-message", "occurrence":1}, "offset":-1,
        });
        assert!(authored_payload_supported(&plain));
        let checked = decode_search(&plain).unwrap();
        assert_eq!(checked.thread_id, "existing-id");
        assert_eq!(checked.query, "résumé");
        assert_eq!(checked.start, Some(("real-message".into(), 1)));
        assert_eq!(checked.offset, Some(-1));
        for (key, value) in [
            ("path", json!("/not-a-search-argument")),
            ("theme", json!("unproved")),
            (
                "skills",
                json!([{"name":"skill","displayName":"Substitution"}]),
            ),
            (
                "start",
                json!({"entryId":"real-message","occurrence":1,"fallback":true}),
            ),
            ("start", Value::Null),
        ] {
            let mut invalid = plain.clone();
            invalid[key] = value;
            assert!(!authored_payload_supported(&invalid));
        }
    }
}
