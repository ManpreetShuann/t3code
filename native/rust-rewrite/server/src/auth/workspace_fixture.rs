//! Authenticated, synthetic metadata and file contents for the native preview.
//! Neither route accesses a real workspace or opens a file.

use std::time::Instant;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
    routing::get,
};
use serde::Serialize;

use super::{BrowserAuth, authenticated_session, denied, no_store};
use crate::workspace_tree::{EntryKind, FileTreeNode, ProjectEntry, build_file_tree};

const PATH: &str = "/api/native-test/workspace-tree";
const PREVIEW_PATH: &str = "/api/native-test/workspace-preview";
const MAX_ENCODED_PATH_BYTES: usize = 96;
const README_TEXT: &str = "# Sample project\n\nPreview workspace for native T3 Code.\n";
const README_DIFF: &str = concat!(
    "diff --git a/README.md b/README.md\n",
    "--- a/README.md\n",
    "+++ b/README.md\n",
    "@@ -1 +1,3 @@\n",
    " # Sample project\n",
    "+\n",
    "+Preview workspace for native T3 Code.\n",
);

const ENTRIES: &[(&str, EntryKind, bool)] = &[
    ("src", EntryKind::Directory, false),
    ("src/lib.rs", EntryKind::File, false),
    ("src/main.rs", EntryKind::File, false),
    ("tests", EntryKind::Directory, false),
    ("tests/preview.rs", EntryKind::File, false),
    ("Cargo.toml", EntryKind::File, false),
    ("README.md", EntryKind::File, false),
    ("target", EntryKind::Directory, true),
    ("target/demo.txt", EntryKind::File, true),
];

#[derive(Serialize)]
struct WorkspaceEntry<'a> {
    path: &'a str,
    kind: EntryKind,
    ignored: bool,
}

#[derive(Serialize)]
struct WorkspaceEntries<'a> {
    entries: Vec<WorkspaceEntry<'a>>,
}

#[derive(Serialize)]
struct WorkspacePreview {
    path: &'static str,
    text: &'static str,
    diff: Option<&'static str>,
}

const PREVIEWS: &[WorkspacePreview] = &[
    WorkspacePreview {
        path: "src/lib.rs",
        text: "pub fn message() -> &'static str {\n    \"Hello from the sample project!\"\n}\n",
        diff: None,
    },
    WorkspacePreview {
        path: "src/main.rs",
        text: "fn main() {\n    println!(\"{}\", sample_project::message());\n}\n",
        diff: None,
    },
    WorkspacePreview {
        path: "tests/preview.rs",
        text: "#[test]\nfn sample_message() {\n    assert_eq!(sample_project::message(), \"Hello from the sample project!\");\n}\n",
        diff: None,
    },
    WorkspacePreview {
        path: "Cargo.toml",
        text: "[package]\nname = \"sample-project\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        diff: None,
    },
    WorkspacePreview {
        path: "README.md",
        text: README_TEXT,
        diff: Some(README_DIFF),
    },
    WorkspacePreview {
        path: "target/demo.txt",
        text: "Synthetic ignored output.\n",
        diff: None,
    },
];

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route(PATH, get(list))
        .route(PREVIEW_PATH, get(preview))
}

fn fixture_tree() -> Result<Vec<FileTreeNode>, crate::workspace_tree::ProjectionError> {
    let entries = ENTRIES
        .iter()
        .map(|&(path, kind, ignored)| ProjectEntry {
            path,
            kind,
            ignored,
        })
        .collect::<Vec<_>>();
    build_file_tree(&entries)
}

fn append_entries<'a>(nodes: &'a [FileTreeNode], entries: &mut Vec<WorkspaceEntry<'a>>) {
    for node in nodes {
        entries.push(WorkspaceEntry {
            path: &node.path,
            kind: node.kind,
            ignored: node.ignored,
        });
        append_entries(node.children(), entries);
    }
}

fn read_denial(auth: &BrowserAuth, headers: &HeaderMap) -> Option<Response> {
    if !auth.local_request(headers) {
        return Some(no_store(StatusCode::FORBIDDEN));
    }
    if auth.test_thread.is_none() {
        return Some(no_store(StatusCode::NOT_FOUND));
    }
    let Ok(state) = auth.shared.state.lock() else {
        return Some(no_store(StatusCode::SERVICE_UNAVAILABLE));
    };
    let Some(session) =
        authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
    else {
        return Some(denied());
    };
    if !session.response().scopes.contains(&"orchestration:read") {
        return Some(no_store(StatusCode::FORBIDDEN));
    }
    None
}

async fn list(State(auth): State<BrowserAuth>, headers: HeaderMap, uri: Uri) -> Response {
    if let Some(response) = read_denial(&auth, &headers) {
        return response;
    }
    // This route accepts no caller-selected path, profile, or search input.
    if uri.query().is_some() {
        return no_store(StatusCode::BAD_REQUEST);
    }
    let Ok(tree) = fixture_tree() else {
        return no_store(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let mut entries = Vec::with_capacity(ENTRIES.len());
    append_entries(&tree, &mut entries);
    no_store(Json(WorkspaceEntries { entries }))
}

// This query is an exact fixture ID lookup, not a filesystem path resolver.
// Parse one bounded parameter, rejecting extra keys, malformed escapes and
// lossy URL decoding. Even decoded identifiers are never sent to a filesystem.
fn preview_id(query: Option<&str>) -> Option<String> {
    let encoded = query?.strip_prefix("path=")?;
    if encoded.is_empty() || encoded.len() > MAX_ENCODED_PATH_BYTES {
        return None;
    }
    let mut bytes = encoded.bytes();
    let mut decoded = Vec::with_capacity(encoded.len());
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)? as u8;
                let low = char::from(bytes.next()?).to_digit(16)? as u8;
                (high << 4) | low
            }
            b'&' | b'=' | b'+' => return None,
            _ => byte,
        });
    }
    let id = String::from_utf8(decoded).ok()?;
    (!id.chars().any(char::is_control)).then_some(id)
}

async fn preview(State(auth): State<BrowserAuth>, headers: HeaderMap, uri: Uri) -> Response {
    if let Some(response) = read_denial(&auth, &headers) {
        return response;
    }
    let Some(id) = preview_id(uri.query()) else {
        return no_store(StatusCode::BAD_REQUEST);
    };
    let Some(file) = PREVIEWS.iter().find(|file| file.path == id) else {
        return no_store(StatusCode::NOT_FOUND);
    };
    no_store(Json(file))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, header},
    };
    use serde_json::{Value, json};
    use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::*;

    const HOST: &str = "127.0.0.1:43831";
    const ORIGIN: &str = "http://127.0.0.1:43831";
    const NONCE: &str = "6bb57e5f74c841e8a8c9531b166f952e677587a1eacf45a5c1d79c9d2535c932";

    async fn sign_in(router: &Router) -> String {
        let res = router
            .clone()
            .oneshot(
                Request::post(AUTH_BROWSER_SESSION_PATH)
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"credential": NONCE}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn default_server_does_not_expose_the_fixture_even_with_cookie() {
        let auth = BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(NONCE)).unwrap();
        let router = crate::auth::routes(auth);
        let cookie = sign_in(&router).await;
        for uri in [PATH, "/api/native-test/workspace-preview?path=README.md"] {
            let res = router
                .clone()
                .oneshot(
                    Request::get(uri)
                        .header(header::HOST, HOST)
                        .header(header::ORIGIN, ORIGIN)
                        .header(header::COOKIE, &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND);
            assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
        }
    }

    #[tokio::test]
    async fn read_cookie_receives_only_the_fixed_workspace_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let auth = BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(NONCE))
            .unwrap()
            .with_test_thread_fixture(dir.path(), false)
            .unwrap();
        let router = crate::auth::routes(auth);
        let res = router
            .clone()
            .oneshot(
                Request::get(PATH)
                    .header(header::HOST, HOST)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        let cookie = sign_in(&router).await;
        for (host, origins) in [
            ("localhost:43831", vec![ORIGIN]),
            (HOST, vec!["https://foreign.invalid"]),
            (HOST, vec![ORIGIN, ORIGIN]),
        ] {
            let mut req = Request::get(PATH)
                .header(header::HOST, host)
                .header(header::COOKIE, &cookie);
            for origin in origins {
                req = req.header(header::ORIGIN, origin);
            }
            let res = router
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN);
            assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
        }
        let res = router
            .clone()
            .oneshot(
                Request::get(format!("{PATH}?path=outside"))
                    .header(header::HOST, HOST)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);

        let expected = json!({"entries":[
            {"path":"src","kind":"directory","ignored":false},
            {"path":"src/lib.rs","kind":"file","ignored":false},
            {"path":"src/main.rs","kind":"file","ignored":false},
            {"path":"target","kind":"directory","ignored":true},
            {"path":"target/demo.txt","kind":"file","ignored":true},
            {"path":"tests","kind":"directory","ignored":false},
            {"path":"tests/preview.rs","kind":"file","ignored":false},
            {"path":"Cargo.toml","kind":"file","ignored":false},
            {"path":"README.md","kind":"file","ignored":false}
        ]});
        // Native requests omit Origin; browser requests supply the exact local one.
        for origin in [None, Some(ORIGIN)] {
            let mut req = Request::get(PATH)
                .header(header::HOST, HOST)
                .header(header::COOKIE, &cookie);
            if let Some(origin) = origin {
                req = req.header(header::ORIGIN, origin);
            }
            let res = router
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
            let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
        }
        let res = router
            .oneshot(
                Request::post(PATH)
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::COOKIE, &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn previews_are_read_only_and_serve_only_exact_fixture_files() {
        let dir = tempfile::tempdir().unwrap();
        let auth = BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), Some(NONCE))
            .unwrap()
            .with_test_thread_fixture(dir.path(), false)
            .unwrap();
        let router = crate::auth::routes(auth);
        let cookie = sign_in(&router).await;
        let readme = format!("{PREVIEW_PATH}?path=README.md");

        for (host, origin, with_cookie, expected) in [
            (HOST, ORIGIN, false, StatusCode::UNAUTHORIZED),
            ("localhost:43831", ORIGIN, true, StatusCode::FORBIDDEN),
            (HOST, "https://foreign.invalid", true, StatusCode::FORBIDDEN),
        ] {
            let mut request = Request::get(&readme)
                .header(header::HOST, host)
                .header(header::ORIGIN, origin);
            if with_cookie {
                request = request.header(header::COOKIE, &cookie);
            }
            let response = router
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
        }

        let request = |uri: &str| {
            Request::get(uri)
                .header(header::HOST, HOST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap()
        };
        let oversized = format!("?path={}", "a".repeat(MAX_ENCODED_PATH_BYTES + 1));
        for suffix in [
            "",
            "?path=",
            "?name=README.md",
            "?path=README.md&path=Cargo.toml",
            "?path=README.md&diff=1",
            "?path=README.md&",
            "?path=README.md%",
            "?path=%GG",
            "?path=%FF",
            "?path=%00README.md",
            oversized.as_str(),
        ] {
            let res = router
                .clone()
                .oneshot(request(&format!("{PREVIEW_PATH}{suffix}")))
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{suffix}");
            assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
        }
        for id in [
            "src",
            "missing.txt",
            "readme.md",
            "src%252Flib.rs",
            "%2FREADME.md",
            "src%2F..%2FREADME.md",
        ] {
            let res = router
                .clone()
                .oneshot(request(&format!("{PREVIEW_PATH}?path={id}")))
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{id}");
        }

        let file_paths = ENTRIES
            .iter()
            .filter_map(|&(path, kind, _)| (kind == EntryKind::File).then_some(path))
            .collect::<Vec<_>>();
        assert_eq!(
            file_paths,
            PREVIEWS.iter().map(|file| file.path).collect::<Vec<_>>()
        );
        for file in PREVIEWS {
            let id = file.path.replace('/', "%2F");
            let res = router
                .clone()
                .oneshot(request(&format!("{PREVIEW_PATH}?path={id}")))
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK, "{id}");
            assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
            let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"path": file.path, "text": file.text, "diff": file.diff}),
            );
        }
        let mut post = request(&readme);
        *post.method_mut() = axum::http::Method::POST;
        assert_eq!(
            router.oneshot(post).await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED,
        );
    }
}
