//! Older messages of a long thread.
//!
//! A snapshot is a bounded window when `hasMoreHistory` is set; the pages
//! before it come from `GET /api/orchestration/threads/:id/history?cursor=`
//! with the bearer and the `x-t3-orchestration-protocol: 2` header, the route
//! the original's client-runtime reads. The reply is `{ items, nextCursor,
//! hasMoreHistory }` where an item is a turn item or a projected row that
//! wraps one under `item`.
//!
//! The Rust server answers this route only for its fixture thread, so on a
//! real thread the request fails and the screen says so.

use std::time::Duration;

use serde_json::Value;

pub(crate) const PROTOCOL_HEADER: &str = "x-t3-orchestration-protocol";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Page {
    pub(crate) items: Vec<Value>,
    pub(crate) next_cursor: Option<String>,
    pub(crate) has_more: bool,
}

pub(crate) fn parse_page(body: &Value) -> Result<Page, String> {
    let items = body
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "The server's history reply has no items.".to_owned())?;
    Ok(Page {
        items: items
            .iter()
            .map(|entry| entry.get("item").filter(|item| item.is_object()).unwrap_or(entry).clone())
            .collect(),
        next_cursor: body
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_owned),
        has_more: body
            .get("hasMoreHistory")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

pub(crate) fn url(origin: &str, thread_id: &str, cursor: &str) -> String {
    format!(
        "{origin}/api/orchestration/threads/{}/history?cursor={}",
        percent_encode(thread_id),
        percent_encode(cursor)
    )
}

/// Blocking; call it from a background task.
pub(crate) fn fetch(origin: &str, bearer: &str, thread_id: &str, cursor: &str) -> Result<Page, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .get(url(origin, thread_id, cursor))
        .header("Origin", origin)
        .header("Authorization", format!("Bearer {bearer}"))
        .header(PROTOCOL_HEADER, "2")
        .call()
        .map_err(|error| format!("Could not reach the server for older messages: {error}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(match status {
            404 => "This server does not serve older messages for this thread.".to_owned(),
            401 | 403 => "The server refused the request for older messages.".to_owned(),
            other => format!("The server answered {other} for older messages."),
        });
    }
    let body: Value = response
        .body_mut()
        .read_json()
        .map_err(|error| format!("The server's history reply was not JSON: {error}"))?;
    parse_page(&body)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    use serde_json::json;

    use super::*;

    #[test]
    fn a_page_unwraps_projected_rows_and_keeps_the_cursor() {
        let page = parse_page(&json!({
            "snapshotSequence": 9,
            "items": [{"item": {"id": "a", "type": "user_message"}, "visible": true}, {"id": "b", "type": "assistant_message"}],
            "nextCursor": "c2",
            "hasMoreHistory": true,
        }))
        .unwrap();
        assert_eq!(page.items[0]["id"], "a");
        assert_eq!(page.items[1]["id"], "b");
        assert_eq!(page.next_cursor.as_deref(), Some("c2"));
        assert!(page.has_more);
        let last = parse_page(&json!({"items": [], "nextCursor": null, "hasMoreHistory": false})).unwrap();
        assert_eq!((last.next_cursor, last.has_more), (None, false));
        assert!(parse_page(&json!({"error": "no"})).is_err());
    }

    #[test]
    fn the_url_escapes_the_cursor() {
        assert_eq!(
            url("http://h:1", "thread/1", "a b+c="),
            "http://h:1/api/orchestration/threads/thread%2F1/history?cursor=a%20b%2Bc%3D"
        );
    }

    fn serve_once(status: &'static str, body: &'static str) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            request
        });
        (origin, handle)
    }

    #[test]
    fn fetching_sends_the_bearer_and_protocol_headers_and_reads_the_page() {
        let (origin, server) = serve_once("200 OK", r#"{"items":[{"id":"a","type":"user_message"}],"nextCursor":null,"hasMoreHistory":false}"#);
        let page = fetch(&origin, "secret", "t1", "cur").unwrap();
        assert_eq!(page.items.len(), 1);
        let request = server.join().unwrap().to_lowercase();
        assert!(request.starts_with("get /api/orchestration/threads/t1/history?cursor=cur "));
        assert!(request.contains("authorization: bearer secret"));
        assert!(request.contains("x-t3-orchestration-protocol: 2"));
    }

    #[test]
    fn a_server_without_the_route_is_reported_in_a_sentence() {
        let (origin, server) = serve_once("404 Not Found", "{}");
        let error = fetch(&origin, "secret", "t1", "cur").unwrap_err();
        server.join().unwrap();
        assert_eq!(error, "This server does not serve older messages for this thread.");
    }
}
