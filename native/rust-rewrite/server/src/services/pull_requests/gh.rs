//! The GitHub transport: the credential the original uses, and its REST and GraphQL calls.
//!
//! The credential is resolved exactly as `GitHubCredentials` does: an environment token first
//! (`GH_TOKEN`/`GITHUB_TOKEN` for github.com and `*.ghe.com`, `GH_ENTERPRISE_TOKEN`/
//! `GITHUB_ENTERPRISE_TOKEN` only when `GH_HOST` names this host), then `gh auth token
//! --hostname <host>`. The saved-in-Settings token the original prefers above both lives in the
//! settings family, which this module may not read; that is recorded as a gap.
//!
//! The calls themselves go through `gh api`, which posts to the same endpoints
//! `gitHubApiUrls(host)` builds and carries the resolved token in `GH_TOKEN`, so one host's
//! credential never reaches another. Every `gh` run shares four slots, as the original's
//! `GH_PROCESS_CONCURRENCY` does, because a burst of them trips GitHub's secondary rate limit.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

use super::errors;

/// `GH_PROCESS_CONCURRENCY`: every `gh` run on the server shares these slots.
const GH_SLOTS: usize = 4;
const TOKEN_TIMEOUT: Duration = Duration::from_secs(10);
const API_TIMEOUT: Duration = Duration::from_secs(30);
/// `GitHubCredentials.TOKEN_TTL`.
const TOKEN_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub struct Credential {
    pub host: String,
    pub token: String,
}

fn slots() -> &'static Semaphore {
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| Semaphore::new(GH_SLOTS))
}

fn is_github_dot_com(host: &str) -> bool {
    host == "github.com" || host.ends_with(".ghe.com")
}

/// `isGitHubHost`: a bare hostname, so no host text can redirect a token.
pub fn is_github_host(host: &str) -> bool {
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(name, port)| (name, Some(port)));
    // A host is `name` or `name:port`; a port outside 1..=65535 is no host at all.
    if let Some(port) = port
        && !port.parse::<u16>().is_ok_and(|port| port > 0)
    {
        return false;
    }
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// `environmentToken`: `GH_ENTERPRISE_TOKEN` is restricted to `GH_HOST` so a remote URL cannot
/// lead it elsewhere.
fn environment_token(host: &str) -> Option<String> {
    if !is_github_host(host) {
        return None;
    }
    let names: &[&str] = if is_github_dot_com(host) {
        &["GH_TOKEN", "GITHUB_TOKEN"]
    } else if std::env::var("GH_HOST")
        .map(|value| value.trim().to_lowercase() == host)
        .unwrap_or(false)
    {
        &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
    } else {
        &[]
    };
    names
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_owned())
        .find(|value| !value.is_empty())
}

type Cache = Mutex<HashMap<String, (Instant, Credential)>>;

fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Forget a host's token, as `GitHubCredentials.invalidate` does.
pub fn forget(host: &str) {
    if let Ok(mut cached) = cache().lock() {
        cached.remove(host);
    }
}

/// Every host's credential, dropped when the family is told to forget what it holds.
pub fn forget_all() {
    if let Ok(mut cached) = cache().lock() {
        cached.clear();
    }
}

/// The credential for a host, or the original's unavailable error for having none.
pub async fn credential(host: &str) -> Result<Credential, Value> {
    let host = host.trim().to_lowercase();
    if !is_github_host(&host) {
        return Err(errors::credential_unauthenticated());
    }
    if let Some(token) = environment_token(&host) {
        return Ok(Credential { host, token });
    }
    if let Ok(cached) = cache().lock()
        && let Some((seen, credential)) = cached.get(&host)
        && seen.elapsed() < TOKEN_TTL
    {
        return Ok(credential.clone());
    }
    let run = run_gh(
        &["auth", "token", "--hostname", &host],
        &[],
        None,
        TOKEN_TIMEOUT,
    )
    .await;
    let output = match run {
        Ok(output) => output,
        // `gh` is not installed, or it could not be started at all.
        Err(Failure::Spawn) => return Err(errors::credential_missing()),
        Err(Failure::Timeout) => {
            return Err(errors::operation(
                "GitHubCredentials.get",
                format!(
                    "The GitHub CLI did not hand over a credential for {host} within {} seconds. The server may be overloaded; try again.",
                    TOKEN_TIMEOUT.as_secs()
                ),
            ));
        }
    };
    // `gh` exits non-zero with "no oauth token" when it has no login for the host.
    if !output.ok || output.stdout.trim().is_empty() {
        return Err(errors::credential_unauthenticated());
    }
    let credential = Credential {
        host: host.clone(),
        token: output.stdout.trim().to_owned(),
    };
    if let Ok(mut cached) = cache().lock() {
        cached.insert(host, (Instant::now(), credential.clone()));
    }
    Ok(credential)
}

enum Failure {
    Spawn,
    Timeout,
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

async fn run_gh(
    args: &[&str],
    env: &[(&str, &str)],
    stdin: Option<&str>,
    timeout: Duration,
) -> Result<Output, Failure> {
    let _slot = slots().acquire().await.map_err(|_| Failure::Spawn)?;
    let mut command = tokio::process::Command::new("gh");
    command
        .args(args)
        // Never let gh print a token into a debug log, and never let it ask the terminal
        // anything. The enterprise variables are cleared so gh cannot undo the GH_HOST bound.
        .env("GH_DEBUG", "")
        .env("GH_PAGER", "")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_ENTERPRISE_TOKEN", "")
        .env("GITHUB_ENTERPRISE_TOKEN", "")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command.spawn().map_err(|_| Failure::Spawn)?;
    if let Some(body) = stdin
        && let Some(mut pipe) = child.stdin.take()
    {
        let _ = pipe.write_all(body.as_bytes()).await;
        let _ = pipe.shutdown().await;
    }
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Err(_) => Err(Failure::Timeout),
        Ok(Err(_)) => Err(Failure::Spawn),
        Ok(Ok(output)) => Ok(Output {
            ok: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }),
    }
}

/// The environment one host's credential travels in. github.com reads `GH_TOKEN`; a GitHub
/// Enterprise Server host reads the enterprise variable with `GH_HOST` set to it.
fn credential_env(credential: &Credential) -> Vec<(String, String)> {
    if is_github_dot_com(&credential.host) {
        vec![
            ("GH_HOST".to_owned(), credential.host.clone()),
            ("GH_TOKEN".to_owned(), credential.token.clone()),
        ]
    } else {
        vec![
            ("GH_HOST".to_owned(), credential.host.clone()),
            ("GH_ENTERPRISE_TOKEN".to_owned(), credential.token.clone()),
        ]
    }
}

/// Whether every error in a GraphQL answer is a `NOT_FOUND` on a lookup, which the original
/// reports as a not-found rather than a failed read.
fn is_not_found_only(errors: &[Value]) -> bool {
    !errors.is_empty()
        && errors.iter().all(|error| {
            if error.get("type").and_then(Value::as_str) != Some("NOT_FOUND") {
                return false;
            }
            match error.get("path").and_then(Value::as_array) {
                None => true,
                Some(path) => {
                    path.iter().skip(1).all(|segment| segment.is_number())
                        || (path.len() == 2
                            && path[0].as_str() == Some("repository")
                            && matches!(
                                path[1].as_str(),
                                Some("pullRequest") | Some("issueOrPullRequest")
                            ))
                }
            }
        })
}

/// GitHub's message for each error in an answer, with the field it names.
fn describe(errors: &[Value]) -> String {
    errors
        .iter()
        .map(|error| {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("GitHub refused the read.");
            match error.get("path").and_then(Value::as_array) {
                Some(path) if !path.is_empty() => {
                    let joined = path
                        .iter()
                        .map(|segment| match segment {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join(".");
                    format!("{message} (at {joined})")
                }
                _ => message.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn refusal(host: &str, operation: &str, stderr: &str) -> Value {
    let text = stderr.trim();
    if text.contains("HTTP 401") || text.contains("Bad credentials") {
        // A refused token is dropped, so the next read asks `gh auth token` again rather than
        // spending the whole five-minute window on a credential the host has rejected.
        forget(host);
        return errors::credential_unauthenticated();
    }
    if text.contains("HTTP 404") || text.contains("Could not resolve to") {
        return errors::not_found(
            operation,
            "GitHub has no such change request, or this credential cannot see it.",
        );
    }
    errors::operation(
        operation,
        if text.is_empty() {
            "GitHub refused the read.".to_owned()
        } else {
            first_line(text)
        },
    )
}

/// One line of a `gh` refusal, bounded, because stderr can echo a whole response body.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text);
    let trimmed = line.trim();
    if trimmed.chars().count() > 300 {
        trimmed.chars().take(300).collect()
    } else {
        trimmed.to_owned()
    }
}

/// One GraphQL call. `operation` names the read in any error, as the original's spans do.
pub async fn graphql(
    credential: &Credential,
    operation: &str,
    query: &str,
    variables: Value,
) -> Result<Value, Value> {
    let body = json!({ "query": query, "variables": variables }).to_string();
    let env = credential_env(credential);
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let output = run_gh(
        &[
            "api",
            "--hostname",
            &credential.host,
            "graphql",
            "--input",
            "-",
        ],
        &env,
        Some(&body),
        API_TIMEOUT,
    )
    .await;
    let output = match output {
        Ok(output) => output,
        Err(Failure::Spawn) => return Err(errors::credential_missing()),
        Err(Failure::Timeout) => {
            return Err(errors::operation(
                operation,
                "GitHub did not answer within 30 seconds.",
            ));
        }
    };
    let parsed: Option<Value> = serde_json::from_str(&output.stdout).ok();
    let answer = match parsed {
        Some(answer) => answer,
        None if output.ok => {
            return Err(errors::operation(
                operation,
                "GitHub's answer was not JSON.",
            ));
        }
        None => return Err(refusal(&credential.host, operation, &output.stderr)),
    };
    let reported: Vec<Value> = answer
        .get("errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !reported.is_empty() {
        return Err(if is_not_found_only(&reported) {
            errors::not_found(operation, describe(&reported))
        } else {
            errors::operation(operation, describe(&reported))
        });
    }
    if !output.ok {
        return Err(refusal(&credential.host, operation, &output.stderr));
    }
    Ok(answer.get("data").cloned().unwrap_or(Value::Null))
}

/// One REST call. `path` is relative to the host's REST root, as `gh api` takes it.
pub async fn rest(
    credential: &Credential,
    operation: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, Value> {
    let env = credential_env(credential);
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let mut args: Vec<&str> = vec!["api", "--hostname", &credential.host, "-X", method];
    let serialized = body.map(|value| value.to_string());
    if serialized.is_some() {
        args.extend_from_slice(&["--input", "-"]);
    }
    args.push(path);
    let output = run_gh(&args, &env, serialized.as_deref(), API_TIMEOUT).await;
    let output = match output {
        Ok(output) => output,
        Err(Failure::Spawn) => return Err(errors::credential_missing()),
        Err(Failure::Timeout) => {
            return Err(errors::operation(
                operation,
                "GitHub did not answer within 30 seconds.",
            ));
        }
    };
    if !output.ok {
        return Err(refusal(&credential.host, operation, &output.stderr));
    }
    if output.stdout.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&output.stdout)
        .map_err(|_| errors::operation(operation, "GitHub's answer was not JSON."))
}

/// A REST answer read as text, cut at a byte limit.
pub struct Text {
    pub body: String,
    pub truncated: bool,
}

/// Why a text read failed. `Response` is a refusal by the host's REST API, which a caller may
/// answer another way (`GitHubApiResponseError`); anything else (a missing credential, a
/// timeout, a gone change request) ends the read.
pub enum TextFailure {
    Response(Value),
    Other(Value),
}

impl TextFailure {
    pub fn into_error(self) -> Value {
        match self {
            TextFailure::Response(error) | TextFailure::Other(error) => error,
        }
    }
}

/// One REST GET whose answer is not decoded: a patch, or a page the caller decodes itself.
/// `accept` replaces the default media type, as the original's `rest` accepts it.
pub async fn rest_text(
    credential: &Credential,
    operation: &str,
    path: &str,
    accept: Option<&str>,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Text, TextFailure> {
    let env = credential_env(credential);
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let accept_header = accept.map(|media| format!("Accept: {media}"));
    let mut args: Vec<&str> = vec!["api", "--hostname", &credential.host, "-X", "GET"];
    if let Some(header) = &accept_header {
        args.extend_from_slice(&["-H", header]);
    }
    args.push(path);
    let output = match run_gh(&args, &env, None, timeout).await {
        Ok(output) => output,
        Err(Failure::Spawn) => return Err(TextFailure::Other(errors::credential_missing())),
        Err(Failure::Timeout) => {
            return Err(TextFailure::Other(errors::operation(
                operation,
                format!(
                    "GitHub did not answer within {} seconds.",
                    timeout.as_secs()
                ),
            )));
        }
    };
    if !output.ok {
        let refused = refusal(&credential.host, operation, &output.stderr);
        let typed = refused.get("_tag").and_then(Value::as_str)
            == Some("PullRequestUnavailableError")
            || refused.get("reason").and_then(Value::as_str) == Some("not-found");
        return Err(if typed {
            TextFailure::Other(refused)
        } else {
            TextFailure::Response(refused)
        });
    }
    let mut body = output.stdout;
    let truncated = body.len() > max_bytes;
    if truncated {
        let mut end = max_bytes;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        body.truncate(end);
    }
    Ok(Text { body, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_hostname_is_a_github_host() {
        assert!(is_github_host("github.com"));
        assert!(is_github_host("ghe.example.com:8443"));
        assert!(!is_github_host("GitHub.com"));
        assert!(!is_github_host("github.com/evil"));
        assert!(!is_github_host("-bad.com"));
        assert!(!is_github_host("ghe.example.com:99999"));
    }

    #[test]
    fn a_lookup_not_found_is_told_apart_from_a_field_that_failed() {
        let lookup = vec![json!({
            "type": "NOT_FOUND",
            "path": ["repository", "pullRequest"],
        })];
        assert!(is_not_found_only(&lookup));
        let deeper = vec![json!({
            "type": "NOT_FOUND",
            "path": ["repository", "pullRequest", "headRef"],
        })];
        assert!(!is_not_found_only(&deeper));
        assert!(!is_not_found_only(&[]));
    }

    #[test]
    fn errors_are_described_with_the_field_they_name() {
        let described = describe(&[json!({ "message": "No.", "path": ["repository", 0] })]);
        assert_eq!(described, "No. (at repository.0)");
    }

    #[test]
    fn github_dot_com_gets_the_plain_token_variable() {
        let env = credential_env(&Credential {
            host: "github.com".to_owned(),
            token: "t".to_owned(),
        });
        assert!(env.iter().any(|(name, _)| name == "GH_TOKEN"));
        let enterprise = credential_env(&Credential {
            host: "ghe.example.com".to_owned(),
            token: "t".to_owned(),
        });
        assert!(
            enterprise
                .iter()
                .any(|(name, _)| name == "GH_ENTERPRISE_TOKEN")
        );
    }
}
