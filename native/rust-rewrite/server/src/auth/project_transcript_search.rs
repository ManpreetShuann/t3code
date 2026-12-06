//! Search saved, completed synthetic turns only. This reader neither launches
//! a provider nor touches draft text, working files, or the original T3 data.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
    routing::post,
};
use serde::Deserialize;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{
    BrowserAuth, Failure, MAX_BODY_TIME, authorize_chat, authorized, no_store, project_run_owner,
};
use crate::native_project_store::{SearchTranscriptRequest, StoreError};

const PATH: &str = "/api/native-projects/search-transcript";
const BODY_LIMIT: usize = 1024;
const RESPONSE_LIMIT: usize = 48 * 1024;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, post(search))
}

/// An explicit archive toggle is required at the HTTP boundary, even if
/// an internal search caller defaults to excluding archived threads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchInput {
    query: String,
    include_archived: bool,
}

fn require_same_reader(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<(), Failure> {
    authorized(auth, headers, true)?;
    if project_run_owner(auth, headers)? != owner {
        return Err(Failure::Unauthorized);
    }
    Ok(())
}

async fn search(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    mut request: Request,
) -> Response {
    let (store, permit) = match authorize_chat(&auth, request.headers(), true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    if request.uri().query().is_some() {
        return Failure::Invalid.response();
    }
    let headers = request.headers().clone();
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let deadline = tokio::time::Instant::now() + MAX_BODY_TIME;
    DefaultBodyLimit::max(BODY_LIMIT).apply(&mut request);
    let input =
        match tokio::time::timeout_at(deadline, Json::<SearchInput>::from_request(request, &()))
            .await
        {
            Ok(Ok(Json(input))) => SearchTranscriptRequest {
                query: input.query,
                include_archived: input.include_archived,
            },
            Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return Failure::Oversize.response();
            }
            Ok(Err(_)) => return Failure::Invalid.response(),
            Err(_) => return Failure::Timeout.response(),
        };
    if let Err(error) = require_same_reader(&auth, &headers, owner) {
        return error.response();
    }
    if tokio::time::Instant::now() >= deadline {
        return Failure::Timeout.response();
    }
    let read = tokio::task::spawn_blocking(move || {
        // A timed-out HTTP wait does not cancel a running blocking read. Keep
        // the shared quota until both scanning and response preparation exit.
        let _permit = permit;
        let result = store.search_transcript(&input)?;
        let bytes = serde_json::to_vec(&result).map_err(|_| StoreError::Storage)?;
        // The engine bounds hits and snippets. Refuse a future oversized
        // representation rather than secretly clipping or returning partial rows.
        if bytes.len() > RESPONSE_LIMIT {
            return Err(StoreError::Storage);
        }
        Ok(no_store((
            [(header::CONTENT_TYPE, "application/json")],
            bytes,
        )))
    });
    let response = match tokio::time::timeout_at(deadline, read).await {
        Ok(Ok(Ok(response))) => response,
        Ok(Ok(Err(error))) => Failure::Store(error).response(),
        Ok(Err(_)) => Failure::Busy.response(),
        Err(_) => return Failure::Timeout.response(),
    };
    // A queued or slow read must not disclose snippets after session expiry
    // or to a replacement session. No raw search query reaches the URLs.
    match require_same_reader(&auth, &headers, owner) {
        Ok(()) => response,
        Err(error) => error.response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_wire_requires_explicit_archive_choice_and_never_accepts_extra_fields() {
        let literal: SearchInput =
            serde_json::from_str(r#"{"query":"  Café _% ","includeArchived":false}"#).unwrap();
        assert_eq!(literal.query, "  Café _% ");
        assert!(!literal.include_archived);
        for invalid in [
            r#"{"query":"draft"}"#,
            r#"{"includeArchived":false}"#,
            r#"{"query":"draft","includeArchived":null}"#,
            r#"{"query":"draft","includeArchived":"false"}"#,
            r#"{"query":"one","query":"two","includeArchived":true}"#,
            r#"{"query":"draft","includeArchived":false,"includeDraft":true}"#,
        ] {
            assert!(serde_json::from_str::<SearchInput>(invalid).is_err());
        }
    }
}
