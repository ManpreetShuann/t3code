//! How this family reaches Bitbucket: the REST transport and the credential, as
//! `packages/source-control-bitbucket/src/server/BitbucketApi.ts` and
//! `packages/source-control-bitbucket-server/src/server/BitbucketServerApi.ts` read them.
//!
//! Both originals speak plain REST over an HTTP client with a 30 s deadline, a capped body and at
//! most four requests at once. This port has no HTTP client crate, so every request is a `curl`
//! child process, argv-only, exactly as the forge family's own transport runs one. A test stands
//! `curl` up as a stub on PATH and no credential or network is involved.
//!
//! Credentials come from the saved settings first and the environment second, which is the
//! precedence both originals use:
//!
//! * `bitbucket`: `sourceControlHosts.bitbucket.accessToken`, `.email`, `.apiToken`, else
//!   `T3CODE_BITBUCKET_ACCESS_TOKEN`, `T3CODE_BITBUCKET_EMAIL`, `T3CODE_BITBUCKET_API_TOKEN`. An
//!   access token is sent as a bearer token; an Atlassian email and API token as basic auth.
//! * `bitbucket-server`: `sourceControlHosts["bitbucket-server"].url` and `.token` (or
//!   `tokens.<host>`), else `T3CODE_BITBUCKET_SERVER_URL` and `T3CODE_BITBUCKET_SERVER_TOKEN`. The
//!   HTTP access token is sent as a bearer token.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

/// `SourceControlProviderKind` of the two drivers this module serves.
pub const CLOUD: &str = "bitbucket";
pub const SERVER: &str = "bitbucket-server";

/// `BitbucketApi.CONCURRENCY`: the original runs at most four requests at once.
const SLOTS: usize = 4;
/// Both originals give a request 30 s.
const TIMEOUT: Duration = Duration::from_secs(30);
/// `MAX_BODY_BYTES` of both originals.
const MAX_BODY: usize = 8 * 1024 * 1024;
/// `BitbucketApi.DEFAULT_BASE_URL`.
const CLOUD_BASE: &str = "https://api.bitbucket.org/2.0";
/// `BitbucketServerApi.API_ROOT`.
const SERVER_API_ROOT: &str = "/rest/api/1.0";
/// `HEADER_SAFE`: a credential that cannot be written into a header is treated as unresolved.
fn header_safe(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// `BitbucketPullRequestProvider.UNAVAILABLE_REQUIREMENT`.
const CLOUD_MISSING: &str = "Bitbucket needs API credentials on the server. Add them in Settings → Source control & issues.";
const CLOUD_UNAUTHENTICATED: &str = "Bitbucket rejected the configured credentials. Check them in Settings → Source control & issues.";
/// `BitbucketServerPullRequestProvider.UNAVAILABLE_REQUIREMENT`.
const SERVER_MISSING: &str = "Bitbucket Data Center needs a host URL and token on the server. Add them in Settings → Source Control.";
const SERVER_UNAUTHENTICATED: &str =
    "Bitbucket Data Center rejected the configured token. Check it in Settings → Source Control.";

fn requirements(provider: &str) -> (&'static str, &'static str) {
    if provider == SERVER {
        (SERVER_MISSING, SERVER_UNAUTHENTICATED)
    } else {
        (CLOUD_MISSING, CLOUD_UNAUTHENTICATED)
    }
}

/// `PullRequestUnavailableError({ reason: "cli-missing" })` for a Bitbucket host with no
/// credential, with the provider's own requirement text.
pub fn missing(provider: &str) -> Value {
    json!({
        "_tag": "PullRequestUnavailableError",
        "reason": "cli-missing",
        "provider": provider,
        "requirement": requirements(provider).0,
    })
}

/// The same for a credential the host refused.
pub fn unauthenticated(provider: &str) -> Value {
    json!({
        "_tag": "PullRequestUnavailableError",
        "reason": "cli-unauthenticated",
        "provider": provider,
        "requirement": requirements(provider).1,
    })
}

/// One resolved credential and the roots the reads are built from.
#[derive(Clone, Debug)]
pub struct Credential {
    /// `bitbucket` or `bitbucket-server`.
    pub provider: &'static str,
    /// The forge host, as the project's remote names it.
    pub host: String,
    /// Where the REST API lives: `https://api.bitbucket.org/2.0`, or `<mount>/rest/api/1.0`.
    pub base: String,
    /// A Data Center mount, which the plugin roots hang off; empty for Cloud.
    pub mount: String,
    /// The `Authorization` header value.
    authorization: String,
}

impl Credential {
    /// A URL under the REST API root. `path` starts without a slash.
    pub fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base.trim_end_matches('/'), path)
    }

    /// A URL under the host mount, for a Data Center plugin root such as `/rest/git/1.0`.
    pub fn mount_url(&self, path: &str) -> String {
        format!("{}/{}", self.mount.trim_end_matches('/'), path)
    }

    pub fn is_server(&self) -> bool {
        self.provider == SERVER
    }

    /// `trustedUrl`: a URL the host itself named is only followed when it stays on the root this
    /// credential was built from, so a redirect cannot carry the token elsewhere.
    pub fn trusts(&self, url: &str) -> bool {
        let root = if self.is_server() {
            format!("{}/rest/", self.mount.trim_end_matches('/'))
        } else {
            format!("{}/", self.base.trim_end_matches('/'))
        };
        url.starts_with(&root)
    }
}

fn settings_group(state_dir: &Path, provider: &str) -> Value {
    std::fs::read_to_string(state_dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|saved| saved.get("sourceControlHosts")?.get(provider).cloned())
        .unwrap_or(Value::Null)
}

fn saved_text(group: &Value, field: &str) -> Option<String> {
    let text = group.get(field)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn env_text(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// `toBasicAuth`: the original sends `email:apiToken` base64-encoded. Written out here so the
/// crate takes no new dependency for sixty characters of table lookup.
fn base64(raw: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(raw.len().div_ceil(3) * 4);
    for chunk in raw.chunks(3) {
        let bytes = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let triple = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                let shift = 18 - index * 6;
                out.push(char::from(ALPHABET[(triple >> shift) as usize & 0x3f]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The Cloud API root, which the original lets the environment move for a test or a mirror.
fn cloud_base() -> String {
    env_text("T3CODE_BITBUCKET_API_BASE_URL")
        .map(|base| base.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| CLOUD_BASE.to_owned())
}

/// `BitbucketServerApi.connectionFromUrl`: the host URL a Data Center credential names. The
/// original refuses credentials in the URL, a query or a fragment, and bitbucket.org itself.
fn server_mount(raw: &str) -> Option<String> {
    let url = raw.trim().trim_end_matches('/');
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    if rest.contains('@') || url.contains('?') || url.contains('#') || rest.is_empty() {
        return None;
    }
    let host = rest.split('/').next()?.to_ascii_lowercase();
    let bare = host.split(':').next().unwrap_or(&host);
    if bare.is_empty() || bare == "bitbucket.org" || bare == "api.bitbucket.org" {
        return None;
    }
    Some(url.to_owned())
}

/// The host a Data Center mount names, for the project identity the reads report.
pub fn server_host(mount: &str) -> String {
    mount
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// `BitbucketApi.credential` / `BitbucketServerApi.connection`: the credential one provider reads,
/// from the saved settings first and the environment second.
pub fn credential(state_dir: &Path, provider: &str, host: &str) -> Result<Credential, Value> {
    if provider == SERVER {
        let group = settings_group(state_dir, SERVER);
        let url = saved_text(&group, "url").or_else(|| env_text("T3CODE_BITBUCKET_SERVER_URL"));
        let token = saved_text(&group, "token")
            .or_else(|| {
                group
                    .get("tokens")
                    .and_then(|tokens| tokens.get(host))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| env_text("T3CODE_BITBUCKET_SERVER_TOKEN"));
        let (Some(url), Some(token)) = (url, token) else {
            return Err(missing(SERVER));
        };
        let Some(mount) = server_mount(&url) else {
            return Err(missing(SERVER));
        };
        if !header_safe(&token) {
            return Err(unauthenticated(SERVER));
        }
        return Ok(Credential {
            provider: SERVER,
            host: server_host(&mount),
            base: format!("{mount}{SERVER_API_ROOT}"),
            mount,
            authorization: format!("Bearer {token}"),
        });
    }
    let group = settings_group(state_dir, CLOUD);
    let access =
        saved_text(&group, "accessToken").or_else(|| env_text("T3CODE_BITBUCKET_ACCESS_TOKEN"));
    let email = saved_text(&group, "email").or_else(|| env_text("T3CODE_BITBUCKET_EMAIL"));
    let api_token =
        saved_text(&group, "apiToken").or_else(|| env_text("T3CODE_BITBUCKET_API_TOKEN"));
    let base = cloud_base();
    let common = Credential {
        provider: CLOUD,
        host: if host.trim().is_empty() {
            "bitbucket.org".to_owned()
        } else {
            host.trim().to_ascii_lowercase()
        },
        base: base.clone(),
        mount: String::new(),
        authorization: String::new(),
    };
    if let Some(access) = access {
        if !header_safe(&access) {
            return Err(unauthenticated(CLOUD));
        }
        return Ok(Credential {
            authorization: format!("Bearer {access}"),
            ..common
        });
    }
    match (email, api_token) {
        (Some(email), Some(token)) => {
            if !header_safe(&email) || !header_safe(&token) {
                return Err(unauthenticated(CLOUD));
            }
            Ok(Credential {
                authorization: format!("Basic {}", base64(format!("{email}:{token}").as_bytes())),
                ..common
            })
        }
        _ => Err(missing(CLOUD)),
    }
}

/// One HTTP answer.
pub struct Response {
    pub status: u16,
    pub body: String,
    /// The answer's own headers, lowercased, which Data Center names the signed-in account in.
    pub headers: Vec<(String, String)>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn slots() -> &'static Semaphore {
    static SLOTS_ONCE: std::sync::OnceLock<Semaphore> = std::sync::OnceLock::new();
    SLOTS_ONCE.get_or_init(|| Semaphore::new(SLOTS))
}

/// What a request names when it goes out, so a caller never builds argv itself.
pub struct Request<'a> {
    method: &'static str,
    url: String,
    accept: &'static str,
    body: Option<String>,
    credential: &'a Credential,
}

pub fn get<'a>(credential: &'a Credential, path: &str) -> Request<'a> {
    Request {
        method: "GET",
        url: credential.url(path),
        accept: "application/json",
        body: None,
        credential,
    }
}

/// A request to a URL the host itself named, which is only sent when the credential trusts it.
pub fn absolute<'a>(credential: &'a Credential, url: &str) -> Request<'a> {
    Request {
        method: "GET",
        url: url.to_owned(),
        accept: "application/json",
        body: None,
        credential,
    }
}

pub fn send<'a>(credential: &'a Credential, method: &'static str, path: &str) -> Request<'a> {
    Request {
        method,
        url: credential.url(path),
        accept: "application/json",
        body: None,
        credential,
    }
}

/// A request under a Data Center plugin root rather than the REST API root.
pub fn plugin<'a>(credential: &'a Credential, method: &'static str, path: &str) -> Request<'a> {
    Request {
        method,
        url: credential.mount_url(path),
        accept: "application/json",
        body: None,
        credential,
    }
}

impl Request<'_> {
    pub fn json(mut self, body: &Value) -> Self {
        self.body = Some(body.to_string());
        self
    }

    /// A diff or a raw file, which both hosts answer as text.
    pub fn plain(mut self) -> Self {
        self.accept = "text/plain";
        self
    }

    /// Runs the request and reports the host's own answer, whatever its status.
    pub async fn run(self, operation: &str) -> Result<Response, Value> {
        if !self.credential.trusts(&self.url) {
            return Err(super::errors::operation(
                operation,
                "Bitbucket named a URL outside the configured host.",
            ));
        }
        let mut args: Vec<String> = vec![
            "--silent".to_owned(),
            "--show-error".to_owned(),
            "--include".to_owned(),
            "--location-trusted".to_owned(),
            "--max-redirs".to_owned(),
            // `MAX_REDIRECTS` of the original.
            "3".to_owned(),
            "--max-time".to_owned(),
            TIMEOUT.as_secs().to_string(),
            "--request".to_owned(),
            self.method.to_owned(),
            "--header".to_owned(),
            format!("authorization: {}", self.credential.authorization),
            "--header".to_owned(),
            format!("accept: {}", self.accept),
            "--header".to_owned(),
            "user-agent: t3code".to_owned(),
        ];
        if self.body.is_some() {
            args.push("--header".to_owned());
            args.push("content-type: application/json".to_owned());
            args.push("--data-binary".to_owned());
            args.push("@-".to_owned());
        }
        args.push("--".to_owned());
        args.push(self.url.clone());
        let text = run_curl(&args, self.body.as_deref(), operation).await?;
        parse_http(&text).ok_or_else(|| {
            super::errors::operation(operation, "Bitbucket did not answer with an HTTP response.")
        })
    }

    /// The host's answer as JSON, with a failed status turned into the original's typed error.
    pub async fn json_body(self, operation: &str) -> Result<Value, Value> {
        let provider = self.provider_hint();
        let answer = self.run(operation).await?;
        if !answer.ok() {
            return Err(failure(provider, operation, answer.status, &answer.body));
        }
        if answer.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&answer.body).map_err(|_| {
            super::errors::operation(
                operation,
                "Bitbucket answered with a body that is not JSON.",
            )
        })
    }

    /// The host's answer as text, for a diff or a raw file.
    pub async fn text_body(self, operation: &str) -> Result<String, Value> {
        let provider = self.provider_hint();
        let answer = self.run(operation).await?;
        if answer.ok() {
            Ok(answer.body)
        } else {
            Err(failure(provider, operation, answer.status, &answer.body))
        }
    }

    fn provider_hint(&self) -> &'static str {
        self.credential.provider
    }
}

async fn run_curl(args: &[String], body: Option<&str>, operation: &str) -> Result<String, Value> {
    let failed = |detail: &str| super::errors::operation(operation, detail);
    let _slot = slots()
        .acquire()
        .await
        .map_err(|_| failed("Bitbucket could not be reached."))?;
    let mut command = tokio::process::Command::new("curl");
    command
        .args(args)
        .stdin(if body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|_| failed("curl is not installed, so Bitbucket cannot be reached."))?;
    if let Some(body) = body
        && let Some(mut pipe) = child.stdin.take()
    {
        let _ = pipe.write_all(body.as_bytes()).await;
        let _ = pipe.shutdown().await;
    }
    let output = match tokio::time::timeout(
        TIMEOUT + Duration::from_secs(5),
        child.wait_with_output(),
    )
    .await
    {
        Err(_) => return Err(failed("Bitbucket did not answer in time.")),
        Ok(Err(_)) => return Err(failed("Bitbucket could not be reached.")),
        Ok(Ok(output)) => output,
    };
    if output.stdout.is_empty() && !output.status.success() {
        let line = output
            .stderr
            .split(|byte| *byte == b'\n')
            .map(|line| String::from_utf8_lossy(line).trim().to_owned())
            .find(|line| !line.is_empty())
            .unwrap_or_else(|| "Bitbucket could not be reached.".to_owned());
        return Err(failed(&line));
    }
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.len() > MAX_BODY {
        text.truncate(MAX_BODY);
    }
    Ok(text)
}

/// Splits a response written with its status line and headers, as `curl --include` prints it. A
/// 1xx or 3xx block is followed by the answer curl ended on.
pub fn parse_http(text: &str) -> Option<Response> {
    let mut rest = text;
    let mut answer = None;
    while let Some(status) = status_line(rest) {
        let (head, body) = match [rest.find("\r\n\r\n"), rest.find("\n\n")]
            .into_iter()
            .flatten()
            .min()
        {
            Some(at) if rest[at..].starts_with("\r\n\r\n") => (&rest[..at], &rest[at + 4..]),
            Some(at) => (&rest[..at], &rest[at + 2..]),
            None => (rest, ""),
        };
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        rest = body;
        answer = Some(Response {
            status,
            body: body.to_owned(),
            headers,
        });
        if !(100..200).contains(&status) && !(300..400).contains(&status) {
            break;
        }
    }
    answer
}

fn status_line(text: &str) -> Option<u16> {
    let line = text.lines().next()?;
    let mut parts = line.split_whitespace();
    if !parts.next()?.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Data Center writes the signed-in account into a header, percent-encoded.
pub fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && at + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&raw[at + 1..at + 3], 16)
        {
            out.push(byte);
            at += 3;
            continue;
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encodes one path segment, so a branch or a file name cannot leave its place in a URL.
pub fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Percent-encodes a query value, leaving a path's own slashes alone where one is a value.
pub fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(char::from(byte));
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `hostErrorMessage`: what the host said went wrong, capped as the original caps it.
pub fn host_message(body: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let mut parts: Vec<String> = Vec::new();
    if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
        for error in errors {
            if let Some(message) = error
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|message| !message.is_empty())
            {
                parts.push(message.to_owned());
            }
        }
    }
    // Cloud writes one `error.message` instead of a list.
    if parts.is_empty()
        && let Some(message) = parsed
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
    {
        parts.push(message.to_owned());
    }
    if parts.is_empty() {
        return None;
    }
    let mut joined = parts.join(" ");
    if joined.len() > 500 {
        joined.truncate(500);
    }
    Some(joined)
}

/// `failureFromStatus`: 401 is a refused credential, 404 a gone change request, 429 a rate limit,
/// and anything else a failed operation.
pub fn failure(provider: &str, operation: &str, status: u16, body: &str) -> Value {
    let said = host_message(body);
    match status {
        401 | 403 => unauthenticated(provider),
        404 => super::errors::not_found(
            operation,
            said.unwrap_or_else(|| "Bitbucket has no such change request.".to_owned()),
        ),
        429 => super::errors::operation(
            operation,
            said.unwrap_or_else(|| "Bitbucket is rate limiting this server.".to_owned()),
        ),
        _ => super::errors::operation(
            operation,
            said.unwrap_or_else(|| format!("Bitbucket answered {status}.")),
        ),
    }
}

/// One page of a Cloud listing: the `values` it holds and the `next` URL, if any.
pub fn cloud_page(body: &Value) -> (Vec<Value>, Option<String>) {
    let values = body
        .get("values")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let next = body
        .get("next")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|next| !next.is_empty())
        .map(str::to_owned);
    (values, next)
}

/// One page of a Data Center listing: its `values`, and where the next page starts.
pub fn server_page(body: &Value) -> (Vec<Value>, Option<u64>) {
    let values = body
        .get("values")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let last = body.get("isLastPage").and_then(Value::as_bool) != Some(false);
    let next = if last {
        None
    } else {
        body.get("nextPageStart").and_then(Value::as_u64)
    };
    (values, next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_basic_auth_as_the_original_does() {
        assert_eq!(base64(b"ada:secret"), "YWRhOnNlY3JldA==");
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
    }

    #[test]
    fn a_header_unsafe_credential_is_unresolved() {
        assert!(header_safe("token-1"));
        assert!(!header_safe("token with space"));
        assert!(!header_safe("tøken"));
        assert!(!header_safe(""));
    }

    #[test]
    fn refuses_a_data_center_url_that_carries_a_credential_or_a_query() {
        assert_eq!(
            server_mount("https://bb.example.com/stash/"),
            Some("https://bb.example.com/stash".to_owned())
        );
        assert_eq!(server_mount("https://user:pw@bb.example.com"), None);
        assert_eq!(server_mount("https://bb.example.com?x=1"), None);
        assert_eq!(server_mount("https://bitbucket.org"), None);
        assert_eq!(server_mount("ftp://bb.example.com"), None);
    }

    #[test]
    fn only_a_url_under_the_configured_root_is_followed() {
        let cloud = Credential {
            provider: CLOUD,
            host: "bitbucket.org".to_owned(),
            base: "https://api.bitbucket.org/2.0".to_owned(),
            mount: String::new(),
            authorization: "Bearer x".to_owned(),
        };
        assert!(cloud.trusts("https://api.bitbucket.org/2.0/repositories/ws/repo"));
        assert!(!cloud.trusts("https://evil.invalid/2.0/repositories"));
        let server = Credential {
            provider: SERVER,
            host: "bb.example.com".to_owned(),
            base: "https://bb.example.com/rest/api/1.0".to_owned(),
            mount: "https://bb.example.com".to_owned(),
            authorization: "Bearer x".to_owned(),
        };
        assert!(server.trusts("https://bb.example.com/rest/git/1.0/projects"));
        assert!(!server.trusts("https://bb.example.com/login"));
    }

    #[test]
    fn reads_the_answer_a_redirect_ended_on() {
        let text = "HTTP/1.1 301 Moved\r\nlocation: /x\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{\"ok\":true}";
        let answer = parse_http(text).expect("an answer");
        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, "{\"ok\":true}");
        assert!(parse_http("not http").is_none());
    }

    #[test]
    fn a_refused_credential_outranks_the_message_the_host_wrote() {
        let error = failure(SERVER, "detail", 401, r#"{"errors":[{"message":"no"}]}"#);
        assert_eq!(error["reason"], json!("cli-unauthenticated"));
        assert_eq!(error["requirement"], json!(SERVER_UNAUTHENTICATED));
        let gone = failure(CLOUD, "detail", 404, r#"{"error":{"message":"Gone."}}"#);
        assert_eq!(gone["reason"], json!("not-found"));
        assert_eq!(gone["detail"], json!("Gone."));
        let other = failure(CLOUD, "detail", 500, "<html>");
        assert_eq!(other["detail"], json!("Bitbucket answered 500."));
    }

    #[test]
    fn a_page_reports_where_the_next_one_starts() {
        let (values, next) = server_page(&json!({
            "values": [{ "id": 1 }],
            "isLastPage": false,
            "nextPageStart": 25,
        }));
        assert_eq!(values.len(), 1);
        assert_eq!(next, Some(25));
        let (_, none) = server_page(&json!({ "values": [], "isLastPage": true }));
        assert_eq!(none, None);
        let (_, cloud_next) = cloud_page(&json!({ "values": [], "next": " " }));
        assert_eq!(cloud_next, None);
    }
}
