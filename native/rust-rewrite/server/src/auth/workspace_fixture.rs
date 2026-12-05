//! Authenticated metadata for the disposable native workspace preview.
//! Nothing in this route accesses a real workspace or opens a file.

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

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new().route(PATH, get(list))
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

async fn list(State(auth): State<BrowserAuth>, headers: HeaderMap, uri: Uri) -> Response {
    if !auth.local_request(&headers) {
        return no_store(StatusCode::FORBIDDEN);
    }
    if auth.test_thread.is_none() {
        return no_store(StatusCode::NOT_FOUND);
    }
    {
        let Ok(state) = auth.shared.state.lock() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        let Some(session) =
            authenticated_session(&state, &headers, &auth.shared.cookie_name, Instant::now())
        else {
            return denied();
        };
        if !session.response().scopes.contains(&"orchestration:read") {
            return no_store(StatusCode::FORBIDDEN);
        }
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
        let res = router
            .oneshot(
                Request::get(PATH)
                    .header(header::HOST, HOST)
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::COOKIE, cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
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
}
