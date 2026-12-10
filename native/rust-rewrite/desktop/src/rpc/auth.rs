//! The `--workspace-services` sign-in, step for step as
//! `tools/smoke_workspace_services.mjs` does it: a bootstrap browser session,
//! then an RPC websocket ticket, then the ticketed `/ws` socket.

use std::{
    io,
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use serde::Deserialize;
use serde_json::json;
use tungstenite::{
    WebSocket,
    client::{IntoClientRequest, client_with_config},
    protocol::WebSocketConfig,
};

use super::frames::RpcError;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct Session {
    #[serde(default)]
    authenticated: bool,
    #[serde(default)]
    permissions: Vec<String>,
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
}

/// What the bootstrap session may do, so a screen can hide what it cannot ask for.
#[allow(dead_code)] // Read by the live tests until a screen hides what it cannot ask for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scopes(Vec<String>);

#[allow(dead_code)]
impl Scopes {
    pub(crate) fn is_read_only_orchestration(&self) -> bool {
        self.0.len() == 1 && self.holds("orchestration:read")
    }

    pub(crate) fn holds(&self, scope: &str) -> bool {
        self.0.iter().any(|held| held == scope)
    }
}

fn transport(reason: &str) -> RpcError {
    RpcError::Transport(reason.to_owned())
}

fn hex_token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A fixture server's ticket is 64 hex characters; the persisted-auth server
/// signs `payload.signature` in unpadded base64url, which a URL carries as is.
fn ticket_token(value: &str) -> bool {
    hex_token(value)
        || (!value.is_empty()
            && value.len() <= 1024
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')))
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into()
}

/// Sign in with the server's bootstrap credential and open its RPC socket.
/// Both the address and the credential must be the disposable local ones.
pub(crate) fn connect(
    server: SocketAddr,
    credential: &str,
) -> Result<(WebSocket<TcpStream>, Scopes), RpcError> {
    if !server.ip().is_loopback() || server.port() == 0 {
        return Err(transport("Use a loopback server address with a real port."));
    }
    if !hex_token(credential) {
        return Err(transport("Use the server's fresh bootstrap credential."));
    }
    let agent = agent();
    let origin = format!("http://{server}");
    let mut signed_in = agent
        .post(format!("{origin}/api/auth/browser-session"))
        .header("Origin", &origin)
        .send_json(json!({"credential": credential}))
        .map_err(|error| RpcError::Transport(format!("The server refused the sign-in: {error}")))?;
    let cookie = signed_in
        .headers()
        .get("Set-Cookie")
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.split(';').next())
        .ok_or_else(|| transport("The server issued no session cookie."))?
        .to_owned();
    let session: Session = signed_in
        .body_mut()
        .with_config()
        .limit(16 * 1024)
        .read_json()
        .map_err(|_| transport("The server returned an unreadable session."))?;
    if !session.authenticated {
        return Err(transport("The bootstrap session is not authenticated."));
    }

    let ticket: Ticket = agent
        .post(format!("{origin}/api/auth/websocket-ticket/rpc"))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .send_empty()
        .map_err(|_| transport("The server granted no RPC ticket."))?
        .body_mut()
        .with_config()
        .limit(16 * 1024)
        .read_json()
        .map_err(|_| transport("The RPC ticket response was unreadable."))?;
    if !ticket_token(&ticket.ticket) {
        return Err(transport("The RPC ticket response was invalid."));
    }

    let mut request = format!(
        "ws://{server}/ws?orchestrationProtocol=2&wsTicket={}",
        ticket.ticket
    )
    .into_client_request()
    .map_err(|_| transport("The socket address was invalid."))?;
    request.headers_mut().insert(
        "Origin",
        origin
            .parse()
            .map_err(|_| transport("The server origin was invalid."))?,
    );
    let stream = TcpStream::connect_timeout(&server, TIMEOUT)
        .and_then(|stream| {
            stream.set_nodelay(true)?;
            // The reader wakes on this cadence to send what the views asked for.
            stream.set_read_timeout(Some(Duration::from_millis(50)))?;
            stream.set_write_timeout(Some(TIMEOUT))?;
            Ok::<_, io::Error>(stream)
        })
        .map_err(|_| transport("The server socket was unavailable."))?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_FRAME))
        .max_message_size(Some(MAX_FRAME));
    let (socket, _) = client_with_config(request, stream, Some(config))
        .map_err(|_| transport("The server rejected the RPC ticket."))?;
    Ok((socket, Scopes(session.permissions)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_non_loopback_address_or_a_stale_credential_never_opens_a_socket() {
        let refused = |server: SocketAddr, credential: &str| match connect(server, credential) {
            Err(error) => error,
            Ok(_) => panic!("this address and credential must never open a socket"),
        };
        let fresh = "0".repeat(64);
        let remote: SocketAddr = "93.184.216.34:443".parse().unwrap();
        assert_eq!(
            refused(remote, &fresh),
            transport("Use a loopback server address with a real port.")
        );
        let local: SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert_eq!(
            refused(local, "short"),
            transport("Use the server's fresh bootstrap credential.")
        );
    }

    #[test]
    fn scopes_answer_only_for_what_the_session_holds() {
        let scopes = Scopes(vec!["settings:write".into()]);
        assert!(scopes.holds("settings:write"));
        assert!(!scopes.holds("terminal:operate"));
        assert!(!Scopes::default().holds("settings:write"));
    }
}
