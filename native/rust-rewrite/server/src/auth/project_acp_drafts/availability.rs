//! Read-only status for the exact revision of an inert local ACP draft.
//! An executable, account, host or installed-provider probe is never performed.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
};
use serde::Serialize;
use tokio::sync::Semaphore;

use super::{BODY_TIME, BrowserAuth, Failure, auth_error, authorized_scope, bad_body, no_store};
use crate::acp_instance_store::{ProjectDraftAvailability, StoreError, valid_id, valid_revision};

pub(super) const PATH: &str =
    "/api/native-projects/acp-drafts/{instance_id}/{revision}/availability";

pub(super) async fn refuse_head() -> Response {
    no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftAvailability {
    instance_id: String,
    revision: String,
    state: &'static str,
}

/// Check the actual wire path rather than percent-decoding aliases of the
/// stored identity. Malformed paths never acquire a blocking read slot.
fn exact_path(path: &str) -> Option<(&str, &str)> {
    let mut segments = path
        .strip_prefix(super::PATH)?
        .strip_prefix('/')?
        .split('/');
    let instance_id = segments.next()?;
    let revision = segments.next()?;
    if segments.next() != Some("availability")
        || segments.next().is_some()
        || !valid_id(instance_id)
        || !valid_revision(revision)
    {
        return None;
    }
    Some((instance_id, revision))
}

pub(super) async fn get(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let headers = &parts.headers;
    let (drafts, owner) = match authorized_scope(&auth, headers) {
        Ok(scope) => scope,
        Err(status) => return auth_error(status),
    };
    if parts.uri.query().is_some() {
        return bad_body(StatusCode::BAD_REQUEST);
    }
    let Some((instance_id, revision)) = exact_path(parts.uri.path()) else {
        return bad_body(StatusCode::BAD_REQUEST);
    };
    let Ok(permit) = slots.try_acquire_owned() else {
        return Failure::Store(StoreError::Storage).response();
    };
    let instance_id = instance_id.to_owned();
    let revision = revision.to_owned();
    let read = {
        let (drafts, instance_id, revision) =
            (drafts.clone(), instance_id.clone(), revision.clone());
        tokio::task::spawn_blocking(move || {
            // Timing out the HTTP response does not release the slot early.
            let _permit = permit;
            drafts.project_draft_availability(&instance_id, &revision)
        })
    };
    let result = tokio::time::timeout(BODY_TIME, read).await;

    // Reuse the exact headers and compare the session and store to the ones
    // initially authorized, before exposing any observation from the read.
    match authorized_scope(&auth, headers) {
        Ok((current, current_owner))
            if current_owner == owner && Arc::ptr_eq(&current, &drafts) => {}
        Ok(_) => return auth_error(StatusCode::UNAUTHORIZED),
        Err(status) => return auth_error(status),
    }
    let (status, state) = match result {
        Ok(Ok(Ok(ProjectDraftAvailability::Disabled))) => (StatusCode::OK, "disabled"),
        Ok(Ok(Ok(ProjectDraftAvailability::Missing))) => (StatusCode::NOT_FOUND, "missing"),
        Ok(Ok(Ok(ProjectDraftAvailability::Stale))) => (StatusCode::CONFLICT, "stale"),
        Ok(Ok(Err(error))) => return Failure::Store(error).response(),
        Ok(Err(_)) => return Failure::Store(StoreError::Storage).response(),
        Err(_) => return no_store(StatusCode::REQUEST_TIMEOUT),
    };
    no_store((
        status,
        Json(DraftAvailability {
            instance_id,
            revision,
            state,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_canonical_raw_identity_paths_are_accepted() {
        const REVISION: &str = "a4857ff8-26c0-4661-acd0-e35597145716";
        let checked =
            |suffix: &str| exact_path(&format!("{}/{suffix}", super::super::PATH)).is_some();
        let upper = REVISION.to_ascii_uppercase();
        assert!(checked(&format!("Local_X-1/{REVISION}/availability")));
        for bad in [
            format!("%4cocal_X-1/{REVISION}/availability"),
            format!("-invalid/{REVISION}/availability"),
            format!("Local_X-1/{upper}/availability"),
            format!("Local_X-1/{REVISION}/availability/"),
            format!("Local_X-1/{REVISION}/%61vailability"),
            format!("Local_X-1/{REVISION}/extra/availability"),
        ] {
            assert!(!checked(&bad), "noncanonical identity accepted: {bad}");
        }
    }
}
