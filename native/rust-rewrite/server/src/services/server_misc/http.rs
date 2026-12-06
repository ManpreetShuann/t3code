//! The smallest HTTP client the family needs: `server.checkOtlpEndpoint` posts
//! an empty OTLP export, and `server.getNpmRelease` reads a registry manifest.
//! The crate has no HTTP or TLS dependency, so `http://` goes over a plain
//! socket and `https://` is handed to `curl`, which the original's own
//! environment already requires for several providers.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

pub struct Response {
    pub status: u16,
    pub body: String,
}

/// Why a request did not answer. Both callers map this to a fixed reply, so
/// the cause carries no detail.
pub enum Failure {
    /// The request did not finish inside its deadline.
    TimedOut,
    /// Anything else: no route, refused, a malformed reply, or no TLS client.
    Unreachable,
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
        _ => return Err(Failure::Unreachable),
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    // A credential written into the URL is never sent from here.
    if authority.contains('@') {
        return Err(Failure::Unreachable);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => (
            host.to_owned(),
            port.parse::<u16>().map_err(|_| Failure::Unreachable)?,
        ),
        _ => (authority.to_owned(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(Failure::Unreachable);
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
        .map_err(|_| Failure::Unreachable)?;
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
        .map_err(|_| Failure::Unreachable)?;
    if !body.is_empty() {
        stream
            .write_all(&body)
            .await
            .map_err(|_| Failure::Unreachable)?;
    }
    stream.flush().await.map_err(|_| Failure::Unreachable)?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .await
        .map_err(|_| Failure::Unreachable)?;
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> Result<Response, Failure> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))
        .ok_or(Failure::Unreachable)?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(Failure::Unreachable)?;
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
            body.to_owned()
        },
    })
}

/// Just enough chunked decoding for a registry manifest.
fn dechunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size_line, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size_line.split(';').next().unwrap_or("").trim(), 16)
        else {
            break;
        };
        if size == 0 || after.len() < size {
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].trim_start_matches("\r\n");
    }
    out
}

/// `curl` carries the one `https://` request this family makes; its absence is
/// reported as unreachable rather than guessed at.
async fn send_with_curl(request: &Request<'_>) -> Result<Response, Failure> {
    let mut command = tokio::process::Command::new("curl");
    command
        .arg("--silent")
        .arg("--show-error")
        .arg("--request")
        .arg(request.method)
        .arg("--write-out")
        .arg("\n%{http_code}")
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
    let output = output.map_err(|_| Failure::Unreachable)?;
    if !output.status.success() {
        return Err(Failure::Unreachable);
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (body, code) = text.rsplit_once('\n').ok_or(Failure::Unreachable)?;
    Ok(Response {
        status: code
            .trim()
            .parse::<u16>()
            .map_err(|_| Failure::Unreachable)?,
        body: body.to_owned(),
    })
}

fn write_body(body: &[u8]) -> Result<String, Failure> {
    let path = std::env::temp_dir().join(format!("t3-http-{}.bin", uuid::Uuid::new_v4()));
    std::fs::write(&path, body).map_err(|_| Failure::Unreachable)?;
    Ok(path.to_string_lossy().into_owned())
}
