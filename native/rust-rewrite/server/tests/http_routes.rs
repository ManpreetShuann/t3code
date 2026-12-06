//! What a client observes from the plain HTTP routes: the signed asset URL,
//! the signed attachment upload and the OAuth discovery documents.
//!
//! Every URL under test is minted by the services lane itself, so the mint and
//! the route are checked against each other rather than against a hand-written
//! token. Nothing here touches the network: the router is driven in process
//! and every file lives in a temp directory.
#![cfg(unix)]

use std::{fs, path::Path, path::PathBuf};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};
use t3_native_server::{
    http_routes,
    services::{
        Dispatch, ServiceContext,
        server_misc::{self, attachments, signer},
    },
};
use tower::ServiceExt;

const ALL_SCOPES: [&str; 4] = [
    "orchestration:read",
    "orchestration:operate",
    "filesystem:read",
    "filesystem:write",
];

/// A 2×1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xB6, 0x0D,
    0x24, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60, 0x18, 0x05, 0xA3,
    0x60, 0x14, 0x8C, 0x02, 0x08, 0x00, 0x00, 0x04, 0x10, 0x00, 0x01, 0x5C, 0xCD, 0xFF, 0x69, 0x00,
    0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44,
];

// ── The harness ──────────────────────────────────────────────────────

fn state_dir() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("userdata");
    fs::create_dir_all(&state).unwrap();
    (root, state)
}

fn context(state_dir: &Path) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.parent().unwrap().to_path_buf(),
        granted_scopes: ALL_SCOPES.iter().map(|scope| scope.to_string()).collect(),
    }
}

fn app(state_dir: &Path) -> Router {
    http_routes::routes(state_dir.to_path_buf())
}

async fn mint(state_dir: &Path, tag: &str, payload: Value) -> Value {
    match server_misc::dispatch(&context(state_dir), tag, &payload)
        .await
        .expect("an owned tag")
    {
        Dispatch::Success(value) => value,
        Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
        Dispatch::Stream { .. } => panic!("{tag} streamed"),
    }
}

async fn send(router: &Router, request: Request<Body>) -> Response {
    router.clone().oneshot(request).await.unwrap()
}

async fn bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

fn head(response: &Response, name: &str) -> String {
    response
        .headers()
        .get(name)
        .unwrap_or_else(|| panic!("the response carries {name}"))
        .to_str()
        .unwrap()
        .to_owned()
}

/// Writes one attachment file and returns the path its minted URL serves.
fn store_attachment(
    state_dir: &Path,
    attachment_id: &str,
    extension: &str,
    body: &[u8],
) -> PathBuf {
    let dir = attachments::attachments_dir(state_dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{attachment_id}{extension}"));
    fs::write(&path, body).unwrap();
    path
}

async fn asset_path(state_dir: &Path, resource: Value) -> String {
    mint(state_dir, "assets.createUrl", json!({"resource": resource}))
        .await
        .get("relativeUrl")
        .and_then(Value::as_str)
        .expect("a relative URL")
        .to_owned()
}

/// A claim this test signs itself, for the cases the mint will not produce.
fn signed_asset_path(state_dir: &Path, claims: Value, file_name: &str) -> String {
    let encoded = signer::base64_url_encode(claims.to_string().as_bytes());
    let signature = signer::sign(state_dir, &encoded).unwrap();
    format!("/api/assets/{encoded}.{signature}/{file_name}")
}

// ── Serving a minted asset URL ──────────────────────────────────────

#[tokio::test]
async fn a_minted_attachment_url_serves_the_file_with_the_originals_headers() {
    let (_root, state) = state_dir();
    let id = "thread-9-66666666-6666-4666-8666-666666666666";
    store_attachment(&state, id, ".png", PNG);
    let path = asset_path(&state, json!({"_tag": "attachment", "attachmentId": id})).await;

    let response = send(
        &app(&state),
        Request::get(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "cache-control"), "private, max-age=3600");
    assert_eq!(head(&response, "x-content-type-options"), "nosniff");
    assert_eq!(head(&response, "content-type"), "image/png");
    assert_eq!(head(&response, "accept-ranges"), "bytes");
    assert_eq!(head(&response, "content-length"), PNG.len().to_string());
    assert!(response.headers().get("content-disposition").is_none());
    assert_eq!(bytes(response).await, PNG);
}

#[tokio::test]
async fn a_head_request_answers_the_get_headers_without_the_body() {
    let (_root, state) = state_dir();
    let id = "thread-9-11111111-1111-4111-8111-111111111111";
    store_attachment(&state, id, ".png", PNG);
    let path = asset_path(&state, json!({"_tag": "attachment", "attachmentId": id})).await;

    let response = send(
        &app(&state),
        Request::head(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "content-length"), PNG.len().to_string());
    assert_eq!(head(&response, "content-type"), "image/png");
    assert!(bytes(response).await.is_empty());
}

#[tokio::test]
async fn an_unsigned_or_tampered_or_expired_claim_is_not_found() {
    let (_root, state) = state_dir();
    let id = "thread-9-22222222-2222-4222-8222-222222222222";
    store_attachment(&state, id, ".png", PNG);
    let path = asset_path(&state, json!({"_tag": "attachment", "attachmentId": id})).await;
    let (token, file_name) = path
        .strip_prefix("/api/assets/")
        .unwrap()
        .split_once('/')
        .unwrap();
    let (encoded, signature) = token.split_once('.').unwrap();
    let expired = signed_asset_path(
        &state,
        json!({
            "version": 1,
            "kind": "attachment",
            "attachmentId": id,
            "expiresAt": 1_700_000_000_000_i64,
        }),
        file_name,
    );
    let missing_file = signed_asset_path(
        &state,
        json!({
            "version": 1,
            "kind": "attachment",
            "attachmentId": "thread-9-33333333-3333-4333-8333-333333333333",
            "expiresAt": 4_000_000_000_000_i64,
        }),
        "gone.png",
    );
    // The mint refuses every resource that needs another family, so a claim of
    // one of those kinds cannot be signed here; this route answers it as an
    // asset it cannot resolve.
    let other_kind = signed_asset_path(
        &state,
        json!({
            "version": 1,
            "kind": "workspace-file-exact",
            "workspaceRoot": "/tmp",
            "relativePath": "README.md",
            "expiresAt": 4_000_000_000_000_i64,
        }),
        "README.md",
    );

    let router = app(&state);
    for case in [
        format!("/api/assets/{encoded}.{}/{file_name}", "a".repeat(43)),
        format!("/api/assets/{encoded}/{file_name}"),
        format!("/api/assets/.{signature}/{file_name}"),
        format!("/api/assets/{token}"),
        expired,
        missing_file,
        other_kind,
    ] {
        let response = send(&router, Request::get(&case).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{case}");
        assert_eq!(bytes(response).await, b"Not Found");
    }
}

#[tokio::test]
async fn a_byte_range_is_served_as_partial_content() {
    let (_root, state) = state_dir();
    let id = "thread-9-44444444-4444-4444-8444-444444444444";
    store_attachment(&state, id, ".png", PNG);
    let path = asset_path(&state, json!({"_tag": "attachment", "attachmentId": id})).await;
    let router = app(&state);

    let partial = send(
        &router,
        Request::get(&path)
            .header(header::RANGE, "bytes=2-5")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        head(&partial, "content-range"),
        format!("bytes 2-5/{}", PNG.len())
    );
    assert_eq!(head(&partial, "content-length"), "4");
    assert_eq!(bytes(partial).await, PNG[2..6]);

    let unsatisfiable = send(
        &router,
        Request::get(&path)
            .header(header::RANGE, "bytes=9999-")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(unsatisfiable.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        head(&unsatisfiable, "content-range"),
        format!("bytes */{}", PNG.len())
    );

    // `If-Range` needs a validator this response has none of, so the whole
    // file is the safe answer.
    let full = send(
        &router,
        Request::get(&path)
            .header(header::RANGE, "bytes=2-5")
            .header("if-range", "\"anything\"")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(full.status(), StatusCode::OK);
    assert!(full.headers().get("content-range").is_none());
    assert_eq!(bytes(full).await, PNG);
}

#[tokio::test]
async fn a_file_attachment_is_served_as_a_download() {
    let (_root, state) = state_dir();
    let id = "thread-9-55555555-5555-4555-8555-555555555555-bin";
    store_attachment(&state, id, ".bin", b"notes\n");
    let path = asset_path(
        &state,
        json!({
            "_tag": "attachment",
            "attachmentId": id,
            "fileName": "nötes report.txt",
            "mimeType": "text/plain",
        }),
    )
    .await;

    let response = send(
        &app(&state),
        Request::get(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "content-type"), "text/plain");
    assert_eq!(
        head(&response, "content-disposition"),
        "attachment; filename=\"n_tes report.txt\"; filename*=UTF-8''n%C3%B6tes%20report.txt"
    );
    assert_eq!(
        head(&response, "content-security-policy"),
        "default-src 'none'; sandbox"
    );
    assert_eq!(bytes(response).await, b"notes\n");
}

#[tokio::test]
async fn an_html_download_is_never_served_as_a_document() {
    let (_root, state) = state_dir();
    let id = "thread-9-77777777-7777-4777-8777-777777777777-html";
    store_attachment(&state, id, ".html", b"<p>hi");
    let path = asset_path(
        &state,
        json!({
            "_tag": "attachment",
            "attachmentId": id,
            "fileName": "page.html",
            "mimeType": "text/html",
        }),
    )
    .await;

    let response = send(
        &app(&state),
        Request::get(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(head(&response, "content-type"), "application/octet-stream");
    assert_eq!(
        head(&response, "content-disposition"),
        "attachment; filename=\"page.html\""
    );
}

#[tokio::test]
async fn an_inline_svg_keeps_the_document_sandbox() {
    let (_root, state) = state_dir();
    let id = "thread-9-88888888-8888-4888-8888-888888888888-svg";
    store_attachment(
        &state,
        id,
        ".svg",
        b"<svg xmlns='http://www.w3.org/2000/svg'/>",
    );
    let path = asset_path(
        &state,
        json!({
            "_tag": "attachment",
            "attachmentId": id,
            "disposition": "inline",
            "mimeType": "image/svg+xml",
        }),
    )
    .await;

    let response = send(
        &app(&state),
        Request::get(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "content-type"), "image/svg+xml");
    assert_eq!(
        head(&response, "content-security-policy"),
        "default-src 'none'; style-src 'unsafe-inline'; sandbox"
    );
}

#[tokio::test]
async fn an_mcp_app_document_is_served_with_its_bootstraps() {
    let (_root, state) = state_dir();
    let id = "thread-9-99999999-9999-4999-8999-999999999999-html";
    store_attachment(
        &state,
        id,
        ".html",
        b"<!doctype html><html><body>app</body></html>",
    );
    let path = asset_path(
        &state,
        json!({
            "_tag": "attachment",
            "attachmentId": id,
            "disposition": "inline",
            "renderIntent": "mcp-app",
        }),
    )
    .await;

    let response = send(
        &app(&state),
        Request::get(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "content-type"), "text/html; charset=utf-8");
    assert_eq!(
        head(&response, "content-security-policy"),
        "sandbox allow-scripts allow-forms allow-popups allow-downloads"
    );
    let served = String::from_utf8(bytes(response).await).unwrap();
    assert!(served.starts_with("<!doctype html><script>(function(){var host=window.parent"));
    assert!(served.contains("t3-mcp-app-document"));
    assert!(served.contains("document.cookie"));
    assert!(served.contains("t3-color-scheme"));
    assert!(served.ends_with("<html><body>app</body></html>"));
}

#[tokio::test]
async fn a_video_attachment_is_never_cached() {
    let (_root, state) = state_dir();
    let id = "thread-9-aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa-mp4";
    store_attachment(&state, id, ".mp4", b"\x00\x00\x00 ftypisom");
    let path = asset_path(
        &state,
        json!({
            "_tag": "attachment",
            "attachmentId": id,
            "mimeType": "video/mp4",
        }),
    )
    .await;

    let response = send(
        &app(&state),
        Request::get(&path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "cache-control"), "private, no-store");
    assert_eq!(head(&response, "content-type"), "video/mp4");
}

#[tokio::test]
async fn an_asset_url_with_no_file_name_is_not_found() {
    let (_root, state) = state_dir();
    let router = app(&state);
    for case in ["/api/assets/", "/api/assets//name.png"] {
        let response = send(&router, Request::get(case).body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{case}");
    }
}

// ── Uploading through a minted upload URL ───────────────────────────

async fn upload_url(state_dir: &Path, payload: Value) -> (String, String) {
    let minted = mint(state_dir, "attachments.createUploadUrl", payload).await;
    (
        minted["relativeUrl"].as_str().unwrap().to_owned(),
        minted["attachmentId"].as_str().unwrap().to_owned(),
    )
}

fn upload(path: &str, body: &[u8]) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .body(Body::from(body.to_vec()))
        .unwrap()
}

#[tokio::test]
async fn an_uploaded_image_is_stored_where_its_asset_url_then_serves_it() {
    let (_root, state) = state_dir();
    let (path, attachment_id) = upload_url(
        &state,
        json!({
            "type": "image",
            "name": "shot.png",
            "mimeType": "image/png",
            "sizeBytes": PNG.len(),
        }),
    )
    .await;
    let router = app(&state);

    let stored = send(&router, upload(&path, PNG)).await;
    assert_eq!(stored.status(), StatusCode::NO_CONTENT);
    assert!(bytes(stored).await.is_empty());

    // The round trip: the upload lands under the id the claim fixed, and the
    // asset route finds it there.
    let served = send(
        &router,
        Request::get(
            &asset_path(
                &state,
                json!({"_tag": "attachment", "attachmentId": attachment_id}),
            )
            .await,
        )
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(head(&served, "content-type"), "image/png");
    assert_eq!(bytes(served).await, PNG);
}

#[tokio::test]
async fn an_upload_of_the_same_bytes_is_idempotent_and_a_collision_is_refused() {
    let (_root, state) = state_dir();
    let (path, _) = upload_url(
        &state,
        json!({
            "type": "file",
            "name": "notes.txt",
            "mimeType": "text/plain",
            "sizeBytes": 6,
        }),
    )
    .await;
    let router = app(&state);

    assert_eq!(
        send(&router, upload(&path, b"notes\n")).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&router, upload(&path, b"notes\n")).await.status(),
        StatusCode::NO_CONTENT
    );
    let collision = send(&router, upload(&path, b"other\n")).await;
    assert_eq!(collision.status(), StatusCode::CONFLICT);
    assert_eq!(bytes(collision).await, b"Attachment already uploaded.");
}

#[tokio::test]
async fn an_upload_must_be_exactly_the_claimed_size() {
    let (_root, state) = state_dir();
    let (path, _) = upload_url(
        &state,
        json!({
            "type": "image",
            "name": "shot.png",
            "mimeType": "image/png",
            "sizeBytes": 12,
        }),
    )
    .await;
    let router = app(&state);

    let mismatched_header = send(
        &router,
        Request::post(&path)
            .header(header::CONTENT_LENGTH, "11")
            .body(Body::from(vec![0_u8; 11]))
            .unwrap(),
    )
    .await;
    assert_eq!(mismatched_header.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bytes(mismatched_header).await,
        b"Content-Length must match the upload size."
    );

    // No header to check, so the body itself is counted.
    let short = send(
        &router,
        Request::post(&path)
            .body(Body::from(vec![0_u8; 5]))
            .unwrap(),
    )
    .await;
    assert_eq!(short.status(), StatusCode::BAD_REQUEST);
    assert_eq!(bytes(short).await, b"Body was 5 bytes, expected 12.");

    let long = send(
        &router,
        Request::post(&path)
            .body(Body::from(vec![0_u8; 40]))
            .unwrap(),
    )
    .await;
    assert_eq!(long.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_upload_token_must_be_one_signed_pair() {
    let (_root, state) = state_dir();
    let (path, _) = upload_url(
        &state,
        json!({
            "type": "image",
            "name": "shot.png",
            "mimeType": "image/png",
            "sizeBytes": 3,
        }),
    )
    .await;
    let token = path.strip_prefix("/api/attachments/upload/").unwrap();
    let (encoded, signature) = token.split_once('.').unwrap();
    let router = app(&state);

    for case in [
        format!("/api/attachments/upload/{token}.extra"),
        format!("/api/attachments/upload/{encoded}"),
        format!("/api/attachments/upload/{encoded}.{}", "a".repeat(43)),
        format!("/api/attachments/upload/.{signature}"),
        "/api/attachments/upload/".to_owned(),
    ] {
        let response = send(&router, upload(&case, b"abc")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{case}");
    }
}

#[tokio::test]
async fn an_expired_upload_claim_is_not_found() {
    let (_root, state) = state_dir();
    let claims = json!({
        "version": 1,
        "kind": "attachment-upload",
        "type": "image",
        "attachmentId": "pending-bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "name": "shot.png",
        "mimeType": "image/png",
        "sizeBytes": 3,
        "expiresAt": 1_700_000_000_000_i64,
    });
    let encoded = signer::base64_url_encode(claims.to_string().as_bytes());
    let signature = signer::sign(&state, &encoded).unwrap();
    let response = send(
        &app(&state),
        upload(
            &format!("/api/attachments/upload/{encoded}.{signature}"),
            b"abc",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// ── OAuth discovery documents ───────────────────────────────────────

async fn discovery(state_dir: &Path, path: &str, host: &str, https: bool) -> Value {
    let mut request = Request::get(path).header(header::HOST, host);
    if https {
        request = request.header("x-forwarded-proto", "https");
    }
    let response = send(&app(state_dir), request.body(Body::empty()).unwrap()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(head(&response, "content-type"), "application/json");
    serde_json::from_slice(&bytes(response).await).unwrap()
}

#[tokio::test]
async fn the_protected_resource_document_describes_this_environments_mcp_endpoint() {
    let (_root, state) = state_dir();
    let expected = json!({
        "resource": "http://127.0.0.1:43831/mcp",
        "authorization_servers": ["http://127.0.0.1:43831"],
        "scopes_supported": ["orchestration:read", "orchestration:operate"],
        "bearer_methods_supported": ["header"],
        "resource_name": "T3 Code",
    });
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        assert_eq!(
            discovery(&state, path, "127.0.0.1:43831", false).await,
            expected,
            "{path}"
        );
    }
    let forwarded = discovery(
        &state,
        "/.well-known/oauth-protected-resource",
        "t3.example",
        true,
    )
    .await;
    assert_eq!(forwarded["resource"], "https://t3.example/mcp");
}

#[tokio::test]
async fn the_authorization_server_document_names_the_groups_own_endpoints() {
    let (_root, state) = state_dir();
    let document = discovery(
        &state,
        "/.well-known/oauth-authorization-server",
        "127.0.0.1:43831",
        false,
    )
    .await;
    assert_eq!(
        document,
        json!({
            "issuer": "http://127.0.0.1:43831",
            "authorization_endpoint": "http://127.0.0.1:43831/oauth/mcp/authorize",
            "token_endpoint": "http://127.0.0.1:43831/oauth/mcp/token",
            "registration_endpoint": "http://127.0.0.1:43831/oauth/mcp/register",
            "revocation_endpoint": "http://127.0.0.1:43831/oauth/mcp/revoke",
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "scopes_supported": ["orchestration:read", "orchestration:operate"],
            "authorization_response_iss_parameter_supported": true,
        })
    );
}

/// The pinned samples the original TypeScript schemas are run against by
/// tools/verify-http-routes.mjs.
#[tokio::test]
async fn the_discovery_fixture_matches_what_the_routes_serve() {
    let (_root, state) = state_dir();
    let fixture: Value = serde_json::from_str(include_str!("../fixtures/http_routes-wire.json"))
        .expect("the fixture parses");
    for (name, sample) in fixture.as_object().expect("an object of samples") {
        let path = sample["path"].as_str().expect("a path");
        let served = discovery(&state, path, "127.0.0.1:43831", false).await;
        assert_eq!(served, sample["reply"], "{name}");
    }
}
