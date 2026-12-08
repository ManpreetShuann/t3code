//! Exact original project snapshots for the opted-in workspace catalog and
//! dedicated web startup fixture, plus the fixture's original thread reads.
//! Neither catalog is a fallback for the other, and reads perform no
//! repository enrichment or mutation.

use std::{
    fs,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, HeaderName, Method, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{BrowserAuth, authenticated_session, denied, no_store, thread_fixture, unique_header};
use crate::services::{
    orchestration::projects::read_persisted_project_snapshot, workspace::http_project_snapshot,
};

const PATH: &str = "/api/projects";
const DETAIL_ROUTE: &str = "/api/orchestration/threads/{thread_id}";
const TRANSCRIPT_ROUTE: &str = "/api/orchestration/threads/{thread_id}/transcript";
const TRANSCRIPT_PREFIX: &str = "/api/orchestration/threads/";
const TRANSCRIPT_SUFFIX: &str = "/transcript";
const PROTOCOL: HeaderName = HeaderName::from_static("x-t3-orchestration-protocol");
// The startup source is already synthetic and bounded; never export a large
// response if the generated fixture policy expands in the future.
const MAX_THREAD_WIRE: usize = 256 * 1024;

const REQUIRED: &str = "orchestration:read";
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

pub(super) struct StartupProjects {
    // Drop the held read-only handle before its owned private directory.
    reader: Mutex<Connection>,
    _directory: tempfile::TempDir,
    permit: Arc<Semaphore>,
}

impl StartupProjects {
    pub(super) fn new() -> std::io::Result<Self> {
        Self::seed()
            .ok_or_else(|| std::io::Error::other("Generated project startup data unavailable."))
    }

    fn seed() -> Option<Self> {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::PermissionsExt;
            let mut builder = builder;
            builder.permissions(fs::Permissions::from_mode(0o700));
            builder
        };
        let directory = builder.tempdir().ok()?;
        let path = directory.path().join("project-fixture.sqlite");
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .ok()?;
        }
        drop(file);
        let writer = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .ok()?;
        let ddl = include_str!("../services/orchestration/schema.sql")
            .split("\n--;\n")
            .find(|ddl| {
                ddl.trim_start()
                    .starts_with("CREATE TABLE projection_projects (")
            })?;
        writer.execute_batch(ddl).ok()?;
        let project = thread_fixture::startup_project();
        if writer.execute(
            "INSERT INTO projection_projects
             (project_id,title,workspace_root,scripts_json,created_at,updated_at,default_model_selection_json)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                project["id"].as_str()?, project["title"].as_str()?, project["workspaceRoot"].as_str()?,
                project["scripts"].to_string(), project["createdAt"].as_str()?,
                project["updatedAt"].as_str()?, project["defaultModelSelection"].to_string(),
            ],
        ).ok()? != 1 {
            return None;
        }
        drop(writer);
        let reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NOFOLLOW
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        if !reader.is_readonly("main").ok()? {
            return None;
        }
        reader.busy_timeout(Duration::from_millis(150)).ok()?;
        reader.pragma_update(None, "trusted_schema", false).ok()?;
        reader.pragma_update(None, "query_only", true).ok()?;
        let schema_check = read_persisted_project_snapshot(&reader, jiff::Timestamp::now()).ok()?;
        if schema_check["projects"].as_array()?.len() != 1 {
            return None;
        }
        Some(Self {
            reader: Mutex::new(reader),
            _directory: directory,
            permit: Arc::new(Semaphore::new(1)),
        })
    }
}

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(PATH, get(snapshot))
        .route(DETAIL_ROUTE, get(detail))
        .route(TRANSCRIPT_ROUTE, get(transcript))
}

/// The independently opted-in workspace-service owner must serve its own
/// durable catalog, not the generated SQLite fixture.
pub(super) fn workspace_snapshot_routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(workspace_snapshot))
}

fn authorize(
    auth: &BrowserAuth,
    headers: &HeaderMap,
    unavailable: fn() -> Response,
    workspace_owner_required: bool,
) -> Result<(Uuid, Instant), Response> {
    let origin = unique_header(headers, header::ORIGIN);
    if !auth.local_request(headers)
        || match origin {
            Some(Some(origin)) => origin != auth.shared.origin,
            Some(None) => unique_header(headers, FETCH_SITE) != Some(Some("same-origin")),
            None => true,
        }
    {
        return Err(no_store(StatusCode::FORBIDDEN));
    }
    if workspace_owner_required
        && (headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop"))
    {
        return Err(denied());
    }
    let state = auth.shared.state.lock().map_err(|_| unavailable())?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .filter(|session| !workspace_owner_required || session.workspace_services)
        .ok_or_else(denied)?;
    if !session.response().scopes.contains(&REQUIRED) {
        return Err(no_store((
            StatusCode::FORBIDDEN,
            Json(json!({
                "_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope",
                "requiredScope":REQUIRED,"requiredPermission":REQUIRED,"traceId":Uuid::new_v4().to_string(),
            })),
        )));
    }
    Ok((session.id, session.deadline))
}

async fn snapshot(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(source) = auth.original_projects.clone() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if method != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    let begin = match authorize(&auth, &headers, failed, false) {
        Ok(begin) => begin,
        Err(response) => return response,
    };
    if uri.path() != PATH || uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let Ok(permit) = source.permit.clone().try_acquire_owned() else {
        return failed();
    };
    let projected = tokio::task::spawn_blocking(move || -> Option<Value> {
        let _permit = permit;
        if begin.1 <= Instant::now() {
            return None;
        }
        let reader = source.reader.lock().ok()?;
        read_persisted_project_snapshot(&reader, jiff::Timestamp::now()).ok()
    })
    .await;
    match authorize(&auth, &headers, failed, false) {
        Ok(current) if current == begin => {}
        Ok(_) => return denied(),
        Err(response) => return response,
    }
    match projected {
        Ok(Some(value)) => no_store(Json(value)),
        _ => failed(),
    }
}

async fn workspace_snapshot(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(lane) = auth.workspace_services.as_ref() else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if method != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    let begin = match authorize(&auth, &headers, failed, true) {
        Ok(begin) => begin,
        Err(response) => return response,
    };
    if uri.path() != PATH || uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let projects = http_project_snapshot(&lane.state_dir).await;
    match authorize(&auth, &headers, failed, true) {
        Ok(current) if current == begin => {}
        Ok(_) => return denied(),
        Err(response) => return response,
    }
    match projects {
        Some(projects) => no_store(Json(projects)),
        None => failed(),
    }
}

#[derive(Clone, Copy)]
enum StartupThreadRead {
    Detail,
    Transcript,
}

impl StartupThreadRead {
    fn read(
        self,
        store: &thread_fixture::FixtureStore,
    ) -> Result<Value, thread_fixture::HistoryError> {
        match self {
            Self::Detail => store.startup_thread_snapshot(),
            Self::Transcript => store.startup_transcript(),
        }
    }

    fn exact_path(self, uri: &Uri) -> bool {
        let Some(path) = uri.path().strip_prefix(TRANSCRIPT_PREFIX) else {
            return false;
        };
        let name = match self {
            Self::Detail => Some(path),
            Self::Transcript => path.strip_suffix(TRANSCRIPT_SUFFIX),
        };
        name == Some(thread_fixture::THREAD)
    }
}

async fn detail(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    thread_read(auth, method, uri, headers, StartupThreadRead::Detail).await
}

async fn transcript(
    State(auth): State<BrowserAuth>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    thread_read(auth, method, uri, headers, StartupThreadRead::Transcript).await
}

async fn thread_read(
    auth: BrowserAuth,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    read: StartupThreadRead,
) -> Response {
    // Only the same explicit opt-in as the original project snapshot.
    let (Some(projects), Some(store)) = (auth.original_projects.clone(), auth.test_thread.clone())
    else {
        return no_store(StatusCode::NOT_FOUND);
    };
    if method != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    let begin = match authorize(&auth, &headers, thread_read_failed, false) {
        Ok(begin) => begin,
        Err(response) => return response,
    };
    if unique_header(&headers, PROTOCOL) != Some(Some("2")) {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code":"orchestration_protocol_incompatible",
                "message":"Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion":2,
            })),
        ));
    }
    if uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    // Use raw path spelling. Percent-encoded or whitespace aliases cannot
    // acquire authority over the fixture's one original thread.
    if !read.exact_path(&uri) {
        return missing_thread();
    }
    let Ok(permit) = projects.permit.clone().try_acquire_owned() else {
        return thread_read_failed();
    };
    let response = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if begin.1 <= Instant::now() {
            return Err(thread_fixture::HistoryError::Storage);
        }
        let answer = read.read(&store)?;
        serde_json::to_vec(&answer).map_err(|_| thread_fixture::HistoryError::Storage)
    })
    .await;
    match authorize(&auth, &headers, thread_read_failed, false) {
        Ok(current) if current == begin => {}
        Ok(_) => return denied(),
        Err(response) => return response,
    }
    match response {
        Ok(Ok(wire)) if wire.len() <= MAX_THREAD_WIRE => {
            no_store(([(header::CONTENT_TYPE, "application/json")], wire))
        }
        Ok(Ok(_)) if matches!(read, StartupThreadRead::Transcript) => no_store((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "_tag":"EnvironmentRequestInvalidError","code":"invalid_request",
                "reason":"thread_transcript_too_large","traceId":Uuid::new_v4().to_string(),
            })),
        )),
        Ok(Err(thread_fixture::HistoryError::MissingThread)) => missing_thread(),
        _ => thread_read_failed(),
    }
}

fn missing_thread() -> Response {
    no_store((
        StatusCode::NOT_FOUND,
        Json(json!({
            "_tag":"EnvironmentResourceNotFoundError","code":"not_found",
            "reason":"thread_not_found","traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

fn thread_read_failed() -> Response {
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag":"EnvironmentInternalError","code":"internal_error",
            "reason":"orchestration_thread_snapshot_failed","traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

fn failed() -> Response {
    no_store((
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "_tag":"EnvironmentInternalError","code":"internal_error",
            "reason":"project_snapshot_failed","traceId":Uuid::new_v4().to_string(),
        })),
    ))
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, path::Path};

    use axum::{
        body::{Body, to_bytes},
        http::{HeaderValue, Request},
    };
    use t3_native_protocol::{
        BrowserSessionRequest, Capabilities, EnvironmentDescriptor, Platform,
    };
    use tower::ServiceExt;

    use super::*;

    const HOST: &str = "127.0.0.1:1234";
    const ORIGIN: &str = "http://127.0.0.1:1234";

    fn base() -> (BrowserAuth, String, HeaderMap) {
        let address: SocketAddr = HOST.parse().unwrap();
        let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let alpha = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce)).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        (alpha, nonce, headers)
    }

    fn opt_in(auth: BrowserAuth, source: &Path) -> BrowserAuth {
        let descriptor = EnvironmentDescriptor {
            environment_id: Uuid::new_v4().to_string(),
            label: "Generated web startup projects".to_owned(),
            platform: Platform::current(),
            server_version: "test".to_owned(),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: Some(2),
        };
        auth.with_server_config(descriptor, source.into(), source.into())
            .with_test_thread_fixture(source, false)
            .unwrap()
            .with_test_web_startup()
            .unwrap()
    }

    async fn request(router: &Router, method: Method, path: &str, headers: &HeaderMap) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        *request.headers_mut() = headers.clone();
        router.clone().oneshot(request).await.unwrap()
    }

    #[tokio::test]
    async fn transcript_is_exact_scoped_original_wire_only_in_the_startup_router() {
        let fixture = tempfile::tempdir().unwrap();
        let (auth, nonce, mut headers) = base();
        const URI: &str = "/api/orchestration/threads/launch-check-thread/transcript";
        const DETAIL: &str = "/api/orchestration/threads/launch-check-thread";

        let baseline = super::super::routes(auth.clone());
        assert_eq!(
            request(&baseline, Method::GET, URI, &headers)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&baseline, Method::GET, DETAIL, &headers)
                .await
                .status(),
            StatusCode::NOT_FOUND,
        );
        drop(baseline);
        let auth = opt_in(auth, fixture.path());
        let router = super::super::routes(auth.clone());
        headers.insert(PROTOCOL, HeaderValue::from_static("2"));
        assert_eq!(
            request(&router, Method::GET, URI, &headers).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let response = super::super::create_session(
            State(auth.clone()),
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
            .unwrap()
            .to_owned();
        headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
        let response = request(&router, Method::GET, URI, &headers).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let data: Value = serde_json::from_slice(
            &to_bytes(response.into_body(), MAX_THREAD_WIRE)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(data["threadId"], thread_fixture::THREAD);
        assert_eq!(data["title"], "Release launch check");
        let items = data["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        for (position, row) in items.iter().enumerate() {
            assert_eq!(row["position"], position);
            assert_eq!(row["visibility"], "local");
            assert_eq!(row["sourceThreadId"], thread_fixture::THREAD);
            assert_eq!(row["sourceItemId"], row["item"]["id"]);
        }
        assert_eq!(items[0]["item"]["type"], "user_message");
        assert_eq!(items[1]["item"]["type"], "assistant_message");
        let response = request(&router, Method::GET, DETAIL, &headers).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let detail: Value = serde_json::from_slice(
            &to_bytes(response.into_body(), MAX_THREAD_WIRE)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(detail.as_object().unwrap().len(), 2);
        assert_eq!(detail["snapshotSequence"], items.len());
        assert_eq!(detail["projection"]["thread"]["id"], thread_fixture::THREAD);
        assert_eq!(
            detail["projection"]["thread"]["projectId"],
            "launch-check-project"
        );
        assert_eq!(detail["projection"]["visibleTurnItems"], data["items"]);
        assert_eq!(
            detail["projection"]["turnItems"],
            json!(
                items
                    .iter()
                    .map(|row| row["item"].clone())
                    .collect::<Vec<_>>()
            )
        );

        for foreign in [
            "/api/orchestration/threads/unapproved/transcript",
            "/api/orchestration/threads/%6caunch-check-thread/transcript",
            "/api/orchestration/threads/launch-check-thread%20/transcript",
        ] {
            let response = request(&router, Method::GET, foreign, &headers).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(body["reason"], "thread_not_found");
        }
        assert_eq!(
            request(&router, Method::HEAD, URI, &headers).await.status(),
            StatusCode::METHOD_NOT_ALLOWED
        );

        let mut refused = headers.clone();
        refused.append(PROTOCOL, HeaderValue::from_static("2"));
        let response = request(&router, Method::GET, URI, &refused).await;
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        refused = headers.clone();
        refused.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://different.invalid"),
        );
        assert_eq!(
            request(&router, Method::GET, URI, &refused).await.status(),
            StatusCode::FORBIDDEN
        );

        // Full projections are held to the canonical generated thread
        // metadata, not an arbitrary object from the fixture file.
        let writer = Connection::open(fixture.path().join("native-fixture.sqlite")).unwrap();
        let original: String = writer
            .query_row(
                "SELECT body FROM fixture_thread WHERE id=?1",
                [thread_fixture::THREAD],
                |row| row.get(0),
            )
            .unwrap();
        writer
            .execute(
                "UPDATE fixture_thread SET body=json_set(body,'$.worktreePath','untrusted-path')",
                [],
            )
            .unwrap();
        let response = request(&router, Method::GET, DETAIL, &headers).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let rejected: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(rejected["reason"], "orchestration_thread_snapshot_failed");
        assert!(rejected.get("projection").is_none());
        writer
            .execute("UPDATE fixture_thread SET body=?1", [original])
            .unwrap();
        drop(writer);

        // An unexpected persisted field, even on a fixture text item, must
        // never ride along with the original-client DTO.
        let writer = Connection::open(fixture.path().join("native-fixture.sqlite")).unwrap();
        writer.execute("UPDATE fixture_turn_item SET body=json_set(body,'$.context','unknown-context') WHERE seq=1", []).unwrap();
        drop(writer);
        let response = request(&router, Method::GET, URI, &headers).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["reason"], "orchestration_thread_snapshot_failed");
        assert!(body.get("items").is_none());
    }

    #[tokio::test]
    async fn workspace_http_project_snapshot_reads_actual_mutations_and_refuses_corruption() {
        let folder = tempfile::tempdir().unwrap();
        let state_dir = folder.path().join("state");
        let workspace_root = folder.path().join("work");
        std::fs::create_dir(&workspace_root).unwrap();
        let (auth, nonce, mut headers) = base();
        let auth = auth
            .with_workspace_services(crate::services::Lane {
                state_dir: state_dir.clone(),
                workspace_root: workspace_root.clone(),
            })
            .unwrap();
        let router = super::super::routes(auth.clone());
        let catalog = || request(&router, Method::GET, PATH, &headers);
        assert_eq!(catalog().await.status(), StatusCode::UNAUTHORIZED);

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

        async fn json_body(response: Response, expected: StatusCode) -> Value {
            assert_eq!(response.status(), expected);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            let bytes = to_bytes(response.into_body(), 32 * 1024).await.unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }

        let catalog = || request(&router, Method::GET, PATH, &headers);
        assert_eq!(
            json_body(catalog().await, StatusCode::OK).await["projects"],
            json!([])
        );
        assert!(!state_dir.exists());

        let post = |payload: Value| {
            let mut req = Request::post("/api/projects/mutate")
                .body(Body::from(payload.to_string()))
                .unwrap();
            *req.headers_mut() = headers.clone();
            req.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            router.clone().oneshot(req)
        };
        let created = json_body(
            post(json!({
                "type":"project.create", "commandId":"catalog-create", "projectId":"local-catalog",
                "title":"Local Work", "workspaceRoot":workspace_root
            }))
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(created["id"], "local-catalog");
        assert_eq!(
            json_body(catalog().await, StatusCode::OK).await["projects"],
            json!([created]),
        );
        let updated = json_body(
            post(json!({
                "type":"project.update", "commandId":"catalog-update", "projectId":"local-catalog",
                "title":"Updated from HTTP", "autoPull":false
            }))
            .await
            .unwrap(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(updated["title"], "Updated from HTTP");
        let snapshot = json_body(catalog().await, StatusCode::OK).await;
        assert_eq!(snapshot.as_object().unwrap().len(), 2);
        assert_eq!(snapshot["projects"], json!([updated]));
        assert!(
            snapshot["updatedAt"]
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .is_ok()
        );

        let mut explicit = headers.clone();
        explicit.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer unsupported"),
        );
        assert_eq!(
            request(&router, Method::GET, PATH, &explicit)
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
        );
        let mut foreign = headers.clone();
        foreign.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://foreign.invalid"),
        );
        assert_eq!(
            request(&router, Method::GET, PATH, &foreign).await.status(),
            StatusCode::FORBIDDEN,
        );
        std::fs::write(state_dir.join("workspace/projects.json"), b"{}").unwrap();
        let refused = json_body(catalog().await, StatusCode::INTERNAL_SERVER_ERROR).await;
        assert_eq!(refused["reason"], "project_snapshot_failed");
        assert!(refused.get("projects").is_none());
    }

    #[tokio::test]
    async fn only_explicit_startup_serves_the_original_authenticated_project_snapshot() {
        let fixture = tempfile::tempdir().unwrap();
        let (auth, nonce, mut headers) = base();
        let default = super::super::routes(auth.clone());
        assert_eq!(
            request(&default, Method::GET, PATH, &headers)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        // The test constructor requires its own bootstrap and uses only generated SQLite.
        drop(default);
        let auth = opt_in(auth, fixture.path());
        let router = super::super::routes(auth.clone());
        let response = request(&router, Method::GET, PATH, &headers).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = super::super::create_session(
            State(auth.clone()),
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
            .unwrap()
            .to_owned();
        headers.insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());

        let verify = |response: Response| async move {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            let body = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
            let data: Value = serde_json::from_slice(&body).unwrap();
            let startup = thread_fixture::startup_project();
            let project = &data["projects"][0];
            assert_eq!(data["projects"].as_array().unwrap().len(), 1);
            for field in [
                "id",
                "title",
                "workspaceRoot",
                "defaultModelSelection",
                "scripts",
                "createdAt",
                "updatedAt",
            ] {
                assert_eq!(project[field], startup[field]);
            }
            assert_eq!(project["deletedAt"], Value::Null);
            assert!(
                data["updatedAt"]
                    .as_str()
                    .unwrap()
                    .parse::<jiff::Timestamp>()
                    .is_ok()
            );
        };
        verify(request(&router, Method::GET, PATH, &headers).await).await;
        assert_eq!(
            request(&router, Method::POST, PATH, &headers)
                .await
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            request(&router, Method::HEAD, PATH, &headers)
                .await
                .status(),
            StatusCode::METHOD_NOT_ALLOWED
        );

        let mut browser = headers.clone();
        browser.remove(header::ORIGIN);
        assert_eq!(
            request(&router, Method::GET, PATH, &browser).await.status(),
            StatusCode::FORBIDDEN
        );
        browser.insert(FETCH_SITE, HeaderValue::from_static("same-origin"));
        verify(request(&router, Method::GET, PATH, &browser).await).await;
        browser.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://different.invalid"),
        );
        assert_eq!(
            request(&router, Method::GET, PATH, &browser).await.status(),
            StatusCode::FORBIDDEN
        );
        browser.append(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        assert_eq!(
            request(&router, Method::GET, PATH, &browser).await.status(),
            StatusCode::FORBIDDEN
        );

        auth.shared
            .state
            .lock()
            .unwrap()
            .session
            .as_mut()
            .unwrap()
            .deadline = Instant::now();
        assert_eq!(
            request(&router, Method::GET, PATH, &headers).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
}
