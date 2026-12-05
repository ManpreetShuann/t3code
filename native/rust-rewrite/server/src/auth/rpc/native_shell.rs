//! Separately activated, same-origin compatibility for a complete project-only
//! snapshot of app-linked workspaces. Never infer or drop missing metadata.

use std::{sync::Arc, time::Instant};

use axum::{
    Json,
    http::{HeaderMap, HeaderName, Method, StatusCode, Uri, header},
    response::Response,
};
use serde::Serialize;
use serde_json::json;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::incompatible;
use crate::{
    auth::{BrowserAuth, authenticated_session, denied, no_store, unique_header},
    native_project_store::ProjectStore,
};

const MAX_READS: usize = 4;
const MAX_RESPONSE_BYTES: usize = 128 * 1024;

pub(crate) struct Lane {
    store: Arc<ProjectStore>,
    reads: Arc<Semaphore>,
}

impl Lane {
    pub(crate) fn new(store: Arc<ProjectStore>) -> Self {
        Self {
            store,
            reads: Arc::new(Semaphore::new(MAX_READS)),
        }
    }

    pub(super) async fn read(
        &self,
        auth: &BrowserAuth,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
    ) -> Response {
        // Axum ordinarily executes GET for HEAD too. Only the explicit GET
        // can materialize linked roots, even if its body would be discarded.
        if method != Method::GET {
            return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
        }
        if !auth.local_request(headers)
            || unique_header(headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
        {
            return no_store(StatusCode::FORBIDDEN);
        }
        let expiry = {
            let Ok(state) = auth.shared.state.lock() else {
                return no_store(StatusCode::SERVICE_UNAVAILABLE);
            };
            let Some(session) =
                authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
            else {
                return denied();
            };
            if !session.project_metadata_write {
                return no_store(StatusCode::FORBIDDEN);
            }
            session.deadline
        };
        if unique_header(
            headers,
            HeaderName::from_static("x-t3-orchestration-protocol"),
        ) != Some(Some("2"))
        {
            return incompatible();
        }
        // Never claim resume/omission support or drop unseen rows.
        if uri.query().is_some() {
            return no_store(StatusCode::BAD_REQUEST);
        }
        let Ok(permit) = self.reads.clone().try_acquire_owned() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        let store = self.store.clone();
        let response = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if Instant::now() >= expiry {
                return None;
            }
            let snapshot = store.project_only_shell_snapshot().ok()?;
            bounded_json(&snapshot)
        })
        .await;
        // A result queued around session expiry cannot disclose paths after
        // the authentication window has ended.
        if Instant::now() >= expiry {
            return denied();
        }
        match response {
            Ok(Some(bytes)) => no_store(([(header::CONTENT_TYPE, "application/json")], bytes)),
            _ => unavailable(),
        }
    }
}

fn bounded_json(value: &impl Serialize) -> Option<Vec<u8>> {
    let bytes = serde_json::to_vec(value).ok()?;
    (bytes.len() <= MAX_RESPONSE_BYTES).then_some(bytes)
}

fn unavailable() -> Response {
    // Stay within the pinned endpoint's error union. No details that could
    // distinguish a missing path from another unsupported snapshot state.
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag": "EnvironmentInternalError",
            "code": "internal_error",
            "reason": "orchestration_snapshot_failed",
            "traceId": Uuid::new_v4().to_string(),
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_oversize_json_instead_of_returning_a_partial_snapshot() {
        let full = "x".repeat(MAX_RESPONSE_BYTES - 2);
        assert_eq!(bounded_json(&full).unwrap().len(), MAX_RESPONSE_BYTES);
        assert!(bounded_json(&(full + "x")).is_none());
    }
}
