//! Opt-in index inventory from one launch-approved, app-linked repository.
//! No file contents, command execution, Git output, roots, or absolute paths.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
    routing::get,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{BrowserAuth, Failure, access, no_store};
use crate::linked_git_index::{LinkedIndexError, read_linked_git_index};

const PATH: &str = "/api/native-projects/projects/{project_id}/git-index";
const MAX_ENTRIES: usize = 128;
const MAX_BYTES: usize = 32 * 1024;
const ENVELOPE_BYTES: usize = b"{\"entries\":[],\"truncated\":false}".len();

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(index))
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

async fn index(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    Path(project): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        // Axum's GET fallback normally services HEAD by executing the handler.
        // Only the explicitly supported method may open the approved index.
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [("allow", "GET")]));
    }
    if !auth.project_git_index {
        return Failure::Disabled.response();
    }
    // Use the same exact Host/Origin and authenticated native metadata
    // session as the app's project actions; the route itself is read-only.
    let (store, permit) = match access(&auth, &headers, &uri, true, slots) {
        Ok(access) => access,
        Err(error) => return error.response(),
    };
    if !canonical_uuid(&project) {
        return Failure::Invalid.response();
    }
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read_linked_git_index(&store, &project)
    })
    .await
    {
        Ok(Ok(inventory)) => no_store(Json(cap_response(
            inventory
                .entries
                .into_iter()
                .map(|entry| json!({"path":entry.path,"stage":entry.stage,"mode":entry.mode})),
            false,
        ))),
        Ok(Err(LinkedIndexError::Unbound)) => no_store((
            StatusCode::NOT_FOUND,
            Json(json!({"code":"metadata_not_found"})),
        )),
        Ok(Err(_)) | Err(_) => no_store((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code":"git_index_unavailable"})),
        )),
    }
}

fn cap_response(rows: impl IntoIterator<Item = Value>, mut truncated: bool) -> Value {
    let mut entries = Vec::new();
    let mut used = ENVELOPE_BYTES;
    for row in rows {
        let row_bytes = serde_json::to_vec(&row).map_or(MAX_BYTES, |bytes| bytes.len());
        let comma = usize::from(!entries.is_empty());
        if entries.len() >= MAX_ENTRIES
            || used.saturating_add(row_bytes).saturating_add(comma) > MAX_BYTES
        {
            truncated = true;
            break;
        }
        used += row_bytes + comma;
        entries.push(row);
    }
    json!({"entries":entries,"truncated":truncated})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(path: &str) -> Value {
        json!({"path":path,"stage":0,"mode":"100644"})
    }

    #[test]
    fn caps_count_and_exact_json_bytes_without_mutating_labels() {
        let response = cap_response((0..140).map(|i| row(&format!("source/{i}"))), false);
        assert_eq!(response["entries"].as_array().unwrap().len(), 128);
        assert_eq!(response["entries"][127]["path"], "source/127");
        assert_eq!(response["truncated"], true);

        let label = "paths/\u{0085}\"😃".repeat(100);
        let response = cap_response((0..128).map(|_| row(&label)), false);
        let count = response["entries"].as_array().unwrap().len();
        assert!((1..128).contains(&count));
        assert_eq!(response["entries"][0]["path"], label);
        assert_eq!(response["truncated"], true);
        assert!(serde_json::to_vec(&response).unwrap().len() <= MAX_BYTES);

        assert_eq!(cap_response([row("first")], false)["truncated"], false);
        assert_eq!(cap_response([row("first")], true)["truncated"], true);
    }
}
