//! Opt-in index inventory from one launch-approved, app-linked repository.
//! No file contents, command execution, Git output, roots, or absolute paths.

use std::{sync::Arc, time::Duration};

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

use super::{BrowserAuth, Failure, access, authorized, no_store, project_run_owner};
use crate::linked_git_index::{LinkedIndexError, read_linked_git_index};

const PATH: &str = "/api/native-projects/projects/{project_id}/git-index";
const MAX_ENTRIES: usize = 128;
const READ_TIMEOUT: Duration = Duration::from_secs(3);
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

fn require_same_reader(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    owner: Uuid,
) -> Result<(), Failure> {
    // Reuse the existing write-capable native metadata scope and exact
    // Host/Origin checks, even though this route performs no writes.
    authorized(auth, headers, true)?;
    if project_run_owner(auth, headers)? != owner {
        return Err(Failure::Unauthorized);
    }
    Ok(())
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
    let owner = match project_run_owner(&auth, &headers) {
        Ok(owner) => owner,
        Err(error) => return error.response(),
    };
    let read = tokio::task::spawn_blocking(move || {
        // A deadline only stops awaiting. Keep this permit for the actual
        // lifetime of filesystem and inventory work if it runs longer.
        let _permit = permit;
        read_linked_git_index(&store, &project).map(|inventory| {
            cap_response(
                inventory
                    .entries
                    .into_iter()
                    .map(|entry| json!({"path":entry.path,"stage":entry.stage,"mode":entry.mode})),
                false,
            )
        })
    });
    let response = match tokio::time::timeout(READ_TIMEOUT, read).await {
        Ok(Ok(Ok(inventory))) => no_store(Json(inventory)),
        Ok(Ok(Err(LinkedIndexError::Unbound))) => no_store((
            StatusCode::NOT_FOUND,
            Json(json!({"code":"metadata_not_found"})),
        )),
        Ok(Ok(Err(_))) | Ok(Err(_)) => no_store((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code":"git_index_unavailable"})),
        )),
        Err(_) => return Failure::Timeout.response(),
    };
    match require_same_reader(&auth, &headers, owner) {
        Ok(()) => response,
        Err(error) => error.response(),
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

    #[cfg(unix)]
    #[tokio::test]
    async fn result_release_requires_the_original_authorized_reader() {
        use crate::{auth::create_session, native_project_store::ProjectStore};
        use axum::http::{HeaderValue, header};
        use std::{os::unix::fs::PermissionsExt as _, time::Instant};
        use t3_native_protocol::BrowserSessionRequest;

        let state = tempfile::tempdir().unwrap();
        std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let nonce = "a".repeat(64);
        let address = "127.0.0.1:34850".parse().unwrap();
        let auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce))
            .unwrap()
            .with_project_metadata(ProjectStore::open(state.path()).unwrap())
            .unwrap()
            .with_project_git_index()
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:34850"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:34850"),
        );
        let login = create_session(
            State(auth.clone()),
            headers.clone(),
            Json(BrowserSessionRequest { credential: nonce }),
        )
        .await;
        let cookie = login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());

        let owner = project_run_owner(&auth, &headers).unwrap();
        assert!(require_same_reader(&auth, &headers, owner).is_ok());
        let mut bad = headers.clone();
        bad.append(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:34850"),
        );
        assert!(matches!(
            require_same_reader(&auth, &bad, owner),
            Err(Failure::Forbidden)
        ));
        let mut bad = headers.clone();
        bad.remove(header::COOKIE);
        assert!(matches!(
            require_same_reader(&auth, &bad, owner),
            Err(Failure::Unauthorized)
        ));

        auth.shared
            .state
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .id = Uuid::new_v4();
        assert!(matches!(
            require_same_reader(&auth, &headers, owner),
            Err(Failure::Unauthorized)
        ));
        auth.shared
            .state
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .id = owner;
        auth.shared
            .state
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        assert!(matches!(
            require_same_reader(&auth, &headers, owner),
            Err(Failure::Unauthorized)
        ));
    }
}
