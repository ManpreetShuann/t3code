//! The web probe behind `subscribeDiscoveredLocalServers`.
//!
//! Only a configured preview URL is requested. Owning a process says nothing
//! about its protocol, so an owned listener is listed without a request: HTTP
//! bytes break a binary protocol such as Unity's test runner or Steam's IPC.
//!
//! The original uses the platform's HTTP client with redirects turned off.
//! This port writes the one request itself, because the server has no HTTP
//! client of its own and a probe needs nothing beyond a status line, a
//! `location` header and a content type.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

/// `WEB_PROBE_TIMEOUT`.
const TIMEOUT: Duration = Duration::from_secs(1);
/// Enough for a status line and headers; a probe never reads a body.
const MAX_HEAD_BYTES: usize = 32 * 1024;
/// `NAVIGATION_REDIRECT_STATUSES`.
const REDIRECTS: &[u16] = &[301, 302, 303, 307, 308];

/// Whether `raw` answers as a page a preview can open. The original counts a
/// redirect with a target, and a 2xx HTML response, and nothing else.
pub async fn is_web(raw: &str) -> bool {
    tokio::time::timeout(TIMEOUT, probe(raw))
        .await
        .unwrap_or(false)
}

async fn probe(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    // TLS is out of this port's reach, so an https configured URL is never
    // confirmed as a page; an owned listener on it is still listed.
    if url.scheme() != "http" {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let Some(port) = url.port_or_known_default() else {
        return false;
    };
    let address = format!(
        "{}:{port}",
        host.trim_start_matches('[').trim_end_matches(']')
    );
    let Ok(mut stream) = TcpStream::connect(address).await else {
        return false;
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).await.is_err() {
        return false;
    }
    let Some(head) = read_head(&mut stream).await else {
        return false;
    };
    answers_as_web(&head)
}

/// Reads up to the blank line that ends the response head.
async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        head.extend_from_slice(&chunk[..read]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if head.len() >= MAX_HEAD_BYTES {
            break;
        }
    }
    String::from_utf8_lossy(&head).into_owned().into()
}

/// The original's rules, applied to a response head.
fn answers_as_web(head: &str) -> bool {
    let mut lines = head.split("\r\n");
    let Some(status) = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
    else {
        return false;
    };
    let header = |name: &str| {
        lines.clone().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
    };
    if REDIRECTS.contains(&status) {
        return header("location").is_some_and(|location| !location.is_empty());
    }
    if !(200..300).contains(&status) || status == 204 || status == 205 {
        return false;
    }
    header("content-type").is_some_and(|content_type| {
        let media = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        media == "text/html" || media == "application/xhtml+xml"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_html_page_answers_as_web() {
        assert!(answers_as_web(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n"
        ));
        assert!(answers_as_web(
            "HTTP/1.1 200 OK\r\ncontent-type: application/xhtml+xml\r\n\r\n"
        ));
    }

    #[test]
    fn a_non_page_response_does_not() {
        assert!(!answers_as_web(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n"
        ));
        assert!(!answers_as_web("HTTP/1.1 200 OK\r\n\r\n"));
        assert!(!answers_as_web(
            "HTTP/1.1 204 No Content\r\nContent-Type: text/html\r\n\r\n"
        ));
        assert!(!answers_as_web(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\n\r\n"
        ));
        assert!(!answers_as_web("not http at all"));
    }

    #[test]
    fn a_redirect_with_a_target_answers_as_web() {
        assert!(answers_as_web(
            "HTTP/1.1 302 Found\r\nLocation: /app\r\n\r\n"
        ));
        assert!(!answers_as_web("HTTP/1.1 302 Found\r\nLocation:  \r\n\r\n"));
        assert!(!answers_as_web("HTTP/1.1 302 Found\r\n\r\n"));
    }

    #[tokio::test]
    async fn a_closed_port_is_not_web() {
        // Port 0 never has a listener to connect to.
        assert!(!is_web("http://127.0.0.1:1/").await);
        assert!(!is_web("https://127.0.0.1:1/").await);
        assert!(!is_web("nonsense").await);
    }
}
