//! Dedicated loopback API for local custom ACP drafts. Drafts are disabled
//! permanently here: no credentials, registry selection or runtime execution.
//! The separate reference index is read-only and does not contact a registry.

#[path = "project_acp_drafts/availability.rs"]
mod availability;
#[path = "project_acp_drafts/registry.rs"]
mod registry;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, ORIGIN},
    },
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use super::{
    BrowserAuth,
    acp_fixture::{Failure, RenameDraft, auth_error, invalid_body, record},
    authenticated_session, no_store, unique_header,
};
use crate::{
    acp_instance_draft::{AcpInstanceDraft, DraftSelection},
    acp_instance_store::{AcpInstanceStore, RenameDraftResult, StoreError},
};

const PATH: &str = "/api/native-projects/acp-drafts";
const RENAME_PATH: &str = "/api/native-projects/acp-drafts/rename";
const COMMAND_PATH: &str = "/api/native-projects/acp-drafts/command";
const REMOVE_PATH: &str = "/api/native-projects/acp-drafts/remove";
const REGISTRY_PATH: &str = "/api/native-projects/acp-drafts/registry";
const BODY_LIMIT: usize = 8192;
const BODY_TIME: Duration = Duration::from_secs(3);
const MAX_REQUESTS: usize = 4;

pub(super) fn routes(enable_availability: bool) -> Router<BrowserAuth> {
    let router = Router::new()
        .route(PATH, get(list).post(create))
        .route(RENAME_PATH, post(rename))
        .route(COMMAND_PATH, post(replace_command))
        .route(REMOVE_PATH, post(remove))
        .route(REGISTRY_PATH, get(registry::get));
    let router = if enable_availability {
        router.route(
            availability::PATH,
            get(availability::get).head(availability::refuse_head),
        )
    } else {
        router
    };
    router
        .layer(Extension(Arc::new(Semaphore::new(MAX_REQUESTS))))
        .layer(middleware::from_fn(no_cache))
}

async fn no_cache(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

fn authorized(
    auth: &BrowserAuth,
    headers: &HeaderMap,
) -> Result<Arc<AcpInstanceStore>, StatusCode> {
    authorized_scope(auth, headers).map(|(drafts, _)| drafts)
}

fn authorized_scope(
    auth: &BrowserAuth,
    headers: &HeaderMap,
) -> Result<(Arc<AcpInstanceStore>, Uuid), StatusCode> {
    if !auth.local_request(headers)
        || unique_header(headers, ORIGIN) != Some(Some(&auth.shared.origin))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let drafts = auth
        .project_acp_drafts
        .clone()
        .ok_or(StatusCode::NOT_FOUND)?;
    let state = auth
        .shared
        .state
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !session.project_metadata_write || !session.project_acp_drafts {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok((drafts, session.id))
}

struct Access {
    drafts: Arc<AcpInstanceStore>,
    _permit: OwnedSemaphorePermit,
}

type ApiResult<T> = Result<T, Box<Response>>;

fn request_access(
    auth: &BrowserAuth,
    slots: Arc<Semaphore>,
    request: &Request,
) -> ApiResult<Access> {
    let drafts =
        authorized(auth, request.headers()).map_err(|status| Box::new(auth_error(status)))?;
    if request.uri().query().is_some() {
        return Err(Box::new(bad_body(StatusCode::BAD_REQUEST)));
    }
    let _permit = slots
        .try_acquire_owned()
        .map_err(|_| Box::new(Failure::Store(StoreError::Storage).response()))?;
    Ok(Access { drafts, _permit })
}

fn bad_body(status: StatusCode) -> Response {
    no_store((status, Json(json!({"code": "invalid_draft"}))))
}

async fn mutation<T: DeserializeOwned>(
    auth: &BrowserAuth,
    slots: Arc<Semaphore>,
    mut request: Request,
) -> ApiResult<(Access, T)> {
    let access = request_access(auth, slots, &request)?;
    let headers = request.headers().clone();
    DefaultBodyLimit::max(BODY_LIMIT).apply(&mut request);
    let input = match tokio::time::timeout(BODY_TIME, Json::<T>::from_request(request, &())).await {
        Ok(Ok(Json(input))) => input,
        Ok(Err(error)) => return Err(Box::new(invalid_body(error))),
        Err(_) => return Err(Box::new(bad_body(StatusCode::REQUEST_TIMEOUT))),
    };
    // A slow body must not allow an expired session to mutate drafts.
    authorized(auth, &headers).map_err(|status| Box::new(auth_error(status)))?;
    Ok((access, input))
}

async fn with_store<T: Send + 'static>(
    access: Access,
    operation: impl FnOnce(&AcpInstanceStore) -> Result<T, Failure> + Send + 'static,
    response: impl FnOnce(T) -> Response,
) -> Response {
    match tokio::task::spawn_blocking(move || {
        // Keep the request slot until the transaction ends even if HTTP disconnects.
        let _permit = access._permit;
        operation(&access.drafts)
    })
    .await
    {
        Ok(Ok(result)) => response(result),
        Ok(Err(error)) => error.response(),
        Err(_) => Failure::Store(StoreError::Storage).response(),
    }
}

async fn list(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    let access = match request_access(&auth, slots, &request) {
        Ok(access) => access,
        Err(error) => return *error,
    };
    with_store(
        access,
        |drafts| drafts.list().map_err(Failure::Store),
        |values| {
            no_store(Json(
                json!({"drafts": values.into_iter().map(record).collect::<Vec<_>>() }),
            ))
        },
    )
    .await
}

async fn create(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    let (access, draft) = match mutation::<AcpInstanceDraft>(&auth, slots, request).await {
        Ok(result) => result,
        Err(error) => return *error,
    };
    if !matches!(&draft.selection, DraftSelection::Local { .. }) {
        return bad_body(StatusCode::BAD_REQUEST);
    }
    with_store(
        access,
        move |drafts| {
            let known = drafts.ids().map_err(Failure::Store)?;
            let create = draft.prepare(&known).map_err(Failure::Draft)?;
            let instance_id = create.instance_id.clone();
            drafts.create(create).map_err(Failure::Store)?;
            Ok(instance_id)
        },
        |instance_id| {
            no_store((
                StatusCode::CREATED,
                Json(json!({"instanceId":instance_id, "enabled":false})),
            ))
        },
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveDraft {
    instance_id: String,
    expected_revision: String,
}

fn edit_result(value: RenameDraftResult) -> Response {
    no_store(match value {
        RenameDraftResult::Renamed => StatusCode::NO_CONTENT,
        RenameDraftResult::Missing => StatusCode::NOT_FOUND,
        RenameDraftResult::Conflict => StatusCode::CONFLICT,
    })
}

async fn rename(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    let (access, input) = match mutation::<RenameDraft>(&auth, slots, request).await {
        Ok(result) => result,
        Err(error) => return *error,
    };
    with_store(
        access,
        move |drafts| {
            drafts
                .rename_disabled_draft(
                    &input.instance_id,
                    &input.expected_revision,
                    input.display_name.as_deref(),
                )
                .map_err(Failure::Store)
        },
        edit_result,
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceCommand {
    instance_id: String,
    expected_revision: String,
    command_path: String,
    command_args: Vec<String>,
}

async fn replace_command(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    let (access, input) = match mutation::<ReplaceCommand>(&auth, slots, request).await {
        Ok(result) => result,
        Err(error) => return *error,
    };
    with_store(
        access,
        move |drafts| {
            drafts
                .replace_disabled_local_command(
                    &input.instance_id,
                    &input.expected_revision,
                    &input.command_path,
                    &input.command_args,
                )
                .map_err(Failure::Store)
        },
        edit_result,
    )
    .await
}

async fn remove(
    State(auth): State<BrowserAuth>,
    Extension(slots): Extension<Arc<Semaphore>>,
    request: Request,
) -> Response {
    let (access, input) = match mutation::<RemoveDraft>(&auth, slots, request).await {
        Ok(result) => result,
        Err(error) => return *error,
    };
    with_store(
        access,
        move |drafts| {
            drafts
                .remove_disabled_draft_revision(&input.instance_id, &input.expected_revision)
                .map_err(Failure::Store)
        },
        edit_result,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_command_requires_exact_shape_and_keeps_arguments_literal() {
        let body = serde_json::json!({
            "instanceId": "draft",
            "expectedRevision": "revision",
            "commandPath": "/unused/generated-agent",
            "commandArgs": ["", "--example", "  café  ", "--example"]
        });
        let input: ReplaceCommand = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(input.instance_id, "draft");
        assert_eq!(input.expected_revision, "revision");
        assert_eq!(input.command_path, "/unused/generated-agent");
        assert_eq!(
            input.command_args,
            ["", "--example", "  café  ", "--example"]
        );

        for field in [
            "instanceId",
            "expectedRevision",
            "commandPath",
            "commandArgs",
        ] {
            let mut missing = body.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<ReplaceCommand>(missing).is_err());
            let mut null = body.clone();
            null[field] = serde_json::Value::Null;
            assert!(serde_json::from_value::<ReplaceCommand>(null).is_err());
        }
        for field in ["enabled", "source", "displayName", "env", "command_args"] {
            let mut unrelated = body.clone();
            unrelated[field] = serde_json::json!(true);
            assert!(serde_json::from_value::<ReplaceCommand>(unrelated).is_err());
        }
        let duplicate = r#"{"instanceId":"draft","expectedRevision":"revision","commandPath":"/first","commandPath":"/second","commandArgs":[]}"#;
        assert!(serde_json::from_str::<ReplaceCommand>(duplicate).is_err());
    }

    #[test]
    fn remove_requires_exact_shape_and_explicit_revision() {
        for invalid in [
            r#"{"instanceId":"draft"}"#,
            r#"{"expectedRevision":"revision"}"#,
            r#"{"instanceId":"draft","expectedRevision":"revision","enabled":true}"#,
            r#"{"instanceId":"draft","expectedRevision":"revision","expectedRevision":"other"}"#,
        ] {
            assert!(serde_json::from_str::<RemoveDraft>(invalid).is_err());
        }
        let input: RemoveDraft =
            serde_json::from_str(r#"{"instanceId":"draft","expectedRevision":"revision"}"#)
                .unwrap();
        assert_eq!(input.instance_id, "draft");
        assert_eq!(input.expected_revision, "revision");
    }
}
