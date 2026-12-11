//! `/api/preview/tunnel`, as `preview/PreviewTunnel.ts` serves it: one TCP
//! connection to a loopback port per WebSocket, so a remote desktop's preview
//! keeps its own origin, HMR sockets and TLS. The page's bytes pass through
//! untouched; only the dial, the port rules and the session lifetime are ours.

use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::{
        RawQuery, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, close_code, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

use super::{media_caller, ticket_of};
use crate::{auth::BrowserAuth, services::settings::store};

const ROUTE: &str = "/api/preview/tunnel";
const PORT_REFUSED_HEADER: HeaderName = HeaderName::from_static("x-t3-tunnel-port-refused");
const DISABLED_HEADER: HeaderName = HeaderName::from_static("x-t3-tunnel-disabled");
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const WATCH_INTERVAL: Duration = Duration::from_millis(500);
const TERMINAL_OPERATE: &str = "terminal:operate";

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(ROUTE, get(tunnel))
}

fn text(status: StatusCode, message: &str, marker: Option<HeaderName>) -> Response {
    let mut response = (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        message.to_owned(),
    )
        .into_response();
    if let Some(marker) = marker {
        response
            .headers_mut()
            .insert(marker, HeaderValue::from_static("1"));
    }
    response
}

/// `Number(text)` for the values a port can take: decimal, exponent and the
/// `0x`, `0o` and `0b` spellings, with surrounding whitespace ignored.
fn js_number(text: &str) -> Option<f64> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if text.is_empty() {
        return Some(0.0);
    }
    let radix = |digits: &str, radix| u64::from_str_radix(digits, radix).ok().map(|n| n as f64);
    let lower = text.to_ascii_lowercase();
    if let Some(digits) = lower.strip_prefix("0x") {
        return radix(digits, 16);
    }
    if let Some(digits) = lower.strip_prefix("0o") {
        return radix(digits, 8);
    }
    if let Some(digits) = lower.strip_prefix("0b") {
        return radix(digits, 2);
    }
    if lower.chars().any(|c| c.is_ascii_alphabetic() && c != 'e') {
        return None;
    }
    text.parse::<f64>().ok()
}

fn requested_port(query: Option<&str>) -> Option<u16> {
    let value = url::form_urlencoded::parse(query?.as_bytes())
        .find(|(name, _)| name == "port")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_else(|| "NaN".to_owned());
    let number = js_number(&value)?;
    (number.fract() == 0.0 && (1.0..=65_535.0).contains(&number)).then_some(number as u16)
}

/// Unreadable settings fail closed: the tunnel is raw TCP into the host.
fn enabled(state_dir: &std::path::Path) -> bool {
    store::load(state_dir).is_ok_and(|loaded| {
        loaded
            .settings
            .get("enablePreviewTunnel")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true)
    })
}

async fn dial(address: SocketAddr) -> Option<TcpStream> {
    timeout(CONNECT_TIMEOUT, TcpStream::connect(address))
        .await
        .ok()?
        .ok()
}

async fn tunnel(
    State(auth): State<BrowserAuth>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    socket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let upgrading = headers
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let port = requested_port(query.as_deref());
    let (true, Some(port), Ok(socket)) = (upgrading, port, socket) else {
        return text(StatusCode::BAD_REQUEST, "Bad Request", None);
    };
    let caller = match media_caller(
        &auth,
        &headers,
        ticket_of(query.as_deref()).as_deref(),
        TERMINAL_OPERATE,
    ) {
        Ok(caller) => caller,
        Err(response) => return response,
    };
    let Some(lane) = auth.workspace_services.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let state_dir = lane.state_dir.clone();
    if !enabled(&state_dir) {
        return text(
            StatusCode::FORBIDDEN,
            "The preview tunnel is turned off on this T3 Code server.",
            Some(DISABLED_HEADER),
        );
    }
    // Tunnelling to this server would hand the page an unauthenticated loopback client.
    let served = auth
        .shared
        .authority
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok());
    if served == Some(port) {
        return text(
            StatusCode::FORBIDDEN,
            &format!("Port {port} is this T3 Code server's own port."),
            Some(PORT_REFUSED_HEADER),
        );
    }
    // Dialled before the upgrade so a dead port fails the handshake instead of an open socket.
    let upstream = match dial(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await {
        Some(stream) => stream,
        None => match dial(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).await {
            Some(stream) => stream,
            None => {
                // Not 502: a proxy in front of T3 Connect swaps an origin 502 for its own page.
                return text(
                    StatusCode::NOT_FOUND,
                    &format!("Nothing accepted a connection on loopback port {port}."),
                    Some(PORT_REFUSED_HEADER),
                );
            }
        },
    };
    let Some(real) = auth.real.clone() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let session_id = caller.principal.session_id.clone();
    let expiry = Instant::now()
        + Duration::from_millis(
            (caller.principal.expires_at_ms - crate::auth::sessions::now_ms()).max(0) as u64,
        );
    socket.on_upgrade(move |mut client| async move {
        let (mut reader, mut writer) = upstream.into_split();
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut watch = tokio::time::interval(WATCH_INTERVAL);
        // A tunnel closes with its session, and when it is switched off.
        let reason = loop {
            tokio::select! {
                read = reader.read(&mut buffer) => match read {
                    Ok(0) | Err(_) => break None,
                    Ok(count) => {
                        if client.send(Message::Binary(buffer[..count].to_vec().into())).await.is_err() {
                            break None;
                        }
                    }
                },
                message = client.recv() => match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        if writer.write_all(&bytes).await.is_err() {
                            break None;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if writer.write_all(text.as_bytes()).await.is_err() {
                            break None;
                        }
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    _ => break None,
                },
                _ = watch.tick() => {
                    if Instant::now() >= expiry || !real.is_live(&session_id) {
                        break Some("Session revoked");
                    }
                    if !enabled(&state_dir) {
                        break Some("The preview tunnel is turned off on this T3 Code server.");
                    }
                }
            }
        };
        if let Some(reason) = reason {
            let _ = timeout(
                Duration::from_secs(1),
                client.send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: reason.into(),
                }))),
            )
            .await;
        }
        let _ = writer.shutdown().await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_parse_as_javascript_numbers() {
        let port = |query: &str| requested_port(Some(query));
        assert_eq!(port("port=8080"), Some(8080));
        assert_eq!(port("port=%208080%20"), Some(8080));
        assert_eq!(port("port=1e3"), Some(1000));
        assert_eq!(port("port=0x1f90"), Some(8080));
        assert_eq!(port("port=80.0"), Some(80));
        assert_eq!(port("port=80.5"), None);
        assert_eq!(port("port=0"), None);
        assert_eq!(port("port=65536"), None);
        assert_eq!(port("port=65535"), Some(65535));
        assert_eq!(port("port="), None);
        assert_eq!(port("port=abc"), None);
        assert_eq!(port("port=Infinity"), None);
        assert_eq!(port("x=1"), None);
        assert_eq!(requested_port(None), None);
    }
}
