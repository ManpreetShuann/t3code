//! How the GitLab driver reaches a host: the GitLab CLI (`glab`), which is the only transport the
//! original `packages/source-control-gitlab` uses. Its `GitLabCli.execute` runs `glab api <path>`
//! for REST, `glab api graphql` with the document on stdin for GraphQL, and `glab mr …` for the
//! actions glab wraps. Every call is an argv-only child process with a deadline and bounded
//! output, so a test stands `glab` up as a stub on PATH.

use std::time::Duration;

use serde_json::{Value, json};

use super::super::transport::{self, ToolFailure};

/// `MERGE_REQUEST_LIST_MAX_OUTPUT_BYTES`: a GitLab description can be a megabyte, and glab's
/// JSON escaping grows one further.
pub const MAX_LIST_OUTPUT: usize = 8_000_000;
/// `DEFAULT_TIMEOUT_MS`.
const TIMEOUT: Duration = Duration::from_secs(30);

/// `GitLabCliUnavailableError.detail`.
pub const MISSING_REQUIREMENT: &str = "GitLab CLI (`glab`) is required but not available on PATH.";
/// `GitLabCliAuthenticationError.detail`.
pub const UNAUTHENTICATED_REQUIREMENT: &str =
    "GitLab CLI is not authenticated. Run `glab auth login` and retry.";
/// `GitLabCliRateLimitError.detail`.
pub const RATE_LIMITED_DETAIL: &str = "GitLab API rate limit exceeded.";

/// Which of the original's tagged CLI errors a run produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `GitLabCliUnavailableError`: `glab` is not on PATH, or would not start.
    Missing,
    /// `GitLabCliAuthenticationError`.
    Unauthenticated,
    /// `GitLabCliRateLimitError`.
    RateLimited,
    /// A bare 404 from the API, which glab prints without naming the resource.
    NotFound,
    /// `GitLabCliCommandError`, including a decode failure of what glab printed.
    Failed,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: Kind,
    pub detail: String,
}

impl Failure {
    pub fn new(kind: Kind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    /// `isOptionalReadFailure`: a read GitLab could not answer, because the host is older or
    /// rejects a field, does not fail the operation around it. An unusable CLI or account does.
    pub fn optional(&self) -> bool {
        !matches!(
            self.kind,
            Kind::Missing | Kind::Unauthenticated | Kind::RateLimited
        )
    }
}

/// `hostOf`: the bare host of a value that may carry a scheme or a path.
pub fn host_of(value: &str) -> String {
    let trimmed = value.trim().to_ascii_lowercase();
    let without_scheme = match trimmed.split_once("://") {
        Some((scheme, rest))
            if !scheme.is_empty()
                && scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|one| one.is_ascii_alphanumeric() || matches!(one, '+' | '.' | '-')) =>
        {
            rest
        }
        _ => trimmed.as_str(),
    };
    without_scheme
        .split('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// `defaultHost(environment)`: the host glab's own environment login is for.
pub fn default_host() -> String {
    let named = std::env::var("GITLAB_HOST").unwrap_or_default();
    let named = named.trim();
    host_of(if named.is_empty() {
        "gitlab.com"
    } else {
        named
    })
}

/// `ENVIRONMENT_TOKEN_VARIABLES`: glab would send the default host's login to whichever host a
/// command resolves to, so a command for any other host runs without them.
const TOKEN_VARIABLES: [&str; 3] = ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN", "OAUTH_TOKEN"];

/// `classifyGlabFailure`: glab prints a missing project or merge request as a bare 404, and an
/// expired OAuth login as an `invalid_grant` refresh failure without suggesting `glab auth login`.
pub fn classify(stderr: &str) -> Kind {
    let normalized = stderr.to_ascii_lowercase();
    if normalized.contains("glab auth login") || normalized.contains("invalid_grant") {
        return Kind::Unauthenticated;
    }
    if normalized.contains("rate limit") || normalized.contains("429") {
        return Kind::RateLimited;
    }
    if normalized.contains("not found") || normalized.contains("404") {
        return Kind::NotFound;
    }
    Kind::Failed
}

/// One `glab` run against one host.
pub struct Call {
    host: String,
    args: Vec<String>,
    stdin: Option<String>,
    max_output: usize,
}

pub fn call(host: &str, args: impl IntoIterator<Item = String>) -> Call {
    Call {
        host: host_of(host),
        args: args.into_iter().collect(),
        stdin: None,
        max_output: transport::MAX_OUTPUT,
    }
}

impl Call {
    pub fn stdin(mut self, body: String) -> Self {
        self.stdin = Some(body);
        self
    }

    pub fn max_output(mut self, bytes: usize) -> Self {
        self.max_output = bytes;
        self
    }

    /// Runs the command and returns what it printed, or the failure the original would raise.
    pub async fn run(self) -> Result<String, Failure> {
        let mut tool = transport::tool("glab", self.args)
            .timeout(TIMEOUT)
            .max_output(self.max_output);
        if !self.host.is_empty() {
            // glab may otherwise prefer a different checkout remote.
            tool = tool.env("GITLAB_HOST", self.host.clone());
        }
        // The host is named, so the default host's environment login is withheld unless it is
        // this host's own.
        if self.host != default_host() {
            for name in TOKEN_VARIABLES {
                tool = tool.env(name, "");
            }
        }
        if let Some(body) = self.stdin {
            tool = tool.stdin(body.into_bytes());
        }
        let output = match tool.run().await {
            Ok(output) => output,
            Err(ToolFailure::Missing { .. } | ToolFailure::Spawn { .. }) => {
                return Err(Failure::new(Kind::Missing, MISSING_REQUIREMENT));
            }
            Err(ToolFailure::Timeout { .. }) => {
                return Err(Failure::new(Kind::Failed, "glab did not answer in time."));
            }
            Err(ToolFailure::Failed { detail, .. }) => {
                return Err(Failure::new(Kind::Failed, detail));
            }
        };
        if output.code == Some(0) {
            return Ok(output.text());
        }
        let kind = classify(&output.stderr);
        let detail = match kind {
            Kind::Unauthenticated => UNAUTHENTICATED_REQUIREMENT.to_owned(),
            Kind::RateLimited => RATE_LIMITED_DETAIL.to_owned(),
            Kind::NotFound => "Merge request not found.".to_owned(),
            _ => transport::first_safe_line(&output.stderr)
                .unwrap_or_else(|| "GitLab CLI command failed.".to_owned()),
        };
        Err(Failure::new(kind, detail))
    }
}

/// `api({ path })`: one REST read, decoded.
pub async fn get(host: &str, path: &str) -> Result<Value, Failure> {
    decode(&text(host, path).await?)
}

/// The same read with its output cap raised, for a list page.
pub async fn get_list(host: &str, path: &str) -> Result<Value, Failure> {
    let raw = call(host, ["api".to_owned(), path.to_owned()])
        .max_output(MAX_LIST_OUTPUT)
        .run()
        .await?;
    decode(&raw)
}

/// `splitPagedResponse`: `glab api --include` prints the status line and headers before the body.
/// GitLab can answer a short page when it hides rows the viewer may not see, so only
/// `X-Next-Page` says whether more exists; without headers a full page is taken as the sign.
pub async fn get_paged(host: &str, path: &str) -> Result<(Value, Option<u32>), Failure> {
    let raw = call(
        host,
        ["api".to_owned(), path.to_owned(), "--include".to_owned()],
    )
    .max_output(MAX_LIST_OUTPUT)
    .run()
    .await?;
    let (body, next) = split_paged(&raw);
    Ok((decode(body)?, next))
}

/// The body and the page `X-Next-Page` names, which is `None` for the last page and for output
/// that carries no headers at all.
fn split_paged(raw: &str) -> (&str, Option<u32>) {
    if !raw.starts_with("HTTP/") {
        return (raw, None);
    }
    let (head, body) = match raw.find("\r\n\r\n") {
        Some(at) => (&raw[..at], &raw[at + 4..]),
        None => match raw.find("\n\n") {
            Some(at) => (&raw[..at], &raw[at + 2..]),
            None => (raw, ""),
        },
    };
    let next = head
        .lines()
        .map(str::trim)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("x-next-page")
                .then(|| value.trim().to_owned())
        })
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|page| *page > 0);
    (body, next)
}

/// One REST read as the bytes glab printed, for a diff or a blob.
pub async fn text(host: &str, path: &str) -> Result<String, Failure> {
    call(host, ["api".to_owned(), path.to_owned()]).run().await
}

/// `api({ path, method, stdin })`: one REST write. An empty answer decodes as null.
pub async fn send(
    host: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<Value, Failure> {
    let mut args = vec![
        "api".to_owned(),
        path.to_owned(),
        "--method".to_owned(),
        method.to_owned(),
    ];
    let mut command = if let Some(body) = body {
        // glab `--input` keeps a payload out of argv but omits GitLab's required Content-Type.
        args.extend([
            "--input".to_owned(),
            "-".to_owned(),
            "--header".to_owned(),
            "Content-Type: application/json".to_owned(),
        ]);
        call(host, args).stdin(body.to_string())
    } else {
        call(host, args)
    };
    command = command.max_output(transport::MAX_OUTPUT);
    let raw = command.run().await?;
    if raw.trim().is_empty() {
        return Ok(Value::Null);
    }
    decode(&raw)
}

/// `graphqlRead`: the document and its variables go on stdin, so neither reaches argv.
pub async fn graphql(host: &str, query: &str, variables: Value) -> Result<Value, Failure> {
    let payload = json!({ "query": query, "variables": variables });
    let raw = call(
        host,
        [
            "api".to_owned(),
            "graphql".to_owned(),
            "--method".to_owned(),
            "POST".to_owned(),
            "--input".to_owned(),
            "-".to_owned(),
            "--header".to_owned(),
            "Content-Type: application/json".to_owned(),
        ],
    )
    .stdin(payload.to_string())
    .max_output(MAX_LIST_OUTPUT)
    .run()
    .await?;
    let answer = decode(&raw)?;
    if let Some(message) = answer
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|errors| errors.first())
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
    {
        return Err(Failure::new(Kind::Failed, message.to_owned()));
    }
    answer
        .get("data")
        .filter(|data| !data.is_null())
        .cloned()
        .ok_or_else(|| Failure::new(Kind::Failed, "GitLab answered no data."))
}

/// `glab mr <args>`: the actions glab wraps, which is how the original runs them.
pub async fn merge_request(host: &str, args: &[&str]) -> Result<String, Failure> {
    let mut argv = vec!["mr".to_owned()];
    argv.extend(args.iter().map(|one| (*one).to_owned()));
    call(host, argv).run().await
}

fn decode(raw: &str) -> Result<Value, Failure> {
    serde_json::from_str(raw.trim())
        .map_err(|_| Failure::new(Kind::Failed, "GitLab CLI returned invalid JSON."))
}

/// `projectPath`: GitLab names a project by its URL-encoded path.
pub fn project_path(repository: &str) -> String {
    encode(repository.trim())
}

/// `encodeURIComponent` over the bytes of one component.
pub fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// A query string built from pairs, skipping an empty value as the original's `query` does.
pub fn query(pairs: &[(&str, String)]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (key, value) in pairs {
        if value.is_empty() {
            continue;
        }
        parts.push(format!("{}={}", encode(key), encode(value)));
    }
    parts.join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_loses_its_scheme_and_path() {
        assert_eq!(
            host_of("https://GitLab.example.com/group/x"),
            "gitlab.example.com"
        );
        assert_eq!(host_of(" gitlab.com "), "gitlab.com");
        assert_eq!(
            host_of("gitlab.example.com:8443"),
            "gitlab.example.com:8443"
        );
    }

    #[test]
    fn a_project_path_is_one_encoded_component() {
        assert_eq!(project_path("group/sub/app"), "group%2Fsub%2Fapp");
    }

    #[test]
    fn a_query_skips_an_empty_value() {
        assert_eq!(
            query(&[("state", "opened".to_owned()), ("search", String::new())]),
            "state=opened"
        );
    }

    #[test]
    fn a_paged_answer_splits_into_its_body_and_next_page() {
        let raw = "HTTP/1.1 200 OK\r\nX-Next-Page: 3\r\nX-Total: 9\r\n\r\n[{\"iid\":1}]";
        assert_eq!(split_paged(raw), ("[{\"iid\":1}]", Some(3)));
        let last = "HTTP/1.1 200 OK\r\nX-Next-Page: \r\n\r\n[]";
        assert_eq!(split_paged(last), ("[]", None));
        assert_eq!(split_paged("[]"), ("[]", None));
    }

    #[test]
    fn stderr_naming_a_login_is_an_authentication_failure() {
        assert_eq!(
            classify("run `glab auth login` first"),
            Kind::Unauthenticated
        );
        assert_eq!(classify("HTTP 404 not found"), Kind::NotFound);
        assert_eq!(classify("something else"), Kind::Failed);
    }
}
