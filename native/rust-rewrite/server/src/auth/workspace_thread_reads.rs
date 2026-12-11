//! Original HTTP reads backed only by the explicitly configured workspace owner.
//! This adapter never selects the generated startup or phased conversation stores.

use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{FromRequestParts, Path, Query, Request, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use serde_json::json;
use uuid::Uuid;

use super::thread_fixture::{HistoryError, HistoryQuery, history_page};
use super::{BrowserAuth, authenticated_session, denied, no_store, unique_header};
use crate::services::orchestration::workspace_thread_reads::{
    WorkspaceThreadReadError, WorkspaceThreadView, read_workspace_thread,
};

const PROTOCOL: HeaderName = HeaderName::from_static("x-t3-orchestration-protocol");
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const READ_SCOPE: &str = "orchestration:read";
const BODY_DEADLINE: Duration = Duration::from_secs(5);
const MAX_ID_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 1024;

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/orchestration/threads/{threadId}", get(detail))
        .route(
            "/api/orchestration/threads/{threadId}/transcript",
            get(transcript),
        )
        .route(
            "/api/orchestration/threads/{threadId}/history",
            get(history),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Owner {
    id: Uuid,
    expires: Instant,
}

fn authorize(auth: &BrowserAuth, headers: &HeaderMap) -> Result<Owner, Box<Response>> {
    let origin = unique_header(headers, header::ORIGIN);
    let fetch_site = unique_header(headers, FETCH_SITE);
    let same_origin = match (origin, fetch_site) {
        (Some(Some(origin)), Some(None | Some("same-origin"))) => origin == auth.shared.origin,
        (Some(None), Some(Some("same-origin"))) => true,
        _ => false,
    };
    if !auth.local_request(headers) || !same_origin {
        return Err(Box::new(no_store(StatusCode::FORBIDDEN)));
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return Err(Box::new(denied()));
    }
    let state = auth.shared.state.lock().map_err(|_| Box::new(storage()))?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .filter(|session| session.workspace_services)
        .ok_or_else(|| Box::new(denied()))?;
    if !session.response().scopes.contains(&READ_SCOPE) {
        return Err(Box::new(no_store((
            StatusCode::FORBIDDEN,
            Json(json!({
                "_tag":"EnvironmentScopeRequiredError",
                "code":"insufficient_scope",
                "requiredScope":READ_SCOPE,
                "requiredPermission":READ_SCOPE,
                "traceId":Uuid::new_v4().to_string(),
            })),
        ))));
    }
    Ok(Owner {
        id: session.id,
        expires: session.deadline,
    })
}

async fn detail(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(auth, request, WorkspaceThreadView::Detail, false).await
}

async fn transcript(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(auth, request, WorkspaceThreadView::Transcript, false).await
}

/// `threadHistoryPage`: a page of the thread's conversation before the cursor.
async fn history(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(auth, request, WorkspaceThreadView::Detail, true).await
}

async fn read(
    auth: BrowserAuth,
    request: Request,
    view: WorkspaceThreadView,
    paged: bool,
) -> Response {
    let Some(lane) = auth.workspace_services.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if request.method() != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    if request.uri().scheme().is_some() || request.uri().authority().is_some() {
        return no_store(StatusCode::FORBIDDEN);
    }
    let before = match authorize(&auth, request.headers()) {
        Ok(owner) => owner,
        Err(response) => return *response,
    };
    if unique_header(request.headers(), PROTOCOL) != Some(Some("2")) {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code":"orchestration_protocol_incompatible",
                "message":"Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion":2,
            })),
        ));
    }
    let page_query = if paged {
        match Query::<HistoryQuery>::try_from_uri(request.uri()) {
            Ok(Query(query)) => Some(query),
            Err(_) => return invalid_cursor(),
        }
    } else {
        None
    };
    if !paged && request.uri().query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    if request.uri().path().len() > MAX_PATH_BYTES {
        return missing();
    }
    let (mut parts, body) = request.into_parts();
    // The decoded segment is a bound SQL identity, never a filesystem path.
    // Reject delimiter/whitespace aliases rather than transforming the ID.
    let Ok(Path(id)) = Path::<String>::from_request_parts(&mut parts, &auth).await else {
        return missing();
    };
    if !allowed_id(&id) {
        return missing();
    }
    let deadline =
        tokio::time::Instant::from_std(before.expires.min(Instant::now() + BODY_DEADLINE));
    let empty = tokio::time::timeout_at(deadline, to_bytes(body, 0)).await;
    if !matches!(authorize(&auth, &parts.headers), Ok(current) if current == before) {
        return denied();
    }
    match empty {
        Ok(Ok(bytes)) if bytes.is_empty() => {}
        Ok(_) => return no_store(StatusCode::BAD_REQUEST),
        Err(_) => return no_store(StatusCode::REQUEST_TIMEOUT),
    }
    let result = read_workspace_thread(lane, &id, view).await;
    // No result, including existence or errors in the store, is released after
    // the initiating local owner session expires or another session replaces it.
    if !matches!(authorize(&auth, &parts.headers), Ok(current) if current == before) {
        return denied();
    }
    let result = match (result, page_query) {
        (Ok(detail), Some(query)) => history_page_of(&id, &detail, &query),
        (result, _) => result.map_err(HistoryOutcome::Read),
    };
    match result {
        Ok(value) => no_store(Json(value)),
        Err(HistoryOutcome::InvalidCursor) => invalid_cursor(),
        Err(HistoryOutcome::Failed) => no_store((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "_tag":"EnvironmentInternalError",
                "code":"internal_error",
                "reason":"orchestration_thread_history_failed",
                "traceId":Uuid::new_v4().to_string(),
            })),
        )),
        Err(HistoryOutcome::Read(WorkspaceThreadReadError::MissingThread)) => missing(),
        Err(HistoryOutcome::Read(WorkspaceThreadReadError::TranscriptTooLarge)) => no_store((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "_tag":"EnvironmentRequestInvalidError",
                "code":"invalid_request",
                "reason":"thread_transcript_too_large",
                "traceId":Uuid::new_v4().to_string(),
            })),
        )),
        Err(HistoryOutcome::Read(WorkspaceThreadReadError::Storage)) => storage(),
    }
}

enum HistoryOutcome {
    Read(WorkspaceThreadReadError),
    InvalidCursor,
    Failed,
}

fn history_page_of(
    id: &str,
    detail: &serde_json::Value,
    query: &HistoryQuery,
) -> Result<serde_json::Value, HistoryOutcome> {
    let items = detail["projection"]["turnItems"]
        .as_array()
        .ok_or(HistoryOutcome::Failed)?;
    let sequence = detail["snapshotSequence"]
        .as_u64()
        .ok_or(HistoryOutcome::Failed)?;
    history_page(id, items, sequence, query).map_err(|error| match error {
        HistoryError::InvalidCursor => HistoryOutcome::InvalidCursor,
        HistoryError::MissingThread => {
            HistoryOutcome::Read(WorkspaceThreadReadError::MissingThread)
        }
        HistoryError::Storage => HistoryOutcome::Failed,
    })
}

fn invalid_cursor() -> Response {
    no_store((
        StatusCode::BAD_REQUEST,
        Json(json!({
            "_tag":"EnvironmentRequestInvalidError",
            "code":"invalid_request",
            "reason":"invalid_history_cursor",
            "traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

fn allowed_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id.trim() == id
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\'])
        && !id.chars().any(char::is_control)
}

fn missing() -> Response {
    no_store((
        StatusCode::NOT_FOUND,
        Json(json!({
            "_tag":"EnvironmentResourceNotFoundError",
            "code":"not_found",
            "reason":"thread_not_found",
            "traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

fn storage() -> Response {
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag":"EnvironmentInternalError",
            "code":"internal_error",
            "reason":"orchestration_thread_snapshot_failed",
            "traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{HeaderValue, Uri},
    };
    use t3_native_protocol::BrowserSessionRequest;
    use tower::ServiceExt;

    use crate::services::Lane;

    const HOST: &str = "127.0.0.1:48262";
    const ORIGIN: &str = "http://127.0.0.1:48262";
    const PREFIX: &str = "/api/orchestration/threads";

    fn base() -> (BrowserAuth, String, HeaderMap) {
        let nonce = Uuid::new_v4().simple().to_string().repeat(2);
        let auth = BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(&nonce)).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        headers.insert(PROTOCOL, HeaderValue::from_static("2"));
        (auth, nonce, headers)
    }

    async fn request(
        router: &Router,
        method: Method,
        uri: &str,
        headers: &HeaderMap,
        body: Body,
    ) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(uri.parse::<Uri>().unwrap())
            .body(body)
            .unwrap();
        *request.headers_mut() = headers.clone();
        router.clone().oneshot(request).await.unwrap()
    }

    async fn get(router: &Router, uri: &str, headers: &HeaderMap) -> Response {
        request(router, Method::GET, uri, headers, Body::empty()).await
    }

    async fn value(response: Response, status: StatusCode) -> serde_json::Value {
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    async fn authenticate(auth: BrowserAuth, nonce: String, headers: &mut HeaderMap) {
        let response = super::super::create_session(
            State(auth),
            headers.clone(),
            Json(BrowserSessionRequest { credential: nonce }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
    }

    #[tokio::test]
    async fn ordinary_workspace_routes_reject_cross_origin_and_leave_default_unmounted() {
        let temp = tempfile::tempdir().unwrap();
        let (auth, nonce, mut headers) = base();
        let unused = format!("{PREFIX}/unpublished");
        let default_router = super::super::routes(auth.clone());
        assert_eq!(
            get(&default_router, &unused, &headers).await.status(),
            StatusCode::NOT_FOUND,
        );
        assert_eq!(
            get(&default_router, &format!("{unused}/transcript"), &headers)
                .await
                .status(),
            StatusCode::NOT_FOUND,
        );
        let state_dir = temp.path().join("state");
        let auth = auth
            .with_workspace_services(Lane {
                workspace_root: temp.path().to_path_buf(),
                state_dir: state_dir.clone(),
            })
            .unwrap();
        let router = super::super::routes(auth.clone());
        assert_eq!(
            get(&router, &unused, &headers).await.status(),
            StatusCode::UNAUTHORIZED,
        );
        authenticate(auth.clone(), nonce, &mut headers).await;

        let mut refused = headers.clone();
        refused.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://foreign.invalid"),
        );
        let response = get(&router, &unused, &refused).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );

        refused = headers.clone();
        refused.insert(FETCH_SITE, HeaderValue::from_static("cross-site"));
        assert_eq!(
            get(&router, &unused, &refused).await.status(),
            StatusCode::FORBIDDEN,
        );
        refused = headers.clone();
        refused.remove(header::ORIGIN);
        assert_eq!(
            get(&router, &unused, &refused).await.status(),
            StatusCode::FORBIDDEN,
        );
        for unsupported in [header::AUTHORIZATION, HeaderName::from_static("dpop")] {
            refused = headers.clone();
            refused.insert(unsupported, HeaderValue::from_static("unsupported"));
            assert_eq!(
                get(&router, &unused, &refused).await.status(),
                StatusCode::UNAUTHORIZED,
            );
        }
        refused = headers.clone();
        refused.append(PROTOCOL, HeaderValue::from_static("2"));
        assert_eq!(
            get(&router, &unused, &refused).await.status(),
            StatusCode::UPGRADE_REQUIRED,
        );
        assert_eq!(
            request(&router, Method::HEAD, &unused, &headers, Body::empty())
                .await
                .status(),
            StatusCode::METHOD_NOT_ALLOWED,
        );
        assert_eq!(
            request(&router, Method::GET, &unused, &headers, Body::from("body"))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
        );
        assert_eq!(
            get(&router, &format!("{unused}?unexpected=1"), &headers)
                .await
                .status(),
            StatusCode::BAD_REQUEST,
        );
        let missing_response = get(&router, &format!("{PREFIX}/%2F"), &headers).await;
        assert_eq!(
            value(missing_response, StatusCode::NOT_FOUND).await["reason"],
            "thread_not_found",
        );
        assert!(!state_dir.join("statev2.sqlite").exists());

        {
            let mut state = auth.shared.state.lock().unwrap();
            state.session.as_mut().unwrap().deadline = Instant::now();
        }
        assert_eq!(
            get(&router, &unused, &headers).await.status(),
            StatusCode::UNAUTHORIZED,
        );
    }

    #[tokio::test]
    async fn workspace_owner_reads_a_committed_local_thread_but_not_a_foreign_project() {
        use crate::services::{Dispatch, orchestration::db::Store, workspace};
        use rusqlite::{Connection, params};
        use serde_json::Value;

        const PROJECT: &str = "launch-check-project";
        const LOCAL: &str = "local-thread";
        const FOREIGN: &str = "foreign-thread";
        const ORPHAN: &str = "uncorroborated-thread";
        const DATE: &str = "2026-10-27T10:00:00.000Z";
        const UPDATED: &str = "2026-10-27T10:01:00.000Z";
        const PROMPT: &str = "Generated prompt from the persistent workspace owner.";

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        let foreign_root = temp.path().join("foreign");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&foreign_root).unwrap();
        let root = root.canonicalize().unwrap();
        let foreign_root = foreign_root.canonicalize().unwrap();
        let lane = Lane {
            state_dir: temp.path().join("state"),
            workspace_root: root.clone(),
        };
        assert!(
            workspace::http_project_mutation(
                &lane.context(&["orchestration:operate"]),
                &json!({
                    "type":"project.create","commandId":"prepare-route-test",
                    "projectId":PROJECT,"title":"Generated workspace catalog project",
                    "workspaceRoot":root,
                }),
            )
            .await
            .is_ok()
        );

        let fixture: Value =
            serde_json::from_str(include_str!("../../fixtures/launch-thread.json")).unwrap();
        let store = Store::open(&lane.state_dir).unwrap();
        for (project, workspace, id) in [
            (PROJECT, &root, LOCAL),
            ("foreign-project", &foreign_root, FOREIGN),
            ("uncorroborated-project", &root, ORPHAN),
        ] {
            store
                .connection()
                .execute(
                    "INSERT OR IGNORE INTO projection_projects
                 (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                 VALUES(?1,'Fixture project',?2,'[]',?3,?3)",
                    params![project, workspace.to_str().unwrap(), DATE],
                )
                .unwrap();
            let mut thread = fixture["thread"].clone();
            thread.as_object_mut().unwrap().remove("historyOrigin");
            thread["id"] = json!(id);
            thread["projectId"] = json!(project);
            thread["lineage"]["rootThreadId"] = json!(id);
            thread["title"] = json!("A persisted workspace conversation");
            store
                .connection()
                .execute(
                    "INSERT INTO orchestration_v2_projection_threads
                 (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                  created_at,updated_at,payload_json,provider_instance_id)
                 VALUES(?1,?2,?3,'codex','full-access','default',?4,?5,?6,'codex')",
                    params![
                        id,
                        project,
                        thread["title"].as_str().unwrap(),
                        DATE,
                        UPDATED,
                        thread.to_string()
                    ],
                )
                .unwrap();
            store.connection().execute(
                "INSERT INTO orchestration_events
                 (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,actor_kind,
                  payload_json,metadata_json,application_event_version)
                 VALUES(?1,'thread',?2,0,'thread.created',?3,'system',?4,'{}',2)",
                params![format!("create-{id}"), id, DATE, thread.to_string()],
            ).unwrap();
        }
        let sql: &Connection = store.connection();
        for (index, source) in fixture["turnItems"].as_array().unwrap().iter().enumerate() {
            let item_id = format!("test-thread-item-{index}");
            let mut item = source.clone();
            item["id"] = json!(item_id);
            item["messageId"] = json!(format!("test-message-{index}"));
            item["threadId"] = json!(LOCAL);
            if index == 0 {
                item["text"] = json!(PROMPT);
            }
            sql.execute(
                "INSERT INTO orchestration_v2_projection_turn_items
                 (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
                 VALUES(?1,?2,?3,?4,'completed',?5,?6)",
                params![
                    item_id,
                    LOCAL,
                    item["ordinal"].as_i64().unwrap(),
                    item["type"].as_str().unwrap(),
                    item["updatedAt"].as_str().unwrap(),
                    item.to_string(),
                ],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO orchestration_v2_turn_item_positions(thread_id,turn_item_id,ordinal)
                 VALUES(?1,?2,?3)",
                params![LOCAL, item_id, index as i64],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO orchestration_events
                 (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,actor_kind,
                  payload_json,metadata_json,application_event_version)
                 VALUES(?1,'thread',?2,?3,'turn-item.updated',?4,'system',?5,'{}',2)",
                params![format!("upsert-{item_id}"), LOCAL, (index + 1) as i64,
                    item["updatedAt"].as_str().unwrap(), item.to_string()],
            ).unwrap();
        }
        let expected_sequence: i64 = sql
            .query_row(
                "SELECT MAX(sequence) FROM orchestration_events
             WHERE application_event_version=2 AND aggregate_kind='thread' AND stream_id=?1",
                [LOCAL],
                |row| row.get(0),
            )
            .unwrap();
        assert!(expected_sequence > 0);
        drop(store); // The owner must reopen the same durable state for reads.

        let (auth, nonce, mut headers) = base();
        let ctx = lane.context(&["orchestration:operate"]);
        let auth = auth.with_workspace_services(lane).unwrap();
        let router = super::super::routes(auth.clone());
        authenticate(auth, nonce, &mut headers).await;
        headers.remove(header::ORIGIN);
        headers.insert(FETCH_SITE, HeaderValue::from_static("same-origin"));
        let detail = value(
            get(&router, &format!("{PREFIX}/{LOCAL}"), &headers).await,
            StatusCode::OK,
        )
        .await;
        let transcript = value(
            get(&router, &format!("{PREFIX}/{LOCAL}/transcript"), &headers).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(detail["snapshotSequence"], expected_sequence);
        assert_eq!(detail["projection"]["thread"]["id"], LOCAL);
        assert_eq!(detail["projection"]["thread"]["projectId"], PROJECT);
        assert_eq!(detail["projection"]["thread"]["title"], transcript["title"]);
        assert_eq!(transcript["threadId"], LOCAL);
        assert_eq!(
            detail["projection"]["visibleTurnItems"],
            transcript["items"]
        );
        assert_eq!(transcript["items"].as_array().unwrap().len(), 2);
        {
            use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
            let items = detail["projection"]["turnItems"].as_array().unwrap();
            let cursor = |index: usize| {
                URL_SAFE_NO_PAD.encode(
                    json!({"v":1,"seq":items.len(),"st":LOCAL,"si":items[index]["id"],"p":index})
                        .to_string(),
                )
            };
            let page = value(
                get(
                    &router,
                    &format!("{PREFIX}/{LOCAL}/history?cursor={}", cursor(1)),
                    &headers,
                )
                .await,
                StatusCode::OK,
            )
            .await;
            assert_eq!(page["snapshotSequence"], expected_sequence);
            assert_eq!(page["hasMoreHistory"], false);
            assert_eq!(page["nextCursor"], serde_json::Value::Null);
            assert_eq!(page["items"].as_array().unwrap().len(), 1);
            assert_eq!(page["items"][0]["position"], 0);
            assert_eq!(page["items"][0]["sourceThreadId"], LOCAL);
            assert_eq!(page["items"][0]["item"]["id"], items[0]["id"]);
            let invalid = value(
                get(
                    &router,
                    &format!("{PREFIX}/{LOCAL}/history?cursor=%25"),
                    &headers,
                )
                .await,
                StatusCode::BAD_REQUEST,
            )
            .await;
            assert_eq!(invalid["reason"], "invalid_history_cursor");
            let no_cursor = value(
                get(&router, &format!("{PREFIX}/{LOCAL}/history"), &headers).await,
                StatusCode::BAD_REQUEST,
            )
            .await;
            assert_eq!(no_cursor["reason"], "invalid_history_cursor");
            assert_eq!(
                value(
                    get(
                        &router,
                        &format!("{PREFIX}/{FOREIGN}/history?cursor={}", cursor(1)),
                        &headers,
                    )
                    .await,
                    StatusCode::NOT_FOUND,
                )
                .await["reason"],
                "thread_not_found",
            );
        }
        assert_eq!(transcript["items"][0]["item"]["text"], PROMPT);
        assert_eq!(
            transcript["items"][0]["item"]["id"],
            detail["projection"]["turnItems"][0]["id"],
        );
        for forbidden_or_missing in [FOREIGN, ORPHAN, "no-such-thread"] {
            assert_eq!(
                value(
                    get(
                        &router,
                        &format!("{PREFIX}/{forbidden_or_missing}/transcript"),
                        &headers
                    )
                    .await,
                    StatusCode::NOT_FOUND,
                )
                .await["reason"],
                "thread_not_found",
            );
        }
        // The JSON catalog is the authoritative admission owner for this
        // workspace lane too. A tombstone must hide a still-present V2 row.
        assert!(matches!(
            workspace::dispatch(
                &ctx,
                "projects.mutate",
                &json!({"type":"project.delete","commandId":"delete-route-test","projectId":PROJECT,"force":true}),
            )
            .await,
            Some(Dispatch::Success(_)),
        ));
        assert_eq!(
            value(
                get(&router, &format!("{PREFIX}/{LOCAL}"), &headers).await,
                StatusCode::NOT_FOUND,
            )
            .await["reason"],
            "thread_not_found",
        );
    }
}
