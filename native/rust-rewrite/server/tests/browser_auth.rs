use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use t3_native_protocol::{AUTH_BROWSER_SESSION_PATH, AUTH_SESSION_PATH};
use t3_native_server::auth::{BrowserAuth, routes};
use tower::ServiceExt;
use uuid::Uuid;

const HOST: &str = "127.0.0.1:43831";
const ORIGIN: &str = "http://127.0.0.1:43831";
const NONCE: &str = "6bb57e5f74c841e8a8c9531b166f952e677587a1eacf45a5c1d79c9d2535c932";

fn app(nonce: Option<&str>) -> Router {
    routes(BrowserAuth::new(HOST.parse().unwrap(), Uuid::new_v4(), nonce).unwrap())
}

fn post(nonce: &str, host: &str, origin: &str) -> Request<Body> {
    Request::post(AUTH_BROWSER_SESSION_PATH)
        .header("host", host)
        .header("origin", origin)
        .header("content-type", "application/json")
        .body(Body::from(json!({"credential":nonce}).to_string()))
        .unwrap()
}

async fn get(router: &Router, cookie: Option<&str>) -> Response {
    let mut request = Request::get(AUTH_SESSION_PATH).header("host", HOST);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body(res: Response) -> Value {
    let bytes = to_bytes(res.into_body(), 8192).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn bootstrap_off_unless_explicitly_enabled() {
    let router = app(None);
    let res = get(&router, None).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    let value = body(res).await;
    assert_eq!(value["authenticated"], false);
    assert_eq!(value["auth"]["policy"], "desktop-managed-local");
    assert_eq!(value["auth"]["bootstrapMethods"], json!([]));
    assert_eq!(
        value["auth"]["sessionMethods"],
        json!(["browser-session-cookie"])
    );
    let res = router.oneshot(post(NONCE, HOST, ORIGIN)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body(res).await["code"], "auth_invalid");
}

#[tokio::test]
async fn bootstrap_creates_a_scoped_cookie_session_exactly_once() {
    let router = app(Some(NONCE));
    let wrong = router
        .clone()
        .oneshot(post(&"f".repeat(64), HOST, ORIGIN))
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let res = router
        .clone()
        .oneshot(post(NONCE, HOST, ORIGIN))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    let header = res.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(header.contains("HttpOnly; SameSite=Strict; Max-Age=3600"));
    let cookie = header.split(';').next().unwrap();
    let signed_in = body(res).await;
    assert_eq!(signed_in["authenticated"], true);
    assert_eq!(signed_in["scopes"], json!(["orchestration:read"]));
    assert_eq!(signed_in["permissions"], signed_in["scopes"]);
    assert_eq!(signed_in["sessionMethod"], "browser-session-cookie");
    time::OffsetDateTime::parse(
        signed_in["expiresAt"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(body(get(&router, None).await).await["authenticated"], false);
    let session = body(get(&router, Some(cookie)).await).await;
    assert_eq!(session["authenticated"], true);
    assert_eq!(session["expiresAt"], signed_in["expiresAt"]);
    assert!(Uuid::parse_str(session["sessionId"].as_str().unwrap()).is_ok());
    assert_eq!(
        body(get(&router, Some(&format!("{cookie}; {cookie}"))).await).await["authenticated"],
        false
    );
    assert_eq!(
        router
            .oneshot(post(NONCE, HOST, ORIGIN))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn foreign_origin_and_host_do_not_consume_the_nonce() {
    let router = app(Some(NONCE));
    for (host, origin) in [
        (HOST, "https://foreign.example"),
        ("foreign.example", ORIGIN),
    ] {
        let res = router
            .clone()
            .oneshot(post(NONCE, host, origin))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert!(!res.headers().contains_key("set-cookie"));
    }
    assert_eq!(
        router
            .oneshot(post(NONCE, HOST, ORIGIN))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn simultaneous_redeems_only_create_one_cookie() {
    let router = app(Some(NONCE));
    let (first, second) = tokio::join!(
        router.clone().oneshot(post(NONCE, HOST, ORIGIN)),
        router.oneshot(post(NONCE, HOST, ORIGIN)),
    );
    let statuses = [first.unwrap().status(), second.unwrap().status()];
    assert!(statuses.contains(&StatusCode::OK));
    assert!(statuses.contains(&StatusCode::UNAUTHORIZED));
}

#[test]
fn rejects_nonloopback_and_bad_bootstrap_config() {
    for (address, nonce) in [
        ("0.0.0.0:1234", Some(NONCE)),
        (HOST, Some("weak")),
        ("127.0.0.1:0", None),
    ] {
        assert!(BrowserAuth::new(address.parse().unwrap(), Uuid::new_v4(), nonce).is_err());
    }
}
