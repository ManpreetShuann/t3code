//! Narrow opt-in original-client read of the isolated Rust composer store.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, Uri},
    response::Response,
    routing::get,
};
use serde_json::json;
use uuid::{Uuid, Variant, Version};

use super::{BrowserAuth, denied, no_store, project_metadata::authorize_generated, unique_header};
use crate::services::orch_engine::project_preview::PreviewError;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(
        "/api/orchestration/threads/{thread_id}/bounded",
        get(bounded),
    )
}

async fn bounded(
    State(auth): State<BrowserAuth>,
    Path(thread_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if !auth.shared_project_history {
        return no_store(StatusCode::NOT_FOUND);
    }
    if method != Method::GET {
        return no_store(StatusCode::METHOD_NOT_ALLOWED);
    }
    let (generated, owner) = match authorize_generated(&auth, &headers) {
        Ok(session) => session,
        Err(error) => return error.response(),
    };
    if unique_header(
        &headers,
        HeaderName::from_static("x-t3-orchestration-protocol"),
    ) != Some(Some("2"))
    {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code": "orchestration_protocol_incompatible",
                "message": "Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion": 2,
            })),
        ));
    }
    let thread = Uuid::try_parse(&thread_id).ok().filter(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.hyphenated().to_string() == thread_id
    });
    let Some(thread) = thread.filter(|_| valid_query(uri.query())) else {
        return typed_error(
            StatusCode::BAD_REQUEST,
            "EnvironmentRequestInvalidError",
            "invalid_request",
            "invalid_thread_snapshot_request",
        );
    };
    let snapshot = generated.actor.original_bounded_history(thread).await;
    match authorize_generated(&auth, &headers) {
        Ok((_, active_owner)) if active_owner == owner => {}
        Ok(_) => return denied(),
        Err(error) => return error.response(),
    }
    match snapshot {
        Ok(Some(value)) => no_store(Json(value)),
        Ok(None) | Err(PreviewError::Invalid) => typed_error(
            StatusCode::NOT_FOUND,
            "EnvironmentResourceNotFoundError",
            "not_found",
            "thread_not_found",
        ),
        Err(_) => typed_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "EnvironmentInternalError",
            "internal_error",
            "orchestration_thread_bounded_snapshot_failed",
        ),
    }
}

fn typed_error(status: StatusCode, tag: &str, code: &str, reason: &str) -> Response {
    no_store((
        status,
        Json(json!({
            "_tag": tag, "code": code, "reason": reason, "traceId": Uuid::new_v4().to_string(),
        })),
    ))
}

// The pinned bounded loader offers all four options. They permit, but do
// not require, compact or deferred output. This fixture returns the full
// bounded projection and never pretends to honor an unknown query.
fn valid_query(query: Option<&str>) -> bool {
    let Some(query) = query else { return true };
    if query.is_empty() || query.len() > 96 {
        return false;
    }
    let mut seen = 0u8;
    for offer in query.split('&') {
        let bit = match offer {
            "compactTurnItems=1" => 1,
            "dedupeBodies=1" => 2,
            "compactIds=1" => 4,
            "deferWork=1" => 8,
            _ => return false,
        };
        if seen & bit != 0 {
            return false;
        }
        seen |= bit;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::valid_query;

    #[test]
    fn only_exact_pinned_transport_offers_are_allowed_once() {
        assert!(valid_query(None));
        assert!(valid_query(Some(
            "compactTurnItems=1&dedupeBodies=1&compactIds=1&deferWork=1",
        )));
        assert!(valid_query(Some("compactIds=1")));
        for bad in [
            "",
            "compactIds=0",
            "compactIds=1&compactIds=1",
            "deferWork=%31",
            "unknown=1",
            "compactIds=1&",
        ] {
            assert!(!valid_query(Some(bad)));
        }
    }
}
