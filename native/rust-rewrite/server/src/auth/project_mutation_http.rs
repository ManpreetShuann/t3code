//! Pinned project create/update HTTP adapter for the existing workspace-service owner.
//! The workspace service owns the catalog and command receipts; this module owns no state.
use std::time::Instant;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::Response,
    routing::post,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::services::{
    ServiceContext,
    workspace::{HttpProjectMutationError, http_project_mutation},
};

const PATH: &str = "/api/projects/mutate";
const MAX_BODY: usize = 256 * 1024;
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, post(mutate).layer(DefaultBodyLimit::max(MAX_BODY)))
}

fn authorize(auth: &BrowserAuth, headers: &HeaderMap) -> Result<ServiceContext, Box<Response>> {
    // The enabled lane is local-owner cookie authentication only. An explicit
    // unsupported credential must never fall through to an ambient cookie.
    if !auth.local_request(headers)
        || match unique_header(headers, header::ORIGIN) {
            Some(Some(origin)) => origin != auth.shared.origin,
            Some(None) => unique_header(headers, FETCH_SITE) != Some(Some("same-origin")),
            None => true,
        }
    {
        return Err(Box::new(no_store(StatusCode::FORBIDDEN)));
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return Err(Box::new(denied()));
    }
    let lane = auth
        .workspace_services
        .as_ref()
        .ok_or_else(|| Box::new(no_store(StatusCode::NOT_FOUND)))?;
    let state = auth
        .shared
        .state
        .lock()
        .map_err(|_| Box::new(mutation_failure(HttpProjectMutationError::Internal)))?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .filter(|session| session.workspace_services)
        .ok_or_else(|| Box::new(denied()))?;
    Ok(lane.context(session.response().permissions))
}

async fn mutate(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    input: Result<Json<Value>, JsonRejection>,
) -> Response {
    let context = match authorize(&auth, &headers) {
        Ok(context) => context,
        Err(response) => return *response,
    };
    let Ok(Json(payload)) = input else {
        return mutation_failure(HttpProjectMutationError::InvalidCommand);
    };
    match http_project_mutation(&context, &payload).await {
        Ok(project) => no_store(Json(project)),
        Err(error) => mutation_failure(error),
    }
}

fn mutation_failure(error: HttpProjectMutationError) -> Response {
    let trace_id = Uuid::new_v4().to_string();
    let (status, payload) = match error {
        HttpProjectMutationError::InvalidCommand => (
            StatusCode::BAD_REQUEST,
            json!({
                "_tag": "EnvironmentRequestInvalidError", "code":"invalid_request",
                "reason":"invalid_command", "traceId": trace_id,
            }),
        ),
        HttpProjectMutationError::MissingScope(scope) => (
            StatusCode::FORBIDDEN,
            json!({
                "_tag": "EnvironmentScopeRequiredError", "code":"insufficient_scope",
                "requiredScope": scope, "requiredPermission": scope, "traceId": trace_id,
            }),
        ),
        HttpProjectMutationError::DeleteUnavailable => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({
                "_tag": "EnvironmentInternalError", "code":"internal_error",
                "reason":"project_mutation_failed", "traceId": trace_id,
                "detail":"Project deletion is unavailable on this server.",
            }),
        ),
        HttpProjectMutationError::Internal => (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({
                "_tag": "EnvironmentInternalError", "code":"internal_error",
                "reason":"project_mutation_failed", "traceId": trace_id,
            }),
        ),
    };
    no_store((status, Json(payload)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{Dispatch, Lane, workspace};
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use std::path::PathBuf;
    use tower::ServiceExt;

    async fn request(
        router: &Router,
        path: &str,
        origin: &str,
        cookie: Option<&str>,
        value: Value,
    ) -> Response {
        let mut request = Request::post(path)
            .header(header::HOST, "127.0.0.1:48157")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        router
            .clone()
            .oneshot(request.body(Body::from(value.to_string())).unwrap())
            .await
            .unwrap()
    }

    async fn body(response: Response, status: StatusCode) -> Value {
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        serde_json::from_slice(&to_bytes(response.into_body(), MAX_BODY).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn project_http_and_rpc_share_real_mutations_and_command_receipts() {
        const ORIGIN: &str = "http://127.0.0.1:48157";
        let folder = tempfile::tempdir().unwrap();
        let state_dir = folder.path().join("state");
        let root = folder.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let auth = BrowserAuth::new(
            "127.0.0.1:48157".parse().unwrap(),
            Uuid::new_v4(),
            Some(&nonce),
        )
        .unwrap()
        .with_workspace_services(Lane {
            state_dir: state_dir.clone(),
            workspace_root: root.clone(),
        })
        .unwrap();
        let router = super::super::routes(auth);
        let create = json!({
            "type":"project.create","commandId":"http-create","projectId":"project-a",
            "title":"Project A","workspaceRoot":root,
        });
        assert_eq!(
            request(&router, PATH, ORIGIN, None, create.clone())
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let bootstrap = request(
            &router,
            t3_native_protocol::AUTH_BROWSER_SESSION_PATH,
            ORIGIN,
            None,
            json!({"credential": nonce}),
        )
        .await;
        assert_eq!(bootstrap.status(), StatusCode::OK);
        let cookie = bootstrap.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert_eq!(
            request(
                &router,
                PATH,
                "https://foreign.invalid",
                Some(cookie),
                create.clone()
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            body(
                request(&router, PATH, ORIGIN, Some(cookie), create).await,
                StatusCode::OK
            )
            .await["title"],
            "Project A"
        );

        // An HTTP mutation updates the exact row originally created, and the
        // WebSocket service replays that command ID without applying new fields.
        let mut update = json!({"type":"project.update","commandId":"http-update","projectId":"project-a","title":"HTTP title"});
        assert_eq!(
            body(
                request(&router, PATH, ORIGIN, Some(cookie), update.clone()).await,
                StatusCode::OK
            )
            .await["title"],
            "HTTP title"
        );
        update["title"] = json!("Must not be applied by replay");
        let context = Lane {
            state_dir,
            workspace_root: root,
        }
        .context(&["orchestration:operate"]);
        let Some(Dispatch::Success(project)) =
            workspace::dispatch(&context, "projects.mutate", &update).await
        else {
            panic!("expected the original successful receipt");
        };
        assert_eq!(project["title"], "HTTP title");
        assert_eq!(body(request(&router, PATH, ORIGIN, Some(cookie),
            json!({"type":"project.update","commandId":"missing","projectId":"missing","title":"Missing"}))
            .await, StatusCode::BAD_REQUEST).await["reason"], "invalid_command");
        assert_eq!(body(request(&router, PATH, ORIGIN, Some(cookie),
            json!({"type":"project.delete","commandId":"unsupported","projectId":"project-a"}))
            .await, StatusCode::INTERNAL_SERVER_ERROR).await["reason"], "project_mutation_failed");
    }

    #[tokio::test]
    async fn scripts_in_mutation_require_settings_scope_before_any_store_use() {
        let context = Lane {
            state_dir: PathBuf::new(),
            workspace_root: PathBuf::new(),
        }
        .context(&["orchestration:operate"]);
        let input = json!({"type":"project.update","commandId":"scoped","projectId":"project-a","scripts":[]});
        let Err(HttpProjectMutationError::MissingScope(scope)) =
            http_project_mutation(&context, &input).await
        else {
            panic!("expected settings scope denial");
        };
        assert_eq!(scope, "settings:write");
    }
}
