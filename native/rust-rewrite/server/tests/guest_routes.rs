//! `/api/guest/*` on a server with no T3 Connect tunnel: every request is
//! validated as the original validates it and then refused, because no guest
//! link can be live without a Connect hostname.

use std::{fs, path::Path};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;

#[path = "support/harness.rs"]
mod harness;
use harness::*;

const KEY: [u8; 32] = [9; 32];

fn tag(payload: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&KEY).unwrap();
    mac.update(payload.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn invite(share: &str) -> String {
    let signature = tag(&format!("guest-invite:{share}"));
    format!("{share}.{}", URL_SAFE_NO_PAD.encode(&signature[..16]))
}

fn session(share: &str) -> String {
    let payload = URL_SAFE_NO_PAD
        .encode(json!({"kind": "session", "threadId": "thread-1", "shareId": share}).to_string());
    format!("{payload}.{}", URL_SAFE_NO_PAD.encode(tag(&payload)))
}

fn start() -> (Dirs, Server) {
    let dirs = dirs();
    pin_signing_key(&dirs.state);
    fs::write(
        Path::new(&dirs.state)
            .join("secrets")
            .join("guest-share-signing-key.bin"),
        KEY,
    )
    .unwrap();
    let server = launch(&dirs);
    (dirs, server)
}

fn reason(response: &Response, status: u16, reason: &str) {
    assert_eq!(response.status, status, "{}", response.body);
    assert_eq!(response.json()["reason"], reason);
    assert!(response.json()["message"].is_string());
    assert_eq!(response.get("cache-control"), Some("no-store"));
}

fn post(server: &Server, path: &str, extra: &[(&str, &str)], body: &str) -> Response {
    http(
        server.address,
        "POST",
        path,
        extra,
        "application/json",
        body,
    )
}

fn get(server: &Server, path: &str, extra: &[(&str, &str)]) -> Response {
    http(server.address, "GET", path, extra, "application/json", "")
}

#[test]
fn redeem_validates_the_body_then_refuses_every_credential() {
    let (_dirs, server) = start();
    let name = "Ada";
    for body in [
        "not json".to_owned(),
        "{}".to_owned(),
        json!({"credential": "  ", "name": name}).to_string(),
        json!({"credential": "x.y", "name": "  "}).to_string(),
        json!({"credential": "x.y", "name": "a".repeat(41)}).to_string(),
        json!({"credential": "x.y", "name": "two\nlines"}).to_string(),
        json!({"credential": "x.y", "name": "bidi\u{202e}"}).to_string(),
        json!({"credential": 4, "name": name}).to_string(),
    ] {
        let response = post(&server, "/api/guest/redeem", &[], &body);
        reason(&response, 400, "invalid");
        assert_eq!(
            response.json()["message"],
            "The request was not valid.",
            "{body}"
        );
    }
    let oversized = json!({"credential": "x.y", "name": name, "pad": "a".repeat(70_000)});
    reason(
        &post(&server, "/api/guest/redeem", &[], &oversized.to_string()),
        400,
        "invalid",
    );

    let unknown = json!({"credential": "share-1.AAAA", "name": name}).to_string();
    let response = post(&server, "/api/guest/redeem", &[], &unknown);
    reason(&response, 403, "invalid");
    assert_eq!(response.json()["message"], "This guest link is not valid.");
    for credential in ["", "a", "a.b.c", ".sig", "payload."] {
        let body = json!({"credential": credential, "name": name}).to_string();
        let expected = if credential.trim().is_empty() {
            400
        } else {
            403
        };
        assert_eq!(
            post(&server, "/api/guest/redeem", &[], &body).status,
            expected,
            "{credential}"
        );
    }

    let genuine = json!({"credential": format!("  {}  ", invite("share-1")), "name": name});
    let response = post(&server, "/api/guest/redeem", &[], &genuine.to_string());
    reason(&response, 403, "inactive");
    assert_eq!(
        response.json()["message"],
        "This guest link is no longer active."
    );
    assert!(response.get("set-cookie").is_none());
}

#[test]
fn session_routes_read_the_cookie_of_the_share_they_name() {
    let (_dirs, server) = start();
    let cookie = |share: &str, token: &str| format!("t3_guest_{share}={token}; other=1");

    reason(&get(&server, "/api/guest/session", &[]), 403, "invalid");
    reason(
        &get(&server, "/api/guest/session?share=share-1", &[]),
        403,
        "invalid",
    );
    let forged = cookie("share-1", "e30.AAAA");
    reason(
        &get(
            &server,
            "/api/guest/session?share=share-1",
            &[("Cookie", &forged)],
        ),
        403,
        "invalid",
    );
    let genuine = cookie("share-1", &session("share-1"));
    reason(
        &get(
            &server,
            "/api/guest/session?share=share-1",
            &[("Cookie", &genuine)],
        ),
        403,
        "inactive",
    );
    // Another share's cookie is not this share's session.
    reason(
        &get(
            &server,
            "/api/guest/session?share=share-2",
            &[("Cookie", &genuine)],
        ),
        403,
        "invalid",
    );
    reason(
        &get(
            &server,
            "/api/guest/stream?share=share-1",
            &[("Cookie", &genuine)],
        ),
        403,
        "inactive",
    );
    reason(
        &post(
            &server,
            "/api/guest/messages?share=share-1",
            &[("Cookie", &genuine)],
            "{}",
        ),
        403,
        "inactive",
    );
}

#[test]
fn per_item_routes_need_their_parameter_before_the_session_check() {
    let (_dirs, server) = start();
    for path in [
        "/api/guest/render",
        "/api/guest/item",
        "/api/guest/command-output",
        "/api/guest/history",
        "/api/guest/attachment",
        "/api/guest/media",
        "/api/guest/item?item=",
        "/api/guest/history?cursor=",
    ] {
        let response = get(&server, path, &[]);
        reason(&response, 400, "invalid");
        assert_eq!(response.json()["message"], "The request was not valid.");
    }
    for path in [
        "/api/guest/render?item=a",
        "/api/guest/item?item=a",
        "/api/guest/command-output?item=a",
        "/api/guest/history?cursor=a",
        "/api/guest/attachment?id=a",
        "/api/guest/media?path=%2Ftmp%2Fa.png",
    ] {
        reason(&get(&server, path, &[]), 403, "invalid");
    }
    assert_eq!(get(&server, "/api/guest/redeem", &[]).status, 405);
}
