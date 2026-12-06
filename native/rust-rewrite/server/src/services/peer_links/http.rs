//! The HTTP client this family needs to be a peer's client: a descriptor
//! probe, the MCP OAuth sign-in (JSON and form-encoded posts), the pairing
//! post, and the thread routes, one of which stays open as an event stream.
//!
//! The crate has no HTTP or TLS dependency, so `http://` goes over a plain
//! socket and `https://` is handed to `curl`, as `server_misc` already does
//! for its two requests. A redirect is never followed: the original pins
//! `redirect: "manual"` so that a pairing code or a token cannot be forwarded
//! to another address.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;

/// Why a request did not answer, in the terms the original's error messages
/// use: a certificate the machine rejected, a timeout, or a transport code.
#[derive(Debug)]
pub enum Failure {
    /// The request did not finish inside its deadline.
    TimedOut,
    /// The peer presented a certificate this machine rejected, with the code.
    Certificate(String),
    /// Anything else, with the system code when one is known.
    Transport(Option<String>),
}

/// A whole answer. Headers are read from [`Opened`], which is what the thread
/// routes keep open.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

/// How a body is framed, which decides how [`Body`] reads its lines.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Framing {
    Identity,
    Chunked,
}

pub struct Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: Vec<(String, String)>,
    pub body: Option<RequestBody>,
    pub timeout: Duration,
}

/// A request body and the content type it is sent as.
pub enum RequestBody {
    Json(String),
    Form(String),
}

impl RequestBody {
    fn content_type(&self) -> &'static str {
        match self {
            Self::Json(_) => "application/json",
            Self::Form(_) => "application/x-www-form-urlencoded",
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::Json(text) | Self::Form(text) => text.as_bytes(),
        }
    }
}

impl<'a> Request<'a> {
    pub fn get(url: &'a str, timeout: Duration) -> Self {
        Self {
            method: "GET",
            url,
            headers: Vec::new(),
            body: None,
            timeout,
        }
    }

    pub fn post(url: &'a str, body: RequestBody, timeout: Duration) -> Self {
        Self {
            method: "POST",
            url,
            headers: Vec::new(),
            body: Some(body),
            timeout,
        }
    }

    pub fn bearer(mut self, token: &str) -> Self {
        self.headers
            .push(("authorization".into(), format!("Bearer {token}")));
        self
    }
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
        _ => return Err(Failure::Transport(None)),
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    // A credential written into the URL is never sent from here.
    if authority.contains('@') {
        return Err(Failure::Transport(None));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => (
            host.to_owned(),
            port.parse::<u16>().map_err(|_| Failure::Transport(None))?,
        ),
        _ => (authority.to_owned(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(Failure::Transport(None));
    }
    Ok(Target {
        secure,
        host: host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        port,
        path: path.to_owned(),
    })
}

/// Node's code for a failed connection, which the original prints beside the
/// address it could not reach.
fn connection_code(error: &io::Error) -> Option<String> {
    let code = match error.kind() {
        io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::ConnectionAborted => "ECONNABORTED",
        io::ErrorKind::TimedOut => "ETIMEDOUT",
        io::ErrorKind::NotFound | io::ErrorKind::InvalidInput => "ENOTFOUND",
        io::ErrorKind::PermissionDenied => "EACCES",
        _ => return None,
    };
    Some(code.to_owned())
}

/// The whole answer, read to the end. Used for everything but the stream.
pub async fn send(request: Request<'_>) -> Result<Response, Failure> {
    let mut opened = open(request).await?;
    let mut body = String::new();
    while let Some(line) = opened.body.read_line().await {
        body.push_str(&line);
        body.push('\n');
    }
    Ok(Response {
        status: opened.status,
        body: body.trim_end_matches('\n').to_owned(),
    })
}

/// A response whose headers have arrived; its body is read on demand, so an
/// event stream stays open until the reader drops it.
pub struct Opened {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl Opened {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Sends the request and waits for the headers only, bounded by the request's
/// timeout. An open stream may then stay quiet for as long as its thread does.
pub async fn open(request: Request<'_>) -> Result<Opened, Failure> {
    let target = parse(request.url)?;
    let timeout = request.timeout;
    let work = async {
        if target.secure {
            open_with_curl(&request).await
        } else {
            open_over_tcp(&request, &target).await
        }
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(Failure::TimedOut),
    }
}

async fn open_over_tcp(request: &Request<'_>, target: &Target) -> Result<Opened, Failure> {
    let mut stream = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|error| Failure::Transport(connection_code(&error)))?;
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nAccept: */*\r\nConnection: close\r\n",
        request.method, target.path, target.host, target.port,
    );
    for (name, value) in &request.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = &request.body {
        head.push_str(&format!(
            "Content-Type: {}\r\nContent-Length: {}\r\n",
            body.content_type(),
            body.bytes().len()
        ));
    }
    head.push_str("\r\n");
    let transport = |error: io::Error| Failure::Transport(connection_code(&error));
    stream.write_all(head.as_bytes()).await.map_err(transport)?;
    if let Some(body) = &request.body {
        stream.write_all(body.bytes()).await.map_err(transport)?;
    }
    stream.flush().await.map_err(transport)?;
    read_head(Box::new(stream)).await
}

/// `curl` carries every `https://` request, as this crate has no TLS client.
/// `-i` prints the status line and headers, so one parser serves both routes.
async fn open_with_curl(request: &Request<'_>) -> Result<Opened, Failure> {
    let mut command = Command::new("curl");
    command
        .arg("--silent")
        .arg("--show-error")
        .arg("--include")
        .arg("--no-buffer")
        .arg("--request")
        .arg(request.method);
    for (name, value) in &request.headers {
        command.arg("--header").arg(format!("{name}: {value}"));
    }
    if let Some(body) = &request.body {
        command
            .arg("--header")
            .arg(format!("Content-Type: {}", body.content_type()))
            .arg("--data-binary")
            .arg("@-");
    }
    let mut child = command
        .arg(request.url)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Failure::Transport(None))?;
    if let Some(body) = &request.body {
        let mut stdin = child.stdin.take().ok_or(Failure::Transport(None))?;
        stdin
            .write_all(body.bytes())
            .await
            .map_err(|_| Failure::Transport(None))?;
        drop(stdin);
    } else {
        drop(child.stdin.take());
    }
    let stdout = child.stdout.take().ok_or(Failure::Transport(None))?;
    match read_head(Box::new(stdout)).await {
        Ok(mut opened) => {
            opened.body.child = Some(child);
            Ok(opened)
        }
        // curl wrote no answer: its exit code says whether TLS was the reason.
        Err(failure) => match child.wait().await.ok().and_then(|status| status.code()) {
            // 60 and 58 are curl's certificate failures.
            Some(60 | 58) => Err(Failure::Certificate("CERT_VERIFY_FAILED".into())),
            Some(6) => Err(Failure::Transport(Some("ENOTFOUND".into()))),
            Some(7) => Err(Failure::Transport(Some("ECONNREFUSED".into()))),
            Some(28) => Err(Failure::TimedOut),
            _ => Err(failure),
        },
    }
}

/// Reads the status line and headers, leaving the body for [`Body`].
async fn read_head(reader: Box<dyn AsyncRead + Send + Unpin>) -> Result<Opened, Failure> {
    let mut reader = BufReader::new(reader);
    let mut raw: Vec<u8> = Vec::new();
    let end = loop {
        let mut byte = [0u8; 1];
        match reader.read(&mut byte).await {
            Ok(0) => return Err(Failure::Transport(None)),
            Ok(_) => raw.push(byte[0]),
            Err(error) => return Err(Failure::Transport(connection_code(&error))),
        }
        if raw.ends_with(b"\r\n\r\n") {
            break raw.len();
        }
        if raw.ends_with(b"\n\n") {
            break raw.len();
        }
        // A head this long is not an answer from a T3 environment.
        if raw.len() > 64 * 1024 {
            return Err(Failure::Transport(None));
        }
    };
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or(Failure::Transport(None))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let chunked = headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    });
    Ok(Opened {
        status,
        headers,
        body: Body {
            reader,
            framing: if chunked {
                Framing::Chunked
            } else {
                Framing::Identity
            },
            remaining: 0,
            done: false,
            child: None,
        },
    })
}

/// The body of an open response, read a line at a time. Chunked framing is
/// unwrapped as it arrives, so an event stream is not held until it ends.
pub struct Body {
    reader: BufReader<Box<dyn AsyncRead + Send + Unpin>>,
    framing: Framing,
    /// Bytes still to come in the current chunk.
    remaining: usize,
    done: bool,
    /// Kept so that dropping the body kills the `curl` that serves it.
    child: Option<tokio::process::Child>,
}

impl Body {
    /// The next line of the body without its newline, or `None` at the end.
    pub async fn read_line(&mut self) -> Option<String> {
        let mut line: Vec<u8> = Vec::new();
        loop {
            match self.read_byte().await {
                None => {
                    return (!line.is_empty())
                        .then(|| String::from_utf8_lossy(&line).trim_end().to_owned());
                }
                Some(b'\n') => {
                    return Some(String::from_utf8_lossy(&line).trim_end().to_owned());
                }
                Some(byte) => line.push(byte),
            }
        }
    }

    async fn read_byte(&mut self) -> Option<u8> {
        if self.done {
            return None;
        }
        if self.framing == Framing::Chunked && self.remaining == 0 {
            match self.read_chunk_size().await {
                Some(size) if size > 0 => self.remaining = size,
                _ => {
                    self.done = true;
                    return None;
                }
            }
        }
        let mut byte = [0u8; 1];
        match self.reader.read(&mut byte).await {
            Ok(1) => {
                if self.framing == Framing::Chunked {
                    self.remaining -= 1;
                    if self.remaining == 0 {
                        // The CRLF that ends the chunk.
                        let mut trailer = [0u8; 2];
                        let _ = self.reader.read_exact(&mut trailer).await;
                    }
                }
                Some(byte[0])
            }
            _ => {
                self.done = true;
                None
            }
        }
    }

    async fn read_chunk_size(&mut self) -> Option<usize> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            match self.reader.read(&mut byte).await {
                Ok(1) if byte[0] == b'\n' => break,
                Ok(1) => line.push(byte[0]),
                _ => return None,
            }
            if line.len() > 64 {
                return None;
            }
        }
        let text = String::from_utf8_lossy(&line);
        let size = text.split(';').next()?.trim();
        if size.is_empty() {
            // The CRLF that closed the previous chunk; the size is on the next line.
            return Box::pin(self.read_chunk_size()).await;
        }
        usize::from_str_radix(size, 16).ok()
    }
}

/// Percent-encodes one value of a query string or a form body.
pub fn encode_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Answers every request with `reply`, then closes that connection.
    async fn serve(reply: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let origin = format!("http://{}", listener.local_addr().expect("the address"));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    let mut byte = [0u8; 1];
                    while stream.read(&mut byte).await.unwrap_or(0) == 1 {
                        seen.push(byte[0]);
                        if seen.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.flush().await;
                });
            }
        });
        origin
    }

    #[tokio::test]
    async fn reads_a_plain_answer_with_its_headers() {
        let origin = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nT3-Link-Expires-At: 2026-01-01T00:00:00.000Z\r\n\r\n{\"ok\":true}",
        )
        .await;
        let opened = open(Request::get(&origin, Duration::from_secs(3)))
            .await
            .expect("an answer");
        assert_eq!(opened.status, 200);
        assert_eq!(
            opened.header("t3-link-expires-at"),
            Some("2026-01-01T00:00:00.000Z")
        );
        let response = send(Request::get(&origin, Duration::from_secs(3)))
            .await
            .expect("a second answer");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "{\"ok\":true}");
    }

    #[tokio::test]
    async fn unwraps_chunked_framing() {
        let origin = serve(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\nfirst\r\n\r\n8\r\nsecond\r\n\r\n0\r\n\r\n",
        )
        .await;
        let mut opened = open(Request::get(&origin, Duration::from_secs(3)))
            .await
            .expect("an answer");
        assert_eq!(opened.body.read_line().await.as_deref(), Some("first"));
        assert_eq!(opened.body.read_line().await.as_deref(), Some("second"));
        assert_eq!(opened.body.read_line().await, None);
    }

    #[tokio::test]
    async fn a_refused_port_names_its_system_code() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let address = listener.local_addr().expect("the address");
        drop(listener);
        let url = format!("http://{address}");
        let failure = send(Request::get(&url, Duration::from_secs(3)))
            .await
            .expect_err("nothing answers there");
        assert!(
            matches!(&failure, Failure::Transport(Some(code)) if code == "ECONNREFUSED"),
            "{failure:?}"
        );
    }

    #[test]
    fn a_query_value_is_percent_encoded() {
        assert_eq!(encode_component("thread:a b/c"), "thread%3Aa%20b%2Fc");
    }
}
