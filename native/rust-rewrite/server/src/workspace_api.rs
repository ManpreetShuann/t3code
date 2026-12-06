//! Isolated, loopback-only native workspace read mode. The regular app router
//! never registers these routes, and this mode has no cookie/browser sessions.

use std::{
    io::{self, Write},
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use t3_native_server::{
    git_index_inventory::FileByteComparison,
    local_workspace::{ApprovedWorkspace, ReadError},
    workspace_tree::{EntryKind, FileTreeNode, ProjectEntry, build_file_tree},
};
use tokio::{
    net::TcpListener,
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

const TREE_PATH: &str = "/api/native-workspace/tree";
const PREVIEW_PATH: &str = "/api/native-workspace/preview";
const GIT_COMPARE_PATH: &str = "/api/native-workspace/git-compare";
const MAX_NODES: usize = 64;
const MAX_PATH_BYTES: usize = 192;
const MAX_ACTIVE_READS: usize = 2;
const GIT_COMPARE_WAIT: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct Peer {
    authority: String,
    origin: String,
    token_hash: [u8; 32],
}

#[derive(Clone)]
struct Workspace {
    source: Arc<ApprovedWorkspace>,
    entries: Arc<[TreeEntry]>,
    reads: Arc<Semaphore>,
    git_compare: bool,
}

#[derive(Serialize)]
struct TreeEntry {
    path: String,
    kind: EntryKind,
    ignored: bool,
}

#[derive(Serialize)]
struct TreeReply<'a> {
    entries: &'a [TreeEntry],
}

#[derive(Serialize)]
struct PreviewReply {
    path: String,
    text: String,
    diff: Option<String>,
}

impl Workspace {
    fn open(root: &Path, files: &[String]) -> io::Result<Self> {
        let selected = files.iter().map(String::as_str).collect::<Vec<_>>();
        let workspace = ApprovedWorkspace::open(root, &selected).map_err(|error| match error {
            ReadError::InvalidRoot | ReadError::InvalidManifest => io::Error::new(
                io::ErrorKind::InvalidInput,
                "Workspace approval requires an absolute root and a valid explicit file manifest.",
            ),
            _ => io::Error::other("The approved workspace could not be opened safely."),
        })?;
        let supplied = workspace
            .paths()
            .map(|path| ProjectEntry {
                path,
                kind: EntryKind::File,
                ignored: false,
            })
            .collect::<Vec<_>>();
        let invalid_tree = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid approved workspace tree.",
            )
        };
        let tree = build_file_tree(&supplied).map_err(|_| invalid_tree())?;
        let mut entries = Vec::new();
        if !flatten(&tree, &mut entries) {
            return Err(invalid_tree());
        }
        Ok(Self {
            source: Arc::new(workspace),
            entries: entries.into(),
            reads: Arc::new(Semaphore::new(MAX_ACTIVE_READS)),
            git_compare: false,
        })
    }
}

fn flatten(nodes: &[FileTreeNode], entries: &mut Vec<TreeEntry>) -> bool {
    for node in nodes {
        if entries.len() == MAX_NODES {
            return false;
        }
        entries.push(TreeEntry {
            path: node.path.clone(),
            kind: node.kind,
            ignored: false,
        });
        if !flatten(node.children(), entries) {
            return false;
        }
    }
    true
}

fn token_hash(raw: &[u8]) -> Option<[u8; 32]> {
    (raw.len() == 64
        && raw
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && raw.iter().any(|byte| *byte != b'0'))
    .then(|| Sha256::digest(raw).into())
}

fn required_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

fn authenticate(peer: &Peer, headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers.contains_key(header::COOKIE)
        || required_header(headers, header::HOST) != Some(peer.authority.as_str())
        || required_header(headers, header::ORIGIN) != Some(peer.origin.as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let proof = required_header(headers, header::AUTHORIZATION)
        .and_then(|value| value.strip_prefix("Bearer "))
        .and_then(|value| token_hash(value.as_bytes()))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !bool::from(proof.ct_eq(&peer.token_hash)) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

async fn guard(State(peer): State<Peer>, request: Request, next: Next) -> Response {
    let mut response = match authenticate(&peer, request.headers()) {
        Err(status) => status.into_response(),
        Ok(()) if request.method() != Method::GET => {
            (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]).into_response()
        }
        Ok(()) => next.run(request).await,
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response
}

fn routes(workspace: Workspace, addr: SocketAddr, token_hash: [u8; 32]) -> Router {
    let peer = Peer {
        authority: addr.to_string(),
        origin: format!("http://{addr}"),
        token_hash,
    };
    let router = Router::new()
        .route(TREE_PATH, get(tree))
        .route(PREVIEW_PATH, get(preview));
    let router = if workspace.git_compare {
        router.route(GIT_COMPARE_PATH, get(git_compare))
    } else {
        router
    };
    router
        .with_state(workspace)
        .layer(middleware::from_fn_with_state(peer, guard))
}

async fn tree(State(workspace): State<Workspace>, uri: Uri) -> Response {
    if uri.query().is_some() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    Json(TreeReply {
        entries: &workspace.entries,
    })
    .into_response()
}

fn decode_query(query: &str) -> Option<String> {
    let input = query.strip_prefix("path=")?;
    if input.is_empty() || input.len() > 3 * MAX_PATH_BYTES {
        return None;
    }
    let mut input = input.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = input.next() {
        let byte = match byte {
            b'%' => {
                let high = char::from(input.next()?).to_digit(16)? as u8;
                let low = char::from(input.next()?).to_digit(16)? as u8;
                high << 4 | low
            }
            b'+' => b' ',
            b'&' | b'=' => return None,
            _ => byte,
        };
        if byte.is_ascii_control() || decoded.len() == MAX_PATH_BYTES {
            return None;
        }
        decoded.push(byte);
    }
    String::from_utf8(decoded).ok()
}

async fn preview(State(workspace): State<Workspace>, uri: Uri) -> Response {
    let Some(path) = uri.query().and_then(decode_query) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !workspace.source.paths().any(|approved| approved == path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(permit) = workspace.reads.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        workspace.source.read_text(&path).map(|text| PreviewReply {
            path,
            text,
            diff: None,
        })
    })
    .await;
    match result {
        Ok(Ok(reply)) => Json(reply).into_response(),
        Ok(Err(ReadError::NotApproved | ReadError::Unavailable)) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Ok(Err(ReadError::UnsafeFile | ReadError::TooLarge | ReadError::NonText)) => {
            StatusCode::UNPROCESSABLE_ENTITY.into_response()
        }
        _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[derive(Serialize)]
struct GitCompareReply {
    comparison: &'static str,
}

async fn git_compare(State(workspace): State<Workspace>, uri: Uri) -> Response {
    let Some(path) = uri.query().and_then(decode_query) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !workspace.source.paths().any(|approved| approved == path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(permit) = workspace.reads.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    wait_for_git_comparison(GIT_COMPARE_WAIT, permit, move || {
        workspace.source.compare_approved_index_bytes(&path)
    })
    .await
}

async fn wait_for_git_comparison(
    budget: Duration,
    permit: OwnedSemaphorePermit,
    compare: impl FnOnce() -> Result<FileByteComparison, ReadError> + Send + 'static,
) -> Response {
    let task = tokio::task::spawn_blocking(move || {
        // The permit belongs to the worker even after the client leaves.
        let _permit = permit;
        compare()
    });
    // A timeout drops only the join handle. This does not stop synchronous
    // I/O or free its slot. Any later result is discarded without logging.
    let result = match timeout(budget, task).await {
        Ok(result) => result,
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let comparison = match result {
        Ok(Ok(FileByteComparison::Match)) => "matches",
        Ok(Ok(FileByteComparison::Modified)) => "different",
        Ok(Ok(FileByteComparison::NotIndexed)) => "not_indexed",
        Ok(Ok(
            FileByteComparison::Unmerged
            | FileByteComparison::Symlink
            | FileByteComparison::Gitlink,
        )) => "unsupported",
        Ok(Err(ReadError::NotApproved)) => return StatusCode::NOT_FOUND.into_response(),
        Ok(Err(_)) => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    };
    Json(GitCompareReply { comparison }).into_response()
}

pub(super) async fn serve(
    addr: SocketAddr,
    root: &Path,
    files: &[String],
    git_compare: bool,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    if !addr.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Workspace mode requires a numeric loopback address.",
        ));
    }
    let token = std::env::var("T3_NATIVE_WORKSPACE_TOKEN")
        .ok()
        .and_then(|value| token_hash(value.as_bytes()))
        .ok_or(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Workspace mode requires a nonzero 64-character lowercase hex token.",
        ))?;
    let mut workspace = Workspace::open(root, files)?;
    workspace.git_compare = git_compare;
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    writeln!(io::stdout().lock(), "Workspace listening on {addr}")?;
    io::stdout().flush()?;
    axum::serve(listener, routes(workspace, addr, token))
        .with_graceful_shutdown(shutdown)
        .await
}

#[cfg(test)]
mod tests {
    use std::fs;

    use axum::body::{Body, to_bytes};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    const ADDRESS: &str = "[::1]:43108";
    const TOKEN: &str = "c3126786d8734a348a50b7e70c933a5bcce732174f29c85536495c46377b0ba1";

    fn request(uri: &str) -> axum::http::request::Builder {
        Request::builder()
            .uri(uri)
            .header(header::HOST, ADDRESS)
            .header(header::ORIGIN, format!("http://{ADDRESS}"))
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
    }

    async fn send(
        router: &Router,
        req: axum::http::request::Builder,
        expected: StatusCode,
    ) -> Response {
        let res = router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
        assert!(
            !res.headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
        res
    }

    async fn response_json(res: Response) -> Value {
        serde_json::from_slice(&to_bytes(res.into_body(), 8192).await.unwrap()).unwrap()
    }

    fn project(root: &Path) -> Router {
        let selected = [
            "src/release notes.md".into(),
            "src/oversized.txt".into(),
            "src/binary.txt".into(),
            "src/missing.md".into(),
        ];
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/release notes.md"), "release note\n").unwrap();
        fs::write(root.join("src/extra.txt"), "not approved\n").unwrap();
        fs::write(root.join("src/binary.txt"), b"\xff\0").unwrap();
        fs::write(root.join("src/oversized.txt"), "x".repeat(9 * 1024)).unwrap();
        routes(
            Workspace::open(root, &selected).unwrap(),
            ADDRESS.parse().unwrap(),
            token_hash(TOKEN.as_bytes()).unwrap(),
        )
    }

    #[test]
    fn valid_tokens_and_decoder() {
        assert!(token_hash(TOKEN.as_bytes()).is_some());
        for bad in [
            "",
            "abc",
            &TOKEN.to_uppercase(),
            &"0".repeat(64),
            &"z".repeat(64),
        ] {
            assert!(token_hash(bad.as_bytes()).is_none());
        }
        assert_eq!(
            decode_query("path=src%2Ffile+name.rs").as_deref(),
            Some("src/file name.rs")
        );
        for bad in [
            "x=a",
            "path=",
            "path=%0A",
            "path=%C3",
            "path=a&path=b",
            "path=a=b",
            "path=a%2",
            "path=a%GG",
            &format!("path={}", "a".repeat(MAX_PATH_BYTES + 1)),
        ] {
            assert_eq!(decode_query(bad), None, "{bad}");
        }
    }

    #[test]
    fn refuses_over_capacity_tree_and_file_directory_conflict() {
        let root = tempfile::tempdir().unwrap();
        let oversized = (0..9)
            .map(|n| format!("dir{n}/a/b/c/d/e/f/proj.rs"))
            .collect::<Vec<_>>();
        assert!(Workspace::open(root.path(), &oversized).is_err());
        assert!(
            Workspace::open(
                root.path(),
                &["parent.rs".into(), "parent.rs/nested.txt".into()],
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn exact_peer_and_credential_are_required_with_no_cookie_or_cors() {
        let root = tempfile::tempdir().unwrap();
        let app = project(root.path());
        let origin = format!("http://{ADDRESS}");
        let auth = format!("Bearer {TOKEN}");
        let mut cases = vec![
            (Request::builder().uri(TREE_PATH), StatusCode::FORBIDDEN),
            (
                Request::builder()
                    .uri(TREE_PATH)
                    .header(header::HOST, ADDRESS),
                StatusCode::FORBIDDEN,
            ),
            (
                Request::builder()
                    .uri(TREE_PATH)
                    .header(header::HOST, ADDRESS)
                    .header(header::ORIGIN, &origin),
                StatusCode::UNAUTHORIZED,
            ),
            (
                Request::builder()
                    .uri(TREE_PATH)
                    .header(header::HOST, "[::1]:43109")
                    .header(header::ORIGIN, &origin)
                    .header(header::AUTHORIZATION, &auth),
                StatusCode::FORBIDDEN,
            ),
            (
                Request::builder()
                    .uri(TREE_PATH)
                    .header(header::HOST, ADDRESS)
                    .header(header::ORIGIN, "https://foreign.invalid")
                    .header(header::AUTHORIZATION, &auth),
                StatusCode::FORBIDDEN,
            ),
        ];
        for name in [header::HOST, header::ORIGIN, header::AUTHORIZATION] {
            let expected = if name == header::AUTHORIZATION {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::FORBIDDEN
            };
            cases.push((request(TREE_PATH).header(name, "duplicate"), expected));
        }
        cases.push((
            request(TREE_PATH).header(header::COOKIE, "unused=1"),
            StatusCode::FORBIDDEN,
        ));
        cases.push((
            Request::builder()
                .uri(TREE_PATH)
                .header(header::HOST, ADDRESS)
                .header(header::ORIGIN, &origin)
                .header(header::AUTHORIZATION, format!("Bearer {}", "d".repeat(64))),
            StatusCode::UNAUTHORIZED,
        ));
        for (req, expected) in cases {
            send(&app, req, expected).await;
        }
        for method in [Method::POST, Method::PUT, Method::HEAD, Method::OPTIONS] {
            let res = send(
                &app,
                request(TREE_PATH).method(method),
                StatusCode::METHOD_NOT_ALLOWED,
            )
            .await;
            assert_eq!(res.headers()[header::ALLOW], "GET");
        }
    }

    #[tokio::test]
    async fn lists_only_manifest_topology_and_reads_bounded_relative_source() {
        let root = tempfile::tempdir().unwrap();
        let app = project(root.path());
        let res = send(&app, request(TREE_PATH), StatusCode::OK).await;
        assert_eq!(
            response_json(res).await,
            json!({"entries": [
                {"path": "src", "kind": "directory", "ignored": false},
                {"path": "src/binary.txt", "kind": "file", "ignored": false},
                {"path": "src/missing.md", "kind": "file", "ignored": false},
                {"path": "src/oversized.txt", "kind": "file", "ignored": false},
                {"path": "src/release notes.md", "kind": "file", "ignored": false},
            ]})
        );
        for spelling in ["src%2Frelease%20notes.md", "src/release+notes.md"] {
            let res = send(
                &app,
                request(&format!("{PREVIEW_PATH}?path={spelling}")),
                StatusCode::OK,
            )
            .await;
            assert_eq!(
                response_json(res).await,
                json!({"path": "src/release notes.md", "text": "release note\n", "diff": null})
            );
        }
        for not_found in [
            "/.well-known/t3/environment".into(),
            format!("{PREVIEW_PATH}?path=src/extra.txt"),
            format!("{PREVIEW_PATH}?path=src/missing.md"),
            format!("{PREVIEW_PATH}?path=%2Fsrc%2Fextra.txt"),
        ] {
            send(&app, request(&not_found), StatusCode::NOT_FOUND).await;
        }
        for malformed in [
            format!("{TREE_PATH}?unexpected=true"),
            PREVIEW_PATH.into(),
            format!("{PREVIEW_PATH}?path=x%00"),
            format!("{PREVIEW_PATH}?path=src/missing.md&path=src/extra.txt"),
        ] {
            send(&app, request(&malformed), StatusCode::BAD_REQUEST).await;
        }
        for unsupported in ["src/oversized.txt", "src/binary.txt"] {
            send(
                &app,
                request(&format!("{PREVIEW_PATH}?path={unsupported}")),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await;
        }
    }

    #[tokio::test]
    async fn timed_out_comparison_keeps_the_read_slot_until_worker_returns() {
        use std::sync::mpsc;
        use tokio::sync::oneshot;

        let slots = Arc::new(Semaphore::new(1));
        let permit = slots.clone().try_acquire_owned().unwrap();
        let (started, started_rx) = oneshot::channel();
        let (finish, finished_rx) = mpsc::channel();
        let response = tokio::spawn(wait_for_git_comparison(
            Duration::from_millis(30),
            permit,
            move || {
                started.send(()).unwrap();
                // The generated worker cannot finish until the test releases
                // it (or the test unwinds and drops the sender).
                finished_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(FileByteComparison::Modified)
            },
        ));
        timeout(Duration::from_secs(2), started_rx)
            .await
            .unwrap()
            .unwrap();
        let response = timeout(Duration::from_secs(2), response)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
        assert!(to_bytes(response.into_body(), 32).await.unwrap().is_empty());
        assert!(slots.clone().try_acquire_owned().is_err());
        finish.send(()).unwrap();
        let _released = timeout(Duration::from_secs(2), slots.acquire())
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn comparison_error_mapping_stays_empty_and_distinguishes_unapproved_from_unsafe() {
        let slots = Arc::new(Semaphore::new(1));
        for (result, status) in [
            (ReadError::NotApproved, StatusCode::NOT_FOUND),
            (ReadError::UnsafeFile, StatusCode::UNPROCESSABLE_ENTITY),
            (ReadError::Unavailable, StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let permit = slots.clone().try_acquire_owned().unwrap();
            let response =
                wait_for_git_comparison(GIT_COMPARE_WAIT, permit, move || Err(result)).await;
            assert_eq!(response.status(), status);
            assert!(to_bytes(response.into_body(), 32).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn comparison_denials_do_not_acquire_or_wait_for_a_file_read_slot() {
        let root = tempfile::tempdir().unwrap();
        let mut workspace = Workspace::open(root.path(), &["generated.rs".into()]).unwrap();
        let held = workspace
            .reads
            .clone()
            .try_acquire_many_owned(MAX_ACTIVE_READS as u32)
            .unwrap();
        let addr = ADDRESS.parse().unwrap();
        let proof = token_hash(TOKEN.as_bytes()).unwrap();
        let approved = format!("{GIT_COMPARE_PATH}?path=generated.rs");
        let disabled = routes(workspace.clone(), addr, proof);
        send(&disabled, request(&approved), StatusCode::NOT_FOUND).await;

        workspace.git_compare = true;
        let enabled = routes(workspace, addr, proof);
        send(
            &enabled,
            request(&approved).header(header::COOKIE, "not-used=1"),
            StatusCode::FORBIDDEN,
        )
        .await;
        send(
            &enabled,
            request(&approved).method(Method::HEAD),
            StatusCode::METHOD_NOT_ALLOWED,
        )
        .await;
        send(
            &enabled,
            request(&format!("{GIT_COMPARE_PATH}?path=outside.rs")),
            StatusCode::NOT_FOUND,
        )
        .await;
        send(&enabled, request(GIT_COMPARE_PATH), StatusCode::BAD_REQUEST).await;
        send(
            &enabled,
            request(&approved),
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await;
        // The existing tree endpoint does not use the compare wait budget.
        send(&enabled, request(TREE_PATH), StatusCode::OK).await;
        drop(held);
    }
}
