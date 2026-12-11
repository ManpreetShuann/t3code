//! Sign-in for the RPC socket. Two ways in:
//!
//! - `connect`: the disposable `--workspace-services` bootstrap, step for step
//!   as `tools/smoke_workspace_services.mjs` does it (browser session, RPC
//!   ticket, ticketed `/ws`). Loopback only; the fixture launchers use it.
//! - `exchange_pairing` and `connect_bearer`: the real client path. A pairing
//!   code from the server's `pairingUrl` is traded once at `/oauth/token` for a
//!   long-lived bearer session that the caller persists, and every later start
//!   opens `/ws` with a ticket minted from that bearer.

use std::{
    io,
    net::{SocketAddr, TcpStream, ToSocketAddrs},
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
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .build()
        .into()
}

/// Where a server listens. The origin is what the user typed, so the `Origin`
/// and `Host` headers match how the server was reached; the address is what the
/// socket connects to. Only plain `http` is spoken: this client has no TLS
/// stack, so a remote server must be reached over a link that is already
/// private (loopback, a LAN, Tailscale).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    origin: String,
    address: SocketAddr,
}

impl Endpoint {
    pub(crate) fn from_address(address: SocketAddr) -> Self {
        Self {
            origin: format!("http://{address}"),
            address,
        }
    }

    /// `http://host:port`, optionally followed by a path, query or fragment.
    pub(crate) fn parse(url: &str) -> Result<Self, RpcError> {
        let url = url.trim();
        let Some(rest) = url.strip_prefix("http://") else {
            return Err(transport(if url.starts_with("https://") {
                "This client speaks plain http only; use an http:// address on a private network."
            } else {
                "Use a server address like http://host:3773."
            }));
        };
        let authority = rest
            .split(['/', '?', '#'])
            .next()
            .filter(|authority| !authority.is_empty())
            .ok_or_else(|| transport("The server address has no host."))?
            .to_ascii_lowercase();
        let has_port = match authority.rsplit_once(':') {
            Some((host, port)) => {
                !port.is_empty()
                    && port.bytes().all(|byte| byte.is_ascii_digit())
                    && (!host.contains(':') || host.ends_with(']'))
            }
            None => false,
        };
        let with_port = if has_port {
            authority
        } else {
            format!("{authority}:80")
        };
        let address = with_port
            .to_socket_addrs()
            .map_err(|_| transport("The server address could not be resolved."))?
            .next()
            .ok_or_else(|| transport("The server address could not be resolved."))?;
        if address.port() == 0 {
            return Err(transport("The server address needs a nonzero port."));
        }
        Ok(Self {
            origin: format!("http://{with_port}"),
            address,
        })
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }
}

/// A bearer session the server granted in exchange for a pairing code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Paired {
    pub(crate) access_token: String,
    pub(crate) expires_in_seconds: Option<u64>,
}

fn encode_form(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The spawned server is on this computer, even in a proxied desktop
/// session. Keep credentials local and never follow a redirect off loopback.
fn local_origin(origin: &str) -> bool {
    let Some(authority) = origin.strip_prefix("http://") else { return false };
    authority.parse::<SocketAddr>().is_ok_and(|addr| addr.ip().is_loopback())
        || authority.strip_prefix("localhost:").is_some_and(|port| port.parse::<u16>().is_ok())
}

pub(crate) fn http_agent(origin: &str, timeout: Duration) -> ureq::Agent {
    let mut builder = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false);
    if local_origin(origin) {
        builder = builder.proxy(None).max_redirects(0);
    }
    builder.build().into()
}

fn refusal(status: u16, body: &str) -> RpcError {
    let reason = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            ["reason", "error_description", "message"]
                .into_iter()
                .find_map(|key| value.get(key)?.as_str().map(str::to_owned))
        });
    match status {
        400 | 401 | 403 => RpcError::Unauthorized(reason.unwrap_or_else(|| "refused".into())),
        _ => RpcError::Transport(format!("The server answered HTTP {status}.")),
    }
}

fn body_text(response: &mut ureq::http::Response<ureq::Body>) -> String {
    response
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_string()
        .unwrap_or_default()
}

fn unreachable(error: ureq::Error) -> RpcError {
    RpcError::Transport(format!("The server could not be reached: {error}"))
}

/// RFC 8693 token exchange of a pairing code at `/oauth/token`, the way a
/// native or mobile client pairs. The code is single use; a refused exchange
/// does not spend it.
pub(crate) fn exchange_pairing(
    endpoint: &Endpoint,
    pairing_code: &str,
    label: &str,
) -> Result<Paired, RpcError> {
    if pairing_code.is_empty() || pairing_code.len() > 512 {
        return Err(transport(
            "Use the pairing code from the server's pairing link.",
        ));
    }
    let form = format!(
        "grant_type={}&subject_token={}&subject_token_type={}&requested_token_type={}&client_label={}",
        encode_form("urn:ietf:params:oauth:grant-type:token-exchange"),
        encode_form(pairing_code),
        encode_form("urn:t3:params:oauth:token-type:environment-bootstrap"),
        encode_form("urn:ietf:params:oauth:token-type:access_token"),
        encode_form(label),
    );
    let mut response = http_agent(endpoint.origin(), TIMEOUT)
        .post(format!("{}/oauth/token", endpoint.origin))
        .header("Origin", &endpoint.origin)
        .content_type("application/x-www-form-urlencoded")
        .send(form)
        .map_err(unreachable)?;
    let status = response.status().as_u16();
    let body = body_text(&mut response);
    if status != 200 {
        return Err(refusal(status, &body));
    }
    #[derive(Deserialize)]
    struct Grant {
        access_token: String,
        #[serde(default)]
        expires_in: Option<u64>,
    }
    let grant: Grant = serde_json::from_str(&body)
        .map_err(|_| transport("The server returned an unreadable access token."))?;
    if grant.access_token.is_empty() || grant.access_token.len() > 4096 {
        return Err(transport("The server returned an invalid access token."));
    }
    Ok(Paired {
        access_token: grant.access_token,
        expires_in_seconds: grant.expires_in,
    })
}

/// `GET /api/auth/session` with a bearer: what the stored session may still
/// do. A revoked, expired or foreign token answers `authenticated: false`.
pub(crate) fn bearer_scopes(endpoint: &Endpoint, bearer: &str) -> Result<Scopes, RpcError> {
    let mut response = http_agent(endpoint.origin(), TIMEOUT)
        .get(format!("{}/api/auth/session", endpoint.origin))
        .header("Origin", &endpoint.origin)
        .header("Authorization", format!("Bearer {bearer}"))
        .call()
        .map_err(unreachable)?;
    let status = response.status().as_u16();
    let body = body_text(&mut response);
    if status != 200 {
        return Err(refusal(status, &body));
    }
    let session: Session = serde_json::from_str(&body)
        .map_err(|_| transport("The server returned an unreadable session."))?;
    if !session.authenticated {
        return Err(RpcError::Unauthorized("session_not_authenticated".into()));
    }
    Ok(Scopes(session.permissions))
}

fn ticketed_socket(
    endpoint: &Endpoint,
    credential_header: (&str, String),
) -> Result<WebSocket<TcpStream>, RpcError> {
    let mut response = http_agent(endpoint.origin(), TIMEOUT)
        .post(format!("{}/api/auth/websocket-ticket/rpc", endpoint.origin))
        .header("Origin", &endpoint.origin)
        .header(credential_header.0, credential_header.1)
        .send_empty()
        .map_err(unreachable)?;
    let status = response.status().as_u16();
    let body = body_text(&mut response);
    if status != 200 {
        return Err(refusal(status, &body));
    }
    let ticket: Ticket = serde_json::from_str(&body)
        .map_err(|_| transport("The RPC ticket response was unreadable."))?;
    if !ticket_token(&ticket.ticket) {
        return Err(transport("The RPC ticket response was invalid."));
    }

    let authority = endpoint.origin.trim_start_matches("http://");
    let mut request = format!(
        "ws://{authority}/ws?orchestrationProtocol=2&wsTicket={}",
        ticket.ticket
    )
    .into_client_request()
    .map_err(|_| transport("The socket address was invalid."))?;
    request.headers_mut().insert(
        "Origin",
        endpoint
            .origin
            .parse()
            .map_err(|_| transport("The server origin was invalid."))?,
    );
    let stream = TcpStream::connect_timeout(&endpoint.address, TIMEOUT)
        .and_then(|stream| {
            stream.set_nodelay(true)?;
            // The HTTP upgrade can take longer than one reader polling interval.
            stream.set_read_timeout(Some(TIMEOUT))?;
            stream.set_write_timeout(Some(TIMEOUT))?;
            Ok::<_, io::Error>(stream)
        })
        .map_err(|_| transport("The server socket was unavailable."))?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_FRAME))
        .max_message_size(Some(MAX_FRAME));
    let (socket, _) = client_with_config(request, stream, Some(config))
        .map_err(|error| match error {
            tungstenite::HandshakeError::Failure(tungstenite::Error::Http(_)) =>
                transport("The server rejected the RPC ticket."),
            _ => transport("The RPC socket handshake did not complete."),
        })?;
    // Once connected, wake regularly to flush requests from the UI.
    socket.get_ref().set_read_timeout(Some(Duration::from_millis(50)))
        .map_err(|_| transport("Could not configure the RPC socket."))?;
    Ok(socket)
}

/// Open the RPC socket with a persisted bearer session. `Unauthorized` means
/// the stored session is gone (revoked or expired) and the user must pair again.
pub(crate) fn connect_bearer(
    endpoint: &Endpoint,
    bearer: &str,
) -> Result<(WebSocket<TcpStream>, Scopes), RpcError> {
    let scopes = bearer_scopes(endpoint, bearer)?;
    let socket = ticketed_socket(endpoint, ("Authorization", format!("Bearer {bearer}")))?;
    Ok((socket, scopes))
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
    let socket = ticketed_socket(&Endpoint::from_address(server), ("Cookie", cookie))?;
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

    #[test]
    fn an_endpoint_keeps_the_origin_the_user_typed_and_refuses_what_it_cannot_speak() {
        let local = Endpoint::parse("http://127.0.0.1:3773/pair#token=ABC").unwrap();
        assert_eq!(local.origin(), "http://127.0.0.1:3773");
        assert_eq!(local.address(), "127.0.0.1:3773".parse().unwrap());
        let tls = Endpoint::parse("https://example.test").unwrap_err();
        assert!(tls.message().contains("plain http"), "{tls:?}");
        assert!(Endpoint::parse("127.0.0.1:3773").is_err());
        assert!(Endpoint::parse("http://").is_err());
        assert!(Endpoint::parse("http://127.0.0.1:0").is_err());
        let v6 = Endpoint::parse("http://[::1]:4000").unwrap();
        assert_eq!(v6.origin(), "http://[::1]:4000");
        assert_eq!(v6.address(), "[::1]:4000".parse().unwrap());
    }

    #[test]
    fn form_values_are_percent_encoded() {
        assert_eq!(encode_form("urn:t3:a b/c~"), "urn%3At3%3Aa%20b%2Fc~");
    }

    #[test]
    fn refusals_carry_the_server_s_reason() {
        assert_eq!(
            refusal(401, r#"{"reason":"invalid_credential"}"#),
            RpcError::Unauthorized("invalid_credential".into())
        );
        assert_eq!(
            refusal(400, r#"{"error_description":"scope_not_granted"}"#),
            RpcError::Unauthorized("scope_not_granted".into())
        );
        assert!(matches!(refusal(502, ""), RpcError::Transport(_)));
    }
}

#[test]
fn only_literal_loopback_origins_use_direct_local_http() {
    for local in ["http://127.0.0.1:43831", "http://[::1]:80", "http://localhost:3773"] {
        assert!(local_origin(local));
    }
    for remote in ["http://localhost.example:80", "http://127.0.0.1:80@host:80", "http://10.1.2.3:80"] {
        assert!(!local_origin(remote));
    }
}
