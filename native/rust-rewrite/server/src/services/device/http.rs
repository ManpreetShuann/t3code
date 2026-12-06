//! The HTTP the device family speaks: the local device hub over loopback, the
//! Expo GraphQL API, and a Simlock gateway. The crate has no HTTP or TLS
//! dependency, so `http://` goes over a plain socket and `https://` is handed
//! to `curl`, as the server-misc family already does for the npm registry.
//!
//! Callers need to tell a timeout from a refused connection from a status the
//! server answered, because the original's messages differ for each, so
//! [`Failure`] keeps them apart.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn is_ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Why a request did not answer with a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The request did not finish inside its deadline.
    TimedOut,
    /// No route, refused, a malformed reply, or no TLS client.
    Transport,
}

struct Target {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse(url: &str) -> Result<Target, Failure> {
    let (secure, rest) = match url.split_once("://") {
        Some(("http", rest)) => (false, rest),
        Some(("https", rest)) => (true, rest),
        _ => return Err(Failure::Transport),
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    // A credential written into the URL is never sent from here.
    if authority.contains('@') {
        return Err(Failure::Transport);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => (
            host.to_owned(),
            port.parse::<u16>().map_err(|_| Failure::Transport)?,
        ),
        _ => (authority.to_owned(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(Failure::Transport);
    }
    Ok(Target {
        secure,
        host,
        port,
        path: path.to_owned(),
    })
}

pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

impl<'a> Request<'a> {
    pub fn get(url: &'a str) -> Self {
        Self {
            method: "GET",
            url,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(15),
        }
    }

    pub fn post(url: &'a str) -> Self {
        Self {
            method: "POST",
            url,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(15),
        }
    }

    pub fn delete(url: &'a str) -> Self {
        Self {
            method: "DELETE",
            url,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(15),
        }
    }

    pub fn json(mut self, body: &serde_json::Value) -> Self {
        self.headers
            .push(("Content-Type".to_owned(), "application/json".to_owned()));
        self.body = Some(body.to_string().into_bytes());
        self
    }

    pub fn bearer(mut self, token: &str) -> Self {
        self.headers
            .push(("Authorization".to_owned(), format!("Bearer {token}")));
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

pub async fn send(request: Request<'_>) -> Result<Response, Failure> {
    let target = parse(request.url)?;
    let work = async {
        if target.secure {
            send_with_curl(&request).await
        } else {
            send_over_tcp(&request, &target).await
        }
    };
    match tokio::time::timeout(request.timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(Failure::TimedOut),
    }
}

async fn send_over_tcp(request: &Request<'_>, target: &Target) -> Result<Response, Failure> {
    let mut stream = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|_| Failure::Transport)?;
    let body = request.body.clone().unwrap_or_default();
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nAccept: */*\r\nContent-Length: {}\r\n",
        request.method,
        target.path,
        target.host,
        target.port,
        body.len(),
    );
    for (name, value) in &request.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|_| Failure::Transport)?;
    if !body.is_empty() {
        stream
            .write_all(&body)
            .await
            .map_err(|_| Failure::Transport)?;
    }
    stream.flush().await.map_err(|_| Failure::Transport)?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .await
        .map_err(|_| Failure::Transport)?;
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<Response, Failure> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| (index, index + 4))
        .or_else(|| {
            raw.windows(2)
                .position(|window| window == b"\n\n")
                .map(|index| (index, index + 2))
        })
        .ok_or(Failure::Transport)?;
    let head = String::from_utf8_lossy(&raw[..split.0]).into_owned();
    let body = &raw[split.1..];
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(Failure::Transport)?;
    let chunked = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .any(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        });
    Ok(Response {
        status,
        body: if chunked {
            dechunk(body)
        } else {
            body.to_vec()
        },
    })
}

/// Just enough chunked decoding for a hub listing or a screenshot.
fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(end) = rest.windows(2).position(|window| window == b"\r\n") {
        let size_line = String::from_utf8_lossy(&rest[..end]).into_owned();
        let Ok(size) = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16)
        else {
            break;
        };
        let after = &rest[end + 2..];
        if size == 0 || after.len() < size {
            break;
        }
        out.extend_from_slice(&after[..size]);
        rest = &after[size..];
        while rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
    }
    out
}

/// `curl` carries the `https://` requests to Expo and to a Simlock gateway
/// over TLS; its absence is reported as unreachable rather than guessed at.
async fn send_with_curl(request: &Request<'_>) -> Result<Response, Failure> {
    let marker = "\n--t3-device-status:";
    let mut command = tokio::process::Command::new("curl");
    command
        .arg("--silent")
        .arg("--show-error")
        .arg("--request")
        .arg(request.method)
        .arg("--write-out")
        .arg(format!("{marker}%{{http_code}}"))
        .arg("--max-time")
        .arg(request.timeout.as_secs().max(1).to_string());
    for (name, value) in &request.headers {
        command.arg("--header").arg(format!("{name}: {value}"));
    }
    let body_file = match &request.body {
        Some(body) => {
            let path = write_body(body)?;
            command.arg("--data-binary").arg(format!("@{path}"));
            Some(path)
        }
        None => None,
    };
    let output = command.arg(request.url).output().await;
    if let Some(path) = body_file {
        let _ = std::fs::remove_file(path);
    }
    let output = output.map_err(|_| Failure::Transport)?;
    // curl's own exit code 28 is its timeout; every other failure is transport.
    if !output.status.success() {
        return Err(if output.status.code() == Some(28) {
            Failure::TimedOut
        } else {
            Failure::Transport
        });
    }
    let split = output
        .stdout
        .windows(marker.len())
        .rposition(|window| window == marker.as_bytes())
        .ok_or(Failure::Transport)?;
    let status = String::from_utf8_lossy(&output.stdout[split + marker.len()..])
        .trim()
        .parse::<u16>()
        .map_err(|_| Failure::Transport)?;
    Ok(Response {
        status,
        body: output.stdout[..split].to_vec(),
    })
}

fn write_body(body: &[u8]) -> Result<String, Failure> {
    let path = std::env::temp_dir().join(format!("t3-device-http-{}.bin", uuid::Uuid::new_v4()));
    std::fs::write(&path, body).map_err(|_| Failure::Transport)?;
    Ok(path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunked_body_is_joined() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n4\r\n:1}\n\r\n0\r\n\r\n";
        let response = parse_response(raw).expect("the response parses");
        assert_eq!(response.status, 200);
        assert_eq!(String::from_utf8_lossy(&response.body), "{\"a\":1}\n");
    }

    #[test]
    fn a_binary_body_survives_parsing() {
        let mut raw = b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\n\r\n".to_vec();
        raw.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x00, 0xff]);
        let response = parse_response(&raw).expect("the response parses");
        assert_eq!(response.body, vec![0x89, b'P', b'N', b'G', 0x00, 0xff]);
    }

    #[test]
    fn a_url_with_a_credential_is_refused() {
        assert_eq!(
            parse("http://user:pass@example.test/x").err(),
            Some(Failure::Transport)
        );
    }

    #[test]
    fn a_port_is_read_from_the_authority() {
        let target = parse("http://127.0.0.1:9123/api/devices").expect("the url parses");
        assert_eq!(target.port, 9123);
        assert_eq!(target.path, "/api/devices");
        assert!(!target.secure);
        assert_eq!(parse("https://api.expo.dev/graphql").unwrap().port, 443);
    }
}
