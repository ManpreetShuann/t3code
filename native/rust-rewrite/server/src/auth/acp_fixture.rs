//! Private loopback fixture API, not the original server settings contract.
use std::{io, sync::Arc, time::Instant};

use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header::ORIGIN},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::{
    acp_instance_draft::{AcpInstanceDraft, DraftError},
    acp_instance_store::{AcpInstanceStore, StoreError, StoredAcpInstance},
};

const PATH: &str = "/api/native-test/acp-drafts";
const REMOVE_PATH: &str = "/api/native-test/acp-drafts/remove";

pub(super) struct ScratchDrafts {
    store: AcpInstanceStore,
    _dir: TempDir,
}

impl ScratchDrafts {
    pub(super) fn new() -> io::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("t3-acp-drafts-")
            .tempdir()?;
        let store = AcpInstanceStore::open(&dir)
            .map_err(|_| io::Error::other("could not open the disposable ACP drafts store"))?;
        Ok(Self { store, _dir: dir })
    }
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(PATH, get(list).post(create))
        .route(REMOVE_PATH, post(remove))
}

fn authorized(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    write: bool,
) -> Result<Arc<ScratchDrafts>, StatusCode> {
    if !auth.local_request(headers)
        || (write && unique_header(headers, ORIGIN) != Some(Some(&auth.shared.origin)))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let drafts = auth.test_acp_drafts.clone().ok_or(StatusCode::NOT_FOUND)?;
    let state = auth
        .shared
        .state
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if (write && !session.fixture_acp_write)
        || !session.response().scopes.contains(&"orchestration:read")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(drafts)
}

fn auth_error(status: StatusCode) -> Response {
    if status == StatusCode::UNAUTHORIZED {
        return denied();
    }
    no_store(status)
}

fn record(value: StoredAcpInstance) -> Value {
    json!({
        "instanceId": value.instance_id,
        "displayName": value.display_name,
        "source": value.source,
        "enabled": value.enabled,
    })
}

#[derive(Debug)]
enum Failure {
    Store(StoreError),
    Draft(DraftError),
}

impl Failure {
    fn response(self) -> Response {
        let (status, code) = match self {
            Self::Store(StoreError::Collision) | Self::Draft(DraftError::InstanceIdExists) => {
                (StatusCode::CONFLICT, "instance_id_exists")
            }
            Self::Store(StoreError::Limit) => (StatusCode::CONFLICT, "draft_limit"),
            Self::Store(StoreError::InvalidDraft) | Self::Draft(_) => {
                (StatusCode::BAD_REQUEST, "invalid_draft")
            }
            Self::Store(StoreError::Storage) => {
                (StatusCode::SERVICE_UNAVAILABLE, "store_unavailable")
            }
        };
        no_store((status, Json(json!({"code": code}))))
    }
}

fn invalid_body(error: JsonRejection) -> Response {
    let status = if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::BAD_REQUEST
    };
    no_store((status, Json(json!({"code": "invalid_draft"}))))
}

async fn list(State(auth): State<BrowserAuth>, headers: HeaderMap) -> Response {
    let drafts = match authorized(&auth, &headers, false) {
        Ok(drafts) => drafts,
        Err(status) => return auth_error(status),
    };
    match tokio::task::spawn_blocking(move || drafts.store.list()).await {
        Ok(Ok(values)) => no_store(Json(json!({
            "drafts": values.into_iter().map(record).collect::<Vec<_>>(),
        }))),
        Ok(Err(error)) => Failure::Store(error).response(),
        Err(_) => Failure::Store(StoreError::Storage).response(),
    }
}

async fn create(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    value: Result<Json<AcpInstanceDraft>, JsonRejection>,
) -> Response {
    let drafts = match authorized(&auth, &headers, true) {
        Ok(drafts) => drafts,
        Err(status) => return auth_error(status),
    };
    let Json(draft) = match value {
        Ok(draft) => draft,
        Err(error) => return invalid_body(error),
    };
    let result = tokio::task::spawn_blocking(move || {
        let known = drafts.store.ids().map_err(Failure::Store)?;
        let create = draft.prepare(&known).map_err(Failure::Draft)?;
        let instance_id = create.instance_id.clone();
        drafts.store.create(create).map_err(Failure::Store)?;
        Ok::<_, Failure>(instance_id)
    })
    .await;
    match result {
        Ok(Ok(instance_id)) => no_store((
            StatusCode::CREATED,
            Json(json!({"instanceId": instance_id, "enabled": false})),
        )),
        Ok(Err(failure)) => failure.response(),
        Err(_) => Failure::Store(StoreError::Storage).response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveDraft {
    instance_id: String,
}

async fn remove(
    State(auth): State<BrowserAuth>,
    headers: HeaderMap,
    value: Result<Json<RemoveDraft>, JsonRejection>,
) -> Response {
    let drafts = match authorized(&auth, &headers, true) {
        Ok(drafts) => drafts,
        Err(status) => return auth_error(status),
    };
    let Json(request) = match value {
        Ok(request) => request,
        Err(error) => return invalid_body(error),
    };
    match tokio::task::spawn_blocking(move || {
        drafts.store.remove_disabled_draft(&request.instance_id)
    })
    .await
    {
        Ok(Ok(true)) => no_store(StatusCode::NO_CONTENT),
        Ok(Ok(false)) => no_store(StatusCode::NOT_FOUND),
        Ok(Err(error)) => Failure::Store(error).response(),
        Err(_) => Failure::Store(StoreError::Storage).response(),
    }
}
