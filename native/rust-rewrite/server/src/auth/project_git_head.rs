//! Explicitly linked Git HEAD's branch label only. Never returns ref targets,
//! hashes, repository paths or raw file data, and never launches Git.

use std::{sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use serde::Serialize;
use serde_json::json;
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{BrowserAuth, Failure, access, authorized, no_store, project_run_owner};
use crate::linked_git_index::{LinkedIndexError, read_linked_git_head};

const PATH: &str = "/api/native-projects/projects/{project_id}/git-head";
const TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(branch))
}

#[derive(Serialize)]
struct Branch {
    branch: Option<String>,
}

fn project_id(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn same_session(auth: &BrowserAuth, headers: &HeaderMap, owner: Uuid) -> Result<(), Failure> {
    authorized(auth, headers, true)?;
    if project_run_owner(auth, headers)? != owner {
        return Err(Failure::Unauthorized);
    }
    Ok(())
}

async fn branch(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Path(project): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        // HEAD would otherwise call the Axum GET fallback and read the file.
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    if !auth.project_git_head {
        return Failure::Disabled.response();
    }
    let (store, permit) = match access(&auth, &headers, &uri, true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    if !project_id(&project) {
        return Failure::Invalid.response();
    }
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let work = tokio::task::spawn_blocking(move || {
        // Timing out the response never cancels the blocking operation or
        // releases its quota before the operation actually exits.
        let _permit = permit;
        read_linked_git_head(&store, &project)
    });
    let response = match tokio::time::timeout(TIMEOUT, work).await {
        Ok(Ok(Ok(branch))) => no_store(Json(Branch { branch })),
        Ok(Ok(Err(LinkedIndexError::Unbound))) => no_store((
            StatusCode::NOT_FOUND,
            Json(json!({"code":"metadata_not_found"})),
        )),
        Ok(Ok(Err(_))) | Ok(Err(_)) => no_store((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code":"git_head_unavailable"})),
        )),
        Err(_) => return Failure::Timeout.response(),
    };
    // Do not return the branch after session expiry or rotation.
    match same_session(&auth, &headers, owner) {
        Ok(()) => response,
        Err(error) => error.response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_only_the_branch_or_explicit_null_and_matches_native_ids() {
        assert_eq!(
            serde_json::to_value(Branch { branch: None }).unwrap(),
            json!({"branch":null})
        );
        assert_eq!(
            serde_json::to_value(Branch {
                branch: Some("preview/topic".into())
            })
            .unwrap(),
            json!({"branch":"preview/topic"})
        );
        let id = "8af174af-8f7f-42fa-9fe7-fd369a565b1e";
        assert!(project_id(id));
        assert!(!project_id(&id.to_uppercase()));
        assert!(!project_id("00000000-0000-0000-0000-000000000000"));
        assert!(!project_id("../outside"));
    }
}
