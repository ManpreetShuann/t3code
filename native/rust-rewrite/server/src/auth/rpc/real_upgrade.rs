//! `/ws` for the persisted authority.
//!
//! Ports the authentication half of `authenticateWebSocketUpgrade` and the
//! `markConnected` / `awaitInvalidation` race around the RPC socket in `ws.ts`.
//! The caller has already checked the exact host and origin and the
//! orchestration protocol.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::ws::{
        CloseFrame, Message, WebSocketUpgrade, close_code, rejection::WebSocketUpgradeRejection,
    },
    http::HeaderMap,
    response::Response,
};

use super::{Connection, MAX_SERVICE_MESSAGE_BYTES, serve};
use crate::auth::{
    BrowserAuth,
    access_feed::SessionAccess,
    denied, no_store,
    real::{Failure, RealAuth},
    real_http,
    sessions::{intern_scopes, now_ms},
};
use crate::services::server_misc::access::AccessFeed;

const INVALIDATION_POLL: Duration = Duration::from_millis(500);

pub(super) async fn upgrade(
    auth: BrowserAuth,
    real: Arc<RealAuth>,
    headers: HeaderMap,
    ticket: Option<String>,
    socket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(socket) = socket else {
        return denied();
    };
    let Some(lane) = auth.workspace_services.clone() else {
        return denied();
    };
    let principal = match ticket.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(ticket) => real.verify_ticket(ticket, "rpc"),
        None => real.authenticate(&headers),
    };
    let principal = match principal {
        Ok(principal) => principal,
        Err(failure @ (Failure::Internal | Failure::DpopChallenge(_))) => {
            return real_http::failure_response(failure, "internal_error");
        }
        Err(_) => return denied(),
    };
    let permissions = intern_scopes(&principal.scopes);
    let can_read = principal.holds("orchestration:read");
    let services = Some(Arc::new(lane.context(permissions)));
    let configuration = auth
        .config
        .as_ref()
        .map(|source| source.snapshot(real_http::descriptor(&real), false, false));
    let native_keybindings_scratch = auth.native_keybindings_scratch.clone();
    let remaining = (principal.expires_at_ms - now_ms()).max(0) as u64;
    let expiry = Instant::now() + Duration::from_millis(remaining);
    let session_id = principal.session_id;
    let access: Arc<dyn AccessFeed> = Arc::new(SessionAccess {
        real: real.clone(),
        current_session_id: session_id.clone(),
    });
    real.mark_connected(&session_id);
    no_store(
        socket
            .max_frame_size(MAX_SERVICE_MESSAGE_BYTES)
            .max_message_size(MAX_SERVICE_MESSAGE_BYTES)
            .on_upgrade(move |mut socket| async move {
                let watched = real.clone();
                let watched_id = session_id.clone();
                let invalidated = async move {
                    loop {
                        tokio::time::sleep(INVALIDATION_POLL).await;
                        if Instant::now() >= expiry {
                            return "Session expired";
                        }
                        if !watched.is_live(&watched_id) {
                            return "Session revoked";
                        }
                    }
                };
                let close = tokio::select! {
                    reason = serve(
                        &mut socket,
                        Connection {
                            configuration,
                            can_read,
                            services,
                            access: Some(access),
                            native_keybindings_scratch,
                            ..Default::default()
                        },
                    ) => reason,
                    reason = invalidated => Some(reason),
                };
                real.mark_disconnected(&session_id);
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
