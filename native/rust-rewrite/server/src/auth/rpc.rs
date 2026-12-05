use axum::{
    Json, Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket, close_code, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store};

const TICKET_TTL: Duration = Duration::from_secs(30);
const MAX_PENDING_TICKETS: usize = 32;
const MAX_MESSAGE_BYTES: usize = 4096;

pub(super) struct Ticket {
    digest: [u8; 32],
    parent: Uuid,
    deadline: Instant,
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/auth/websocket-ticket/rpc", post(mint))
        .route("/ws", get(upgrade))
}

async fn mint(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    if !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Ok(mut state) = auth.shared.state.lock() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now = Instant::now();
    let Some(session) = authenticated_session(&state, &headers, &auth.shared.cookie_name, now)
    else {
        return denied();
    };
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

async fn upgrade(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    query: Result<Query<UpgradeQuery>, axum::extract::rejection::QueryRejection>,
    socket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    let Ok(Query(query)) = query else {
        return no_store(StatusCode::BAD_REQUEST);
    };
    if query.orchestration_protocol.as_deref() != Some("2") {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code": "orchestration_protocol_incompatible",
                "message": "Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion": 2,
            })),
        ));
    }
    let (Some(ticket), Ok(socket)) = (query.ws_ticket, socket) else {
        return denied();
    };
    if ticket.len() != 64 {
        return denied();
    }
    let digest: [u8; 32] = Sha256::digest(ticket).into();
    let expiry = {
        let Ok(mut state) = auth.shared.state.lock() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        let now = Instant::now();
        let Some(session) = state
            .session
            .as_ref()
            .filter(|session| session.deadline > now)
        else {
            return denied();
        };
        let parent = session.id;
        let expiry = session.deadline;
        let Some(index) = state.tickets.iter().position(|ticket| {
            ticket.parent == parent
                && ticket.deadline > now
                && bool::from(ticket.digest.ct_eq(&digest))
        }) else {
            return denied();
        };
        state.tickets.swap_remove(index);
        expiry
    };
    no_store(
        socket
            .max_frame_size(MAX_MESSAGE_BYTES)
            .max_message_size(MAX_MESSAGE_BYTES)
            .on_upgrade(move |mut socket| async move {
                let close = tokio::time::timeout_at(expiry.into(), serve(&mut socket))
                    .await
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

async fn serve(socket: &mut WebSocket) -> Option<&'static str> {
    while let Some(Ok(frame)) = socket.recv().await {
        let message = match frame {
            Message::Text(text) => match handle_message(text.as_str()) {
                Some(reply) => Message::Text(reply.to_string().into()),
                None => return Some("Unsupported or malformed RPC frame"),
            },
            Message::Binary(_) => return Some("Expected a JSON RPC text frame"),
            Message::Close(_) => return None,
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        socket.send(message).await.ok()?;
    }
    None
}

fn handle_message(message: &str) -> Option<Value> {
    let request: Value = serde_json::from_str(message).ok()?;
    match request.get("_tag")?.as_str()? {
        "Ping" => Some(json!({"_tag": "Pong"})),
        "Request" if request.get("tag")?.as_str()? == "server.probe" => {
            let id = request.get("id")?;
            if !id.is_string() && !id.is_i64() && !id.is_u64() {
                return None;
            }
            if !request.get("payload")?.as_object()?.is_empty() {
                return None;
            }
            let time = OffsetDateTime::now_utc().format(&Rfc3339).ok()?;
            Some(json!({
                "_tag": "Exit",
                "requestId": id,
                "exit": {"_tag": "Success", "value": {"serverTime": time}},
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_rpc_probe_frame_keeps_the_request_id_and_reports_time() {
        for id in [json!("23"), json!(24)] {
            let frame = json!({"_tag":"Request","id":id,"tag":"server.probe","payload":{}});
            let reply = handle_message(&frame.to_string()).unwrap();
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
    fn ping_only_and_probe_do_not_enable_mutations_or_invalid_frames() {
        assert_eq!(
            handle_message(r#"{"_tag":"Ping"}"#),
            Some(json!({"_tag":"Pong"}))
        );
        for frame in [
            r#"{"_tag":"Request","id":"1","tag":"projects.writeFile","payload":{}}"#,
            r#"{"_tag":"Request","id":"1","tag":"server.probe","payload":null}"#,
            r#"{"_tag":"Request","id":[],"tag":"server.probe","payload":{}}"#,
            "nonsense",
        ] {
            assert!(handle_message(frame).is_none());
        }
    }
}
