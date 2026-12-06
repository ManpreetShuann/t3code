//! The original's plain HTTP routes, the ones that are not WebSocket RPC.
//!
//! native/rust-rewrite/tools/http_route_inventory.py lists every route the
//! original registers against every route this server registers, and
//! tasks/RUST-SWARM-ROUTES.md holds that table and the reason each route still
//! missing is missing.
//!
//! Every route here authorizes the way the original does. The asset and
//! attachment-upload routes take a signed claim in the path and no session,
//! because the signature is minted for one resource with an expiry
//! (`assets.createUrl`, `attachments.createUploadUrl` on the services lane).
//! The OAuth discovery documents carry no auth middleware in the contract.
//! Nothing here reads a session cookie, so nothing here needs `BrowserAuth`.

pub mod assets;
pub mod attachment_upload;
pub mod mcp_app_html;
pub mod mcp_oauth;
pub mod mime;

use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};

/// `MAX_FILE_BYTES` in server_misc/attachments.rs: the largest upload a claim
/// can promise. The claim's own `sizeBytes` caps each request below this.
const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

/// `${ASSET_ROUTE_PREFIX}/*` and `${ATTACHMENT_UPLOAD_ROUTE_PREFIX}/*`, spelled
/// out so the route table reads as paths. The test below keeps them in step
/// with the prefixes the services lane mints into each signed URL.
const ASSET_ROUTE: &str = "/api/assets/{*suffix}";
const UPLOAD_ROUTE: &str = "/api/attachments/upload/{*token}";

#[derive(Clone)]
pub struct HttpRoutes {
    /// The original's state directory, which holds `attachments/` and the
    /// signing key under `secrets/`.
    pub state_dir: PathBuf,
}

/// `Date.now()`, which every claim's `expiresAt` is compared against.
fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or(0)
}

/// The routes a server with a state directory serves beside its RPC lane.
pub fn routes(state_dir: PathBuf) -> Router {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(mcp_oauth::protected_resource),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(mcp_oauth::protected_resource),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(mcp_oauth::authorization_server),
        )
        .route(ASSET_ROUTE, get(assets::get))
        .route(
            UPLOAD_ROUTE,
            post(attachment_upload::post).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .with_state(HttpRoutes { state_dir })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::server_misc::{
        assets::ASSET_ROUTE_PREFIX, attachments::UPLOAD_ROUTE_PREFIX,
    };

    #[test]
    fn each_signed_url_route_covers_the_prefix_its_claims_are_minted_with() {
        assert_eq!(ASSET_ROUTE, format!("{ASSET_ROUTE_PREFIX}/{{*suffix}}"));
        assert_eq!(UPLOAD_ROUTE, format!("{UPLOAD_ROUTE_PREFIX}/{{*token}}"));
    }
}
