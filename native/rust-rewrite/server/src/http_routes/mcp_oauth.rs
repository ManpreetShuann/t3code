//! The three OAuth discovery documents of the `mcpOAuth` group, as
//! apps/server/src/auth/McpOAuth.ts builds them and
//! apps/server/src/auth/mcpOAuthHttp.ts serves them. They carry no auth
//! middleware in the contract, so they answer every caller, as in the
//! original.
//!
//! The documents describe the group's own endpoints. Registration, approval
//! and token exchange are not served yet (see tasks/RUST-SWARM-ROUTES.md), so
//! a client that discovers this environment reads the original's addresses and
//! finds those endpoints missing, rather than finding no metadata at all.

use axum::{
    Json,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// `MCP_OAUTH_SCOPES`.
const SCOPES: [&str; 2] = ["orchestration:read", "orchestration:operate"];

/// `requestUrls`: the request's own origin, with `X-Forwarded-Proto: https`
/// honored for a TLS-terminating proxy, and the original's fallback for a
/// request with no usable authority.
fn origin(headers: &HeaderMap) -> String {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty());
    let Some(host) = host else {
        return "http://localhost".to_owned();
    };
    let https = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        == Some("https");
    format!("{}://{host}", if https { "https" } else { "http" })
}

pub async fn protected_resource(headers: HeaderMap) -> Response<axum::body::Body> {
    let origin = origin(&headers);
    Json(json!({
        "resource": format!("{origin}/mcp"),
        "authorization_servers": [origin],
        "scopes_supported": SCOPES,
        "bearer_methods_supported": ["header"],
        "resource_name": "T3 Code",
    }))
    .into_response()
}

pub async fn authorization_server(headers: HeaderMap) -> Response<axum::body::Body> {
    let origin = origin(&headers);
    Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/mcp/authorize"),
        "token_endpoint": format!("{origin}/oauth/mcp/token"),
        "registration_endpoint": format!("{origin}/oauth/mcp/register"),
        "revocation_endpoint": format!("{origin}/oauth/mcp/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": SCOPES,
        "authorization_response_iss_parameter_supported": true,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_origin_follows_the_host_and_the_forwarded_scheme() {
        let header = |name: &'static str, value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            headers
        };
        assert_eq!(
            origin(&header("host", "127.0.0.1:43831")),
            "http://127.0.0.1:43831"
        );
        let mut forwarded = header("host", "t3.example");
        forwarded.insert("x-forwarded-proto", "https".parse().unwrap());
        assert_eq!(origin(&forwarded), "https://t3.example");
        assert_eq!(origin(&HeaderMap::new()), "http://localhost");
        assert_eq!(origin(&header("host", "")), "http://localhost");
    }
}
