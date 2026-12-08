//! Test-only, never registered in BrowserAuth::routes. Exercise the exact
//! native browser cookie and a strictly same-origin read of original SQLite
//! catalog rows without a caller-chosen path, project, scope, or public route.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header},
    response::Response,
    routing::get,
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt;
use uuid::Uuid;

use super::{
    BrowserAuth, BrowserSessionRequest, authenticated_session, create_session, denied, no_store,
    unique_header,
};
use crate::services::orchestration::project_threads_catalog::read_persisted_project_threads_catalog;

const ROUTE: &str = "/api/test/original-project-navigation";
const READ: &str = "orchestration:read";
const APPROVED: &str = "generated-accepted-project";
const OTHER: &str = "generated-unapproved-project";
const T1: &str = "2026-05-01T10:00:00.000Z";
const T2: &str = "2026-05-02T10:00:00.000Z";

#[derive(Clone)]
struct FixtureLane {
    auth: BrowserAuth,
    source: Arc<FixtureSource>,
    permit: Arc<Semaphore>,
}

struct FixtureSource {
    // Keep this exact read-only file handle for the lifetime of the lane.
    // A later request cannot reopen a path or name a different database.
    reader: Mutex<Connection>,
    _lifetime: tempfile::TempDir,
}

fn enabled_routes(auth: BrowserAuth, damaged: bool) -> Router {
    let lane = FixtureLane {
        auth,
        source: Arc::new(generated_source(damaged)),
        permit: Arc::new(Semaphore::new(1)),
    };
    Router::new().route(ROUTE, get(catalog)).with_state(lane)
}

async fn catalog(
    State(lane): State<FixtureLane>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let begin = match authorize(&lane.auth, &headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    if method != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    if uri.path() != ROUTE || uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let Ok(permit) = lane.permit.clone().try_acquire_owned() else {
        return failed();
    };
    let source = Arc::clone(&lane.source);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if Instant::now() >= begin.1 {
            return None;
        }
        let reader = source.reader.lock().ok()?;
        read_persisted_project_threads_catalog(&reader, APPROVED).ok()
    })
    .await;
    match authorize(&lane.auth, &headers) {
        Ok(current) if current == begin => {}
        Ok(_) => return denied(),
        Err(response) => return response,
    }
    match result {
        Ok(Some(value)) => no_store(Json(value)),
        _ => failed(),
    }
}

fn authorize(auth: &BrowserAuth, headers: &HeaderMap) -> Result<(Uuid, Instant), Response> {
    if !auth.local_request(headers)
        || unique_header(headers, header::ORIGIN) != Some(Some(auth.shared.origin.as_str()))
    {
        return Err(no_store(StatusCode::FORBIDDEN));
    }
    let state = auth.shared.state.lock().map_err(|_| failed())?;
    let session = authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
        .ok_or_else(denied)?;
    require_read(session.response().scopes)?;
    Ok((session.id, session.deadline))
}

fn require_read(scopes: &[&str]) -> Result<(), Response> {
    if scopes.contains(&READ) {
        return Ok(());
    }
    Err(no_store((
        StatusCode::FORBIDDEN,
        Json(json!({
            "_tag":"EnvironmentScopeRequiredError","code":"insufficient_scope",
            "requiredScope":READ,"requiredPermission":READ,"traceId":Uuid::new_v4().to_string(),
        })),
    )))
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

fn generated_source(damaged: bool) -> FixtureSource {
    let directory = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    // A fixed name under an internally generated, exclusively owned directory.
    let path = directory.path().join("statev2.sqlite");
    let file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    drop(file);
    let identity = || {
        let file = fs::symlink_metadata(&path).unwrap();
        assert!(file.is_file() && file.nlink() == 1);
        assert_eq!(file.mode() & 0o7777, 0o600);
        (file.dev(), file.ino())
    };
    let before = identity();
    let writer = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    writer
        .pragma_update(None, "journal_mode", "DELETE")
        .unwrap();
    let schema = include_str!("../services/orchestration/schema.sql");
    for name in ["projection_projects", "orchestration_v2_projection_threads"] {
        let prefix = format!("CREATE TABLE {name} (");
        let ddl = schema
            .split("\n--;\n")
            .find(|ddl| ddl.trim_start().starts_with(&prefix))
            .unwrap();
        writer.execute_batch(ddl).unwrap();
    }
    for (id, title) in [(APPROVED, "Generated project"), (OTHER, "Hidden project")] {
        writer
            .execute(
                "INSERT INTO projection_projects (
                project_id,title,workspace_root,scripts_json,created_at,updated_at
            ) VALUES(?1,?2,'never-accessed-workspace','never-accessed-scripts',?3,?3)",
                params![id, title, T1],
            )
            .unwrap();
    }
    for (id, project, title, updated, deleted) in [
        ("fixture-z", APPROVED, "Second thread", T2, None),
        ("fixture-a", APPROVED, "First thread", T1, None),
        ("fixture-hidden", OTHER, "Hidden thread", T1, None),
        ("fixture-deleted", APPROVED, "Deleted thread", T1, Some(T2)),
    ] {
        let payload = json!({
            "id":id,"projectId":project,"title":title,"updatedAt":updated,
            "archivedAt":null,"deletedAt":deleted,"worktreePath":"never-accessed-worktree",
        });
        writer
            .execute(
                "INSERT INTO orchestration_v2_projection_threads (
                thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                created_at,updated_at,deleted_at,payload_json
            ) VALUES(?1,?2,?3,'fixture','approval-required','default',?4,?5,?6,?7)",
                params![
                    id,
                    project,
                    title,
                    T1,
                    updated,
                    deleted,
                    payload.to_string()
                ],
            )
            .unwrap();
    }
    if damaged {
        writer.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json='{' WHERE thread_id='fixture-z'",
            [],
        ).unwrap();
    }
    drop(writer);
    let reader = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    assert!(reader.is_readonly("main").unwrap());
    reader.busy_timeout(Duration::from_millis(150)).unwrap();
    reader.pragma_update(None, "trusted_schema", false).unwrap();
    reader.pragma_update(None, "query_only", true).unwrap();
    assert_eq!(identity(), before);
    assert_eq!(directory.path().read_dir().unwrap().count(), 1);
    FixtureSource {
        reader: Mutex::new(reader),
        _lifetime: directory,
    }
}

async fn session(auth: &BrowserAuth, nonce: String, headers: &HeaderMap) -> HeaderValue {
    let response = create_session(
        State(auth.clone()),
        headers.clone(),
        Json(BrowserSessionRequest { credential: nonce }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    HeaderValue::from_str(
        response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap(),
    )
    .unwrap()
}

fn auth() -> (BrowserAuth, String, HeaderMap) {
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let auth = BrowserAuth::new(
        "127.0.0.1:1234".parse().unwrap(),
        Uuid::new_v4(),
        Some(&nonce),
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:1234"));
    headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://127.0.0.1:1234"),
    );
    (auth, nonce, headers)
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

async fn answer(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    serde_json::from_slice(&to_bytes(response.into_body(), 16 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn opted_in_original_navigation_uses_exact_read_cookie_and_discloses_only_inert_rows() {
    let (auth, nonce, mut headers) = auth();
    let enabled = enabled_routes(auth.clone(), false);
    let unsigned = request(&enabled, Method::GET, ROUTE, &headers).await;
    assert_eq!(
        answer(unsigned, StatusCode::UNAUTHORIZED).await["_tag"],
        "EnvironmentAuthInvalidError"
    );
    let cookie = session(&auth, nonce, &headers).await;
    headers.insert(header::COOKIE, cookie);
    let expected = json!({
        "project":{"id":APPROVED,"title":"Generated project"},
        "threads":[{"id":"fixture-a","projectId":APPROVED,"title":"First thread"},
                   {"id":"fixture-z","projectId":APPROVED,"title":"Second thread"}],
    });
    for _ in 0..2 {
        let read = request(&enabled, Method::GET, ROUTE, &headers).await;
        assert_eq!(read.status(), StatusCode::OK);
        assert_eq!(read.headers()[header::CACHE_CONTROL], "private, no-store");
        let bytes = to_bytes(read.into_body(), 16 * 1024).await.unwrap();
        let mut decoder = serde_json::Deserializer::from_slice(&bytes);
        let catalog = t3_native_protocol::persisted_navigation::PersistedNavigationCatalog::decode_for_project(
            &mut decoder,
            bytes.len(),
            APPROVED,
        )
        .unwrap();
        decoder.end().unwrap();
        assert_eq!(serde_json::to_value(&catalog).unwrap(), expected);
        assert_eq!(
            catalog.exact_thread("fixture-z").unwrap().project_id(),
            APPROVED
        );
        assert!(catalog.exact_thread(" fixture-z").is_none());
    }
    for (method, path, status) in [
        (Method::GET, "/api/projects", StatusCode::NOT_FOUND),
        (
            Method::GET,
            "/api/test/original-project-navigation?project=generated-unapproved-project",
            StatusCode::BAD_REQUEST,
        ),
        (Method::HEAD, ROUTE, StatusCode::METHOD_NOT_ALLOWED),
        (Method::POST, ROUTE, StatusCode::METHOD_NOT_ALLOWED),
    ] {
        assert_eq!(
            request(&enabled, method, path, &headers).await.status(),
            status
        );
    }
    let default = super::routes(auth.clone());
    assert_eq!(
        request(&default, Method::GET, ROUTE, &headers)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let mut denied_headers = headers.clone();
    denied_headers.remove(header::ORIGIN);
    assert_eq!(
        request(&enabled, Method::GET, ROUTE, &denied_headers)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for (key, wrong) in [
        (header::ORIGIN, "http://foreign.invalid"),
        (header::HOST, "foreign.invalid"),
    ] {
        let mut foreign = headers.clone();
        foreign.insert(key.clone(), HeaderValue::from_static(wrong));
        assert_eq!(
            request(&enabled, Method::GET, ROUTE, &foreign)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        let mut duplicate = headers.clone();
        duplicate.append(key, HeaderValue::from_static(wrong));
        assert_eq!(
            request(&enabled, Method::GET, ROUTE, &duplicate)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    auth.shared
        .state
        .lock()
        .unwrap()
        .session
        .as_mut()
        .unwrap()
        .deadline = Instant::now();
    let expired = request(&enabled, Method::GET, ROUTE, &headers).await;
    assert_eq!(
        answer(expired, StatusCode::UNAUTHORIZED).await["code"],
        "auth_invalid"
    );
}

#[tokio::test]
async fn opted_in_original_navigation_fails_closed_on_bad_data_and_missing_scope() {
    let (auth, nonce, mut headers) = auth();
    let enabled = enabled_routes(auth.clone(), true);
    headers.insert(header::COOKIE, session(&auth, nonce, &headers).await);
    let failed = answer(
        request(&enabled, Method::GET, ROUTE, &headers).await,
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    assert_eq!(failed["_tag"], "EnvironmentInternalError");
    assert_eq!(failed["reason"], "project_snapshot_failed");
    assert!(failed.get("projects").is_none());
    let scope = answer(require_read(&[]).unwrap_err(), StatusCode::FORBIDDEN).await;
    assert_eq!(scope["_tag"], "EnvironmentScopeRequiredError");
    assert_eq!(scope["requiredScope"], READ);
}
