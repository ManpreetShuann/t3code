//! Scoped thread detail, transcript, bounded snapshot, and anchored history.
//! These routes are never mounted for the ordinary application or a static lane.

use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use serde_json::json;

use super::{
    BrowserAuth, EventShellLane, authenticated_session, denied, event_phase_is_current, no_store,
    resolve_event_lane, unique_header,
};
use crate::services::orch_engine::{
    bound_acp_http::{OriginalThreadView, original_single_history_for_owner},
    bound_acp_original_bounded::BoundAcpOriginalBounded,
};

const PROTOCOL: HeaderName = HeaderName::from_static("x-t3-orchestration-protocol");
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const READ_LIMIT: Duration = Duration::from_secs(5);

pub(super) fn routes() -> Router<BrowserAuth> {
    Router::new()
        .route("/api/orchestration/threads/{threadId}", get(detail))
        .route(
            "/api/orchestration/threads/{threadId}/transcript",
            get(transcript),
        )
        .route(
            "/api/orchestration/threads/{threadId}/bounded",
            get(bounded),
        )
        .route(
            "/api/orchestration/threads/{threadId}/history",
            get(history),
        )
}

async fn detail(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(&auth, request, View::Detail).await
}

async fn transcript(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(&auth, request, View::Transcript).await
}

async fn bounded(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(&auth, request, View::Bounded).await
}

async fn history(State(auth): State<BrowserAuth>, request: Request) -> Response {
    read(&auth, request, View::History).await
}

#[derive(Clone, Copy)]
enum View {
    Detail,
    Transcript,
    Bounded,
    History,
}

impl View {
    fn suffix(self) -> &'static str {
        match self {
            Self::Detail => "",
            Self::Transcript => "/transcript",
            Self::Bounded => "/bounded",
            Self::History => "/history",
        }
    }
}

/// Browser fetches of same-origin GETs need not include Origin. Preserve the
/// existing explicit-origin policy outside the stock-cookie fixture.
fn allow_read_origin(headers: &HeaderMap, expected_origin: &str, stock_cookie: bool) -> bool {
    let origin = unique_header(headers, header::ORIGIN);
    if !stock_cookie {
        return origin == Some(Some(expected_origin));
    }
    match (origin, unique_header(headers, FETCH_SITE)) {
        (Some(Some(origin)), Some(None | Some("same-origin"))) => origin == expected_origin,
        (Some(None), Some(Some("same-origin"))) => true,
        _ => false,
    }
}

async fn read(auth: &BrowserAuth, request: Request, view: View) -> Response {
    if request.method() != Method::GET {
        return no_store((StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET")]));
    }
    let headers = request.headers();
    #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
    let stock_cookie = auth.private_stock_cookie_upgrade && auth.phased_discovery.is_some();
    #[cfg(not(all(target_os = "linux", feature = "private-first-message-fixture")))]
    let stock_cookie = false;
    if request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || !auth.local_request(headers)
        || !allow_read_origin(headers, &auth.shared.origin, stock_cookie)
    {
        return no_store(StatusCode::FORBIDDEN);
    }
    if headers.contains_key(header::AUTHORIZATION) || headers.contains_key("dpop") {
        return denied();
    }
    let Some(outer) = auth
        .project_rpc_event_shell
        .as_ref()
        .filter(|lane| matches!(lane.as_ref(), EventShellLane::Phased(_)))
    else {
        return no_store(StatusCode::NOT_FOUND);
    };
    let (parent, expiry, selected) = {
        let Ok(state) = auth.shared.state.lock() else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        let Some(session) =
            authenticated_session(&state, headers, &auth.shared.cookie_name, Instant::now())
                .filter(|session| outer.allowed_session(session))
        else {
            return denied();
        };
        let Some(selected) = resolve_event_lane(outer, &state) else {
            return no_store(StatusCode::SERVICE_UNAVAILABLE);
        };
        (session.id, session.deadline, selected)
    };
    if unique_header(headers, PROTOCOL) != Some(Some("2")) {
        return no_store((
            StatusCode::UPGRADE_REQUIRED,
            Json(json!({
                "code": "orchestration_protocol_incompatible",
                "message": "Update this client to one that supports orchestration protocol 2.",
                "orchestrationProtocolVersion": 2,
            })),
        ));
    }
    // The create phase owns a live thread, possibly before it has a peer or
    // history. A 404 would make the original client think it was deleted.
    let EventShellLane::BoundDispatch { lane, .. } = selected.as_ref() else {
        return no_store(StatusCode::SERVICE_UNAVAILABLE);
    };
    let owner = lane.owner_for_read();
    let thread = owner.thread().as_str();
    if request.uri().path() != format!("/api/orchestration/threads/{thread}{}", view.suffix()) {
        return no_store(StatusCode::NOT_FOUND);
    }
    let Ok(cursor) = read_query(view, request.uri().query()) else {
        return no_store(StatusCode::BAD_REQUEST);
    };
    let cursor = cursor.map(str::to_owned);
    let live = || {
        auth.shared.state.lock().is_ok_and(|state| {
            event_phase_is_current(&state, outer, &selected)
                && state.session.as_ref().is_some_and(|session| {
                    session.id == parent
                        && session.deadline == expiry
                        && expiry > Instant::now()
                        && selected.allowed_session(session)
                })
        })
    };
    let deadline = tokio::time::Instant::from_std(expiry.min(Instant::now() + READ_LIMIT));
    let result = tokio::time::timeout_at(deadline, async {
        if !matches!(to_bytes(request.into_body(), 0).await, Ok(bytes) if bytes.is_empty()) {
            return no_store(StatusCode::BAD_REQUEST);
        }
        if !live() {
            return denied();
        }
        match cursor.as_deref() {
            Some(cursor) => original_single_history_for_owner(owner, cursor).await,
            None => match owner.original_bounded().await {
                Ok(BoundAcpOriginalBounded::Completed(snapshot))
                    if snapshot["projection"]["thread"]["id"].as_str() == Some(thread) =>
                {
                    let projector = match view {
                        View::Detail => OriginalThreadView::Detail,
                        View::Transcript => OriginalThreadView::Transcript,
                        View::Bounded => OriginalThreadView::Bounded,
                        View::History => return no_store(StatusCode::BAD_REQUEST),
                    };
                    match projector.project(*snapshot, thread) {
                        Some(body) => no_store(Json(body)),
                        None => no_store(StatusCode::CONFLICT),
                    }
                }
                #[cfg(all(target_os = "linux", feature = "private-first-message-fixture"))]
                Ok(BoundAcpOriginalBounded::Absent)
                    if stock_cookie
                        && matches!(view, View::Bounded)
                        && owner.generated_client_send_enabled() =>
                {
                    match owner.original_generated_pristine_bounded().await {
                        Ok(snapshot)
                            if snapshot["projection"]["thread"]["id"].as_str() == Some(thread)
                                && live() =>
                        {
                            match OriginalThreadView::Bounded.project(snapshot, thread) {
                                Some(body) => no_store(Json(body)),
                                None => no_store(StatusCode::CONFLICT),
                            }
                        }
                        _ => no_store(StatusCode::CONFLICT),
                    }
                }
                // No Send receipt yet is not evidence the existing thread was
                // deleted. Pending/interrupted projections are not proved here.
                _ => no_store(StatusCode::CONFLICT),
            },
        }
    })
    .await;
    if !live() {
        return denied();
    }
    match result {
        Ok(response) => response,
        Err(_) => no_store(StatusCode::REQUEST_TIMEOUT),
    }
}

// The pinned loader asks for representation/defer hints. The verified owner
// has only plain local message items and no work items to defer. Sending the
// complete uncompressed schema is valid; do not advertise an ID/body table.
fn read_query(view: View, query: Option<&str>) -> Result<Option<&str>, ()> {
    let Some(query) = query else {
        return match view {
            View::Detail | View::Transcript | View::Bounded => Ok(None),
            View::History => Err(()),
        };
    };
    if matches!(view, View::Detail | View::Transcript) {
        return Err(());
    }
    let mut seen: u8 = 0;
    let mut cursor = None;
    for part in query.split('&') {
        let (key, value) = part.split_once('=').ok_or(())?;
        let bit = match (view, key) {
            (View::History, "cursor") if !value.is_empty() && value.len() <= 4096 => {
                cursor = Some(value);
                1
            }
            (_, "compactIds") if value == "1" => 2,
            (_, "deferWork") if value == "1" => 4,
            (View::Bounded, "compactTurnItems") if value == "1" => 8,
            (View::Bounded, "dedupeBodies") if value == "1" => 16,
            _ => return Err(()),
        };
        if seen & bit != 0 {
            return Err(());
        }
        seen |= bit;
    }
    if matches!(view, View::History) && cursor.is_none() {
        return Err(());
    }
    Ok(cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_cookie_bound_reads_require_exact_origin_or_same_origin_fetch_metadata() {
        const EXPECTED: &str = "http://127.0.0.1:19724";
        let headers = |origin: &[&'static str], fetch_site: &[&'static str]| {
            let mut headers = HeaderMap::new();
            for value in origin {
                headers.append(header::ORIGIN, header::HeaderValue::from_static(value));
            }
            for value in fetch_site {
                headers.append(FETCH_SITE, header::HeaderValue::from_static(value));
            }
            headers
        };
        for (origin, site, generated_ok, existing_ok) in [
            (&[][..], &[][..], false, false),
            (&[], &["same-origin"], true, false),
            (&[EXPECTED], &[], true, true),
            (&[EXPECTED], &["same-origin"], true, true),
            (&["http://foreign.invalid"], &["same-origin"], false, false),
            (&["null"], &["same-origin"], false, false),
            (&[EXPECTED, EXPECTED], &["same-origin"], false, false),
            (&[EXPECTED], &["cross-site"], false, true),
            (&[], &["same-site"], false, false),
            (&[], &["same-origin", "same-origin"], false, false),
            (&[EXPECTED], &["same-origin", "same-origin"], false, true),
            (&[], &["same-origin, cross-site"], false, false),
        ] {
            let request = headers(origin, site);
            assert_eq!(allow_read_origin(&request, EXPECTED, true), generated_ok);
            assert_eq!(allow_read_origin(&request, EXPECTED, false), existing_ok);
        }
    }

    #[test]
    fn accepts_only_known_hints_and_one_history_cursor() {
        assert_eq!(read_query(View::Bounded, None), Ok(None));
        for view in [View::Detail, View::Transcript] {
            assert_eq!(read_query(view, None), Ok(None));
            assert_eq!(read_query(view, Some("compactIds=1")), Err(()));
            assert_eq!(read_query(view, Some("cursor=YQ")), Err(()));
        }
        assert_eq!(
            read_query(
                View::Bounded,
                Some("compactTurnItems=1&dedupeBodies=1&compactIds=1&deferWork=1")
            ),
            Ok(None)
        );
        assert_eq!(
            read_query(View::History, Some("cursor=YQ&compactIds=1&deferWork=1")),
            Ok(Some("YQ"))
        );
        for query in [
            None,
            Some("cursor="),
            Some("cursor=YQ&cursor=Yg"),
            Some("cursor=YQ&view=work"),
            Some("cursor=YQ&throughEntryId=t"),
            Some("cursor=YQ&compactIds=1&compactIds=1"),
            Some("cursor=YQ&detach=1"),
        ] {
            assert_eq!(read_query(View::History, query), Err(()));
        }
        assert_eq!(read_query(View::Bounded, Some("cursor=YQ")), Err(()));
    }
}

#[cfg(test)]
pub(super) mod wire_test {
    use std::net::SocketAddr;

    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use serde_json::{Value, json};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        time::{Duration, sleep, timeout},
    };

    pub(in crate::auth) async fn get(
        addr: SocketAddr,
        path: &str,
        cookie: Option<&str>,
        authorization: bool,
    ) -> (u16, Vec<u8>) {
        let cookie = cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"));
        let auth = if authorization {
            "Authorization: Bearer inert-unapproved\r\n"
        } else {
            ""
        };
        let mut wire = TcpStream::connect(addr).await.unwrap();
        wire.write_all(
            format!(
                "GET {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nX-T3-Orchestration-Protocol: 2\r\nConnection: close\r\n{cookie}{auth}\r\n"
            ).as_bytes(),
        )
        .await
        .unwrap();
        let mut bytes = Vec::new();
        wire.take(300 * 1024).read_to_end(&mut bytes).await.unwrap();
        let body = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let headers = std::str::from_utf8(&bytes[..body]).unwrap();
        let status: u16 = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert!(headers.to_ascii_lowercase().contains("cache-control:"));
        assert!(headers.to_ascii_lowercase().contains("no-store"));
        (status, bytes[body..].to_vec())
    }

    fn thread_path(thread: &str, part: &str) -> String {
        format!("/api/orchestration/threads/{thread}/{part}")
    }

    pub(in crate::auth) async fn before_activation(addr: SocketAddr, cookie: &str, thread: &str) {
        let path = thread_path(thread, "bounded");
        assert_eq!(get(addr, &path, Some(cookie), false).await.0, 503);
    }

    pub(in crate::auth) async fn before_reply(addr: SocketAddr, cookie: &str, thread: &str) {
        let path = thread_path(thread, "bounded");
        assert_eq!(get(addr, &path, None, false).await.0, 401);
        assert_eq!(get(addr, &path, Some(cookie), true).await.0, 401);
        assert_eq!(get(addr, &path, Some(cookie), false).await.0, 409);
        let detail = format!("/api/orchestration/threads/{thread}");
        for path in [&detail, &thread_path(thread, "transcript")] {
            assert_eq!(get(addr, path, None, false).await.0, 401);
            assert_eq!(get(addr, path, Some(cookie), true).await.0, 401);
            assert_eq!(get(addr, path, Some(cookie), false).await.0, 409);
        }
        let other = thread_path("another-thread", "bounded");
        assert_eq!(get(addr, &other, Some(cookie), false).await.0, 404);
    }

    pub(in crate::auth) async fn after_reply(
        addr: SocketAddr,
        cookie: &str,
        thread: &str,
        reply: &str,
    ) {
        let path = thread_path(
            thread,
            "bounded?compactTurnItems=1&dedupeBodies=1&compactIds=1&deferWork=1",
        );
        let bounded: Value = timeout(Duration::from_secs(2), async {
            loop {
                let (status, body) = get(addr, &path, Some(cookie), false).await;
                if status == 200 {
                    return serde_json::from_slice(&body).unwrap();
                }
                assert_eq!(status, 409, "owner has not settled the turn yet");
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("completed original bounded snapshot");
        assert_eq!(bounded["projection"]["thread"]["id"], thread);
        let items = bounded["projection"]["visibleTurnItems"]
            .as_array()
            .unwrap();
        assert_eq!(items.len(), 2);
        let assistant = &items[1];
        assert_eq!(assistant["item"]["text"], reply);

        let detail = format!("/api/orchestration/threads/{thread}");
        let (status, body) = get(addr, &detail, Some(cookie), false).await;
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "snapshotSequence": bounded["snapshotSequence"],
                "projection": bounded["projection"],
            })
        );
        let transcript = thread_path(thread, "transcript");
        let (status, body) = get(addr, &transcript, Some(cookie), false).await;
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "threadId": thread,
                "title": bounded["projection"]["thread"]["title"],
                "updatedAt": bounded["projection"]["updatedAt"],
                "items": items,
            })
        );
        let unexpected_query = format!("{transcript}?compactIds=1");
        assert_eq!(
            get(addr, &unexpected_query, Some(cookie), false).await.0,
            400
        );
        let other = thread_path("another-thread", "transcript");
        assert_eq!(get(addr, &other, Some(cookie), false).await.0, 404);

        let mut cursor = json!({
            "v":1,
            "seq":bounded["snapshotSequence"],
            "st":assistant["sourceThreadId"],
            "si":assistant["sourceItemId"],
            "p":assistant["position"],
            "o":assistant["item"]["ordinal"],
            "inclusive":true,
        });
        let encode = |cursor: &Value| URL_SAFE_NO_PAD.encode(cursor.to_string());
        let history = |cursor: &Value| {
            thread_path(
                thread,
                &format!("history?cursor={}&compactIds=1&deferWork=1", encode(cursor)),
            )
        };
        let (status, page) = get(addr, &history(&cursor), Some(cookie), false).await;
        assert_eq!(status, 200);
        let page: Value = serde_json::from_slice(&page).unwrap();
        assert_eq!(page["snapshotSequence"], bounded["snapshotSequence"]);
        assert_eq!(page["items"], json!(items));
        assert_eq!(page["hasMoreHistory"], false);
        assert!(page["nextCursor"].is_null());

        cursor["si"] = json!("not-the-owned-item");
        assert_eq!(
            get(addr, &history(&cursor), Some(cookie), false).await.0,
            400
        );
    }
}
