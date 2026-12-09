//! The one boundary cloud speech crosses to reach a vendor, so tests answer
//! with a fake. The crate has no TLS client; [`CurlTransport`] hands each
//! request to `curl`, as the device and source-control families do, with the
//! credential headers on curl's standard input rather than its arguments.

use std::{future::Future, io::Write as _, time::Duration};

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum FormPart {
    Text {
        name: String,
        value: String,
    },
    File {
        name: String,
        filename: String,
        content_type: String,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Empty,
    Json(Value),
    Form(Vec<FormPart>),
}

/// What the original's `HttpClientRequest` holds. Header names are lowercase;
/// a JSON body carries its `content-type`, a form gets one from the transport.
#[derive(Clone, Debug, PartialEq)]
pub struct VendorRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl VendorRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: "GET",
            url: url.into(),
            headers: Vec::new(),
            body: Body::Empty,
        }
    }

    pub fn post_json(url: impl Into<String>, body: Value) -> Self {
        Self {
            method: "POST",
            url: url.into(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: Body::Json(body),
        }
    }

    pub fn post_form(url: impl Into<String>, parts: Vec<FormPart>) -> Self {
        Self {
            method: "POST",
            url: url.into(),
            headers: Vec::new(),
            body: Body::Form(parts),
        }
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VendorResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// The request never produced a status: unreachable, refused, a redirect the
/// original's `redirect: "error"` refuses, or past its deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportError;

pub trait Transport: Send + Sync + 'static {
    fn send(
        &self,
        request: VendorRequest,
        timeout: Duration,
    ) -> impl Future<Output = Result<VendorResponse, TransportError>> + Send;

    /// The secret a settings reference names, as `SecretResolver.read`; `None`
    /// when it cannot be read.
    fn resolve_secret(
        &self,
        provider: &str,
        reference: &str,
    ) -> impl Future<Output = Option<String>> + Send;
}

/// `https://` requests through `curl`, which verifies TLS and follows no
/// redirect. Secret references are not resolved here: no secret provider
/// driver is ported for cloud speech, so a reference reads as unreadable.
pub struct CurlTransport;

impl Transport for CurlTransport {
    async fn send(
        &self,
        request: VendorRequest,
        timeout: Duration,
    ) -> Result<VendorResponse, TransportError> {
        if !request.url.starts_with("https://") || request.url.contains(char::is_control) {
            return Err(TransportError);
        }
        match tokio::time::timeout(timeout, send_with_curl(request, timeout)).await {
            Ok(result) => result,
            Err(_) => Err(TransportError),
        }
    }

    async fn resolve_secret(&self, _provider: &str, _reference: &str) -> Option<String> {
        None
    }
}

/// A curl config value in double quotes, with its escapes.
fn quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

async fn send_with_curl(
    request: VendorRequest,
    timeout: Duration,
) -> Result<VendorResponse, TransportError> {
    let marker = "\n--t3-cloud-speech-status:";
    let mut headers = request.headers.clone();
    let body = match &request.body {
        Body::Empty => None,
        Body::Json(value) => Some(value.to_string().into_bytes()),
        Body::Form(parts) => {
            let boundary = format!("----t3code{}", uuid::Uuid::new_v4().simple());
            headers.push((
                "content-type".into(),
                format!("multipart/form-data; boundary={boundary}"),
            ));
            Some(multipart(parts, &boundary))
        }
    };
    // The body goes through a private temporary file; the config, which holds
    // the credential, goes through standard input.
    let body_file = match &body {
        Some(bytes) => {
            let mut file = tempfile::NamedTempFile::new().map_err(|_| TransportError)?;
            file.write_all(bytes).map_err(|_| TransportError)?;
            Some(file)
        }
        None => None,
    };
    let mut config = String::new();
    config.push_str("silent\nshow-error\nproto = \"=https\"\n");
    config.push_str(&format!("request = {}\n", quoted(request.method)));
    config.push_str(&format!("max-time = {}\n", timeout.as_secs().max(1)));
    config.push_str(&format!(
        "write-out = {}\n",
        quoted(&format!("{marker}%{{http_code}}"))
    ));
    for (name, value) in &headers {
        // `fetch` refuses a header with a line break or NUL; curl would send it
        // as an extra header line.
        if [name, value]
            .iter()
            .any(|text| text.contains(['\r', '\n', '\0']))
        {
            return Err(TransportError);
        }
        config.push_str(&format!(
            "header = {}\n",
            quoted(&format!("{name}: {value}"))
        ));
    }
    if let Some(file) = &body_file {
        config.push_str(&format!(
            "data-binary = {}\n",
            quoted(&format!("@{}", file.path().display()))
        ));
    }
    config.push_str(&format!("url = {}\n", quoted(&request.url)));

    let mut child = tokio::process::Command::new("curl")
        .arg("--config")
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| TransportError)?;
    {
        use tokio::io::AsyncWriteExt as _;
        let mut stdin = child.stdin.take().ok_or(TransportError)?;
        stdin
            .write_all(config.as_bytes())
            .await
            .map_err(|_| TransportError)?;
    }
    let output = child.wait_with_output().await.map_err(|_| TransportError)?;
    drop(body_file);
    if !output.status.success() {
        return Err(TransportError);
    }
    let split = output
        .stdout
        .windows(marker.len())
        .rposition(|window| window == marker.as_bytes())
        .ok_or(TransportError)?;
    let status = String::from_utf8_lossy(&output.stdout[split + marker.len()..])
        .trim()
        .parse::<u16>()
        .map_err(|_| TransportError)?;
    Ok(VendorResponse {
        status,
        body: output.stdout[..split].to_vec(),
    })
}

/// A form name or file name in a part header, escaped as the HTML form
/// encoding does.
fn escape_name(name: &str) -> String {
    name.replace('\n', "%0A")
        .replace('\r', "%0D")
        .replace('"', "%22")
}

/// `multipart/form-data` as `fetch` serializes a `FormData`: line breaks in
/// text values become CRLF.
pub fn multipart(parts: &[FormPart], boundary: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match part {
            FormPart::Text { name, value } => {
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
                        escape_name(name)
                    )
                    .as_bytes(),
                );
                let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
                out.extend_from_slice(normalized.replace('\n', "\r\n").as_bytes());
            }
            FormPart::File {
                name,
                filename,
                content_type,
                bytes,
            } => {
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {content_type}\r\n\r\n",
                        escape_name(name),
                        escape_name(filename)
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(bytes);
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}
