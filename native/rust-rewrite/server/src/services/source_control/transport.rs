//! How this family reaches a forge: the same two tools the original uses.
//!
//! GitHub REST and GraphQL go through the GitHub CLI (`gh api`), which holds the
//! credential the original's `GitHubCredentials` would read (`gh auth login`,
//! `GH_TOKEN`, a token saved in Settings). Everything else that speaks plain
//! HTTP, such as GitHub's device-flow sign-in and a standalone tracker's API,
//! goes through `curl`. Both are argv-only child processes with a deadline and
//! bounded output, so a test can stand either of them up as a stub on PATH.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Semaphore;

/// The original runs at most eight forge processes at once.
static PROCESSES: Semaphore = Semaphore::const_new(8);
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// `GitHubRest`'s own cap on a response body.
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// Why a tool run never produced an HTTP answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolFailure {
    /// The executable is not on PATH, which the original reports as a missing tool.
    Missing {
        tool: &'static str,
    },
    Spawn {
        tool: &'static str,
    },
    Timeout {
        tool: &'static str,
    },
    /// The tool ran and failed, with its first safe diagnostic line.
    Failed {
        tool: &'static str,
        detail: String,
    },
}

impl ToolFailure {
    pub fn detail(&self) -> String {
        match self {
            Self::Missing { tool } => format!("{tool} is not installed."),
            Self::Spawn { tool } => format!("{tool} could not be started."),
            Self::Timeout { tool } => format!("{tool} did not answer in time."),
            Self::Failed { detail, .. } => detail.clone(),
        }
    }
}

pub struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// One HTTP answer, however it was fetched.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.body).ok()
    }
}

/// Whether `executable` resolves on PATH, checked before a probe spawns so a
/// tool that is not installed records no failed process.
pub fn on_path(executable: &str) -> Option<PathBuf> {
    if executable.contains('/') {
        let direct = PathBuf::from(executable);
        return is_executable(&direct).then_some(direct);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(executable))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

pub struct Tool {
    name: &'static str,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    env: Vec<(&'static str, OsString)>,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_output: usize,
}

pub fn tool<I, A>(name: &'static str, args: I) -> Tool
where
    I: IntoIterator<Item = A>,
    A: Into<OsString>,
{
    Tool {
        name,
        args: args.into_iter().map(Into::into).collect(),
        cwd: None,
        env: Vec::new(),
        stdin: None,
        timeout: DEFAULT_TIMEOUT,
        max_output: MAX_OUTPUT,
    }
}

impl Tool {
    pub fn cwd(mut self, cwd: &Path) -> Self {
        self.cwd = Some(cwd.to_path_buf());
        self
    }

    pub fn env(mut self, key: &'static str, value: impl Into<OsString>) -> Self {
        self.env.push((key, value.into()));
        self
    }

    pub fn stdin(mut self, body: Vec<u8>) -> Self {
        self.stdin = Some(body);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn max_output(mut self, bytes: usize) -> Self {
        self.max_output = bytes;
        self
    }

    /// Runs the tool and returns any exit status; only a missing executable, a
    /// failed spawn or a timeout is an error here.
    pub async fn run(self) -> Result<Output, ToolFailure> {
        let name = self.name;
        let program = on_path(name).ok_or(ToolFailure::Missing { tool: name })?;
        let _permit = PROCESSES.acquire().await.expect("never closed");
        let mut command = Command::new(program);
        command
            .args(&self.args)
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        // A server has no terminal; a credential prompt would wait until the deadline.
        command.env("GIT_TERMINAL_PROMPT", "0").env("LANGUAGE", "C");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        let mut child = command
            .spawn()
            .map_err(|_| ToolFailure::Spawn { tool: name })?;
        let mut stdout = child.stdout.take().expect("piped");
        let mut stderr = child.stderr.take().expect("piped");
        let pipe = child.stdin.take();
        let input = self.stdin;
        let max = self.max_output;
        let collect = async {
            let write = async {
                if let (Some(mut pipe), Some(bytes)) = (pipe, input) {
                    // A child that exits early closes its stdin; its status reports why.
                    let _ = pipe.write_all(&bytes).await;
                    let _ = pipe.shutdown().await;
                }
            };
            let out = async {
                let mut buffer = Vec::new();
                let _ = stdout.read_to_end(&mut buffer).await;
                buffer.truncate(max);
                buffer
            };
            let err = async {
                let mut buffer = Vec::new();
                let _ = stderr.read_to_end(&mut buffer).await;
                buffer.truncate(8_000);
                String::from_utf8_lossy(&buffer).into_owned()
            };
            let (_, out, err) = tokio::join!(write, out, err);
            let status = child.wait().await.ok();
            (status.and_then(|status| status.code()), out, err)
        };
        match tokio::time::timeout(self.timeout, collect).await {
            Err(_) => Err(ToolFailure::Timeout { tool: name }),
            Ok((code, stdout, stderr)) => Ok(Output {
                code,
                stdout,
                stderr,
            }),
        }
    }
}

/// The first line of `text` that carries no `token:` field, as the original's
/// `firstSafeAuthLine` picks one, so a diagnostic never copies a credential.
pub fn first_safe_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            let bare = lower.trim_start_matches(['-', ' ']);
            !bare.starts_with("token:") && !bare.starts_with("token scope")
        })
        .map(str::to_owned)
}

pub fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Splits a response written with its status line and headers, as `curl -i` and
/// `gh api -i` print it. Leading informational and redirect blocks are skipped,
/// so only the answer the client acted on is read.
pub fn parse_http(text: &str) -> Option<Response> {
    let mut rest = text;
    let mut answer = None;
    while let Some(status) = status_line(rest) {
        let (head, body) = split_head(rest);
        rest = body;
        answer = Some(Response {
            status,
            body: body.to_owned(),
        });
        // A 1xx or 3xx block is followed by the response curl or gh ended on.
        if !(100..200).contains(&status) && !(300..400).contains(&status) {
            break;
        }
        let _ = head;
    }
    answer
}

fn status_line(text: &str) -> Option<u16> {
    let line = text.lines().next()?;
    let mut parts = line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse().ok()
}

fn split_head(text: &str) -> (&str, &str) {
    for separator in ["\r\n\r\n", "\n\n"] {
        if let Some(at) = text.find(separator) {
            return (&text[..at], &text[at + separator.len()..]);
        }
    }
    (text, "")
}

/// A curl request. Only https is used outside tests, where a loopback server
/// stands in for the forge; curl verifies TLS as the original's client does.
pub struct Http {
    method: &'static str,
    url: String,
    headers: Vec<String>,
    body: Option<Vec<u8>>,
    timeout: Duration,
}

pub fn http(method: &'static str, url: impl Into<String>) -> Http {
    Http {
        method,
        url: url.into(),
        headers: vec!["user-agent: t3code".to_owned()],
        body: None,
        timeout: Duration::from_secs(15),
    }
}

impl Http {
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push(format!("{name}: {value}"));
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn send(self) -> Result<Response, ToolFailure> {
        let mut args = vec![
            "--silent".to_owned(),
            "--show-error".to_owned(),
            "--include".to_owned(),
            "--request".to_owned(),
            self.method.to_owned(),
        ];
        for header in &self.headers {
            args.push("--header".to_owned());
            args.push(header.clone());
        }
        if self.body.is_some() {
            args.push("--data-binary".to_owned());
            args.push("@-".to_owned());
        }
        args.push("--".to_owned());
        args.push(self.url.clone());
        let mut run = tool("curl", args).timeout(self.timeout + Duration::from_secs(5));
        if let Some(body) = self.body {
            run = run.stdin(body);
        }
        let output = run.run().await?;
        parse_http(&output.text()).ok_or_else(|| ToolFailure::Failed {
            tool: "curl",
            detail: first_safe_line(&output.stderr)
                .unwrap_or_else(|| "The request could not be completed.".to_owned()),
        })
    }
}

/// A GitHub API request through `gh`, which carries the host's credential.
pub struct GitHubApi {
    host: String,
    method: &'static str,
    path: String,
    body: Option<Vec<u8>>,
    accept: Option<String>,
    timeout: Duration,
}

pub fn github(host: &str, path: impl Into<String>) -> GitHubApi {
    GitHubApi {
        host: host.trim().to_ascii_lowercase(),
        method: "GET",
        path: path.into(),
        body: None,
        accept: None,
        timeout: DEFAULT_TIMEOUT,
    }
}

impl GitHubApi {
    pub fn method(mut self, method: &'static str) -> Self {
        self.method = method;
        self
    }

    pub fn json(mut self, body: &Value) -> Self {
        self.method = if self.method == "GET" {
            "POST"
        } else {
            self.method
        };
        self.body = Some(body.to_string().into_bytes());
        self
    }

    /// A GraphQL document with its variables, as `gh api graphql` posts them.
    pub fn graphql(host: &str, query: &str, variables: Value) -> Self {
        let mut request = github(host, "graphql");
        request.method = "POST";
        request.body = Some(
            serde_json::json!({ "query": query, "variables": variables })
                .to_string()
                .into_bytes(),
        );
        request
    }

    pub async fn send(self) -> Result<Response, ToolFailure> {
        let mut args = vec![
            "api".to_owned(),
            "--hostname".to_owned(),
            self.host.clone(),
            "--include".to_owned(),
            "--method".to_owned(),
            self.method.to_owned(),
            "--header".to_owned(),
            format!(
                "Accept: {}",
                self.accept
                    .clone()
                    .unwrap_or_else(|| "application/vnd.github+json".to_owned())
            ),
        ];
        if self.body.is_some() {
            args.push("--input".to_owned());
            args.push("-".to_owned());
        }
        args.push("--".to_owned());
        args.push(self.path.clone());
        let mut run = tool("gh", args).timeout(self.timeout);
        if let Some(body) = self.body {
            run = run.stdin(body);
        }
        let output = run.run().await?;
        match parse_http(&output.text()) {
            Some(response) => Ok(response),
            // gh writes its own diagnostic when it never reached GitHub.
            None => Err(ToolFailure::Failed {
                tool: "gh",
                detail: first_safe_line(&output.stderr)
                    .unwrap_or_else(|| "The GitHub request failed.".to_owned()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_last_response_of_a_redirected_exchange() {
        let text =
            "HTTP/1.1 301 Moved\r\nlocation: /next\r\n\r\nHTTP/2 200 OK\r\n\r\n{\"ok\":true}";
        let response = parse_http(text).expect("response");
        assert_eq!(response.status, 200);
        assert_eq!(response.json(), Some(serde_json::json!({ "ok": true })));
    }

    #[test]
    fn keeps_a_body_that_looks_like_a_status_line() {
        let response = parse_http("HTTP/1.1 204 No Content\n\n").expect("response");
        assert_eq!(response.status, 204);
        assert_eq!(response.body, "");
        assert!(parse_http("not http").is_none());
    }

    #[test]
    fn skips_a_token_line_when_quoting_a_diagnostic() {
        let text = "  - Token: ghp_secret\ngh: Not Found (HTTP 404)";
        assert_eq!(
            first_safe_line(text).as_deref(),
            Some("gh: Not Found (HTTP 404)")
        );
    }
}
